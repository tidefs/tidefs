#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare an ordinary mixed turn on equal disposable virtio devices."""
import argparse
import hashlib
import json
import math
import os
import re
import shutil
import struct
import subprocess as sp
from pathlib import Path

from elf import elf_runtime_paths

HERE = Path(__file__).resolve().parent
ROUNDS = [('eager', 'buffered', 'zfs'), ('buffered', 'zfs', 'eager'), ('zfs', 'eager', 'buffered')]
START_SECTOR = 2048
SECTORS = 4190208


def checked(*argv, **kw):
    return sp.run(argv, check=True, **kw)


def image_hash(path):
    with path.open('rb') as binary:
        return hashlib.file_digest(binary, 'sha256').hexdigest()


def make_initrd(opts):
    root = opts.artifacts / 'initrd'
    for sub in ('backing', 'bin', 'dev', 'etc', 'mnt', 'modules', 'proc', 'run', 'sys', 'tmp'):
        (root / sub).mkdir(parents=True)

    def install(src, dst):
        target = root / str(dst).lstrip('/')
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, target)
        target.chmod(0o755)

    def binary(src, name):
        install(src, 'bin/' + name)
        for lib in elf_runtime_paths(src):
            install(lib, lib)

    assert not elf_runtime_paths(opts.busybox), 'requires static BusyBox'
    install(HERE / 'init', 'init')
    install(opts.busybox, 'bin/busybox')
    for applet in ('mount', 'umount', 'sh'):
        (root / 'bin' / applet).symlink_to('busybox')
    for name in ('seed', 'host', 'mount'):
        binary(opts.binaries / ('tidefs-arena-' + name), 'tidefs-arena-' + name)
    for name in ('zpool', 'zfs'):
        matches = [opts.userspace / sub / name for sub in ('bin', 'sbin')
                   if (opts.userspace / sub / name).is_file()]
        assert matches, name
        binary(matches[0], name)
    files = {f.name.split('.ko')[0]: f for f in opts.modules.glob('lib/modules/*/extra/**/*.ko*')}
    if not files:
        files = {f.name.split('.ko')[0]: f for f in opts.modules.glob('lib/modules/*/**/*.ko*')}
    assert 'zfs' in files, files
    ordered = []

    def add(name):
        if name in ordered:
            return
        src = files[name]
        dependencies = sp.check_output(['modinfo', '-F', 'depends', src], text=True).strip()
        for dep in filter(None, dependencies.split(',')):
            add(dep)
        dest = root / 'modules' / (name + '.ko')
        if src.suffix == '.ko':
            install(src, 'modules/' + dest.name)
        else:
            tool = {'.xz': 'xz', '.gz': 'gzip', '.zst': 'zstd'}[src.suffix]
            with dest.open('xb') as out:
                checked(tool, '-dc', src, stdout=out)
        ordered.append(name)

    add('zfs')
    (root / 'init.modules').write_text(''.join(f'/modules/{n}.ko\n' for n in ordered))
    for name in ('workload', 'stamp'):
        checked('cc', '-static', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', HERE / f'{name}.c', '-o', root / 'bin' / name)
    archive = opts.artifacts / 'root.cpio'
    with archive.open('xb') as out:
        checked('cpio', '--null', '--quiet', '-o', '-H', 'newc', cwd=root, stdout=out,
                input=b''.join(os.fsencode(str(p.relative_to(root))) + b'\0' for p in sorted(root.rglob('*'))))
    checked('gzip', '-1', archive)
    return archive.with_suffix('.cpio.gz')


def boot(opts, archive, disk, log, arm, phase, turns, trace=False):
    args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2', '-m', '2048',
            '-nodefaults', '-no-user-config', '-no-reboot', '-display', 'none', '-nic', 'none', '-monitor', 'none',
            '-serial', 'stdio', '-kernel', opts.kernel, '-initrd', archive, '-append',
            f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 bench_arm={arm} bench_phase={phase} bench_turns={turns} bench_trace={int(trace)}',
            '-drive', f'if=none,id=member,file={disk},format=raw,cache=none,werror=report,discard=ignore', '-device', 'virtio-blk-pci,drive=member']
    with log.open('xb') as out:
        checked(*args, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, timeout=165)
    text = log.read_text(errors='replace')
    if 'BENCH-OK' not in text.splitlines() or 'BENCH-FAIL' in text or 'Kernel panic' in text:
        raise RuntimeError(f'{log}:\n{text[-10000:]}')
    return text


