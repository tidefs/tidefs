#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise clean-cache RAM admission and replacement on ordinary FUSE mounts."""

import argparse
from contextlib import contextmanager, ExitStack
import errno
import fcntl
import json
import os
from pathlib import Path
import secrets
import signal
import stat
import subprocess as sp
import tempfile
import time
from uuid import UUID


RUNTIME = Path('/run/tidefs')
PAYLOAD_LIMIT = 32 << 20
INODE_LIMIT = 8 << 20
ROOT = '0' * 32


def mounted(point):
    targets = sp.check_output(['findmnt', '-rn', '-o', 'TARGET'], text=True, timeout=5)
    return str(point) in targets.splitlines()


class Pool:
    def __init__(self, cli, row, byte):
        self.cli = cli
        self.row = row
        self.row.mkdir()
        self.member = row / 'member'
        self.mnt = row / 'mnt'
        self.mnt.mkdir()
        self.name = 'qram' + secrets.token_hex(4)
        self.env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
        self.env.pop('LD_PRELOAD', None)
        self.owner = None
        self.payload = byte * (64 << 10)
        self.file = self.mnt / 'payload'

    def ctl(self, *args):
        p = sp.run([self.cli, *args], env=self.env, text=True, capture_output=True, timeout=60)
        assert p.returncode == 0, (args, p.stdout, p.stderr)
        return p.stdout

    def mount(self, phase, *args, devices=None):
        assert self.owner is None and not mounted(self.mnt)
        log = self.row / f'{phase}.log'
        with log.open('xb') as out:
            self.owner = sp.Popen([self.cli, 'pool', 'import', self.name, '--foreground',
                                   '--mountpoint', self.mnt, '--devices', *(devices or (self.member,)), *args], stdin=sp.DEVNULL,
                                  stdout=out, stderr=sp.STDOUT, env=self.env)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and self.owner.poll() is None:
            if mounted(self.mnt):
                p = sp.run([self.cli, 'pool', 'status', self.name, '--json'], env=self.env,
                           text=True, capture_output=True, timeout=5)
                if p.returncode == 0:
                    return
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def seed(self):
        with self.member.open('xb') as f:
            f.truncate(256 << 20)
        self.ctl('pool', 'create', self.name, '--file-devices', '--no-mount',
                 '--devices', self.member)
        self.mount('seed')
        with self.file.open('xb') as f:
            assert f.write(self.payload) == len(self.payload)
            f.flush()
            os.fsync(f.fileno())
        self.export()

    def status(self, *, text=False):
        # Only the JSON form carries the structured owner_busy refusal.
        args = [self.cli, 'pool', 'status', self.name]
        if not text:
            args.append('--json')
        for _ in range(40):
            reply = sp.run(args, env=self.env, text=True, capture_output=True, timeout=5)
            if reply.returncode == 0:
                return reply.stdout if text else json.loads(reply.stdout)
            if text:
                busy = 'live Pool owner busy or unavailable; retry pool status'
                assert busy in reply.stderr and self.owner.poll() is None, reply.stderr
            else:
                status = json.loads(reply.stdout)
                assert status.get('kind') == 'owner_busy' and status.get('retryable') is True, status
            time.sleep(.025)
        raise AssertionError(('status remained busy', reply.stdout, reply.stderr))

    def activity(self, **expected):
        status = self.status()
        activity = status['mounted_read_cache']['activity']
        assert activity is not None, status
        for key, value in expected.items():
            assert activity[key] == value, (expected, activity)
        return activity

    def payload_residency(self, files=0, file_bytes=0, windows=0, window_bytes=0):
        # No concurrent I/O here: the live cache sample and the separate
        # governor charge must agree down to the retained tables.
        cache = self.status()['mounted_read_cache']
        now = cache['residency']
        assert (now['whole_files'], now['whole_file_bytes']) == (files, file_bytes), cache
        assert (now['windows'], now['window_bytes']) == (windows, window_bytes), cache
        assert now['table_bytes'] + file_bytes + window_bytes == cache['retained_bytes'], cache
        text = self.status(text=True)
        fields = text.split('payload now: ', 1)[1].splitlines()[0].split()
        assert all(f'{key}={value}' in fields for key, value in now.items()), (text, now)
        return now

    def assert_status(self, admission, has_payload):
        status = self.status()
        assert status['mounted_cache_host_admission'] == admission, status
        payload = status['mounted_read_cache']
        inode = status['mounted_inode_cache']
        limit = (0, 0) if admission == 'bypassed' else (PAYLOAD_LIMIT, INODE_LIMIT)
        for row, cap in zip((payload, inode), limit):
            assert row['limit_bytes'] == cap and row['dataset_limit_bytes'] == cap // 2, row
            assert row['retained_bytes'] <= cap // 2, row
        if admission == 'bypassed':
            assert payload['datasets'] == inode['datasets'] == [], (payload, inode)
        else:
            assert 0 < inode['retained_bytes'], inode
            if has_payload:
                [row] = payload['datasets']
                assert row['dataset_id'] == ROOT and len(self.payload) <= row['retained_bytes'] <= len(self.payload) + 1024, payload
            else:
                assert payload['retained_bytes'] == 0, payload

    def read(self, stack, admission):
        assert self.file.stat().st_size == len(self.payload)
        f = stack.enter_context(self.file.open('rb', buffering=0))
        assert f.read() == self.payload
        self.assert_status(admission, admission != 'bypassed')
        return f

    def export(self):
        # Draining after a successful unmount can outlast an admin turn.
        # Only retry this explicit refusal, with the original owner alive.
        deadline = time.monotonic() + 30
        while True:
            reply = sp.run([self.cli, 'pool', 'export', self.name], env=self.env,
                           text=True, capture_output=True, timeout=60)
            if reply.returncode == 0:
                break
            if (self.owner.poll() is not None or time.monotonic() >= deadline
                    or f"pool '{self.name}' export refused: FUSE path {self.mnt}" not in reply.stderr
                    or 'was detached but its carrier is still draining;' not in reply.stderr):
                raise AssertionError((reply.stdout, reply.stderr))
            print('waiting for the detached FUSE carrier to drain', flush=True)
        assert self.owner.wait(timeout=45) == 0 and not mounted(self.mnt)
        self.owner = None

    def kill(self):
        self.owner.kill()
        assert self.owner.wait(timeout=10) == -signal.SIGKILL
        self.owner = None
        self.unmount()

    def unmount(self):
        if mounted(self.mnt):
            sp.run(['umount', '--lazy', '--no-canonicalize', self.mnt], check=True, timeout=10)
        assert not mounted(self.mnt)

    def close(self):
        if self.owner is not None and self.owner.poll() is None:
            self.owner.kill()
            self.owner.wait(timeout=10)
        self.unmount()


def configure(policy):
    directory = RUNTIME / 'cache-ram'
    directory.mkdir(mode=0o755)
    limit = {'invalid': 'oops', 'zero': '0', 'two': '2'}.get(policy, '1')
    (directory / 'limit').write_text(limit + '\n')
    for index in range({'one': 1, 'two': 2}.get(policy, 0)):
        (directory / f'slot-{index}').touch(exist_ok=False)
    return directory


def assert_bypass_reason(pool, reason):
    field = 'mounted_cache_host_bypass_reason'
    full = pool.status()
    narrow = json.loads(pool.ctl('pool', 'status', pool.name, '--cache-only', '--json'))
    assert full[field] == narrow[field] == reason, (full, narrow)
    assert full['mounted_cache_host_admission'] == narrow['mounted_cache_host_admission'], narrow
    lines = pool.status(text=True).splitlines()
    found = [line.strip() for line in lines if line.strip().startswith('mounted cache host bypass reason:')]
    assert found == ([] if reason is None else [f'mounted cache host bypass reason: {reason}']), found


def assert_locked(slot, held):
    with slot.open('rb') as f:
        assert_file_locked(f, held)


def assert_file_locked(f, held):
    try:
        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        assert held, f.name
    else:
        assert not held, f.name
        fcntl.flock(f, fcntl.LOCK_UN)


@contextmanager
def bind_entry(source, target):
    sp.run(['mount', '--bind', source, target], check=True, timeout=10)
    try:
        assert target.stat().st_ino == source.stat().st_ino
        yield
    finally:
        sp.run(['umount', '--no-canonicalize', target], check=True, timeout=10)


def interleaved_windows(cli, scratch, mode):
    control = mode == 'interleave-control'
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='mounted-interleave-', dir=scratch)) / 'pool', b'i')
    print('fixture:', pool.row, flush=True)
    page = 4096
    paths = [pool.mnt / f'window-{i}' for i in range(4)]
    payload = [b''.join(bytes([1 + i * 32 + j]) * page for j in range(32)) for i in range(4)]
    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        configure('one')
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        for path, data in zip(paths, payload):
            assert path.write_bytes(data) == len(data)
        pool.export()
        pool.mount('interleave', '--options', 'noatime')
        with ExitStack() as reads:
            fds = [reads.enter_context(p.open('rb', buffering=0)).fileno() for p in paths]
            for fd in fds:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)

            def probe(i, offset):
                os.posix_fadvise(fds[i], offset, page, os.POSIX_FADV_DONTNEED)
                assert os.pread(fds[i], page, offset) == payload[i][offset:offset+page], (i, offset)

            # A different range for each inode on every pass is still a scan.
            for j in range(8, 24):
                for i in range(4):
                    probe(i, j * page)
            for i in range(4):
                probe(i, i * page)
            pool.activity(hits=0, misses=68, fills=0, refused_fills=0)
            pool.payload_residency()
            for i in range(4):
                probe(i, i * page)
            copies = 0 if control else 4
            pool.activity(hits=0, misses=72, fills=copies, fill_bytes=copies * page)
            pool.payload_residency(windows=copies, window_bytes=copies * page)
            start = time.perf_counter_ns()
            for step in range(256):
                i = step % 4
                probe(i, i * page)
            elapsed = time.perf_counter_ns() - start
            stats = pool.activity(hits=0 if control else 256, misses=328 if control else 72,
                                  fills=copies, hit_bytes=0 if control else 256 * page)
            print('interleaved:', json.dumps(dict(activity=stats,
                  reads_per_second=round(256e9 / elapsed))), flush=True)
            with paths[0].open('r+b', buffering=0) as writer:
                assert writer.write(b'changed') == 7
                os.fsync(writer.fileno())
                payload[0] = b'changed' + payload[0][7:]
            for i in range(4):
                probe(i, i * page)
            if not control:
                pool.activity(hits=259, misses=73, fills=4)
                pool.payload_residency(windows=3, window_bytes=3 * page)
            if mode == 'interleave-layouts':
                def check_counts(one, two, three):
                    count = one + 2 * two + 3 * three
                    now = pool.payload_residency(windows=count, window_bytes=count * page)
                    actual = (now['one_window_entries'], now['two_window_entries'], now['three_window_entries'])
                    assert actual == (one, two, three), now
                    print('window entries:', actual, 'windows:', count, flush=True)

                check_counts(3, 0, 0)
                for _ in range(2):
                    probe(1, 25 * page)
                check_counts(2, 1, 0)
                # The invalidated file has no retained windows. Pack a fresh
                # three-region cycle next to the pair and two singletons.
                for _ in range(2):
                    for pos in (25, 27, 29):
                        probe(0, pos * page)
                check_counts(2, 1, 1)
                with paths[0].open('r+b', buffering=0) as writer:
                    assert os.pwrite(writer.fileno(), b'X', 27 * page) == 1
                    os.fsync(writer.fileno())
                payload[0] = payload[0][:27 * page] + b'X' + payload[0][27 * page + 1:]
                check_counts(2, 1, 0)
        pool.export()
        pool.mount('cold', '--read-only')
        for path, data in zip(paths, payload):
            assert path.read_bytes() == data
        pool.export()


def read_window(cli, scratch, mode):
    turnover = mode.startswith('turnover')
    adjacent = mode.startswith('adjacent')
    interior = turnover or adjacent or mode.startswith('interior')
    pair = interior or mode.startswith('pair')
    header = mode.startswith('header')
    control = not (turnover or adjacent) and mode.endswith('control')
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='mounted-window-', dir=scratch)) / 'pool', b'w')
    print('fixture:', pool.row, flush=True)
    page = 4096
    offset = 0 if header else 37 * page
    # Distinct pages make a shifted reply visible even on an aligned request.
    pool.payload = b''.join(i.to_bytes(4, 'little') * (page // 4) for i in range(512))
    with ExitStack() as stack:
        stack.callback(pool.close)
        configure('one')
        pool.seed()
        pool.mount('windows', '--options', 'noatime')
        with pool.file.open('rb', buffering=0) as f:
            fd = f.fileno()
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)

            def probe(start, n=page):
                os.posix_fadvise(fd, start, n, os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, n, start) == pool.payload[start:start+n], start

            for i in range(16):
                probe((i + 1) * page)
            lower = offset - page if adjacent else (23 * page if interior else 0)
            starts = (lower, offset) if pair else (offset,)
            for pos in starts:
                probe(pos)
            pool.activity(hits=0, misses=16 + len(starts), fills=0, refused_fills=0)
            assert pool.status()['mounted_read_cache']['retained_bytes'] == 0
            for pos in starts:
                probe(pos)
            attempts = 16 + 2 * len(starts)
            copies = 0 if control else len(starts)
            pool.activity(hits=0, misses=attempts, fills=copies, fill_bytes=copies * page)
            used = pool.status()['mounted_read_cache']['retained_bytes']
            assert used == 0 if control else copies * page < used <= copies * page + 1024, used
            if not control:
                print('window residency:', pool.payload_residency(windows=copies, window_bytes=copies * page))
            samples = []
            for i in range(256):
                pos = starts[i % len(starts)]
                start = time.perf_counter_ns()
                probe(pos)
                samples.append(time.perf_counter_ns() - start)
            stats = pool.activity(hits=0 if control else len(samples),
                                  misses=attempts + (len(samples) if control else 0),
                                  hit_bytes=0 if control else len(samples) * page)
            print('forced partial reads:', json.dumps(dict(activity=stats,
                reads_per_second=round(1e9 * len(samples) / sum(samples)),
                p95_us=sorted(samples)[len(samples) * 95 // 100] / 1000)), flush=True)
            if turnover:
                # Keep page 37 hot. Read each new page twice, changing
                # sides so the retained bytes must move within the slot.
                rounds = 32
                old = mode == 'turnover-control'
                for i in range(rounds):
                    lower = (64 + i if i % 2 == 0 else 35 - i) * page
                    probe(lower)
                    probe(lower)
                    if i == 0:
                        count = 1 if old else 2
                        pool.payload_residency(windows=count, window_bytes=count * page)
                    probe(offset)
                hits = 0 if old else rounds
                fills = rounds * (2 if old else 1)
                stats = pool.activity(hits=stats['hits'] + hits, misses=stats['misses'] + 3 * rounds - hits,
                                      fills=stats['fills'] + fills, evictions=0, refused_fills=0)
                assert pool.status()['mounted_read_cache']['retained_bytes'] == used
                pool.payload_residency(windows=2, window_bytes=2 * page)
                print(f'partner changes: {rounds}, retained hits: {hits}, fills: {fills}', flush=True)
            if adjacent:
                # An 8 KiB request can use the two contiguous 4 KiB windows
                # as one reply. Neither half covers the following page.
                probe(lower, 2 * page)
                joined = int(mode == 'adjacent')
                stats = pool.activity(hits=stats['hits'] + joined, misses=stats['misses'] + 1 - joined,
                                      window_hit_bytes=stats['window_hit_bytes'] + 2 * page * joined,
                                      fills=2, refused_fills=0)
                pool.payload_residency(windows=2, window_bytes=2 * page)
                assert pool.status()['mounted_read_cache']['retained_bytes'] == used
                probe(lower, 3 * page)
                assert pool.activity()['misses'] > stats['misses']
                print(f'adjacent windows: {joined} joined hits, overrun missed', flush=True)
            elif pair:
                # Contiguous storage in the cache cannot bridge a file gap.
                probe(lower, 2 * page)
                assert pool.activity()['misses'] > stats['misses']
                probe(lower + page)
                if interior:
                    probe(lower - page)
                    probe(0)
            if header:
                # A cached page at zero does not prove a 4 KiB EOF. Force a
                # larger daemon request, then verify the next page separately.
                probe(0, 3 * page)
                assert pool.activity()['misses'] > stats['misses']
            else:
                probe(0)
                probe(offset - page, 3 * page)
            probe(offset + page)
            probe(offset)
            with pool.file.open('r+b', buffering=0) as w:
                assert os.pwrite(w.fileno(), b'changed', offset + 8) == 7
                os.fsync(w.fileno())
                pool.payload = pool.payload[:offset+8] + b'changed' + pool.payload[offset+15:]
                if pair:
                    pool.payload_residency()
                    probe(lower)
                for _ in range(3):
                    probe(offset)
                w.truncate(offset + 17)
                os.fsync(w.fileno())
                pool.payload = pool.payload[:offset+17]
                probe(offset)
                w.truncate(offset + 2 * page)
                os.fsync(w.fileno())
                pool.payload = pool.payload.ljust(offset + 2 * page, b'\0')
                probe(offset, 2 * page)
        pool.export()
        pool.mount('cold', '--read-only')
        assert pool.file.read_bytes() == pool.payload
        pool.export()


def trim_pressure(cli, scratch, control):
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='mounted-trim-', dir=scratch)) / 'pool', b't')
    print('fixture:', pool.row, flush=True)
    page, size = 4096, 128 << 10
    pool.payload = b''.join(bytes([n]) * page for n in range(256))
    # The last file reaches the local byte limit before accounting for tables.
    count = (PAYLOAD_LIMIT // 2 - 64 * page) // size
    paths = [pool.mnt / f'entry-{i}' for i in range(count)]

    def contents(i):
        return bytes([i + 1]) * size

    with ExitStack() as stack:
        stack.callback(pool.close)
        configure('one')
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed')
        assert pool.file.write_bytes(pool.payload) == len(pool.payload)
        for i, path in enumerate(paths):
            assert path.write_bytes(contents(i)) == size
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()
        pool.mount('pressure', '--options', 'noatime')
        with ExitStack() as files:
            reader = files.enter_context(pool.file.open('rb', buffering=0))
            os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)

            def probe(f, offset, want):
                os.posix_fadvise(f.fileno(), offset, len(want), os.POSIX_FADV_DONTNEED)
                assert os.pread(f.fileno(), len(want), offset) == want

            def read_page(n):
                probe(reader, n * page, bytes([n]) * page)

            for _ in range(2):
                for n in range(96, 160):
                    read_page(n)
            for n in (155, 99):
                read_page(n)
            pool.activity(window_fills=64, hits=2, misses=128)
            handles = [files.enter_context(path.open('rb', buffering=0)) for path in paths]
            for i, handle in enumerate(handles[:-1]):
                probe(handle, 0, contents(i))
            before = pool.payload_residency(count - 1, (count - 1) * size, 64, 64 * page)
            assert before['two_chance_bytes'] == 64 * page, before
            pool.activity(evictions=0, refused_fills=0)
            probe(handles[-1], 0, contents(count - 1))
            saved = 62 * page + 8
            if control:
                after = pool.payload_residency(count - 1, (count - 1) * size, 64, 64 * page)
                pool.activity(evictions=1, evicted_bytes=size)
            else:
                after = pool.payload_residency(count, count * size, 2, 2 * page)
                assert after['two_window_entries'] == 1 and after['one_chance_bytes'] == 2 * page, after
                assert before['table_bytes'] == after['table_bytes'] + 8, (before, after)
                stats = pool.activity(evictions=0, evicted_bytes=0, window_trims=1, window_trim_bytes=saved)
                [row] = pool.status()['mounted_read_cache']['datasets']
                assert row['mount_activity'] == stats
                assert row['mount_residency'] == after
                text = pool.status(text=True).split()
                assert 'window_trims=1' in text and f'window_trim_bytes={saved}' in text
            read_page(99)
            read_page(155)
            probe(handles[-1], 0, contents(count - 1))
            pool.activity(hits=5, window_hits=4)
            probe(handles[0], 0, contents(0))
            pool.activity(hits=5 if control else 6, misses=128 + count + int(control))
            read_page(123)
            pool.activity(window_hits=4 + int(control), misses=129 + count)
            print('before and after byte pressure:', json.dumps([before, after]), flush=True)
        pool.export()
        pool.mount('verify', '--read-only')
        assert pool.file.read_bytes() == pool.payload
        pool.export()


def last_close(cli, scratch, control, activity_control=False):
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='read-close-', dir=scratch)) / 'pool', b'x')
    print('fixture:', pool.row, flush=True)
    with ExitStack() as stack:
        stack.callback(pool.close)
        configure('one')
        pool.seed()
        pool.mount('readers', '--options', 'noatime')
        size = len(pool.payload)
        with pool.file.open('rb', buffering=0) as last:
            with pool.file.open('rb', buffering=0) as first:
                assert first.read() == pool.payload
                pool.payload_residency(files=1, file_bytes=size)
                pool.file.unlink()
                assert not pool.file.exists()
                assert os.fstat(last.fileno()).st_nlink == 0
            before = pool.activity(invalidations=0)
            os.posix_fadvise(last.fileno(), 0, size, os.POSIX_FADV_DONTNEED)
            assert os.pread(last.fileno(), size, 0) == pool.payload
            pool.activity(hits=before['hits'] + 1, hit_bytes=before['hit_bytes'] + size,
                          invalidations=0)
            pool.payload_residency(files=1, file_bytes=size)
        # RELEASE can arrive after close(2). Wait for the owner's invalidation.
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline and pool.activity()['invalidations'] == 0:
            time.sleep(0.05)
        after = pool.activity(invalidations=0 if control else 1)
        pool.payload_residency(files=int(control), file_bytes=size if control else 0)
        cache = pool.status()['mounted_read_cache']
        print('Final close: invalidations, retained bytes:', after['invalidations'],
              cache['retained_bytes'], flush=True)
        if not control:
            assert cache['retained_bytes'] == 0, cache
            assert cache['datasets'] == cache['uncharged_history'] == [], cache
            text = pool.status(text=True)
            needle = f'uncharged activity {ROOT}: '
            if activity_control:
                assert 'uncharged_activity' not in cache and needle not in text, cache
                print('Control: the import retains the counters but the dataset is missing', flush=True)
            else:
                [row] = cache['uncharged_activity']
                assert row == {'dataset_id': ROOT, 'mount_activity': after}, row
                [line] = [line.strip() for line in text.splitlines() if needle in line]
                assert line.startswith(needle) and 'hits=1' in line.split() and 'invalidations=1' in line.split(), line
                print('Dataset: 1 hit, 1 invalidation, no retained charge', flush=True)
        pool.export()
        pool.mount('reopen')
        assert not pool.file.exists()
        pool.payload_residency()
        if not control and not activity_control:
            cache = pool.status()['mounted_read_cache']
            assert cache['uncharged_activity'] == [], cache
            assert 'uncharged activity ' not in pool.status(text=True)
        pool.export()


