#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count the actual FUSE requests on first and repeated directory listings."""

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
OPCODE = re.compile(r'fuse_request_send: connection (\d+) req (\d+) opcode \d+ \((FUSE_\w+)\)')
PAGES = ('FUSE_READDIR', 'FUSE_READDIRPLUS')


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
    requests = OPCODE.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(requests), raw[:1024]
    assert len({c for c, _, _ in requests}) == 1, raw[:1024]
    assert len({(c, u) for c, u, _ in requests}) == len(requests), raw[:1024]
    order = [op for _, _, op in requests]
    counts = Counter(order)
    assert counts['FUSE_OPENDIR'] == counts['FUSE_RELEASEDIR'] == 1, counts
    pages = [op for op in order if op in PAGES]
    return dict(elapsed_ns=elapsed_ns, requests=dict(sorted(counts.items())), page_order=pages)


def main(cli, scratch, rounds):
    workload.require_private_runtime()
    workload.configure('one')
    expected = {f'entry-{i:05d}-' + 'x' * 84: (0o640 | ((i % 2) << 2), 17 + (i % 31) * 128)
                for i in range(reference.ENTRIES)}
    with tempfile.TemporaryDirectory(prefix='cold-directory-trace-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        with pool.member.open('xb') as member:
            member.truncate(2 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('populate', '--options', 'noatime')
        reference.seed(pool.mnt, expected)
        pool.export()
        instance = stack.enter_context(reference.trace_instance())
        for seq in range(rounds):
            for strict in ((False, True) if seq % 2 == 0 else (True, False)):
                opts = ('--coherency', 'strict') if strict else ()
                for attrs in ((False, True) if (seq + strict) % 2 == 0 else (True, False)):
                    pool.mount(f'{seq}-{strict}-{attrs}', '--read-only', '--options', 'noatime', *opts)
                    try:
                        # Read only Pool status before the first listing. Do not
                        # look up the directory being measured or its children.
                        assert pool.status()['mounted_cache_host_admission'] == 'reserved'
                        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
                        for phase in ('first', 'warm'):
                            result = trace_turn(instance, pool.mnt / 'listing', expected, attrs)
                            print(json.dumps(dict(round=seq, strict=strict, attrs=attrs, phase=phase,
                                                  entries=len(expected), **result)), flush=True)
                    finally:
                        pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = p.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
