#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a warm file and a third-file scan on fixed local mounts."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack, nullcontext
import json
import os
from pathlib import Path
import random
import secrets
import subprocess as sp
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime

PAGE, CHUNK = 4096, 128 << 10
HOT = random.Random(420).randbytes(3600)
PARKED = [(f'parked-{i}', random.Random(i).randbytes(CHUNK)) for i in range(2)]


def command(*args):
    return sp.check_output(args, text=True, timeout=60).strip()


def seed(root, files):
    for name, body in files:
        with (root / name).open('xb', buffering=0) as writer:
            for i in range(0, len(body), 1 << 20):
                part = body[i:i + (1 << 20)]
                assert writer.write(part) == len(part)
            os.fsync(writer.fileno())


@contextmanager
def opened_reference(work, files, recordsize=CHUNK):
    name = 'qoverflow' + secrets.token_hex(4)
    root, member = work / 'mnt', work / 'member'
    work.mkdir()
    root.mkdir()
    with member.open('xb') as f:
        f.truncate(256 << 20)
    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', root,
            '-O', 'atime=off', '-O', 'compression=off', '-O', 'checksum=blake3',
            '-O', f'recordsize={recordsize}', name, member)
    assert int(command('zfs', 'get', '-Hp', '-o', 'value', 'recordsize', name)) == recordsize
    try:
        seed(root, [('payload', HOT), *files])
    finally:
        command('zpool', 'export', name)

    @contextmanager
    def mount(_):
        command('zpool', 'import', '-d', member, '-o', 'cachefile=none', '-o', 'readonly=on', name)
        try:
            yield root
        finally:
            command('zpool', 'export', name)

    yield mount


def arc():
    rows = (line.split() for line in Path('/proc/spl/kstat/zfs/arcstats').read_text().splitlines())
    return {row[0]: int(row[2]) for row in rows if row and row[0] in ('demand_data_hits', 'demand_data_misses')}


def p95(spans):
    return sorted(end - begin for begin, end in spans)[(95 * len(spans) - 1) // 100]


def measure(root, pool, body, offsets, mixed, *, reference_counters=arc, parked_files=PARKED,
            discard_warm=True):
    assert os.statvfs(root).f_flag & os.ST_RDONLY
    pairs = threading.Barrier(2, timeout=15) if mixed else None
    scan, warm = [], []
    with ExitStack() as stack:
        cold = stack.enter_context((root / 'cold').open('rb', buffering=0)).fileno()
        hot = stack.enter_context((root / 'payload').open('rb', buffering=0)).fileno()
        for fd in (cold, hot):
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        for name, expected in parked_files:
            parked = stack.enter_context((root / name).open('rb', buffering=0)).fileno()
            os.posix_fadvise(parked, 0, 0, os.POSIX_FADV_RANDOM)
            assert os.pread(parked, CHUNK, 0) == expected
        assert os.pread(hot, PAGE, 0) == HOT
        if pool:
            status = pool.status()
            assert status['mounted_direct_manifest_cache']['pool']['retained_entries'] == len(parked_files), status
        counters = pool.activity if pool else reference_counters
        before = counters()

        def scan_cold():
            try:
                for offset in offsets:
                    if pairs:
                        pairs.wait()
                    start = time.monotonic_ns()
                    data = os.pread(cold, PAGE, offset)
                    scan.append((start, time.monotonic_ns()))
                    assert data == body[offset:offset + PAGE]
            except BaseException:
                if pairs:
                    pairs.abort()
                raise

        def read_warm():
            try:
                for _ in offsets:
                    if discard_warm:
                        os.posix_fadvise(hot, 0, PAGE, os.POSIX_FADV_DONTNEED)
                    pairs.wait()
                    start = time.monotonic_ns()
                    data = os.pread(hot, PAGE, 0)
                    warm.append((start, time.monotonic_ns()))
                    assert data == HOT
            except BaseException:
                pairs.abort()
                raise

        with ThreadPoolExecutor(max_workers=2) if pairs else nullcontext() as threads:
            start = time.monotonic_ns()
            if threads:
                jobs = [threads.submit(scan_cold), threads.submit(read_warm)]
                for job in jobs:
                    job.result()
            else:
                scan_cold()
            elapsed = time.monotonic_ns() - start

        after = counters()
        if pool:
            status = pool.status()
            if parked_files:
                assert status['mounted_direct_manifest_cache']['pool']['retained_entries'] == len(parked_files), status
            assert status['mounted_read_cache']['history']['fixed_reads_pending'] == 0, status
        assert os.pread(cold, PAGE, len(body) - 97) == body[-97:]
        assert os.pread(cold, PAGE, len(body)) == b''
    delta = {key: after[key] - value for key, value in before.items() if after[key] != value}
    if pool:
        assert delta.get('hits', 0) == (len(offsets) if mixed and discard_warm else 0), delta
        assert delta.get('misses', 0) == len(offsets) and not delta.get('fills', 0), delta
    overlap = sum(max(c0, h0) < min(c1, h1) for (c0, c1), (h0, h1) in zip(scan, warm))
    return dict(elapsed_ns=elapsed, cold_mib_s=round(len(offsets) * PAGE * 1e9 / (elapsed * (1 << 20)), 3),
                cold_p95_ns=p95(scan), warm_p95_ns=p95(warm) if warm else None,
                overlap=overlap, activity=delta)


def main(args):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE and 64 <= args.count <= 256 and 1 <= args.rounds <= 9
    assert not command('zpool', 'list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    body = random.Random(421).randbytes(args.count * CHUNK)
    files = [*PARKED, ('cold', body)]
    order = list(range(args.count))
    random.Random(422).shuffle(order)
    offsets = [(chunk * CHUNK) + PAGE for chunk in order]
    with tempfile.TemporaryDirectory(prefix='fixed-overflow-compare-', dir=args.scratch) as root, ExitStack() as stack:
        work = Path(root)
        tide = Pool(args.before, work / 'tidefs', b's')
        stack.callback(tide.close)
        tide.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        tide.payload = HOT
        tide.seed()
        tide.mount('populate')
        seed(tide.mnt, files)
        tide.export()
        zfs = stack.enter_context(opened_reference(work / 'zfs', files))

        @contextmanager
        def mounted_tide(label, phase):
            tide.cli = args.before if label == 'before' else args.after
            tide.mount(phase, '--read-only', '--active-worker-limit', '3')
            try:
                yield tide.mnt
            finally:
                tide.export()

        labels = ('before', 'after', 'openzfs')
        for seq in range(args.rounds):
            for mixed in ((False, True) if seq % 2 == 0 else (True, False)):
                start = (seq + int(mixed)) % len(labels)
                for label in labels[start:] + labels[:start]:
                    phase = f'{seq}-{mixed}-{label}'
                    carrier = zfs(phase) if label == 'openzfs' else mounted_tide(label, phase)
                    with carrier as root:
                        result = measure(root, None if label == 'openzfs' else tide, body, offsets, mixed)
                    deferred = result['activity'].get('fixed_reads_deferred', 0)
                    if label == 'after' and mixed:
                        assert 0 < deferred <= args.count, result
                    else:
                        assert deferred == 0, result
                    print(json.dumps(dict(build=label, mixed=mixed, count=args.count, round=seq,
                                          **result)), flush=True)
        assert not command('zpool', 'list', '-H', '-o', 'name'), 'reference remains imported'


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('before', 'after', 'scratch'):
        p.add_argument(name, type=Path)
    p.add_argument('--rounds', type=int, default=6)
    p.add_argument('--count', type=int, default=128)
    main(p.parse_args())
