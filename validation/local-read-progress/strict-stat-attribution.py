#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute strict directory-stat requests to the parent or its children."""

import argparse
from collections import Counter
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import re
from statistics import median
import tempfile
import time

spec = importlib.util.spec_from_file_location('wire', Path(__file__).with_name('directory-plus-lifetime.py'))
wire = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wire)
reference = wire.reference
workload = reference.workload
SEND = re.compile(r'fuse_request_send: connection (\d+) req (\d+) opcode (\d+) \((FUSE_\w+)\)')


def descriptor_listing(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        return reference.listing(fd, True)
    finally:
        os.close(fd)


def request_ids(instance, fn):
    trace = instance / 'trace'
    control = instance / 'tracing_on'
    trace.write_text('')
    control.write_text('1')
    try:
        rows = fn()
    finally:
        control.write_text('0')
    raw = trace.read_text()
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    sends = SEND.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(sends), raw[:1024]
    assert len({c for c, _, _, _ in sends}) == 1, raw[:1024]
    ids = {int(unique): (int(op), label) for _, unique, op, label in sends}
    assert len(ids) == len(sends)
    return rows, ids


def attribute(capture, ids, directory_ino, children):
    matches = {}
    for path in capture.glob('wire.*'):
        # strace observes the actual input header, unlike the send tracepoint.
        for line in path.read_text().splitlines():
            if match := wire.CALL.match(line):
                raw = wire.unhex(match[1])
                if len(raw) >= 40:
                    length, op, unique, node = wire.IN.unpack_from(raw)
                    if unique in ids:
                        assert length == len(raw) and unique not in matches
                        assert op == ids[unique][0]
                        matches[unique] = node, raw[40:]
    totals = Counter(label for _, label in ids.values())
    assert set(matches) == set(ids), (totals, set(ids) - set(matches))
    by_target = Counter()
    for unique, (node, body) in matches.items():
        _, op = ids[unique]
        if op == 'FUSE_LOOKUP':
            if node == 1:
                assert body == b'listing\0', body
                by_target['parent_lookup'] += 1
            else:
                assert node == directory_ino and body in children, (node, body)
                by_target['child_lookup'] += 1
        elif op == 'FUSE_GETATTR':
            if node == 1:
                by_target['root_getattr'] += 1
            elif node == directory_ino:
                by_target['parent_getattr'] += 1
            else:
                assert node in children.values(), node
                by_target['child_getattr'] += 1
    assert totals['FUSE_LOOKUP'] == by_target['parent_lookup'] + by_target['child_lookup']
    assert totals['FUSE_GETATTR'] == sum(by_target[key] for key in ('root_getattr', 'parent_getattr', 'child_getattr'))
    assert totals['FUSE_OPENDIR'] == totals['FUSE_RELEASEDIR'] == 1, totals
    return dict(requests=dict(sorted(totals.items())), targets=dict(sorted(by_target.items())))


def timed(fn, expected, passes):
    samples = []
    for _ in range(passes):
        start = time.monotonic_ns()
        rows = fn()
        samples.append(time.monotonic_ns() - start)
        reference.check(rows, expected, True)
        del rows
    return dict(median_ns=median(samples), p95_ns=sorted(samples)[(95 * len(samples) - 1) // 100])


def main(cli, scratch, rounds):
    workload.require_private_runtime()
    workload.configure('one')
    expected = {f'entry-{i:05d}-' + 'x' * 84: (0o640 | ((i % 2) << 2), 17 + (i % 31) * 128)
                for i in range(reference.ENTRIES)}
    with tempfile.TemporaryDirectory(prefix='strict-stat-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        with pool.member.open('xb') as member:
            member.truncate(2 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('populate', '--options', 'noatime')
        reference.seed(pool.mnt, expected)
        pool.export()
        path = pool.mnt / 'listing'
        variants = (('pathname', lambda: reference.listing(path, True)),
                    ('descriptor', lambda: descriptor_listing(path)))
        for seq in range(rounds):
            pool.mount(f'timed-{seq}', '--read-only', '--coherency', 'strict', '--options', 'noatime')
            try:
                reference.check(reference.listing(path, True), expected, True)
                for label, fn in variants if seq % 2 == 0 else reversed(variants):
                    result = timed(fn, expected, 5)
                    print(json.dumps(dict(kind='timing', round=seq, variant=label, entries=len(expected),
                                          warm_lists=5, **result)), flush=True)
            finally:
                pool.export()
        instance = stack.enter_context(reference.trace_instance())
        for seq in range(2):
            for strict in (True, False) if seq == 0 else (False, True):
                opts = ('--coherency', 'strict') if strict else ()
                pool.mount(f'trace-{seq}-{strict}', '--read-only', '--options', 'noatime', *opts)
                try:
                    reference.check(reference.listing(path, True), expected, True)
                    for label, fn in variants if seq == 0 else reversed(variants):
                        capture = Path(root) / f'wire-{seq}-{strict}-{label}'
                        capture.mkdir()
                        with wire.trace_channel(pool, capture):
                            rows, ids = request_ids(instance, fn)
                        reference.check(rows, expected, True)
                        directory = path.stat().st_ino
                        # READDIRPLUS/LOOKUP and stat report the same inode IDs
                        # on this carrier. Collect them outside the trace.
                        children = {os.fsencode(name) + b'\0': (path / name).stat().st_ino for name in expected}
                        assert len(set(children.values())) == len(expected)
                        result = attribute(capture, ids, directory, children)
                        print(json.dumps(dict(kind='trace', round=seq, strict=strict, variant=label,
                                              entries=len(expected), **result)), flush=True)
                finally:
                    pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=6)
    args = parser.parse_args()
    assert __debug__ and os.uname().machine == 'x86_64'
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
