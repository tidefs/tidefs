#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare adaptive and full FUSE directory-plus negotiation on one fixture."""

import argparse
from collections import Counter
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import re
import tempfile
import time

spec = importlib.util.spec_from_file_location('reference', Path(__file__).with_name('directory-reference.py'))
reference = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reference)
workload = reference.workload
SEND = re.compile(r'fuse_request_send: connection (\d+) req (\d+) opcode \d+ \((FUSE_\w+)\) len (\d+)')
END = re.compile(r'fuse_request_end: connection (\d+) req (\d+) len (\d+) error (-?\d+)')
TIMED = ('FUSE_READDIR', 'FUSE_READDIRPLUS', 'FUSE_LOOKUP', 'FUSE_GETATTR')


def trace_turn(instance, path, expected, attrs):
    trace = instance / 'trace'
    control = instance / 'tracing_on'
    trace.write_text('')
    control.write_text('1')
    try:
        start = time.monotonic_ns()
        rows = reference.listing(path, attrs)
        elapsed_ns = time.monotonic_ns() - start
    finally:
        control.write_text('0')
    reference.check(rows, expected, attrs)
    raw = trace.read_text()
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    sends = SEND.findall(raw)
    ends = END.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(sends) + len(ends), raw[:1024]
    connections = {c for c, _, _, _ in sends}
    assert len(connections) == 1, raw[:1024]
    outgoing = {(c, u): (op, int(n)) for c, u, op, n in sends}
    assert len(outgoing) == len(sends)
    incoming = {(c, u): (int(n), int(error)) for c, u, n, error in ends if (c, u) in outgoing}
    counts = Counter(op for _, _, op, _ in sends)
    assert counts['FUSE_OPENDIR'] == counts['FUSE_RELEASEDIR'] == 1, counts
    wire = dict.fromkeys(TIMED, 0)
    for key, (op, sent) in outgoing.items():
        if op in wire:
            reply, error = incoming[key]
            assert error == 0, (key, op, error)
            wire[op] += sent + reply
    return dict(elapsed_ns=elapsed_ns, requests=dict(sorted(counts.items())), metadata_wire_bytes=wire)


def main(base, candidate, scratch, rounds, passes):
    workload.require_private_runtime()
    workload.configure('one')
    expected = {f'entry-{i:05d}-' + 'x' * 84: (0o640 | ((i % 2) << 2), 17 + (i % 31) * 128)
                for i in range(reference.ENTRIES)}
    with tempfile.TemporaryDirectory(prefix='fixed-plus-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(base, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        with pool.member.open('xb') as member:
            member.truncate(2 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('populate', '--options', 'noatime')
        reference.seed(pool.mnt, expected)
        pool.export()
        builds = (('adaptive', base), ('candidate', candidate))
        for seq in range(rounds):
            for label, cli in (builds if seq % 2 == 0 else reversed(builds)):
                pool.cli = cli
                # Two separate fresh imports for each listing type. This
                # gives an independent first request in each p95 population.
                for cycle in range(2):
                    for attrs in ((False, True) if (seq + cycle) % 2 == 0 else (True, False)):
                        pool.mount(f'{seq}-{label}-{cycle}-{attrs}', '--read-only', '--options', 'noatime')
                        try:
                            assert pool.status()['mounted_cache_host_admission'] == 'reserved'
                            row = reference.measure(pool.mnt / 'listing', expected, attrs, passes)
                        finally:
                            pool.export()
                        print(json.dumps(dict(kind='timing', round=seq, build=label, cycle=cycle,
                                              attrs=attrs, entries=len(expected), warm_lists=passes, **row)), flush=True)
        with reference.trace_instance() as instance:
            (instance / 'events/fuse/fuse_request_end/enable').write_text('1')
            for label, cli in builds:
                pool.cli = cli
                for strict in (False, True):
                    opts = ('--coherency', 'strict') if strict else ()
                    for attrs in (False, True):
                        pool.mount(f'trace-{label}-{strict}-{attrs}', '--read-only', '--options', 'noatime', *opts)
                        try:
                            for phase in ('first', 'warm'):
                                result = trace_turn(instance, pool.mnt / 'listing', expected, attrs)
                                print(json.dumps(dict(kind='trace', build=label, strict=strict,
                                                      attrs=attrs, phase=phase, entries=len(expected), **result)), flush=True)
                        finally:
                            pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('baseline', 'candidate', 'scratch'):
        p.add_argument(name, type=Path)
    p.add_argument('--rounds', type=int, choices=range(1, 13), default=8)
    p.add_argument('--passes', type=int, choices=range(1, 9), default=4)
    args = p.parse_args()
    assert __debug__
    main(args.baseline.resolve(strict=True), args.candidate.resolve(strict=True), args.scratch.resolve(strict=True),
         args.rounds, args.passes)
