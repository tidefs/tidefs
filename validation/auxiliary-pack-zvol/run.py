# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exact warm QD1 reads on existing local block carriers."""
import argparse
from collections import Counter
import contextlib
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import random
import re
import signal
import statistics
import struct
import subprocess as sp
import time

BLOCK = 4096
# Each canonical volume chunk occupies one frame with a 64-byte header.
CHUNK = BLOCK - 64
SIZE = 512 * 1024
SAMPLES = 256
READ_SIZES = (4096, 131072)


def command(*args):
    return sp.check_output(args, text=True, timeout=60).strip()


def wait_for(predicate, detail):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.02)
    raise RuntimeError(detail())


def ublk_present():
    return bool(ublk_devices())


def ublk_devices():
    return {p.name for p in Path('/sys/class/block').glob('ublkb*')}


@contextlib.contextmanager
def attach(args, log, packs=None, trace=None, short_root=None, *, expect_fenced=False, with_pid=False,
           existing=(), trace_opens=False, trace_calls=None):
    existing = {p.name for p in existing}
    assert ublk_devices() == existing
    if packs is not None:
        args = [*args, '--pack-copy-dir', packs, '--pack-bytes', '65536', '--pack-follow']
    if trace is not None:
        # Attaching to a live ublk process can interrupt its io_uring wait.
        # Start tracing before launch; -D keeps the CLI our direct child.
        calls = trace_calls or ('pread64,openat' if trace_opens else 'pread64')
        args = ['strace', '-D', '-f', '-qq', '-ttt', '-yy', '-s', '256' if trace_opens else '0',
                '-e', f'trace={calls}', '-e', 'signal=none', '-o', trace, *(short_root or ()), '--', *args]
    with log.open('xb') as fd:
        child = sp.Popen(args, stdin=sp.DEVNULL, stdout=fd, stderr=sp.STDOUT)
    try:
        def serving():
            if child.poll() is not None:
                raise RuntimeError(log.read_text())
            match = re.search(r'^tidefs ublk carrier: serving (/dev/ublkb\d+)$', log.read_text(), re.M)
            return Path(match[1]) if match and Path(match[1]).is_block_device() else None

        disk = wait_for(serving, log.read_text)
        assert disk.name not in existing and ublk_devices() == existing | {disk.name}
        yield (disk, child.pid) if with_pid else disk
        child.send_signal(signal.SIGTERM)
        status = child.wait(timeout=30)
        if expect_fenced:
            report = log.read_text()
            assert status > 0 and 'final flush failed (I/O error: member storage: WriterFenced)' in report, report
            assert 'unclean ublk close: final writable backend flush did not complete' in report, report
        else:
            assert status == 0, log.read_text()
        wait_for(lambda: ublk_devices() == existing, log.read_text)
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=10)


@contextlib.contextmanager
def direct(disk, access):
    fd = os.open(disk, os.O_DIRECT | os.O_CLOEXEC | access)
    try:
        yield fd
    finally:
        os.close(fd)


def seed(disk, data):
    with direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, 131072) as page:
        for at in range(0, len(data), len(page)):
            batch = data[at:at + len(page)]
            with memoryview(page)[:len(batch)] as buf:
                buf[:] = batch
                assert os.pwritev(fd, [buf], at) == len(batch)
        os.fsync(fd)


def cpu():
    return tuple(map(int, Path('/proc/stat').read_text().splitlines()[0].split()[1:9]))


