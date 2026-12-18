#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure owner read-cache retention at writable FUSE close."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import re
import tempfile
from time import monotonic, monotonic_ns, sleep

from warm_timing import END, capture, scan, trace_events, tracer

WIDTH = scan.WIDTH
CASES = ('reader', 'clean-writer', 'synced-overwrite', 'synced-resize', 'dirty-overwrite')
RELEASE = re.compile(r'connection (\d+) req (\d+) opcode 18 \(FUSE_RELEASE\) len \d+\s*')
COUNTERS = ('hits', 'misses', 'fills', 'invalidations', 'file_refreshes', 'file_refresh_bytes')


def sample(pool):
    report = pool.status()['mounted_read_cache']
    assert report['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True), report
    return report['retained_bytes'], {k:report['activity'][k] for k in COUNTERS}


def read(fd, expected):
    os.posix_fadvise(fd, 0, len(expected), os.POSIX_FADV_DONTNEED)
    start = monotonic_ns()
    result = os.pread(fd, len(expected) + 1, 0)
    elapsed = monotonic_ns() - start
    assert result == expected, (len(result), len(expected))
    return elapsed


def release_seen(text):
    entries = re.search(r'entries-in-buffer/entries-written: (\d+)/(\d+)', text)
    assert entries and entries[1] == entries[2], 'trace data lost'
    sent, done = set(), set()
    for _, _, event, detail in trace_events(text):
        if event == 'fuse_request_send':
            c, req = RELEASE.fullmatch(detail).groups()
            sent.add((c, req))
        elif event == 'fuse_request_end':
            c, req, length, error = END.fullmatch(detail).groups()
            if (c, req) in sent:
                assert (length, error) == ('16', '0'), detail
                done.add((c, req))
    assert len(sent) <= 1, sent
    return len(done) == 1


def observe(pool, trace, mode, body, expect_retention):
    target = pool.mnt / 'hot'
    fd = os.open(target, os.O_RDONLY if mode == 'reader' else os.O_RDWR)
    try:
        with target.open('rb', buffering=0) as warm:
            os.posix_fadvise(warm.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            read(warm.fileno(), body)
            read(warm.fileno(), body)
        charge, warm = sample(pool)
        assert (warm['hits'], warm['misses'], warm['fills']) == (1, 1, 1), warm
        assert charge > len(body)
        if mode in ('synced-overwrite', 'dirty-overwrite'):
            patch = b'changed!'
            assert body[1023:1031] != patch
            assert os.pwrite(fd, patch, 1023) == len(patch)
            body = body[:1023] + patch + body[1031:]
            if mode == 'synced-overwrite':
                os.fsync(fd)
        elif mode == 'synced-resize':
            body = body[:-4096]
            os.ftruncate(fd, len(body))
            os.fsync(fd)
        before, activity = sample(pool)
        if mode == 'dirty-overwrite':
            # A kernel FLUSH from the warm reader can reach the owner after
            # the overwrite. The candidate may discard its uncertain copy
            # at FLUSH instead of waiting for the writer's RELEASE.
            assert before in (0, charge), (mode, before, charge)
        else:
            assert before == (0 if mode == 'synced-resize' else charge), (mode, before, charge)
        assert activity['file_refreshes'] - warm['file_refreshes'] == int(mode in ('synced-overwrite', 'dirty-overwrite'))
        with capture(trace):
            closing, fd = fd, None
            os.close(closing)
            deadline = monotonic() + 10
            while not release_seen((trace / 'trace').read_text()):
                assert monotonic() < deadline, 'close did not finish in FUSE'
                sleep(.005)
        after, closed = sample(pool)
        keep = mode == 'reader' or (expect_retention and mode in ('clean-writer', 'synced-overwrite'))
        assert after == (charge if keep else 0), (mode, before, after, charge)
        assert closed['invalidations'] - activity['invalidations'] == int(before > 0 and not keep), closed
        with target.open('rb', buffering=0) as reopened:
            os.posix_fadvise(reopened.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            assert os.fstat(reopened.fileno()).st_size == len(body)
            elapsed = read(reopened.fileno(), body)
        _, returned = sample(pool)
        delta = {k:returned[k] - closed[k] for k in COUNTERS}
        assert (delta['hits'], delta['misses'], delta['fills']) == (int(keep), int(not keep), int(not keep)), delta
        return dict(before_close=before, after_close=after, read_ns=elapsed,
                    hits=delta['hits'], misses=delta['misses'], fills=delta['fills']), body
    finally:
        if fd is not None:
            os.close(fd)


def run(cli, scratch, rounds, candidate):
    scan.require_private_runtime()
    scan.configure('one')
    body = scan.data(420)
    with tempfile.TemporaryDirectory(prefix='writer-close-', dir=scratch) as root, ExitStack() as cleanup:
        pool = scan.Pool(cli, Path(root) / 'pool', b'c')
        cleanup.callback(pool.close)
        pool.seed()
        trace = cleanup.enter_context(tracer(False))
        send = trace / 'events' / 'fuse' / 'fuse_request_send' / 'filter'
        send.write_text('opcode == 18\n')
        builds = (('control', cli),) if candidate is None else (('control', cli), ('candidate', candidate))
        for trial in range(rounds):
            for i, mode in enumerate(CASES):
                order = builds if (i + trial) % 2 == 0 else builds[::-1]
                for name, binary in order:
                    pool.cli = binary
                    tag = f'{trial}-{mode}-{name}'
                    pool.mount(tag, '--options', 'noatime')
                    try:
                        with (pool.mnt / 'hot').open('wb', buffering=0) as writer:
                            assert writer.write(body) == len(body)
                            os.fsync(writer.fileno())
                        result, expected = observe(pool, trace, mode, body, name == 'candidate')
                    finally:
                        pool.export()
                    pool.mount(tag + '-verify', '--read-only')
                    try:
                        assert (pool.mnt / 'hot').read_bytes() == expected
                    finally:
                        pool.export()
                    print(json.dumps(dict(trial=trial, mode=mode, build=name, **result)), flush=True)
    print(json.dumps(dict(verified_files=rounds * len(CASES) * len(builds))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--candidate', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds,
        args.candidate.resolve(strict=True) if args.candidate else None)
