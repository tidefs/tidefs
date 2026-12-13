# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute nested wall time in one mounted volume's serial writes."""
from bisect import bisect_left, bisect_right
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


# The callback and these callees are present in this exact installed ELF.
# Runtime's publish_volume_writeback and its shared-checkpoint wrapper are
# inlined into flush_inner. The Pool method still encloses prepare and select.
FLUSH_INSTALL = ('6c4eb1c3d4f93645d4b8ea78b3480613f8885c34',
                 '76c1d845871b5b54afae99e9655b6c67275ef191ea8b650f35bee6d36079cf44')
FLUSH = {'mounted': 'flush_mounted_volume', 'inner': 'flush_inner17ha1f8952703de8b28E',
         'shared': 'try_put_canonical_root_with_shared_dependencies', 'prepare': 'prepare_shared_checkpoint',
         'select': 'select_shared_checkpoint', 'verify': 'verify_canonical_roster_prepare',
         'receipt': 'select_canonical_roster_receipt', 'sync': 'sync_all_members'}
FLUSH_PARENT = {'mounted': None, 'inner': 'mounted', 'shared': 'inner',
                'prepare': 'shared', 'select': 'shared', 'verify': 'select',
                'receipt': 'select', 'sync': 'select'}
# Both versions of the seal closure have the same linker name in this ELF.
# The caller uses one for the scoped pair and the other for serial fallback.
PREPARE = {'pair': 'run_direct_mirror_member_pair17h689de89c362870d4E',
           'member': (0x1107bf0, 0x1213270),
           'witness': 'sync_raw_checkpoint_with_receipt_witness',
           'strict': 'sync_raw_checkpoint_with_reclaim_and_receipt_witness',
           'prefix': r'load_prepublication_readback17h17582c386cdeabeeE\.llvm\.1443978062441104289'}
EVENT = re.compile(r'^\s*.+?-(\d+)\s+\[\d+\]\s+\S+\s+(\d+)\.(\d{6}):\s+'
                   r'([a-z]+)_(in|out): ')


SYNC_EVENT = re.compile(r'^\s*.+?-(\d+)\s+\[\d+\]\s+\S+\s+(\d+)\.(\d{6}):\s+sys_(f(?:data)?sync)'
                        r'(?:\(fd: (?:\d+|0x[0-9a-f]+)\)| -> (0x[0-9a-f]+|-?\d+))$')


def probe_offsets(binary, phases=False, flush=False, prepare=False):
    names = FLUSH | PREPARE if prepare else FLUSH if flush else BASE | PHASES if phases else BASE
    symbols = sp.check_output(['nm', '--defined-only', str(binary)], text=True, timeout=30)
    headers = sp.check_output(['readelf', '-Wl', str(binary)], text=True, timeout=15)
    loads = [line.split() for line in headers.splitlines() if line.startswith('  LOAD')]
    executable = [(int(row[1], 16), int(row[2], 16), int(row[4], 16))
                  for row in loads if 'E' in row[6:-1]]
    offsets = []
    for event, name in names.items():
        if isinstance(name, tuple):
            symbols_found = {int(value, 16) for value in re.findall(
                r'^([0-9a-f]+) [tT] \S+prepare_shared_checkpoint28_\S+closure\S+$', symbols, re.M)}
            if set(name) != symbols_found:
                raise RuntimeError('installed seal closure addresses changed')
            addresses = name
        else:
            if '17h' not in name:
                name = rf'{len(name)}{name}17h[0-9a-f]{{16}}E'
            pattern = rf'^([0-9a-f]+) [tT] \S*{name}$'
            (address,) = map(lambda value: int(value, 16), re.findall(pattern, symbols, re.M))
            addresses = (address,)
        for index, address in enumerate(addresses):
            (offset,) = [off + address - base for off, base, size in executable
                         if base <= address < base + size]
            # Keep both exact call frames distinguishable in tracefs.
            label = f'{event}{"ab"[index]}' if len(addresses) == 2 else event
            offsets.append(f'{label} {offset:#x}\n')
    return ''.join(offsets)



def trace_device(path):
    return ['-chardev', f'file,id=mounted-trace,path={path.replace(",", ",,")}',
            '-device', 'virtio-serial-pci,id=mounted-trace-bus',
            '-device', 'virtserialport,bus=mounted-trace-bus.0,chardev=mounted-trace,name=tidefs.write-trace']


