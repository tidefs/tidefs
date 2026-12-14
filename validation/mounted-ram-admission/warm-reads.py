#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Time two warm ranges on local TideFS FUSE and OpenZFS in a disposable guest."""

import argparse
from contextlib import contextmanager, ExitStack
import errno
import fcntl
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import sys
import tempfile
import time

from run import Pool, assert_file_locked, configure, mounted, require_private_runtime


PAGE = 4096
OFFSETS = (23 * PAGE, 37 * PAGE)
PAYLOAD = b''.join(i.to_bytes(4, 'little') * (PAGE // 4) for i in range(512))
EXPECTED = tuple(PAYLOAD[start:start + PAGE] for start in OFFSETS)
NEIGHBOR = b'n' * PAGE


def zpool(*args):
    return sp.check_output(['zpool', *args], text=True, timeout=60).strip()


def seed_neighbor(path):
    with path.with_name('neighbor').open('xb') as f:
        assert f.write(NEIGHBOR) == PAGE
        f.flush()
        os.fsync(f.fileno())


@contextmanager
def reference(work, read_only=False, neighbor=False):
    # Never import by scanning the host. This test owns one fresh file.
    name = 'warm' + secrets.token_hex(4)
    member = work / 'member'
    point = work / 'zfs'
    point.mkdir()
    with member.open('xb') as f:
        f.truncate(256 << 20)
    zpool('create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
          '-O', 'atime=off', '-O', 'compression=off', '-O', 'checksum=blake3', name, member)
    path = point / 'payload'
    try:
        assert mounted(point)
        with path.open('xb') as f:
            assert f.write(PAYLOAD) == len(PAYLOAD)
            f.flush()
            os.fsync(f.fileno())
        if neighbor:
            seed_neighbor(path)
    finally:
        zpool('export', name)
    options = ['-o', 'readonly=on'] if read_only else []
    zpool('import', '-d', member, '-o', 'cachefile=none', *options, name)
    try:
        assert mounted(point)
        yield path
    finally:
        zpool('export', name)


def arc():
    rows = (line.split() for line in Path('/proc/spl/kstat/zfs/arcstats').read_text().splitlines())
    return {row[0]: int(row[2]) for row in rows if row and row[0] in ('demand_data_hits', 'demand_data_misses')}


def read_batch(fd, drop, count, offsets=OFFSETS, expected=EXPECTED):
    width = len(offsets)
    durations = [0] * count
    begin = time.perf_counter_ns()
    for i in range(count):
        pos = offsets[i % width]
        if drop:
            os.posix_fadvise(fd, pos, PAGE, os.POSIX_FADV_DONTNEED)
        start = time.perf_counter_ns()
        data = os.pread(fd, PAGE, pos)
        durations[i] = time.perf_counter_ns() - start
        assert data == expected[i % width], (i, pos)
    elapsed = time.perf_counter_ns() - begin
    return dict(count=count, elapsed_ns=elapsed, reads_per_second=round(1e9 * count / elapsed),
                pread_ns=sum(durations), pread_p95_ns=sorted(durations)[(95 * count - 1) // 100])


@contextmanager
def reader_identity(non_root):
    # The harness opens both files as root. Change only the reader for
    # the batch, outside the timer. Status and cleanup still run as root.
    if not non_root:
        yield
        return
    gid, groups = os.getegid(), os.getgroups()
    try:
        os.setgroups([])
        os.setegid(65534)
        os.seteuid(65534)
        assert os.geteuid() == os.getegid() == 65534 and not os.getgroups()
        yield
    finally:
        os.seteuid(0)
        os.setegid(gid)
        os.setgroups(groups)


def compare(pool, other, non_root):
    with pool.file.open('rb', buffering=0) as tide, other.open('rb', buffering=0) as zfs:
        readers = [('fuse', tide.fileno()), ('zfs', zfs.fileno())]
        for _, fd in readers:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
            with reader_identity(non_root):
                read_batch(fd, True, 8)
        pool.activity(window_fills=2, window_hits=4, misses=4)
        pool.payload_residency(windows=2, window_bytes=2 * PAGE)
        for drop, count in [(False, 65536), (True, 4096)]:
            for run in range(4):
                for name, fd in readers if run % 2 == 0 else reversed(readers):
                    with reader_identity(non_root):
                        read_batch(fd, drop, 64)
                    before = pool.activity() if name == 'fuse' else arc()
                    with reader_identity(non_root):
                        result = read_batch(fd, drop, count)
                    after = pool.activity() if name == 'fuse' else arc()
                    if name == 'fuse':
                        assert after['window_hits'] - before['window_hits'] == (count if drop else 0)
                        assert after['misses'] == before['misses'] and after['fills'] == 2
                    else:
                        assert after['demand_data_misses'] == before['demand_data_misses']
                        assert after['demand_data_hits'] - before['demand_data_hits'] == count
                    changed = {k: v - before[k] for k, v in after.items() if before[k] != v}
                    print(json.dumps(dict(run=run, fs=name, drop=drop, non_root=non_root, activity=changed, **result)), flush=True)
        pool.payload_residency(windows=2, window_bytes=2 * PAGE)
    assert pool.file.read_bytes() == other.read_bytes() == PAYLOAD


def compare_whole_fills(pool, other):
    # Fresh inodes per run, with handles open before timing. A larger
    # request tests the measured cold read and the cached short EOF reply.
    count = 32
    for run in range(4):
        with ExitStack() as stack:
            handles = {'fuse': [], 'zfs': []}
            paths = [('fuse', pool.mnt), ('zfs', other.parent)]
            for i in range(count):
                content = bytes([(run * count + i) % 251]) * (PAGE + 17 + i)
                for name, parent in paths:
                    path = parent / f'fill-{run}-{i}'
                    with path.open('xb', buffering=0) as writer:
                        assert writer.write(content) == len(content)
                        os.fsync(writer.fileno())
                    reader = stack.enter_context(path.open('rb', buffering=0))
                    fd = reader.fileno()
                    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                    handles[name].append((fd, content))
            for warm in (False, True):
                for name, _ in paths if run % 2 == 0 else reversed(paths):
                    before = pool.activity() if name == 'fuse' else None
                    times = []
                    wall = time.perf_counter_ns()
                    for fd, content in handles[name]:
                        os.posix_fadvise(fd, 0, len(content), os.POSIX_FADV_DONTNEED)
                        start = time.perf_counter_ns()
                        read = os.pread(fd, 3 * PAGE, 0)
                        times.append(time.perf_counter_ns() - start)
                        assert read == content
                    elapsed = time.perf_counter_ns() - wall
                    if before is not None:
                        after = pool.activity()
                        for k, expected in dict(hits=count if warm else 0,
                                                fills=0 if warm else count,
                                                misses=0 if warm else count,
                                                window_hits=0).items():
                            assert after[k] - before[k] == expected, (warm, k, before, after)
                    print(json.dumps(dict(run=run, fs=name, warm=warm, count=count,
                                          reads_per_second=round(1e9 * count / elapsed),
                                          pread_p95_ns=sorted(times)[(95 * count - 1) // 100])), flush=True)
        pool.payload_residency(files=(run + 1) * count,
                               file_bytes=(run + 1) * sum(PAGE + 17 + i for i in range(count)))


def compare_rotation(pool, other, mode):
    # Each file has distinct data and one repeated window. Do not drop
    # pages on either filesystem or time setup and status collection.
    offsets = mode.startswith('rotate-offset')
    grouped = offsets or mode.startswith('rotate-group')
    files = 32 if grouped else (5 if 'five' in mode else 12)
    keep = not mode.endswith('-before')
    paths = []
    for name, parent in [('fuse', pool.file.parent), ('zfs', other.parent)]:
        reads = []
        for i in range(files):
            path = parent / f'rotate-{i}'
            data = bytes([i + 1]) * (256 << 10)
            if offsets:
                # A wrong page in the right file must also fail the byte check.
                data = b''.join(bytes([i + 1, page]) * (PAGE // 2) for page in range(64))
            with path.open('xb') as f:
                assert f.write(data) == len(data)
                f.flush()
                os.fsync(f.fileno())
            offset, length = (128 << 10, 64 << 10) if i % 2 else (0, PAGE)
            if offsets:
                offset = (1 + (13 * i) % files) * PAGE
            if mode == 'rotate-distinct':
                # Distinct widths prevent sharing even when offsets fit.
                offset = (i + 1) * PAGE
                length = (i + 1) * PAGE
            reads.append((path, offset, data[offset:offset + length]))
        paths.append((name, reads))
    pool.export()
    pool.mount('rotate', '--options', 'noatime')
    def check_history(detailed, summarized, charged):
        cache = pool.status()['mounted_read_cache']
        current = cache['history']
        assert current['detailed_files'] == detailed, current
        assert current['summary_files'] == summarized, current
        assert current['summary_capacity'] == 8, current
        if summarized:
            # Two request shapes, across at most two aligned inode groups.
            assert 2 <= current['summary_slots'] <= 4, current
        else:
            assert current['summary_slots'] == 0, current
        labels = ['read history:']
        if charged:
            [row] = cache['datasets']
            assert row['mount_history'] == current, row
            labels.append('mounted history:')
        else:
            assert cache['datasets'] == [] and cache['retained_bytes'] == 0, cache
        text = pool.status(text=True).splitlines()
        for label in labels:
            [line] = [line for line in text if label in line]
            assert all(f'{key}={value}' in line.split() for key, value in current.items()), line
        print('Live history:', current, 'charged:', charged, flush=True)

    payload = sum(len(data) for _, _, data in paths[0][1])
    for run in range(-2, 4):
        rounds = 1 if run < 0 else (8 if grouped else 240 // files)
        count = rounds * files
        for name, reads in paths[::1 if run % 2 == 0 else -1]:
            before = pool.activity() if name == 'fuse' else arc()
            durations = []
            start = time.perf_counter_ns()
            for _ in range(rounds):
                for path, pos, data in reads:
                    begin = time.perf_counter_ns()
                    with path.open('rb', buffering=0) as f:
                        os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                        assert os.pread(f.fileno(), len(data), pos) == data
                    durations.append(time.perf_counter_ns() - begin)
            elapsed = time.perf_counter_ns() - start
            after = pool.activity() if name == 'fuse' else arc()
            delta = {k: v - before[k] for k, v in after.items() if v != before[k]}
            if name == 'fuse':
                hits = count if keep and run >= 0 else 0
                assert delta.get('window_hits', 0) == hits, delta
                assert delta.get('window_hit_bytes', 0) == (rounds * payload if hits else 0), delta
                assert delta.get('misses', 0) == count - hits, delta
                assert delta.get('fills', 0) == (files if keep and run == -1 else 0), delta
                held = files if keep and run >= -1 else 0
                now = pool.payload_residency(windows=held, window_bytes=payload if held else 0)
                large = sum(len(data) > PAGE for _, _, data in reads) if held else 0
                assert now['one_window_entries'] == held and now['large_windows'] == large, now
                if grouped and keep:
                    assert delta.get('window_summary_repeats', 0) == (files if run == -1 else 0), delta
                    assert delta.get('window_summary_replacements', 0) == 0, delta
                    if offsets and run < 0:
                        history = pool.status()['mounted_read_cache']['history']
                        assert history['detailed_files'] == 4 and history['summary_files'] == files - 4, history
                        assert history['summary_slots'] <= history['summary_capacity'] == 8, history
                        print('Offset history:', history, flush=True)
                    if mode == 'rotate-group-history' and run < 0:
                        check_history(4, files - 4, held > 0)
            elif run >= 0:
                assert delta.get('demand_data_misses', 0) == 0, delta
            print(json.dumps(dict(run=run, fs=name, activity=delta, count=count, files=files,
                                  elapsed_ns=elapsed, reopens_per_second=round(count * 1e9 / elapsed),
                                  reopen_p95_ns=sorted(durations)[(95 * count - 1) // 100])), flush=True)
    if mode in ('rotate-stats', 'rotate-distinct', 'rotate-group'):
        def check_summaries(replaced):
            cache = pool.status()['mounted_read_cache']
            [row] = cache['datasets']
            expected = dict(window_summary_repeats=files, window_summary_replacements=replaced,
                            evictions=0, window_displacements=0)
            for counters in (cache['activity'], row['mount_activity']):
                assert all(counters[key] == value for key, value in expected.items()), counters
            text = pool.status(text=True).splitlines()
            for label in ('activity since import:', 'active mounts:'):
                [line] = [line for line in text if label in line]
                assert all(f'{key}={value}' in line.split() for key, value in expected.items()), line
            print('Summary counters:', expected, flush=True)
            return cache['residency']

        resident = check_summaries(0)
        # The seed file has not participated in this rotation. Its first
        # read displaces a summary only with distinct request widths.
        with pool.file.open('rb', buffering=0) as reader:
            os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            assert os.pread(reader.fileno(), PAGE, OFFSETS[0]) == EXPECTED[0]
        assert check_summaries(int(mode == 'rotate-distinct')) == resident
    changed, offset, original = paths[0][1][1]
    with changed.open('r+b', buffering=0) as writer:
        assert os.pwrite(writer.fileno(), b'new', offset) == 3
        os.fsync(writer.fileno())
    pool.payload_residency(windows=files - 1 if keep else 0,
                           window_bytes=payload - len(original) if keep else 0)
    if mode == 'rotate-group-history':
        check_history(4, files - 5, True)
    paths[0][1][1] = (changed, offset, b'new' + original[3:])
    for view in ('current', 'reimport'):
        if view == 'reimport':
            pool.mount('new-view', '--read-only')
            if mode == 'rotate-group-history':
                check_history(0, 0, False)
        for path, pos, data in paths[0][1]:
            with path.open('rb', buffering=0) as reader:
                assert os.pread(reader.fileno(), len(data), pos) == data
        pool.export()


def compare_batches(pool, other, mode):
    # Allow Linux to retain pages. Reopen on the writable import, with
    # random advice to keep the request sizes independent of readahead.
    width = {'batch32': 32768, 'batch128': 131072}.get(mode, 65536)
    group = mode in ('batch-group-before', 'batch-group', 'batch-group-reverse')
    mixed = mode in ('batch-mixed-before', 'batch-mixed', 'batch-reverse')
    keep = not mode.endswith('-before')
    if mixed:
        expected = [(0, PAYLOAD[:PAGE]), (2 * width, PAYLOAD[2 * width:3 * width])]
        if mode == 'batch-reverse':
            expected.reverse()
    else:
        expected = [(i * width, PAYLOAD[i * width:(i + 1) * width]) for i in range(1, 9)]
    if group:
        expected.insert(0, (0, PAYLOAD[:PAGE]))
        if mode == 'batch-group-reverse':
            expected.reverse()
    requests = len(expected)
    payload = sum(len(data) for _, data in expected)
    readers = [('fuse', pool.file), ('zfs', other)]
    for run in range(-2, 4):
        count = 1 if run < 0 else (32 if group else 256 // requests)
        for name, path in readers[::1 if run % 2 == 0 else -1]:
            before = pool.activity() if name == 'fuse' else arc()
            durations = []
            start = time.perf_counter_ns()
            for _ in range(count):
                begin = time.perf_counter_ns()
                with path.open('rb', buffering=0) as f:
                    os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                    for pos, data in expected:
                        assert os.pread(f.fileno(), len(data), pos) == data
                durations.append(time.perf_counter_ns() - begin)
            elapsed = time.perf_counter_ns() - start
            after = pool.activity() if name == 'fuse' else arc()
            delta = {k: v - before[k] for k, v in after.items() if v != before[k]}
            if name == 'fuse':
                if group and not keep:
                    # The header hits, but every new body replaces the previous one.
                    hits = count if run >= 0 else 0
                    fills = 0 if run == -2 else (requests if run == -1 else 8 * count)
                    hit_bytes = hits * PAGE
                    held = 2 if run >= -1 else 0
                    held_bytes = PAGE + width if held else 0
                else:
                    hits = requests * count if keep and run >= 0 else 0
                    fills = requests if keep and run == -1 else 0
                    hit_bytes = count * payload if hits else 0
                    held = requests if keep and run >= -1 else 0
                    held_bytes = payload if held else 0
                assert delta.get('window_hits', 0) == hits, delta
                assert delta.get('window_hit_bytes', 0) == hit_bytes, delta
                assert delta.get('misses', 0) == requests * count - hits, delta
                assert delta.get('fills', 0) == fills, delta
                now = pool.payload_residency(windows=held, window_bytes=held_bytes)
                assert now['cluster_windows'] == (held if held > 3 else 0), now
                assert now['two_window_entries'] == int(held == 2), now
                if mode == 'batch-stats' or mixed or group:
                    large = held - int((mixed or group) and held > 0)
                    assert (now['large_windows'], now['large_window_bytes']) == (large, large * width), now
                    if run == -1:
                        print('After the second pass:', json.dumps(now), flush=True)
            elif run >= 0:
                assert delta.get('demand_data_misses', 0) == 0, delta
            print(json.dumps(dict(run=run, fs=name, activity=delta, count=count, width=width,
                                  elapsed_ns=elapsed, reopens_per_second=round(count * 1e9 / elapsed),
                                  reopen_p95_ns=sorted(durations)[(95 * count - 1) // 100])), flush=True)
    boundary = 3 * width - 1
    with pool.file.open('r+b', buffering=0) as f:
        assert os.pwrite(f.fileno(), b'new', boundary) == 3
        os.fsync(f.fileno())
    empty = pool.payload_residency()
    if mode == 'batch-stats' or mixed or group:
        assert empty['large_windows'] == empty['large_window_bytes'] == 0, empty
    changed = PAYLOAD[:boundary] + b'new' + PAYLOAD[boundary + 3:]
    assert pool.file.read_bytes() == changed
    os.truncate(pool.file, boundary + 2)
    assert pool.file.read_bytes() == changed[:boundary + 2]
    pool.export()
    pool.mount('new-view', '--read-only')
    assert pool.file.read_bytes() == changed[:boundary + 2]
    pool.export()


def compare_cycle(pool, other, mode):
    shifted = mode in ('span-before', 'span')
    prefix = mode in ('prefix-before', 'prefix')
    beyond = mode in ('wide-before', 'wide', 'full')
    region = beyond or prefix or shifted or mode in ('region-before', 'region')
    wide = region or mode in ('cold', 'loop', 'probe')
    expect_hits = mode in ('cache', 'loop', 'probe', 'region', 'span', 'prefix', 'wide', 'full')
    offsets = (*OFFSETS, 61 * PAGE)
    if beyond:
        base = 96
        offsets = tuple((base + i) * PAGE for i in range(128 if mode == 'full' else 65))
    elif region:
        # An odd stride visits each bitmap position once, out of file order.
        base = 0 if prefix else (96 if shifted else 64)
        offsets = tuple((base + (23 * i) % 64) * PAGE for i in range(64))
    elif wide:
        offsets += tuple(p * PAGE for p in (12, 31, 57, 14, 33))
    expected = tuple(PAYLOAD[pos:pos + PAGE] for pos in offsets)
    width = len(offsets)
    batch = 6 * width if width == 65 else 384
    with pool.file.open('rb', buffering=0) as tide, other.open('rb', buffering=0) as zfs:
        readers = [('fuse', tide.fileno()), ('zfs', zfs.fileno())]
        for _, fd in readers:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        for turn in range(2):
            for name, fd in readers:
                with reader_identity(True):
                    sample = read_batch(fd, True, width, offsets, expected)
                if region:
                    print(json.dumps(dict(pass_number=turn + 1, fs=name, **sample)), flush=True)
            # The old build filled all pages but lost the header at the third fill.
            fills = width if turn and (expect_hits or prefix) else 0
            if mode == 'wide-before' and turn:
                fills = width - 2
            windows = fills - int(turn and mode == 'prefix-before')
            pool.activity(window_fills=fills, window_hits=0, misses=width * (turn + 1))
            if mode == 'probe' or region:
                times = pool.activity(hit_probe_ns=0)
                assert times['miss_probe_ns'] > 0, times
            now = pool.payload_residency(windows=windows, window_bytes=windows * PAGE)
            if wide:
                pool.activity(window_history_misses=0, window_displacements=0)
                assert now['cluster_windows'] == windows, now
                assert now['cluster_entries'] == int(windows != 0), now
        for run in range(4):
            for name, fd in readers[::1 if run % 2 == 0 else -1]:
                before = pool.activity() if name == 'fuse' else arc()
                with reader_identity(True):
                    result = read_batch(fd, True, batch, offsets, expected)
                after = pool.activity() if name == 'fuse' else arc()
                if name == 'fuse' and mode == 'prefix-before':
                    # Six laps: each alternate return to zero loses the other pages.
                    assert after['window_hits'] - before['window_hits'] == 3
                    assert after['misses'] - before['misses'] == 381
                    assert after['window_fills'] - before['window_fills'] == 192
                elif name == 'fuse' and mode == 'wide-before':
                    # The 64-page mask loses both endpoints. After the
                    # first batch the remaining entry holds only a triple.
                    hits = 68 if run == 0 else 12
                    assert after['window_hits'] - before['window_hits'] == hits
                    assert after['misses'] - before['misses'] == batch - hits
                    assert after['fills'] - before['fills'] == (71 if run == 0 else 12)
                    windows = 3
                elif name == 'fuse':
                    assert after['window_hits'] - before['window_hits'] == (batch if expect_hits else 0)
                    assert after['misses'] - before['misses'] == (0 if expect_hits else batch)
                    if mode == 'probe' or region:
                        measured = 'hit_probe_ns' if expect_hits else 'miss_probe_ns'
                        other_time = 'miss_probe_ns' if expect_hits else 'hit_probe_ns'
                        assert after[other_time] == before[other_time]
                        assert 0 < after[measured] - before[measured] <= result['pread_ns']
                    assert after['fills'] == windows
                else:
                    assert after['demand_data_misses'] == before['demand_data_misses']
                    assert after['demand_data_hits'] - before['demand_data_hits'] == batch
                changed = {k: v - before[k] for k, v in after.items() if before[k] != v}
                print(json.dumps(dict(run=run, fs=name, activity=changed, **result)), flush=True)
        if wide:
            # Scan different pages once. None should displace the loop.
            start = base + width if region else 64
            scan = tuple(p * PAGE for p in range(start, start + 192))
            data = tuple(PAYLOAD[pos:pos + PAGE] for pos in scan)
            before = pool.activity()
            with reader_identity(True):
                read_batch(tide.fileno(), True, len(scan), scan, data)
            pool.activity(misses=before['misses'] + len(scan), fills=before['fills'],
                          window_displacements=before['window_displacements'],
                          window_history_misses=before['window_history_misses'])
            if mode == 'probe' or region:
                scan_times = pool.activity(hit_probe_ns=before['hit_probe_ns'])
                assert scan_times['miss_probe_ns'] > before['miss_probe_ns']
            pool.payload_residency(windows=windows, window_bytes=windows * PAGE)
            with reader_identity(True):
                read_batch(tide.fileno(), True, width, offsets, expected)
            if mode == 'wide-before':
                pool.activity(window_hits=before['window_hits'] + 2, fills=before['fills'] + 2)
            elif mode == 'prefix-before':
                pool.activity(window_hits=before['window_hits'], fills=before['fills'] + 1)
            else:
                pool.activity(window_hits=before['window_hits'] + windows, fills=windows)
    with pool.file.open('r+b', buffering=0) as writer:
        assert os.pwrite(writer.fileno(), b'new', offsets[1]) == 3
        os.fsync(writer.fileno())
    pool.payload_residency()
    changed = PAYLOAD[:offsets[1]] + b'new' + PAYLOAD[offsets[1] + 3:]
    assert pool.file.read_bytes() == changed
    pool.export()
    pool.mount('new-view', '--read-only')
    assert pool.file.read_bytes() == changed
    pool.export()


def compare_shift(pool, other, mode):
    # Start with a three-window cycle. Then change just the third page.
    warm = (*OFFSETS, 61 * PAGE)
    pages = (12, 31, 57, 14, 33, 61)
    pattern = tuple(pos for page in pages for pos in (*OFFSETS, *([page * PAGE] * 3)))
    expected = tuple(PAYLOAD[pos:pos + PAGE] for pos in pattern)
    count = 12 * len(pattern)
    with pool.file.open('rb', buffering=0) as tide, other.open('rb', buffering=0) as zfs:
        readers = [('fuse', tide.fileno()), ('zfs', zfs.fileno())]
        for _, fd in readers:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
            with reader_identity(True):
                read_batch(fd, True, 6, warm, tuple(PAYLOAD[pos:pos + PAGE] for pos in warm))
        start = pool.payload_residency(windows=3, window_bytes=3 * PAGE)
        assert start['three_window_entries'] == 1 and start['zero_chance_bytes'] == 3 * PAGE
        # Hits give the entry two eviction chances, without changing its charge.
        hot = dict(start, zero_chance_bytes=0, two_chance_bytes=3 * PAGE)
        if mode == 'counters':
            pool.activity(window_history_misses=0, window_displacements=0)
        for run in range(4):
            for name, fd in readers[::1 if run % 2 == 0 else -1]:
                before = pool.activity() if name == 'fuse' else arc()
                with reader_identity(True):
                    result = read_batch(fd, True, count, pattern, expected)
                after = pool.activity() if name == 'fuse' else arc()
                changed = {k: v - before[k] for k, v in after.items() if before[k] != v}
                print(json.dumps(dict(run=run, fs=name, activity=changed, **result)), flush=True)
                if name == 'zfs':
                    assert after['demand_data_misses'] == before['demand_data_misses']
                    assert changed['demand_data_hits'] == count
                elif mode == 'cluster':
                    # Five new pages displace a range each. All five displaced
                    # pages later return once, joining the same paid entry.
                    misses = 15 if run == 0 else 0
                    assert changed['window_hits'] == count - misses
                    assert changed.get('misses', 0) == misses
                    assert changed.get('window_fills', 0) == (10 if run == 0 else 0)
                    for key in ('window_history_misses', 'window_displacements'):
                        assert changed.get(key, 0) == (5 if run == 0 else 0)
                    now = pool.payload_residency(windows=8, window_bytes=8 * PAGE)
                    assert (now['cluster_entries'], now['cluster_windows']) == (1, 8), now
                    assert now['table_bytes'] == start['table_bytes'] + 8, now
                    assert now['two_chance_bytes'] == 8 * PAGE, now
                elif mode != 'control':
                    # Five new pages need two misses. The sixth was the
                    # displaced warm range. Later visits need one miss.
                    misses = count * 2 // 5 if mode == 'retain' else count // 5 + (5 if run == 0 else 0)
                    assert changed['window_hits'] == count - misses
                    assert changed['misses'] == misses
                    assert changed['window_fills'] == count // 5
                    if mode == 'counters':
                        assert changed['window_history_misses'] == count // 5 - (5 if run == 0 else 0)
                        assert changed['window_displacements'] == count // 5
                        fields = pool.status(text=True).split('activity since import: ', 1)[1].splitlines()[0].split()
                        for key in ('window_history_misses', 'window_displacements'):
                            assert f'{key}={after[key]}' in fields, (fields, after)
                    now = pool.payload_residency(windows=3, window_bytes=3 * PAGE)
                    assert now == hot, (now, hot)
                else:
                    assert changed['window_hits'] < count * 3 // 5
    expected_file = PAYLOAD
    if mode == 'cluster':
        at = 31 * PAGE + 3
        with pool.file.open('r+b', buffering=0) as writer:
            assert os.pwrite(writer.fileno(), b'X', at) == 1
            os.fsync(writer.fileno())
        expected_file = PAYLOAD[:at] + b'X' + PAYLOAD[at + 1:]
        empty = pool.payload_residency()
        assert empty['cluster_entries'] == empty['cluster_windows'] == empty['table_bytes'] == 0
    if mode == 'counters':
        pool.activity(window_history_misses=283, window_displacements=288)
    pool.export()
    if mode in ('counters', 'cluster'):
        pool.mount('cold', '--read-only')
        pool.activity(window_history_misses=0, window_displacements=0)
        assert pool.file.read_bytes() == expected_file
        pool.export()


def reopen_batch(path, count):
    durations = [0] * count
    begin = time.perf_counter_ns()
    for i in range(count):
        start = time.perf_counter_ns()
        with path.open('rb', buffering=0) as f:
            os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            data = os.pread(f.fileno(), PAGE, OFFSETS[0])
        durations[i] = time.perf_counter_ns() - start
        assert data == EXPECTED[0], i
    elapsed = time.perf_counter_ns() - begin
    return dict(count=count, elapsed_ns=elapsed, reopens_per_second=round(1e9 * count / elapsed),
                reopen_p95_ns=sorted(durations)[(95 * count - 1) // 100])


def owner_cpu_ticks(pid):
    # Skip pid and comm (which can contain spaces). Fields 14 and 15
    # count user and system time across the foreground owner's threads.
    fields = Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
    return int(fields[11]) + int(fields[12])


def check_clean_close(path):
    # Query the shared record lock from a different process. An attempted
    # write lock would fail on a read-only descriptor even without conflict.
    def record_owner():
        query = """
import fcntl, os, struct, sys
with open(sys.argv[1], 'rb', buffering=0) as f:
    layout = '@hhqqi4x'  # Linux x86-64 struct flock
    want = struct.pack(layout, fcntl.F_WRLCK, os.SEEK_SET, 23, 1, 0)
    lock = fcntl.fcntl(f, fcntl.F_GETLK, want)
    kind, _, _, _, pid = struct.unpack(layout, lock)
    print(0 if kind == fcntl.F_UNLCK else pid)
"""
        return int(sp.check_output([sys.executable, '-c', query, path], timeout=10))

    with path.open('rb', buffering=0) as reader:
        fcntl.lockf(reader, fcntl.LOCK_SH | fcntl.LOCK_NB, 1, 23)
        assert record_owner() == os.getpid()
        os.close(os.dup(reader.fileno()))
        assert record_owner() == 0
        assert os.pread(reader.fileno(), PAGE, OFFSETS[0]) == EXPECTED[0]
        # FSYNC is separate from the close callback. Record the existing
        # read-only refusal without requiring a future owner to refuse it.
        try:
            os.fsync(reader.fileno())
        except OSError as error:
            if error.errno != errno.EROFS:
                raise
            print('read-only fsync: EROFS', flush=True)
        else:
            print('read-only fsync: success', flush=True)

    # A direct reader shares the lock namespace. A duplicate keeps the
    # flock, unlike the process lock above, until its final close.
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_DIRECT), 'rb', buffering=0) as direct:
        with path.open('rb', buffering=0) as reader:
            fcntl.flock(reader, fcntl.LOCK_SH | fcntl.LOCK_NB)
            with os.fdopen(os.dup(reader.fileno()), 'rb', buffering=0) as duplicate:
                reader.close()
                assert_file_locked(direct, True)
                assert os.pread(duplicate.fileno(), PAGE, OFFSETS[0]) == EXPECTED[0]
        assert_file_locked(direct, False)
    print('record lock released on dup close; flock held through final close', flush=True)


def check_fixed_stat(pool, mode):
    flags = os.statvfs(pool.mnt).f_flag
    assert flags & os.ST_RDONLY and flags & os.ST_NOATIME, flags
    def attrs():
        return pool.status()['mounted_inode_cache']['getattr']['activity']

    with pool.file.open('rb', buffering=0) as f:
        initial = os.fstat(f.fileno())
        assert initial.st_atime_ns == 946684800000000001
        assert initial.st_mode & 0o777 == 0o600
        fields = ('st_ino', 'st_mode', 'st_size', 'st_atime_ns', 'st_mtime_ns', 'st_ctime_ns')
        expected = tuple(getattr(initial, field) for field in fields)
        before = attrs()
        for _ in range(64):
            assert os.pread(f.fileno(), PAGE, OFFSETS[0]) == EXPECTED[0]
            current = os.fstat(f.fileno())
            assert tuple(getattr(current, field) for field in fields) == expected
        after = attrs()
        calls = sum(after[k] - before[k] for k in ('hits', 'misses'))
        assert calls == (64 if mode == 'fixed-stat-before' else 0), (before, after)
        print('GETATTR requests for 64 warm checks:', calls, flush=True)
        fresh_ino = sp.check_output(['stat', '--cached=never', '-c', '%i', pool.file],
                                    text=True, timeout=5).strip()
        assert int(fresh_ino) == initial.st_ino
        fresh = attrs()
        refresh_calls = sum(fresh[k] - after[k] for k in ('hits', 'misses'))
        assert refresh_calls > 0, (after, fresh)
        time.sleep(5.1)  # nearline has a five-second attribute lifetime
        assert os.fstat(f.fileno()).st_atime_ns == initial.st_atime_ns
        expired = attrs()
        assert sum(expired[k] - fresh[k] for k in ('hits', 'misses')) == 1, (fresh, expired)
        print(f'GETATTR requests after forced refresh: {refresh_calls}; after expiry: 1', flush=True)

    # Use the mount's directory FD so the nobody user can reach the
    # mounted path even if the private harness lives under /root.
    parent = os.open(pool.mnt, os.O_RDONLY | os.O_DIRECTORY)
    try:
        with reader_identity(True):
            assert os.stat(pool.file.name, dir_fd=parent).st_ino == initial.st_ino
            try:
                fd = os.open(pool.file.name, os.O_RDONLY, dir_fd=parent)
            except OSError as error:
                assert error.errno == errno.EACCES, error
            else:
                os.close(fd)
                raise AssertionError('warm stat let a second caller read a private file')
    finally:
        os.close(parent)
    print('warm attributes did not bypass the owner open check', flush=True)


def compare_reopens(pool, other, mode):
    fixed_stat = mode in ('fixed-stat-before', 'fixed-stat')
    options = ('--coherency', 'nearline', '--options', 'allow_other') if fixed_stat else ()
    pool.mount('read-only', '--read-only', *options)
    initial = pool.file.stat()
    if fixed_stat:
        check_fixed_stat(pool, mode)
    if mode == 'clean':
        check_clean_close(pool.file)
    if mode in ('attrs-before', 'attrs', 'getattr'):
        # A retained descriptor isolates GETATTR from name lookup and open.
        def probes():
            inode = pool.status()['mounted_inode_cache']
            arc = inode['activity']
            return arc['hits'] + arc['misses'], inode.get('getattr')

        with pool.file.open('rb', buffering=0) as f:
            assert os.pread(f.fileno(), PAGE, OFFSETS[0]) == EXPECTED[0]
            os.fstat(f.fileno())
            before, first = probes()
            for _ in range(64):
                current = os.fstat(f.fileno())
                assert current.st_ino == initial.st_ino and current.st_size == initial.st_size
                assert current.st_atime_ns == initial.st_atime_ns
                assert current.st_ctime_ns == initial.st_ctime_ns
            after, last = probes()
            delta = after - before
            print('engine inode probes for 64 fstats:', delta, flush=True)
            assert delta == (64 if mode == 'attrs-before' else 0), delta
            if mode == 'getattr':
                assert first['entries'] > 0 and first['table_bytes'] > 0, first
                previous = first['activity']
                expected = dict(previous, hits=previous['hits'] + 64)
                assert last == dict(first, activity=expected), (first, last)
                line, = [line for line in pool.status(text=True).splitlines() if 'GETATTR replies:' in line]
                fields = dict(expected, entries=last['entries'], table_bytes=last['table_bytes'])
                assert all(f'{key}={value}' in line.split() for key, value in fields.items()), line
                print(line.strip(), flush=True)
    readers = [('fuse', pool.file), ('zfs', other)]
    for _, path in readers:
        reopen_batch(path, 8)
    if mode in ('metadata-before', 'metadata'):
        # Count all inode probes in a warm open/read/close, including the
        # separate engine check of the target kind. No owner payload reads.
        def inode_probes():
            arc = pool.status()['mounted_inode_cache']['activity']
            return arc['hits'] + arc['misses']

        before = inode_probes()
        reopen_batch(pool.file, 64)
        delta = inode_probes() - before
        print('inode probes for 64 warm reopens:', delta, flush=True)
        assert delta == (192 if mode == 'metadata-before' else 128), delta
    with ExitStack() as held:
        if mode in ('held', 'unrelated'):
            # Separate opens (not dup) put one live handle per reader in
            # the owner. Hold them outside the timed open/read/close loop.
            for name, path in readers:
                target = path if mode == 'held' else path.with_name('neighbor')
                for _ in range(8192):
                    reader = held.enter_context(target.open('rb', buffering=0))
                if mode == 'unrelated':
                    assert os.fstat(reader.fileno()).st_ino != path.stat().st_ino
                    assert os.pread(reader.fileno(), PAGE, 0) == NEIGHBOR
                else:
                    assert os.pread(reader.fileno(), PAGE, OFFSETS[0]) == EXPECTED[0]
                print(f'{name}: holding 8192 readers on {target.name}', flush=True)
        for run in range(4):
            for name, path in readers[::1 if run % 2 == 0 else -1]:
                before = pool.activity() if name == 'fuse' else None
                cpu = owner_cpu_ticks(pool.owner.pid) if name == 'fuse' and mode in ('held', 'unrelated', 'clean') else None
                result = reopen_batch(path, 512)
                if cpu is not None:
                    result['owner_cpu_ticks'] = owner_cpu_ticks(pool.owner.pid) - cpu
                    result['ticks_per_second'] = os.sysconf('SC_CLK_TCK')
                if before is not None:
                    after = pool.activity()
                    reads = sum(after[k] - before[k] for k in ('hits', 'misses'))
                    assert reads == (result['count'] if mode == 'owner' else 0), (before, after)
                    result['owner_reads'] = reads
                    current = pool.file.stat()
                    assert current.st_ino == initial.st_ino
                    assert current.st_atime_ns == initial.st_atime_ns
                    assert current.st_ctime_ns == initial.st_ctime_ns
                print(json.dumps(dict(run=run, fs=name, **result)), flush=True)
    pool.export()

    # A writable import must not reuse pages across clean reader closes.
    pool.mount('writable', '--options', 'noatime')
    reopen_batch(pool.file, 8)
    before = pool.activity()
    reopen_batch(pool.file, 8)
    after = pool.activity()
    assert sum(after[k] - before[k] for k in ('hits', 'misses')) == 8, (before, after)
    with pool.file.open('r+b', buffering=0) as writer:
        assert os.pwrite(writer.fileno(), b'new', OFFSETS[0]) == 3
        os.fsync(writer.fileno())
    with pool.file.open('rb', buffering=0) as reader:
        assert os.pread(reader.fileno(), PAGE, OFFSETS[0]) == b'new' + EXPECTED[0][3:]
    os.truncate(pool.file, OFFSETS[0] + 3)
    if fixed_stat:
        pool.file.chmod(0o644)
    changed = PAYLOAD[:OFFSETS[0]] + b'new'
    assert pool.file.read_bytes() == changed
    pool.export()
    pool.mount('new-view', '--read-only')
    if fixed_stat:
        current = pool.file.stat()
        assert current.st_mode & 0o777 == 0o644 and current.st_size == len(changed)
    for _ in range(2):
        assert pool.file.read_bytes() == changed
    pool.export()


def main(cli, scratch, non_root, reopen, cycle, shift):
    if not __debug__:
        raise ValueError('run with assertions enabled')
    require_private_runtime()
    if zpool('list', '-H', '-o', 'name') or os.sysconf('SC_PAGE_SIZE') != PAGE:
        raise ValueError('expected a disposable 4 KiB page guest with no imported ZFS pools')
    assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
    configure('one')
    work = Path(tempfile.mkdtemp(prefix='warm-reads-', dir=scratch))
    print('fixture:', work, flush=True)
    with ExitStack() as stack:
        pool = Pool(cli, work / 'tidefs', b'w')
        stack.callback(pool.close)
        pool.payload = PAYLOAD
        pool.seed()
        if reopen in ('fixed-stat-before', 'fixed-stat'):
            pool.mount('private')
            pool.file.chmod(0o600)
            os.utime(pool.file, ns=(946684800000000001, 946684800000000002))
            pool.export()
        neighbor = reopen == 'unrelated'
        if neighbor:
            pool.mount('neighbor')
            seed_neighbor(pool.file)
            pool.export()
        other = stack.enter_context(reference(work, read_only=bool(reopen), neighbor=neighbor))
        if shift:
            pool.mount('shift', '--options', 'noatime,allow_other')
            compare_shift(pool, other, shift)
            return
        if cycle:
            pool.mount('cycle', '--options', 'noatime,allow_other')
            if cycle == 'whole-fills':
                compare_whole_fills(pool, other)
            elif cycle.startswith('rotate'):
                compare_rotation(pool, other, cycle)
            elif cycle.startswith('batch'):
                compare_batches(pool, other, cycle)
            else:
                compare_cycle(pool, other, cycle)
            return
        if reopen:
            compare_reopens(pool, other, reopen)
            return
        pool.mount('warm', '--options', 'noatime,allow_other' if non_root else 'noatime')
        compare(pool, other, non_root)
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--shift', choices=('control', 'retain', 'history', 'counters', 'cluster'),
                      help='move one of three ranges as UID/GID 65534')
    mode.add_argument('--cycle', choices=('engine', 'cache', 'cold', 'loop', 'probe', 'region-before', 'region',
                                          'span-before', 'span', 'prefix-before', 'prefix',
                                          'wide-before', 'wide', 'full', 'batch-before', 'batch',
                                          'batch32', 'batch128', 'batch-stats', 'batch-mixed-before',
                                          'batch-mixed', 'batch-reverse', 'batch-group-before',
                                          'batch-group', 'batch-group-reverse', 'rotate', 'rotate-before',
                                          'rotate-five', 'rotate-five-before', 'rotate-stats',
                                          'rotate-distinct', 'rotate-group-before', 'rotate-group',
                                          'rotate-group-history', 'rotate-offset-before', 'rotate-offset', 'whole-fills'),
                      help='repeat pages as UID/GID 65534, or reopen for larger reads as root')
    mode.add_argument('--reopen', choices=('owner', 'kernel', 'held', 'unrelated', 'clean', 'attrs-before', 'attrs',
                                          'getattr', 'metadata-before', 'metadata', 'fixed-stat-before', 'fixed-stat'),
                      help='check who serves clean reopens on a read-only import')
    mode.add_argument('--non-root', action='store_true', help='read both open files as UID/GID 65534')
    args = parser.parse_args()
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.non_root, args.reopen, args.cycle, args.shift)
