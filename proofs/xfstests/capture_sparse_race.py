#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Bounded companions on an owned real mount, not pinned-row verdicts."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import ctypes
import errno
import mmap
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading


KIB = 1024
FALLOC_FL_COLLAPSE_RANGE = 0x08
FALLOCATE = ctypes.CDLL(None, use_errno=True).fallocate64
FALLOCATE.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64)


def collapse(fd):
    if FALLOCATE(fd, FALLOC_FL_COLLAPSE_RANGE, 0, 16 * KIB) == 0:
        return 0
    return ctypes.get_errno()


def verify(oracle, *args):
    subprocess.run([oracle, *map(str, args)], check=True, timeout=20)


def race(root, oracle, supported):
    support = str(supported).lower()
    path = root / 'race'
    with path.open('xb+', buffering=0) as f:
        fd = f.fileno()
        os.ftruncate(fd, 100 * KIB)
        for k in range(7 if supported else 1):
            verify(oracle, 'race', support, os.fstat(fd).st_size, path)
            result = collapse(fd)
            expected = (0 if k < 6 else errno.EINVAL) if supported else errno.EOPNOTSUPP
            offset = 16 * (k + int(result == 0))
            size = os.fstat(fd).st_size
            if result != expected or size != (100 - offset) * KIB:
                raise AssertionError((k, result, expected, size))
        verify(oracle, 'race', support, os.fstat(fd).st_size, path)
        os.ftruncate(fd, 0)
        barrier = threading.Barrier(8, timeout=10)

        def worker(n):
            counts, sizes = Counter(), set()
            with path.open('r+b', buffering=0) as own:
                local = own.fileno()
                barrier.wait()
                for _ in range(125):
                    if n % 2 == 0:
                        os.ftruncate(local, 100 * KIB)
                        result = collapse(local)
                        if result not in ({0, errno.EINVAL} if supported else {errno.EOPNOTSUPP}):
                            raise AssertionError(f'unexpected collapse result {result}')
                        counts[result] += 1
                    else:
                        os.ftruncate(local, 0)
                        counts['clear'] += 1
                    sizes.add(os.fstat(local).st_size)
            return counts, sizes

        total, observed = Counter(), set()
        with ThreadPoolExecutor(max_workers=8) as pool:
            for counts, sizes in pool.map(worker, range(8)):
                total.update(counts)
                observed.update(sizes)
        for size in observed:
            verify(oracle, 'size', support, size)
        size = os.fstat(fd).st_size
        if total['clear'] != 500 or total.total() != 1000:
            raise AssertionError(total)
        verify(oracle, 'race', support, size, path)
        if supported and not total[0]:
            raise AssertionError('no collapse admitted under interleaving')
        print(f'072: collapse_supported={supported} concurrent_receipts={dict(total)} final_eof={size}', flush=True)


