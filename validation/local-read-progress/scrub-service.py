#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure paced foreground reads alongside complete mounted content scrubs."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import hashlib
import json
from math import ceil
import mmap
import os
from pathlib import Path
import sys
import tempfile
from threading import Barrier
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime

CHUNK = 128 << 10
READ = 2 * CHUNK
GUARD = hashlib.shake_256(b'writable scrub service guard').digest(8 * CHUNK)
CONTENT = hashlib.shake_256(b'writable scrub service scan').digest(16 * CHUNK)
BLOCKS = 26
WINDOW = 2_000_000_000


def cpu_ticks():
    with open('/proc/stat') as handle:
        return [int(value) for value in handle.readline().split()[1:9]]


def p95_ns(samples):
    return sorted(samples)[ceil(len(samples) * .95) - 1] if samples else None


def measure(pool, fd, load, period):
    gate = Barrier(1 + (load != 'scrub') + (load != 'read'))
    offers = WINDOW // period
    start = time.monotonic_ns() + 100_000_000
    end = start + WINDOW

    def foreground():
        samples = []
        with mmap.mmap(-1, READ) as output:
            gate.wait(timeout=5)
            for i in range(offers):
                offered = start + i * period
                wait = offered - time.monotonic_ns()
                if wait > 0:
                    time.sleep(wait / 1e9)
                issued = time.monotonic_ns()
                offset = (i % (len(GUARD) // READ)) * READ
                assert os.preadv(fd, [output], offset) == READ
                finished = time.monotonic_ns()
                assert output[:] == GUARD[offset:offset + READ]
                samples.append((offered, issued, finished))
        return samples

    def scans():
        gate.wait(timeout=5)
        wait = start - time.monotonic_ns()
        if wait > 0:
            time.sleep(wait / 1e9)
        samples = []
        while (issued := time.monotonic_ns()) < end:
            response = pool.ctl('pool', 'scrub', pool.name, '--json')
            finished = time.monotonic_ns()
            row = json.loads(response)
            assert row['state_source'] == 'live-owner' and row['pass'], row
            assert row['blocks_clean'] == row['blocks_scanned'] == BLOCKS, row
            assert not row['repair_attempted'] and not row['repair_writeback'], row
            samples.append((issued, finished))
        return samples

    with ThreadPoolExecutor(max_workers=2) as workers:
        read = workers.submit(foreground) if load != 'scrub' else None
        scrub = workers.submit(scans) if load != 'read' else None
        before = cpu_ticks()
        gate.wait(timeout=5)
        reads = read.result(timeout=30) if read else []
        scrubbed = scrub.result(timeout=30) if scrub else []
        ticks = [last - first for first, last in zip(before, cpu_ticks())]

    completed_reads = sum(finished <= end for _, _, finished in reads)
    completed_scans = sum(finished <= end for _, finished in scrubbed)
    overlap = sum(any(first <= issued < last for first, last in scrubbed)
                  for _, issued, _ in reads)
    assert (len(reads) == offers if read else not reads) and (completed_scans > 0 if scrub else not scrubbed)
    return {
        'load': load, 'period_ns': period, 'window_ns': WINDOW,
        'offers': len(reads), 'read_bytes_within_window': completed_reads * READ,
        'reads_issued_during_scan_command': overlap,
        'deadline_misses': sum(finished - offered > period for offered, _, finished in reads),
        'offer_p95_ns': p95_ns([finished - offered for offered, _, finished in reads]),
        'syscall_p95_ns': p95_ns([finished - issued for _, issued, finished in reads]),
        'scans_within_window': completed_scans, 'scans_after_window': len(scrubbed) - completed_scans,
        'verified_scrub_blocks_within_window': completed_scans * BLOCKS,
        'scrub_p95_ns': p95_ns([last - first for first, last in scrubbed]),
        'steal_pct': 100 * ticks[7] / max(1, sum(ticks)),
        'reads_ns_from_start': [[value - start for value in row] for row in reads],
        'scans_ns_from_start': [[value - start for value in row] for row in scrubbed],
    }


def trial(cli, scratch, load, period):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='scrub-service-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        paths = ((pool.mnt / 'scan', CONTENT), (pool.mnt / 'guard', GUARD))
        for path, data in paths:
            with path.open('xb', buffering=0) as f:
                assert f.write(data) == len(data)
                os.fsync(f.fileno())
        directory = os.open(pool.mnt, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        pool.export()
        pool.mount('writable', '--options', 'noatime', '--active-worker-limit', '4')
        fd = os.open(pool.mnt / 'guard', os.O_RDONLY | os.O_DIRECT)
        try:
            result = measure(pool, fd, load, period)
        finally:
            os.close(fd)
        pool.kill()
        pool.mount('reopen', '--read-only')
        for path, data in paths:
            assert path.read_bytes() == data
        pool.export()
        result['reopen_exact'] = True
        print(json.dumps(result), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('load', choices=['read', 'scrub', 'mixed'])
    parser.add_argument('period_ms', type=int, choices=[5, 10])
    args = parser.parse_args()
    trial(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.load, args.period_ms * 1_000_000)
