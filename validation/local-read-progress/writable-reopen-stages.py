#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Locate the cost of warm buffered reopens on a writable TideFS mount."""

import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
from contextlib import ExitStack, contextmanager
import importlib.util
import json
import os
from pathlib import Path
import random
import re
from time import monotonic_ns
import tempfile


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f'{name}.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


stage = load('warm-xattr-stages')
reference = load('writable-reopen-reference')
workload = reference.workload
TRACE = Path('/sys/kernel/tracing/instances')
CASES = ((False, False), (False, True), (True, False), (True, True))
STATS = reference.STATS + ('hit_probe_ns',)
SEND = re.compile(r'^opcode \d+ \((FUSE_\w+)\) len (\d+)$')
END = re.compile(r'^len \d+ error (-?\d+)$')


@contextmanager
def tracing(pool):
    trace = TRACE / f'tidefs-reopen-stages-{os.getpid()}'
    trace.mkdir()
    try:
        control = trace / 'tracing_on'
        control.write_text('0\n')
        (trace / 'trace_clock').write_text('mono\n')
        assert '[mono]' in (trace / 'trace_clock').read_text()
        (trace / 'buffer_size_kb').write_text('1024\n')
        stage.trace_filters(trace / 'events', pool, os.getpid())
        yield trace
    finally:
        trace.rmdir()


def check_trace(trace, calls, held):
    raw = (trace / 'trace').read_text()
    counts = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    events = stage.EVENT.findall(raw)
    assert counts and int(counts[1]) == int(counts[2]) == len(events), raw[:1024]
    sends, ends = [], {}
    receives, replies = defaultdict(list), defaultdict(list)
    caller = os.getpid()
    for tid, sec, frac, name, extra in events:
        stamp = int(sec) * 10**9 + int(frac.ljust(9, '0'))
        if name in ('fuse_request_send', 'fuse_request_end'):
            request = stage.REQUEST.fullmatch(extra.strip())
            assert request, extra
            key = request[1], request[2]
            if name == 'fuse_request_send':
                sent = SEND.fullmatch(request[3])
                assert int(tid) == caller and sent, extra
                sends.append((stamp, key, sent[1], int(sent[2])))
            else:
                end = END.fullmatch(request[3])
                assert key not in ends and end, extra
                ends[key] = stamp, tid, int(end[1])
        elif name in ('sys_exit_read', 'sys_read'):
            result = stage.RESULT.search(extra)
            assert result, extra
            receives[tid, int(result[1], 16)].append(stamp)
        elif name in ('sys_enter_writev', 'sys_writev'):
            replies[tid].append(stamp)
        else:
            assert name == 'sched_switch', name
    assert len({key for _, key, _, _ in sends}) == len(sends)
    assert len({key[0] for _, key, _, _ in sends}) == (0 if held else 1), sends[:5]
    calls_ns = [t1 - t0 for _, t0, t1 in calls]
    starts = [t0 for _, t0, _ in calls]
    matched, opcodes, read_ops = Counter(), Counter(), Counter()
    phases = defaultdict(list)
    for sent, key, opcode, length in sends:
        opcodes[opcode] += 1
        # RELEASE can finish asynchronously and outlive cycle capture.
        if opcode == 'FUSE_RELEASE':
            continue
        index = bisect_right(starts, sent + 999) - 1
        kind, start, stop = calls[index]
        assert index >= 0 and start - 999 <= sent <= stop + 999, (opcode, key, sent, kind, start, stop)
        assert key in ends, (opcode, key)
        end, tid, error = ends[key]
        assert error == 0 and sent <= end <= stop + 999, (opcode, key, sent, end, stop, error)
        matched[f'{kind}:{opcode}'] += 1
        if opcode == 'FUSE_READ':
            assert kind == 'pread', kind
            read_ops[index] += 1
            received, = stage.in_window(receives[tid, length], sent, end)
            reply, = stage.in_window(replies[tid], received, end)
            assert sent <= received <= reply <= end
            for name, value in (('read_syscall', calls_ns[index]), ('read_request', end - sent),
                                ('send_to_receive', received - sent), ('receive_to_reply', reply - received),
                                ('reply_to_completion', end - reply),
                                ('before_send', sent - start), ('after_completion', stop - end),
                                ('outside_request', calls_ns[index] - (end - sent))):
                phases[name].append(value)
    read_calls = sum(kind == 'pread' for kind, _, _ in calls)
    assert len(read_ops) == opcodes['FUSE_READ'] == (0 if held else read_calls), (read_ops, opcodes, read_calls)
    assert all(n == 1 for n in read_ops.values()), read_ops
    assert matched['open:FUSE_OPEN'] == matched['close:FUSE_FLUSH'] == (0 if held else 2), matched
    return dict(opcodes=dict(opcodes), matched=dict(matched), read_stages=dict(phases))


