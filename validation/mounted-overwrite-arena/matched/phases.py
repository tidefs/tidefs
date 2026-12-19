#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute wall time from the two serial placements and one syncfs per turn."""

import argparse
import json
from pathlib import Path
import re
from statistics import median


WRITE = '''owner-write-admit owner-write-send host-ticket host-queue host-worker
host-buffer host-member host-worker-done host-result owner-write-result owner-write-reply'''.split()
BARRIER = '''sync-ingress owner-publish-send publisher-enter plan-prepare stage-writes
selector-enter witness-write witness-flush witness-sealed closure-verify closure-bodies
closure-verified normal-write normal-flush normal-sealed selector-exit owner-selected-recv
owner-installed sync-verify sync-reply'''.split()


def intervals(path):
    text = path.read_text(errors='replace')
    trace = sorted((int(t), name) for t, name in re.findall(r'^ARENA-PHASE (\d+) ([a-z-]+)$', text, re.M))
    previous, = map(int, re.findall(r'^BENCH-BOUNDS (\d+) \d+$', text, re.M))
    turns = [list(map(int, row.split())) for row in re.findall(r'^BENCH-TURN ([ 0-9]+)$', text, re.M)]
    assert turns and re.search(r'^BENCH-OK$', text, re.M), path
    trace = [phase for phase in trace if previous <= phase[0] <= turns[-1][-1]]
    layout = WRITE * 2 + BARRIER
    assert [name for _, name in trace] == layout * len(turns), path
    assert all(a[0] < b[0] for a, b in zip(trace, trace[1:])), path
    for index, (_, cycle, mkdir, alpha, beta, barrier, end) in enumerate(turns):
        data = trace[index * len(layout):(index + 1) * len(layout)]
        assert previous <= end - cycle and end - cycle + mkdir <= data[0][0], (path, index)
        previous = end
        result = {'cycle': cycle, 'mkdir_app': mkdir, 'write_app': alpha + beta, 'sync_app': barrier}
        for start, duration in [(0, alpha), (len(WRITE), beta)]:
            marks = dict((name, t) for t, name in data[start:start + len(WRITE)])
            first, last = marks[WRITE[0]], marks[WRITE[-1]]
            assert last - first <= duration and last < end - barrier, (path, index, marks)
            result['write_outside_owner'] = result.get('write_outside_owner', 0) + duration - (last - first)
            for label, wait in zip(WRITE, WRITE[1:]):
                result[label] = result.get(label, 0) + marks[wait] - marks[label]
        marks = dict((name, t) for t, name in data[-len(BARRIER):])
        first, last = marks[BARRIER[0]], marks[BARRIER[-1]]
        assert end - barrier <= first <= last <= end, (path, index, marks)
        result['sync_before_owner'] = first - (end - barrier)
        result['sync_after_reply'] = end - last
        for label, wait in zip(BARRIER, BARRIER[1:]):
            result[label] = marks[wait] - marks[label]
        result['both_member_flushes'] = result['witness-flush'] + result['normal-flush']
        yield result


def describe(rows):
    keys = rows[0].keys()
    return {key: {'median_ms': median(row[key] for row in rows) / 1e6,
                  'mean_ms': sum(row[key] for row in rows) / len(rows) / 1e6}
            for key in keys}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('logs', type=Path, nargs='+')
    args = parser.parse_args()
    rows = [row for log in args.logs for row in intervals(log)]
    print(json.dumps({'turns': len(rows), 'phases': describe(rows)}, sort_keys=True, indent=2))


if __name__ == '__main__':
    main()
