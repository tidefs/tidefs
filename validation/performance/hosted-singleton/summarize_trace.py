#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join mounted singleton application timings, FUSE requests and member calls."""

import argparse
from collections import Counter, defaultdict
import json
from math import ceil
from pathlib import Path
import re
import struct

EVENT = struct.Struct('<6Qq2I')
DATA_PHASES = ('prepare', 'commit', 'selector', 'tail', 'final')
COMMIT_PHASES = ('body', 'allocator', 'stage', 'metadata', 'root_inputs', 'checkpoint')
DETAIL = rb'(?: ' + rb' '.join(f'{name}_ns=(\\d+)'.encode() for name in COMMIT_PHASES) + rb')?'
DATA_TRACE = re.compile(rb'tidefs-data-phase: ino=(\d+) outcome=(inline|continued|clean) '
                        + rb' '.join(f'{name}_ns=(\\d+)'.encode() for name in DATA_PHASES) + DETAIL + rb'\n')


def bounds(spans, start, end):
    return [(max(left, start), min(right, end)) for left, right in spans
            if left < end and start < right]


def occupied(spans):
    end = total = 0
    for left, right in sorted(spans):
        total += max(0, right - max(left, end))
        end = max(end, right)
    return total


def percentile(values, fraction):
    return round(sorted(values)[ceil(len(values) * fraction) - 1] / 1e6, 3)


def summary(values):
    return {'p50_ms': percentile(values, .5), 'p95_ms': percentile(values, .95)}


def load(path):
    return list(EVENT.iter_unpack(path.read_bytes()))


def read_row(path):
    app = json.loads((path / 'app.json').read_text())
    owner, provider = (load(path / f'{role}.bin') for role in ('owner', 'provider'))
    assert len(app['files']) == len({file['inode'] for file in app['files']}) == 16
    requests = defaultdict(list)
    replies = {}
    for start, end, unique, inode, caller, length, result, kind, opcode in owner:
        if kind == 1:
            requests[inode].append((end, unique, opcode))
        if kind == 2 and unique:
            assert unique not in replies
            replies[unique] = (start, end, result)
    media = {role: [(event[0], event[1]) for event in stream if event[7] >= 3]
             for role, stream in [('owner', owner), ('provider', provider)]}
    groups = defaultdict(list)
    routing_path = path / 'routing.log'
    routing = routing_path.read_bytes() if routing_path.exists() else b''
    parked = {int(unique) for unique in re.findall(rb'fuse file barrier parked unique=(\d+)', routing)}
    file_sync = app.get('file_sync', 'fsync')
    phases = {'open': 14, 'write': 16, file_sync: 20, 'flush': 25}
    data_sync = {}
    if file_sync == 'fdatasync':
        for match in DATA_TRACE.finditer(routing):
            inode, outcome, *values = match.groups()
            inode = int(inode)
            assert inode not in data_sync, inode
            for_calc = dict(zip(DATA_PHASES + COMMIT_PHASES, (int(x) if x else 0 for x in values)))
            subtotal = sum(for_calc[k] for k in COMMIT_PHASES)
            assert subtotal <= for_calc['commit'], (inode, for_calc)
            data_sync[inode] = (outcome.decode(), for_calc, values[len(DATA_PHASES)] is not None)
        assert data_sync.keys() == {file['inode'] for file in app['files']}, data_sync.keys()
    by_outcome = defaultdict(list)
    commit_by_outcome = defaultdict(list)
    start, end = app['window']
    counts = {}
    for role, stream in [('owner', owner), ('provider', provider)]:
        counts[role] = Counter((event[7], event[5]) for event in stream
                               if event[7] >= 3 and start <= event[0] <= end)
    for file in app['files']:
        for (phase, opcode), (begin, finish) in zip(phases.items(), file['stages']):
            hits = [(rx, unique) for rx, unique, op in requests[file['inode']]
                    if op == opcode and begin <= rx <= finish]
            assert len(hits) == 1, (file['name'], phase, hits)
            rx, unique = hits[0]
            tx, tx_end, result = replies[unique]
            assert rx <= tx <= finish and result == 0, (file['name'], phase, result)
            groups[phase].append({
                'unique': unique, 'app': finish - begin, 'pre_ingress': rx - begin, 'dispatch_to_reply': tx - rx,
                'reply_to_syscall_return': finish - tx,
                'member_overlap': occupied(bounds(media['owner'] + media['provider'], rx, tx)),
            })
            if phase == 'fdatasync':
                outcome, durations, detailed = data_sync[file['inode']]
                assert sum(durations[k] for k in DATA_PHASES) <= tx - rx, (file['name'], outcome, durations)
                by_outcome[outcome].append({**groups[phase][-1], **durations})
                if detailed:
                    commit_by_outcome[outcome].append(durations)
        # RELEASE can arrive after close returns. Retain the timing relation,
        # but do not assume completion must follow RELEASE acknowledgement.
        close_end = file['stages'][-1][-1]
        releases = [(rx, unique) for rx, unique, op in requests[file['inode']]
                    if op == 18 and rx >= file['stages'][-1][0]]
        assert len(releases) == 1, (file['name'], releases)
        rx, unique = releases[0]
        assert unique in replies, (file['name'], unique)
        groups['release'].append({'ingress_no_earlier_than_close_return': rx >= close_end,
                                  'reply_after_close_return': replies[unique][0] >= close_end})
    out = {'row': path.name, 'phases': {phase: {key: summary([s[key] for s in samples])
                                              for key in samples[0] if key != 'unique'}
                                      for phase, samples in groups.items() if phase != 'release'},
           'release': {key: sum(s[key] for s in groups['release']) for key in groups['release'][0]},
           'member': {role: {'call_counts': {f'{kind}/{size}': n for (kind, size), n in sorted(count.items())},
                             'wall_union_pct': round(100 * occupied(bounds(media[role], start, end)) /
                                                     (end - start), 2)}
                      for role, count in counts.items()}}
    out['union_member_wall_pct'] = round(100 * occupied(bounds(media['owner'] + media['provider'], start, end)) /
                                         (end - start), 2)
    for phase in ('write', 'flush'):
        slow = sorted(groups[phase], key=lambda sample: sample['app'])[-4:]
        total = sum(s['app'] for s in slow)
        if routing_path.exists() and phase == 'flush':
            out['flush_admission_wait'] = {
                'total_parked': sum(s['unique'] in parked for s in groups[phase]),
                'slowest_four_parked': sum(s['unique'] in parked for s in slow),
            }
        out[f'slowest_four_{phase}'] = {key: round(100 * sum(s[key] for s in slow) / total, 2)
                                        for key in ('pre_ingress', 'dispatch_to_reply', 'member_overlap')}
    if by_outcome:
        out['data_sync'] = {
            outcome: {'count': len(samples),
                      'wall_ms': {key: round(sum(s[key] for s in samples) / 1e6, 3)
                                  for key in ('app', 'pre_ingress', 'dispatch_to_reply', *DATA_PHASES)},
                      'operation_ms': {key: summary([s[key] for s in samples]) for key in DATA_PHASES}}
            for outcome, samples in sorted(by_outcome.items())
        }
    if commit_by_outcome:
        out['commit_detail'] = {
            outcome: {'count': len(samples),
                      'wall_ms': {key: round(sum(s[key] for s in samples) / 1e6, 3)
                                  for key in ('commit', *COMMIT_PHASES)}}
            for outcome, samples in sorted(commit_by_outcome.items())
        }
    return out


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('rows', type=Path, nargs='+')
    args = parser.parse_args()
    for path in args.rows:
        print(json.dumps(read_row(path), sort_keys=True))
