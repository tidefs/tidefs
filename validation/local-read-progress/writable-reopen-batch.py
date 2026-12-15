#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure application batching and Linux readahead on writable TideFS reopens."""

import argparse
from collections import Counter
from contextlib import ExitStack, contextmanager
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import tempfile
from time import monotonic_ns, sleep

spec = importlib.util.spec_from_file_location('reopen', Path(__file__).with_name('writable-reopen-stages.py'))
reopen = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reopen)
reference = reopen.reference
workload = reopen.workload
PAGE = reference.PAGE
START = min(reference.OFFSETS)
SPAN = len(reference.OFFSETS) * PAGE
CASES = ('page-random', 'page-default', 'page-sequential', 'range-random')
ADVICE = {'page-random': os.POSIX_FADV_RANDOM, 'page-sequential': os.POSIX_FADV_SEQUENTIAL,
          'range-random': os.POSIX_FADV_RANDOM}
STATS = ('hits', 'hit_bytes', 'misses', 'window_hits', 'window_hit_bytes', 'window_fills',
         'window_refreshes', 'window_refresh_bytes')


@contextmanager
def tracing():
    trace = reopen.TRACE / f'tidefs-reopen-batch-{os.getpid()}'
    trace.mkdir()
    try:
        (trace / 'tracing_on').write_text('0\n')
        (trace / 'trace_clock').write_text('mono\n')
        (trace / 'buffer_size_kb').write_text('512\n')
        for name in ('fuse_request_send', 'fuse_request_end'):
            (trace / 'events' / 'fuse' / name / 'enable').write_text('1\n')
        yield trace
    finally:
        trace.rmdir()


def trace_requests(trace):
    raw = (trace / 'trace').read_text()
    counts = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    events = reopen.stage.EVENT.findall(raw)
    assert counts and int(counts[1]) == int(counts[2]) == len(events), raw[:1024]
    sends, ends, connections = {}, {}, set()
    for tid, _, _, event, extra in events:
        req = reopen.stage.REQUEST.fullmatch(extra.strip())
        assert req and event in ('fuse_request_send', 'fuse_request_end'), (event, extra)
        key = req[1], req[2]
        if event == 'fuse_request_send':
            info = reopen.SEND.fullmatch(req[3])
            assert info and key not in sends, extra
            sends[key] = info[1]
            if info[1] == 'FUSE_OPEN' and int(tid) == os.getpid():
                connections.add(key[0])
        else:
            info = re.fullmatch(r'len (\d+) error (-?\d+)', req[3])
            assert info and key not in ends, extra
            ends[key] = int(info[1]), int(info[2])
    # Use the caller's opens to identify the connection. Count READs on
    # that connection regardless of which thread submitted readahead.
    conn, = connections
    requests = {key: op for key, op in sends.items() if key[0] == conn}
    opcodes = Counter(requests.values())
    assert opcodes['FUSE_OPEN'] == 2, opcodes
    reads = [key for key, op in requests.items() if op == 'FUSE_READ']
    assert all(ends.get(key, (0, -1))[1] == 0 for key in reads), (reads, ends)
    # The FUSE response includes a 16-byte out header.
    sizes = Counter(ends[key][0] - 16 for key in reads)
    assert sizes and all(size > 0 and size % PAGE == 0 for size in sizes), sizes
    return dict(fuse_reads=len(reads), fuse_payload=sum(size * count for size, count in sizes.items()),
                fuse_read_sizes=dict(sizes))


def stats(pool):
    status = pool.status()
    report = status['mounted_read_cache']
    assert status['mounted_cache_host_admission'] == 'reserved', status
    assert report['sampling']['sampled_mounts'] == 1 and report['sampling']['unavailable_mounts'] == 0, report
    return {key: report['activity'][key] for key in STATS}


def sample(trace, path, mode, body, traced):
    stride = SPAN if mode == 'range-random' else PAGE
    requests = [(offset, body[offset:offset + stride]) for offset in range(START, START + SPAN, stride)]
    control = trace / 'tracing_on'
    (trace / 'trace').write_text('')
    total_reads_ns = 0
    if traced:
        control.write_text('1\n')
    try:
        started = monotonic_ns()
        for _ in range(2):
            with path.open('rb', buffering=0) as reader:
                fd = reader.fileno()
                if mode in ADVICE:
                    os.posix_fadvise(fd, 0, 0, ADVICE[mode])
                for offset, expected in requests:
                    tick = monotonic_ns()
                    result = os.pread(fd, stride, offset)
                    total_reads_ns += monotonic_ns() - tick
                    assert result == expected, (mode, offset, len(result))
        total_ns = monotonic_ns() - started
        if traced:
            # Include completions of speculative reads issued before the
            # last close, without adding the wait to the timed cycle.
            sleep(.025)
    finally:
        control.write_text('0\n')
    row = dict(preads=2 * len(requests), preads_ns=total_reads_ns, cycle_ns=total_ns)
    if traced:
        row.update(trace_requests(trace))
    return row


def run_case(pool, trace, path, mode, traced, seed):
    body = random.Random(420).randbytes(1 << 20)
    rng = random.Random(seed)
    with path.open('xb', buffering=0) as writer:
        assert writer.write(body) == len(body)
        os.fsync(writer.fileno())
    with path.open('r+b', buffering=0) as writer:
        for _ in range(3):
            with reference.open_reader(path) as reader:
                reference.read_pass(reader, body)
        before = stats(pool)
        epochs = []
        for epoch in range(reference.EPOCHS):
            offset = reference.OFFSETS[(epoch * 7) % len(reference.OFFSETS)] + 29
            data = rng.randbytes(8)
            end = offset + len(data)
            assert body[offset:end] != data
            assert os.pwrite(writer.fileno(), data, offset) == len(data)
            os.fsync(writer.fileno())
            body = body[:offset] + data + body[end:]
            epochs.append(sample(trace, path, mode, body, traced))
        after = stats(pool)
        activity = {key: after[key] - before[key] for key in STATS}
        if traced:
            assert sum(epoch['fuse_reads'] for epoch in epochs) == activity['hits'] + activity['misses'], activity
        if mode in ('page-random', 'range-random'):
            assert activity['window_refreshes'] == reference.EPOCHS, activity
            assert activity['window_refresh_bytes'] == 8 * reference.EPOCHS, activity
    return body, epochs, activity


def trial(cli, scratch, rounds):
    workload.require_private_runtime()
    workload.configure('one')
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    with tempfile.TemporaryDirectory(prefix='writable-reopen-batch-', dir=scratch) as root, ExitStack() as cleanup:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        cleanup.callback(pool.close)
        pool.seed()
        pool.mount('writable', '--options', 'noatime')
        assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        with tracing() as trace:
            outputs = []
            for i in range(rounds):
                for mode in CASES[i % len(CASES):] + CASES[:i % len(CASES)]:
                    for traced in (False, True) if i % 2 == 0 else (True, False):
                        name = f'{i}-{mode}-{traced}'
                        body, epochs, activity = run_case(pool, trace, pool.mnt / name, mode, traced, 421 + i)
                        outputs.append((name, body))
                        print(json.dumps(dict(round=i, mode=mode, traced=traced, epochs=epochs,
                                              owner_activity=activity)), flush=True)
        pool.export()
        pool.mount('verify', '--read-only')
        reference.verify(pool.mnt, outputs)
        pool.export()
        print(json.dumps(dict(verified_files=len(outputs))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 5), default=2)
    args = parser.parse_args()
    assert __debug__
    trial(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
