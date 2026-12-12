# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute guest sync wall time to intervals with or without member I/O."""

from collections import Counter
import re

LINE = re.compile(r'^\s*.*-(\d+)\s+\[\d+\]\s+\S+\s+(\d+)\.(\d{6}):\s+(.*)$')
BLOCK = re.compile(r'^block_rq_(issue|complete): (\d+,\d+) ([A-Z]+) '
                   r'(?:\d+ )?\(\) (\d+) \+ (\d+) (?:[a-z]+,\d+,\d+ )?\[(.*)\]$')
ENTER = re.compile(r'^sys_fdatasync\(fd: (?:\d+|0x[0-9a-f]+)\)$')
BUFFER = re.compile(r'^# entries-in-buffer/entries-written: (\d+)/(\d+)\s+#P:2$')
LOSS = re.compile(r'^\s*(overrun|commit overrun|dropped events):\s*(\d+)\s*$')


def require(ok, reason):
    if not ok:
        raise ValueError(f'incomplete member trace: {reason}')


def read_trace(rows, writes):
    (first,) = (i for i, row in enumerate(rows) if row.startswith('M2:member-trace-begin '))
    (last,) = (i for i, row in enumerate(rows) if row == 'M2:member-trace-end')
    require(first < last, 'trace marker order')
    _, pid, *devices = rows[first].split()
    devices = [d.replace(':', ',') for d in devices]
    require(len(set(devices)) == len(devices) == 2, 'expected two distinct devices')
    rows = rows[first + 1:last]
    loss = Counter()
    for row in rows:
        match = LOSS.fullmatch(row)
        if match:
            key, value = match.groups()
            require(int(value) == 0, row.strip())
            loss[key] += 1
    require(loss == {'overrun': 2, 'commit overrun': 2, 'dropped events': 2}, 'lost-event counters')

    (header,) = (m for row in rows if (m := BUFFER.fullmatch(row)))
    retained, written = map(int, header.groups())
    require(retained == written > 0, 'trace buffer was truncated')

    pending = Counter()
    counts = {device: Counter() for device in devices}
    active = flushing = completed = 0
    sync_total = overlap = flush_overlap = 0
    seen = previous = 0
    start = None
    for row in rows:
        line = LINE.fullmatch(row)
        require(line or ('block_rq_' not in row and 'sys_fdatasync' not in row), 'unparsed event: ' + row)
        if not line:
            continue
        seen += 1
        caller, secs, usecs, event = line.groups()
        tick = int(secs) * 1_000_000 + int(usecs)
        require(tick >= previous, 'time moved backwards')
        if start is not None:
            overlap += (tick - previous) if active else 0
            flush_overlap += (tick - previous) if flushing else 0
        previous = tick
        if caller == pid and event.startswith('sys_fdatasync'):
            if ENTER.fullmatch(event):
                require(start is None, 'duplicate syscall entry')
                start = tick
            else:
                require(event == 'sys_fdatasync -> 0x0' and start is not None and tick > start,
                        'unpaired or failed sync: ' + event)
                sync_total += tick - start
                completed += 1
                start = None
            continue
        if not event.startswith('block_rq_'):
            continue
        match = BLOCK.fullmatch(event)
        require(match, 'unparsed block event: ' + event)
        phase, device, operation, sector, count, status = match.groups()
        if device not in counts:
            continue
        is_flush = operation == 'FF' and count == '0'
        # The issued flush has no data sector. The virtio completion may
        # report the sentinel sector instead of the printed issue sector.
        if is_flush:
            require(sector in ('0', '18446744073709551615'), 'unexpected flush sector: ' + event)
            sector = '0'
        # Linux also completes the original empty write after its flush
        # sequence. It never entered the device, so has no issue interval.
        if phase == 'complete' and operation == 'WS' and sector == count == '0':
            require(status == '0', 'empty write completion failed: ' + event)
            continue
        key = (device, operation, sector, count)
        if phase == 'issue':
            pending[key] += 1
            active += 1
            flushing += is_flush
            if start is not None:
                kind = 'flush' if is_flush else 'read' if 'R' in operation else 'write' if 'W' in operation else 'other'
                counts[device][kind] += 1
        else:
            require(status == '0' and pending[key] > 0,
                    'completion without matching full issue or with error: ' + event)
            pending[key] -= 1
            active -= 1
            flushing -= is_flush
    require(seen == written, 'trace text does not match the retained event count')
    require(start is None and completed == writes, 'wrong number of complete syncs')
    require(active == 0 and flushing == 0, 'unclosed member requests')
    require(all(c['flush'] > 0 for c in counts.values()), 'no flush issued on one or both members')
    require(0 < flush_overlap <= overlap <= sync_total, 'invalid overlap')
    return dict(member_trace_sync_us=sync_total, member_trace_io_overlap_us=overlap,
                member_trace_flush_overlap_us=flush_overlap,
                member_trace_without_active_io_us=sync_total - overlap,
                member_trace_issues_during_sync=counts)
