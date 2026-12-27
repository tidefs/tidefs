# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Mounted mirror close: prove which physical leg was held or failed."""
import concurrent.futures as futures
import errno
import hashlib
import json
import multiprocessing
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

stage, phase, mount, owner, pool, ctl, provider, work = sys.argv[1:]
root = Path(mount)
assert root.is_mount()
marker = b's8-raw-member-fail-this-one-append-only'
seed = {name: hashlib.shake_256(name.encode()).digest(4096) for name in ('target', 'guard')}
replacement = marker + hashlib.shake_256(b'new mirror bytes').digest(4096 - len(marker))
cut = stage == 'mirror-half-cut'
if cut:
    fault, target = 'half-cut', 1
else:
    assert stage.startswith('mirror-'), stage
    fault, leg = stage[len('mirror-'):].rsplit('-', 1)
    assert fault in {'hold', 'write', 'before-sync', 'after-sync', 'tail'}
    assert leg in {'first', 'second'}
    target = int(leg == 'second')
work = Path(work)
arrived, release = work / 'arrived', work / 'release'


def trace():
    return [line.decode('ascii').split()[1:] for line in (work / 'service.log').read_bytes().splitlines()
            if line.startswith(b'S8_MIRROR ')]


# Start the sampler before opening any mounted file. Even CLOEXEC file
# descriptors cause Linux FLUSH during a status subprocess's exec. That
# would itself close a duplicate writer while measuring the held barrier.
if phase == 'write':
    sampler = futures.ProcessPoolExecutor(1, mp_context=multiprocessing.get_context('fork'))
    sampler.submit(os.getpid).result(timeout=3)


def status():
    command = [ctl, 'pool', 'status', pool, '--json']
    report = json.loads(sampler.submit(subprocess.check_output, command, timeout=3).result(timeout=4))
    assert report['pid'] == int(owner) and report['mountpoint'] == mount, report
    service = report['host_io']
    assert service['provider_pid'] == int(provider) and not service['lost'], service
    return service['lanes']


def phases(leg, *names):
    return [[str(leg), name] for name in names]


def complete(leg):
    return phases(leg, 'pwrite', 'fdatasync-enter', 'fdatasync-ok', 'readback')


def expected_trace():
    prior = complete(0) if target == 1 else []
    if fault == 'hold':
        full = complete(0) + complete(1)
        full.insert(4 * target + 2, [str(target), 'held'])
        return full
    at = {
        'write': ('pwrite', 'fault-write'),
        'before-sync': ('pwrite', 'fdatasync-enter', 'fault-before-sync'),
        'after-sync': ('pwrite', 'fdatasync-enter', 'fdatasync-ok', 'fault-after-sync'),
        'tail': ('pwrite', 'fdatasync-enter', 'fdatasync-ok', 'fault-readback'),
        'half-cut': ('pwrite', 'half-cut'),
    }[fault]
    return prior + phases(target, *at)


def sync_directory():
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def expect_error(allowed, operation, call):
    try:
        call()
    except OSError as error:
        assert error.errno in allowed, (operation, error)
        print(operation, errno.errorcode[error.errno], flush=True)
    else:
        raise AssertionError(f'{operation} succeeded')


def exact(fd, image):
    assert os.fstat(fd).st_size == len(image)
    assert os.pread(fd, len(image) + 1, 0) == image
    assert os.pread(fd, 1, len(image)) == b''


def lose_owner(pidfd):
    signal.pidfd_send_signal(pidfd, signal.SIGKILL)


def write():
    with futures.ThreadPoolExecutor(max_workers=2) as clients:
        pidfd = os.pidfd_open(int(owner))
        fd = os.open(root / 'target', os.O_RDWR)
        observer = os.open(root / 'target', os.O_RDONLY)
        guard = os.open(root / 'guard', os.O_RDONLY)
        try:
            before = status()
            assert not trace(), 'target touched the hosted lane before the nominated write'
            assert os.pwrite(fd, replacement, 0) == len(replacement)
            close = clients.submit(os.close, fd)
            prior = complete(0) if target == 1 else []
            if fault == 'hold' or cut:
                try:
                    deadline = time.monotonic() + 6
                    while not arrived.exists():
                        assert not close.done(), 'target close finished before the physical hold'
                        assert time.monotonic() < deadline, 'provider did not reach the physical hold'
                        time.sleep(.005)
                    here = ('half-cut',) if cut else ('fdatasync-enter', 'held')
                    assert trace() == prior + phases(target, 'pwrite', *here), trace()
                    parked = status()
                    assert parked['barrier']['held'] == 1, parked
                    assert parked['barrier']['terminal'] >= before['barrier']['terminal'] + target, parked
                    # The unrelated committed file must still be readable
                    # on the same live mirror while this leg is blocked.
                    clients.submit(exact, guard, seed['guard']).result(timeout=3)
                    assert not close.done() and not release.exists(), 'close acknowledged while the member was held'
                    if cut:
                        lose_owner(pidfd)
                        # Wait for the mounted syscall to report actual loss,
                        # not for the worker to return an injected EIO.
                        expect_error({errno.ECONNABORTED, errno.ENOTCONN}, 'half-cut close', lambda: close.result(timeout=5))
                finally:
                    release.touch(exist_ok=False)
                if cut:
                    return
                close.result(timeout=5)
                assert trace() == expected_trace(), trace()
                exact(observer, replacement)
                os.fsync(observer)
                sync_directory()
            else:
                expect_error({errno.EIO}, 'mirror close', lambda: close.result(timeout=5))
                assert trace() == expected_trace(), trace()
                expect_error({errno.EIO}, 'guard fsync before reopen', lambda: os.fsync(guard))
                expect_error({errno.EIO}, 'target fsync before reopen', lambda: os.fsync(observer))
                def create():
                    os.close(os.open(root / 'refused', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600))
                expect_error({errno.EIO}, 'create after failed mirror close', create)
            lose_owner(pidfd)
        finally:
            # The close thread owns fd. Never close it again here.
            os.close(pidfd)


if phase == 'seed':
    for name, image in seed.items():
        with (root / name).open('xb', buffering=0) as fd:
            assert fd.write(image) == len(image)
            os.fsync(fd.fileno())
    sync_directory()
elif phase == 'write':
    write()
else:
    assert phase == 'verify'
    # Read the final transcript after the old provider has drained custody.
    assert trace() == expected_trace(), trace()
    expected = seed.copy()
    if fault == 'hold':
        expected['target'] = replacement
    assert {file.name for file in root.iterdir()} == set(expected)
    for _ in range(2):
        for name, image in expected.items():
            fd = os.open(root / name, os.O_RDONLY)
            try:
                exact(fd, image)
            finally:
                os.close(fd)
    print('mirror cold recovery:', stage, sorted(expected), flush=True)