def frame_reads(size, offsets):
    return sum((at + size - 1) // CHUNK - at // CHUNK + 1 for at in offsets)


def measure(disk, data, size, offsets, *, warm_offsets=None):
    with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as page:
        def read(at):
            start = time.monotonic_ns()
            count = os.preadv(fd, [page], at)
            ns = time.monotonic_ns() - start
            assert count == size and page[:] == data[at:at + size], (disk, at, size, count)
            return ns

        for at in range(0, len(data), size) if warm_offsets is None else warm_offsets:
            read(at)
        before = cpu()
        start = time.monotonic_ns()
        ns = [read(at) for at in offsets]
        elapsed = time.monotonic_ns() - start
        delta = [a - b for a, b in zip(cpu(), before)]
        ns.sort()
        return {'iops': len(ns) * 1e9 / elapsed,
                'p95_ms': ns[(len(ns) * 95 + 99) // 100 - 1] / 1e6,
                'steal_pct': 100 * delta[7] / max(1, sum(delta)), 'exact': len(ns)}


def fixture(cli, work, replayable, seed_bytes=SIZE, *, peer=False):
    member = work / 'member'
    packs = work / 'packs'
    packs.mkdir(mode=0o700)
    pool, volume = ('17' * 16, '14' * 16) if peer else ('07' * 16, '04' * 16)
    target = f'{pool}/{volume}'
    common = ['--canonical-member', ('18' if peer else '08') * 16, '--devices', member]
    profile = ['--replayable'] if replayable else []
    command(cli, 'pool', 'create', pool, '--file-devices', '--member-bytes', '33554432', *common, *profile)
    floor = json.loads(command(cli, 'volume', 'create', target, '--size', str(SIZE), '--json', *common))['generation']
    args = [cli, 'block', 'attach', target, '--minimum-generation', str(floor), '--queue-depth', '8', *common]
    data = random.Random(20261209 + peer).randbytes(seed_bytes)
    with attach(args, work / 'seed.log') as disk:
        seed(disk, data)
    return member, packs, args, data.ljust(SIZE, b'\0')


def wait_for_packs(packs, log, seed_bytes=SIZE):
    wait_for(lambda: sum(p.stat().st_size // BLOCK - 1 for p in packs.glob('*.tpack'))
             == (seed_bytes + CHUNK - 1) // CHUNK, log.read_text)
    named_at = time.monotonic_ns()
    # Names precede verified readback. A later check of the carrier's hit
    # count is required, not just this wait.
    time.sleep(0.5)
    return named_at


def compare(cli, work, replayable, control, samples):
    _, packs, args, data = fixture(cli, work, replayable)
    attach_args = {'member': args, 'pack': args}
    orders = (('zvol', 'member', 'pack'), ('pack', 'zvol', 'member'), ('member', 'pack', 'zvol'))
    if control is not None:
        attach_args['pack-before'] = [control, *args[1:]]
        # Each arm appears in each position and follows each other arm once.
        orders = (('zvol', 'pack-before', 'pack', 'member'),
                  ('pack-before', 'member', 'zvol', 'pack'),
                  ('member', 'pack', 'pack-before', 'zvol'),
                  ('pack', 'zvol', 'member', 'pack-before'))
        if samples is None:
            samples = 4 * SAMPLES
    if samples is None:
        samples = SAMPLES
    print(f'{samples} exact reads per batch; orders={orders}', flush=True)
    rng = random.Random(301)
    offsets = {size: [rng.randrange(0, SIZE, size) for _ in range(samples)] for size in READ_SIZES}

    image = work / 'vdev.img'
    with image.open('xb') as fd:
        fd.truncate(128 << 20)
    loop = command('losetup', '--find', '--show', image)
    name = 'tidefs_pack_' + hashlib.sha256(os.fsencode(work)).hexdigest()[:12]
    active = False
    try:
        command('zpool', 'create', '-o', 'ashift=12', '-O', 'mountpoint=none', name, loop)
        active = True
        command('zfs', 'create', '-V', str(SIZE), '-b', '4096', '-o', 'compression=off',
                '-o', 'primarycache=all', '-o', 'sync=standard', f'{name}/read')
        zvol = Path('/dev/zvol', name, 'read')
        wait_for(zvol.is_block_device, lambda: f'no zvol device at {zvol}')
        seed(zvol, data)
        command('zpool', 'sync', name)

        results = {}
        for trial, order in enumerate(orders, 1):
            for arm in order:
                log = work / f'{arm}-{trial}.log'
                dest = packs if arm in ('pack', 'pack-before') else None
                device = contextlib.nullcontext(zvol) if arm == 'zvol' else attach(attach_args[arm], log, dest)
                started = time.monotonic_ns()
                with device as disk:
                    attached = time.monotonic_ns()
                    named_at = wait_for_packs(packs, log) if dest is not None else None
                    for size in READ_SIZES:
                        result = measure(disk, data, size, offsets[size])
                        print(json.dumps(dict(result, arm=arm, trial=trial, size=size)), flush=True)
                        results.setdefault((arm, size), []).append(result)
                    draining = time.monotonic_ns()
                if arm != 'zvol':
                    done = time.monotonic_ns()
                    print(json.dumps({'arm': arm, 'trial': trial,
                                      'attach_ms': (attached - started) / 1e6,
                                      'pack_names_ms': (named_at - attached) / 1e6 if named_at is not None else None,
                                      'drain_ms': (done - draining) / 1e6}), flush=True)
                if dest is not None:
                    report = log.read_text()
                    hits = sum(frame_reads(size, range(0, SIZE, size)) + frame_reads(size, offsets[size])
                               for size in READ_SIZES)
                    match = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 ', report, re.M)
                    # The kernel can split a read inside a canonical chunk,
                    # causing an extra hit but not removing a required hit.
                    assert match and int(match[1]) >= hits and ' error=None' in report, report
                    print(f'{arm} trial {trial}: {match[1]} hits (at least {hits} required), zero fallbacks', flush=True)
                    assert not list(packs.iterdir()), report
        for arm in ('zvol', *attach_args):
            for size in READ_SIZES:
                trials = results[arm, size]
                medians = {k: statistics.median(t[k] for t in trials) for k in ('iops', 'p95_ms', 'steal_pct')}
                spread = {k: 100 * max(abs(t[k] / medians[k] - 1) for t in trials) for k in ('iops', 'p95_ms')}
                print(arm, size, 'median', medians, 'max_deviation_pct', spread, flush=True)
    finally:
        if active:
            command('zpool', 'export', name)
        command('losetup', '--detach', loop)


TRACE_EVENT = re.compile(r'^\s*\d+\s+(\d+)\.(\d+) (.+)$')
PREAD = re.compile(r'^pread64\(\d+<([^>]+)>, .*?, (\d+), (\d+)\)\s+= (\d+)$')


def backing_counts(member, packs, trace, intervals, replayable, *, missing_pack=None):
    label_bytes = 1 << 20
    backup = member.stat().st_size - label_bytes
    # root_wire::slot_offset and redo_layout::slot_start, respectively.
    slots = (3, 54, 105) if replayable else (1, 2)
    roots = {slot * BLOCK + base for slot in slots for base in (0, backup)}
    results = [Counter() for _ in intervals]
    for line in trace.read_text().splitlines():
        event = TRACE_EVENT.fullmatch(line)
        assert event, line
        seconds, fraction, syscall = event.groups()
        stamp = int(seconds) * 10**9 + int(fraction.ljust(9, '0'))
        for counts, (start, end) in zip(results, intervals):
            if not start <= stamp <= end:
                continue
            if missing_pack is not None and syscall.startswith('openat('):
                if f'<{packs}>, "{missing_pack.name}",' in syscall:
                    counts['pack_open'] += 1
                    if re.search(r'\)\s+= -1 ENOENT\b', syscall):
                        counts['missing_pack'] += 1
                break
            match = PREAD.fullmatch(syscall)
            assert match, f'unparsed in-flight read: {line}'
            path, requested, offset, result = match.groups()
            assert requested == result, line
            at = int(offset)
            file = Path(path)
            if file == member:
                if not replayable and at in (BLOCK, backup + BLOCK) and int(result) == 2 * BLOCK:
                    counts['root_pair'] += 1
                elif at in roots:
                    assert int(result) == BLOCK, line
                    counts['root'] += 1
                elif not replayable and int(result) == 2 * BLOCK:
                    assert label_bytes <= at <= backup - 2 * BLOCK, line
                    assert not counts['binding_pair'], line
                    counts['binding_pair'] = 1
                    counts['binding_offset'] = at
                else:
                    assert int(result) == BLOCK and label_bytes <= at < backup, line
                    counts['arena'] += 1
            elif file.parent == packs and file.suffix == '.tpack':
                if at == 0 and int(result) == 2 * BLOCK:
                    counts['pack_first'] += 1
                elif at and int(result) > BLOCK:
                    width, tail = divmod(int(result), BLOCK)
                    assert not tail and 2 <= width <= 8, line
                    counts['pack_span'] += 1
                    counts['span_frames'] += width
                else:
                    assert int(result) == BLOCK, line
                    counts['pack_body' if at else 'pack_header'] += 1
            else:
                raise RuntimeError(f'unclassified backing read: {line}')
            break
    return results


def damage_first_pack_frame(fd, page, packs, data):
    paths = [p for p in packs.glob('*.tpack') if p.read_bytes()[BLOCK + 64:2 * BLOCK] == data[:CHUNK]]
    assert len(paths) == 1, paths
    with paths[0].open('r+b', buffering=0) as pack, memoryview(page)[:BLOCK] as buf:
        for at in (0, BLOCK + 64):
            pack.seek(at)
            byte = pack.read(1)
            try:
                pack.seek(at)
                assert pack.write(bytes([byte[0] ^ 1])) == 1
                assert os.preadv(fd, [buf], 0) == BLOCK and buf == data[:BLOCK]
            finally:
                pack.seek(at)
                assert pack.write(byte) == 1


def damage_inside_span(fd, page, packs, data):
    paths = [p for p in packs.glob('*.tpack') if p.read_bytes()[BLOCK + 64:2 * BLOCK] == data[:CHUNK]]
    assert len(paths) == 1, paths
    at = 3 * BLOCK + 64  # pack slot two, interior to the span starting at slot one
    with paths[0].open('r+b', buffering=0) as pack:
        byte = os.pread(pack.fileno(), 1, at)
        try:
            assert os.pwrite(pack.fileno(), bytes([byte[0] ^ 1]), at) == 1
            start = time.time_ns()
            assert os.preadv(fd, [page], 0) == len(page)
            interval = (start, time.time_ns())
            assert page[:] == data[:len(page)]
            return interval
        finally:
            assert os.pwrite(pack.fileno(), byte, at) == 1


def check_binding_damage(args, work, member, offset, data, *, seed_bytes=SIZE, read_at=0,
                         last_flat_row=False):
    with member.open('r+b', buffering=0) as backing, mmap.mmap(-1, BLOCK) as page:
        points = [offset + 64, offset + BLOCK + 64]
        if last_flat_row:
            # The pair can be in either physical order. Identify the flat
            # volume leaf before damaging its last placement row.
            headers = [os.pread(backing.fileno(), 24, p) for p in points]
            leaves = [i for i, h in enumerate(headers)
                      if h[:12] == b'TIDELEAF\x01\x00\x04\x00' and h[16:20] == b'\x08\x00\x48\x00']
            assert len(leaves) == 1, headers
            points[leaves[0]] += 24 + 7 * 72 + 8
        for i, at in enumerate(points):
            log, trace = work / f'binding-damaged-{i}.log', work / f'binding-damaged-{i}.trace'
            packs = work / f'binding-damaged-{i}-packs'
            packs.mkdir(mode=0o700)
            with attach(args, log, packs, trace, expect_fenced=True) as disk:
                wait_for_packs(packs, log, seed_bytes)
                with direct(disk, os.O_RDONLY) as fd:
                    assert os.preadv(fd, [page], read_at) == BLOCK and page[:] == data[read_at:read_at + BLOCK]
                    byte = os.pread(backing.fileno(), 1, at)
                    assert os.pwrite(backing.fileno(), bytes([byte[0] ^ 1]), at) == 1
                    try:
                        start = time.time_ns()
                        expect_io_error(fd, page, read_at)
                        interval = (start, time.time_ns())
                    finally:
                        assert os.pwrite(backing.fileno(), byte, at) == 1
                    expect_io_error(fd, page, read_at)
            [counts] = backing_counts(member, packs, trace, [interval], False)
            assert counts['binding_pair'] == 1 and not any(k.startswith('pack_') for k in counts), counts
        with attach(args, work / 'binding-restored.log') as disk, direct(disk, os.O_RDONLY) as fd:
            assert os.preadv(fd, [page], 0) == BLOCK and page[:] == data[:BLOCK]
            assert os.preadv(fd, [page], read_at) == BLOCK and page[:] == data[read_at:read_at + BLOCK]
    print('damage to either binding sector fenced the attachment before pack I/O; fresh reopen read exact bytes',
          flush=True)


def expect_io_error(fd, page, at=0):
    try:
        os.preadv(fd, [page], at)
    except OSError as error:
        assert error.errno == errno.EIO, error
    else:
        raise AssertionError('damaged or fenced binding still served bytes')

def read_only_catalog_capture(cli, work, expected):
    member, _, args, data = fixture(cli, work, False, seed_bytes=7 * BLOCK)
    trace = work / 'readonly-catalog.trace'
    with member.open('r+b', buffering=0) as backing:
        # Locate the selected append-only catalog in the fixture, independent
        # of the traced server. Both root copies must agree after clean close.
        sectors = [os.pread(backing.fileno(), BLOCK, at) for at in (BLOCK, 2 * BLOCK)]
        tip = max(sectors, key=lambda sector: struct.unpack_from('<Q', sector, 56)[0])
        generation, = struct.unpack_from('<Q', tip, 56)
        catalog, = struct.unpack_from('<Q', tip, 136)
        backup = member.stat().st_size - (1 << 20)
        assert tip[:8] == b'TIDEROOT' and tip == os.pread(
            backing.fileno(), BLOCK, backup + (1 + generation % 2) * BLOCK)
        assert (1 << 20) <= catalog < backup and catalog % BLOCK == 0
        assert os.pread(backing.fileno(), 8, catalog + 64) == b'TIDELEAF'
        args += ['--read-only', '--expected-root-digest', tip[-32:].hex()]
        with attach(args, work / 'readonly-catalog.log', trace=trace) as disk:
            ready = time.time_ns()
            with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, BLOCK) as page:
                assert os.preadv(fd, [page], 0) == BLOCK and page[:] == data[:BLOCK]
                hole = SIZE - BLOCK
                assert os.preadv(fd, [page], hole) == BLOCK and page[:] == bytes(BLOCK)
                at = catalog + 64
                byte = os.pread(backing.fileno(), 1, at)
                assert os.pwrite(backing.fileno(), bytes([byte[0] ^ 1]), at) == 1
                try:
                    expect_io_error(fd, page)
                    expect_io_error(fd, page, hole)
                finally:
                    assert os.pwrite(backing.fileno(), byte, at) == 1
                assert os.preadv(fd, [page], 0) == BLOCK and page[:] == data[:BLOCK]
    selected = 0
    for line in trace.read_text().splitlines():
        event = TRACE_EVENT.fullmatch(line)
        assert event, line
        sec, frac, syscall = event.groups()
        if int(sec) * 10**9 + int(frac.ljust(9, '0')) >= ready:
            continue
        match = PREAD.fullmatch(syscall)
        if match and match.groups() == (str(member), str(BLOCK), str(catalog), str(BLOCK)):
            selected += 1
    print(f'selected catalog offset={catalog}: {selected} admission reads; exact data and hole, '
          'both refused on catalog damage, exact data after restoration', flush=True)
    assert selected == expected, (selected, expected)


def flat_map_allocations(cli, work, probe):
    seed_bytes = 7 * BLOCK  # eight rows in a single flat volume manifest
    member, packs, args, data = fixture(cli, work, False, seed_bytes)
    log, trace, alloc_log = (work / name for name in ('flat.log', 'flat.trace', 'flat.allocs'))
    inject = ('-E', f'LD_PRELOAD={probe.resolve(strict=True)}', '-E', f'TIDEFS_FRAME_ALLOC_LOG={alloc_log}')
    offsets = (0, BLOCK, SIZE - BLOCK)
    intervals = []
    with attach(args, log, packs, trace, inject) as disk:
        wait_for_packs(packs, log, seed_bytes)
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, BLOCK) as page:
            for at in offsets:
                start = time.time_ns()
                assert os.preadv(fd, [page], at) == BLOCK
                intervals.append((start, time.time_ns()))
                assert page[:] == data[at:at + BLOCK]
    report = log.read_text()
    assert 'auxiliary pack reads=4 fallbacks=0 ' in report, report
    allocs = [stamp for (stamp,) in struct.iter_unpack('=Q', alloc_log.read_bytes())]
    binding_offset = None
    for at, (start, end), counts in zip(offsets, intervals, backing_counts(member, packs, trace, intervals, False),
                                       strict=True):
        assert counts['binding_pair'] == 1 and counts['root_pair'] == 2 and counts['arena'] == 0, counts
        if binding_offset is None:
            binding_offset = counts['binding_offset']
        assert binding_offset == counts['binding_offset'], counts
        assert bool(counts['pack_first'] or counts['pack_header']) == (at < seed_bytes), counts
        print(json.dumps({'offset': at, 'manifest_size_allocs': sum(start <= t <= end for t in allocs),
                          **counts}), flush=True)
    # Damage a late row outside the requested hole. The full manifest is
    # still required, and no auxiliary read should precede refusal.
    check_binding_damage(args, work, member, binding_offset, data, seed_bytes=seed_bytes,
                         read_at=offsets[-1], last_flat_row=True)


def rejected_headers(cli, work, expected_attempts):
    member, packs, args, data = fixture(cli, work, False, 7 * BLOCK)
    log, trace = work / 'header.log', work / 'header.trace'
    intervals = []
    with attach(args, log, packs, trace) as disk:
        wait_for_packs(packs, log, 7 * BLOCK)
        pack, = packs.glob('*.tpack')
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, BLOCK) as page, \
                pack.open('r+b', buffering=0) as backing:
            def read(at):
                start = time.time_ns()
                assert os.preadv(fd, [page], at) == BLOCK
                intervals.append((start, time.time_ns()))
                assert page[:] == data[at:at + BLOCK]

            read(0)
            for record, requests in ((0, (0, BLOCK)), (BLOCK + 64, (0,))):
                byte = os.pread(backing.fileno(), 1, record)
                try:
                    assert os.pwrite(backing.fileno(), bytes([byte[0] ^ 1]), record) == 1
                    for at in requests:
                        read(at)
                finally:
                    assert os.pwrite(backing.fileno(), byte, record) == 1
                read(0)
    # Device discovery can add clean reads outside our measured intervals.
    report = log.read_text()
    counters = re.search(r'auxiliary pack reads=(\d+) fallbacks=(\d+) ', report)
    assert counters and int(counters[1]) >= 7 and int(counters[2]) == 5, report
    for label, counts, attempts, fallback in zip(
            ('clean', 'rejected-first', 'rejected-later', 'restored-header', 'bad-frame', 'restored-frame'),
            backing_counts(member, packs, trace, intervals, False),
            (1, expected_attempts, expected_attempts, 1, 1, 1), (0, 2, 2, 0, 1, 0), strict=True):
        print(json.dumps({'request': label, **counts}), flush=True)
        assert counts['pack_first'] + counts['pack_header'] == attempts, counts
        assert counts['arena'] == fallback, counts
    with attach([*args, '--read-only'], work / 'header-member-reopen.log') as disk:
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, BLOCK) as page:
            for at in (0, BLOCK):
                assert os.preadv(fd, [page], at) == BLOCK and page[:] == data[at:at + BLOCK]


