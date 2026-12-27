# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Mounted mirrored filesystem FSYNC through both hosted full handoffs."""
import concurrent.futures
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
root, work = Path(mount), Path(work)
assert root.is_mount()
fresh = stage.startswith('mirror-fsync-create')
assert stage in {f'mirror-fsync-{case}{end}' for case in ('create', 'handoff') for end in ('', '-error', '-cut')}
BLOCK = 4096
old, new, guard = [hashlib.shake_256(name).digest(BLOCK) for name in (b'old-fsync', b'new-fsync', b'guard-fsync')]
arrived, release = work / 'arrived', work / 'release'


def trace(name):
    return [line.split()[1:] for line in (work / name).read_text().splitlines() if line.startswith('S8_SYNC ')]


def provider_trace():
    return [[str(leg), name] for leg in range(2) for name in ('prepare-write', 'prepare-sync', 'prepare-readback')] + [
        [str(leg), name] for leg in range(2) for name in ('select-sync', 'select-readback')]


def held_trace():
    return provider_trace() + [['0', 'attachment-written'], ['0', 'handoff-sync'], ['0', 'handoff-readback'],
                               ['1', 'attachment-written'], ['1', 'handoff-held']]


# Start the sampler before opening any mounted file. Even CLOEXEC file
# descriptors cause Linux FLUSH during a status subprocess's exec. That
# would itself close a duplicate writer while measuring the held barrier.
if phase == 'write':
    sampler = concurrent.futures.ProcessPoolExecutor(1, mp_context=multiprocessing.get_context('fork'))
    sampler.submit(os.getpid).result(timeout=3)


def status():
    command = [ctl, 'pool', 'status', pool, '--json']
    report = json.loads(sampler.submit(subprocess.check_output, command, timeout=3).result(timeout=4))
    assert report['pid'] == int(owner) and report['mountpoint'] == mount, report
    service = report['host_io']
    assert service['provider_pid'] == int(provider) and not service['lost'], service
    return service


def exact(fd, data):
    assert os.fstat(fd).st_size == len(data)
    assert os.pread(fd, len(data) + 1, 0) == data


def expect_error(allowed, fn):
    try:
        fn()
    except OSError as error:
        assert error.errno in allowed, error
        print('fsync error:', errno.errorcode[error.errno], flush=True)
    else:
        raise AssertionError('operation acknowledged unexpectedly')


def mounted_sync():
    flags = os.O_RDWR | (os.O_CREAT | os.O_EXCL if fresh else 0)
    target = os.open(root / 'target', flags, 0o600)
    observer = os.open(root / 'target', os.O_RDONLY)
    guard_fd = os.open(root / 'guard', os.O_RDONLY)
    pidfd = os.pidfd_open(int(owner))
    try:
        status()
        assert not arrived.exists() and not release.exists()
        assert os.pwrite(target, new, 0) == len(new)
        (work / 'armed').touch(exist_ok=False)
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as clients:
            sync = clients.submit(os.fsync, target)
            try:
                deadline = time.monotonic() + 8
                while not arrived.exists():
                    assert not sync.done(), 'fsync returned without a proved hosted handoff: ' + repr(trace('service.log'))
                    assert time.monotonic() < deadline, 'handoff not reached: ' + repr(trace('service.log'))
                    time.sleep(.005)
                assert not sync.done() and not release.exists(), 'fsync returned before the final member barrier'
                assert trace('service.log') == held_trace(), trace('service.log')
                assert not trace('fault.log'), trace('fault.log')
                if stage.endswith('-cut'):
                    signal.pidfd_send_signal(pidfd, signal.SIGKILL)
                    # Observe owner loss while the final fsync is still held.
                    # Injected EIO is not proof of disconnection.
                    expect_error({errno.ECONNABORTED, errno.ENOTCONN}, lambda: sync.result(timeout=5))
            finally:
                release.touch(exist_ok=False)
            if stage.endswith('-cut'):
                return
            if stage.endswith('-error'):
                expect_error({errno.EIO}, lambda: sync.result(timeout=5))
                assert trace('service.log') == held_trace() + [['1', 'handoff-eio']]
                expect_error({errno.EIO}, lambda: os.fsync(guard_fd))
                def create():
                    fd = os.open(root / 'refused', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                    os.close(fd)
                expect_error({errno.EIO}, create)
            else:
                sync.result(timeout=5)
                assert trace('service.log') == held_trace() + [['1', 'handoff-sync'], ['1', 'handoff-readback']]
                exact(observer, new)
                exact(guard_fd, guard)
            signal.pidfd_send_signal(pidfd, signal.SIGKILL)
    finally:
        # Do not let close/export add another successful filesystem barrier.
        os.close(pidfd)


if phase == 'seed':
    for name, image in (('target', old), ('guard', guard)):
        if fresh and name == 'target':
            continue
        with (root / name).open('xb', buffering=0) as fd:
            assert fd.write(image) == len(image)
            os.fsync(fd.fileno())
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)
elif phase == 'write':
    mounted_sync()
else:
    assert phase == 'verify'
    if stage.endswith('-cut'):
        tail = [['1', 'handoff-abandoned']]
    elif stage.endswith('-error'):
        tail = [['1', 'handoff-eio']]
    else:
        tail = [['1', 'handoff-sync'], ['1', 'handoff-readback']]
    assert trace('service.log') == held_trace() + tail, trace('service.log')
    assert not trace('fault.log'), trace('fault.log')
    # Both canonical choices synced before the attempted final handoff.
    # An unacknowledged caller is not evidence that the old root won.
    for _ in range(2):
        assert {file.name for file in root.iterdir()} == {'target', 'guard'}
        assert (root / 'target').read_bytes() == new
        assert (root / 'guard').read_bytes() == guard
    print('read-only recovery: exact selected filesystem and guard', flush=True)
