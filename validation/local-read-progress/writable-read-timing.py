#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a preopened direct reader with disjoint durable writes on one mount."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import hashlib
import json
from math import ceil
import mmap
import os
from pathlib import Path
import secrets
import subprocess as sp
import sys
import tempfile
from threading import Barrier
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, mounted, require_private_runtime

CHUNK = 128 << 10
READ = 2 * CHUNK
GUARD = hashlib.shake_256(b'writable completion timing guard').digest(8 * CHUNK)
ORIGINAL = hashlib.shake_256(b'writable completion timing original').digest(16 * CHUNK)
CHANGES = hashlib.shake_256(b'writable completion timing changes').digest(len(ORIGINAL))
READS = 192
PERIOD_NS = 5_000_000
MEMBER_BYTES = 1 << 30


def command(*args):
    p = sp.run(args, text=True, capture_output=True, timeout=60)
    assert p.returncode == 0, (args, p.stdout, p.stderr)
    return p.stdout.strip()


def cpu_ticks():
    return [int(value) for value in Path('/proc/stat').read_text().splitlines()[0].split()[1:9]]


def p95(samples):
    return sorted(samples)[ceil(len(samples) * .95) - 1] / 1e6 if samples else None


def measure(point, mixed):
    gate = Barrier(3 if mixed else 2)
    start = time.monotonic_ns() + 100_000_000

    def pause(at):
        wait = at - time.monotonic_ns()
        if wait > 0:
            time.sleep(wait / 1e9)

    def reader(fd):
        samples = []
        with mmap.mmap(-1, READ) as buf:
            gate.wait(timeout=5)
            for i in range(READS):
                offered = start + i * PERIOD_NS
                pause(offered)
                issued = time.monotonic_ns()
                offset = (i % (len(GUARD) // READ)) * READ
                assert os.preadv(fd, [buf], offset) == READ
                finished = time.monotonic_ns()
                assert buf[:] == GUARD[offset:offset + READ]
                samples.append([offered - start, issued - start, finished - start])
        return samples

    def writer(fd):
        samples = []
        gate.wait(timeout=5)
        pause(start)
        for offset in range(0, len(CHANGES), CHUNK):
            begin = time.monotonic_ns()
            assert os.pwrite(fd, CHANGES[offset:offset + CHUNK], offset) == CHUNK
            written = time.monotonic_ns()
            os.fsync(fd)
            samples.append([begin - start, written - start, time.monotonic_ns() - start])
        return samples

    with ExitStack() as cleanup:
        read_fd = os.open(point / 'guard', os.O_RDONLY | os.O_DIRECT)
        cleanup.callback(os.close, read_fd)
        if mixed:
            write_fd = os.open(point / 'writer', os.O_RDWR)
            cleanup.callback(os.close, write_fd)
        before = cpu_ticks()
        with ThreadPoolExecutor(max_workers=2) as threads:
            read = threads.submit(reader, read_fd)
            write = threads.submit(writer, write_fd) if mixed else None
            gate.wait(timeout=5)
            reads = read.result(timeout=30)
            writes = write.result(timeout=30) if write else []
        ticks = [a - b for a, b in zip(cpu_ticks(), before)]
    wall_ns = max(reads[-1][-1], writes[-1][-1] if writes else 0)
    overlap = [last - issued for _, issued, last in reads
               if any(first <= issued < end for first, _, end in writes)]
    return {
        'read_p95_ms': p95([last - issued for _, issued, last in reads]),
        'read_offer_p95_ms': p95([last - offered for offered, _, last in reads]),
        'read_deadline_misses': sum(last - offered > PERIOD_NS for offered, _, last in reads),
        'read_overlap_p95_ms': p95(overlap), 'read_overlap_count': len(overlap),
        'writes_ms_p95': p95([last - begin for begin, _, last in writes]),
        'fsyncs_ms_p95': p95([last - written for _, written, last in writes]),
        'durable_write_mib_s': (len(CHANGES) / 2**20 * 1e9 / writes[-1][-1]) if writes else None,
        'complete_mib_s': (len(reads)*READ + len(writes)*CHUNK) / 2**20 * 1e9 / wall_ns,
        'elapsed_ms': wall_ns / 1e6, 'steal_pct': 100 * ticks[7] / max(1, sum(ticks)),
        'reads_ns': reads, 'writes_ns': writes,
    }


def seed(point):
    for name, body in (('guard', GUARD), ('writer', ORIGINAL)):
        with (point / name).open('xb', buffering=0) as f:
            assert f.write(body) == len(body)
            os.fsync(f.fileno())
    fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def verify(point, mixed):
    assert (point / 'guard').read_bytes() == GUARD
    assert (point / 'writer').read_bytes() == (CHANGES if mixed else ORIGINAL)


@contextmanager
def tidefs(cli, work):
    pool = Pool(cli, work / 'pool', b's')
    pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
    try:
        with pool.member.open('xb') as f:
            f.truncate(MEMBER_BYTES)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        seed(pool.mnt)
        pool.export()
        pool.mount('measure', '--options', 'noatime', '--active-worker-limit', '3')
        yield pool.mnt, pool
    finally:
        pool.close()


@contextmanager
def zfs(work):
    assert not command('zpool', 'list', '-H', '-o', 'name')
    assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
    assert Path('/sys/module/zfs/parameters/zfs_dio_enabled').read_text().strip() == '1'
    name = 'qread' + secrets.token_hex(4)
    member = work / 'member'
    with member.open('xb') as f:
        f.truncate(MEMBER_BYTES)
    point = work / 'mount'
    point.mkdir()
    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
            '-O', 'atime=off', '-O', 'compression=off', '-O', 'checksum=blake3',
            '-O', 'recordsize=128K', '-O', 'sync=standard', name, member)
    try:
        seed(point)
        command('zpool', 'export', name)
        command('zpool', 'import', '-d', member, '-o', 'cachefile=none', name)
        assert mounted(point)
        yield point, (name, member)
    finally:
        if name in command('zpool', 'list', '-H', '-o', 'name').splitlines():
            command('zpool', 'export', name)
    assert not command('zpool', 'list', '-H', '-o', 'name')


def zfs_direct_read_bytes(pool):
    with Path('/proc/spl/kstat/zfs', pool, 'iostats').open() as stats:
        value, = (int(row.split()[2]) for row in stats if row.split()[0:1] == ['direct_read_bytes'])
    return value


def run(cli, scratch, load):
    require_private_runtime()
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    mixed = load == 'mixed'
    with tempfile.TemporaryDirectory(prefix='writable-read-timing-', dir=scratch) as root:
        ctx = tidefs(cli, Path(root)) if cli else zfs(Path(root))
        with ctx as (point, owner):
            before = None if cli else zfs_direct_read_bytes(owner[0])
            result = measure(point, mixed)
            if before is not None:
                result['zfs_direct_read_bytes'] = zfs_direct_read_bytes(owner[0]) - before
                assert result['zfs_direct_read_bytes'] == READS * READ, result
            if cli:
                history = owner.status()['mounted_read_cache']
                assert history['history']['fixed_reads_pending'] == 0
                result['deferred_reads'] = history['activity']['fixed_reads_deferred']
                assert result['deferred_reads'] > 0, history
                owner.export()
                owner.mount('verify', '--read-only')
                verify(point, mixed)
                owner.export()
            else:
                name, member = owner
                command('zpool', 'export', name)
                command('zpool', 'import', '-d', member, '-o', 'cachefile=none', '-o', 'readonly=on', name)
                verify(point, mixed)
        result.update(load=load, exact_reopen=True)
        print(json.dumps(result), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('carrier')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('load', choices=['read', 'mixed'])
    args = parser.parse_args()
    cli = None if args.carrier == 'zfs' else Path(args.carrier).resolve(strict=True)
    run(cli, args.scratch.resolve(strict=True), args.load)
