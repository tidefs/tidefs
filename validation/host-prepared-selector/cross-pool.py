#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare shared capacity on real FUSE reads and raw singleton barriers."""
from concurrent.futures import ThreadPoolExecutor
import contextlib
import ctypes
import errno
import fcntl
import hashlib
import mmap
import os
import signal
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

bin_dir, scratch = map(Path, sys.argv[1:3])
write_workers, read_workers = map(int, sys.argv[3:5])
assert len(sys.argv) in (5, 6)
saturation = sys.argv[5:] == ['saturation']
custody = sys.argv[5:] == ['queued-custody']
reserve_case = os.environ.get('TIDEFS_TEST_COHORT_RESERVE')
retry = sys.argv[5:] == ['reserved-retry']
selector_case = sys.argv[5] if len(sys.argv) == 6 and sys.argv[5] in (
    'selector-shared', 'selector-protected', 'selector-fault') else None
protected = selector_case in ('selector-protected', 'selector-fault')
prefix = saturation or custody or retry or selector_case or sys.argv[5:] == ['prefix']
assert prefix or len(sys.argv) == 5
assert not (retry or selector_case) or ((write_workers, read_workers) == (2, 2) and reserve_case)
assert not (saturation or custody) or (write_workers, read_workers) == (1, 2)
assert (write_workers, read_workers) in (((1, 2), (2, 1), (2, 2)) if prefix else ((1, 0), (2, 1), (2, 2)))
assert os.geteuid() == 0 and scratch.is_mount()
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
cli = bin_dir / 'tidefsctl'
edit_at = (128 << 10) + 4096


def command(*args):
    return sp.check_output(args, text=True, timeout=20).strip()


def until(check, timeout=6):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(.005)
    raise AssertionError(f'not ready after {timeout} seconds')


def mounted(path):
    return any(row.split()[4] == str(path) for row in Path('/proc/self/mountinfo').read_text().splitlines())


def stop(process):
    if process.poll() is None:
        process.kill()
        process.wait(timeout=5)


def pending(future, sec=.075):
    until(lambda: future.running())
    time.sleep(sec)
    assert not future.done(), future.exception() if future.done() else None


