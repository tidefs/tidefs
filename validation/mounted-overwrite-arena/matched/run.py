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
ROUNDS = [('two', 'four', 'zfs'), ('four', 'zfs', 'two'), ('zfs', 'two', 'four')]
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
        checked('cc', '-static', '-pthread', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', HERE / f'{name}.c', '-o', root / 'bin' / name)
    if opts.mode in ('cuts', 'successor', 'pipe-smoke', 'pipe-matrix', 'pipe-census'):
        checked('cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror', HERE / 'cut.c',
                '-o', root / 'bin/arena-cut.so', '-ldl')
    archive = opts.artifacts / 'root.cpio'
    with archive.open('xb') as out:
        checked('cpio', '--null', '--quiet', '-o', '-H', 'newc', cwd=root, stdout=out,
                input=b''.join(os.fsencode(str(p.relative_to(root))) + b'\0' for p in sorted(root.rglob('*'))))
    checked('gzip', '-1', archive)
    return archive.with_suffix('.cpio.gz')


def boot(opts, archive, disk, log, arm, phase, turns, active, cut="none"):
    args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2', '-m', '2048',
            '-nodefaults', '-no-user-config', '-no-reboot', '-display', 'none', '-nic', 'none', '-monitor', 'none',
            '-serial', 'stdio', '-kernel', opts.kernel, '-initrd', archive, '-append',
            f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 bench_arm={arm} bench_phase={phase} bench_turns={turns} bench_active={active} bench_cut={cut}',
            '-drive', f'if=none,id=member,file={disk},format=raw,cache=none,werror=report,discard=ignore', '-device', 'virtio-blk-pci,drive=member']
    with log.open('xb') as out:
        checked(*args, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, timeout=165)
    text = log.read_text(errors='replace')
    if 'BENCH-OK' not in text.splitlines() or 'BENCH-FAIL' in text or 'Kernel panic' in text:
        raise RuntimeError(f'{log}:\n{text[-10000:]}')
    return text


def timed_row(text, arm, turns, active):
    samples = [list(map(int, row.split())) for row in re.findall(r'^BENCH-TURN ([ 0-9]+)$', text, re.M)]
    assert [row[0] for row in samples] == list(range(1, turns + 1))
    assert all(len(row) == 6 and row[1] >= max(row[2:5]) > 0 for row in samples)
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
           for i, label in enumerate(('cycle', 'mkdir', 'writes', 'syncfs'), 1)}
    result = dict(read_sectors=after[2] - before[2], write_sectors=after[6] - before[6],
                  flushes=after[15] - before[15], settled_s=(end - start) / 1e9,
                  app_close_s=(closed - start) / 1e9, final_settle_s=(end - begin) / 1e9,
                  useful_mib_s=turns * active * .125 * 1e9 / (end - start), **p95)
    retries, = re.findall(r'^BENCH-RETRIES (\d+)$', text, re.M)
    result['eagain'] = int(retries)
    if arm != 'zfs':
        (old, new), = re.findall(r'^BENCH-SELECT (\d+) (\d+)$', text, re.M)
        result['selections'] = int(new) - int(old)
        assert result['selections'] == turns * (2 if arm == 'two' and active == 4 else 1), result
    return result


def create_disk(disk, arm):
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


def verify_cuts(opts, archive):
    for cut in ('witness', 'one-normal'):
        disk = opts.artifacts / f'{cut}.member'
        create_disk(disk, 'four')
        live = boot(opts, archive, disk, disk.with_suffix('.run'), 'four', 'cut', 1, 4, cut)
        initial, = map(int, re.findall(rf'^BENCH-CUT {cut} (\d+)$', live, re.M))
        observed = [tuple(map(int, row)) for row in re.findall(r'^BENCH-COPIES (\d+) (\d+) (\d+)$', live, re.M)]
        expected = 0 if cut == 'witness' else 1
        normals = (initial, initial) if not expected else (
            (initial, initial + 1) if (initial + 1) & 1 else (initial + 1, initial))
        assert observed == [(*normals, initial + 1)] * 2, (cut, observed)
        cold = boot(opts, archive, disk, disk.with_suffix('.cold'), 'four', 'cold', expected, 4)
        assert {'BENCH-EXACT', 'BENCH-RETAINED'}.issubset(cold.splitlines()), cold[-8000:]
        print(json.dumps({'cut': cut, 'exact_turn': expected, 'copies': observed[0], 'retained': True}), flush=True)
        disk.unlink()