def make_image(path, bs, size, child, index, round_no, sparse, mapped, sync):
    fd = os.open(path, os.O_CREAT | os.O_TRUNC | os.O_RDWR | (os.O_SYNC if sync else 0), 0o600)
    try:
        stride = 2 if sparse else 1
        if mapped:
            os.ftruncate(fd, size)
            with mmap.mmap(fd, size, access=mmap.ACCESS_WRITE) as image:
                for block in range(0, size // bs, stride):
                    image[block * bs:(block + 1) * bs] = bytes([(round_no + child + index + block) % 256]) * bs
                if sync:
                    image.flush()
        else:
            for block in range(0, size // bs, stride):
                buf = bytes([(round_no + child + index + block) % 256]) * bs
                if os.pwrite(fd, buf, block * bs) != bs:
                    raise IOError(f'short pwrite at block {block}')
    finally:
        os.close(fd)


def fstest(root, oracle, helper, trace_dir, profile):
    if profile == 'strict':
        path = root / 'mapped-control'
        control = b'\xa5' * (4 * KIB)
        path.write_bytes(control)
        with path.open('r+b') as f:
            try:
                with mmap.mmap(f.fileno(), len(control), access=mmap.ACCESS_WRITE):
                    raise AssertionError('strict shared writable mmap succeeded')
            except OSError as err:
                if err.errno != errno.ENODEV:
                    raise
        if path.read_bytes() != control:
            raise AssertionError('strict mmap refusal changed the file')
        print('074: strict shared writable mmap returned ENODEV; control bytes unchanged', flush=True)

    # The five pinned flag groups, with bounded sizes, rounds, and file counts.
    for group, (bs, children, count, sparse, mapped, sync) in enumerate([
        (1024, 1, 1, False, False, False), (8192, 1, 1, False, True, False),
        (512, 3, 2, True, False, False), (512, 3, 2, True, True, False),
        (512, 3, 2, True, True, True),
    ]):
        if mapped and profile == 'strict':
            continue
        size = 128 * KIB
        output = root / f'pinned-{group}'
        output.mkdir()
        trace = trace_dir / f'group-{group}.trace'
        flags = [flag for on, flag in [(sparse, '-F'), (mapped, '-m'), (sync, '-S')] if on]
        cmd = [helper, '-p', output, '-n', str(children), '-f', str(count), '-s', str(size),
               '-b', str(bs), '-l', '2', *flags]
        result = subprocess.run(['strace', '-f', '-e', 'trace=exit_group', '-o', trace, *cmd],
                                capture_output=True, text=True, timeout=75)
        trace_text = trace.read_text()
        (trace_dir / f'group-{group}.stdout').write_text(result.stdout)
        (trace_dir / f'group-{group}.stderr').write_text(result.stderr)
        result.check_returncode()
        done = sorted(int(n) for n in re.findall(r'^Child (\d+) cleaning up ', result.stdout, re.M))
        exits = re.findall(r'^\s*(\d+)\s+\+\+\+ exited with 0 \+\+\+$', trace_text, re.M)
        if result.stderr or done != list(range(children)) or len(set(exits)) != children + 1 or list(output.iterdir()):
            raise AssertionError((group, result.stderr, done, exits, trace_text))
        if any(f'Child {child} loop {r}\n' not in result.stdout for child in range(children) for r in range(2)):
            raise AssertionError(result.stdout)
        print(f'074: group={group} pinned helper checked files; {children} child exits independently observed', flush=True)

        # Keep files after generation, unlike fstest. Verify every byte of
        # each independently keyed image, including holes and EOF.
        paths = {(c, i): root / f'{group}-child-{c}-file-{i}' for c in range(children) for i in range(count)}
        for path in paths.values():
            path.write_bytes(b'\xa5' * size)
        if len({path.stat().st_ino for path in paths.values()}) != len(paths):
            raise AssertionError('distinct child/file names share an inode')
        with ThreadPoolExecutor(max_workers=children) as pool:
            for r in range(2):
                jobs = [pool.submit(make_image, path, bs, size, c, i, r, sparse, mapped, sync)
                        for (c, i), path in paths.items()]
                for job in jobs:
                    job.result()
                for (c, i), path in reversed(list(paths.items())):
                    verify(oracle, 'fstest', str(mapped).lower(), str(sparse).lower(), size // (2 * bs), bs, r, c, i, path)
        print(f'074: group={group} verified exact bytes/EOF across {2 * len(paths)} images', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('profile', choices=('strict', 'writeback', 'ext4'))
    parser.add_argument('scratch_mount', type=Path)
    parser.add_argument('oracle', type=Path)
    parser.add_argument('fstest', type=Path)
    parser.add_argument('evidence', type=Path)
    args = parser.parse_args()
    fs = subprocess.check_output(['findmnt', '-nro', 'FSTYPE', '-M', args.scratch_mount], text=True).strip()
    if fs != ('ext4' if args.profile == 'ext4' else 'fuse'):
        parser.error(f'unexpected mount type {fs}')
    args.evidence.mkdir(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='sparse-race-', dir=args.scratch_mount) as directory:
        root = Path(directory)
        race(root, args.oracle, args.profile == 'ext4')
        fstest(root, args.oracle, args.fstest, args.evidence, args.profile)


if __name__ == '__main__':
    main()