def missing_pack_opens(cli, work, expected_attempts):
    size = 7 * BLOCK  # Eight canonical frames, all in one pack.
    member, packs, args, data = fixture(cli, work, False, size)
    log, trace = work / 'missing.log', work / 'missing.trace'
    intervals = []
    with attach(args, log, packs, trace, trace_opens=True) as disk:
        wait_for_packs(packs, log, size)
        pack, = packs.glob('*.tpack')
        hidden = work / 'parked-pack'
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as buf:
            def read():
                start = time.time_ns()
                assert os.preadv(fd, [buf], 0) == size
                intervals.append((start, time.time_ns()))
                assert buf[:] == data[:size]

            read()
            pack.rename(hidden)
            try:
                read()
                read()  # A separate request must still look for the pack.
            finally:
                hidden.rename(pack)
            read()

    for label, counts, opens, misses in zip(
            ('clean', 'missing', 'still-missing', 'restored'),
            backing_counts(member, packs, trace, intervals, False, missing_pack=pack),
            (1, expected_attempts, expected_attempts, 1),
            (0, expected_attempts, expected_attempts, 0), strict=True):
        print(json.dumps({'request': label, **counts}), flush=True)
        assert counts['pack_open'] == opens and counts['missing_pack'] == misses, counts
        assert counts['arena'] == (8 if misses else 0), counts
        assert counts['pack_first'] + counts['pack_body'] + counts['span_frames'] == (0 if misses else 8), counts
    with attach([*args, '--read-only'], work / 'member-reopen.log') as disk:
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as buf:
            assert os.preadv(fd, [buf], 0) == size and buf[:] == data[:size]


