#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check real singleton selector custody, not asynchronous FUSE dispatch."""
import contextlib
import errno
import fcntl
import hashlib
import os
from pathlib import Path
import signal
import subprocess as sp
import sys
import tempfile
import time

bin_dir, scratch = map(Path, sys.argv[1:3])
mode = sys.argv[3]
assert mode in ('release', 'loss', 'early-loss', 'owner-loss') and os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert scratch.is_mount()
cli = bin_dir / 'tidefsctl'


def until(fn, timeout=6):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if fn():
            return
        time.sleep(.015)
    raise AssertionError('condition did not become ready')


def command(*args):
    return sp.check_output(args, text=True, timeout=25).strip()


with tempfile.TemporaryDirectory(prefix='qas', dir=scratch) as root:
    root = Path(root)
    image = root / 'member'
    with image.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 512 << 20)
        os.fsync(f.fileno())
    disk = Path(command('losetup', '--find', '--show', image))
    disk_id = disk.stat().st_rdev
    mnt = root / 'mnt'
    mnt.mkdir()
    name = root.name
    worker = owner = None
    arm, reached, release = (root / x for x in ('arm', 'reached', 'release'))
    endpoint = root / 'service'
    endpoint.mkdir(mode=0o700)
    owner_log = root / 'live.log'
    fds = []
    sync_pid = None

    def import_args(read_only):
        return [cli, 'pool', 'import', name, '--foreground', '--devices', disk,
                '--mountpoint', mnt, '-o', 'noatime', *(['--read-only'] if read_only else [])]

    def mount(read_only=False):
        env = os.environ.copy()
        if not read_only:
            env['TIDEFS_EXPERIMENT_HOST_SELECTOR'] = str(endpoint)
        with (root / 'cold.log' if read_only else owner_log).open('xb') as log:
            owner = sp.Popen(import_args(read_only),
                             env=env, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        try:
            until(lambda: owner.poll() is not None or mnt.is_mount(), timeout=12)
            assert owner.poll() is None
            return owner
        except BaseException:
            if owner.poll() is None:
                owner.kill()
                owner.wait(timeout=5)
            raise

    def choices():
        with disk.open('rb', buffering=0) as f:
            return [os.pread(f.fileno(), 216, offset) for offset in (282624, 286720, 290816)]

    def child_sync(fd):
        try:
            os.fsync(fd)
        except OSError as error:
            if mode == 'owner-loss':
                os._exit(0 if error.errno in (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO) else 5)
            if mode == 'release' or error.errno != errno.EIO:
                os._exit(1)
            try:
                os.fsync(fd)
            except OSError as retry:
                os._exit(0 if retry.errno == errno.EIO else 2)
            os._exit(3)
        os._exit(0 if mode == 'release' else 4)

    try:
        for attempt in range(10):
            create = sp.run([cli, 'pool', 'create', '--no-mount', name, '--devices', disk],
                            capture_output=True, text=True, timeout=25)
            if create.returncode == 0:
                break
            assert attempt < 9 and 'is locked by another holder' in create.stderr, create.stderr
            time.sleep(.15)
        env = dict(os.environ, LD_PRELOAD=str(bin_dir / 'hold.so'),
                   TIDEFS_TEST_SELECTOR_ARM=str(arm), TIDEFS_TEST_SELECTOR_REACHED=str(reached),
                   TIDEFS_TEST_SELECTOR_RELEASE=str(release), TIDEFS_TEST_SELECTOR_MEMBER=str(disk))
        if mode == 'early-loss':
            env['TIDEFS_TEST_SELECTOR_EARLY'] = '1'
        worker = sp.Popen([bin_dir / 'tidefs-host-selector', endpoint, '1'], env=env)
        until(lambda: (endpoint / 'write').is_socket())
        owner = mount()
        names = [f'f{i:02d}' for i in range(4)]
        payloads = {n: hashlib.shake_256(n.encode()).digest(16384) for n in names}
        for n in names:
            (mnt / n).touch(exist_ok=False)
        dirfd = os.open(mnt, os.O_DIRECTORY | os.O_RDONLY)
        os.fsync(dirfd)
        os.close(dirfd)
        for n in names:
            fd = os.open(mnt / n, os.O_RDWR)
            fds.append(fd)
            assert os.write(fd, payloads[n]) == len(payloads[n])
        prior = choices()
        arm.touch(exist_ok=False)
        sync_pid = os.fork()
        if sync_pid == 0:
            child_sync(fds[0])
        until(reached.is_file)
        assert os.waitpid(sync_pid, os.WNOHANG) == (0, 0)
        candidate = choices()
        if mode == 'early-loss':
            assert candidate[:2] == prior[:2] and candidate[2] != prior[0]
            print('shared WRITE worker held before either normal write; both prior copies exact', flush=True)
        else:
            assert candidate[0] == candidate[1] == candidate[2] != prior[0]
            print('shared WRITE worker holds both new normal copies before barrier; original fsync pending', flush=True)
        if mode == 'release':
            release.touch(exist_ok=False)
            arm.unlink()
        elif mode == 'owner-loss':
            owner.kill()
            assert owner.wait(timeout=6) == -signal.SIGKILL
            if mnt.is_mount():
                command('umount', '--lazy', '--no-canonicalize', mnt)
            assert worker.poll() is None and not release.exists()
            attempt = sp.run(import_args(True), capture_output=True, text=True, timeout=6)
            assert attempt.returncode != 0 and 'still has delegated member I/O in flight' in attempt.stderr, attempt.stderr
            claim, = [p for p in Path('/run/tidefs/import').iterdir() if len(p.name) == 32]
            with claim.open('rb') as exact_claim:
                def available():
                    try:
                        fcntl.flock(exact_claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    except BlockingIOError:
                        return False
                    fcntl.flock(exact_claim, fcntl.LOCK_UN)
                    return True

                assert not available()
                assert choices() == candidate
                print('replacement import denied after owner death while WRITE worker held exact claim', flush=True)
                release.touch(exist_ok=False)
                arm.unlink()
                until(available)
                assert worker.poll() is None
        else:
            worker.kill()
            assert worker.wait(timeout=6) == -signal.SIGKILL
        waited, status = os.waitpid(sync_pid, 0)
        sync_pid = None
        assert waited and status == 0, status
        if mode == 'release':
            for fd in fds:
                os.fsync(fd)
            while fds:
                os.close(fds.pop())
            command(cli, 'pool', 'export', name)
            assert owner.wait(timeout=12) == 0
        else:
            assert choices() == candidate, 'failed sync or local retry changed selector'
            if owner.poll() is None:
                owner.kill()
                assert owner.wait(timeout=6) == -signal.SIGKILL
            if mnt.is_mount():
                command('umount', '--lazy', '--no-canonicalize', mnt)
            while fds:
                with contextlib.suppress(OSError):
                    os.close(fds.pop())
        owner = mount(read_only=True)
        assert sorted(f.name for f in mnt.iterdir()) == names
        seen = {n: (mnt / n).read_bytes() for n in names}
        # Process cuts do not clear the device cache. A prepared witness
        # alone keeps the predecessor; visible normal writes name the successor.
        expected = dict.fromkeys(names, b'') if mode == 'early-loss' else payloads
        assert seen == expected
        command(cli, 'pool', 'export', name)
        assert owner.wait(timeout=12) == 0
        print(f'{mode}: original terminal result and byte-exact cold reopen', flush=True)
    except BaseException:
        for log in (owner_log, root / 'cold.log'):
            if log.exists():
                print(log.read_text(), file=sys.stderr)
        raise
    finally:
        release.touch(exist_ok=True)
        if worker is not None and worker.poll() is None:
            worker.kill()
            worker.wait(timeout=6)
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=6)
        if mnt.is_mount():
            command('umount', '--lazy', '--no-canonicalize', mnt)
        if sync_pid is not None:
            with contextlib.suppress(ProcessLookupError):
                os.kill(sync_pid, signal.SIGKILL)
            with contextlib.suppress(ChildProcessError):
                os.waitpid(sync_pid, 0)
        for fd in fds:
            with contextlib.suppress(OSError):
                os.close(fd)
        assert disk.stat().st_rdev == disk_id
        command('losetup', '-d', disk)
