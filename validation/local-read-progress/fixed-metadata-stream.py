#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a continuous exact getxattr stream beside a fixed buffered scan."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import signal
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime

PAGE, REGION, COUNT = 4096, 128 << 10, 128
ATTR_NAME = 'user.tidefs-test'
ATTR_VALUE = b'metadata beside a sparse scan'


def percentile(samples, p):
    return sorted(samples)[(p * len(samples) - 1) // 100]


def measure(pool, body, offsets, rate):
    period = 1_000_000_000 // rate if rate else None
    epoch = scan_end = None

    def set_epoch():
        nonlocal epoch
        epoch = time.monotonic_ns()

    assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
    with ExitStack() as stack:
        cold = stack.enter_context((pool.mnt / 'cold').open('rb', buffering=0)).fileno()
        hot = stack.enter_context(pool.file.open('rb', buffering=0)).fileno()
        for fd in (cold, hot):
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        assert os.pread(hot, PAGE, 0) == pool.payload
        before = pool.activity()
        start = threading.Barrier(2, action=set_epoch, timeout=15)
        finished = threading.Event()
        scan_samples, metadata_samples, scheduled_samples = [], [], []

        def scan():
            nonlocal scan_end
            start.wait()
            began = time.monotonic_ns()
            try:
                for offset in offsets:
                    tick = time.monotonic_ns()
                    data = os.pread(cold, PAGE, offset)
                    scan_samples.append(time.monotonic_ns() - tick)
                    assert data == body[offset:offset + PAGE]
            finally:
                scan_end = time.monotonic_ns()
                finished.set()
            return scan_end - began

        def metadata():
            try:
                # Give each run the same successful value reply before the
                # two loops begin. This does not read or discard file data.
                assert os.getxattr(hot, ATTR_NAME) == ATTR_VALUE
                start.wait()
                began = time.monotonic_ns()
                slot = epoch
                while not finished.is_set():
                    tick = time.monotonic_ns()
                    if period:
                        if tick < slot:
                            finished.wait((slot - tick) / 1e9)
                            continue
                        # Keep at most one synchronous request in flight.
                        # Skip elapsed slots rather than issuing a burst.
                        slot += ((tick - slot) // period) * period
                    if scan_end is not None:
                        break
                    value = os.getxattr(hot, ATTR_NAME)
                    done = time.monotonic_ns()
                    assert value == ATTR_VALUE
                    metadata_samples.append(done - tick)
                    if period:
                        scheduled_samples.append(done - slot)
                        slot += period
                return time.monotonic_ns() - began
            except BaseException:
                start.abort()
                raise

        with ThreadPoolExecutor(max_workers=2) as threads:
            sparse = threads.submit(scan)
            attrs = threads.submit(metadata)
            scan_ns = sparse.result()
            metadata_ns = attrs.result()
        assert len(scan_samples) == len(offsets) and metadata_samples
        # This reread is not timed. No data-cache hit should have primed
        # dispatch while the metadata reader owned the warm descriptor.
        assert os.pread(hot, PAGE, 0) == pool.payload
        status = pool.status()
        report = status['mounted_read_cache']
        activity = {k: v - before[k] for k, v in report['activity'].items() if v != before[k]}
        assert activity.get('hits', 0) == 0 and activity['misses'] == len(offsets), activity
        assert not activity.get('fills', 0) and report['history']['fixed_reads_pending'] == 0, report
        deferred = activity.get('fixed_reads_deferred', 0)
        manifest = status['mounted_direct_manifest_cache']['pool']
        filled = int(deferred > 0)
        assert (manifest['fills'], manifest['hits'], manifest['misses']) == (filled, deferred - filled, filled), manifest
        assert manifest['retained_entries'] == filled and not manifest['budget_refusals'], manifest
        assert os.pread(cold, PAGE, len(body) - 97) == body[-97:]
        assert os.pread(cold, PAGE, len(body)) == b''
    assert pool.status()['mounted_direct_manifest_cache']['pool']['retained_entries'] == 0
    result = dict(scan_ms=scan_ns / 1e6, scan_mib_s=len(offsets) * PAGE * 1e9 / (scan_ns * (1 << 20)),
                  scan_p95_us=percentile(scan_samples, 95) / 1000, metadata_count=len(metadata_samples),
                  metadata_per_s=len(metadata_samples) * 1e9 / metadata_ns,
                  metadata_p95_us=percentile(metadata_samples, 95) / 1000,
                  metadata_p99_us=percentile(metadata_samples, 99) / 1000, deferred=deferred)
    if period:
        offered = (scan_end - epoch + period - 1) // period
        assert 0 < len(scheduled_samples) == len(metadata_samples) <= offered
        result.update(metadata_rate=rate, offered_slots=offered, missed_slots=offered - len(metadata_samples),
                      within_slot=sum(delay <= period for delay in scheduled_samples),
                      scheduled_p95_us=percentile(scheduled_samples, 95) / 1000)
    return result


def main(args):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE and 1 <= args.rounds <= 12
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    arms = [('before', args.original), ('after', args.candidate)]
    if args.reverse:
        arms.reverse()
    body = random.Random(421).randbytes(COUNT * REGION)
    with tempfile.TemporaryDirectory(prefix='fixed-metadata-stream-', dir=args.scratch) as root, ExitStack() as stack:
        pools = {}
        for width in (32, 128):
            pool = Pool(args.original, Path(root) / str(width), b's')
            stack.callback(pool.close)
            pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(width << 10)
            pool.payload = random.Random(420).randbytes(3600)
            pool.seed()
            pool.mount('populate')
            os.setxattr(pool.file, ATTR_NAME, ATTR_VALUE)
            with (pool.mnt / 'cold').open('xb', buffering=0) as writer:
                for at in range(0, len(body), 1 << 20):
                    buf = body[at:at + (1 << 20)]
                    assert writer.write(buf) == len(buf)
                os.fsync(writer.fileno())
            pool.export()
            del pool.env['TIDEFS_CONTENT_CHUNK_SIZE']
            pools[width] = pool
        for trial in range(args.rounds):
            order = list(range(COUNT))
            random.Random(422 + trial).shuffle(order)
            offsets = [i * REGION + PAGE for i in order]
            for width in ((32, 128) if trial % 2 == 0 else (128, 32)):
                for label, cli in (arms if trial % 2 == 0 else reversed(arms)):
                    pool = pools[width]
                    pool.cli = cli
                    pool.mount(f'{trial}-{label}', '--read-only', '--active-worker-limit', '3')
                    try:
                        result = measure(pool, body, offsets, args.rate)
                    finally:
                        pool.export()
                    print(json.dumps(dict(width_kib=width, build=label, round=trial, **result)), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('original', type=Path)
    p.add_argument('candidate', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--rate', type=int, help='scheduled metadata requests per second (default: closed loop)')
    p.add_argument('--rounds', type=int, default=8)
    p.add_argument('--reverse', action='store_true', help='start each width with the candidate in the first round')
    args = p.parse_args()
    if args.rate is not None and not 100 <= args.rate <= 10000:
        p.error('--rate must be between 100 and 10000 requests/s')
    for name in ('original', 'candidate', 'scratch'):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    assert __debug__
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    main(args)
