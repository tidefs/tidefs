#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Capture and replay page-aligned FUSE reads from the buffered pressure fixture."""

import argparse
from contextlib import contextmanager, ExitStack, nullcontext
import json
import os
from pathlib import Path
import random
import signal
import subprocess as sp
import tempfile
from time import perf_counter_ns, sleep

from rotated import (FilePageResidency, PACED_WARM_HZ, SWITCH_SETS, charge_reader,
                     offer, pressure_snapshot, scan, switch_stats, tidefs_mount)
from simultaneous import checked_pread


@contextmanager
def trace_requests(output):
    # Instrument the private guest only. Both probes filter on this reader's
    # process; do not capture file contents or request addresses.
    script = f'''
    BEGIN {{ printf("ready\\n"); }}
    rawtracepoint:fuse_request_send /pid == {os.getpid()}/ {{
        $req = (struct fuse_req *)arg0;
        if ($req->in.h.opcode == 15) {{
            $read = (struct fuse_read_in *)$req->args->in_args[0].value;
            printf("R %llu %llu %llu %llu\\n", nsecs, $req->in.h.nodeid, $read->offset, $read->size);
        }}
    }}
    tracepoint:fuse:fuse_request_send /pid == {os.getpid()} && args.opcode == 15/ {{
        printf("S %llu %u\\n", nsecs, args.connection);
    }}
    '''
    with output.open('xb') as log, output.with_suffix('.stderr').open('xb') as err:
        proc = sp.Popen(['bpftrace', '-q', '-B', 'line', '-e', script],
                        stdin=sp.DEVNULL, stdout=log, stderr=err)
        try:
            for _ in range(500):
                assert proc.poll() is None, output.with_suffix('.stderr').read_text()
                if output.stat().st_size:
                    assert output.read_text().startswith('ready\n')
                    break
                sleep(.02)
            else:
                raise TimeoutError('FUSE scope tracer did not start')
            yield
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
            try:
                result = proc.wait(timeout=10)
            except sp.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise
    assert result == 0 and not output.with_suffix('.stderr').read_text().strip(), output


def collect(path, ino_to_index, phases):
    starts = []
    sends = []
    connections = set()
    for line in path.read_text().splitlines()[1:]:
        if not line:
            continue
        event, *fields = line.split()
        if event == 'R':
            ns, ino, pos, size = map(int, fields)
            starts.append((ns, (ino_to_index[ino], pos, size)))
        else:
            assert event == 'S', line
            ns, conn = map(int, fields)
            sends.append(ns)
            connections.add(conn)
    assert len(connections) == 1, (path, connections)
    starts.sort()
    sends.sort()
    assert len(starts) == len(sends) == sum(p['hits'] + p['misses'] for _, _, _, p in phases), (path, len(starts), len(sends), [p for _, _, _, p in phases])
    pending = iter(zip(starts, sends))
    pair = next(pending, None)
    result = []
    for name, calls, gauge, counters in phases:
        sequence = []
        for start, end, i in calls:
            while pair is not None and pair[0][0] <= end:
                (built, (idx, offset, width)), sent = pair
                assert start <= built <= end and start <= sent <= end and idx == i, (name, i, pair)
                sequence.append([idx, offset, width])
                pair = next(pending, None)
        assert len(sequence) == counters['hits'] + counters['misses'], (path, name, sequence, counters)
        result.append(dict(name=name, reads=sequence, retained_bytes=gauge, counters=counters))
    assert pair is None, path
    return result


def switch(count):
    sets = [list(range(start, start + count)) for start in (0, count)]
    rng = random.Random(420)
    for indices in sets:
        rng.shuffle(indices)
    passes = [('A-prime', sets[0]), ('A-prime2', sets[0]), ('A1', sets[0])]
    for tag, cohort in (('B', 1), ('Ar', 0), ('Br', 1)):
        passes.extend((f'{tag}{p}', sets[cohort]) for p in (1, 2, 3))
    return sets, passes