class Pool:
    def __init__(self, base, slot, stack):
        self.slot = slot
        self.root = base / slot
        self.root.mkdir()
        self.name = f'{base.name}_{slot}'
        self.mountpoint = self.root / 'mnt'
        self.mountpoint.mkdir()
        image = self.root / 'member'
        with image.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, (96 if saturation else 512) << 20)
            os.fsync(f.fileno())
        self.disk = Path(command('losetup', '--find', '--show', image))
        dev = self.disk.stat().st_rdev

        def detach():
            assert self.disk.stat().st_rdev == dev and not mounted(self.mountpoint)
            assert command('losetup', '-n', '-O', 'BACK-FILE', self.disk).endswith(f'/{base.name}/{slot}/member')
            command('losetup', '-d', self.disk)
        stack.callback(detach)
        self.beacon_write = self.root / 'write-held'
        self.release_write = self.root / 'write-release'
        self.beacon_read = self.root / 'read-held'
        self.release_read = self.root / 'read-release'
        self.clean = hashlib.shake_256(f'{slot}:committed'.encode()).digest(256 << 10)
        self.dirty = hashlib.shake_256(f'{slot}:successor'.encode()).digest(16 << 10)
        self.before = hashlib.shake_256(f'{slot}:predecessor'.encode()).digest(256 << 10) if prefix else b''
        self.owner = None
        self.read_fd = self.write_fd = None
        for attempt in range(10):
            create = sp.run([cli, 'pool', 'create', '--no-mount', self.name, '--devices', self.disk],
                            capture_output=True, text=True, timeout=20)
            if create.returncode == 0:
                break
            # Loop activation triggers a brief independent device probe.
            assert attempt < 9 and 'is locked by another holder' in create.stderr, create.stderr
            time.sleep(.15)

    def import_args(self):
        return [cli, 'pool', 'import', self.name, '--foreground', '--devices', self.disk,
                '--mountpoint', self.mountpoint, '-o', 'noatime']

    def mount(self, endpoint=None, *, read_only=True):
        args = self.import_args()
        env = os.environ.copy()
        if endpoint is None:
            if read_only:
                args.append('--read-only')
        else:
            env.update(TIDEFS_EXPERIMENT_HOST_SELECTOR=str(endpoint),
                       TIDEFS_EXPERIMENT_PARK_SELECTOR='1', TIDEFS_EXPERIMENT_HOST_READ=str(endpoint))
            if prefix:
                env.update(TIDEFS_EXPERIMENT_SMALL_MAP='1', TIDEFS_EXPERIMENT_MAPPING_FUSED='1',
                           TIDEFS_EXPERIMENT_MAPPING_RECEIPT_WINDOW='1', TIDEFS_EXPERIMENT_MAPPING_ONE_READ='1',
                           TIDEFS_EXPERIMENT_HOST_MAPPING_PREPARE='1', TIDEFS_EXPERIMENT_HOST_READ_PAGES='1',
                           TIDEFS_EXPERIMENT_MAPPING_PHASES='1')
        if endpoint is not None and reserve_case:
            env['TIDEFS_EXPERIMENT_HOST_WRITE_RESERVE'] = '1'
        log = self.root / ('cold.log' if endpoint is None else 'live.log')
        with log.open('ab') as f:
            self.owner = sp.Popen(args, env=env, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
        until(lambda: self.owner.poll() is not None or mounted(self.mountpoint), timeout=12)
        assert self.owner.poll() is None, log.read_text()

    def seed(self):
        if prefix:
            with (self.mountpoint / 'dirty').open('xb', buffering=0) as f:
                assert f.write(self.before) == len(self.before)
                os.fsync(f.fileno())
        with (self.mountpoint / 'committed').open('xb', buffering=0) as f:
            assert f.write(self.clean) == len(self.clean)
            os.fsync(f.fileno())
        if not prefix:
            (self.mountpoint / 'dirty').touch(exist_ok=False)
        fd = os.open(self.mountpoint, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        if prefix:
            command(cli, 'snapshot', 'create', f'{self.name}@before')
    def open_edit(self):
        self.write_fd = os.open(self.mountpoint / 'dirty', os.O_RDWR)
        if not prefix:
            assert os.write(self.write_fd, self.dirty) == len(self.dirty)
        if not prefix:
            self.open_read()
        self.previous = self.choices()

    def open_read(self):
        self.read_fd = os.open(self.mountpoint / 'committed', os.O_RDONLY | os.O_DIRECT)

    def warm_read(self):
        with mmap.mmap(-1, 4096) as page:
            assert os.preadv(self.read_fd, (page,), 4096) == 4096
            assert bytes(page) == self.clean[4096:8192]

    def stage_edit(self):
        replacement = self.dirty[:4096]
        assert os.pwrite(self.write_fd, replacement, edit_at) == len(replacement)
        self.dirty = self.before[:edit_at] + replacement + self.before[edit_at + len(replacement):]

    def choices(self):
        with self.disk.open('rb', buffering=0) as fd:
            return tuple(os.pread(fd.fileno(), 216, offset) for offset in (282624, 286720, 290816))

    def read_page(self):
        with mmap.mmap(-1, 4096) as page:
            if prefix:
                libc = ctypes.CDLL(None, use_errno=True)
                read = libc.pread
                read.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int64]
                read.restype = ctypes.c_ssize_t
                aligned = ctypes.c_char.from_buffer(page)
                count = read(self.read_fd, ctypes.addressof(aligned), 4096, 8192)
                del aligned
                if count < 0:
                    raise OSError(ctypes.get_errno(), 'direct probe')
            else:
                count = os.preadv(self.read_fd, (page,), 8192)
            return bytes(page[:count])

    def check_page(self, future):
        assert future.result(timeout=3) == self.clean[8192:12288]

    def seal(self):
        self.selected = self.choices()
        assert self.selected[0] == self.selected[1] == self.selected[2] != self.previous[0]

    def close_fds(self):
        for field in ('read_fd', 'write_fd'):
            fd = getattr(self, field)
            if fd is not None:
                setattr(self, field, None)
                os.close(fd)

    def export(self):
        self.close_fds()
        command(cli, 'pool', 'export', self.name)
        assert self.owner.wait(timeout=12) == 0 and not mounted(self.mountpoint)
        self.owner = None

    def verify_snapshot(self):
        log = self.root / 'snapshot.log'
        with log.open('xb') as f:
            self.owner = sp.Popen([cli, 'snapshot', 'export', f'{self.name}@before', self.mountpoint,
                                   '--devices', self.disk], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
        until(lambda: self.owner.poll() is not None or mounted(self.mountpoint), timeout=12)
        assert self.owner.poll() is None, log.read_text()
        assert os.statvfs(self.mountpoint).f_flag & os.ST_RDONLY
        assert (self.mountpoint / 'dirty').read_bytes() == self.before
        assert (self.mountpoint / 'committed').read_bytes() == self.clean
        command('umount', '--no-canonicalize', self.mountpoint)
        assert self.owner.wait(timeout=12) == 0
        self.owner = None

    def cleanup(self):
        if self.owner is not None:
            stop(self.owner)
        if mounted(self.mountpoint):
            command('umount', '--lazy', '--no-canonicalize', self.mountpoint)
        for field in ('read_fd', 'write_fd'):
            fd = getattr(self, field)
            if fd is not None:
                setattr(self, field, None)
                try:
                    os.close(fd)
                except OSError as error:
                    if error.errno not in (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO):
                        raise


def live_posts(owner):
    # The fixture has no other connected seqpacket clients in each owner.
    # Check actual connected descriptors, excluding its STREAM admin socket.
    sockets = set()
    for link in Path(f'/proc/{owner.pid}/fd').iterdir():
        try:
            if (target := os.readlink(link)).startswith('socket:['):
                sockets.add(target[8:-1])
        except FileNotFoundError:
            continue  # Another request just closed.
    return {row[6] for line in Path('/proc/net/unix').read_text().splitlines()[1:]
            if len(row := line.split()) >= 7 and row[4:6] == ['0005', '03'] and row[6] in sockets}


def events(trace, lane=None, slot=None):
    if not trace.exists():
        return []
    rows = [line.split() for line in trace.read_text().splitlines()]
    return [r for r in rows if (lane is None or lane == r[0]) and (slot is None or slot == r[1])]


def verify_shared_prefix(a, b, writer, reader, trace, group):
    sync_a = group.submit(os.fsync, a.write_fd)
    until(lambda: a.beacon_write.is_file() or sync_a.done())
    assert a.beacon_write.is_file(), sync_a.result()
    a_post, = live_posts(a.owner)
    assert a.choices()[:2] == a.previous[:2] and a.choices()[2] != a.previous[2]
    sync_b = group.submit(os.fsync, b.write_fd)
    b_post, = until(lambda: live_posts(b.owner))
    assert a_post != b_post
    if write_workers == 1:
        pending(sync_b)
        assert not b.beacon_write.exists() and not events(trace, 'P', 'B')
        assert b.choices() == b.previous and live_posts(b.owner) == {b_post}
        print('one WRITE worker: Pool B posted prepare but wrote neither prefix nor witness while A held', flush=True)
    else:
        until(b.beacon_write.is_file)
        assert b.choices()[:2] == b.previous[:2] and b.choices()[2] != b.previous[2]
        print('two WRITE workers: both Pools reached their prepared append without changing normal selectors', flush=True)

    read_a = group.submit(a.read_page)
    until(lambda: a.beacon_read.is_file() or read_a.done())
    assert a.beacon_read.is_file(), read_a.result()[:16]
    assert not read_a.done() and not sync_a.done() and not sync_b.done()
    read_b = group.submit(b.read_page)
    if read_workers == 1:
        b_read, = until(lambda: live_posts(b.owner) - {b_post})
        pending(read_b)
        assert live_posts(b.owner) == {b_post, b_read} and not events(trace, 'R', 'B')
        print('one READ worker: Pool B posted but made no member read while A held', flush=True)
    else:
        b.check_page(read_b)
        assert not read_a.done()
        print('two READ workers: Pool B returned exact bytes while A held its READ worker', flush=True)
    a.release_read.touch(exist_ok=False)
    a.check_page(read_a)
    b.check_page(read_b)
    assert not sync_a.done() and not sync_b.done()
    reads = [events(trace, 'R', pool.slot) for pool in (a, b)]
    for rows in reads:
        assert [row[5:7] for row in rows] == [['96', '96'], ['4096', '4096']], rows
        assert all(int(row[2]) == reader.pid for row in rows), rows
    assert (reads[0][1][3] == reads[1][1][3]) == (read_workers == 1)

    if write_workers == 1:
        a.release_write.touch(exist_ok=False)
        until(b.beacon_write.is_file)
        assert not sync_b.done() and b.choices()[:2] == b.previous[:2]
        b.release_write.touch(exist_ok=False)
    else:
        b.release_write.touch(exist_ok=False)
        sync_b.result(timeout=6)
        b.seal()
        assert not sync_a.done() and a.choices()[:2] == a.previous[:2]
        print('Pool B fsync succeeded while A still held prepare on the same host service', flush=True)
        a.release_write.touch(exist_ok=False)
    for pool, fsync in ((a, sync_a), (b, sync_b)):
        fsync.result(timeout=6)
        pool.seal()
        writes = events(trace, 'W', pool.slot)
        assert len(writes) == 2 and all(int(row[2]) == writer.pid and row[5:7] == ['216', '216'] for row in writes), writes
    appends = [events(trace, 'P', pool.slot) for pool in (a, b)]
    for (row,) in appends:
        assert int(row[2]) == writer.pid and row[5] == row[6], row
    assert (appends[0][0][3] == appends[1][0][3]) == (write_workers == 1)


def sync_error(future):
    try:
        future.result(timeout=3)
    except OSError as error:
        return error.errno
    raise AssertionError('expected fsync refusal')


def start_held_prefix(pool, group):
    future = group.submit(os.fsync, pool.write_fd)
    until(lambda: pool.beacon_write.is_file() or future.done())
    assert pool.beacon_write.is_file(), future.result()
    assert pool.choices()[:2] == pool.previous[:2]
    return future


def verify_queued_custody(a, b, writer, endpoint, trace, group):
    sync_a = start_held_prefix(a, group)
    sync_b = group.submit(os.fsync, b.write_fd)
    until(lambda: sync_b.done() or live_posts(b.owner))
    assert not sync_b.done() and b.choices() == b.previous and not events(trace, 'P', 'B')
    if reserve_case:
        assert occupied_slots(endpoint) == 2
    line, = (line for line in (b.root / 'live.log').read_text().splitlines() if 'pool uuid:' in line)
    claim = Path('/run/tidefs/import') / line.split()[-1]
    with claim.open('rb') as exact_claim:
        def available():
            try:
                fcntl.flock(exact_claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return False
            fcntl.flock(exact_claim, fcntl.LOCK_UN)
            return True

        stop(b.owner)
        assert b.owner.returncode == -9 and not b.beacon_write.exists()
        assert not available() and b.choices() == b.previous
        if reserve_case:
            assert occupied_slots(endpoint) == 2
            print('both credits still charged after queued owner death', flush=True)
        replacement = b.root / 'replacement'
        replacement.mkdir()
        args = [cli, 'pool', 'import', b.name, '--foreground', '--devices', b.disk,
                '--mountpoint', replacement, '-o', 'noatime', '--read-only']
        start = time.monotonic()
        attempt = sp.run(args, capture_output=True, text=True, timeout=8)
        assert attempt.returncode and 'still has delegated member I/O in flight' in attempt.stderr, attempt.stderr
        assert not mounted(replacement) and not available() and b.choices() == b.previous
        print(f'dead queued owner B retained exact import custody; replacement refused in {time.monotonic() - start:.3f}s', flush=True)
        a.release_write.touch(exist_ok=False)
        until(b.beacon_write.is_file, timeout=12)
        assert b.choices()[:2] == b.previous[:2] and b.choices()[2] != b.previous[2]
        assert all(int(row[2]) == writer.pid for row in events(trace, 'P', 'B'))
        assert not available()
        if reserve_case:
            assert occupied_slots(endpoint) >= 1
        b.release_write.touch(exist_ok=False)
        until(available, timeout=12)
        print('queued B prefix became terminal and released its exact import claim', flush=True)

    try:
        sync_a.result(timeout=10)
    except OSError as error:
        assert error.errno == errno.EIO and a.choices()[:2] == a.previous[:2]
        a.cleanup()
        a_should_recover = a.before
    else:
        a.seal()
        a.export()
        a_should_recover = a.dirty
    assert writer.poll() is None and not events(trace, 'W', 'B')
    if reserve_case:
        assert occupied_slots(endpoint) == 0
        print('all credits returned after terminal cleanup', flush=True)
    b.cleanup()
    assert sync_error(sync_b) in (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO)
    verify_cold(a, a_should_recover, stopped=a_should_recover == a.before)
    verify_cold(b, b.before, stopped=True)
    print('exact cold files and snapshots after queued owner death', flush=True)


def verify_cold(pool, body, *, stopped=False):
    pool.mount()
    assert sorted(p.name for p in pool.mountpoint.iterdir()) == ['committed', 'dirty']
    assert (pool.mountpoint / 'committed').read_bytes() == pool.clean
    assert (pool.mountpoint / 'dirty').read_bytes() == body
    pool.export()
    if stopped:
        # Read-only recovery preserves the ACTIVE labels. Reopen normally
        # and export before using the offline snapshot inspector.
        pool.mount(read_only=False)
        assert (pool.mountpoint / 'dirty').read_bytes() == body
        assert (pool.mountpoint / 'committed').read_bytes() == pool.clean
        pool.export()
    pool.verify_snapshot()


def verify_write_saturation(pools, writer, reader, trace, group):
    a, b = pools[:2]
    sync_a = start_held_prefix(a, group)
    attempts = {}
    for pool in pools[1:]:
        future = group.submit(os.fsync, pool.write_fd)
        until(lambda: future.done() or live_posts(pool.owner))
        assert pool.choices() == pool.previous
        if future.done():
            refused = pool
            failure = sync_error(future)
            break
        attempts[pool] = future
    else:
        raise AssertionError('no refusal observed with one blocked worker and ten other mounted Pools')
    assert len(attempts) == 9 and refused is pools[-1] and failure == errno.EIO
    assert not live_posts(refused.owner) and not sync_a.done()
    print(f'WRITE saturation: 1 running, {len(attempts)} queued, {refused.slot} fsync errno={failure}', flush=True)

    b.check_page(group.submit(b.read_page))
    rows = events(trace, 'R', 'B')
    assert [row[5:7] for row in rows] == [['96', '96'], ['4096', '4096']], rows
    assert all(int(row[2]) == reader.pid for row in rows)
    assert not sync_a.done() and not any(f.done() for f in attempts.values())
    print('host READ returned exact disjoint bytes while WRITE was full', flush=True)

    a.release_write.touch(exist_ok=False)
    until(b.beacon_write.is_file)
    b.release_write.touch(exist_ok=False)
    for pool, future in [(a, sync_a), *attempts.items()]:
        future.result(timeout=10)
        pool.seal()
    assert writer.poll() is None and refused.choices() == refused.previous
    assert sync_error(group.submit(os.fsync, refused.write_fd)) == errno.EIO
    assert refused.choices() == refused.previous
    print(f'{refused.slot} retry after the queue drained: EIO, no selection', flush=True)
    refused.cleanup()
    for pool in pools:
        if pool is not refused:
            pool.export()
        verify_cold(pool, pool.before if pool is refused else pool.dirty, stopped=pool is refused)
    print(f'exact cold files and snapshots for all {len(pools)} Pools', flush=True)


def occupied_slots(endpoint):
    count = 0
    for path in (endpoint / 'write-credits').iterdir():
        with path.open('rb') as slot:
            try:
                fcntl.flock(slot, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                count += 1
    return count


def verify_reserved_retry(pools, endpoint, reader, trace, group):
    a, b, c = pools
    sync_a = start_held_prefix(a, group)
    sync_b = start_held_prefix(b, group)
    assert occupied_slots(endpoint) == 2
    before = c.choices()
    log = c.root / 'live.log'
    phase = 'TIDEFS_MAPPING_PHASE read_changed_chunk '
    count = log.read_text().count(phase)
    for _ in range(2):
        assert sync_error(group.submit(os.fsync, c.write_fd)) == errno.EAGAIN
        assert c.choices() == before and not live_posts(c.owner)
        assert log.read_text().count(phase) == count
    assert not sync_a.done() and not sync_b.done() and occupied_slots(endpoint) == 2
    print('both credits held: third Pool got EAGAIN before materialization, twice', flush=True)
    b.check_page(group.submit(b.read_page))
    rows = events(trace, 'R', 'B')
    assert [row[5:7] for row in rows] == [['96', '96'], ['4096', '4096']], rows
    assert all(int(row[2]) == reader.pid for row in rows)
    print('separate host READ returned the exact 4096 bytes while both credits were held', flush=True)
    b.release_write.touch(exist_ok=False)
    sync_b.result(timeout=12)
    b.seal()
    assert not sync_a.done() and occupied_slots(endpoint) == 1
    group.submit(os.fsync, c.write_fd).result(timeout=12)
    assert log.read_text().count(phase) == count + 1
    c.seal()
    assert not sync_a.done() and occupied_slots(endpoint) == 1
    print('same descriptor synced its accepted bytes after one credit returned; first Pool still held', flush=True)
    a.release_write.touch(exist_ok=False)
    sync_a.result(timeout=10)
    a.seal()
    assert occupied_slots(endpoint) == 0
    for pool in pools:
        pool.export()
        verify_cold(pool, pool.dirty)
    print('exact cold successors and retained snapshots on all three Pools', flush=True)


def verify_selector_service(pools, endpoint, reader, writer, trace, group):
    a, b, c = pools
    sync_c = start_held_prefix(c, group)
    assert c.choices()[2] != c.previous[2] and not events(trace, 'W', 'C')
    prepared_c, = events(trace, 'P', 'C')
    assert int(prepared_c[2]) == writer.pid and prepared_c[5] == prepared_c[6]
    # Stop only the disposable owner before its prefix provider can reply.
    # Free the worker to take A/B; C cannot post its selector until resumed.
    c.owner.send_signal(signal.SIGSTOP)
    until(lambda: '\nState:\tT' in Path(f'/proc/{c.owner.pid}/status').read_text())
    c.release_write.touch(exist_ok=False)
    sync_a = start_held_prefix(a, group)
    if protected:
        sync_b = group.submit(os.fsync, b.write_fd)
        until(lambda: sync_b.done() or live_posts(b.owner))
        assert not sync_b.done() and not events(trace, 'P', 'B')
    else:
        sync_b = start_held_prefix(b, group)
        assert events(trace, 'P', 'A')[0][3] != events(trace, 'P', 'B')[0][3]
    assert occupied_slots(endpoint) == 3
    b.check_page(group.submit(b.read_page))
    rows = events(trace, 'R', 'B')
    assert [row[5:7] for row in rows] == [['96', '96'], ['4096', '4096']], rows
    assert all(int(row[2]) == reader.pid for row in rows)
    assert not sync_a.done() and not sync_b.done()

    c.owner.send_signal(signal.SIGCONT)
    if protected:
        if selector_case == 'selector-fault':
            assert sync_error(sync_c) == errno.EIO
            assert sync_error(group.submit(os.fsync, c.write_fd)) == errno.EIO
            assert c.choices()[:2] == c.previous[:2] and c.choices()[2] != c.previous[2]
            fault, = events(trace, 'F', 'C')
            assert int(fault[2]) == writer.pid and fault[3] != events(trace, 'P', 'A')[0][3]
            assert not events(trace, 'W', 'C')
            expected_c = c.before
            print('protected selector failed before a normal copy; live owner stayed fenced', flush=True)
        else:
            sync_c.result(timeout=6)
            c.seal()
            writes = events(trace, 'W', 'C')
            assert len(writes) == 2 and all(int(row[2]) == writer.pid and row[3] != events(trace, 'P', 'A')[0][3]
                                            and row[5:7] == ['216', '216'] for row in writes), writes
            expected_c = c.dirty
            print('protected selector acknowledged C while A held the prefix worker and B queued', flush=True)
        assert not sync_a.done() and not sync_b.done() and not events(trace, 'P', 'B')
        assert a.choices()[:2] == a.previous[:2] and b.choices() == b.previous
        assert occupied_slots(endpoint) == 2
        # No close or export may stand in for C's selected result.
        stop(c.owner)
    else:
        until(lambda: sync_c.done() or live_posts(c.owner))
        assert not sync_c.done(), sync_c.result()
        pending(sync_c, sec=.25)
        assert c.choices()[:2] == c.previous[:2] and c.choices()[2] != c.previous[2]
        assert not events(trace, 'W', 'C') and not sync_a.done() and not sync_b.done()
        print('shared workers: prepared C queued with unchanged normals while A and B held both workers', flush=True)

    a.release_write.touch(exist_ok=False)
    if protected:
        until(b.beacon_write.is_file)
        assert b.choices()[:2] == b.previous[:2] and not sync_b.done()
    else:
        sync_c.result(timeout=6)
        c.seal()
        assert not sync_b.done() and len(events(trace, 'W', 'C')) == 2
        print('shared workers: C acknowledged only after A released a worker', flush=True)
        expected_c = c.dirty
    b.release_write.touch(exist_ok=False)
    for pool, future in ((a, sync_a), (b, sync_b)):
        future.result(timeout=6)
        pool.seal()
    assert occupied_slots(endpoint) == 0
    if protected:
        c.cleanup()
    else:
        c.export()
    for pool in (a, b):
        pool.export()
        verify_cold(pool, pool.dirty)
    verify_cold(c, expected_c, stopped=protected)
    print('all three exact cold files and snapshots verified', flush=True)


with tempfile.TemporaryDirectory(prefix='qac', dir=scratch) as area, contextlib.ExitStack() as lifetime:
    root = Path(area)
    pools = []
    for slot in 'ABCDEFGHIJK' if saturation else 'ABC' if retry or selector_case else 'AB':
        pool = Pool(root, slot, lifetime)
        lifetime.callback(pool.cleanup)
        pools.append(pool)
    a, b = pools[:2]
    endpoint = root / 'service'
    endpoint.mkdir(mode=0o700)
    arm = root / 'arm'
    trace = root / 'transfers'
    env = dict(os.environ, LD_PRELOAD=str(bin_dir / 'hold.so'),
               TIDEFS_TEST_COHORT_HOLD_LOOPS='4500' if custody else '1200' if saturation or selector_case else '800',
               TIDEFS_TEST_COHORT_A=str(a.disk), TIDEFS_TEST_COHORT_B=str(b.disk),
               TIDEFS_TEST_COHORT_TRACE=str(trace), TIDEFS_TEST_COHORT_ARM=str(arm),
               TIDEFS_TEST_COHORT_A_WRITE=str(a.beacon_write), TIDEFS_TEST_COHORT_B_WRITE=str(b.beacon_write),
               TIDEFS_TEST_COHORT_A_WRITE_RELEASE=str(a.release_write), TIDEFS_TEST_COHORT_B_WRITE_RELEASE=str(b.release_write),
               TIDEFS_TEST_COHORT_A_READ=str(a.beacon_read), TIDEFS_TEST_COHORT_A_READ_RELEASE=str(a.release_read))
    if prefix:
        env['TIDEFS_TEST_COHORT_PREFIX'] = '1'
    if reserve_case:
        env['TIDEFS_EXPERIMENT_HOST_WRITE_ADMISSION'] = reserve_case
    if selector_case:
        env.update(TIDEFS_TEST_COHORT_SELECTOR=str(pools[2].disk),
                   TIDEFS_TEST_COHORT_SELECTOR_READY=str(pools[2].beacon_write),
                   TIDEFS_TEST_COHORT_SELECTOR_GO=str(pools[2].release_write))
    if protected:
        env['TIDEFS_EXPERIMENT_HOST_WRITE_PROTECT_SELECTOR'] = '1'
    if selector_case == 'selector-fault':
        env['TIDEFS_TEST_COHORT_SELECTOR_FAULT'] = '1'
    writer = sp.Popen([bin_dir / 'tidefs-host-selector', endpoint, str(write_workers)], env=env)
    lifetime.callback(stop, writer)
    until(lambda: (endpoint / 'write').is_socket())
    if reserve_case:
        until(lambda: (endpoint / 'write-prefix').is_socket())
        assert len(list((endpoint / 'write-credits').iterdir())) == (3 if selector_case else 2)
    reader = None
    if read_workers:
        reader = sp.Popen([bin_dir / 'tidefs-host-selector', '--read', endpoint, str(read_workers)], env=env)
        lifetime.callback(stop, reader)
        until(lambda: (endpoint / 'read').is_socket())
    try:
        for pool in pools:
            pool.mount(endpoint)
            pool.seed()
        for pool in pools:
            pool.open_edit()
        if prefix:
            for pool in pools:
                pool.stage_edit()
            for pool in (a, b):
                pool.open_read()
                pool.warm_read()
        if prefix:
            for pool in (a, b):
                assert len(events(trace, 'R', pool.slot)) == 4, events(trace, 'R', pool.slot)
            trace.unlink()
        assert a.owner.pid != b.owner.pid and a.disk.stat().st_rdev != b.disk.stat().st_rdev
        print(f'owners A={a.owner.pid} B={b.owner.pid}; shared WRITE={writer.pid}/{write_workers}; '
              f'READ={reader.pid if reader else "off"}/{read_workers}', flush=True)
        for pool in pools:
            until(lambda: not live_posts(pool.owner))
        group = ThreadPoolExecutor(max_workers=len(pools) + 2)
        try:
            arm.touch(exist_ok=False)
            if selector_case:
                verify_selector_service(pools, endpoint, reader, writer, trace, group)
                sys.exit(0)
            if retry:
                verify_reserved_retry(pools, endpoint, reader, trace, group)
                sys.exit(0)
            if saturation:
                verify_write_saturation(pools, writer, reader, trace, group)
                sys.exit(0)
            if custody:
                verify_queued_custody(a, b, writer, endpoint, trace, group)
                sys.exit(0)
            if prefix:
                verify_shared_prefix(a, b, writer, reader, trace, group)
            else:
                sync_a = group.submit(os.fsync, a.write_fd)
                until(a.beacon_write.is_file)
                a.seal()
                a_write, = live_posts(a.owner)
                sync_b = group.submit(os.fsync, b.write_fd)
                if write_workers == 1:
                    b_write, = until(lambda: live_posts(b.owner))
                    assert a_write != b_write
                    pending(sync_b)
                    assert live_posts(b.owner) == {b_write}
                    assert not b.beacon_write.exists() and not events(trace, 'W', 'B')
                    assert b.choices()[:2] == b.previous[:2] and not sync_a.done()
                    print('one WRITE worker: Pool B queued on the common socket while A held both copies', flush=True)
                    a.release_write.touch(exist_ok=False)
                until(b.beacon_write.is_file)
                b.seal()
                if read_workers:
                    assert not sync_a.done() and not sync_b.done()
                    print('two WRITE workers: both Pools reached their held selector and neither fsync replied', flush=True)
                    b_write, = live_posts(b.owner)
                    assert b_write != a_write
                    read_a = group.submit(a.read_page)
                    until(a.beacon_read.is_file, timeout=1.5)
                    assert len(events(trace, 'R', 'A')) == 3 and not read_a.done()
                    read_b = group.submit(b.read_page)
                    if read_workers == 1:
                        b_read, = until(lambda: live_posts(b.owner) - {b_write}, timeout=1)
                        pending(read_b)
                        assert live_posts(b.owner) == {b_write, b_read}
                        assert not events(trace, 'R', 'B') and not read_a.done()
                        print('one READ worker: Pool B queued on the common socket with no B member read', flush=True)
                    else:
                        b.check_page(read_b)
                        assert len(events(trace, 'R', 'B')) == 4 and len(events(trace, 'R', 'A')) == 3
                        assert not read_a.done()
                        print('two READ workers: Pool B received exact bytes while A stayed held', flush=True)
                    assert not sync_a.done() and not sync_b.done()
                    assert a.choices() == a.selected and b.choices() == b.selected
                    a.release_read.touch(exist_ok=False)
                    a.check_page(read_a)
                    b.check_page(read_b)
                    assert not sync_a.done() and not sync_b.done()
                    a_reads, b_reads = (events(trace, 'R', pool.slot) for pool in (a, b))
                    for rows in (a_reads, b_reads):
                        assert len(rows) == 4 and all(int(row[2]) == reader.pid and row[5] == row[6] for row in rows), rows
                    if read_workers == 1:
                        assert {row[3] for row in a_reads + b_reads} == {a_reads[2][3]}
                    else:
                        # No B operation ran on A's held worker: B had already replied.
                        assert a_reads[2][3] not in {row[3] for row in b_reads}
                if write_workers == 1:
                    sync_a.result(timeout=6)
                    assert not sync_b.done() and b.choices() == b.selected
                    b.release_write.touch(exist_ok=False)
                    sync_b.result(timeout=6)
                else:
                    # Independent publication: let B finish while A remains
                    # held on a different worker in the same WRITE process.
                    b.release_write.touch(exist_ok=False)
                    sync_b.result(timeout=6)
                    assert not sync_a.done() and a.choices() == a.selected
                    print('Pool B fsync succeeded while Pool A still held its WRITE worker', flush=True)
                    a.release_write.touch(exist_ok=False)
                    sync_a.result(timeout=6)
                first_writes = [events(trace, 'W', pool.slot)[:2] for pool in (a, b)]
                assert all(len(rows) == 2 and all(int(row[2]) == writer.pid and row[5:7] == ['216', '216'] for row in rows)
                           for rows in first_writes)
                write_tids = [{row[3] for row in rows} for rows in first_writes]
                assert all(len(tids) == 1 for tids in write_tids)
                assert (write_tids[0] == write_tids[1]) == (write_workers == 1)
        finally:
            arm.unlink(missing_ok=True)
            if selector_case and pools[2].owner is not None:
                pools[2].owner.send_signal(signal.SIGCONT)
            for path in (a.release_read, *(pool.release_write for pool in pools)):
                path.touch(exist_ok=True)
            group.shutdown(wait=True)
        for pool in (a, b):
            pool.export()
        for pool in (a, b):
            pool.mount()
            assert sorted(p.name for p in pool.mountpoint.iterdir()) == ['committed', 'dirty']
            assert (pool.mountpoint / 'committed').read_bytes() == pool.clean
            assert (pool.mountpoint / 'dirty').read_bytes() == pool.dirty
            pool.export()
        if prefix:
            for pool in (a, b):
                pool.verify_snapshot()
        print('both Pools recovered their own exact namespace and file bytes' + (' and retained snapshots' if prefix else ''), flush=True)
    except Exception:
        for pool in pools:
            for log in pool.root.glob('*.log'):
                print(f'{pool.slot} {log.name}:\n{log.read_text()}', file=sys.stderr)
        raise
    finally:
        if trace.exists():
            print('member trace: lane Pool PID TID offset count returned\n' + trace.read_text(), flush=True)
