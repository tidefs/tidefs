#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare local writer close policies at a full mounted read cache."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import re
import subprocess as sp
import tempfile
from time import monotonic, monotonic_ns, sleep

from warm_timing import capture, scan, summary, tracer, trace_events
from writer_close import END, RELEASE, read

HOT = scan.HOT
COLD = 2 * HOT
WIDTH = scan.WIDTH
ARMS = ('revisit', 'one-pass')
COUNTERS = ('hits', 'misses', 'fills', 'scan_bypasses', 'evictions', 'invalidations',
            'refused_fills', 'file_refreshes', 'file_refresh_bytes')


def close_batch(trace, descriptors):
    with capture(trace):
        start = monotonic_ns()
        for fd in descriptors:
            os.close(fd)
        until = monotonic() + 30
        while True:
            text = (trace / 'trace').read_text()
            entries = re.search(r'entries-in-buffer/entries-written: (\d+)/(\d+)', text)
            assert entries and entries[1] == entries[2], 'trace data lost'
            sent, received = set(), {}
            for _, _, event, detail in trace_events(text):
                if event == 'fuse_request_send':
                    key = RELEASE.fullmatch(detail).groups()
                    assert key not in sent, key
                    sent.add(key)
                elif event == 'fuse_request_end':
                    connection, request, size, error = END.fullmatch(detail).groups()
                    received[connection, request] = size, error
            assert len(sent) <= len(descriptors) and len({c for c, _ in sent}) <= 1, sent
            if len(sent) == len(descriptors) and sent <= received.keys():
                assert all(received[key] == ('16', '0') for key in sent), received
                return monotonic_ns() - start
            assert monotonic() < until, (len(descriptors), len(sent), len(sent & received.keys()))
            sleep(.005)


