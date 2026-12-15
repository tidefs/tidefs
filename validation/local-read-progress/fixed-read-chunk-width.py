#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare content chunk widths on the same local read-only owner path."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack, nullcontext
import json
import os
from pathlib import Path
import random
import re
import signal
import subprocess as sp
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime

PAGE, REGION, BATCH = 4096, 128 << 10, 256 << 10
REGIONS = 128
WIDTHS = (128 << 10, 64 << 10, 32 << 10)
MODES = ('sparse', 'mixed', 'stream')
HOT = random.Random(420).randbytes(3600)


@contextmanager
def trace_member(pool, path):
    """Count positional/read calls to the exact fixture member, outside timing."""
    with path.with_suffix('.err').open('wb') as err:
        tracer = sp.Popen(['strace', '-f', '-qq', '-s', '0', '-e',
                           'trace=read,readv,pread64,preadv,preadv2',
                           '-P', pool.member, '-o', path, '-p', str(pool.owner.pid)], stderr=err)
        try:
            deadline = time.monotonic() + 10
            status = Path(f'/proc/{pool.owner.pid}/status')
            while tracer.poll() is None and time.monotonic() < deadline:
                match = re.search(r'^TracerPid:\s*(\d+)$', status.read_text(), re.M)
                if match and int(match[1]) == tracer.pid:
                    break
                time.sleep(.025)
            else:
                raise AssertionError(path.with_suffix('.err').read_text())
            yield
        finally:
            attached = tracer.poll() is None
            if attached:
                tracer.send_signal(signal.SIGINT)
            code = tracer.wait(timeout=10)
            assert attached and code in (0, -signal.SIGINT), (code, path.with_suffix('.err').read_text())


def member_counts(path):
    counts = {}
    for line in path.read_text().splitlines():
        if '<unfinished ...>' in line:
            continue
        match = re.match(r'^\d+\s+(?:<\.\.\. (\w+) resumed>|(\w+)\().* = (-?\d+)(?:\s|$)', line)
        assert match, line
        size = int(match[3])
        assert size > 0, line
        counts[size] = counts.get(size, 0) + 1
    assert counts, path
    return dict(member_calls=sum(counts.values()), member_returned_bytes=sum(k * v for k, v in counts.items()),
                member_return_sizes=counts)


