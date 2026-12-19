#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare ordinary application syncfs on one disposable raw virtio member."""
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
ROUNDS = [
    ('plain', 'reuse', 'zfs', 'cached', 'cached-reuse'),
    ('reuse', 'cached-reuse', 'plain', 'zfs', 'cached'),
    ('zfs', 'cached', 'cached-reuse', 'reuse', 'plain'),
]


def checked(*argv, **kw):
    return sp.run(argv, check=True, **kw)


def image_hash(path):
    with path.open('rb') as binary:
        return hashlib.file_digest(binary, 'sha256').hexdigest()


def make_initrd(opts):
    root = opts.artifacts / 'initrd'
    for sub in ('bin', 'dev', 'etc', 'mnt', 'modules', 'proc', 'run', 'sys', 'tmp'):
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
    binary(opts.cli, 'tidefsctl')
    if not opts.mode.startswith('tidefs-'):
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
    checked('cc', '-shared', '-fPIC', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', HERE / 'observer.c', '-o', root / 'fault.so', '-ldl')
    archive = opts.artifacts / 'root.cpio'
    with archive.open('xb') as out:
        checked('cpio', '--null', '--quiet', '-o', '-H', 'newc', cwd=root, stdout=out,
                input=b''.join(os.fsencode(str(p.relative_to(root))) + b'\0' for p in sorted(root.rglob('*'))))
    checked('gzip', '-1', archive)
    return archive.with_suffix('.cpio.gz')


def boot(opts, archive, disk, log, arm, phase, trace):
    args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2', '-m', '2048',
            '-nodefaults', '-no-user-config', '-no-reboot', '-display', 'none', '-nic', 'none', '-monitor', 'none',
            '-serial', 'stdio', '-kernel', opts.kernel, '-initrd', archive, '-append',
            f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 bench_arm={arm} bench_phase={phase} bench_trace={int(trace)}',
            '-drive', f'if=none,id=member,file={disk},format=raw,cache=none,werror=report', '-device', 'virtio-blk-pci,drive=member']
    with log.open('xb') as out:
        checked(*args, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, timeout=165)
    text = log.read_text(errors='replace')
    if 'BENCH-OK' not in text.splitlines() or 'BENCH-FAIL' in text or 'Kernel panic' in text:
        raise RuntimeError(f'{log}:\n{text[-10000:]}')
    return text


def check_trace(text):
    req = re.findall(r'^FUSE-DEVICE-REQUEST (\d+) (\d+)$', text, re.M)
    res = re.findall(r'^FUSE-DEVICE-REPLY (\d+) (-?\d+)$', text, re.M)
    ids = [u for u, op in req if op == '50']
    selected = set(ids)
    assert len(selected) == len(ids) == 64, ids
    assert sorted(u for u, err in res if u in selected and err == '0') == sorted(ids), res
    assert all(err == '0' for u, err in res if u in selected), res
    member = re.findall(r'^SYNCFS-MEMBER-(FDATASYNC|FSYNC) (\d+) (-?\d+)$', text, re.M)
    assert all(u in selected and ret == '0' for _, u, ret in member), member
    assert {u for _, u, _ in member} == selected, member
    return {f'{kind}_in_opcode50': sum(op == kind for op, _, _ in member) for kind in ('FSYNC', 'FDATASYNC')}


def timed_row(text):
    turns = [(int(t), int(c), int(s)) for t, c, s in re.findall(r'^BENCH-TURN (\d+) (\d+) (\d+)$', text, re.M)]
    assert [n for n, _, _ in turns] == list(range(1, 65)) and all(c >= s > 0 for _, c, s in turns)
    (start, closed), = re.findall(r'^BENCH-BOUNDS (\d+) (\d+)$', text, re.M)
    begin, = re.findall(r'^BENCH-SETTLE-begin (\d+)$', text, re.M)
    end, = re.findall(r'^BENCH-SETTLE-end (\d+)$', text, re.M)
    start, closed, begin, end = map(int, (start, closed, begin, end))
    assert end >= begin >= closed > start
    before, after = [list(map(int, row.split())) for row in
                     re.findall(r'^BENCH-IO-(?:before|after) +([ 0-9]+)$', text, re.M)]
    assert len(before) == len(after) == 17 and all(after[i] >= before[i] for i in (2, 6, 15))
    return dict(read_sectors=after[2] - before[2], write_sectors=after[6] - before[6],
                flushes=after[15] - before[15], settled_s=(end - start) / 1e9, app_close_s=(closed - start) / 1e9,
                final_settle_s=(end - begin) / 1e9, useful_mib_s=8 * 1e9 / (end - start),
                cycle_p95_ms=sorted(c for _, c, _ in turns)[math.ceil(.95 * 64) - 1] / 1e6,
                syncfs_p95_ms=sorted(s for _, _, s in turns)[math.ceil(.95 * 64) - 1] / 1e6)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for k in ('cli', 'kernel', 'busybox', 'userspace', 'modules', 'artifacts'):
        parser.add_argument(k, type=Path)
    parser.add_argument('--mode', choices=('smoke', 'matrix', 'trace', 'tidefs-smoke', 'tidefs-trace'), required=True)
    opts = parser.parse_args()
    assert os.geteuid() == 0 and Path('/dev/kvm').is_char_device()
    opts.artifacts.mkdir(mode=0o700)
    print(json.dumps({f'{label}_sha256': image_hash(getattr(opts, label)) for label in ('cli', 'kernel', 'busybox')}), flush=True)
    archive = make_initrd(opts)
    print(json.dumps({'initrd_sha256': image_hash(archive), 'modules': str(opts.modules), 'userspace': str(opts.userspace)}), flush=True)
    trace = opts.mode.endswith('trace')
    schedule = ROUNDS if opts.mode == 'matrix' else [ROUNDS[0]]
    if trace or opts.mode == 'tidefs-smoke':
        schedule = [tuple(arm for arm in schedule[0] if arm != 'zfs')]
    for r, arms in enumerate(schedule):
        for arm in arms:
            disk = opts.artifacts / f'{r}-{arm}.member'
            with disk.open('xb') as f:
                os.posix_fallocate(f.fileno(), 0, 2 << 30)
                # Identical DOS partition geometry for both file systems. OpenZFS
                # must not receive a whole disk it can repartition on its own.
                part = struct.pack('<B3sB3sII', 0, b'\0'*3, 0x83, b'\0'*3, 2048, 4190208)
                f.write(bytes(446) + part + bytes(48) + b'\x55\xaa')
                f.flush()
                os.fsync(f.fileno())
            log = disk.with_suffix('.run')
            live = boot(opts, archive, disk, log, arm, 'run', trace)
            row = dict(round=r, arm=arm)
            if trace:
                row.update(check_trace(live))
            else:
                result = timed_row(live)
                if opts.mode == 'matrix':
                    row.update(result)
            cold = boot(opts, archive, disk, disk.with_suffix('.cold'), arm, 'cold', False)
            assert 'BENCH-EXACT' in cold.splitlines()
            assert re.findall('^BENCH-INODE (.+)$', cold, re.M) == re.findall('^BENCH-INODE (.+)$', live, re.M)
            if arm == 'zfs':
                assert 'errors: No known data errors' in cold and 'with 0 errors' in cold, cold[-8000:]
            else:
                assert re.search(r'"pass"\s*:\s*true', cold), cold[-8000:]
            print(json.dumps(row | {'verified': True, 'scrub': True}), flush=True)
            disk.unlink()


if __name__ == '__main__':
    main()
