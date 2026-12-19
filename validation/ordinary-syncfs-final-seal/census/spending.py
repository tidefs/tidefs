# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Account for raw Store records separately from transient admission credit."""
from bisect import bisect_right
from collections import Counter, defaultdict


def check_spending(text):
    rows = [row.split() for row in text.splitlines() if row.startswith(('CENSUS-', 'SPEND-'))]
    turns = [list(map(int, row[2:])) for row in rows if row[0] == 'CENSUS-TURN']
    ends = [val[-1] for val in turns]
    assert len(turns) == 64
    requests, active, covered, unstaged = {}, {}, [], []
    labels, parts = {}, defaultdict(list)
    content = None
    for tag, *values in rows:
        if tag == 'CENSUS-REQUEST':
            at, unique, op, ino, flags = map(int, values)
            idx = bisect_right(ends, at)
            if idx < len(turns) and turns[idx][0] <= at and op in (4, 9, 16, 50):
                label = {4: 'setattr', 9: 'mkdir', 16: 'write-cache' if flags & 1 else 'write', 50: 'syncfs'}[op]
                active[unique] = idx, label, ino
                requests[unique] = active[unique]
        elif tag == 'CENSUS-REPLY':
            active.pop(int(values[1]), None)
        elif tag.startswith('SPEND-'):
            request = next(iter(active)) if len(active) == 1 else None
            label = requests[request][1] if request else 'outside'
            parts[label].append((tag, values))
            if tag == 'SPEND-CONTENT-BEGIN':
                assert content is None and len(values) == 1
                content = request, int(values[0])
            elif tag == 'SPEND-CONTENT-END':
                assert content == (request, int(values[0])) and values[1] == '1'
                content = None
            elif tag == 'SPEND-RECORD':
                _, kind, role, start, payload, length, staged = values
                assert kind in ('1', '2', '3') and staged in ('0', '1')
                assert int(length) > int(payload)
                if staged == '1':
                    unstaged.append((int(start), int(length)))
                key = (request, content[1] if content else None)
                labels.setdefault(key, Counter())[f'{role}:{kind}'] += int(length)
            elif tag == 'SPEND-TRANSFER':
                start, length, tail = map(int, values)
                end = start + length
                assert tail == 1 and unstaged and unstaged[0][0] == start, (values, unstaged[:3])
                frontier = start
                for off, count in unstaged:
                    assert off == frontier
                    frontier += count
                assert 0 < end - frontier <= 4096
                covered.append(end - frontier)
                unstaged.clear()
    assert not unstaged and not content and not active
    assert len(covered) >= 64 and len(set(covered)) == 1
    output = {'transfers': len(covered), 'transfer_tail_bytes': covered[0],
              'records_bytes': defaultdict(Counter), 'per_request': defaultdict(Counter),
              'diagnostic_events': defaultdict(Counter)}
    for (uid, ino), counts in labels.items():
        subject = requests[uid][1] if uid else 'outside'
        subject += '/content' if ino is not None else '/other'
        output['records_bytes'][subject].update(counts)
        if uid is not None:
            summary = ', '.join(f'{key}={value}' for key, value in sorted(counts.items()))
            output['per_request'][subject][summary] += 1
    for label, events in parts.items():
        for tag, values in events:
            if tag in ('SPEND-FILE', 'SPEND-LEDGER', 'SPEND-STAGED', 'SPEND-CANDIDATE', 'SPEND-CHECKPOINT'):
                if tag == 'SPEND-FILE':
                    values = values[1:]  # inode identity is carried by the FUSE request
                output['diagnostic_events'][label][' '.join((tag, *values))] += 1
    assert sum(count for label in ('write', 'write-cache') for values, count in
               output['diagnostic_events'][label].items() if values.startswith('SPEND-FILE ')) == 128
    return output