def measure(pool, body, offsets, mode, trace):
    assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
    mixed = mode == 'mixed'
    size = BATCH if mode == 'stream' else PAGE
    pairs = threading.Barrier(2, timeout=15) if mixed else None
    scan, warm = [], []
    with ExitStack() as stack:
        cold = stack.enter_context((pool.mnt / 'cold').open('rb', buffering=0)).fileno()
        hot = stack.enter_context(pool.file.open('rb', buffering=0)).fileno()
        for fd in (cold, hot):
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        assert os.pread(hot, PAGE, 0) == HOT
        before = pool.activity()

        def scan_cold():
            try:
                for offset in offsets:
                    if pairs:
                        pairs.wait()
                    start = time.monotonic_ns()
                    data = os.pread(cold, size, offset)
                    scan.append(time.monotonic_ns() - start)
                    assert data == body[offset:offset + size], (offset, len(data), size)
            except BaseException:
                if pairs:
                    pairs.abort()
                raise

        def read_warm():
            try:
                for _ in offsets:
                    os.posix_fadvise(hot, 0, PAGE, os.POSIX_FADV_DONTNEED)
                    pairs.wait()
                    start = time.monotonic_ns()
                    data = os.pread(hot, PAGE, 0)
                    warm.append(time.monotonic_ns() - start)
                    assert data == HOT
            except BaseException:
                pairs.abort()
                raise

        with trace_member(pool, trace) if trace else nullcontext():
            start = time.monotonic_ns()
            if pairs:
                with ThreadPoolExecutor(max_workers=2) as threads:
                    runs = (threads.submit(scan_cold), threads.submit(read_warm))
                    for run in runs:
                        run.result()
            else:
                scan_cold()
            elapsed = time.monotonic_ns() - start

        after = pool.status()['mounted_read_cache']
        assert after['history']['fixed_reads_pending'] == after['history']['pending_fills'] == 0, after
        misses = after['activity']['misses'] - before['misses']
        # Linux can split large buffered reads before the owner's probe.
        assert len(offsets) <= misses <= len(offsets) * (size // PAGE), after
        assert after['activity']['hits'] - before['hits'] == (len(offsets) if mixed else 0), after
        assert after['activity']['fills'] == before['fills'], after
        assert after['activity'].get('forward_fill_attempts', 0) == before.get('forward_fill_attempts', 0), after
        workers = after['activity']['fixed_reads_deferred'] - before['fixed_reads_deferred']
        if mode == 'sparse':
            assert workers == 0, after
        elif mode == 'stream':
            assert 0 <= workers <= misses, after
        else:
            assert workers > 0, after
        assert os.pread(cold, size, len(body) - 97) == body[-97:]
        assert os.pread(cold, size, len(body)) == b''

    def p95(values):
        return sorted(values)[(95 * len(values) - 1) // 100]

    out = dict(requests=len(offsets), reply_bytes=len(offsets) * size, owner_misses=misses, workers=workers)
    if trace:
        out.update(member_counts(trace))
    else:
        out.update(elapsed_ns=elapsed, scan_p95_ns=p95(scan), warm_p95_ns=p95(warm) if warm else None)
    return out


def main(args):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE and 1 <= args.rounds <= 9
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    body = random.Random(421).randbytes(REGIONS * REGION + 97)
    stream = range(0, REGIONS * REGION, BATCH)
    with tempfile.TemporaryDirectory(prefix='fixed-read-chunk-width-', dir=args.scratch) as root, ExitStack() as stack:
        work = Path(root)
        pools = {}
        for width in WIDTHS:
            pool = Pool(args.cli, work / str(width), b's')
            stack.callback(pool.close)
            pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(width)
            pool.payload = HOT
            pool.seed()
            pool.mount('populate')
            with (pool.mnt / 'cold').open('xb', buffering=0) as writer:
                for start in range(0, len(body), 1 << 20):
                    payload = body[start:start + (1 << 20)]
                    assert writer.write(payload) == len(payload)
                os.fsync(writer.fileno())
            pool.export()
            # Reopen using the default so a recorded chunk width, rather
            # than the read process environment, selects the chunk layout.
            pool.env.pop('TIDEFS_CONTENT_CHUNK_SIZE')
            pools[width] = pool

        for trial in range(1 if args.trace else args.rounds):
            sparse = [i * REGION + PAGE for i in range(REGIONS)]
            random.Random(422 + trial).shuffle(sparse)
            modes = (args.mode,) if args.mode else MODES[trial % 3:] + MODES[:trial % 3]
            for i, mode in enumerate(modes):
                pivot = (trial + i) % len(WIDTHS)
                widths = WIDTHS[pivot:] + WIDTHS[:pivot]
                for width in widths if trial % 2 == 0 else reversed(widths):
                    pool = pools[width]
                    name = f'{trial}-{mode}'
                    pool.mount(name, '--read-only', '--active-worker-limit', '3')
                    try:
                        trace = work / f'{width}-{mode}.trace' if args.trace else None
                        result = measure(pool, body, stream if mode == 'stream' else sparse, mode, trace)
                        print(json.dumps(dict(width_kib=width // 1024, mode=mode, round=trial, **result)), flush=True)
                    finally:
                        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, default=6)
    parser.add_argument('--mode', choices=MODES)
    parser.add_argument('--trace', action='store_true', help='count exact member read calls, without timing')
    args = parser.parse_args()
    args.cli = args.cli.resolve(strict=True)
    args.scratch = args.scratch.resolve(strict=True)
    main(args)