def header_io_fallback(cli, work, shim, expected_attempts):
    # The first sixty KiB (15 frames) is in one pack. The full request
    # crosses into a separate, still healthy pack.
    size = 16 * BLOCK
    member, packs, args, data = fixture(cli, work, False, size)
    log, trace = work / 'header-io.log', work / 'header-io.trace'
    header, body = work / 'fail-header', work / 'fail-body'
    inject = ('-E', f'LD_PRELOAD={shim.resolve(strict=True)}',
              '-E', f'TIDEFS_FAIL_EXACT_HEADER={header}', '-E', f'TIDEFS_FAIL_EXACT_BODY={body}')
    requests = []
    with attach(args, log, packs, trace, inject) as disk:
        wait_for_packs(packs, log, size)
        first, = (p for p in packs.glob('*.tpack') if p.read_bytes()[BLOCK + 64:2 * BLOCK] == data[:CHUNK])
        assert first.stat().st_size == 16 * BLOCK and len(list(packs.glob('*.tpack'))) == 2
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as page:
            def read(label, at, n, exact_headers, pairs, bodies, fallbacks, reopens=0):
                before = len(log.read_bytes())
                start = time.time_ns()
                with memoryview(page)[:n] as buf:
                    assert os.preadv(fd, [buf], at) == n
                    end = time.time_ns()
                    assert buf == data[at:at + n]
                observed = log.read_bytes()[before:]
                counts = tuple(observed.count(f'injected {name} EIO'.encode()) for name in
                               ('exact pack header', 'pack pair', 'exact pack body'))
                assert counts == (exact_headers, pairs, bodies), (label, counts, observed)
                requests.append((label, (start, end), counts, fallbacks, reopens))

            read('clean', 0, size, 0, 0, 0, 0)
            header.symlink_to(first)
            try:
                read('header-failure', 0, size, expected_attempts, 1, 0, 15)
                read('next-request', 0, size, expected_attempts, 1, 0, 15)
                read('start-inside-pack', BLOCK, size - BLOCK, max(1, expected_attempts - 1), 0, 0, 14)
            finally:
                header.unlink()
            read('restored', 0, size, 0, 0, 0, 0)
            body.symlink_to(first)
            try:
                read('first-body-failure', 0, BLOCK, 0, 1, 1, 1, int(expected_attempts != 1))
            finally:
                body.unlink()
            read('restored-body', 0, BLOCK, 0, 0, 0, 0)
    intervals = [interval for _, interval, _, _, _ in requests]
    for (label, _, faults, fallbacks, reopens), counts in zip(
            requests, backing_counts(member, packs, trace, intervals, False), strict=True):
        assert counts['arena'] == fallbacks, (label, counts)
        if label == 'first-body-failure':
            assert counts['pack_header'] == 1 + reopens and counts['pack_body'] == 1, counts
        else:
            # Even with an unreadable first header, the other pack is live.
            assert counts['pack_first'] > 0, (label, counts)
        print(json.dumps(dict(counts, request=label, exact_header_errors=faults[0],
                              pair_errors=faults[1], body_errors=faults[2])), flush=True)
    with attach([*args, '--read-only'], work / 'header-io-reopen.log') as disk:
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, size) as page:
            assert os.preadv(fd, [page], 0) == size and page[:] == data[:size]
    print('exact cold member-only reopen', flush=True)


