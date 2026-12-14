#!/usr/bin/env python3
"""Measure same-mount buffered hits alongside natural direct reads."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import json
import mmap
import os
from pathlib import Path
import random
import statistics
import subprocess as sp
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "mounted-ram-admission"))
from run import Pool, configure, mounted, require_private_runtime

PAGE = 4096
DIRECT = 256 * 1024
WINDOWS = 64
SMALL = random.Random(420).randbytes(PAGE)
LARGE = random.Random(421).randbytes(DIRECT * WINDOWS)


def zpool(*args):
    p = sp.run(['zpool', *args], text=True, capture_output=True, timeout=30, check=True)
    return p.stdout.strip()


def seed_large(root):
    with (root / 'large').open('xb', buffering=0) as writer:
        for start in range(0, len(LARGE), 1024 * 1024):
            part = LARGE[start:start + 1024 * 1024]
            assert writer.write(part) == len(part)
        os.fsync(writer.fileno())


@contextmanager
def reference(work):
    name = 'qmix' + os.urandom(4).hex()
    root = work / 'zfs'
    root.mkdir()
    member = work / 'member'
    with member.open('xb') as f:
        f.truncate(256 << 20)
    zpool('create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', root,
          '-O', 'atime=off', '-O', 'compression=off', '-O', 'checksum=blake3', name, member)
    try:
        assert mounted(root)
        with (root / 'payload').open('xb', buffering=0) as writer:
            assert writer.write(SMALL) == len(SMALL)
            os.fsync(writer.fileno())
        seed_large(root)
    finally:
        zpool('export', name)
    zpool('import', '-d', member, '-o', 'cachefile=none', name)
    try:
        assert mounted(root)
        yield root
    finally:
        zpool('export', name)


def arc():
    rows = (line.split() for line in Path('/proc/spl/kstat/zfs/arcstats').read_text().splitlines())
    return {row[0]: int(row[2]) for row in rows if row and row[0] in ('demand_data_hits', 'demand_data_misses')}


def sample(spans):
    ordered = sorted(end - begin for begin, end in spans)
    return dict(p50_ns=int(statistics.median(ordered)),
                p95_ns=ordered[(95 * len(ordered) - 1) // 100],
                p99_ns=ordered[(99 * len(ordered) - 1) // 100])


def read_pairs(root, mixed, count):
    pairs = threading.Barrier(2, timeout=10) if mixed else None
    offsets = [(DIRECT * ((17 * i) % WINDOWS)) for i in range(count)]
    with ExitStack() as stack:
        buffered = stack.enter_context((root / 'payload').open('rb', buffering=0)).fileno()
        assert os.pread(buffered, PAGE, 0) == SMALL
        if mixed:
            direct = os.open(root / 'large', os.O_RDONLY | os.O_DIRECT)
            stack.callback(os.close, direct)
            data = stack.enter_context(mmap.mmap(-1, DIRECT))

        def hot():
            spans = []
            try:
                for _ in range(count):
                    os.posix_fadvise(buffered, 0, PAGE, os.POSIX_FADV_DONTNEED)
                    if pairs:
                        pairs.wait()
                    start = time.perf_counter_ns()
                    result = os.pread(buffered, PAGE, 0)
                    spans.append((start, time.perf_counter_ns()))
                    assert result == SMALL
            except BaseException:
                if pairs:
                    pairs.abort()
                raise
            return spans

        def cold():
            spans = []
            try:
                for offset in offsets:
                    pairs.wait()
                    start = time.perf_counter_ns()
                    size = os.preadv(direct, [data], offset)
                    spans.append((start, time.perf_counter_ns()))
                    assert size == DIRECT and data[:] == LARGE[offset:offset + DIRECT]
            except BaseException:
                pairs.abort()
                raise
            return spans

        start = time.perf_counter_ns()
        if pairs:
            with ThreadPoolExecutor(max_workers=2) as threads:
                hot_task, direct_task = threads.submit(hot), threads.submit(cold)
                hot_spans, direct_spans = hot_task.result(), direct_task.result()
        else:
            hot_spans, direct_spans = hot(), []
        elapsed = time.perf_counter_ns() - start
    overlap = sum(max(h0, d0) < min(h1, d1) for (h0, h1), (d0, d1) in zip(hot_spans, direct_spans))
    return dict(buffered=sample(hot_spans), direct=sample(direct_spans) if mixed else None,
                overlap=overlap, elapsed_ns=elapsed, rounds_per_second=round(1e9 * count / elapsed))


def main(cli, scratch, name, count):
    require_private_runtime()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    assert not zpool('list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='mixed-pinned-', dir=scratch) as work, ExitStack() as stack:
        work = Path(work)
        pool = Pool(cli, work / 'tidefs', b'w')
        stack.callback(pool.close)
        pool.payload = SMALL
        pool.seed()
        pool.mount('seed-large')
        seed_large(pool.mnt)
        pool.export()
        pool.mount('mixed', '--options', 'noatime', '--active-worker-limit', '3')
        (work / 'reference').mkdir()
        zfs = stack.enter_context(reference(work / 'reference'))
        for turn, mixed in enumerate((False, True, True, False)):
            paths = [('tidefs', pool.mnt), ('zfs', zfs)]
            for fs, root in paths if turn % 2 == 0 else reversed(paths):
                before = pool.activity() if fs == 'tidefs' else arc()
                result = read_pairs(root, mixed, count)
                after = pool.activity() if fs == 'tidefs' else arc()
                delta = {key: after[key] - value for key, value in before.items()}
                if fs == 'tidefs':
                    assert delta['hits'] in (count, count + 1), delta
                    assert delta['window_hits'] == 0, delta
                    assert delta['fills'] <= 1, delta
                    dispatched = sum(delta[key] for key in (
                        "fixed_reads_deferred", "fixed_reads_inline_busy", "fixed_reads_inline_unavailable",
                    ))
                    assert dispatched == (count if mixed else 0), delta
                    keys = ("hits", "fills", "fixed_reads_deferred",
                            "fixed_reads_inline_busy", "fixed_reads_inline_unavailable")
                    delta = {key: delta[key] for key in keys}
                print(json.dumps(dict(build=name, fs=fs, turn=turn, mixed=mixed, count=count,
                                      **result, activity=delta)), flush=True)
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('name', choices=('before', 'after'))
    parser.add_argument('--count', type=int, default=256)
    args = parser.parse_args()
    assert args.count > 0
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.name, args.count)
