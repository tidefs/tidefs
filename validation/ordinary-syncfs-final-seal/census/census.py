# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join guest monotonic intervals, FUSE IDs and member I/O on one mount."""
from bisect import bisect_right
from collections import Counter, defaultdict


def check_census(text):
    turns, req, reply, calls, choices = [], {}, {}, [], defaultdict(list)
    for row in text.splitlines():
        if not row.startswith(('CENSUS-', 'BENCH-BOUNDS ', 'BENCH-SETTLE-')):
            continue
        tag, *values = row.split()
        if tag == 'BENCH-BOUNDS':
            _, closed = map(int, values)
        elif tag == 'BENCH-SETTLE-begin':
            settle, = map(int, values)
        elif tag == 'BENCH-SETTLE-end':
            exported, = map(int, values)
        elif tag == 'CENSUS-TURN':
            turn, *times = map(int, values)
            assert len(times) == 5 and times == sorted(set(times))
            assert turn == len(turns) + 1 and (not turns or turns[-1][-1] <= times[0])
            turns.append(times)
        elif tag == 'CENSUS-REQUEST':
            t, uid, op, ino, flags = map(int, values)
            assert uid not in req
            req[uid] = t, op, ino, flags
        elif tag == 'CENSUS-REPLY':
            t, uid, error = map(int, values)
            assert uid not in reply
            reply[uid] = t, error
        elif tag == 'CENSUS-SYNC':
            lo, hi, kind, result = values
            assert kind in ('F', 'D') and result == '0'
            calls.append((int(lo), int(hi), kind))
        elif tag == 'CENSUS-CHOICE':
            lo, hi, slot, generation, receipt, result = map(int, values)
            assert slot in (0, 1, 2) and result == 216 and 0 < lo <= hi and generation > 0
            choices[generation, receipt].append((lo, hi, slot))
    assert len(turns) == 64 and turns[-1][-1] <= closed <= settle <= exported
    ends = [val[-1] for val in turns]
    phases, requests, crossing = defaultdict(Counter), Counter(), Counter()
    syncs, request_intervals = {}, []
    per_turn = [Counter() for _ in turns]
    for uid, (lo, op, ino, flags) in req.items():
        index = bisect_right(ends, lo)
        if index == len(turns) or lo < turns[index][0] or op not in (4, 9, 16, 50):
            continue
        hi, error = reply[uid]
        assert lo <= hi <= ends[index] and not error
        begin, made, first, entering, done = turns[index]
        if op == 4:
            kind = f'setattr:0x{flags:x}'
        elif op == 9:
            assert begin <= lo <= hi <= made
            kind = 'mkdir'
        elif op == 50:
            assert entering <= lo <= hi <= done and index not in syncs
            syncs[index] = lo, hi
            kind = 'opcode50'
        else:
            if flags & 1:
                kind = 'page-writeback'
            else:
                assert made <= lo <= hi <= entering
                kind = 'foreground-write'
            assert ino != 0
        requests[kind] += 1
        per_turn[index][kind] += 1
        request_intervals.append((lo, hi, kind, ino))
    assert len(syncs) == 64 and all(t['mkdir'] == t['opcode50'] == 1 for t in per_turn)

    def phase(t):
        if t < turns[0][0]:
            return 'before first turn'
        idx = bisect_right(ends, t)
        if idx == len(turns):
            if t < closed:
                return 'close'
            if t < settle:
                return 'before export'
            return 'export' if t <= exported else 'after export'
        begin, made, first, entering, _ = turns[idx]
        start, answer = syncs[idx]
        bounds = (begin, made, first, entering, start, answer)
        return ('between turns', 'mkdir', 'pwrite a', 'pwrite b', 'pre-opcode50',
                'opcode50', 'after opcode50 reply')[bisect_right(bounds, t)]

    def count(lo, hi, kind):
        assert 0 < lo <= hi
        f = phase(lo)
        phases[f][kind] += 1
        if f != phase(hi):
            crossing[kind] += 1

    for lo, hi, kind in calls:
        count(lo, hi, kind)
    last_receipt = None
    shapes, source = Counter(), Counter()
    turn_choices = [Counter() for _ in turns]
    for key in sorted(choices, key=lambda key: min(row[0] for row in choices[key])):
        receipt = key[1]
        copies = sorted(choices[key])
        slots = [slot for _, _, slot in copies]
        shapes[''.join(map(str, slots))] += 1
        for lo, hi, slot in copies:
            count(lo, hi, ('normal1', 'normal2', 'witness')[slot])
        if len(slots) != 3 or set(slots) != {0, 1, 2} or slots[0] != 2:
            raise AssertionError(f'not one complete witness + two choices: {key}: {slots}')
        lo, hi = copies[0][0], max(end for _, end, _ in copies)
        changed = last_receipt != receipt
        count(lo, hi, 'changed receipt' if changed else 'same receipt')
        last_receipt = receipt
        index = bisect_right(ends, lo)
        if index < len(turns) and lo >= turns[index][0]:
            matches = [(kind, ino) for start, done, kind, ino in request_intervals if start <= lo <= hi <= done]
            assert len(matches) == 1, (key, matches)
            kind, ino = matches[0]
            label = f'{kind} inode {ino}'
            source[label] += 1
            turn_choices[index][label] += 1
    assert sum(c['changed receipt'] for c in phases.values()) > 0, 'no complete selector transitions observed'
    patterns = Counter(', '.join(f'{key} x{n}' for key, n in sorted(turn.items())) for turn in turn_choices)
    return {'request_counts': requests, 'phases': phases, 'crossings': crossing,
            'choice_shapes': shapes, 'application_choice_requests': source, 'choice_patterns_per_turn': patterns}