def verify_successor(opts, archive):
    for phase, arm, saved in [('control', 'four', 3), ('order', 'next', 3), ('cut', 'next', 0)]:
        disk = opts.artifacts / f'{phase}.member'
        create_disk(disk, arm)
        live = boot(opts, archive, disk, disk.with_suffix('.run'), arm, f'successor-{phase}', 1, 4)
        copies = [tuple(map(int, row.split())) for row in re.findall(r'^BENCH-COPIES (.*)$', live, re.M)]
        a, b, witness = copies[0]
        assert a == b and witness == a + 1, copies
        if phase != 'control':
            assert 'BENCH-HIDDEN' in live.splitlines()
        if phase == 'cut':
            assert copies == [(a, b, witness)] * 2
        if phase == 'order':
            assert 'BENCH-OLD-SYNC' in live.splitlines()
        cold = boot(opts, archive, disk, disk.with_suffix('.cold'), arm, 'successor-cold', saved, 4)
        assert {'BENCH-EXACT', 'BENCH-RETAINED'}.issubset(cold.splitlines())
        print(json.dumps(dict(phase=phase, arm=arm, copies=copies, exact_cold=saved)), flush=True)
        disk.unlink()


def steal_ticks():
    fields = Path('/proc/stat').read_text().splitlines()[0].split()
    assert fields[0] == 'cpu' and len(fields) >= 9
    ticks = list(map(int, fields[1:9]))
    return ticks[7], sum(ticks)


def pipeline_row(text, arm, turns, active, census):
    pairs = [list(map(int, x.split())) for x in re.findall(r'^BENCH-PAIR ([ 0-9]+)$', text, re.M)]
    assert [row[0] for row in pairs] == list(range(1, turns + 1))
    for _, a, end, offer, wrote, b, done, _ in pairs:
        assert 0 < a < end <= done
        if active == 2:
            assert 0 < offer < wrote <= b < done and end <= b
        else:
            assert (offer, wrote, b) == (0, 0, 0)
    (start, closed), = re.findall(r'^BENCH-BOUNDS (\d+) (\d+)$', text, re.M)
    begin, = re.findall(r'^BENCH-SETTLE-begin (\d+)$', text, re.M)
    end, = re.findall(r'^BENCH-SETTLE-end (\d+)$', text, re.M)
    start, closed, begin, end = map(int, (start, closed, begin, end))
    assert end >= begin >= closed >= pairs[-1][6] > start
    before, after = [list(map(int, x.split())) for x in
                     re.findall(r'^BENCH-IO-(?:before|after) +([ 0-9]+)$', text, re.M)]
    assert len(before) == len(after) == 17 and after[6] > before[6] and after[15] > before[15]
    rank = math.ceil(.95 * turns) - 1
    result = dict(settled_s=(end - start) / 1e9, app_close_s=(closed - start) / 1e9,
                  final_settle_s=(end - begin) / 1e9, useful_mib_s=turns * active * .125 * 1e9 / (end - start),
                  first_sync_p95_ms=sorted(x[2] - x[1] for x in pairs)[rank] / 1e6,
                  eagain=sum(x[-1] for x in pairs), write_sectors=after[6] - before[6],
                  read_sectors=after[2] - before[2], flushes=after[15] - before[15])
    if active == 2:
        result.update(second_sync_p95_ms=sorted(x[6] - x[5] for x in pairs)[rank] / 1e6,
                      offers_during_first=sum(x[1] <= x[3] < x[2] for x in pairs))
    if census:
        number_rows = lambda pattern: [tuple(map(int, x.split())) for x in re.findall(pattern, text, re.M)]
        bodies = sorted(number_rows(r'^BENCH-BODY (\d+ \d+ \d+)$'))
        assert [i for i, _, _ in bodies] == list(range(1, turns + 1)), bodies
        # Writable mount selects its epoch before the workload starts.
        normals = [(a, b) for a, b in number_rows(r'^BENCH-NORMAL (\d+ \d+)$')
                   if start <= a <= b <= closed]
        assert len(normals) == 2 * turns, normals
        before, during, after = 0, 0, 0
        for pair, (i, began, finished), first, second in zip(pairs, bodies, normals[::2], normals[1::2]):
            assert pair[0] == i and pair[3] <= began <= finished <= pair[4], (pair, began, finished)
            assert pair[1] <= first[0] <= first[1] <= pair[2], (pair, first)
            assert pair[5] <= second[0] <= second[1] <= pair[6], (pair, second)
            before += finished < first[0]
            during += first[0] <= finished <= first[1]
            after += finished > first[1]
        result.update(body_before_normal_flush=before, body_during_normal_flush=during,
                      body_after_normal_flush=after)
    if arm != 'zfs':
        (old, new), = re.findall(r'^BENCH-SELECT (\d+) (\d+)$', text, re.M)
        debt, = re.findall(r'^BENCH-DEBT (\d+ \d+ \d+)$', text, re.M)
        result.update(selections=int(new)-int(old), debt=list(map(int, debt.split())))
        assert sum(result['debt']) == 16 and result['debt'][1] == 4
        result['equal_selections'] = result['selections'] == turns * (2 if active == 2 else 1)
    return result


