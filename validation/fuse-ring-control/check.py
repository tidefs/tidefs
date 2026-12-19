#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure buffered reads served by either transport of the same libfuse daemon."""

import argparse
import json
from pathlib import Path
import os
import subprocess as sp
import tempfile
from time import monotonic, monotonic_ns, sleep

PAYLOAD = bytes((i * 13 + i // 257) & 255 for i in range(128 << 10))


def reads(root, count):
    report = {}
    with (root / 'payload').open('rb', buffering=0) as f:
        fd = f.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        for width in (4096, len(PAYLOAD)):
            samples = []
            for i in range(count):
                offset = (i % 32) * width if width == 4096 else 0
                os.posix_fadvise(fd, offset, width, os.POSIX_FADV_DONTNEED)
                began = monotonic_ns()
                got = os.pread(fd, width, offset)
                samples.append(monotonic_ns() - began)
                assert got == PAYLOAD[offset:offset+width], (i, width)
            samples.sort()
            report[str(width)] = dict(p50_ns=samples[len(samples)//2], p95_ns=samples[(95*len(samples)-1)//100])
    return report


def mounted(root):
    return sp.run(['mountpoint', '-q', '--nofollow', root], timeout=3).returncode == 0


def cpu():
    with open('/proc/stat') as stats:
        label, *fields = stats.readline().split()
    assert label == 'cpu'
    ticks = list(map(int, fields[:8]))
    return sum(ticks), ticks[7]


def resources(pid):
    with open(f'/proc/{pid}/status') as status:
        fields = dict(line.split(':', 1) for line in status)
    return dict(threads=int(fields['Threads']), rss_kib=int(fields['VmRSS'].split()[0]),
                peak_virtual_kib=int(fields['VmPeak'].split()[0]))


def arm(binary, mode, count, work, load=reads, expected_releases=1):
    with tempfile.TemporaryDirectory(dir=work, prefix='mount-') as name:
        root = Path(name)
        opts = ['-o', 'ro,default_permissions,noatime']
        if mode == 'ring':
            opts += ['-o', 'io_uring,io_uring_q_depth=2']
        with sp.Popen([binary, '-f', *opts, root], stdout=sp.PIPE, stderr=sp.PIPE) as daemon:
            try:
                until = monotonic() + 6
                while not mounted(root):
                    if daemon.poll() is not None:
                        raise RuntimeError(daemon.communicate())
                    assert monotonic() < until, root
                    sleep(.02)
                ticks, steal = cpu()
                report = load(root, count)
                after_ticks, after_steal = cpu()
                report.update(guest_cpu_ticks=after_ticks-ticks, guest_steal_ticks=after_steal-steal,
                              **resources(daemon.pid))
            finally:
                if mounted(root):
                    sp.run(['umount', '--no-canonicalize', root], check=True, timeout=5)
                try:
                    out, err = daemon.communicate(timeout=6)
                except TimeoutError:
                    daemon.kill()
                    out, err = daemon.communicate(timeout=5)
                    raise RuntimeError(('daemon did not exit after unmount', out, err))
            assert daemon.returncode == 0, (out, err, daemon.returncode)
            assert not mounted(root)
            stats = json.loads(out)
            assert stats['capable'], (stats, err)
            assert stats['reply_errors'] == 0, (stats, err)
            assert stats['classic_reads'] + stats['ring_reads'] == 2 * count, (stats, err)
            assert stats['classic_releases'] + stats['ring_releases'] == expected_releases, (stats, err)
            report.update(mode=mode, **stats, stderr=err.decode(errors='replace'))
            print(json.dumps(report), flush=True)
            assert stats['ring_reads'] == (2 * count if mode == 'ring' else 0), (stats, err)


if __name__ == '__main__':
    p = argparse.ArgumentParser()
    p.add_argument('binary', type=Path)
    p.add_argument('work', type=Path)
    p.add_argument('--count', default=256, type=int)
    p.add_argument('--reverse', action='store_true')
    p.add_argument('--pairs', default=1, type=int, choices=range(1, 5))
    args = p.parse_args()
    assert __debug__ and args.count >= 32
    binary = args.binary.resolve(strict=True)
    work = args.work.resolve(strict=True)
    for pair in range(args.pairs):
        order = ('ring', 'classic') if bool(pair % 2) != args.reverse else ('classic', 'ring')
        for mode in order:
            arm(binary, mode, args.count, work)