def sample(pool):
    status = pool.status()
    read = status['mounted_read_cache']
    assert status['mounted_cache_host_admission'] == 'reserved', status
    assert read['sampling']['sampled_mounts'] == 1 and read['sampling']['unavailable_mounts'] == 0, read
    return {key: read['activity'][key] for key in STATS}


def passes(trace, path, fixed, expected, offsets, traced, calls):
    totals = Counter()

    def timed(kind, operation, *args):
        start = monotonic_ns()
        value = operation(*args)
        stop = monotonic_ns()
        totals[kind] += stop - start
        if traced:
            calls.append((kind, start, stop))
        return value

    control = trace / 'tracing_on'
    (trace / 'trace').write_text('')
    if traced:
        control.write_text('1\n')
    try:
        for _ in range(2):
            fd = fixed if fixed is not None else timed('open', os.open, path, os.O_RDONLY)
            try:
                if fixed is None:
                    timed('advise', os.posix_fadvise, fd, 0, 0, os.POSIX_FADV_RANDOM)
                for offset, want in zip(offsets, expected):
                    assert timed('pread', os.pread, fd, reference.PAGE, offset) == want, offset
            finally:
                if fixed is None:
                    timed('close', os.close, fd)
    finally:
        control.write_text('0\n')
    return dict(totals)


def measure(pool, trace, path, held, overwrite, traced, seed):
    body = random.Random(420).randbytes(1 << 20)
    rng = random.Random(seed)
    offsets = reference.OFFSETS
    with path.open('xb', buffering=0) as writer:
        assert writer.write(body) == len(body)
        os.fsync(writer.fileno())
    with path.open('r+b', buffering=0) as writer, ExitStack() as cleanup:
        for _ in range(3):
            with reference.open_reader(path) as reader:
                reference.read_pass(reader, body)
        fixed = None
        if held:
            f = cleanup.enter_context(reference.open_reader(path))
            fixed = f.fileno()
            reference.read_pass(f, body)
        before = sample(pool)
        rows = []
        for epoch in range(reference.EPOCHS):
            if overwrite:
                offset = offsets[(epoch * 7) % len(offsets)] + 29
                data = rng.randbytes(8)
                end = offset + len(data)
                assert body[offset:end] != data
                assert os.pwrite(writer.fileno(), data, offset) == len(data)
                os.fsync(writer.fileno())
                body = body[:offset] + data + body[end:]
            expected = [body[offset:offset + reference.PAGE] for offset in offsets]
            calls = []
            row = dict(syscalls_ns=passes(trace, path, fixed, expected, offsets, traced, calls))
            if traced:
                row.update(check_trace(trace, calls, held))
            rows.append(row)
        after = sample(pool)
        delta = {key: after[key] - before[key] for key in STATS}
        reads = 0 if held else reference.EPOCHS * len(offsets) * 2
        refreshes = reference.EPOCHS if overwrite else 0
        assert {k: v for k, v in delta.items() if k != 'hit_probe_ns'} == dict(
            hits=reads, misses=0, window_hits=reads, window_refreshes=refreshes,
            window_refresh_bytes=8 * refreshes), delta
    return body, rows, delta


def trial(cli, scratch, rounds):
    workload.require_private_runtime()
    workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='writable-reopen-stages-', dir=scratch) as root, ExitStack() as cleanup:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        cleanup.callback(pool.close)
        pool.seed()
        pool.mount('writable', '--options', 'noatime')
        assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        with tracing(pool) as trace:
            outputs = []
            for i in range(rounds):
                for held, overwrite in CASES[i % len(CASES):] + CASES[:i % len(CASES)]:
                    for traced in (False, True) if i % 2 == 0 else (True, False):
                        name = f'{i}-{held}-{overwrite}-{traced}'
                        body, rows, stats = measure(pool, trace, pool.mnt / name, held, overwrite, traced, 421 + i)
                        outputs.append((name, body))
                        print(json.dumps(dict(round=i, held=held, overwrite=overwrite, traced=traced,
                                              epochs=rows, owner_activity=stats)), flush=True)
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
    assert __debug__ and os.uname().machine == 'x86_64'
    trial(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
