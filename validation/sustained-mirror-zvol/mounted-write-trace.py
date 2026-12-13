# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute nested wall time in one mounted volume's serial writes."""
import re
import subprocess as sp
import zlib


BASE = {'write': 'apply_mounted_volume_edit',
        'checkpoint': 'checkpoint_before_mounted_volume_write'}
# At this installed ELF the compiler inlines the mounted reclaim wrapper
# and emits several retirement specializations. Use only its actual call chain.
PHASES = {'protect': 'advance_idle_reclaim_protection',
          'drain': 'drain_idle_queue',
          'retire': 'checkpoint17h331069cbd2c7deaaE',
          'ancestry': 'begin_raw_named_retirement17h295ca3c1a5fcc3a6E',
          'select': 'select17h428c3ce9e25822bbE'}
PARENTS = {'write': None, 'checkpoint': 'write', 'protect': 'checkpoint',
           'drain': 'checkpoint', 'retire': 'checkpoint',
           'ancestry': 'retire', 'select': 'retire'}
PHASE_CLI = '0ee37dbea2dc1ed1a1b0a41126b32a388289e6fb49297a760c6c27c41dbd43d6'


def probe_offsets(binary, phases=False):
    names = BASE | PHASES if phases else BASE
    symbols = sp.check_output(['nm', '--defined-only', str(binary)], text=True, timeout=30)
    headers = sp.check_output(['readelf', '-Wl', str(binary)], text=True, timeout=15)
    loads = [line.split() for line in headers.splitlines() if line.startswith('  LOAD')]
    executable = [(int(row[1], 16), int(row[2], 16), int(row[4], 16))
                  for row in loads if 'E' in row[6:-1]]
    offsets = []
    for event, name in names.items():
        if '17h' not in name:
            name = rf'{len(name)}{name}17h[0-9a-f]{{16}}E'
        pattern = rf'^([0-9a-f]+) [tT] \S*{name}$'
        (address,) = map(lambda value: int(value, 16), re.findall(pattern, symbols, re.M))
        (offset,) = [off + address - base for off, base, size in executable
                     if base <= address < base + size]
        offsets.append(f'{event} {offset:#x}\n')
    return ''.join(offsets)



def trace_device(path):
    return ['-chardev', f'file,id=mounted-trace,path={path.replace(",", ",,")}',
            '-device', 'virtio-serial-pci,id=mounted-trace-bus',
            '-device', 'virtserialport,bus=mounted-trace-bus.0,chardev=mounted-trace,name=tidefs.write-trace']


def read_trace(path, rows, summary, phases=False):
    byte_limit = (4 if phases else 2) << 20
    with path.open('rb') as stream:
        compressed = stream.read(byte_limit + 1)
    if not 0 < len(compressed) <= byte_limit:
        raise RuntimeError('missing or oversized mounted-write trace')
    gzip = zlib.decompressobj(wbits=31)
    try:
        raw = gzip.decompress(compressed, (24 if phases else 8) << 20)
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
    available, written = map(int, counts)
    if available != written or (not phases and available != 4 * count):
        raise RuntimeError(f'lost or unexpected mounted write events: {counts}, {count=}')
    pattern = re.compile(r'^\s*.+?-(\d+)\s+\[\d+\]\s+\S+\s+(\d+)\.(\d{6}):\s+'
                         r'([a-z]+)_(in|out): ')
    names = BASE | PHASES if phases else BASE
    totals = dict.fromkeys(names, 0)
    entered = dict.fromkeys(names, 0)
    stack = []
    write_threads = {m[1] for row in trace if (m := pattern.match(row)) and m[4] in BASE}
    if len(write_threads) != 1:
        raise RuntimeError('mounted write and checkpoint probes did not report one worker')
    tid, = write_threads
    calls = after_file = seen = checkpoints = 0
    previous = start // 1000 * 1000
    for row in trace:
        if not row.strip() or row.lstrip().startswith('#'):
            continue
        match = pattern.match(row)
        if match is None:
            raise RuntimeError(f'unexpected mounted-write trace event: {row}')
        thread, seconds, micros, event, edge = match.groups()
        tick = int(seconds) * 1_000_000_000 + int(micros) * 1000
        if event not in names:
            raise RuntimeError(f'unexpected mounted-write trace phase: {row}')
        seen += 1
        # Other carriers also use the retirement routines. Only the exact
        # volume-write worker while its checkpoint is active contributes.
        if event in PHASES and (thread != tid or len(stack) < 2):
            continue
        if thread != tid or not previous <= tick <= end:
            raise RuntimeError(f'unordered or misbound mounted-write trace event: {row}')
        previous = tick
        if edge == 'in':
            if PARENTS[event] != (stack[-1][0] if stack else None):
                raise RuntimeError(f'wrong mounted write phase parent: {row}')
            stack.append((event, tick))
            entered[event] += 1
            if event == 'write':
                checkpoints = 0
            elif event == 'checkpoint':
                checkpoints += 1
        else:
            if not stack or event != stack[-1][0]:
                raise RuntimeError(f'unmatched mounted write phase: {row}')
            _, begin = stack.pop()
            totals[event] += max(0, tick - max(cut, begin))
            if event == 'write':
                if checkpoints != 1:
                    raise RuntimeError('mounted write did not include exactly one checkpoint call')
                calls += 1
                after_file += tick > cut
    if calls != count or seen != available or stack or int(export) <= end:
        raise RuntimeError(f'incomplete mounted-write trace: {calls}/{count}, {seen}/{available}, {stack=}')
    backend_ns, checkpoint_ns = totals['write'], totals['checkpoint']
    # tracefs prints microseconds. Each measured interval can gain up to
    # one microsecond through truncation even though it fits the syscall.
    if not 0 <= checkpoint_ns <= backend_ns <= summary['volume_tail_write_ms'] * 1e6 + count * 1000:
        raise RuntimeError('mounted-write time exceeds its client pwrite phase')
    result = dict(mounted_write_calls=calls, mounted_writes_returning_after_file_sync=after_file,
                  mounted_write_tail_ms=backend_ns / 1e6, mounted_checkpoint_tail_ms=checkpoint_ns / 1e6)
    if phases:
        direct = sum(totals[name] for name in ('protect', 'drain', 'retire'))
        deeper = sum(totals[name] for name in ('ancestry', 'select'))
        if not 0 <= deeper <= totals['retire'] <= direct <= checkpoint_ns or not direct:
            raise RuntimeError('missing or overlapping checkpoint phases')
        result.update(mounted_checkpoint_phase_ms={name: totals[name] / 1e6 for name in PHASES},
                      mounted_checkpoint_phase_calls={name: entered[name] for name in PHASES},
                      mounted_checkpoint_other_ms=(checkpoint_ns - direct) / 1e6,
                      mounted_retirement_other_ms=(totals['retire'] - deeper) / 1e6)
    return result