def read_passes(pool, count, trace, threshold, replay=None):
    sets, passes = switch(count)
    bodies = [scan.data(i) for i in range(2 * count)]
    probe = FilePageResidency()
    phases, memory = [], []
    cgroups = Path('/sys/fs/cgroup')
    group = None
    if replay is not None:
        assert [p['name'] for p in replay] == [name for name, _ in passes]
    with ExitStack() as stack:
        if replay is None:
            original, = (line.removeprefix('0::/').strip() for line in Path('/proc/self/cgroup').read_text().splitlines()
                         if line.startswith('0::/'))
            assert 'memory' in (cgroups / 'cgroup.subtree_control').read_text().split()
            group = Path(tempfile.mkdtemp(prefix='tidefs-workset-reader-', dir=cgroups))
            stack.callback(group.rmdir)
            limit = str((12 if count == 63 else 24) << 20) if threshold else 'max'
            (group / 'memory.high').write_text(limit)
            assert (group / 'memory.high').read_text().strip() == limit
        readers = [stack.enter_context((pool.mnt / 'scan' / f'entry-{i}').open('rb', buffering=0))
                   for i in range(2 * count)]
        ino_to_index = {os.fstat(reader.fileno()).st_ino: i for i, reader in enumerate(readers)}
        assert len(ino_to_index) == 2 * count
        if replay is not None:
            for reader in readers:
                os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
        before = switch_stats(pool)
        assert before['retained_bytes'] == 0
        with trace_requests(trace):
            for p, (name, indices) in enumerate(passes):
                requests = ((i, 0, scan.WIDTH) for i in indices) if replay is None else replay[p]['reads']
                calls = []
                with charge_reader(group, cgroups / original) if group is not None else nullcontext():
                    origin = perf_counter_ns()
                    for slot, (i, offset, width) in enumerate(requests):
                        if replay is None and p >= 2:
                            delay = offer(origin, slot, PACED_WARM_HZ) - perf_counter_ns()
                            if delay > 0:
                                sleep(delay / 1e9)
                        if replay is not None:
                            assert 0 <= i < 2 * count and 0 <= offset < offset + width <= scan.WIDTH
                            assert offset % 4096 == width % 4096 == 0, (name, i, offset, width)
                            fd = readers[i].fileno()
                            os.posix_fadvise(fd, 0, scan.WIDTH, os.POSIX_FADV_DONTNEED)
                            assert probe.count(readers[i]) == 0, (name, i)
                            start = perf_counter_ns()
                            got = os.pread(fd, width, offset)
                            end = perf_counter_ns()
                            assert got == bodies[i][offset:offset + width], (name, i, offset, width)
                        else:
                            start, end = checked_pread(readers[i], bodies[i], discard=False)
                        calls.append((start, end, i))
                after = switch_stats(pool)
                activity = {key: after[key] - before[key] for key in before
                            if key not in ('retained_bytes', 'limit_bytes', 'dataset_limit_bytes')}
                assert all(n >= 0 for n in activity.values()), (before, after)
                phases.append((name, calls, after['retained_bytes'], activity))
                before = after
                if group is not None:
                    memory.append(pressure_snapshot(group, probe, readers, sets))
        if group is not None:
            last = memory[-1]
            assert last['events']['oom'] == 0 and bool(last['events']['high']) == threshold, last
            assert bool(last['reclaimed']) == threshold, last
    result = collect(trace, ino_to_index, phases)
    return dict(set_files=count, threshold=threshold, memory=memory, phases=result,
                checked_reads=sum(len(calls) for _, calls, _, _ in phases))


def run(cli, scratch, output, rounds, replay, expect_stock):
    scan.require_private_runtime()
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert os.sysconf('SC_PAGE_SIZE') == 4096
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='owner-demand-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b'x')
        try:
            with pool.member.open('xb') as f:
                f.truncate(1 << 30)
            pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
            with tidefs_mount(pool, 'make') as mounted:
                scan.seed(mounted / 'scan')
            cases = [(count, limited) for count in SWITCH_SETS for limited in (False, True)]
            captures = []
            if replay is not None:
                rows = [json.loads(line) for line in replay.read_text().splitlines()]
                assert rows and rows[-1] == {'verified_files': scan.HOT + scan.MAX_SCAN}, replay
                captures = rows[:-1]
                assert captures, replay
            for trial in range(rounds):
                ordered = cases if trial % 2 == 0 else cases[::-1]
                rows = [(n, high, None) for n, high in ordered] if replay is None else [
                    (row['set_files'], row['threshold'], row['phases']) for row in captures]
                for index, (n, high, phases) in enumerate(rows):
                    tag = f'{trial}-{index}'
                    with tidefs_mount(pool, tag):
                        result = read_passes(pool, n, output / f'{tag}.trace', high, phases)
                    if phases is not None:
                        for observed, expected in zip(result['phases'], phases):
                            assert observed['reads'] == expected['reads'], (tag, observed, expected)
                            if expect_stock:
                                assert observed == expected, (tag, observed, expected)
                    print(json.dumps(dict(trial=trial, **result)), flush=True)
            with tidefs_mount(pool, 'verify', read_only=True) as mounted:
                for i in range(scan.HOT + scan.MAX_SCAN):
                    assert (mounted / 'scan' / f'entry-{i}').read_bytes() == scan.data(i), i
            print(json.dumps(dict(verified_files=scan.HOT + scan.MAX_SCAN)), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('output', type=Path, help='new directory for raw FUSE traces')
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=1)
    parser.add_argument('--replay', type=Path, help='JSONL emitted by the capture run')
    parser.add_argument('--expect-stock', action='store_true',
                        help='require all recorded counters and charged bytes to match the capture')
    args = parser.parse_args()
    if args.expect_stock and args.replay is None:
        parser.error('--expect-stock requires --replay')
    assert __debug__
    args.output.mkdir()
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.output,
        args.rounds, args.replay, args.expect_stock)