def read_after_writes(cli, scratch, *, tickets=False):
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='read-fences-', dir=scratch)) / 'pool', b'x')
    print('fixture:', pool.row, flush=True)
    page = 4096
    pool.payload = b'x' * page
    with ExitStack() as stack:
        stack.callback(pool.close)
        configure('one')
        pool.seed()
        pool.mount('writes', '--options', 'noatime')
        with pool.file.open('r+b', buffering=0) as f:
            fd = f.fileno()

            def probe(expected):
                os.posix_fadvise(fd, 0, len(expected), os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, len(expected), 0) == expected

            def measure(writes, expected):
                os.fsync(fd)
                probe(expected)
                pool.payload_residency(files=1, file_bytes=page)
                before = pool.activity()
                count = 1024
                start = time.perf_counter_ns()
                for _ in range(count):
                    probe(expected)
                elapsed = time.perf_counter_ns() - start
                after = pool.activity()
                # DONTNEED is advisory. Count only probes that reached the owner.
                hits = after['hits'] - before['hits']
                assert 0 < hits <= count, (hits, count)
                for key, value in dict(hit_bytes=hits * page, misses=0,
                                       fills=0, invalidations=0, window_hits=0).items():
                    assert after[key] - before[key] == value, (key, before, after)
                owner = after['hit_probe_ns'] - before['hit_probe_ns']
                assert 0 < owner <= elapsed, (owner, elapsed)
                if tickets:
                    cache = pool.status()['mounted_read_cache']
                    [row] = cache['datasets']
                    for activity in (cache['activity'], row['mount_activity']):
                        assert activity['fill_tickets_full'] == activity['fill_tickets_revoked'] == 0
                    assert cache['history']['pending_fills'] == row['mount_history']['pending_fills'] == 0
                    lines = pool.status(text=True).splitlines()
                    [summary] = [line for line in lines if line.strip().startswith('read history:')]
                    assert 'pending_fills=0' in summary.split(), summary
                print(json.dumps(dict(writes=writes, reads=count, hits=hits, probe_ns=owner,
                                      elapsed_ns=elapsed)), flush=True)

            measure(0, pool.payload)
            for i in range(1, 1026):
                data = i.to_bytes(4, 'little') * (page // 4)
                assert os.pwrite(fd, data, 0) == page
                if i in (1, 1024, 1025):
                    measure(i, data)
            # Extending past the old EOF must discard the whole-file reply.
            assert os.pwrite(fd, b'z', 2 * page) == 1
            os.fsync(fd)
            probe(data + bytes(page) + b'z')
            os.ftruncate(fd, page // 2)
            os.fsync(fd)
            probe(data[:page // 2])
            assert os.pread(fd, page, page // 2) == b''
        pool.export()
        pool.mount('reopen')
        pool.payload_residency()
        assert pool.file.read_bytes() == data[:page // 2]
        pool.export()


def pressure_counts(deferred=0, failed=0, grants=0, credit=0):
    return dict(pressure_deferrals=deferred, pressure_retry_failures=failed,
                sibling_grants=grants, sibling_grant_bytes=credit)


def check_single_dataset_activity(pool, want):
    cache = pool.status()['mounted_read_cache']
    [row] = cache['datasets']
    for counters in (cache['activity'], row['mount_activity']):
        assert all(counters[key] == value for key, value in want.items()), (counters, want)
    text = pool.status(text=True).splitlines()
    for label in ('activity since import:', 'active mounts:'):
        [line] = [line for line in text if label in line]
        for key, value in want.items():
            assert f'{key}={value}' in line.split(), line


def file_history_loss(pool, paths, contents, bound, before):
    # The first two evictions share a group. Both distant groups use
    # the same pair, but only the first shares the old direct slot.
    first, second, distant, third = (paths[i].stat().st_ino for i in (0, 1, 1024, 512))
    assert first // 64 == second // 64 and distant == first + 1024 and third == first + 512
    with ExitStack() as stack:
        def read(i):
            handle = stack.enter_context(paths[i].open('rb', buffering=0))
            want = contents(i)
            assert handle.read(len(want)) == want, i

        def check(evictions, lost):
            want = dict(file_history_losses=lost, evictions=evictions, slot_fallbacks=0,
                        slot_expansions=0, refused_fills=0, fills=bound + evictions)
            check_single_dataset_activity(pool, want)
            pool.payload_residency(files=bound, file_bytes=bound * len(contents(0)))
            print('Pool and dataset:', want, flush=True)

        for i in (0, 1, 1024, 512, *range(2, bound)):
            read(i)
        check(2, 0)
        read(bound)
        check(3, 2 if before else 0)
        read(bound + 1)
        check(4, 2)
    pool.export()
    pool.mount('reopen')
    pool.activity(file_history_losses=0, evictions=0)
    pool.payload_residency()
    assert paths[0].read_bytes() == contents(0)
    pool.export()


def returning_files(pool, paths, contents, bound, mode):
    size = len(contents(0))
    sparse = mode in ('sparse-rotation', 'sparse-rotation-before')
    expand = mode in ('returning', 'slot-stats', 'long-rotation', 'sparse-rotation')
    check_slots = sparse or mode.startswith('slot-') or mode.startswith('long-rotation')
    additional = len(paths) - bound

    def check_activity(expansions, fallbacks, losses=0):
        want = dict(slot_expansions=expansions, slot_fallbacks=fallbacks, refused_fills=0)
        if sparse:
            want['file_history_losses'] = losses
        check_single_dataset_activity(pool, want)
        print('Pool and dataset slot decisions:', want, flush=True)

    with ExitStack() as stack:
        handles = [stack.enter_context(path.open('rb', buffering=0)) for path in paths]
        expected = [contents(i) for i in range(len(paths))]
        attempts = 0
        if mode in ('slot-fallback', 'slot-fallback-before'):
            inos = [os.fstat(handle.fileno()).st_ino for handle in handles]
            assert inos == list(range(inos[0], inos[0] + len(paths))), (inos[0], inos[-1])
            # With eight groups, evicting the first group replaces the
            # last partial group's evidence. With 16 groups all 512 fit.
            attempts = len(paths) - (inos[0] % 64 if mode == 'slot-fallback-before' else 0)
            print('Inode range and attempts per return:', inos[0], inos[-1], attempts, flush=True)
        for turn in range(4):
            before = pool.activity()
            begin = time.perf_counter_ns()
            for i, handle in enumerate(handles):
                fd = handle.fileno()
                os.posix_fadvise(fd, 0, size, os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, size, 0) == expected[i], i
            elapsed = time.perf_counter_ns() - begin
            after = pool.activity()
            delta = {key: value - before[key] for key, value in after.items() if value != before[key]}
            active = expand and turn != 0
            count = len(paths) if active else bound
            hits = (bound if turn == 1 else count) if active else 0
            misses = len(paths) - hits
            evictions = 0 if active else additional if turn == 0 else len(paths)
            want = dict(hits=hits, hit_bytes=hits * size, misses=misses, fills=misses,
                        evictions=evictions, evicted_bytes=evictions * size, refused_fills=0,
                        scan_bypasses=0, sibling_evictions=0)
            print(json.dumps(dict(turn=turn, elapsed_ns=elapsed, activity=delta)), flush=True)
            assert all(delta.get(key, 0) == value for key, value in want.items()), (delta, want)
            residency = pool.payload_residency(files=count, file_bytes=count * size)
            cache = pool.status()['mounted_read_cache']
            [row] = cache['datasets']
            assert row['mount_residency'] == cache['residency'], row
            assert row['mount_activity'] == cache['activity'], row
            assert cache['retained_bytes'] == count * size + residency['table_bytes'], cache
            assert cache['retained_bytes'] <= cache['dataset_limit_bytes'], cache
            if check_slots:
                if attempts:
                    assert cache['retained_bytes'] + size > cache['dataset_limit_bytes'], cache
                # With one slot per group index, the second evicted run
                # overwrites the first. Each subsequent eviction loses one.
                losses = bound + turn * len(paths) if sparse and not expand else 0
                check_activity(additional if active else 0, turn * attempts, losses)
            print('Files, table bytes, total:', count, residency['table_bytes'],
                  cache['retained_bytes'], flush=True)
    pool.export()
    pool.mount('reopen')
    pool.payload_residency()
    pool.activity(hits=0, fills=0, evictions=0)
    if check_slots:
        # A new owner has no dataset row until the first charged fill.
        pool.activity(slot_expansions=0, slot_fallbacks=0)
    for i in (0, bound, len(paths) - 1):
        assert paths[i].read_bytes() == contents(i), i
    if check_slots:
        check_activity(0, 0)
    pool.export()


def hot_scan(pool, paths, contents, bound, mode):
    protect = not mode.endswith('-before')
    mixed = mode.startswith('mixed-scan')
    interleaved = 'interleaved' in mode
    check_stats = mixed or mode in ('hot-scan-stats', 'byte-scan', 'byte-scan-before')
    # Keep both sets open. Send each read through the owner, not the
    # kernel page cache. Include the cost of dropping clean pages.
    size = len(contents(0))
    with ExitStack() as stack:
        handles = [stack.enter_context(path.open('rb', buffering=0)) for path in paths]
        expected = [contents(i) for i in range(len(paths))]

        def check_skips(count):
            if not check_stats:
                return
            cache = pool.status()['mounted_read_cache']
            [row] = cache['datasets']
            if mixed or mode.startswith('byte-scan'):
                assert cache['retained_bytes'] == charged, cache
                assert row['mount_residency'] == cache['residency'], row
            for counters in (cache['activity'], row['mount_activity']):
                assert counters['scan_bypasses'] == counters['refused_fills'] == count, counters
                if mode == 'hot-scan-stats':
                    assert all(counters[key] == 0 for key in pressure_counts()), counters
            text = pool.status(text=True).splitlines()
            for label in ('activity since import:', 'active mounts:'):
                [line] = [line for line in text if label in line]
                for key in ('scan_bypasses', 'refused_fills'):
                    assert f'{key}={count}' in line.split(), line
            print('Pool and dataset scan bypasses:', count, flush=True)

        def read_set(label, indices, hits, refused, evicted):
            count = len(indices)
            before = pool.activity()
            begin = time.perf_counter_ns()
            for i in indices:
                fd = handles[i].fileno()
                os.posix_fadvise(fd, 0, size, os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, size, 0) == expected[i], i
            elapsed = time.perf_counter_ns() - begin
            after = pool.activity()
            delta = {key: value - before[key] for key, value in after.items() if value != before[key]}
            print(json.dumps(dict(phase=label, elapsed_ns=elapsed, activity=delta)), flush=True)
            want = dict(hits=hits, misses=count - hits, fills=count - hits - refused,
                        refused_fills=refused, evictions=evicted, evicted_bytes=evicted * size)
            assert all(delta.get(key, 0) == value for key, value in want.items()), (delta, want)
            return pool.payload_residency(files=bound, file_bytes=bound * size)

        original = range(bound)
        incoming = range(bound, 2 * bound)
        read_set('fill', original, 0, 0, 0)
        cold = bound // 8 if mixed else 0
        reused = bound - cold
        frequent = [i for i in original if i % 8 != 7] if interleaved else range(reused)
        read_set('first reuse', frequent, reused, 0, 0)
        hot = read_set('second reuse', frequent, reused, 0, 0)
        assert hot['two_chance_bytes'] == reused * size, hot
        assert hot['zero_chance_bytes'] == cold * size, hot
        charged = hot['table_bytes'] + bound * size
        if mode.startswith('byte-scan'):
            assert charged <= PAYLOAD_LIMIT // 2 < charged + size, (charged, size)
            print('Byte pressure: files, bytes with tables:', bound, charged, flush=True)
        check_skips(0)
        skipped = reused - cold if protect else 0
        scanned = read_set('scan', incoming, 0, skipped, bound - skipped)
        check_skips(skipped)
        assert scanned['two_chance_bytes'] == (0 if mixed else skipped * size), scanned
        assert scanned['table_bytes'] == hot['table_bytes'], (hot, scanned)
        hits = reused if protect else 0
        read_set('original set', frequent, hits, 0, reused - hits)
        read_set('new set', incoming, 0, 0, bound)
        # On the prior clock the first fills could leave before the
        # older files that spent their last chance later in the turn.
        extra = cold - 1 if mode == 'mixed-scan-interleaved-old-turn' else 0
        read_set('new reuse', incoming, bound - extra, 0, extra)
        if mixed:
            read_set('new steady', incoming, bound, 0, 0)
        check_skips(skipped)
    pool.export()
    pool.mount('reopen')
    if check_stats:
        pool.activity(scan_bypasses=0, refused_fills=0)
    pool.payload_residency()
    for i in [0, bound, 2 * bound - 1]:
        assert paths[i].read_bytes() == contents(i), i
    pool.export()


def replacement(cli, scratch, expected):
    # One short and 256 equal-sized whole files. The entry bound is reached
    # before the byte bound. The total distinguishes the actual victim without
    # probing (and potentially refilling) either of the eviction candidates.
    short, regular, bound = 4096, 8192, 256
    scan = expected in ('frequent', 'one-bit', 'chances')
    byte_scan = expected in ('byte-scan', 'byte-scan-before')
    long_rotation = expected in ('long-rotation', 'long-rotation-before')
    returns = long_rotation or expected in ('returning', 'returning-before', 'slot-stats',
                                            'slot-fallback', 'slot-fallback-before')
    if expected in ('slot-fallback', 'slot-fallback-before'):
        # Room for the current 256 files and tables, but not a 257th copy.
        regular = PAYLOAD_LIMIT // 2 // bound - 128
    history_loss = expected in ('file-history-loss', 'file-history-loss-before')
    sparse = expected in ('sparse-rotation', 'sparse-rotation-before')
    cold_scan = returns or byte_scan or history_loss or sparse or expected.startswith(('hot-scan', 'mixed-scan'))
    if byte_scan:
        regular = 128 << 10
        bound = PAYLOAD_LIMIT // 2 // regular - 1
        assert bound == 127
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='mounted-replacement-', dir=scratch)) / 'pool', b'x')
    print('fixture:', pool.row, flush=True)
    with ExitStack() as stack:
        stack.callback(pool.close)
        configure('one')
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed')
        count = bound * 2 if cold_scan else bound + 1
        if long_rotation or history_loss:
            count = 1025 if history_loss else 1024
        if sparse:
            count = 2048 + bound
        paths = [pool.mnt / f'entry-{i}' for i in range(count)]
        def contents(i):
            if cold_scan:
                return (i + 1).to_bytes(2, 'little') * (regular // 2)
            return bytes((i % 251 + 1,)) * (short if i == 0 else regular)
        for i, path in enumerate(paths):
            data = contents(i)
            with path.open('xb') as f:
                if not sparse or i % 1024 < bound:
                    assert f.write(data) == len(data)
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()

        def retained(want, overhead=None):
            status = pool.status()
            assert status['mounted_cache_host_admission'] == 'reserved', status
            data = status['mounted_read_cache']
            assert data['limit_bytes'] == PAYLOAD_LIMIT and data['dataset_limit_bytes'] == PAYLOAD_LIMIT // 2, data
            observed = data['retained_bytes'] - want
            assert 0 <= observed <= 32 << 10, (want, data)
            if overhead is not None:
                assert observed == overhead, (want, data)
            return observed

        def check_chances(zero, one, two):
            if expected != 'chances':
                return
            total = zero + one + two
            now = pool.payload_residency(files=bound if total else 0, file_bytes=total)
            observed = (now['zero_chance_bytes'], now['one_chance_bytes'], now['two_chance_bytes'])
            assert observed == (zero, one, two), now

        pool.mount('replacement')
        if history_loss:
            file_history_loss(pool, paths, contents, bound, expected.endswith('-before'))
            return
        if sparse:
            # Keep all 768 readers open. The gaps between runs only
            # allocate inode numbers and never supply payloads.
            indices = [base + i for base in (0, 1024, 2048) for i in range(bound)]
            selected = [paths[i] for i in indices]
            first = selected[0].stat().st_ino
            assert all(p.stat().st_ino == first + i for p, i in zip(selected, indices))
            returning_files(pool, selected, lambda i: contents(indices[i]), bound, expected)
            return
        if returns:
            returning_files(pool, paths, contents, bound, expected)
            return
        if cold_scan:
            hot_scan(pool, paths, contents, bound, expected)
            return
        with ExitStack() as reads:
            def read_file(i):
                f = reads.enter_context(paths[i].open('rb', buffering=0))
                want = contents(i)
                assert f.read(len(want)) == want, i
                return f

            handles = [read_file(i) for i in range(bound)]
            hot = handles[0]
            before = short + (bound - 1) * regular
            table = retained(before)
            check_chances(before, 0, 0)
            if expected == 'protect':
                pool.activity(hits=0, misses=bound, fills=bound, fill_bytes=before,
                              hit_bytes=0, refused_fills=0, evictions=0)
            # Keep the original FUSE handle and its userspace entry, but
            # drop this file's clean Linux page before the reuse read.
            os.posix_fadvise(hot.fileno(), 0, short, os.POSIX_FADV_DONTNEED)
            assert os.pread(hot.fileno(), short, 0) == contents(0)
            check_chances(before - short, short, 0)
            if scan:
                # Give each resident one hit, but the short oldest file two.
                for i, handle in enumerate(handles):
                    want = contents(i)
                    os.posix_fadvise(handle.fileno(), 0, len(want), os.POSIX_FADV_DONTNEED)
                    assert os.pread(handle.fileno(), len(want), 0) == want
                pool.activity(hits=bound + 1, misses=bound, hit_bytes=before + short)
                check_chances(0, before - short, short)
            retained(before, table)
            read_file(bound)
            protected = expected in ('protect', 'frequent', 'chances')
            retained(before if protected else bound * regular, table)
            check_chances(before, 0, 0)
            if scan:
                pool.activity(evictions=1, evicted_bytes=regular if protected else short,
                              fills=bound + 1, refused_fills=0)
                os.posix_fadvise(hot.fileno(), 0, short, os.POSIX_FADV_DONTNEED)
                assert os.pread(hot.fileno(), short, 0) == contents(0)
                pool.activity(hits=bound + 1 + int(protected), misses=bound + 2 - int(protected))
                check_chances(before - short, short, 0)
            if expected == 'protect':
                counters = pool.activity(hits=1, misses=bound + 1, hit_bytes=short,
                                         fills=bound + 1, fill_bytes=before + regular,
                                         evictions=1, evicted_bytes=regular, invalidations=0)
                text = pool.status(text=True)
                assert all(f'{key}={value}' in text.split() for key, value in counters.items()), text
            with paths[0].open('r+b', buffering=0) as writer:
                changed = b'z' * short
                assert writer.write(changed) == short
                os.fsync(writer.fileno())
            os.posix_fadvise(hot.fileno(), 0, short, os.POSIX_FADV_DONTNEED)
            assert os.pread(hot.fileno(), short, 0) == changed
            if expected == 'protect':
                pool.activity(invalidations=1, hits=1, misses=bound + 2, fills=bound + 2)
        pool.export()
        pool.mount('reopen')
        retained(0, 0)
        check_chances(0, 0, 0)
        if expected == 'protect':
            assert not any(pool.activity().values())
        assert paths[0].read_bytes() == changed and paths[bound].read_bytes() == contents(bound)
        pool.export()
        print(f'{expected}: exact FUSE reads, refill at the same cap, write invalidation and reopen', flush=True)


def require_private_runtime():
    def mount_at(path):
        return sp.check_output(['findmnt', '-rnf', '-T', path, '-o', 'TARGET,FSTYPE,PROPAGATION'],
                               text=True, timeout=5).split()

    if (os.geteuid() != 0
            or os.readlink('/proc/self/ns/mnt') == os.readlink('/proc/1/ns/mnt')
            or mount_at(RUNTIME) != ['/run', 'tmpfs', 'private']
            or any(RUNTIME.iterdir())):
        raise ValueError('run as root with a fresh private tmpfs at /run')


def attribute_budget(cli, scratch):
    work = Path(tempfile.mkdtemp(prefix='mounted-attr-', dir=scratch))
    print('fixture:', work, flush=True)
    with ExitStack() as stack:
        a, b = Pool(cli, work / 'admitted', b'a'), Pool(cli, work / 'bypassed', b'b')
        stack.callback(b.close)
        stack.callback(a.close)
        a.seed()
        b.seed()
        policy = configure('one')
        options = ('--coherency', 'nearline', '--options', 'noatime')
        a.mount('reserved', *options)
        b.mount('bypassed', *options)

        def weight(pool, admission):
            status = pool.status()
            assert status['mounted_cache_host_admission'] == admission, status
            data = status['mounted_inode_cache']
            assert data['retained_bytes'] <= data['dataset_limit_bytes'], data
            assert data['limit_bytes'] == (INODE_LIMIT if admission == 'reserved' else 0), data
            return data['retained_bytes']

        def create(pool, prefix, count):
            with ExitStack() as dirs:
                for i in range(count):
                    path = pool.mnt / f'{prefix}-{i}'
                    path.mkdir(mode=0o700)
                    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
                    dirs.callback(os.close, fd)
                    assert stat.S_IMODE(os.fstat(fd).st_mode) == 0o700

        assert_locked(policy / 'slot-0', True)
        with ExitStack() as reads:
            b.read(reads, 'bypassed')
        create(b, 'neighbor', 24)
        assert weight(b, 'bypassed') == 0
        create(a, 'burst', 24)
        filled = weight(a, 'reserved')
        # A fill after the profile's five-second TTL prunes the burst.
        time.sleep(5.1)
        create(a, 'after-expiry', 1)
        pruned = weight(a, 'reserved')
        assert weight(b, 'bypassed') == 0
        print(json.dumps(dict(attr_filled=filled, attr_pruned=pruned)), flush=True)

        a.export()
        assert_locked(policy / 'slot-0', False)
        b.export()
        for pool, name in [(a, 'burst-0'), (b, 'neighbor-0')]:
            pool.mount('reopen', '--read-only')
            assert stat.S_IMODE((pool.mnt / name).stat().st_mode) == 0o700
            with ExitStack() as reads:
                pool.read(reads, 'reserved')
            pool.export()
        assert pruned < filled, ('expired attributes did not release their inode weight', filled, pruned)


def name_budget(cli, scratch):
    work = Path(tempfile.mkdtemp(prefix='mounted-names-', dir=scratch))
    print('fixture:', work, flush=True)
    # Both names resolve to the already-read payload inode. The long name
    # distinguishes a charged name from a second ARC entry for that inode.
    alias = 'alias-' + 'x' * 180
    absent = 'absent-' + 'y' * 180
    with ExitStack() as stack:
        a, b = Pool(cli, work / 'admitted', b'a'), Pool(cli, work / 'bypassed', b'b')
        for pool in (a, b):
            stack.callback(pool.close)
            pool.seed()
            pool.mount('seed-alias')
            os.link(pool.file, pool.mnt / alias)
            pool.export()
        policy = configure('one')
        options = ('--coherency', 'nearline', '--options', 'noatime')
        a.mount('reserved', *options)
        b.mount('bypassed', *options)

        def weight(pool, admission):
            status = pool.status()
            assert status['mounted_cache_host_admission'] == admission, status
            data = status['mounted_inode_cache']
            assert data['retained_bytes'] <= data['dataset_limit_bytes'], data
            return data['retained_bytes']

        with ExitStack() as warm:
            ino = os.fstat(a.read(warm, 'reserved').fileno()).st_ino
            b.read(warm, 'bypassed')
        # A child process closing an inherited read descriptor emits FUSE
        # FLUSH, which invalidates name replies for its inode. Measure with
        # only an O_PATH reference; open data descriptors for the rename.
        with ExitStack() as reads:
            before = weight(a, 'reserved')
            alias_fd = os.open(a.mnt / alias, os.O_PATH)
            reads.callback(os.close, alias_fd)
            assert os.fstat(alias_fd).st_ino == ino
            positive = weight(a, 'reserved')
            assert not (a.mnt / absent).exists()
            both = weight(a, 'reserved')
            assert (b.mnt / alias).stat().st_ino == b.file.stat().st_ino
            assert not (b.mnt / absent).exists()
            assert weight(b, 'bypassed') == 0

            # Rename over the negative name while keeping the original
            # payload descriptor. Neither optional reply owns that handle.
            first = reads.enter_context(a.file.open('rb', buffering=0))
            neighbor = reads.enter_context(b.file.open('rb', buffering=0))
            os.rename(a.mnt / alias, a.mnt / absent)
            assert not (a.mnt / alias).exists()
            assert (a.mnt / absent).stat().st_ino == ino
            assert os.pread(first.fileno(), len(a.payload), 0) == a.payload
            assert os.pread(neighbor.fileno(), len(b.payload), 0) == b.payload

        a.export()
        assert_locked(policy / 'slot-0', False)
        b.export()
        for pool, name in [(a, absent), (b, alias)]:
            pool.mount('reopen', '--read-only')
            assert (pool.mnt / name).read_bytes() == pool.payload
            pool.export()
        print(json.dumps(dict(before=before, positive=positive, both=both)), flush=True)
        assert positive >= before + 2 * len(alias) and both >= positive + len(absent), (
            'name replies did not charge their retained inode weight', before, positive, both)


def strict_negative_names(cli, scratch):
    work = Path(tempfile.mkdtemp(prefix='mounted-strict-negative-', dir=scratch))
    missing = [f'missing-{i:02}-' + 'x' * 180 for i in range(24)]
    new = missing[-1]
    with ExitStack() as stack:
        pool = Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        policy = configure('one')

        def weight():
            status = pool.status()
            assert status['mounted_cache_host_admission'] == 'reserved', status
            data = status['mounted_inode_cache']
            assert data['retained_bytes'] <= data['dataset_limit_bytes'], data
            return data['retained_bytes']

        for profile in ('strict', 'writeback'):
            pool.mount(profile, '--coherency', profile, '--options', 'noatime')
            assert pool.file.stat().st_size == len(pool.payload)
            before = weight()
            for name in missing:
                assert not (pool.mnt / name).exists()
                assert not (pool.mnt / name).exists()
            after = weight()
            assert_locked(policy / 'slot-0', True)
            print(json.dumps(dict(profile=profile, before=before, after=after)), flush=True)
            if profile == 'strict':
                assert after == before, ('strict daemon retained negative names', before, after)
                os.rename(pool.file, pool.mnt / new)
                assert (pool.mnt / new).read_bytes() == pool.payload
                assert not pool.file.exists()
                os.rename(pool.mnt / new, pool.file)
            else:
                assert after >= before + len(missing[-1]), ('writeback did not charge a miss', before, after)
            pool.export()
            assert_locked(policy / 'slot-0', False)
        pool.mount('reopen', '--read-only')
        assert pool.file.read_bytes() == pool.payload and not (pool.mnt / new).exists()
        pool.export()


def expired_name_budget(cli, scratch):
    work = Path(tempfile.mkdtemp(prefix='mounted-expired-names-', dir=scratch))
    names = [f'old-{i:02}-' + 'x' * 180 for i in range(32)]
    new = 'fresh'
    with ExitStack() as stack:
        a, b = Pool(cli, work / 'admitted', b'a'), Pool(cli, work / 'neighbor', b'b')
        for pool in (a, b):
            stack.callback(pool.close)
            pool.seed()
        a.mount('seed-aliases')
        for name in [*names, new]:
            os.link(a.file, a.mnt / name)
        a.export()
        policy = configure('one')
        options = ('--coherency', 'nearline', '--options', 'noatime')
        a.mount('reserved', *options)
        b.mount('bypassed', *options)

        def weight(pool, admission):
            status = pool.status()
            assert status['mounted_cache_host_admission'] == admission, status
            data = status['mounted_inode_cache']
            assert data['retained_bytes'] <= data['dataset_limit_bytes'], data
            return data['retained_bytes']

        with ExitStack() as reads:
            def open_name(path):
                fd = os.open(path, os.O_PATH)
                reads.callback(os.close, fd)
                return os.fstat(fd).st_ino

            inode = open_name(a.file)
            assert all(open_name(a.mnt / name) == inode for name in names)
            filled = weight(a, 'reserved')
            # Do not revisit an old name or drop the open lookup references.
            # Stay within the five-second attribute TTL; only the 250 ms
            # positive cache TTL should have elapsed.
            time.sleep(0.35)
            assert open_name(a.mnt / new) == inode
            after = weight(a, 'reserved')
            assert_locked(policy / 'slot-0', True)
            b.read(reads, 'bypassed')
            assert weight(b, 'bypassed') == 0
            assert (a.mnt / new).read_bytes() == a.payload
        a.export()
        assert_locked(policy / 'slot-0', False)
        b.export()
        for pool, path in [(a, new), (b, b.file.name)]:
            pool.mount('reopen', '--read-only')
            assert (pool.mnt / path).read_bytes() == pool.payload
            pool.export()
    print(json.dumps(dict(name_filled=filled, after_unrelated_fill=after)), flush=True)
    assert filled - after > 4096, ('expired positive names still charged after an unrelated fill', filled, after)


def rollback_observation_limit(cli, scratch, mode):
    work = Path(tempfile.mkdtemp(prefix='mounted-rollback-observations-', dir=scratch))
    with ExitStack() as stack:
        pool = Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        policy = configure('one')
        pool.mount('observations', '--coherency', 'strict', '--options', 'noatime')
        target = f'{pool.name}@before'
        pool.ctl('snapshot', 'create', target)
        later = pool.mnt / 'after-snapshot'
        with later.open('xb') as f:
            f.write(b'live bytes')
            f.flush()
            os.fsync(f.fileno())
        for i in range(8 if mode == 'below-limit' else 4200):
            assert not (pool.mnt / f'absent-{i:04}-{"x" * 180}').exists()
        assert_locked(policy / 'slot-0', True)
        for _ in range(2 if mode == 'bounded' else 1):
            p = sp.run([cli, 'snapshot', 'rollback', target], env=pool.env,
                       text=True, capture_output=True, timeout=60)
            print(f'live rollback exit={p.returncode}: {p.stdout.strip()} {p.stderr.strip()}', flush=True)
            if mode != 'bounded':
                assert p.returncode == 0 and not later.exists(), (p.stdout, p.stderr)
            else:
                assert p.returncode != 0 and 'mounted kernel invalidation history is incomplete' in p.stderr, (
                    p.stdout, p.stderr)
                assert later.read_bytes() == b'live bytes'
            assert pool.file.read_bytes() == pool.payload
        if mode == 'bounded':
            with later.open('ab') as f:
                f.write(b' still writable')
                f.flush()
                os.fsync(f.fileno())
            assert later.read_bytes() == b'live bytes still writable'
        pool.export()
        assert_locked(policy / 'slot-0', False)
        if mode == 'bounded':
            pool.ctl('snapshot', 'rollback', target, '--devices', pool.member)
        pool.mount('reopen', '--read-only')
        assert pool.file.read_bytes() == pool.payload and not later.exists()
        pool.export()
        print(f'PASS: exact reopen after {"offline" if mode == "bounded" else "live"} rollback', flush=True)


def retained_datasets(pool, category, limit):
    status = pool.status()
    assert status['mounted_cache_host_admission'] == 'reserved', status
    data = status[category]
    assert data['limit_bytes'] == limit and data['dataset_limit_bytes'] == limit // 2, data
    rows = {row['dataset_id']: row['retained_bytes'] for row in data['datasets']}
    assert len(rows) == len(data['datasets']) and data['retained_bytes'] == sum(rows.values()), data
    assert all(0 < used <= limit // 2 for used in rows.values()), data
    return rows


def sibling_budget(cli, scratch):
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='mounted-siblings-', dir=scratch)) / 'pool', b's')
    print('fixture:', pool.row, flush=True)
    target = pool.name + '/quiet'
    quiet = pool.mnt / 'quiet'
    quiet_data = b'q' * (64 << 10)
    # Reach the byte limit before the daemon's 256-entry limit.
    size = 96 << 10
    limit = PAYLOAD_LIMIT // 2
    count = limit // size
    # This file needs an eviction. Its different size distinguishes a
    # successful replacement from a read that bypassed retention.
    final_size = 80 << 10
    assert 0 < limit - count * size < final_size < size
    after_replace = (count - 1) * size + final_size
    paths = [pool.mnt / f'noisy-{i}' for i in range(count + 1)]

    def contents(i):
        return bytes((i + 1,)) * (final_size if i == count else size)

    def retained(expected):
        rows = retained_datasets(pool, 'mounted_read_cache', PAYLOAD_LIMIT)
        assert rows.keys() == expected.keys(), (expected, rows)
        assert all(want <= rows[key] <= want + (32 << 10) for key, want in expected.items()), (expected, rows)
        return rows

    def active_mounts():
        cache = pool.status()['mounted_read_cache']
        text = pool.status(text=True).splitlines()
        rows = {}
        totals = dict.fromkeys(cache['residency'], 0)
        for row in cache['datasets']:
            key = row['dataset_id']
            stats = row['mount_activity']
            assert stats.keys() == cache['activity'].keys(), row
            prefix = f"{key}: {row['retained_bytes']} bytes, active mounts: "
            [index] = [i for i, line in enumerate(text) if line.strip().startswith(prefix)]
            line = text[index].strip()
            assert set(line[len(prefix):].split()) == {f'{k}={v}' for k, v in stats.items()}, line
            now = row['mount_residency']
            assert now.keys() == totals.keys(), row
            line = text[index + 1].strip()
            assert line.startswith('mounted payload: '), line
            assert set(line.split(': ', 1)[1].split()) == {f'{k}={v}' for k, v in now.items()}, line
            payload = after_replace if key == ROOT else len(quiet_data)
            assert now['whole_file_bytes'] == payload and now['window_bytes'] == 0, row
            assert now['whole_files'] == (count if key == ROOT else 1), row
            assert payload + now['table_bytes'] == row['retained_bytes'], row
            assert now['one_chance_bytes'] == (payload if stats['hits'] else 0), row
            assert now['zero_chance_bytes'] == (0 if stats['hits'] else payload), row
            for field, value in now.items():
                totals[field] += value
            rows[key] = stats
        assert totals == cache['residency'], (totals, cache['residency'])
        return rows

    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        policy = configure('one')
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        created = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
        # Create renders the catalog UUID; the governor renders its raw bytes.
        dataset = UUID(created['id']).hex
        assert dataset != ROOT and created['mountpoint'] == str(quiet) and mounted(quiet), created
        with (quiet / 'keep').open('xb') as f:
            assert f.write(quiet_data) == len(quiet_data)
            f.flush()
            os.fsync(f.fileno())
        for i, path in enumerate(paths):
            data = contents(i)
            assert path.write_bytes(data) == len(data)
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()

        pool.mount('pressure', '--options', 'noatime')
        # Import restores the child at its recorded mountpoint.
        assert mounted(quiet)
        retained({})
        with ExitStack() as noisy:
            with (quiet / 'keep').open('rb', buffering=0) as hot:
                assert hot.read(len(quiet_data)) == quiet_data
                quiet_charge = retained({dataset: len(quiet_data)})[dataset]
                for i, path in enumerate(paths):
                    fd = noisy.enter_context(path.open('rb', buffering=0))
                    data = contents(i)
                    assert fd.read(len(data)) == data, i
                    if i in (0, count - 1):
                        assert retained({ROOT: (i + 1) * size, dataset: len(quiet_data)})[dataset] == quiet_charge
                before = retained({ROOT: after_replace, dataset: len(quiet_data)})
                assert before[dataset] == quiet_charge
                active = active_mounts()
                busy = active[ROOT]
                assert busy['fills'] == count + 1 and busy['evictions'] == 1, busy
                assert busy['hits'] == 0 and busy['misses'] == count + 1, busy
                child = active[dataset]
                assert (child['hits'], child['misses'], child['fills']) == (0, 1, 1), child
                os.posix_fadvise(hot.fileno(), 0, len(quiet_data), os.POSIX_FADV_DONTNEED)
                assert os.pread(hot.fileno(), len(quiet_data), 0) == quiet_data
                assert retained({ROOT: after_replace, dataset: len(quiet_data)}) == before
                pool.activity(hits=1, hit_bytes=len(quiet_data), fills=count + 2,
                              evictions=1, evicted_bytes=size)
                both = pool.payload_residency(count + 1, after_replace + len(quiet_data))
                active = active_mounts()
                assert active[ROOT] == busy
                first = active[dataset]
                assert first['hits'] == 1 and first['hit_bytes'] == len(quiet_data), first
                assert first['hit_probe_ns'] > 0 and first['miss_probe_ns'] == child['miss_probe_ns']
                assert both['one_chance_bytes'] == len(quiet_data), both

            pool.ctl('fs', 'umount', target)
            assert not mounted(quiet) and mounted(pool.mnt)
            assert_locked(policy / 'slot-0', True)
            assert retained({ROOT: after_replace}) == {ROOT: before[ROOT]}
            pool.activity(hits=1, hit_bytes=len(quiet_data), fills=count + 2)
            assert active_mounts() == {ROOT: busy}
            root = pool.payload_residency(count, after_replace)
            assert root['table_bytes'] < both['table_bytes'], (both, root)
            print('payload before and after detach:', json.dumps([both, root]))
            pool.ctl('fs', 'mount', target, quiet, '--read-only')
            assert mounted(quiet)
            assert retained({ROOT: after_replace}) == {ROOT: before[ROOT]}
            with (quiet / 'keep').open('rb', buffering=0) as reopened:
                assert reopened.read(len(quiet_data)) == quiet_data
                pool.activity(hits=1, hit_bytes=len(quiet_data), fills=count + 3,
                              evictions=1, evicted_bytes=size)
                cold = pool.payload_residency(count + 1, after_replace + len(quiet_data))
                # The new entry has no second chance until a cache hit.
                assert cold == dict(both, one_chance_bytes=0,
                                    zero_chance_bytes=both['zero_chance_bytes'] + len(quiet_data)), (both, cold)
                assert retained({ROOT: after_replace, dataset: len(quiet_data)}) == before
                active = active_mounts()
                assert active[ROOT] == busy
                fresh = active[dataset]
                assert (fresh['hits'], fresh['misses'], fresh['fills']) == (0, 1, 1), fresh
                assert fresh['hit_probe_ns'] == 0 and fresh['miss_probe_ns'] > 0, fresh
                os.posix_fadvise(reopened.fileno(), 0, len(quiet_data), os.POSIX_FADV_DONTNEED)
                assert os.pread(reopened.fileno(), len(quiet_data), 0) == quiet_data
                pool.activity(hits=2, hit_bytes=2 * len(quiet_data), fills=count + 3,
                              evictions=1, evicted_bytes=size)
                warm = pool.payload_residency(count + 1, after_replace + len(quiet_data))
                assert warm == both and retained({ROOT: after_replace, dataset: len(quiet_data)}) == before, (both, warm)
                active = active_mounts()
                assert active[ROOT] == busy and active[dataset]['hits'] == 1, active
                print('active child hits before detach, on refill and after hit:',
                      first['hits'], fresh['hits'], active[dataset]['hits'])
                print('new child entry before and after hit:', json.dumps([cold, warm]), flush=True)
        pool.export()
        assert_locked(policy / 'slot-0', False)
    print(f'{count + 1} exact reads: noisy payload {count * size} -> {after_replace} bytes; '
          f'sibling kept {len(quiet_data)} bytes and released them on unmount', flush=True)


def table_charge(cli, scratch, control):
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='table-charge-', dir=scratch)) / 'pool', b't')
    size = 4 << 10
    paths = [pool.mnt / f'table-{i}' for i in range(32)]
    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        configure('one')
        pool.seed()
        pool.mount('fill-files')
        for i, path in enumerate(paths):
            assert path.write_bytes(bytes((i + 1,)) * size) == size
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()
        pool.mount('charge', '--options', 'noatime')
        def charged():
            rows = retained_datasets(pool, 'mounted_read_cache', PAYLOAD_LIMIT)
            assert not rows or rows.keys() == {ROOT}, rows
            return rows.get(ROOT, 0)
        def opened(i, reads):
            fd = reads.enter_context(paths[i].open('rb', buffering=0))
            assert fd.read(size) == bytes((i + 1,)) * size, i
        assert charged() == 0
        with ExitStack() as first, ExitStack() as rest:
            opened(0, first)
            start = charged()
            for i in range(1, len(paths)):
                opened(i, rest)
            peak = charged()
            assert (start == size and peak == len(paths) * size) if control else (
                0 < start - size < peak - len(paths) * size), (start, peak)
            rest.close()
            # This ordinary root carrier may keep clean copies after close.
            # Withdraw the cached generations through real mounted writes.
            for i, path in enumerate(paths[1:], 1):
                assert path.write_bytes(bytes((i + 33,)) * size) == size
            after_trim = charged()
            assert after_trim == size + peak - len(paths) * size, after_trim
            first.close()
        assert paths[0].write_bytes(b'z' * size) == size
        assert charged() == 0
        with ExitStack() as refill:
            reopened = refill.enter_context(paths[0].open('rb', buffering=0))
            assert reopened.read(size) == b'z' * size
            assert charged() == start
        print(json.dumps(dict(first=start, full=peak, after_trim=after_trim,
                              table_bytes=peak - len(paths) * size, drained=0)), flush=True)
        pool.export()
        pool.mount('reopen', '--read-only')
        assert paths[-1].read_bytes() == bytes((len(paths) + 32,)) * size
        pool.export()


