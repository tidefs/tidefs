#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare serial member-shaped writes with separate and per-write sync."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess as sp
import tempfile
import time


def disk_stats(disk):
    fields = disk.read_text().split()
    return {name: int(fields[i]) for name, i in [('writes', 4), ('sectors', 6), ('flushes', 15)]}


def write_at(fd, data, offset, mode):
    if mode == 'range':
        written = os.pwritev(fd, [data], offset, os.RWF_DSYNC)
    else:
        written = os.pwrite(fd, data, offset)
        os.fdatasync(fd)
    if written != len(data):
        raise OSError(f'short positioned write: {written} of {len(data)}')


def compare(scratch, disk, lengths, pair, layout, mode):
    start = (1 << 20) + 1091
    source = hashlib.shake_256(b'positioned-seal-v1').digest(sum(lengths))
    payload = memoryview(source)
    guard = b'unchanged'
    with tempfile.TemporaryDirectory(prefix='positioned-seal-', dir=scratch) as root:
        member = Path(root) / 'member'
        fd = os.open(member, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
        try:
            os.posix_fallocate(fd, 0, 512 << 20)
            end = start + len(payload)
            assert end + len(guard) <= os.fstat(fd).st_size
            assert os.pwrite(fd, guard, start - len(guard)) == len(guard)
            assert os.pwrite(fd, guard, end) == len(guard)
            if layout == 'initialized':
                assert os.pwrite(fd, bytes(len(payload)), start) == len(payload)
            os.fsync(fd)
            before = disk_stats(disk)
            begun = time.monotonic_ns()
            pos = 0
            times = []
            for size in lengths:
                tick = time.monotonic_ns()
                write_at(fd, payload[pos:pos + size], start + pos, mode)
                times.append(time.monotonic_ns() - tick)
                pos += size
            elapsed = time.monotonic_ns() - begun
            after = disk_stats(disk)
            # Keep eviction and verification outside the measured window.
            os.posix_fadvise(fd, 0, end + len(guard), os.POSIX_FADV_DONTNEED)
        finally:
            os.close(fd)
        with member.open('rb', buffering=0) as check:
            check.seek(start - len(guard))
            assert check.read(len(guard)) == guard
            for pos in range(0, len(payload), 1 << 20):
                wanted = payload[pos:pos + (1 << 20)]
                assert check.read(len(wanted)) == wanted
            assert check.read(len(guard)) == guard
        print(json.dumps(dict(pair=pair, layout=layout, mode=mode, operations=len(lengths),
                              bytes=len(payload), seconds=round(elapsed / 1e9, 6),
                              p50_ms=round(statistics.median(times) / 1e6, 6),
                              p95_ms=round(sorted(times)[(len(times) * 95 - 1) // 100] / 1e6, 6),
                              **{key: after[key] - before[key] for key in before})), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('scratch', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('lengths', type=Path, help='one write length per line')
    parser.add_argument('--pairs', type=int, default=6)
    args = parser.parse_args()
    if not args.scratch.is_mount() or not 1 <= args.pairs <= 12:
        parser.error('use a dedicated mounted scratch filesystem and 1–12 pairs')
    lengths = [int(line) for line in args.lengths.read_text().splitlines()]
    if not 1 <= len(lengths) <= 8192 or any(not 1 <= n <= (2 << 20) for n in lengths) or sum(lengths) > (128 << 20):
        parser.error('require 1–8192 write lengths, each at most 2 MiB and totaling at most 128 MiB')
    maj_min = sp.check_output(['findmnt', '-rn', '-M', args.scratch, '-o', 'MAJ:MIN'], text=True).strip()
    source = (Path('/sys/dev/block') / maj_min).resolve(strict=True)
    if (source / 'partition').exists():
        parser.error('use a dedicated whole scratch device to count guest-device flushes')
    disk = source / 'stat'
    for i in range(args.pairs):
        layouts = ['unwritten', 'initialized']
        for layout in layouts[::1 if i % 2 == 0 else -1]:
            modes = ['separate', 'range']
            for mode in modes[::1 if i % 2 == 0 else -1]:
                compare(args.scratch, disk, lengths, i, layout, mode)


if __name__ == '__main__':
    main()