def unpack_trace(path, compressed_mib, raw_mib):
    byte_limit = compressed_mib << 20
    with path.open('rb') as stream:
        compressed = stream.read(byte_limit + 1)
    if not 0 < len(compressed) <= byte_limit:
        raise RuntimeError('missing or oversized mounted-write trace')
    gzip = zlib.decompressobj(wbits=31)
    try:
        raw = gzip.decompress(compressed, raw_mib << 20)
    except zlib.error as error:
        raise RuntimeError('invalid compressed mounted-write trace') from error
    if not gzip.eof or gzip.unused_data or gzip.unconsumed_tail:
        raise RuntimeError('truncated, oversized or trailing mounted-write trace')
    return raw.decode('ascii').splitlines()


def read_trace(path, rows, summary, phases=False):
    trace = unpack_trace(path, 4 if phases else 2, 24 if phases else 8)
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
    names = BASE | PHASES if phases else BASE
    totals = dict.fromkeys(names, 0)
    entered = dict.fromkeys(names, 0)
    stack = []
    write_threads = {m[1] for row in trace if (m := EVENT.match(row)) and m[4] in BASE}
    if len(write_threads) != 1:
        raise RuntimeError('mounted write and checkpoint probes did not report one worker')
    tid, = write_threads
    calls = after_file = seen = checkpoints = 0
    previous = start // 1000 * 1000
    for row in trace:
        if not row.strip() or row.lstrip().startswith('#'):
            continue
        match = EVENT.match(row)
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


