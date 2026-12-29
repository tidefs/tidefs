# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import concurrent.futures as futures
import errno
import fcntl
import hashlib
import json
import multiprocessing
import os
import signal
import subprocess
import threading
import time
import sys
from pathlib import Path

stage, kind, mount, *owner = sys.argv[1:]
assert stage in {'write', 'barrier', 'tail', 'complete-cut', 'torn-cut'}
cut = stage in {'complete-cut', 'torn-cut'}
root = Path(mount)
assert root.is_mount()
marker = b's8-raw-member-fail-this-one-append-only'
contents = {'guard': hashlib.shake_256(b'guard').digest(4096),
            'fault': marker + hashlib.shake_256(b'fault').digest(4096-len(marker)),
            'next': hashlib.shake_256(b'next').digest(4096)}


def sync(path, flags=os.O_RDONLY):
    fd = os.open(path, flags)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def expect_eio(operation, call):
    try:
        call()
    except OSError as error:
        assert error.errno == errno.EIO, (operation, error)
        print(f'{operation}: EIO', flush=True)
    else:
        raise AssertionError(f'{operation} succeeded despite member failure')


def independent_write_lock(path):
    program = """
import errno, fcntl, os, sys
fd = os.open(sys.argv[1], os.O_WRONLY)
try:
    fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB, 1, 23)
except OSError as error:
    assert error.errno in {errno.EACCES, errno.EAGAIN}, error
    print('conflict')
else:
    print('acquired')
    fcntl.lockf(fd, fcntl.LOCK_UN, 1, 23)
finally:
    os.close(fd)
"""
    result = subprocess.run([sys.executable, '-IBc', program, str(path)],
                            check=True, capture_output=True, text=True, timeout=5)
    state = result.stdout.strip()
    assert state in {'conflict', 'acquired'}, (state, result.stderr)
    return state


if kind == 'rewrite':
    assert cut
    assert (root/'fault').read_bytes() == b''
    (root/'fault').write_bytes(contents['next'])
    sync(root/'fault')
    sync(root, os.O_RDONLY | os.O_DIRECTORY)
    os.kill(int(owner[0]), signal.SIGKILL)
elif kind == 'write':
    if stage in {'barrier', 'tail'}:
        # A status subprocess forked later would close another copy of
        # each descriptor on exec and generate its own FUSE FLUSH.
        sampler = futures.ProcessPoolExecutor(1, mp_context=multiprocessing.get_context('fork'))
        sampler.submit(os.getpid).result(timeout=3)
    guard, fault, nxt = (root/name for name in ('guard', 'fault', 'next'))
    guard.write_bytes(contents['guard'])
    sync(guard)
    sync(root, os.O_RDONLY | os.O_DIRECTORY)
    if stage in {'barrier', 'tail'}:
        # Open before injection so the probes exercise the actual sync calls.
        guard_fd = os.open(guard, os.O_RDONLY)
        dir_fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    if cut:
        fault.touch(exist_ok=False)
        sync(fault)
        sync(root, os.O_RDONLY | os.O_DIRECTORY)
        fd = os.open(fault, os.O_WRONLY)
    else:
        fd = os.open(fault, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    duplicate = None
    if stage == 'write':
        duplicate = os.dup(fd)
        fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB, 1, 23)
        assert independent_write_lock(fault) == 'conflict'
    assert os.write(fd, contents['fault']) == 4096
    if cut:
        def stop_at_injection():
            child = os.pidfd_open(int(owner[0]))
            try:
                for _ in range(1200):
                    if (Path(owner[1]) / 'arrived').exists():
                        signal.pidfd_send_signal(child, signal.SIGKILL)
                        return
                    time.sleep(.01)
                raise AssertionError('no provider cut')
            finally:
                os.close(child)
        gate = threading.Thread(target=stop_at_injection)
        gate.start()
        try:
            os.close(fd)
        except OSError as error:
            assert error.errno in {errno.ECONNABORTED, errno.ENOTCONN}, error
            print(f'target close: {errno.errorcode[error.errno]}', flush=True)
        else:
            raise AssertionError('target close acknowledged before member cut')
        gate.join()
        assert (Path(owner[1]) / 'arrived').exists()
        sys.exit(0)
    expect_eio('target close', lambda: os.close(fd))
    if stage == 'write':
        state = independent_write_lock(fault)
        assert state == 'acquired', state
        os.close(duplicate)
        print('target close released the process record lock', flush=True)
        assert fault.read_bytes() == contents['fault']
        nxt.write_bytes(contents['next'])
        sync(fault)
        sync(nxt)
        sync(root, os.O_RDONLY | os.O_DIRECTORY)
    else:
        # Get behind the manager, not just the close reply. A failed
        # checkpoint must not become an accidental unmount on its next tick.
        log = Path(owner[1]) / 'fault.log'
        until = time.monotonic() + 5
        while 'Pool requires reopen; hosted maintenance stopped' not in log.read_text():
            assert time.monotonic() < until, log.read_text()[-1024:]
            time.sleep(.01)
        command = [owner[2], 'pool', 'status', owner[3], '--json']
        report = json.loads(sampler.submit(subprocess.check_output, command, timeout=3).result(timeout=4))
        sampler.shutdown()
        assert report['access'] == 'ReopenRequired', report['access']
        assert report['pid'] == int(owner[0]) and report['mountpoint'] == mount
        service = report['host_io']
        assert service['provider_pid'] == int(owner[4]) and not service['lost'], service
        print('same owner and provider report recovery required after maintenance stopped', flush=True)
        expect_eio('read failed file', fault.read_bytes)
        expect_eio('file fsync before reopen', lambda: os.fsync(guard_fd))
        expect_eio('directory fsync before reopen', lambda: os.fsync(dir_fd))
        expect_eio('independent create before reopen',
                   lambda: os.open(nxt, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644))
    pidfd = os.pidfd_open(int(owner[0]))
    try:
        signal.pidfd_send_signal(pidfd, signal.SIGKILL)
    finally:
        os.close(pidfd)
else:
    assert kind == 'verify' or (cut and kind == 'verify-rewrite')
    expected = contents if stage == 'write' else {'guard': contents['guard']}
    if cut:
        expected['fault'] = b'' if kind == 'verify' else contents['next']
    for i in range(2):
        names = {p.name for p in root.iterdir()}
        if stage == 'write' or cut:
            assert names == set(expected), names
        else:
            # The fault entry itself never had successful synchronization.
            assert set(expected) <= names <= {'guard', 'fault'}, names
        for name, data in expected.items():
            p = root/name
            assert p.stat().st_size == len(data)
            assert p.read_bytes() == data
        checked = sum(map(len, expected.values()))
        print(f'pass {i+1}: exact {len(expected)} acknowledged files and {checked} bytes', flush=True)
