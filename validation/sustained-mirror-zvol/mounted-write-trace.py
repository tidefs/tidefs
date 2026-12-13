# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute nested wall time in one mounted volume's serial writes."""
import re
import subprocess as sp
import zlib


def probe_offsets(binary):
    names = ('apply_mounted_volume_edit', 'checkpoint_before_mounted_volume_write')
    symbols = sp.check_output(['nm', '--defined-only', str(binary)], text=True, timeout=30)
    headers = sp.check_output(['readelf', '-Wl', str(binary)], text=True, timeout=15)
    loads = [line.split() for line in headers.splitlines() if line.startswith('  LOAD')]
    executable = [(int(row[1], 16), int(row[2], 16), int(row[4], 16))
                  for row in loads if 'E' in row[6:-1]]
    offsets = []
    for name in names:
        pattern = rf'^([0-9a-f]+) [tT] \S*{len(name)}{name}17h[0-9a-f]{{16}}E$'
        (address,) = map(lambda value: int(value, 16), re.findall(pattern, symbols, re.M))
        (offset,) = [off + address - base for off, base, size in executable
                     if base <= address < base + size]
        offsets.append(hex(offset))
    return ' '.join(offsets) + '\n'


def trace_device(path):
    return ['-chardev', f'file,id=mounted-trace,path={path.replace(",", ",,")}',
            '-device', 'virtio-serial-pci,id=mounted-trace-bus',
            '-device', 'virtserialport,bus=mounted-trace-bus.0,chardev=mounted-trace,name=tidefs.write-trace']


def read_trace(path, rows, summary):
    with path.open('rb') as stream:
        compressed = stream.read((2 << 20) + 1)
    if not 0 < len(compressed) <= 2 << 20:
        raise RuntimeError('missing or oversized mounted-write trace')
    gzip = zlib.decompressobj(wbits=31)
    try:
        raw = gzip.decompress(compressed, 8 << 20)
    except zlib.error as error:
        raise RuntimeError('invalid compressed mounted-write trace') from error
    if not gzip.eof or gzip.unused_data or gzip.unconsumed_tail:
        raise RuntimeError('truncated, oversized or trailing mounted-write trace')
    trace = raw.decode('ascii').splitlines()
    (counts,) = (m.groups() for row in trace if (m := re.match(
        r'^# entries-in-buffer/entries-written:\s+(\d+)/(\d+)\s', row)))
    (_, _, _, cut, _, _) = next(row.split() for row in rows if row.startswith('M2:mixed-file-sync '))
    cut = int(cut)
    (_, count, start, end, _, _) = next(row.split() for row in rows if row.startswith('M2:mixed-volume-sync '))
    count, start, end = map(int, (count, start, end))
    _, export = next(row.split() for row in rows if row.startswith('M2:mixed-exported '))
    if tuple(map(int, counts)) != (4 * count,) * 2:
        raise RuntimeError(f'lost or unexpected mounted write events: {counts}, {count=}')
    pattern = re.compile(r'^\s*.+?-(\d+)\s+\[\d+\]\s+\S+\s+(\d+)\.(\d{6}):\s+'
                         r'(write_in|checkpoint_in|checkpoint_out|write_out): ')
    order = ('write_in', 'checkpoint_in', 'checkpoint_out', 'write_out')
    tid = None
    calls, after_file = 0, 0
    checkpoint_ns = backend_ns = 0
    previous = start // 1000 * 1000
    stamps = []
    for row in trace:
        if not row.strip() or row.lstrip().startswith('#'):
            continue
        match = pattern.match(row)
        if match is None:
            raise RuntimeError(f'unexpected mounted-write trace event: {row}')
        thread, seconds, micros, event = match.groups()
        tick = int(seconds) * 1_000_000_000 + int(micros) * 1000
        tid = tid or thread
        if thread != tid or event != order[len(stamps)] or not previous <= tick <= end:
            raise RuntimeError(f'unordered or misbound mounted-write trace event: {row}')
        previous = tick
        stamps.append(tick)
        if len(stamps) == len(order):
            a, b, c, d = stamps
            calls += 1
            after_file += d > cut
            backend_ns += max(0, d - max(cut, a))
            checkpoint_ns += max(0, c - max(cut, b))
            stamps.clear()
    if calls != count or stamps or int(export) <= end:
        raise RuntimeError(f'incomplete mounted-write trace: {calls}/{count}, {stamps=}')
    # tracefs prints microseconds. Each measured interval can gain up to
    # one microsecond through truncation even though it fits the syscall.
    if not 0 <= checkpoint_ns <= backend_ns <= summary['volume_tail_write_ms'] * 1e6 + count * 1000:
        raise RuntimeError('mounted-write time exceeds its client pwrite phase')
    return dict(mounted_write_calls=calls, mounted_writes_returning_after_file_sync=after_file,
                mounted_write_tail_ms=backend_ns / 1e6, mounted_checkpoint_tail_ms=checkpoint_ns / 1e6)