def timed_row(text, arm, turns):
    samples = [list(map(int, row.split())) for row in re.findall(r'^BENCH-TURN ([ 0-9]+)$', text, re.M)]
    assert [row[0] for row in samples] == list(range(1, turns + 1))
    assert all(len(row) == 7 and row[1] >= max(row[2:6]) > 0 for row in samples)
    (start, closed), = re.findall(r'^BENCH-BOUNDS (\d+) (\d+)$', text, re.M)
    begin, = re.findall(r'^BENCH-SETTLE-begin (\d+)$', text, re.M)
    end, = re.findall(r'^BENCH-SETTLE-end (\d+)$', text, re.M)
    start, closed, begin, end = map(int, (start, closed, begin, end))
    assert end >= begin >= closed >= samples[-1][-1] > start
    before, after = [list(map(int, row.split())) for row in
                     re.findall(r'^BENCH-IO-(?:before|after) +([ 0-9]+)$', text, re.M)]
    assert len(before) == len(after) == 17 and all(after[i] >= before[i] for i in (0, 2, 4, 6, 15))
    assert after[6] > before[6] and after[15] > before[15], (before, after)
    p95 = {f'{label}_p95_ms': sorted(row[i] for row in samples)[math.ceil(.95 * turns) - 1] / 1e6
           for i, label in enumerate(('cycle', 'mkdir', 'alpha', 'beta', 'syncfs'), 1)}
    result = dict(read_sectors=after[2] - before[2], write_sectors=after[6] - before[6],
                  flushes=after[15] - before[15], settled_s=(end - start) / 1e9,
                  app_close_s=(closed - start) / 1e9, final_settle_s=(end - begin) / 1e9,
                  useful_mib_s=turns * .25 * 1e9 / (end - start), **p95)
    if arm != 'zfs':
        (old, new), = re.findall(r'^BENCH-SELECT (\d+) (\d+)$', text, re.M)
        result['selections'] = int(new) - int(old)
        assert result['selections'] == turns * (3 if arm == 'eager' else 1), result
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('binaries', 'kernel', 'busybox', 'userspace', 'modules', 'artifacts'):
        parser.add_argument(key, type=Path)
    parser.add_argument('--mode', choices=('smoke', 'matrix'), required=True)
    parser.add_argument('--arena-phases', action='store_true', help='pair buffered runs with tracing off/on')
    opts = parser.parse_args()
    assert os.geteuid() == 0 and Path('/dev/kvm').is_char_device()
    opts.artifacts.mkdir(mode=0o700)
    print(json.dumps({path.name: image_hash(path) for path in
                      (*sorted(opts.binaries.glob('tidefs-arena-*')), opts.kernel, opts.busybox)}), flush=True)
    archive = make_initrd(opts)
    print(json.dumps({'initrd_sha256': image_hash(archive), 'modules': str(opts.modules),
                      'userspace': str(opts.userspace)}), flush=True)
    turns = 1 if opts.mode == 'smoke' else 64
    rounds = [[(arm, False) for arm in arms] for arms in ROUNDS]
    if opts.arena_phases:
        pair = [('buffered', False), ('buffered', True)]
        rounds = [pair, pair[::-1], pair, pair[::-1]]
    for r, arms in enumerate(rounds[:1] if opts.mode == 'smoke' else rounds):
        for arm, trace in arms:
            name = ('phase-on' if trace else 'phase-off') if opts.arena_phases else arm
            disk = opts.artifacts / f'{r}-{name}.member'
            with disk.open('xb') as f:
                os.posix_fallocate(f.fileno(), 0, 2 << 30)
                part = struct.pack('<B3sB3sII', 0, b'\0'*3, 0x83, b'\0'*3, START_SECTOR, SECTORS)
                f.write(bytes(446) + part + bytes(48) + b'\x55\xaa')
                f.flush()
                os.fsync(f.fileno())
            if arm != 'zfs':
                assert disk.is_file() and not disk.is_symlink() and disk.stat().st_nlink == 1
                checked('/usr/sbin/mkfs.ext4', '-qF', '-b', '4096', '-E',
                        f'offset={START_SECTOR * 512},lazy_itable_init=0,lazy_journal_init=0', disk, str(SECTORS // 8))
                assert disk.stat().st_size == 2 << 30
            live = boot(opts, archive, disk, disk.with_suffix('.run'), arm, 'run', turns, trace=trace)
            row = timed_row(live, arm, turns)
            if opts.arena_phases:
                left, right = map(int, re.search(r'^BENCH-BOUNDS (\d+) (\d+)$', live, re.M).groups())
                times = re.findall(r'^ARENA-PHASE (\d+) [a-z-]+$', live, re.M)
                count = sum(left <= int(t) <= right for t in times)
                assert count == (42 * turns if trace else 0), (disk, count)
                row['trace'] = trace
            if turns == 1 and arm == 'buffered':
                assert 'BENCH-BARRIER' in live.splitlines()
            cold = boot(opts, archive, disk, disk.with_suffix('.cold'), arm, 'cold', turns)
            if arm == 'zfs':
                assert cold.splitlines().count('BENCH-EXACT') == 2, cold[-8000:]
                assert 'errors: No known data errors' in cold and 'with 0 errors' in cold, cold[-8000:]
            else:
                assert {'BENCH-EXACT', 'BENCH-RETAINED'}.issubset(cold.splitlines()), cold[-8000:]
            print(json.dumps(row | {'round': r, 'arm': arm, 'turns': turns, 'verified': True}), flush=True)
            disk.unlink()


if __name__ == '__main__':
    main()