def fail_first_pack_pair(cli, work, replayable, shim):
    _, packs, args, data = fixture(cli, work, replayable)
    log = work / 'first-pair.log'
    inject = ('-E', f'LD_PRELOAD={shim.resolve(strict=True)}', '-E', f'TIDEFS_FAIL_PACK_FIRST={packs}')
    with attach(args, log, packs, work / 'first-pair.trace', inject) as disk:
        wait_for_packs(packs, log)
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, BLOCK) as page:
            assert os.preadv(fd, [page], 0) == BLOCK and page[:] == data[:BLOCK]
            damage_first_pack_frame(fd, page, packs, data)
            assert os.preadv(fd, [page], 0) == BLOCK and page[:] == data[:BLOCK]
    with attach([*args, '--read-only'], work / 'member-reopen.log') as disk:
        with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, BLOCK) as page:
            assert os.preadv(fd, [page], 0) == BLOCK and page[:] == data[:BLOCK]
    report = log.read_text()
    assert report.count('injected first pack pair EIO') == 4, report
    # Each 4 KiB request reads two frames. A damaged header refuses both;
    # a damaged first frame refuses only that frame.
    assert 'auxiliary pack reads=5 fallbacks=3 ' in report, report
    print('first pair EIO: exact sector retries; three verified member fallbacks for damage', flush=True)