def read_flush_trace(path, rows, prepare=False, sync=False):
    trace = unpack_trace(path, 32 if sync else 24 if prepare else 8,
                         160 if sync else 120 if prepare else 48)
    prepare_names = (PREPARE.keys() - {'member'}) | {'membera', 'memberb'} if prepare else set()
    (cut,) = (int(row.split()[3]) for row in rows if row.startswith('M2:mixed-file-sync '))
    ((count, start, end, _, _),) = (tuple(map(int, row.split()[1:])) for row in rows
                                    if row.startswith('M2:mixed-volume-sync '))
    ((tail_count, _, tail_sync),) = (tuple(map(int, row.split()[1:])) for row in rows
                                     if row.startswith('M2:mixed-volume-tail '))
    (counts,) = (m.groups() for row in trace if (m := re.match(
        r'^# entries-in-buffer/entries-written:\s+(\d+)/(\d+)\s', row)))
    available, written = map(int, counts)
    events, windows = [], []
    sync_events = {} if sync else None
    sync_rows = 0
    for row in trace:
        if not row.strip() or row.lstrip().startswith('#'):
            continue
        if match := re.fullmatch(r'sync-window ([0-9]+) ([0-9]+)', row):
            windows.append(tuple(map(int, match.groups())))
            continue
        if sync and not windows and (match := SYNC_EVENT.fullmatch(row.rstrip())):
            task, seconds, micros, name, result = match.groups()
            tick = int(seconds) * 1_000_000_000 + int(micros) * 1000
            stream = sync_events.setdefault(task, [])
            if stream and stream[-1][0] > tick:
                raise RuntimeError('unordered guest sync syscalls')
            stream.append((tick, name, result))
            sync_rows += 1
            continue
        match = EVENT.match(row)
        if windows or not match or match[4] not in FLUSH.keys() | prepare_names:
            raise RuntimeError(f'unexpected mounted flush trace record: {row}')
        thread, seconds, micros, event, edge = match.groups()
        tick = int(seconds) * 1_000_000_000 + int(micros) * 1000
        events.append((thread, tick, event, edge))
    if len(events) + sync_rows != available or available != written or len(windows) != count:
        raise RuntimeError('missing or lost mounted flush records')
    if not windows or windows[-1][1] != end or any(not prior <= entry < reply for prior, (entry, reply) in
                                     zip([start] + [reply for _, reply in windows[:-1]], windows)):
        raise RuntimeError('unordered volume fsync windows')
    if (sum(reply > cut for _, reply in windows) != tail_count
            or sum(max(0, reply - max(cut, entry)) for entry, reply in windows) != tail_sync):
        raise RuntimeError('volume fsync windows do not reproduce the consumer total')
    (tid,) = {thread for thread, _, name, _ in events if name == 'mounted'}
    totals = dict.fromkeys(FLUSH, 0)
    calls = dict.fromkeys(FLUSH, 0)
    stack = []
    current = 0
    lower = upper = 0
    previous = 0
    prepare_frames = []
    for thread, tick, name, edge in events:
        if thread != tid or name in prepare_names:
            continue
        if tick < previous:
            raise RuntimeError('unordered mounted flush worker events')
        previous = tick
        parent = stack[-1][0] if stack else None
        if edge == 'in':
            if not stack and name != 'mounted':
                continue
            if name == 'mounted':
                if current >= count:
                    raise RuntimeError('extra mounted flush callback')
                entry, upper = windows[current]
                # Validate against trace-clock truncation, then use the exact
                # client entry when partitioning the elapsed time.
                if not entry // 1000 * 1000 <= tick <= upper:
                    raise RuntimeError(f'mounted flush entered outside fsync window {current}')
                lower = max(cut, entry)
            # The serial fallback also uses the receipt and full-Pool sync
            # helpers. Only charge these leaves inside shared selection.
            scoped = (parent == FLUSH_PARENT[name] and (not stack or stack[-1][2]))
            if not scoped and name not in ('verify', 'receipt', 'sync'):
                raise RuntimeError(f'wrong mounted flush parent: {parent} -> {name}')
            stack.append((name, tick, scoped))
            if scoped and upper > cut:
                calls[name] += 1
        elif stack:
            begun, begin, scoped = stack.pop()
            if begun != name or tick > upper:
                raise RuntimeError(f'mismatched mounted flush return: {begun} -> {name}')
            if scoped:
                totals[name] += max(0, tick - max(lower, begin))
                if prepare and name == 'prepare':
                    prepare_frames.append((begin, tick, lower))
            if name == 'mounted':
                current += 1
        elif name == 'mounted':
            raise RuntimeError('mounted flush returned without entry')
    if stack or current != count or calls['mounted'] != tail_count:
        raise RuntimeError(f'incomplete mounted fsync pairing: {current}/{count}')
    parts = dict(outside_callback=tail_sync - totals['mounted'],
                 outside_runtime=totals['mounted'] - totals['inner'],
                 outside_shared=totals['inner'] - totals['shared'],
                 shared_other=totals['shared'] - totals['prepare'] - totals['select'],
                 selection_other=totals['select'] - totals['verify'] - totals['receipt'] - totals['sync'],
                 prepare=totals['prepare'], verify=totals['verify'],
                 receipt=totals['receipt'], full_sync=totals['sync'])
    if min(parts.values()) < 0 or sum(parts.values()) != tail_sync or not totals['mounted']:
        raise RuntimeError('mounted flush phases do not partition the client time')
    result = dict(mounted_flush_calls=current, mounted_flush_tail_calls=calls,
                  mounted_flush_tail_exclusive_ms={name: ns / 1e6 for name, ns in parts.items()})
    if prepare:
        result.update(read_prepare_frames(events, tid, prepare_frames, totals['prepare'], sync_events))
    return result


def barrier_syscalls(stream, start, end, routine):
    lo = bisect_left(stream, start, key=lambda event: event[0])
    hi = bisect_right(stream, end, key=lambda event: event[0])
    spans = []
    pending = None
    for tick, name, result in stream[lo:hi]:
        if result is None:
            if pending is not None:
                raise RuntimeError('reentered guest sync syscall')
            pending = tick, name
        elif pending is None or pending[1] != name or int(result, 0) != 0:
            raise RuntimeError(f'unmatched or failed guest sync syscall: {name} -> {result}')
        else:
            spans.append((pending[0], tick, None, name))
            pending = None
    required = 'fdatasync' if routine == 'witness' else 'fsync'
    if pending is not None or not any(name == required for _, _, _, name in spans):
        raise RuntimeError(f'incomplete {routine} guest sync syscall coverage')
    if routine == 'witness' and len(spans) != 1:
        raise RuntimeError('single-attempt witness has more than one sync syscall')
    return spans