def sample(pool):
    cache = pool.status()['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True), cache
    charge = cache['retained_bytes']
    resident = cache['residency']
    assert charge <= cache['dataset_limit_bytes'] <= cache['limit_bytes'], cache
    assert charge == resident['whole_file_bytes'] + resident['window_bytes'] + resident['table_bytes'], cache
    assert resident["windows"] == resident['window_bytes'] == 0, cache
    assert resident['whole_file_bytes'] == resident['whole_files'] * WIDTH, cache
    return dict(charge=charge, files=resident['whole_files'], limit=cache['dataset_limit_bytes'],
                activity={key: cache['activity'][key] for key in COUNTERS})


def difference(before, after):
    result = {key: after['activity'][key] - before['activity'][key] for key in COUNTERS}
    assert min(result.values()) >= 0, result
    return result


def reader(stack, path):
    file = stack.enter_context(path.open('rb', buffering=0))
    os.posix_fadvise(file.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
    return file.fileno()


def observe(pool, trace, arm, content):
    paths = [pool.mnt / 'scan' / f'entry-{i}' for i in range(len(content))]
    hot = list(range(HOT))
    random.Random(420).shuffle(hot)
    expected = content.copy()
    with ExitStack() as stack:
        fds = [reader(stack, path) for path in paths]
        start = sample(pool)
        assert start['files'] == start['charge'] == 0, start
        for _ in range(3):
            for i in hot:
                read(fds[i], expected[i])
        warm = sample(pool)
        counts = difference(start, warm)
        assert (counts['hits'], counts['misses'], counts['fills']) == (2*HOT, HOT, HOT), counts
        assert warm['files'] == HOT and warm['limit'] - warm['charge'] < WIDTH, warm
        work = hot if arm == 'revisit' else list(range(HOT, HOT+COLD))
        writers = []
        try:
            work_start = monotonic_ns()
            for i in work:
                fd = os.open(paths[i], os.O_RDWR)
                writers.append(fd)
                if arm == 'one-pass':
                    # No data mutation: compare close policy after a single
                    # scan touching the unrelated file once.
                    read(fds[i], expected[i])
                else:
                    patch = i.to_bytes(8, 'little')
                    assert expected[i][1023:1031] != patch
                    assert os.pwrite(fd, patch, 1023) == len(patch)
                    os.fsync(fd)
                    expected[i] = expected[i][:1023] + patch + expected[i][1031:]
            operation_ns = monotonic_ns() - work_start
            before = sample(pool)
            closing, writers = writers, []
            close_ns = close_batch(trace, closing)
        finally:
            for fd in writers:
                os.close(fd)
        closed = sample(pool)
        returned = []
        revisit_start = monotonic_ns()
        for i in hot:
            reopened = reader(stack, paths[i])
            returned.append(read(reopened, expected[i]))
        reopen_ns = monotonic_ns() - revisit_start
        end = sample(pool)
        work_delta = difference(warm, before)
        close_delta = difference(before, closed)
        reopen_delta = difference(closed, end)
        assert reopen_delta['hits'] + reopen_delta['misses'] == HOT, reopen_delta
        if arm == 'revisit':
            assert work_delta['file_refreshes'] == HOT and work_delta['file_refresh_bytes'] == 8*HOT, work_delta
            assert before['charge'] == warm['charge'], (before, warm)
        else:
            assert work_delta['misses'] == COLD, work_delta
        return dict(warm=warm['charge'], before_close=before['charge'], after_close=closed['charge'],
                    after_reopen=end['charge'], work=work_delta, close=close_delta,
                    reopen=reopen_delta, reopen_read=summary(returned), reopen_ns=reopen_ns,
                    work_ns=operation_ns, release_wait_ns=close_ns), expected


def steal():
    fields = [int(x) for x in Path('/proc/stat').read_text().splitlines()[0].split()[1:9]]
    return sum(fields), fields[7]


def run(control, candidate, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('one')
    content = [scan.data(i) for i in range(HOT+COLD)]
    with tempfile.TemporaryDirectory(prefix='writer-churn-', dir=scratch) as root, ExitStack() as stack:
        pool = scan.Pool(control, Path(root) / 'pool', b'c')
        stack.callback(pool.close)
        trace = stack.enter_context(tracer(False))
        (trace / 'buffer_size_kb').write_text('512\n')
        (trace / 'events' / 'fuse' / 'fuse_request_send' / 'filter').write_text('opcode == 18\n')
        with pool.member.open('xb') as f:
            f.truncate(512 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        directory = pool.mnt / 'scan'
        directory.mkdir()
        for i, data in enumerate(content):
            with (directory / f'entry-{i}').open('xb', buffering=0) as writer:
                assert writer.write(data) == WIDTH
        sp.run(['sync', '-f', directory], check=True, timeout=120)
        pool.export()
        seed = Path(root) / 'seed.member'
        sp.run(['cp', '--sparse=always', '--reflink=auto', '--', pool.member, seed], check=True)
        builds = (('control', control), ('candidate', candidate))
        for trial in range(rounds):
            for i, arm in enumerate(ARMS):
                order = builds if (i + trial) % 2 == 0 else builds[::-1]
                for name, binary in order:
                    # Each binary starts from identical exported bytes. No
                    # restore step touches an active member.
                    assert pool.owner is None
                    pool.member.unlink()
                    sp.run(['cp', '--sparse=always', '--reflink=auto', '--', seed, pool.member], check=True)
                    pool.cli = binary
                    tag = f'{trial}-{arm}-{name}'
                    pool.mount(tag, '--options', 'noatime')
                    try:
                        begin_ticks, begin_stolen = steal()
                        result, expected = observe(pool, trace, arm, content)
                        end_ticks, end_stolen = steal()
                        result['cpu_ticks'] = end_ticks - begin_ticks
                        result['steal_ticks'] = end_stolen - begin_stolen
                    finally:
                        pool.export()
                    pool.mount(tag + '-verify', '--read-only')
                    try:
                        for n, data in enumerate(expected):
                            assert (pool.mnt / 'scan' / f'entry-{n}').read_bytes() == data, n
                    finally:
                        pool.export()
                    print(json.dumps(dict(trial=trial, arm=arm, build=name, **result)), flush=True)
    print(json.dumps(dict(verified_files=rounds * len(ARMS) * len(builds) * len(content))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('control', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(*(p.resolve(strict=True) for p in (args.control, args.candidate, args.scratch)), args.rounds)