def profile(cli, work, replayable, expect_combined, expect_root_pairs, short_root, expect_spans, fail_span,
            expect_binding, short_binding, frame_alloc_probe):
    member, packs, args, data = fixture(cli, work, replayable)
    expected = {}
    binding_offset = None
    for tag in ('member', 'pack'):
        log, trace = work / f'{tag}.log', work / f'{tag}.trace'
        dest = packs if tag == 'pack' else None
        requests = [(size, at) for size in READ_SIZES for at in (0, size, size * 2)]
        intervals = []
        damaged = None
        inject = None
        if short_root:
            inject = ('-E', f'LD_PRELOAD={short_root.resolve(strict=True)}', '-E', f'TIDEFS_SHORT_ROOT={member}')
        elif dest and fail_span:
            inject = ('-E', f'LD_PRELOAD={fail_span.resolve(strict=True)}', '-E', f'TIDEFS_FAIL_PACK_SPAN={packs}')
        elif dest and short_binding:
            inject = ('-E', f'LD_PRELOAD={short_binding.resolve(strict=True)}', '-E', f'TIDEFS_SHORT_ROOT={member}',
                      '-E', f'TIDEFS_SHORT_BINDING_AT={binding_offset}')
        alloc_log = work / f'{tag}.allocs'
        if frame_alloc_probe:
            inject = ('-E', f'LD_PRELOAD={frame_alloc_probe}', '-E', f'TIDEFS_FRAME_ALLOC_LOG={alloc_log}')
        with attach(args, log, dest, trace, inject) as disk:
            if dest is not None:
                wait_for_packs(packs, log)
            with direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, max(READ_SIZES)) as page:
                for size, at in requests:
                    with memoryview(page)[:size] as buf:
                        assert os.preadv(fd, [buf], at) == size and buf == data[at:at + size]
                for size, at in requests:
                    with memoryview(page)[:size] as buf:
                        start = time.time_ns()
                        assert os.preadv(fd, [buf], at) == size
                        intervals.append((start, time.time_ns()))
                        assert buf == data[at:at + size]
                if dest and expect_combined:
                    damage_first_pack_frame(fd, page, packs, data)
                if dest and expect_spans:
                    damaged = damage_inside_span(fd, page, packs, data)
        if dest:
            hits = 2 * sum(frame_reads(size, [at]) for size, at in requests)
            if fail_span:
                report = log.read_text()
                assert report.count('injected pack span EIO') == 6, report
                assert re.search(r'^auxiliary pack reads=\d+ fallbacks=0 ', report, re.M), report
                print('wide pack I/O error: exact reads retried through the checked pack', flush=True)
            elif expect_spans:
                # The trace proves all measured hits independently of warm-up.
                assert re.search(r'^auxiliary pack reads=\d+ fallbacks=1 ', log.read_text(), re.M), log.read_text()
            elif expect_binding:
                report = log.read_text()
                assert re.search(r'^auxiliary pack reads=\d+ fallbacks=0 ', report, re.M), report
                if short_binding:
                    assert report.count('injected short binding read') >= len(requests), report
            elif expect_combined:
                assert f'auxiliary pack reads={hits + 1} fallbacks=3 ' in log.read_text(), log.read_text()
                print('damaged header: both frames fell back; damaged first body: only that frame fell back', flush=True)
            else:
                assert f'auxiliary pack reads={hits} fallbacks=0 ' in log.read_text(), log.read_text()
        allocs = [stamp for (stamp,) in struct.iter_unpack('=Q', alloc_log.read_bytes())] if frame_alloc_probe else []
        for (size, at), (start, end), counts in zip(
            requests, intervals, backing_counts(member, packs, trace, intervals, replayable), strict=True,
        ):
            frames = frame_reads(size, [at])
            assert counts['arena'] > 0, counts
            root_counts = counts['root'], counts['root_pair']
            if short_root:
                assert root_counts == (5, 1), counts
            elif replayable:
                assert root_counts == (6, 0), counts
            elif expect_root_pairs:
                assert root_counts == (0, 2), counts
            else:
                assert root_counts in ((4, 0), (0, 2)), counts
            arena_calls = counts['arena'] + counts['binding_pair']
            if expect_binding:
                if dest and short_binding:
                    assert not counts['binding_pair'], counts
                else:
                    assert counts['binding_pair'] == 1, counts
                    if binding_offset is None:
                        binding_offset = counts['binding_offset']
                    assert binding_offset == counts['binding_offset'], counts
            if dest:
                assert counts['pack_header'] + counts['pack_first'] > 0, counts
                assert counts['pack_body'] + counts['pack_first'] + counts['span_frames'] == frames, counts
                if fail_span:
                    assert not counts['pack_span'], counts
                if expect_spans:
                    if size == BLOCK:
                        assert not counts['pack_span'], counts
                    else:
                        pack_calls = sum(counts[k] for k in ('pack_header', 'pack_first', 'pack_body', 'pack_span'))
                        assert counts['pack_span'] > 0 and pack_calls <= 16, counts
                if expect_combined and (at == 0 or size > BLOCK):
                    assert counts['pack_first'] > 0, counts
                assert arena_calls + frames == expected[size, at] + 2 * bool(short_binding), counts
            else:
                assert counts['pack_header'] == counts['pack_body'] == counts['pack_first'] == 0, counts
                expected[size, at] = arena_calls
            if frame_alloc_probe:
                counts['frame_sized_mallocs'] = sum(start <= stamp <= end for stamp in allocs)
            print(json.dumps(dict(counts, arm=tag, offset=at, size=size)), flush=True)
        if damaged is not None:
            [counts] = backing_counts(member, packs, trace, [damaged], replayable)
            size = max(READ_SIZES)
            assert counts['pack_span'] > 0, counts
            assert counts['arena'] + counts['binding_pair'] + frame_reads(size, [0]) == expected[size, 0] + 1, counts
            print('damaged frame inside a span: exactly one member fallback', dict(counts), flush=True)
    if expect_binding and not short_binding:
        check_binding_damage(args, work, member, binding_offset, data)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--trace-reads', action='store_true', help='count only member and pack preads; no timing')
    parser.add_argument('--replayable', action='store_true', help='use a fresh replayable member instead of append-only')
    parser.add_argument('--expect-combined', action='store_true',
                        help='require combined first-frame reads and exercise corrupt header/frame fallback')
    parser.add_argument('--expect-root-pairs', action='store_true', help='require two combined root reads')
    parser.add_argument('--expect-spans', action='store_true', help='require bounded wide reads and test interior damage')
    parser.add_argument('--fail-pack-span', type=Path, help='inject wide pack I/O errors with this shim')
    parser.add_argument('--short-root-read', type=Path, help='inject a short combined backup read with this shim')
    parser.add_argument('--fail-first-pack-pair', type=Path,
                        help='inject an I/O error on the combined pack header and first frame')
    parser.add_argument('--header-io', nargs=2, metavar=('SHIM', 'ATTEMPTS'),
                        help='count exact header I/O failures and verified member fallbacks')
    parser.add_argument('--rejected-header-attempts', choices=(1, 2), type=int,
                        help='count header reads with a corrupt and subsequently restored pack')
    parser.add_argument('--missing-pack-opens', choices=(1, 8), type=int,
                        help='count opens with a missing and subsequently restored pack')
    parser.add_argument('--expect-binding-pair', action='store_true', help='require one combined catalog and map root read')
    parser.add_argument('--short-binding-pair', type=Path, help='shorten only the packed arm binding read with this shim')
    parser.add_argument('--frame-alloc-probe', type=Path, help='trace mallocs of one frame payload on glibc')
    parser.add_argument('--flat-map-alloc-probe', type=Path, help='trace the size of an eight-row flat manifest')
    parser.add_argument('--readonly-catalog-reads', choices=(1, 2), type=int,
                        help='count selected catalog reads before read-only ublk serves')
    parser.add_argument('--control', nargs=2, metavar=('CLI', 'SHA256'),
                        help='interleave a second pinned pack build with this build and the zvol')
    parser.add_argument('--samples', type=int, help='exact reads per timed batch (256 to 65536)')
    opts = parser.parse_args()
    if opts.header_io and any(value for name, value in vars(opts).items()
                              if name not in ('header_io', 'cli', 'sha', 'scratch')):
        parser.error('--header-io is a separate append-only trace run')
    if opts.header_io and opts.header_io[1] not in ('1', '15'):
        parser.error('--header-io ATTEMPTS must be 1 (fixed) or 15 (control)')
    if opts.readonly_catalog_reads is not None and any(
            value for name, value in vars(opts).items()
            if name not in ('readonly_catalog_reads', 'cli', 'sha', 'scratch')):
        parser.error('--readonly-catalog-reads requires a separate append-only run')
    if opts.missing_pack_opens is not None and (not opts.trace_reads or any((
            opts.replayable, opts.expect_combined, opts.expect_root_pairs, opts.expect_spans,
            opts.fail_pack_span, opts.short_root_read, opts.fail_first_pack_pair,
            opts.expect_binding_pair, opts.short_binding_pair, opts.rejected_header_attempts,
            opts.frame_alloc_probe, opts.flat_map_alloc_probe))):
        parser.error('--missing-pack-opens requires a separate append-only --trace-reads run')
    if opts.rejected_header_attempts is not None and (not opts.trace_reads or any((
            opts.replayable, opts.expect_combined, opts.expect_root_pairs, opts.expect_spans,
            opts.fail_pack_span, opts.short_root_read, opts.fail_first_pack_pair,
            opts.expect_binding_pair, opts.short_binding_pair, opts.frame_alloc_probe, opts.flat_map_alloc_probe))):
        parser.error('--rejected-header-attempts requires a separate append-only --trace-reads run')
    if opts.samples is not None and (opts.trace_reads or not SAMPLES <= opts.samples <= 65536):
        parser.error('--samples requires a timing comparison and 256 to 65536 reads')
    if opts.flat_map_alloc_probe and (not opts.trace_reads or any((
            opts.replayable, opts.expect_combined, opts.expect_root_pairs, opts.expect_spans, opts.fail_pack_span,
            opts.short_root_read, opts.fail_first_pack_pair, opts.expect_binding_pair, opts.short_binding_pair,
            opts.frame_alloc_probe))):
        parser.error('--flat-map-alloc-probe requires a separate append-only --trace-reads run')
    if opts.fail_first_pack_pair and (not opts.trace_reads or any((
            opts.expect_combined, opts.expect_root_pairs, opts.expect_spans, opts.fail_pack_span,
            opts.short_root_read, opts.expect_binding_pair, opts.short_binding_pair, opts.frame_alloc_probe))):
        parser.error('--fail-first-pack-pair requires a separate --trace-reads run')
    if opts.expect_combined and not opts.trace_reads:
        parser.error('--expect-combined requires --trace-reads')
    if opts.expect_spans and (not opts.trace_reads or opts.expect_combined):
        parser.error('--expect-spans requires --trace-reads without --expect-combined')
    if opts.fail_pack_span and (not opts.trace_reads or opts.expect_spans or opts.expect_combined or opts.short_root_read):
        parser.error('--fail-pack-span requires a separate --trace-reads run')
    if (opts.expect_root_pairs or opts.short_root_read) and (not opts.trace_reads or opts.replayable):
        parser.error('root-pair options require an append-only --trace-reads run')
    if opts.expect_binding_pair and (not opts.trace_reads or opts.replayable or opts.expect_spans or
                                     opts.expect_combined or opts.short_root_read or opts.fail_pack_span):
        parser.error('--expect-binding-pair requires a separate append-only --trace-reads run')
    if opts.short_binding_pair and not opts.expect_binding_pair:
        parser.error('--short-binding-pair requires --expect-binding-pair')
    if opts.control and (opts.trace_reads or opts.replayable):
        parser.error('--control requires the append-only timing comparison')
    if opts.frame_alloc_probe and (not opts.trace_reads or opts.short_root_read or
                                   opts.fail_pack_span or opts.short_binding_pair):
        parser.error('--frame-alloc-probe requires --trace-reads without another shim')
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not ublk_present()
    assert command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    store = os.statvfs(work.parent)
    assert store.f_bavail * store.f_frsize >= 512 << 20
    assert command('sha256sum', cli).split()[0] == opts.sha
    control = None
    if opts.control:
        control = Path(opts.control[0]).resolve(strict=True)
        assert opts.control[1] != opts.sha and command('sha256sum', control).split()[0] == opts.control[1]
        print('pack-before', opts.control[1], flush=True)
    work.mkdir(mode=0o700)
    print(opts.sha, command('uname', '-r'), 'replayable' if opts.replayable else 'append-only', flush=True)
    if opts.header_io:
        header_io_fallback(cli, work, Path(opts.header_io[0]), int(opts.header_io[1]))
    elif opts.readonly_catalog_reads is not None:
        read_only_catalog_capture(cli, work, opts.readonly_catalog_reads)
    elif opts.missing_pack_opens is not None:
        missing_pack_opens(cli, work, opts.missing_pack_opens)
    elif opts.rejected_header_attempts is not None:
        rejected_headers(cli, work, opts.rejected_header_attempts)
    elif opts.flat_map_alloc_probe:
        flat_map_allocations(cli, work, opts.flat_map_alloc_probe)
    elif opts.fail_first_pack_pair:
        fail_first_pack_pair(cli, work, opts.replayable, opts.fail_first_pack_pair)
    elif opts.trace_reads:
        profile(cli, work, opts.replayable, opts.expect_combined, opts.expect_root_pairs,
                opts.short_root_read, opts.expect_spans, opts.fail_pack_span,
                opts.expect_binding_pair, opts.short_binding_pair,
                opts.frame_alloc_probe.resolve(strict=True) if opts.frame_alloc_probe else None)
    else:
        print(command('zfs', 'version'), flush=True)
        compare(cli, work, opts.replayable, control, opts.samples)
    assert not ublk_present()
