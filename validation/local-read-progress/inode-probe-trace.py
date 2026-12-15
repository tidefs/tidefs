#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute inode ARC probes to the FUSE requests from an application call."""

import argparse
from collections import Counter
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import re
import tempfile

spec = importlib.util.spec_from_file_location('xattr', Path(__file__).with_name('xattr-scan-reference.py'))
xattr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(xattr)
workload = xattr.workload
TRACE = Path('/sys/kernel/tracing/instances')
ARC_KEYS = ('hits', 'misses', 't1_hits', 't2_hits', 'pressure_replacements', 'evictions',
            'insertions', 'budget_refusals')


def main(cli, scratch, *, check_baseline):
    workload.require_private_runtime()
    workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='inode-probe-trace-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('populate', '--options', 'noatime')
        xattr.seed(pool.mnt)
        pool.export()
        pool.mount('trace', '--read-only', '--options', 'noatime')
        paths = [pool.mnt / 'attrs' / str(i) for i in range(xattr.HOT + xattr.COLD)]
        trace = TRACE / f'tidefs-inode-probe-{os.getpid()}'
        trace.mkdir()
        stack.callback(trace.rmdir)
        send = trace / 'events/fuse/fuse_request_send'
        control = trace / 'tracing_on'
        control.write_text('0')
        (send / 'filter').write_text(f'common_pid == {os.getpid()}')
        (send / 'enable').write_text('1')

        def phase(name, ops):
            initial, _ = xattr.tide_stats(pool, True)
            (trace / 'trace').write_text('')
            control.write_text('1')
            try:
                for op in ops:
                    op()
            finally:
                control.write_text('0')
            raw = (trace / 'trace').read_text()
            sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
            assert sizes and sizes[1] == sizes[2], raw[:1024]
            events = re.findall(r'opcode \d+ \((FUSE_\w+)\)', raw)
            final, gauges = xattr.tide_stats(pool, True)
            counters = {k: final[k] - initial[k] for k in ARC_KEYS}
            print(json.dumps(dict(phase=name, events=Counter(events), counters=counters, **gauges)), flush=True)
            return events, counters

        def read(index, target):
            assert os.getxattr(target, xattr.KEY) == xattr.expected(index)

        def reads(indices):
            return (lambda i=i: read(i, paths[i]) for i in indices)

        def open_path(index):
            fd = os.open(paths[index], os.O_PATH)
            try:
                assert os.fstat(fd).st_size == 0
            finally:
                os.close(fd)

        def check(sample, events, **counts):
            if check_baseline:
                sequence, observed = sample
                assert sequence == events, (sequence, events)
                assert all(observed[k] == v for k, v in counts.items()), (observed, counts)

        hot = range(xattr.HOT)
        phase('fill', reads(hot))
        check(phase('warm', reads(hot)), ['FUSE_GETXATTR'] * len(hot), hits=len(hot), misses=0)
        first = xattr.HOT + 112
        phase('fill-to-pressure', reads(range(xattr.HOT, first)))
        check(phase('lookup-and-stat', [lambda: open_path(first)]), ['FUSE_LOOKUP', 'FUSE_GETATTR'],
              hits=0, misses=2, pressure_replacements=1, budget_refusals=2)
        check(phase('xattr-after-stat', reads([first])), ['FUSE_GETXATTR'],
              t1_hits=1, misses=0, pressure_replacements=0)
        cold = first + 1
        check(phase('untouched-path', reads([cold])), ['FUSE_LOOKUP', 'FUSE_GETATTR', 'FUSE_GETXATTR'],
              t1_hits=1, misses=2, pressure_replacements=1, budget_refusals=2)
        with paths[cold].open('rb', buffering=0) as reader:
            check(phase('warm-fd', [lambda: read(cold, reader.fileno())]), ['FUSE_GETXATTR'],
                  t2_hits=1, misses=0, pressure_replacements=0)
        pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--check-baseline', action='store_true', help='require the measured Linux baseline sequence and ARC effects')
    args = p.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), check_baseline=args.check_baseline)
