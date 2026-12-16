#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare shared capacity on real FUSE reads and raw singleton barriers."""
from concurrent.futures import ThreadPoolExecutor
import contextlib
import errno
import hashlib
import mmap
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

bin_dir, scratch = map(Path, sys.argv[1:3])
write_workers, read_workers = map(int, sys.argv[3:5])
assert (write_workers, read_workers) in ((1, 0), (2, 1), (2, 2))
assert os.geteuid() == 0 and scratch.is_mount()
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
cli = bin_dir / 'tidefsctl'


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
            os.posix_fallocate(f.fileno(), 0, 512 << 20)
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

    def mount(self, endpoint=None):
        args = [cli, 'pool', 'import', self.name, '--foreground', '--devices', self.disk,
                '--mountpoint', self.mountpoint, '-o', 'noatime']
        env = os.environ.copy()
        if endpoint is None:
            args.append('--read-only')
        else:
            env.update(TIDEFS_EXPERIMENT_HOST_SELECTOR=str(endpoint),
                       TIDEFS_EXPERIMENT_PARK_SELECTOR='1', TIDEFS_EXPERIMENT_HOST_READ=str(endpoint))
        log = self.root / ('cold.log' if endpoint is None else 'live.log')
        with log.open('xb') as f:
            self.owner = sp.Popen(args, env=env, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
        until(lambda: self.owner.poll() is not None or mounted(self.mountpoint), timeout=12)
        assert self.owner.poll() is None, log.read_text()

    def seed(self):
        with (self.mountpoint / 'committed').open('xb', buffering=0) as f:
            assert f.write(self.clean) == len(self.clean)
            os.fsync(f.fileno())
        (self.mountpoint / 'dirty').touch(exist_ok=False)
        fd = os.open(self.mountpoint, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        self.write_fd = os.open(self.mountpoint / 'dirty', os.O_RDWR)
        assert os.write(self.write_fd, self.dirty) == len(self.dirty)
        self.read_fd = os.open(self.mountpoint / 'committed', os.O_RDONLY | os.O_DIRECT)
        self.previous = self.choices()

    def choices(self):
        with self.disk.open('rb', buffering=0) as fd:
            return tuple(os.pread(fd.fileno(), 216, offset) for offset in (282624, 286720, 290816))

    def read_page(self):
        with mmap.mmap(-1, 4096) as page:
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


with tempfile.TemporaryDirectory(prefix='qac', dir=scratch) as area, contextlib.ExitStack() as lifetime:
    root = Path(area)
    a = Pool(root, 'A', lifetime)
    lifetime.callback(a.cleanup)
    b = Pool(root, 'B', lifetime)
    lifetime.callback(b.cleanup)
    endpoint = root / 'service'
    endpoint.mkdir(mode=0o700)
    arm = root / 'arm'
    trace = root / 'transfers'
    env = dict(os.environ, LD_PRELOAD=str(bin_dir / 'hold.so'),
               TIDEFS_TEST_COHORT_A=str(a.disk), TIDEFS_TEST_COHORT_B=str(b.disk),
               TIDEFS_TEST_COHORT_TRACE=str(trace), TIDEFS_TEST_COHORT_ARM=str(arm),
               TIDEFS_TEST_COHORT_A_WRITE=str(a.beacon_write), TIDEFS_TEST_COHORT_B_WRITE=str(b.beacon_write),
               TIDEFS_TEST_COHORT_A_WRITE_RELEASE=str(a.release_write), TIDEFS_TEST_COHORT_B_WRITE_RELEASE=str(b.release_write),
               TIDEFS_TEST_COHORT_A_READ=str(a.beacon_read), TIDEFS_TEST_COHORT_A_READ_RELEASE=str(a.release_read))
    writer = sp.Popen([bin_dir / 'tidefs-host-selector', endpoint, str(write_workers)], env=env)
    lifetime.callback(stop, writer)
    until(lambda: (endpoint / 'write').is_socket())
    reader = None
    if read_workers:
        reader = sp.Popen([bin_dir / 'tidefs-host-selector', '--read', endpoint, str(read_workers)], env=env)
        lifetime.callback(stop, reader)
        until(lambda: (endpoint / 'read').is_socket())
    try:
        for pool in (a, b):
            pool.mount(endpoint)
            pool.seed()
        assert a.owner.pid != b.owner.pid and a.disk.stat().st_rdev != b.disk.stat().st_rdev
        print(f'owners A={a.owner.pid} B={b.owner.pid}; shared WRITE={writer.pid}/{write_workers}; '
              f'READ={reader.pid if reader else "off"}/{read_workers}', flush=True)
        for pool in (a, b):
            until(lambda: not live_posts(pool.owner))
        group = ThreadPoolExecutor(max_workers=4)
        try:
            arm.touch(exist_ok=False)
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
            for path in (a.release_read, a.release_write, b.release_write):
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
        print('both Pools recovered their own exact namespace and file bytes', flush=True)
    except BaseException:
        for pool in (a, b):
            for log in pool.root.glob('*.log'):
                print(f'{pool.slot} {log.name}:\n{log.read_text()}', file=sys.stderr)
        raise
    finally:
        if trace.exists():
            print('member trace: lane Pool PID TID offset count returned\n' + trace.read_text(), flush=True)