def read_prepare_frames(events, owner, frames, prepare_total, sync_events=None):
    # Pair entries with returns per task first: a mirror worker need not run
    # on the owner's CPU, and both seals may be active at the same time.
    leaves = {'witness', 'strict', 'prefix'}
    members = {'membera', 'memberb'}
    open_calls, completed = {}, []
    for thread, tick, name, edge in events:
        if name not in leaves | members | {'pair'}:
            continue
        key = thread, name
        if edge == 'in':
            if key in open_calls:
                raise RuntimeError(f'reentered mirror preparation probe: {key}')
            open_calls[key] = tick
        else:
            start = open_calls.pop(key, None)
            if start is None or start > tick:
                raise RuntimeError(f'unmatched mirror preparation probe: {key}')
            completed.append((start, tick, thread, name))
    if open_calls:
        raise RuntimeError('missing mirror preparation returns')
    completed.sort()
    position = 0
    pair_total = seal_total = prefix_total = barrier_total = pair_count = concurrent = 0
    sync_total = 0
    sync_count = dict.fromkeys(('fdatasync', 'fsync'), 0)

    def elapsed(spans, cut):
        elapsed_ns = 0
        covered_through = cut
        for start, end in sorted((a, b) for a, b, _, _ in spans):
            elapsed_ns += max(0, end - max(covered_through, start))
            covered_through = max(covered_through, end)
        return elapsed_ns

    for begin, end, lower in frames:
        while position < len(completed) and completed[position][0] < begin:
            position += 1
        start = position
        while position < len(completed) and completed[position][0] <= end:
            position += 1
        # When adjacent trace ticks round to the same microsecond a following
        # frame can begin at this exit. Its nonempty calls belong there.
        frame = [v for v in completed[start:position] if v[1] <= end]
        position = start + sum(v[0] < end for v in completed[start:position])
        if len(pairs := [v for v in frame if v[2:] == (owner, 'pair')]) != 1:
            raise RuntimeError('mounted direct mirror prepare needs one joined pair')
        ((lo, hi, _, _),) = pairs
        seals = [v for v in frame if v[3] in members and lo <= v[0] <= v[1] <= hi]
        if (len(seals) != 2 or not any(v[2] == owner for v in seals)
                or sum(v[3] in members and v[2] == owner for v in frame)
                != sum(v[2] == owner for v in seals)):
            raise RuntimeError('mounted joined prepare needs both member seals')
        matched = {name: [] for name in ('barrier', 'prefix')}
        syncs = []
        for a, b, task, _ in seals:
            owned = [v for v in frame if v[2] == task and v[3] in leaves and a <= v[0] and v[1] <= b]
            owned.sort()
            if len(owned) != 2 or owned[0][3] not in ('witness', 'strict') or owned[1][3] != 'prefix' or owned[0][1] > owned[1][0]:
                raise RuntimeError(f'mirror seal did not complete barrier then prefix: {owned}')
            matched['barrier'].append(owned[0])
            matched['prefix'].append(owned[1])
            if sync_events is not None:
                start_sync, stop_sync, _, routine = owned[0]
                syncs.extend(barrier_syscalls(sync_events.get(task, []), start_sync, stop_sync, routine))
        for _, stop_sync, _, name in syncs:
            sync_count[name] += int(stop_sync > lower)
        sync_total += elapsed(syncs, lower)
        if hi > lower:
            pair_count += 1
            concurrent += int(seals[0][2] != seals[1][2])
        pair_total += elapsed(pairs, lower)
        seal_total += elapsed(seals, lower)
        barrier_total += elapsed(matched['barrier'], lower)
        prefix_total += elapsed(matched['prefix'], lower)
    if not pair_count or not 0 < seal_total <= pair_total <= prepare_total:
        raise RuntimeError('joined readback union exceeds the owner preparation frame')
    result = dict(mounted_prepare_pairs=pair_count, mounted_prepare_off_owner_pairs=concurrent,
                mounted_prepare_tail_ms={name: ns / 1e6 for name, ns in
                    dict(before_after_pair=prepare_total-pair_total, pair=pair_total,
                         pair_outside_seals=pair_total-seal_total, seal_union=seal_total,
                         barrier_routine_union=barrier_total, prefix_readback_union=prefix_total).items()})
    if sync_events is not None:
        if not 0 < sync_total <= barrier_total:
            raise RuntimeError('guest sync syscall union exceeds the paired barrier union')
        result['mounted_prepare_tail_sync_calls'] = sync_count
        result['mounted_prepare_tail_ms'].update(sync_syscall_union=sync_total / 1e6,
                                                barrier_outside_sync=(barrier_total-sync_total) / 1e6)
    return result