def pool_payload_budget(cli, scratch, refill=False, window=None, rotation=None):
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='mounted-payload-cap-', dir=scratch)) / 'pool', b'c')
    print('fixture:', pool.row, flush=True)
    full, waiting = pool.mnt / 'full', pool.mnt / 'waiting'
    full_target, waiting_target = pool.name + '/full', pool.name + '/waiting'
    offsets_control = window == 'offsets-control'
    offsets = window in ('offsets-control', 'offsets')
    window_rotation = offsets or window in ('rotate-before', 'rotate')
    if window_rotation:
        rotation = 'control' if offsets_control or window == 'rotate-before' else 'rotate'
    history = window_rotation or rotation == 'history' or window in ('history', 'alternate-before')
    if rotation == 'history':
        rotation = 'child'
    if window == 'history':
        window = 'alternate'
    # Keep the original root rotation separate from the attached child.
    child_before = rotation == 'child-before'
    mixed = rotation in ('mixed', 'mixed-control', 'child', 'child-before')
    root_reader = window or rotation in ('mixed', 'mixed-control')
    bulk, reader = (waiting, pool.mnt) if root_reader else (pool.mnt, waiting)
    alternating = window in ('alternate', 'alternate-control', 'alternate-before')
    size, request = 96 << 10, (80 if alternating else 64) << 10
    if rotation:
        # Leave space for the requester's table growth, but not another
        # file from the combined surplus of the eight 96 KiB donors.
        request = 92 << 10
    small = 4 << 10
    resident = 256 * small if refill else 0
    limit = PAYLOAD_LIMIT // 2
    headroom = 24 << 10  # Leave room for each full dataset's retained tables.
    waiting_data = b'w' * request
    neighbors = []
    if rotation:
        for i in range(1, 8):
            length = request + (i * 512 if mixed else 0)
            data = bytes([i]) * length
            if window_rotation:
                data = bytes([i + 8]) * request + data + bytes([i + 16]) * request
            neighbors.append((reader / f'neighbor-{i}', data))
    if window:
        waiting_data += b'x' * request + b'y' * request

    if alternating:
        other_data = b'p' * request + b'q' * request + b'r' * request

    def batch(directory, seed):
        weight = limit - headroom - (resident if directory == full else 0)
        for i in range((weight + size - 1) // size):
            length = min(size, weight - i * size)
            yield directory / f'entry-{i}', bytes(((seed + i) % 256,)) * length

    def working_set():
        for i in range(resident // small):
            yield waiting / f'small-{i}', bytes(((17 + i) % 256,)) * small

    def retained(expected):
        rows = retained_datasets(pool, 'mounted_read_cache', PAYLOAD_LIMIT)
        assert rows.keys() == expected.keys(), (expected, rows)
        assert all(want <= rows[key] <= want + (32 << 10) for key, want in expected.items()), (expected, rows)
        return rows

    def check_history(files, windows, groups, *, charged, mounts=3, lost=0):
        cache = pool.status()['mounted_read_cache']
        lines = [line.strip() for line in pool.status(text=True).splitlines()]
        expected = dict(refused_files=files, refused_windows=windows, refusal_groups=groups)

        def check(sample, line, capacity):
            for key, value in dict(expected, refusal_capacity=capacity).items():
                assert sample[key] == value and f'{key}={value}' in line.split(), (sample, line, expected)

        [total] = [line for line in lines if line.startswith('read history:')]
        check(cache['history'], total, mounts * 4)
        pending = cache['uncharged_history']
        uncharged = [line for line in lines if line.startswith('uncharged history ')]
        current = [row for row in cache['datasets'] if row['dataset_id'] == waiting_id]
        if charged:
            assert pending == uncharged == [], (pending, uncharged)
            [row] = current
            [index] = [i for i, line in enumerate(lines) if line.startswith(f'{waiting_id}: ')
                       and 'active mounts:' in line]
            line = lines[index + 2]
            assert line.startswith('mounted history:'), line
        else:
            assert not current, current
            [row] = pending
            [line] = uncharged
            assert row['dataset_id'] == waiting_id and line.startswith(f'uncharged history {waiting_id}: '), row
            assert 'retained_bytes' not in row, row
        check(row['mount_history'], line, 4)
        if offsets or window == 'rotate':
            key = 'refusal_history_losses'
            [total] = [line for line in lines if line.startswith('activity since import:')]
            if charged:
                activity = lines[index]
            else:
                [activity] = [line for line in lines if line.startswith(f'uncharged activity {waiting_id}: ')]
            for counters, line in ((cache['activity'], total), (row['mount_activity'], activity)):
                assert counters[key] == lost and f'{key}={lost}' in line.split(), (lost, counters, line)
            for donor in cache['datasets']:
                if donor['dataset_id'] != waiting_id:
                    assert donor['mount_activity'][key] == 0, donor
            print('Pool and requester refusal losses:', lost, flush=True)
        print('Refusal history:', expected, 'charged:', charged, flush=True)

    def check_credit(recipient, want):
        cache = pool.status()['mounted_read_cache']
        text = pool.status(text=True).splitlines()

        def check(stats, label, expected):
            [line] = [line for line in text if label in line]
            for key, value in expected.items():
                assert stats[key] == value, (key, stats, expected)
                assert f'{key}={value}' in line.split(), line

        check(cache['activity'], 'activity since import:', want)
        assert any(row['dataset_id'] == recipient for row in cache['datasets']), cache
        for row in cache['datasets']:
            dataset = row['dataset_id']
            label = f"{dataset}: {row['retained_bytes']} bytes, active mounts: "
            check(row['mount_activity'], label, want if dataset == recipient else pressure_counts())

    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        policy = configure('one')
        with pool.member.open('xb') as f:
            f.truncate(512 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount',
                 '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        ids = []
        for target, path in ((full_target, full), (waiting_target, waiting)):
            created = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
            assert created['mountpoint'] == str(path) and mounted(path), created
            ids.append(UUID(created['id']).hex)
        full_id, child_id = ids
        assert len({ROOT, full_id, child_id}) == 3
        bulk_id, waiting_id = (child_id, ROOT) if root_reader else (ROOT, child_id)
        for directory, seed in ((bulk, 1), (full, 75)):
            for path, data in batch(directory, seed):
                assert path.write_bytes(data) == len(data)
        for path, data in working_set():
            assert path.write_bytes(data) == len(data)
        assert (reader / 'keep').write_bytes(waiting_data) == len(waiting_data)
        for path, data in neighbors:
            assert path.write_bytes(data) == len(data)
        if alternating:
            assert (reader / 'other').write_bytes(other_data) == len(other_data)
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()

        pool.mount('pressure', '--options', 'noatime')
        assert mounted(full) and mounted(waiting)
        retained({})
        # Keep every descriptor open to isolate admission from release.
        with ExitStack() as full_reads, ExitStack() as other_reads:
            charges = {}
            for directory, seed, dataset, reads in ((bulk, 1, bulk_id, other_reads),
                                                     (full, 75, full_id, full_reads)):
                for path, data in batch(directory, seed):
                    fd = reads.enter_context(path.open('rb', buffering=0))
                    assert fd.read(len(data)) == data, path
                charges[dataset] = limit - headroom - (resident if dataset == full_id else 0)
                retained(charges)

            if refill:
                for path, data in working_set():
                    fd = other_reads.enter_context(path.open('rb', buffering=0))
                    assert fd.read(len(data)) == data, path
                charges[waiting_id] = resident
                retained(charges)

            before = retained(charges)
            assert PAYLOAD_LIMIT - sum(before.values()) < request - (small if refill else 0), before
            pending = other_reads.enter_context((reader / 'keep').open('rb', buffering=0))
            def probe(start=0, length=request):
                os.posix_fadvise(pending.fileno(), start, length, os.POSIX_FADV_DONTNEED)
                assert os.pread(pending.fileno(), length, start) == waiting_data[start:start+length]

            pool.activity(hits=0, refused_fills=0, sibling_evictions=0)
            initial_hits = 0
            copies = 2 if alternating else 1
            pending_windows = lost = 0
            if rotation:
                files = [(pending, waiting_data)]
                for path, data in neighbors:
                    files.append((other_reads.enter_context(path.open('rb', buffering=0)), data))
                copies = len(files)
                inos = [os.fstat(f.fileno()).st_ino for f, _ in files]
                assert inos == list(range(inos[0], inos[0] + copies)), inos
                if mixed:
                    assert inos[0] // 15 == inos[-1] // 15, inos
                control = rotation in ('control', 'mixed-control')
                # Before the child used the daemon's EOF check, only the
                # page-aligned file hit. The others refilled on every pass.
                warm_hits = 1 if child_before else copies

                probes = []
                for i, (f, data) in enumerate(files):
                    offset = 0
                    if window_rotation:
                        os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                        offset = request + (i * 4096 if offsets else 0)
                        data = data[offset:offset+request]
                    probes.append((f, offset, data))

                def rotate():
                    for f, offset, data in probes:
                        os.posix_fadvise(f.fileno(), offset, len(data), os.POSIX_FADV_DONTNEED)
                        assert os.pread(f.fileno(), len(data), offset) == data

                if window_rotation:
                    rotate()  # A first partial read records demand without requesting space.
                    pool.activity(hits=0, window_fills=0, refused_fills=0, sibling_evictions=0)
                    assert retained(charges) == before
                rotate()
                pool.activity(hits=0, refused_fills=copies, **pressure_counts(deferred=copies))
                assert retained(charges) == before
                if window_rotation:
                    block = 11 if offsets else 32
                    groups = len({ino // block for ino in inos})
                    check_history(0, 4 if control else copies, 4 if control else groups,
                                  charged=False, lost=copies - 4 if offsets_control else 0)
                elif history:
                    check_history(copies, 0, 1, charged=False)
                # The control forgets files before they repeat. The reset
                # policy forgets the other seven after the first grant.
                elapsed = 0
                for turn in range(1, copies + 1):
                    begin = time.perf_counter_ns()
                    rotate()
                    elapsed += time.perf_counter_ns() - begin
                    if rotation == 'rotate' or (mixed and not control):
                        grants = copies
                        initial_hits = (turn - 1) * warm_hits
                        refused = copies
                    else:
                        grants = 0 if control else turn
                        initial_hits = grants * (grants - 1) // 2
                        refused = (turn + 1) * copies - grants - initial_hits
                    pool.activity(hits=initial_hits, refused_fills=refused, pressure_deferrals=refused,
                                  pressure_retry_failures=0, sibling_grants=grants, sibling_evictions=grants)
                print('After first pass: hits, reads, ns:', initial_hits, copies * copies, elapsed, flush=True)
                begin = time.perf_counter_ns()
                for _ in range(16):
                    rotate()
                elapsed = time.perf_counter_ns() - begin
                activity = pool.activity()
                print('Rotation: warm hits, reads, ns:', activity['hits'] - initial_hits, 16 * copies, elapsed, flush=True)
                if control:
                    refused += 16 * copies
                    pool.activity(hits=0, refused_fills=refused, sibling_evictions=0, **pressure_counts(deferred=refused))
                    assert retained(charges) == before
                    if window_rotation:
                        pool.activity(window_refused_fills=refused, window_fills=0, window_hits=0)
                        lost = refused - 4 if offsets_control else 0
                        check_history(0, 4, 4, charged=False, lost=lost)
                        print(f'control: {refused} window refusals and no grants', flush=True)
                    if not offsets_control:
                        return
                    # Repeat the newest refusal alone. Its grant moves the
                    # dataset to the charged list without losing other hints.
                    probes = probes[-1:]
                    copies, pending_windows = 1, 3
                    rotate()
                else:
                    initial_hits += 16 * warm_hits
            elif alternating:
                second = other_reads.enter_context((reader / 'other').open('rb', buffering=0))
                for f in (pending, second):
                    os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)

                def read_second():
                    os.posix_fadvise(second.fileno(), request, request, os.POSIX_FADV_DONTNEED)
                    assert os.pread(second.fileno(), request, request) == other_data[request:2*request]

                def both():
                    probe(request)
                    read_second()

                both()  # First partial misses never request a fill.
                if history:
                    check_history(0, 0, 0, charged=False)
                both()  # Neither file can use the other's refusal.
                pool.activity(hits=0, window_refused_fills=2, sibling_evictions=0)
                assert retained(charges) == before
                if window == 'alternate-control':
                    for _ in range(18):
                        both()
                    pool.activity(hits=0, window_refused_fills=38, sibling_evictions=0)
                    assert retained(charges) == before
                    print('control: 36 further alternating refusals, no displacement', flush=True)
                    return
                reset = window == 'alternate-before'
                if history:
                    groups = {os.fstat(f.fileno()).st_ino // 32 for f in (pending, second)}
                    check_history(0, 2, 2 if reset else len(groups), charged=False)
                probe(request)
                pool.activity(hits=0, window_refused_fills=2, window_fills=1, sibling_evictions=1)
                if history:
                    remaining = 0 if reset else 1
                    check_history(0, remaining, remaining, charged=True)
                read_second()
                refused = 3 if reset else 2
                grants = 1 if reset else 2
                pool.activity(hits=0, window_refused_fills=refused, window_fills=grants,
                              pressure_deferrals=refused, pressure_retry_failures=0,
                              sibling_grants=grants, sibling_evictions=grants)
                if history:
                    remaining = 1 if reset else 0
                    check_history(0, remaining, remaining, charged=True)
                both()  # Both must hit unless the first grant forgot the second refusal.
                initial_hits = 1 if reset else 2
            elif window:
                os.posix_fadvise(pending.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                # A 96 KiB victim is too large for 32 KiB of growth.
                for _ in range(3):
                    probe(0, request // 2)
                pool.activity(hits=0, refused_fills=2, sibling_evictions=0)
                assert retained(charges) == before
                if window != 'control':
                    pool.activity(**pressure_counts(deferred=1, failed=1))
                # The same page with a different length must qualify again.
                # So must a new page at the same length and generation.
                for index, start in enumerate((0, request), 3):
                    probe(start)
                    probe(start)
                    pool.activity(hits=0, refused_fills=index, sibling_evictions=0)
                    assert retained(charges) == before
                refused = 4
            else:
                assert pending.read(request) == waiting_data
                assert retained(charges) == before
                pool.activity(hits=0, refused_fills=1, sibling_evictions=0, scan_bypasses=0)
                pool.activity(**pressure_counts(deferred=1))
                refused = 1

            def reread():
                probe(request if window else 0)

            if not alternating and not rotation:
                reread()
            if window == 'control':
                for _ in range(16):
                    reread()
                pool.activity(hits=0, refused_fills=refused + 17, sibling_evictions=0)
                assert retained(charges) == before
                print('control: 17 further refusals, no displacement', flush=True)
                return
            # The donor retains its tables; the receiver may also replace
            # one 4 KiB entry at the entry-count limit.
            after = retained_datasets(pool, 'mounted_read_cache', PAYLOAD_LIMIT)
            losses = [before[key] - after[key] for key in (bulk_id, full_id)]
            assert all(loss >= 0 and loss % size == 0 for loss in losses), (before, after)
            assert sum(losses) == copies * size, (before, after)
            pass_bytes = sum(len(data) for _, _, data in probes) if rotation else copies * request
            retained_waiting = pass_bytes + (resident - small if refill else 0)
            assert retained_waiting <= after[waiting_id] <= retained_waiting + (32 << 10)
            filled = pool.activity(hits=initial_hits, refused_fills=refused, sibling_evictions=copies,
                                   evictions=copies + int(refill),
                                   evicted_bytes=copies * size + (small if refill else 0))
            credit = after[waiting_id] - before.get(waiting_id, 0)
            failed = int(window == 'funded')
            want = pressure_counts(refused - failed, failed, copies, credit)
            check_credit(waiting_id, want)
            if history:
                check_history(0, pending_windows, pending_windows, charged=True, lost=lost)
            print('Requester pressure:', want, flush=True)
            repeat = rotate if rotation else both if alternating else reread
            rounds = 0 if rotation else 16 if window else 1
            for _ in range(rounds):
                repeat()
            hits = rounds * copies + initial_hits
            hit_bytes = (hits // copies) * pass_bytes if mixed and not child_before else hits * request
            pool.activity(hits=hits, hit_bytes=hit_bytes, fills=filled['fills'],
                          misses=filled['misses'], sibling_evictions=copies)
            assert retained_datasets(pool, 'mounted_read_cache', PAYLOAD_LIMIT) == after
            full_reads.close()
            pool.ctl('fs', 'umount', full_target)
            assert not mounted(full) and mounted(pool.mnt) and mounted(waiting)
            assert_locked(policy / 'slot-0', True)
            assert retained_datasets(pool, 'mounted_read_cache', PAYLOAD_LIMIT) == {
                k: v for k, v in after.items() if k != full_id}
            repeat()
            hits += 1 if child_before else copies
            hit_bytes += request if child_before else pass_bytes
            pool.activity(hits=hits, hit_bytes=hit_bytes, sibling_evictions=copies)
            check_credit(waiting_id, want)
            if history:
                check_history(0, pending_windows, pending_windows, charged=True, mounts=2, lost=lost)
            if window:
                pool.activity(window_hits=hits, window_hit_bytes=hits * request,
                              window_fills=copies, window_fill_bytes=copies * request,
                              window_refused_fills=refused)
        if rotation == 'child':
            # Reopen the last file cold in Linux, then extend it beyond the
            # next page. Reading that page must return the hole, not old EOF.
            path, data = neighbors[-1]
            with path.open('rb', buffering=0) as reopened:
                def read_cold():
                    os.posix_fadvise(reopened.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
                    return os.pread(reopened.fileno(), size, 0)

                assert read_cold() == data
                pool.activity(hits=hits + 1, hit_bytes=hit_bytes + len(data))
                with path.open('r+b', buffering=0) as writer:
                    assert os.pwrite(writer.fileno(), b'tail', size + 8192) == 4
                    os.fsync(writer.fileno())
                extended = data.ljust(size + 8192, b'\0') + b'tail'
                assert read_cold() == extended[:size]
                assert os.pread(reopened.fileno(), 4, size + 8192) == b'tail'
                neighbors[-1] = (path, extended)
            print('Child: one reopen hit, then hole and tail after sparse extension', flush=True)
        pool.export()
        assert_locked(policy / 'slot-0', False)

        pool.mount('reopen', '--read-only')
        assert mounted(waiting)
        pool.activity(**pressure_counts())
        if offsets or window == 'rotate':
            pool.activity(refusal_history_losses=0)
        if history:
            cache = pool.status()['mounted_read_cache']
            assert cache['uncharged_history'] == cache['datasets'] == [], cache
            assert all(cache['history'][key] == 0 for key in ('refused_files', 'refused_windows', 'refusal_groups'))
        assert (reader / 'keep').read_bytes() == waiting_data
        for path, data in neighbors:
            assert path.read_bytes() == data
        if alternating:
            assert (reader / 'other').read_bytes() == other_data
        if not mounted(full):
            pool.ctl('fs', 'mount', full_target, full, '--read-only')
        assert mounted(full)
        for directory, seed in ((bulk, 1), (full, 75)):
            path, data = next(batch(directory, seed))
            assert path.read_bytes() == data, path
        pool.export()
        assert_locked(policy / 'slot-0', False)
    print(f'PASS: {refused} refusals, {copies} cold sibling entries reclaimed, '
          f'{hits} exact hits across unmount, all three datasets reopened', flush=True)


def sibling_inode_budget(cli, scratch, control, balance):
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='mounted-sibling-inodes-', dir=scratch)) / 'pool', b'i')
    print('fixture:', pool.row, flush=True)
    target, quiet = pool.name + '/quiet', pool.mnt / 'quiet'
    key = b'user.retained'
    size = 48 << 10
    cap = INODE_LIMIT // 2
    count = cap // size + 8
    paths = [pool.mnt / f'inode-{i}' for i in range(count)]
    sentinel = quiet / 'keep'

    def value(i):
        return bytes((i + 1,)) * size

    def inode_weights():
        return retained_datasets(pool, 'mounted_inode_cache', INODE_LIMIT)

    def activity():
        arc = pool.status()['mounted_inode_cache']['activity']
        assert arc['hits'] == arc['t1_hits'] + arc['t2_hits'], arc
        assert max(arc['b1_hits'], arc['b2_hits']) <= arc['misses'], arc
        return arc

    def residency():
        inode = pool.status()['mounted_inode_cache']
        now = inode['residency']
        charge = now['record_bytes'] + now['table_bytes'] + now['history_bytes']
        assert 0 < charge <= inode['retained_bytes'], inode
        assert now['table_bytes'] > 0 and now['t1_entries'] + now['t2_entries'] > 0, now
        if now['b1_entries'] + now['b2_entries']:
            assert now['history_bytes'] > 0, now
        if balance == 'control':
            return now, {}
        lanes = {row['dataset_id']: row['balance'] for row in inode['datasets']}
        assert now['record_bytes'] == now['t1_bytes'] + now['t2_bytes'], now
        for k in ('t1_bytes', 't2_bytes'):
            assert sum(row[k] for row in lanes.values()) == now[k], (lanes, now)
        for row in inode['datasets']:
            split = row['balance']
            assert split['t1_bytes'] + split['t2_bytes'] <= row['retained_bytes'], row
            assert 0 <= split['t1_target_bytes'] <= cap, row
        return now, lanes

    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        policy = configure('one')
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        child = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
        dataset = UUID(child['id']).hex
        assert dataset != ROOT and child['mountpoint'] == str(quiet) and mounted(quiet), child
        for i, path in enumerate([*paths, sentinel]):
            path.touch(exist_ok=False)
            os.setxattr(path, key, value(i), flags=os.XATTR_CREATE)
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()

        pool.mount('pressure', '--coherency', 'strict', '--options', 'noatime')
        assert mounted(quiet)
        assert_locked(policy / 'slot-0', True)
        assert os.getxattr(sentinel, key) == value(count)
        before = inode_weights()
        quiet_charge = before[dataset]
        assert quiet_charge >= size, before
        if balance in ('alternate', 'alternate-control'):
            # O_PATH gives one probe per strict fstat, unlike reading an
            # attribute, which can retry the same inode within one syscall.
            for i, path in enumerate(paths[:-4]):
                assert os.getxattr(path, key) == value(i)
            with ExitStack() as opened:
                before_open = activity()
                fds = []
                for path in paths[-4:]:
                    fd = os.open(path, os.O_PATH)
                    opened.callback(os.close, fd)
                    fds.append(fd)
                start = activity()
                assert start['budget_refusals'] - before_open['budget_refusals'] == 4
                assert start['evictions'] == before_open['evictions']
                if balance == 'alternate':
                    assert start['pressure_replacements'] == before_open['pressure_replacements']

                def cycle():
                    rows = [os.fstat(fd) for fd in fds]
                    assert all(row.st_size == 0 for row in rows)
                    return [row.st_ino for row in rows]

                ids = cycle()
                assert len(set(ids)) == 4
                for _ in range(3):
                    assert cycle() == ids
                trained = activity()
                begin = time.perf_counter_ns()
                for _ in range(64):
                    assert cycle() == ids
                elapsed = time.perf_counter_ns() - begin
                end = activity()
                probes = {k: end[k] - v for k, v in trained.items()}
                print('alternating fstat:', json.dumps(dict(
                    probes=probes, calls_per_second=round(256e9 / elapsed))), flush=True)
                if balance == 'alternate-control':
                    assert probes['misses'] == probes['budget_refusals'] == 256, probes
                    assert probes['hits'] == probes['evictions'] == 0, probes
                else:
                    assert trained['evictions'] - start['evictions'] == 4, (start, trained)
                    assert probes['misses'] == probes['budget_refusals'] == 0, probes
                    assert probes['hits'] == 256 and probes['evictions'] == 0, probes
                    replacements = trained['pressure_replacements'] - start['pressure_replacements']
                    assert replacements == trained['insertions'] - start['insertions'] == 4
                    assert replacements <= trained['budget_refusals'] - start['budget_refusals']
                    assert probes['pressure_replacements'] == 0
                    assert f"pressure_replacements={end['pressure_replacements']}" in pool.status(text=True).split()
                assert inode_weights()[dataset] == quiet_charge
            pool.export()
            pool.mount('cold', '--read-only', '--coherency', 'strict')
            if balance == 'alternate':
                assert activity()['pressure_replacements'] == 0
            for i in range(count - 4, count):
                assert os.getxattr(paths[i], key) == value(i)
            assert os.getxattr(sentinel, key) == value(count)
            pool.export()
            assert_locked(policy / 'slot-0', False)
            return
        if balance:
            # Keep one frequent record hot while the tail of a strict stat
            # scan changes from one-time traffic into a small working set.
            for i, path in enumerate(paths):
                assert path.stat().st_size == 0
                if i % 8 == 0:
                    assert os.getxattr(paths[1], key) == value(1)
            scan, cold = residency()
            start = activity()
            tail = paths[-8:]
            for path in tail:
                assert path.stat().st_size == 0
            learned, hot = residency()
            trained = activity()
            assert trained['b1_hits'] > start['b1_hits'], (start, trained)
            begin = time.perf_counter_ns()
            for path in tail:
                assert path.stat().st_size == 0
            elapsed = time.perf_counter_ns() - begin
            end = activity()
            print('tail reuse:', json.dumps(dict(
                recent=[scan['t1_entries'], learned['t1_entries']],
                b1_hits=trained['b1_hits'] - start['b1_hits'],
                probes={k: end[k] - v for k, v in trained.items()},
                elapsed_us=elapsed / 1000)), flush=True)
            if balance == 'control':
                assert end['misses'] > trained['misses'], (trained, end)
            else:
                assert learned['t1_entries'] > scan['t1_entries'], (scan, learned)
                assert cold[ROOT]['t1_target_bytes'] == 0, cold
                assert hot[ROOT]['t1_target_bytes'] >= size * (trained['b1_hits'] - start['b1_hits']), hot
                assert cold[dataset] == hot[dataset] and hot[dataset]['t1_target_bytes'] == 0, hot
                print('inode ARC balance:', json.dumps(hot), flush=True)
                assert end['hits'] > trained['hits'] and end['misses'] == trained['misses'], (trained, end)
            assert os.getxattr(paths[1], key) == value(1)
            assert activity()['misses'] == end['misses']
            assert inode_weights()[dataset] == quiet_charge
            pool.export()
            pool.mount('cold', '--read-only', '--coherency', 'strict')
            for i in [1, *range(count - len(tail), count)]:
                assert os.getxattr(paths[i], key) == value(i)
            assert os.getxattr(sentinel, key) == value(count)
            pool.export()
            assert_locked(policy / 'slot-0', False)
            return
        initial = activity()
        pressure = []
        for i, path in enumerate(paths):
            assert os.getxattr(path, key) == value(i), i
            rows = inode_weights()
            assert rows[dataset] == quiet_charge and set(rows) == {ROOT, dataset}, rows
            pressure.append(rows[ROOT])
        # A hundred light names can fit. Requiring a near-full inode charge
        # makes this a byte-pressure test, not just a pair of mounts.
        assert cap - 2 * size < rows[ROOT] <= cap, rows
        # Reuse the last large record after the allowance filled. Avoid
        # name walks and check every value, including any uncached replies.
        expected = value(count - 1)
        with paths[-1].open('rb', buffering=0) as hot:
            fd = hot.fileno()
            assert os.getxattr(fd, key) == expected
            start = activity()
            samples = []
            run_start = time.perf_counter_ns()
            for _ in range(256):
                begin = time.perf_counter_ns()
                actual = os.getxattr(fd, key)
                samples.append(time.perf_counter_ns() - begin)
                assert actual == expected
            elapsed = time.perf_counter_ns() - run_start
            end = activity()
            print('repeated attribute:', json.dumps(dict(
                probes={k: end[k] - v for k, v in start.items()},
                reads_per_second=round(1e9 * len(samples) / elapsed),
                p95_us=sorted(samples)[(95 * len(samples) - 1) // 100] / 1000)), flush=True)
            if control:
                assert end['hits'] == start['hits'] and end['misses'] > start['misses'], (start, end)
                assert end['budget_refusals'] > start['budget_refusals']
            else:
                assert start['evictions'] > initial['evictions'], (start, initial)
                assert end['hits'] > start['hits'] and end['misses'] == start['misses'], (start, end)
                assert end['budget_refusals'] == start['budget_refusals']
            assert inode_weights()[dataset] == quiet_charge
        loaded = activity()
        assert loaded['misses'] > initial['misses'] and loaded['insertions'] > initial['insertions'], loaded
        with sentinel.open('rb', buffering=0) as opened:
            # No path walk on either probe: count hits in the child, not
            # incidental parent lookups while traversing its mountpoint.
            assert os.getxattr(opened.fileno(), key) == value(count)
            warm = activity()
            assert os.getxattr(opened.fileno(), key) == value(count)
            reused = activity()
            assert reused['t2_hits'] > warm['t2_hits'] and reused['misses'] == warm['misses'], (warm, reused)
        before_unmount = inode_weights()
        if not control:
            both, attached = residency()
            assert attached[dataset]['t2_bytes'] >= size, attached
            text = pool.status(text=True).split('inode ARC now: ', 1)[1]
            for dataset_id, split in attached.items():
                fields = text.split(f'{dataset_id}: ', 1)[1].splitlines()[0].split()
                assert all(f'{k}={v}' in fields for k, v in split.items()), (text, attached)
        pool.ctl('fs', 'umount', target)
        assert not mounted(quiet) and mounted(pool.mnt)
        assert_locked(policy / 'slot-0', True)
        assert inode_weights() == {ROOT: before_unmount[ROOT]}
        detached = activity()
        assert all(detached[k] >= v for k, v in reused.items()), (reused, detached)
        text = pool.status(text=True)
        fields = text.split('inode ARC since import: ', 1)[1].splitlines()[0].split()
        assert all(f'{key}={value}' in fields for key, value in detached.items()), (text, detached)
        if not control:
            root_only, remaining = residency()
            assert remaining == {ROOT: attached[ROOT]}, (remaining, attached)
            assert root_only['record_bytes'] + size <= both['record_bytes'], (both, root_only)
            assert root_only['t2_entries'] < both['t2_entries'], (both, root_only)
            fields = text.split('inode ARC now: ', 1)[1].splitlines()[0].split()
            assert all(f'{k}={v}' in fields for k, v in root_only.items()), (text, root_only)
            print('inode ARC residency:', json.dumps([both, root_only]), flush=True)
        pool.ctl('fs', 'mount', target, quiet, '--read-only')
        assert mounted(quiet)
        # Resolve the mountpoint before sampling the child refill. Read its
        # xattr through the open descriptor, with no second parent lookup.
        with sentinel.open('rb', buffering=0) as opened:
            after_mount = inode_weights()
            assert os.getxattr(opened.fileno(), key) == value(count)
            reopened = inode_weights()
        assert after_mount[ROOT] > cap - 2 * size, (before_unmount, after_mount)
        assert reopened[ROOT] == after_mount[ROOT] and reopened[dataset] >= size, (after_mount, reopened)
        assert activity()['misses'] > detached['misses']
        if not control:
            refilled, restored = residency()
            assert restored[dataset]['t2_bytes'] >= size, restored
            assert refilled['record_bytes'] >= root_only['record_bytes'] + size
        print('inode ARC before child detach:', json.dumps(reused), flush=True)
        # Keep a large value alongside a small one while replacing and
        # removing the latter. A hit must not return a previous value or list.
        with paths[-1].open('r+b', buffering=0) as opened:
            fd = opened.fileno()
            small = 'user.revision'
            os.setxattr(fd, small, b'first', flags=os.XATTR_CREATE)
            assert os.getxattr(fd, small) == b'first'
            assert {small, key.decode()} <= set(os.listxattr(fd))
            os.setxattr(fd, small, b'next', flags=os.XATTR_REPLACE)
            assert os.getxattr(fd, small) == b'next'
            os.removexattr(fd, small)
            assert small not in os.listxattr(fd)
            try:
                os.getxattr(fd, small)
            except OSError as exc:
                assert exc.errno == errno.ENODATA, exc
            else:
                raise AssertionError('removed attribute still readable')
            assert os.getxattr(fd, key) == expected

        # A separate read-only import must return the same authoritative bytes.
        pool.export()
        pool.mount('cold', '--read-only', '--coherency', 'strict')
        assert activity()['misses'] < detached['misses']
        assert os.getxattr(paths[0], key) == value(0)
        assert os.getxattr(paths[-1], key) == value(count - 1)
        assert small not in os.listxattr(paths[-1])
        assert os.getxattr(sentinel, key) == value(count)
        pool.export()
        assert_locked(policy / 'slot-0', False)
    print(json.dumps(dict(reads=count, inode_limit=cap, before=before, pressure=rows,
                          before_unmount=before_unmount, after_mount=after_mount, reopened=reopened,
                          pressure_series=pressure)), flush=True)


def inode_refill_budget(cli, scratch, expected):
    pool = Pool(cli, Path(tempfile.mkdtemp(prefix='mounted-inode-refill-', dir=scratch)) / 'pool', b'i')
    print('fixture:', pool.row, flush=True)
    neighbor_names = ['full', 'quiet']
    key = b'user.retained'
    root_size, sibling_size, incoming_size = 2 << 10, 48 << 10, 60 << 10
    roots = [pool.mnt / f'root-{i:04d}' for i in range(1025)]
    siblings = [pool.mnt / name / f'neighbor-{i:03d}'
                for name in neighbor_names for i in range(100)]

    def value(seed, size):
        return bytes((seed % 251 + 1,)) * size

    with ExitStack() as cleanup:
        cleanup.callback(pool.close)
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        sibling_ids = set()
        for name in neighbor_names:
            target, mountpoint = pool.name + '/' + name, pool.mnt / name
            child = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
            sibling_ids.add(UUID(child['id']).hex)
            assert child['mountpoint'] == str(mountpoint) and mounted(mountpoint), child
        assert ROOT not in sibling_ids and len(sibling_ids) == 2, sibling_ids
        for i, path in enumerate(roots):
            path.touch(exist_ok=False)
            size = incoming_size if i == 1024 else root_size
            os.setxattr(path, key, value(i, size), flags=os.XATTR_CREATE)
        for i, path in enumerate(siblings):
            path.touch(exist_ok=False)
            os.setxattr(path, key, value(i + 1025, sibling_size), flags=os.XATTR_CREATE)
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()

        policy = configure('one')
        pool.mount('pressure', '--coherency', 'nearline', '--options', 'noatime')
        assert all(mounted(pool.mnt / name) for name in neighbor_names)
        assert_locked(policy / 'slot-0', True)
        for i, path in enumerate(roots[:-1]):
            assert os.getxattr(path, key) == value(i, root_size), path
        # Prune the short-lived daemon reply tables while preserving all
        # 1,024 inode ARC residents. The siblings can then spend the remaining
        # category allowance without changing the root ARC.
        time.sleep(5.1)
        assert os.getxattr(roots[0], key) == value(0, root_size)
        os.stat(roots[0])
        # Open before sampling the charge so the measured read cannot fill
        # name or getattr reply tables as its TTL expires.
        incoming = cleanup.enter_context(roots[-1].open('rb', buffering=0))
        for i, path in enumerate(siblings):
            assert os.getxattr(path, key) == value(i + 1025, sibling_size), path
        before = retained_datasets(pool, 'mounted_inode_cache', INODE_LIMIT)
        assert set(before) == {ROOT, *sibling_ids}, before
        assert sum(before.values()) > INODE_LIMIT - sibling_size, before

        assert os.getxattr(incoming.fileno(), key) == value(1024, incoming_size)
        after = retained_datasets(pool, 'mounted_inode_cache', INODE_LIMIT)
        incoming.close()
        assert set(after) == set(before), (before, after)
        assert all(after[id_] == before[id_] for id_ in sibling_ids), (before, after)
        released = before[ROOT] - after[ROOT]
        print(json.dumps(dict(limit=INODE_LIMIT, before=before, after=after, released=released)), flush=True)
        # The control evicts a base inode; a refused protected refill must
        # not change any dataset charge.
        assert released == (128 if expected == 'control' else 0), (before, after)
        pool.export()
        assert_locked(policy / 'slot-0', False)
        pool.mount('reopen', '--read-only')
        assert os.getxattr(roots[0], key) == value(0, root_size)
        assert os.getxattr(roots[-1], key) == value(1024, incoming_size)
        assert os.getxattr(siblings[-1], key) == value(len(siblings) - 1 + 1025, sibling_size)
        pool.export()
    print(f'{expected}: exact FUSE xattrs at the inode allowance and after reopen', flush=True)


def snapshot_budget(cli, scratch, expected):
    work = Path(tempfile.mkdtemp(prefix='snapshot-ram-', dir=scratch))
    print('fixture:', work, flush=True)
    with ExitStack() as cleanup:
        live, saved = Pool(cli, work / 'live', b'l'), Pool(cli, work / 'saved', b's')
        cleanup.callback(live.close)
        live.seed()
        changed = b'x' * len(saved.payload)
        peer = Pool(cli, work / 'peer', b'p') if expected in ('cell', 'whole-control') else None
        for pool in (saved, peer) if peer else (saved,):
            cleanup.callback(pool.close)
            pool.seed()
            pool.mount('create-snapshot')
            pool.ctl('snapshot', 'create', f'{pool.name}@retained')
            with pool.file.open('wb', buffering=0) as f:
                assert f.write(changed) == len(changed)
                os.fsync(f.fileno())
            pool.export()
            # Snapshot export accepts the fixed member path in an explicit store.
            member = pool.row / 'store' / '.tidefs-devices' / 'data0.img'
            member.parent.mkdir(parents=True)
            os.link(pool.member, member)
        slot = configure('one') / 'slot-0'

        @contextmanager
        def snapshot(phase, admission, pool=saved):
            store = pool.row / 'store'
            log = pool.row / f'{phase}.log'
            with log.open('xb') as f:
                pool.owner = sp.Popen([
                    cli, 'snapshot', 'export', f'{pool.name}@retained', pool.mnt, '--store', store,
                ], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT, env=pool.env)
            deadline = time.monotonic() + 30
            while not mounted(pool.mnt):
                assert pool.owner.poll() is None and time.monotonic() < deadline, log.read_text()
                time.sleep(.025)
            try:
                options = sp.check_output(['findmnt', '-rnf', '-M', pool.mnt, '-o', 'OPTIONS'],
                                          text=True, timeout=5).strip().split(',')
                assert 'ro' in options, options
                if expected != 'control':
                    assert f'snapshot export: cache host admission {admission}' in log.read_text(), log.read_text()
                with pool.file.open('rb', buffering=0) as f:
                    assert f.read() == pool.payload
                    yield f
            finally:
                sp.run(['umount', '--no-canonicalize', pool.mnt], check=True, timeout=15)
                assert pool.owner.wait(timeout=30) == 0 and not mounted(pool.mnt), log.read_text()
                pool.owner = None

        live.mount('hold-slot')
        with ExitStack() as reads:
            live.read(reads, 'reserved')
            with snapshot('while-slot-held', 'bypassed') as f:
                assert_locked(slot, True)
                reads.close()
                live.export()
                assert_locked(slot, False)
                f.seek(0)
                assert f.read() == saved.payload

        if peer:
            def cell_ranges():
                inode = slot.stat().st_ino
                return {int(fields[6]) for line in Path('/proc/locks').read_text().splitlines()
                        if (fields := line.split())[1:4] == ['OFDLCK', 'ADVISORY', 'WRITE']
                        and int(fields[5].rsplit(':', 1)[-1]) == inode
                        and 0 <= int(fields[6]) < 320}

            with snapshot('fresh-snapshot', 'reserved') as first:
                first_cells = cell_ranges()
                assert len(first_cells) == (1 if expected == 'cell' else 0), first_cells
                with snapshot('second-snapshot', 'reserved' if expected == 'cell' else 'bypassed', peer) as second:
                    both = cell_ranges()
                    assert first_cells <= both and len(both) == (2 if expected == 'cell' else 0), both
                    assert os.pread(first.fileno(), len(saved.payload), 0) == saved.payload
                    assert os.pread(second.fileno(), len(peer.payload), 0) == peer.payload
                    live.mount('while-both-open')
                    with ExitStack() as reads:
                        live.read(reads, 'bypassed')
                    live.export()
                assert cell_ranges() == first_cells
            assert not cell_ranges()
            print(f'{expected}: two exact snapshots, {len(both)} shared cells; whole-Pool contender bypassed', flush=True)
        else:
            with snapshot('fresh-snapshot', 'reserved'):
                assert_locked(slot, expected != 'control')
                live.mount('while-snapshot-open')
                with ExitStack() as reads:
                    live.read(reads, 'reserved' if expected == 'control' else 'bypassed')
                live.export()
        assert_locked(slot, False)
        for pool in (saved, peer) if peer else (saved,):
            pool.mount('live-reopen', '--read-only')
            assert pool.file.read_bytes() == changed
            pool.export()
            assert_locked(slot, False)
    print(f'{expected}: exact live and snapshot reads; snapshot holds shared slot: {expected != "control"}', flush=True)


def rebuild_budget(cli, scratch, control):
    work = Path(tempfile.mkdtemp(prefix='rebuild-ram-', dir=scratch))
    with ExitStack() as stack:
        live, mirror = Pool(cli, work / 'live', b'l'), Pool(cli, work / 'mirror', b'm')
        stack.callback(mirror.close)
        stack.callback(live.close)
        live.seed()
        missing = mirror.row / 'missing'
        replacement = mirror.row / 'replacement'
        for path in (mirror.member, missing, replacement):
            with path.open('xb') as f:
                f.truncate(128 << 20)
        mirror.ctl('pool', 'create', mirror.name, '--file-devices', '--no-mount',
                   '--redundancy', 'replicated=2', '--devices', missing, mirror.member)
        mirror.mount('seed', devices=(missing, mirror.member))
        with mirror.file.open('xb') as f:
            assert f.write(mirror.payload) == len(mirror.payload)
            f.flush()
            os.fsync(f.fileno())
        members = json.loads(mirror.ctl('device', 'status', mirror.name, '--json'))['members']
        missing_guid = next(row['device_guid'] for row in members if row['runtime_locator'] == str(missing))
        mirror.export()
        missing.rename(mirror.row / 'detached')
        slot = configure('one') / 'slot-0'
        live.mount('hold-slot')
        with ExitStack() as opened:
            live.read(opened, 'reserved')
            mirror.mount('degraded-full', '--read-only', '--rebuild-only')
            admission = 'not_configured' if control else 'bypassed'
            with ExitStack() as recovering:
                f = mirror.read(recovering, admission)
                pid = mirror.owner.pid
                assert_locked(slot, True)
                try:
                    (mirror.mnt / 'forbidden').write_bytes(b'no')
                except OSError as e:
                    assert e.errno == errno.EROFS, e
                else:
                    raise AssertionError('degraded mount admitted a write')
                opened.close()
                live.export()
                assert_locked(slot, False)
                assert os.pread(f.fileno(), len(mirror.payload), 0) == mirror.payload
                assert mirror.owner.pid == pid
                mirror.assert_status(admission, control)
            mirror.export()

        mirror.mount('degraded-fresh', '--read-only', '--rebuild-only')
        with ExitStack() as opened:
            mirror.read(opened, 'not_configured' if control else 'reserved')
            assert_locked(slot, not control)
            live.mount('while-rebuild-holds')
            live.read(opened, 'reserved' if control else 'bypassed')
            result = json.loads(mirror.ctl('device', 'rebuild', mirror.name, missing_guid,
                                           replacement, '--json'))
            assert result['status'] == 'completed' and result['topology_committed'] is True, result
            assert result['namespace_read_only'] is True and result['objects_failed'] == 0, result
            assert result['objects_rebuilt'] == result['verified_receipt_count'] > 0, result
            assert mirror.file.read_bytes() == mirror.payload
        live.export()
        mirror.export()
        assert_locked(slot, False)
        mirror.mount('successor', '--read-only', devices=(mirror.member, replacement))
        assert mirror.file.read_bytes() == mirror.payload
        mirror.export()
        assert_locked(slot, False)
    print(f'PASS: degraded mount retained {64 << 10 if control else 0} payload bytes on a full host; '
          'exact read-only reads, fresh admission, receipt-backed rebuild and exact reopen', flush=True)


def joined_root_inode_credit(cli, scratch, mode):
    work = Path(tempfile.mkdtemp(prefix='joined-root-credit-', dir=scratch))
    with ExitStack() as stack:
        pool = Pool(cli, work / 'pool', b'r')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('seed-child', '--options', 'noatime')
        target = pool.name + '/child'
        child = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
        child_id = UUID(child['id']).hex
        child_mount = Path(child['mountpoint'])
        assert child_mount == pool.mnt / 'child' and mounted(child_mount), child
        side = work / 'side'
        side.mkdir()
        attribute = 'user.cache-credit'
        values = {pool.file: b'r' * 32768, child_mount / 'child-file': b'c' * 32768}
        (child_mount / 'child-file').write_bytes(b'sibling')
        for path, value in values.items():
            os.setxattr(path, attribute, value)
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=60)
        pool.export()

        slot = configure('one') / 'slot-0'
        read_only = mode.endswith('-ro')
        pool.mount('warm', '--options', 'noatime', *(['--read-only'] if read_only else []))
        if mounted(child_mount):
            pool.ctl('filesystem', 'umount', target)
        pool.ctl('filesystem', 'mount', target, side, *(['--read-only'] if read_only else []))
        sibling = side / 'child-file'
        stack.callback(lambda: mounted(side) and sp.run(
            ['umount', '--lazy', '--no-canonicalize', side], check=True, timeout=10))
        with sibling.open('rb', buffering=0) as live:
            def exact_sibling():
                assert os.pread(live.fileno(), 7, 0) == b'sibling'
                assert os.getxattr(live.fileno(), attribute) == b'c' * 32768

            exact_sibling()
            with pool.file.open('rb', buffering=0) as root_file:
                assert root_file.read() == pool.payload
                before_payload = retained_datasets(pool, 'mounted_read_cache', PAYLOAD_LIMIT)
                assert before_payload[ROOT] >= len(pool.payload), before_payload
            assert os.getxattr(pool.file, attribute) == b'r' * 32768
            if mode == 'released-ro':
                # Force owner probes even when Linux can reuse the fixed reply.
                for _ in range(2):
                    sp.check_output(['stat', '--cached=never', '-c', '%i', pool.file], timeout=5)
                attrs_before = pool.status()['mounted_inode_cache']['getattr']
                assert attrs_before['activity']['hits'] > 0, attrs_before
            before = retained_datasets(pool, 'mounted_inode_cache', INODE_LIMIT)
            assert set(before) == {ROOT, child_id} and min(before.values()) > 32768, before
            old = pool.mnt
            pid = pool.owner.pid
            sp.run(['umount', '--no-canonicalize', old], check=True, timeout=15)
            pool.ctl('filesystem', 'umount', pool.name + '/root')
            assert not mounted(old) and mounted(side) and pool.owner.poll() is None
            assert pool.status()['pid'] == pid
            assert_locked(slot, True)
            if mode == 'released-ro':
                attrs_after = pool.status()['mounted_inode_cache']['getattr']
                assert attrs_after['activity'] == attrs_before['activity'], (attrs_before, attrs_after)
                assert attrs_after['entries'] < attrs_before['entries'], (attrs_before, attrs_after)
                assert attrs_after['table_bytes'] < attrs_before['table_bytes'], (attrs_before, attrs_after)
                print('GETATTR at root detach:', json.dumps([attrs_before, attrs_after]), flush=True)
            after = retained_datasets(pool, 'mounted_inode_cache', INODE_LIMIT)
            after_payload = retained_datasets(pool, 'mounted_read_cache', PAYLOAD_LIMIT)
            print(json.dumps(dict(mode=mode, before=before, after=after,
                                  before_payload=before_payload, after_payload=after_payload)), flush=True)
            assert after[child_id] == before[child_id], (before, after)
            assert after_payload.get(child_id, 0) == before_payload.get(child_id, 0), (before_payload, after_payload)
            if mode.startswith('control'):
                assert after.get(ROOT, 0) > 32768, after
            else:
                assert after == {child_id: before[child_id]}, after
                assert ROOT not in after_payload, after_payload
            exact_sibling()
            pool.ctl('filesystem', 'mount', pool.name, old, *(['--read-only'] if read_only else []))
            assert mounted(old) and pool.status()['pid'] == pid
            assert pool.file.read_bytes() == pool.payload
            assert os.getxattr(pool.file, attribute) == b'r' * 32768
            exact_sibling()
            refilled = retained_datasets(pool, 'mounted_inode_cache', INODE_LIMIT)
            assert refilled[ROOT] > 32768 and refilled[child_id] == before[child_id], refilled
        pool.export()
        assert not mounted(side)
        assert_locked(slot, False)
    print(f'PASS: joined root inode credit {mode}; sibling exact and same owner reopened root', flush=True)


def strict_root_remount(cli, scratch, control):
    work = Path(tempfile.mkdtemp(prefix='strict-root-remount-', dir=scratch))
    with ExitStack() as stack:
        root, neighbor = Pool(cli, work / 'root', b'r'), Pool(cli, work / 'neighbor', b'n')
        stack.callback(neighbor.close)
        stack.callback(root.close)
        root.seed()
        neighbor.seed()
        slot = configure('one') / 'slot-0'
        root.mount('strict', '--coherency', 'strict', '--options', 'noatime')
        pid = root.owner.pid
        with root.file.open('rb', buffering=0) as f:
            assert f.read() == root.payload
            root.assert_status('reserved', False)
        assert_locked(slot, True)
        old = root.mnt
        sp.run(['umount', '--no-canonicalize', old], check=True, timeout=15)
        assert not mounted(old) and root.owner.poll() is None
        root.mnt = work / 'replacement'
        root.mnt.mkdir()
        root.file = root.mnt / 'payload'
        root.ctl('filesystem', 'mount', root.name, root.mnt)
        assert mounted(root.mnt) and not mounted(old)
        status = json.loads(root.ctl('pool', 'status', root.name, '--json'))
        assert status['pid'] == pid and status['mountpoint'] == str(root.mnt), status
        with root.file.open('rb', buffering=0) as f, ExitStack() as reads:
            assert f.read() == root.payload
            root.assert_status('reserved', control)
            assert_locked(slot, True)
            neighbor.mount('under-remount')
            neighbor.read(reads, 'bypassed')
        root.export()
        assert_locked(slot, False)
        with ExitStack() as reads:
            neighbor.read(reads, 'bypassed')
        neighbor.export()
        neighbor.mount('after-remount-export')
        with ExitStack() as reads:
            neighbor.read(reads, 'reserved')
        neighbor.export()
        root.mount('cold-read-only', '--read-only')
        with ExitStack() as reads:
            root.read(reads, 'reserved')
        root.export()
    print(f'PASS: strict root replacement retained {64 << 10 if control else 0} payload bytes; '
          'same owner, same host slot, and exact independent reopens', flush=True)


def isolated_activity(cli, scratch):
    work = Path(tempfile.mkdtemp(prefix='mounted-two-owners-', dir=scratch))
    print('fixture:', work, flush=True)
    policy = configure('two')
    with ExitStack() as stack:
        a, b = Pool(cli, work / 'a', b'a'), Pool(cli, work / 'b', b'b')
        stack.callback(a.close)
        stack.callback(b.close)
        a.payload += b't' * len(a.payload)
        a.seed()
        b.seed()
        for pool in (a, b):
            pool.mount('reserved', '--options', 'noatime')
            assert pool.file.stat().st_size == len(pool.payload)
            pool.assert_status('reserved', False)
            assert not any(pool.activity().values())
        for index in range(2):
            assert_locked(policy / f'slot-{index}', True)

        def snapshot(pool):
            status = pool.status()
            return status['mounted_read_cache'], status['mounted_inode_cache']

        def read(fd, expected):
            os.posix_fadvise(fd, 0, len(expected), os.POSIX_FADV_DONTNEED)
            assert os.pread(fd, len(expected), 0) == expected

        size = len(b.payload)
        quiet = snapshot(b)
        attrs = quiet[1]['getattr']
        assert attrs['activity']['fills'] > 0 and attrs['entries'] > 0, attrs
        assert 0 < attrs['table_bytes'] <= quiet[1]['retained_bytes'], quiet[1]
        with a.file.open('rb', buffering=0) as f:
            os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            for _ in range(5):
                read(f.fileno(), a.payload[:size])
            stats = a.activity(hits=3, hit_bytes=3 * size, misses=2, fills=1,
                               window_hits=3, window_hit_bytes=3 * size, window_fills=1,
                               window_fill_bytes=size, window_refused_fills=0)
            header = a.payload_residency(windows=1, window_bytes=size)
            assert (header['large_windows'], header['large_window_bytes']) == (1, size), header
            assert stats['hit_probe_ns'] > 0 and stats['miss_probe_ns'] > 0, stats
            fields = a.status(text=True).split()
            assert all(f'{key}={value}' in fields for key, value in stats.items()
                       if key.startswith('window_') or key.endswith('_probe_ns')), fields
            assert snapshot(b) == quiet
            live = snapshot(a)
            with b.file.open('rb', buffering=0) as g:
                for _ in range(3):
                    read(g.fileno(), b.payload)
                b.activity(hits=2, hit_bytes=2 * size, misses=1, fills=1,
                           window_hits=0, window_hit_bytes=0, window_fills=0,
                           window_fill_bytes=0, window_refused_fills=0)
                whole = b.payload_residency(files=1, file_bytes=size)
                assert whole['large_windows'] == whole['large_window_bytes'] == 0, whole
                print('Equal-sized window and whole file:', json.dumps([header, whole]), flush=True)
                assert snapshot(a) == live
            b.export()
            b.mount('reopen', '--options', 'noatime')
            assert not any(b.activity().values())
            b.payload_residency()
            assert snapshot(a) == live
            read(f.fileno(), a.payload[:size])
            after = a.activity(hits=4, window_hits=4, window_hit_bytes=4 * size, misses=2,
                               miss_probe_ns=stats['miss_probe_ns'])
            assert after['hit_probe_ns'] > stats['hit_probe_ns'], after
        a.export()
        assert b.file.read_bytes() == b.payload
        b.export()
        for index in range(2):
            assert_locked(policy / f'slot-{index}', False)
    print('PASS: independent active Pools, one header and one whole file; '
          'reimport reset only its own counters and charges', flush=True)


def initialize_slots(cli, scratch):
    policy = RUNTIME / 'cache-ram'
    command = [cli, 'pool', 'cache-ram-slots']
    # First show that explicit initialization is required and a symlink is
    # not treated as an absent policy, even when its target is absent.
    absent = sp.run([*command, '1'], capture_output=True, timeout=10)
    assert absent.returncode == 1 and b'no configured host RAM policy' in absent.stderr, absent
    policy.symlink_to(scratch / 'not-a-policy', target_is_directory=True)
    refused = sp.run([*command, '1', '--initialize'], capture_output=True, timeout=10)
    assert refused.returncode == 1 and b'already exists' in refused.stderr and policy.is_symlink(), refused
    policy.unlink()
    work = Path(tempfile.mkdtemp(prefix='mounted-before-initialize-', dir=scratch))
    with ExitStack() as stack:
        pool = Pool(cli, work / 'uncapped', b'u')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('before-initialize')
        with ExitStack() as reads:
            live = pool.read(reads, 'not_configured')
            refused = sp.run([*command, '1', '--initialize'], capture_output=True, timeout=10)
            assert refused.returncode == 1 and b'host RAM policy initialization is held' in refused.stderr, refused
            assert not policy.exists() and os.pread(live.fileno(), len(pool.payload), 0) == pool.payload
            pool.assert_status('not_configured', True)
        pool.export()
    print('PASS: unconfigured FUSE retention blocked initialization until export', flush=True)

    runtime_before = set(RUNTIME.iterdir())
    pair = [sp.Popen([*command, str(n), '--initialize'], stdout=sp.PIPE, stderr=sp.PIPE)
            for n in (1, 2)]
    results = [child.communicate(timeout=10) for child in pair]
    assert sorted(child.returncode for child in pair) == [0, 1], results
    count = 1 if pair[0].returncode == 0 else 2
    assert any(reason in results[2 - count][1] for reason in (
        b'already exists', b'host RAM policy initialization is held')), results
    slots = [policy / f'slot-{n}' for n in range(32)]
    assert set(policy.iterdir()) == {policy / 'limit', *slots}
    assert (policy / 'limit').read_bytes() == f'{count}\n'.encode()
    inodes = [(p.stat().st_ino, p.stat().st_mode, p.stat().st_nlink) for p in slots]
    assert len({inode for inode, _, _ in inodes}) == 32
    assert all(mode & 0o777 == 0o644 and links == 1 for _, mode, links in inodes)
    assert all(p.stat().st_uid == 0 for p in slots)
    assert set(RUNTIME.iterdir()) == runtime_before | {policy}
    sp.run([*command, '1'], check=True, timeout=10)

    work = Path(tempfile.mkdtemp(prefix='mounted-initialize-', dir=scratch))
    with ExitStack() as stack:
        a, b = Pool(cli, work / 'admitted', b'a'), Pool(cli, work / 'contender', b'b')
        stack.callback(b.close)
        stack.callback(a.close)
        a.seed()
        b.seed()
        a.mount('retained-first')
        with ExitStack() as reads:
            first = a.read(reads, 'reserved')
            b.mount('bypassed-second')
            b.read(reads, 'bypassed')
            active = (policy.stat().st_ino, (policy / 'limit').stat().st_ino)
            for args, reason in ((['2', '--initialize'], b'already exists'), (['2'], b'policy is held')):
                refused = sp.run([*command, *args], capture_output=True, timeout=10)
                assert refused.returncode == 1 and reason in refused.stderr, refused
                assert active == (policy.stat().st_ino, (policy / 'limit').stat().st_ino)
            assert os.pread(first.fileno(), len(a.payload), 0) == a.payload
            assert_locked(slots[0], True)
        b.export()
        a.export()
        sp.run([*command, '0'], check=True, timeout=10)
        a.mount('zero')
        with ExitStack() as reads:
            a.read(reads, 'bypassed')
        a.export()
        sp.run([*command, '1'], check=True, timeout=10)
        b.mount('reenabled')
        with ExitStack() as reads:
            b.read(reads, 'reserved')
        b.export()
    assert inodes == [(p.stat().st_ino, p.stat().st_mode, p.stat().st_nlink) for p in slots]
    assert_locked(slots[0], False)
    print('PASS: one complete initial roster, preserved across refusals and FUSE count changes', flush=True)


def change_slot_count(cli, scratch):
    work = Path(tempfile.mkdtemp(prefix='mounted-count-', dir=scratch))
    with ExitStack() as stack:
        a, b = Pool(cli, work / 'admitted', b'a'), Pool(cli, work / 'contender', b'b')
        stack.callback(b.close)
        stack.callback(a.close)
        a.seed()
        b.seed()
        policy = configure('one')
        limit, slot = policy / 'limit', policy / 'slot-0'
        os.chown(limit, 0, 65534)
        limit.chmod(0o640)
        inode = slot.stat().st_ino
        with limit.open('rb') as original:
            def change(n, error=None):
                old = limit.stat().st_ino, limit.read_bytes()
                result = sp.run([cli, 'pool', 'cache-ram-slots', str(n)], capture_output=True, timeout=10)
                if error is not None:
                    assert result.returncode == 1 and error in result.stderr, result
                    assert not result.stdout, result
                    assert (limit.stat().st_ino, limit.read_bytes()) == old
                    assert slot.stat().st_ino == inode
                else:
                    assert result.returncode == 0 and not result.stderr, result
                    assert limit.read_bytes() == f'{n}\n'.encode() and slot.stat().st_ino == inode

            a.mount('retained-first')
            with ExitStack() as reads:
                incumbent = a.read(reads, 'reserved')
                change(0, b'policy is held')
                assert_locked(slot, True)
                assert os.pread(incumbent.fileno(), len(a.payload), 0) == a.payload
                b.mount('bypassed-second')
                with ExitStack() as other:
                    second = b.read(other, 'bypassed')
                    reads.close()
                    a.export()
                    assert_locked(slot, False)
                    change(2, b'No such file')
                    slot1 = policy / 'slot-1'
                    slot1.touch()
                    slot1_inode = slot1.stat().st_ino
                    os.setxattr(limit, 'user.test-count', b'unchanged')
                    change(0, b'limit has extended attributes')
                    assert os.getxattr(limit, 'user.test-count') == b'unchanged'
                    os.removexattr(limit, 'user.test-count')
                    change(2)
                    assert slot1.stat().st_ino == slot1_inode
                    a.mount('two-slots')
                    with ExitStack() as fresh:
                        a.read(fresh, 'reserved')
                        change(0, b'policy is held')
                    a.export()
                    change(0)
                    assert limit.stat().st_gid == 65534 and limit.stat().st_mode & 0o777 == 0o640
                    assert limit.stat().st_ino != os.fstat(original.fileno()).st_ino
                    assert os.pread(second.fileno(), len(b.payload), 0) == b.payload
                    b.assert_status('bypassed', False)
            b.export()
            a.mount('zero')
            with ExitStack() as reads:
                a.read(reads, 'bypassed')
                assert_locked(slot, False)
                change(1)
                a.assert_status('bypassed', False)
                b.mount('reenabled')
                with ExitStack() as other:
                    b.read(other, 'reserved')
                    assert_locked(slot, True)
            b.export()
            a.export()
        assert set(p.name for p in policy.iterdir()) == {'limit', 'slot-0', 'slot-1'}
        assert_locked(slot, False)
    print('PASS: live FUSE reservation refused count change; zero and restored count enforced on fresh mounts', flush=True)


def main(cli, scratch, replacement_expected, attributes=False, names=False, siblings=False,
         sibling_inodes=False, pool_payload=False, refused_refill=False, expired_names=False,
         strict_negative=False, rollback_observations=None, inode_refill=None, snapshot_ram=None,
         root_remount=None, rebuild_ram=None, charge=None, balance=None, window=None, pressure=None,
         separate_pools=False, joined_root_credit=None, file_pressure=None):
    require_private_runtime()
    if joined_root_credit:
        joined_root_inode_credit(cli, scratch, joined_root_credit)
        return
    if separate_pools:
        isolated_activity(cli, scratch)
        return
    if window:
        if window.startswith('interleave'):
            interleaved_windows(cli, scratch, window)
        else:
            read_window(cli, scratch, window)
        return
    if charge:
        table_charge(cli, scratch, charge == 'control')
        return
    if rebuild_ram:
        rebuild_budget(cli, scratch, rebuild_ram == 'control')
        return
    if root_remount:
        strict_root_remount(cli, scratch, root_remount == 'control')
        return
    if snapshot_ram:
        snapshot_budget(cli, scratch, snapshot_ram)
        return
    if inode_refill:
        inode_refill_budget(cli, scratch, inode_refill)
        return
    if rollback_observations:
        rollback_observation_limit(cli, scratch, rollback_observations)
        return
    if pool_payload or refused_refill or pressure or file_pressure:
        pool_payload_budget(cli, scratch, refused_refill, pressure, file_pressure)
        return
    if sibling_inodes or balance:
        sibling_inode_budget(cli, scratch, sibling_inodes == 'control', balance)
        return
    if siblings:
        sibling_budget(cli, scratch)
        return
    if names:
        name_budget(cli, scratch)
        return
    if strict_negative:
        strict_negative_names(cli, scratch)
        return
    if expired_names:
        expired_name_budget(cli, scratch)
        return
    if attributes:
        attribute_budget(cli, scratch)
        return
    if replacement_expected in ('last-close', 'last-close-before', 'last-close-activity-before'):
        last_close(cli, scratch, replacement_expected == 'last-close-before',
                   replacement_expected == 'last-close-activity-before')
        return
    if replacement_expected in ('read-fences', 'read-tickets'):
        read_after_writes(cli, scratch, tickets=replacement_expected == 'read-tickets')
        return
    if replacement_expected in ('trim', 'trim-before'):
        trim_pressure(cli, scratch, replacement_expected == 'trim-before')
        return
    if replacement_expected is not None:
        replacement(cli, scratch, replacement_expected)
        return
    work = Path(tempfile.mkdtemp(prefix='mounted-ram-', dir=scratch))
    print('fixture:', work, flush=True)
    with ExitStack() as stack:
        a, b = Pool(cli, work / 'a', b'a'), Pool(cli, work / 'b', b'b')
        stack.callback(b.close)
        stack.callback(a.close)
        a.seed()
        b.seed()
        a.mount('unconfigured')
        with ExitStack() as reads:
            a.read(reads, 'not_configured')
            assert_bypass_reason(a, None)
        a.export()
        policy = configure('one')
        slot = policy / 'slot-0'
        a.mount('reserved')
        b.mount('bypassed')
        with ExitStack() as reads:
            a.read(reads, 'reserved')
            b.read(reads, 'bypassed')
            assert_bypass_reason(a, None)
            assert_bypass_reason(b, 'slots_busy')
            assert_locked(slot, True)
        a.export()
        assert_locked(slot, False)
        # A mount that was denied doesn't change its budget mid-generation.
        with ExitStack() as reads:
            b.read(reads, 'bypassed')
            assert_bypass_reason(b, 'slots_busy')
        b.export()
        b.mount('after-export')
        # Keep the payload resident through owner death. Closing this exact
        # descriptor can then report the disconnected FUSE endpoint.
        reads = ExitStack()
        killed = False
        try:
            b.read(reads, 'reserved')
            assert_bypass_reason(b, None)
            assert_locked(slot, True)
            b.kill()
            killed = True
            assert_locked(slot, False)
        finally:
            try:
                reads.close()
            except OSError as error:
                if not killed or error.errno != errno.ENOTCONN:
                    raise
        a.mount('after-kill')
        with ExitStack() as reads:
            a.read(reads, 'reserved')
        a.export()
        b.mount('recovery')
        with ExitStack() as reads:
            b.read(reads, 'reserved')
        b.export()
        print('one slot: exact bypass, clean return, killed-owner return, exact reopen', flush=True)
        # A complete replacement can substitute both the policy lock and all
        # slot inodes. Retain the original descriptor under the covering mount.
        other_policy = RUNTIME / 'other-policy'
        other_policy.mkdir()
        (other_policy / 'limit').write_text('1\n')
        (other_policy / 'slot-0').touch()
        assert other_policy.stat().st_dev == policy.stat().st_dev
        a.mount('original-policy')
        with ExitStack() as reads, slot.open('rb') as original_slot:
            a.read(reads, 'reserved')
            assert_file_locked(original_slot, True)
            with bind_entry(other_policy, policy):
                b.mount('bind-policy')
                try:
                    with ExitStack() as readers:
                        b.read(readers, 'bypassed')
                        assert_file_locked(original_slot, True)
                        assert_locked(other_policy / 'slot-0', False)
                finally:
                    b.export()
            assert_file_locked(original_slot, True)
        a.export()
        b.mount('policy-restored')
        with ExitStack() as reads:
            b.read(reads, 'reserved')
        b.export()
        print('bound policy directory: exact uncached read; original slot kept and reused', flush=True)
        # Source and target have the same st_dev; the bind still substitutes
        # a different lock inode for the slot already held by the first owner.
        other = RUNTIME / 'other-slot'
        other.touch(exist_ok=False)
        assert other.stat().st_dev == slot.stat().st_dev and other.stat().st_ino != slot.stat().st_ino
        a.mount('original-slot')
        with ExitStack() as reads:
            a.read(reads, 'reserved')
            assert_locked(slot, True)
            with bind_entry(other, slot):
                b.mount('bind-slot')
                try:
                    with ExitStack() as readers:
                        b.read(readers, 'bypassed')
                        assert_locked(slot, False)
                finally:
                    b.export()
            assert_locked(slot, True)
        a.export()
        alternate_limit = RUNTIME / 'other-limit'
        alternate_limit.write_text('1\n')
        with bind_entry(alternate_limit, policy / 'limit'):
            b.mount('bind-limit')
            try:
                with ExitStack() as reads:
                    b.read(reads, 'bypassed')
            finally:
                b.export()
        b.mount('roster-restored')
        with ExitStack() as reads:
            b.read(reads, 'reserved')
        b.export()
        print('bound slot and limit: exact uncached reads; original slot kept and reused', flush=True)
        replacement_runtime = RUNTIME.parent / 'other-tidefs'
        replacement_policy = replacement_runtime / 'cache-ram'
        replacement_policy.mkdir(parents=True)
        (replacement_policy / 'limit').write_text('1\n')
        (replacement_policy / 'slot-0').touch()
        a.mount('original-runtime')
        with ExitStack() as reads, slot.open('rb') as original_slot:
            src = a.read(reads, 'reserved')
            with bind_entry(replacement_runtime, RUNTIME):
                b.mount('bind-runtime')
                try:
                    with ExitStack() as readers:
                        b.read(readers, 'bypassed')
                        src.seek(0)
                        assert src.read() == a.payload
                        assert_file_locked(original_slot, True)
                        assert_locked(replacement_policy / 'slot-0', False)
                finally:
                    b.export()
            a.assert_status('reserved', True)
            assert_file_locked(original_slot, True)
        a.export()
        b.mount('runtime-restored')
        with ExitStack() as reads:
            b.read(reads, 'reserved')
        b.export()
        print('bound runtime directory: exact uncached read; original slot kept and reused', flush=True)
        slot.unlink()
        for case in ('missing', 'invalid', 'zero'):
            (policy / 'limit').unlink()
            policy.rmdir()
            policy = configure(case)
            a.mount(case)
            with ExitStack() as reads:
                a.read(reads, 'bypassed')
                assert_bypass_reason(a, 'policy_disabled' if case == 'zero' else 'policy_error')
            a.export()
        print('missing slot, malformed policy and zero limit: exact uncached reads', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--replacement', choices=['protect', 'insertion-order', 'frequent', 'one-bit', 'chances',
                                                'trim', 'trim-before', 'hot-scan-before', 'hot-scan',
                                                'hot-scan-stats', 'byte-scan', 'byte-scan-before',
                                                'mixed-scan', 'mixed-scan-before',
                                                'mixed-scan-interleaved', 'mixed-scan-interleaved-before',
                                                'mixed-scan-interleaved-old-turn',
                                                'returning', 'returning-before',
                                                'slot-stats', 'slot-fallback', 'slot-fallback-before',
                                                'long-rotation', 'long-rotation-before', 'read-fences', 'read-tickets',
                                                'last-close', 'last-close-before', 'last-close-activity-before',
                                                'file-history-loss', 'file-history-loss-before',
                                                'sparse-rotation', 'sparse-rotation-before'],
                        help='test for the selected eviction victim on a live mount')
    mode.add_argument('--attributes', action='store_true',
                      help='verify that expiring attribute replies releases their inode weight')
    mode.add_argument('--names', action='store_true',
                      help='verify positive and negative name accounting, bypass, and rename')
    mode.add_argument('--strict-negative', action='store_true',
                      help='verify strict missing names reserve no inode weight')
    mode.add_argument('--expired-names', action='store_true',
                      help='release expired positive name charges on an unrelated fill')
    mode.add_argument('--initialize-slots', action='store_true',
                      help='race initial policy publication and use it on live FUSE mounts')
    mode.add_argument('--change-slot-count', action='store_true',
                      help='update the count only when the shared policy has no carrier reservation')
    mode.add_argument('--separate-pools', action='store_true',
                      help='check cache counters and retention on two admitted live Pools')
    mode.add_argument('--siblings', action='store_true',
                      help='verify payload isolation across two datasets in one live Pool')
    mode.add_argument('--sibling-inodes', action='store_true',
                      help='verify inode weight isolation and release across two mounted datasets')
    mode.add_argument('--sibling-inodes-control', dest='sibling_inodes', action='store_const', const='control',
                      help='expect repeated misses on the build before local inode replacement')
    mode.add_argument('--read-window', choices=('reuse', 'control', 'header', 'header-control',
                                                 'interleave', 'interleave-control', 'interleave-layouts',
                                                 'pair', 'pair-control',
                                                 'interior', 'interior-control',
                                                 'turnover', 'turnover-control',
                                                 'adjacent', 'adjacent-control'),
                      help='check repeated partial reads and window invalidation')
    mode.add_argument('--inode-balance', choices=('weighted', 'control', 'alternate', 'alternate-control'),
                      help='check repeated scans at the recent/frequent inode boundary')
    mode.add_argument('--table-charge', choices=('funded', 'control'),
                      help='measure retained table charge and release on a mounted dataset')
    mode.add_argument('--file-pressure', choices=('control', 'reset', 'rotate', 'mixed-control', 'mixed',
                                                 'child-before', 'child', 'history'),
                      help='rotate whole-file reads at the mounted Pool payload limit')
    mode.add_argument('--pool-payload', action='store_true',
                      help='verify the aggregate payload ceiling across three mounted datasets')
    mode.add_argument('--window-pressure', choices=('control', 'funded', 'alternate', 'alternate-control',
                                                   'alternate-before', 'history', 'rotate-before', 'rotate',
                                                   'offsets-control', 'offsets'),
                      help='check repeated partial reads at the mounted Pool payload limit')
    mode.add_argument('--refused-refill', action='store_true',
                      help='keep an occupied working set when a refill would exceed the Pool ceiling')
    mode.add_argument('--inode-refill', choices=('protected', 'control'),
                      help='check inode replacement when FUSE replies share the allowance')
    mode.add_argument('--snapshot-ram', choices=('shared', 'control', 'cell', 'whole-control'),
                      help='check shared host admission for read-only snapshot mounts')
    mode.add_argument('--rebuild-ram', choices=('shared', 'control'),
                      help='check host cache admission while a mirror is degraded')
    mode.add_argument('--strict-root-remount', choices=('preserved', 'control'),
                      help='check payload retention and host RAM across a strict root remount')
    mode.add_argument('--joined-root-credit', choices=('released-rw', 'released-ro', 'control-rw', 'control-ro'),
                      help='check inode credit after joining one root mount with a live sibling')
    mode.add_argument('--rollback-observations', choices=('bounded', 'below-limit', 'control'),
                      help='check live rollback below or above the FUSE observation limit')
    args = parser.parse_args()
    if args.initialize_slots:
        require_private_runtime()
        initialize_slots(args.cli.resolve(strict=True), args.scratch.resolve(strict=True))
        raise SystemExit(0)
    if args.change_slot_count:
        require_private_runtime()
        change_slot_count(args.cli.resolve(strict=True), args.scratch.resolve(strict=True))
        raise SystemExit(0)
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True),
         args.replacement, args.attributes, args.names, args.siblings, args.sibling_inodes,
         args.pool_payload, args.refused_refill, args.expired_names, args.strict_negative,
         args.rollback_observations, args.inode_refill, args.snapshot_ram,
         args.strict_root_remount, args.rebuild_ram, args.table_charge, args.inode_balance, args.read_window,
         args.window_pressure, args.separate_pools, args.joined_root_credit, args.file_pressure)