def pipeline_trials(opts, archive):
    rotated = [('four', 'next', 'zfs'), ('next', 'zfs', 'four'), ('zfs', 'four', 'next')]
    if opts.mode == 'pipe-smoke':
        runs = [('smoke', arm, 2, 1, False) for arm in rotated[0]]
        runs += [('smoke', 'next', 2, 1, True), ('smoke', 'four', 4, 1, False)]
    elif opts.mode == 'pipe-census':
        runs = [(r, arm, 2, 32, True) for r, arms in enumerate((('four', 'next'), ('next', 'four'), ('four', 'next'))) for arm in arms]
    else:
        runs = [(r, arm, 2, 32, False) for r, arms in enumerate(rotated) for arm in arms]
        runs += [('census', arm, 2, 32, True) for arm in ('four', 'next')]
        runs += [('control', arm, active, 16, False) for active in (1, 4) for arm in ('four', 'next')]
    for r, arm, active, turns, census in runs:
        disk = opts.artifacts / f'{r}-{arm}-{active}-{int(census)}.member'
        create_disk(disk, arm)
        steal0, total0 = steal_ticks()
        live = boot(opts, archive, disk, disk.with_suffix('.run'), arm, 'census' if census else 'pipeline', turns, active)
        steal1, total1 = steal_ticks()
        row = pipeline_row(live, arm, turns, active, census)
        cold = boot(opts, archive, disk, disk.with_suffix('.cold'), arm, 'pipeline-cold', turns, active)
        if arm == 'zfs':
            assert cold.splitlines().count('BENCH-EXACT') == 2, cold[-8000:]
            assert 'errors: No known data errors' in cold and 'with 0 errors' in cold, cold[-8000:]
        else:
            assert {'BENCH-EXACT', 'BENCH-RETAINED'}.issubset(cold.splitlines()), cold[-8000:]
        print(json.dumps(row | dict(round=r, arm=arm, active=active, turns=turns, census=census,
                                   steal_pct=100*(steal1-steal0)/(total1-total0), verified=True)), flush=True)
        disk.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('binaries', 'kernel', 'busybox', 'userspace', 'modules', 'artifacts'):
        parser.add_argument(key, type=Path)
    parser.add_argument('--mode', choices=('smoke', 'matrix', 'cuts', 'successor', 'pipe-smoke', 'pipe-matrix', 'pipe-census'), required=True)
    parser.add_argument('--active', type=int, choices=(1, 4), required=True)
    opts = parser.parse_args()
    assert os.geteuid() == 0 and Path('/dev/kvm').is_char_device()
    opts.artifacts.mkdir(mode=0o700)
    print(json.dumps({path.name: image_hash(path) for path in
                      (*sorted(opts.binaries.glob('tidefs-arena-*')), opts.kernel, opts.busybox)}), flush=True)
    archive = make_initrd(opts)
    print(json.dumps({'initrd_sha256': image_hash(archive), 'modules': str(opts.modules),
                      'userspace': str(opts.userspace)}), flush=True)
    if opts.mode in ('pipe-smoke', 'pipe-matrix', 'pipe-census'):
        assert opts.active == 4  # Individual runs select their work shape.
        pipeline_trials(opts, archive)
        return
    if opts.mode == 'successor':
        assert opts.active == 4
        verify_successor(opts, archive)
        return
    if opts.mode == 'cuts':
        assert opts.active == 4
        verify_cuts(opts, archive)
        return
    turns = 1 if opts.mode == 'smoke' else 64
    for r, arms in enumerate(ROUNDS[:1] if opts.mode == 'smoke' else ROUNDS):
        for arm in arms:
            disk = opts.artifacts / f'{r}-{arm}.member'
            create_disk(disk, arm)
            live = boot(opts, archive, disk, disk.with_suffix('.run'), arm, 'run', turns, opts.active)
            row = timed_row(live, arm, turns, opts.active)
            if turns == 1 and arm != 'zfs':
                assert 'BENCH-BARRIER' in live.splitlines()
            cold = boot(opts, archive, disk, disk.with_suffix('.cold'), arm, 'cold', turns, opts.active)
            if arm == 'zfs':
                assert cold.splitlines().count('BENCH-EXACT') == 2, cold[-8000:]
                assert 'errors: No known data errors' in cold and 'with 0 errors' in cold, cold[-8000:]
            else:
                assert {'BENCH-EXACT', 'BENCH-RETAINED'}.issubset(cold.splitlines()), cold[-8000:]
            print(json.dumps(row | {'round': r, 'arm': arm, 'turns': turns, 'active': opts.active, 'verified': True}), flush=True)
            disk.unlink()


if __name__ == '__main__':
    main()
