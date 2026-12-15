#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Split warm descriptor-relative stat into Linux FUSE delivery and daemon stages."""

import argparse
from collections import defaultdict
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import re
import stat
import tempfile
import time


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f'{name}.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


stage = load('warm-xattr-stages')
reference = load('directory-reference')
workload = reference.workload
CALLS = 256
EXPECTED = {f'entry-{i:04d}': (0o640 | ((i % 2) << 2), 17 + (i % 31) * 128) for i in range(128)}
SEND = re.compile(r'^opcode \d+ \((FUSE_\w+)\) len (\d+)$')
ORDER = ('FUSE_GETATTR', 'FUSE_LOOKUP', 'FUSE_GETATTR')
LABELS = ('directory_getattr', 'child_lookup', 'child_getattr')


def summarize(values):
    return dict(samples=len(values), **stage.roundtrip.summarize(values))


def attribute(raw, calls, strict):
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    events = stage.EVENT.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(events), raw[:1024]
    sends, ends = [], {}
    reads, writes = defaultdict(list), defaultdict(list)
    scheduled = []
    for tid, sec, frac, name, extra in events:
        stamp = int(sec) * 10**9 + int(frac.ljust(9, '0'))
        if name in ('fuse_request_send', 'fuse_request_end'):
            request = stage.REQUEST.fullmatch(extra.strip())
            assert request, extra
            key = request[1], request[2]
            if name == 'fuse_request_send':
                sent = SEND.fullmatch(request[3])
                assert sent, extra
                sends.append((stamp, key, sent[1], int(sent[2])))
            else:
                assert key not in ends, key
                ends[key] = stamp, tid, request[3]
        elif name in ('sys_exit_read', 'sys_read'):
            result = stage.RESULT.search(extra)
            assert result, extra
            reads[tid, int(result[1], 16)].append(stamp)
        elif name in ('sys_enter_writev', 'sys_writev'):
            # The trace filter already excludes non-FUSE descriptors.
            writes[tid].append(stamp)
        elif name == 'sched_switch':
            scheduled.append(stamp)
        else:
            raise AssertionError(name)
    if not strict:
        assert not sends, sends[:4]
        return dict(requests=0)
    assert len(sends) == 3 * len(calls)
    assert len({key for _, key, _, _ in sends}) == len(sends)
    assert len({key[0] for _, key, _, _ in sends}) == 1
    assert all(stamp <= next_stamp for stamp, next_stamp in zip(scheduled, scheduled[1:]))
    samples = {label: defaultdict(list) for label in LABELS}
    for i, (start, stop) in enumerate(calls):
        wave = sends[3 * i:3 * i + 3]
        assert tuple(op for _, _, op, _ in wave) == ORDER, wave
        for j, (label, (sent, key, _, length)) in enumerate(zip(LABELS, wave)):
            end, tid, result = ends[key]
            assert result.endswith('error 0'), result
            received, = stage.in_window(reads[tid, length], sent, end)
            reply, = stage.in_window(writes[tid], received, end)
            following = wave[j + 1][0] if j + 1 < len(wave) else stop + 1000
            assert start - 1000 <= sent <= received <= reply <= end <= following, (label, key, start, sent, received, reply, end, following)
            data = samples[label]
            data['send_to_read'].append(received - sent)
            data['read_to_reply'].append(reply - received)
            data['reply_to_completion'].append(end - reply)
            data['request_roundtrip'].append(end - sent)
            resumes = stage.in_window(scheduled, end, following)
            if resumes:
                data['completion_to_caller_scheduled'].append(resumes[0] - end)
    return dict(requests=len(sends), stages={label: {name: summarize(values) for name, values in data.items()}
                                            for label, data in samples.items()})


def sample(fd, ordered):
    calls = []
    for i in range(CALLS):
        name, (mode, size) = ordered[i % len(ordered)]
        start = time.monotonic_ns()
        st = os.stat(name, dir_fd=fd, follow_symlinks=False)
        stop = time.monotonic_ns()
        assert stat.S_ISREG(st.st_mode) and st.st_nlink == 1
        assert (stat.S_IMODE(st.st_mode), st.st_size) == (mode, size)
        calls.append((start, stop))
    return calls


def main(cli, scratch, rounds):
    workload.require_private_runtime()
    workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='strict-stat-stages-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('populate', '--options', 'noatime')
        reference.seed(pool.mnt, EXPECTED)
        pool.export()
        path = pool.mnt / 'listing'
        ordered = tuple(sorted(EXPECTED.items()))
        # Repeat on the same strict import; the buffered control uses its
        # own carrier. Always prime immediately before a batch so the
        # control stays inside the measured reply lifetime.
        for strict in (True, False):
            opts = ('--coherency', 'strict') if strict else ()
            pool.mount(f'measure-{strict}', '--read-only', '--options', 'noatime', *opts)
            try:
                fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
                try:
                    with reference.trace_instance() as trace:
                        control = trace / 'tracing_on'
                        (trace / 'trace_clock').write_text('mono')
                        assert '[mono]' in (trace / 'trace_clock').read_text()
                        (trace / 'buffer_size_kb').write_text('512')
                        stage.trace_filters(trace / 'events', pool, os.getpid())
                        for seq in range(rounds if strict else 1):
                            for tracing in (False, True) if seq % 2 == 0 else (True, False):
                                sample(fd, ordered)
                                (trace / 'trace').write_text('')
                                if tracing:
                                    control.write_text('1')
                                try:
                                    calls = sample(fd, ordered)
                                finally:
                                    control.write_text('0')
                                row = dict(strict=strict, round=seq, traced=tracing, calls=len(calls),
                                           syscall=summarize([stop - start for start, stop in calls]))
                                if tracing:
                                    row.update(attribute((trace / 'trace').read_text(), calls, strict))
                                print(json.dumps(row), flush=True)
                finally:
                    os.close(fd)
            finally:
                pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = p.parse_args()
    assert __debug__ and os.uname().machine == 'x86_64'
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
