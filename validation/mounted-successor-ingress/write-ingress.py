#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the shared WRITE service through real mounted pwrite requests."""

import argparse
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from contextlib import ExitStack
import errno
import fcntl
import json
import os
from pathlib import Path
import signal
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, require_private_runtime


def wait_for(predicate, describe):
    until = time.monotonic() + 5
    while not predicate():
        if time.monotonic() >= until:
            raise AssertionError(describe())
        time.sleep(.005)


def sync(path):
    with path.open('rb', buffering=0) as f:
        os.fsync(f.fileno())


def write(path, body, synced=False):
    fd = os.open(path, os.O_WRONLY)
    result = None
    try:
        try:
            result = os.pwrite(fd, body, 0)
        except OSError as error:
            result = -error.errno
        if synced and result >= 0:
            os.fsync(fd)
        return result
    finally:
        try:
            os.close(fd)
        except OSError as error:
            assert result in (-errno.ENOTCONN, -errno.ECONNABORTED, -errno.EIO)
            assert error.errno in (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO)


def locked(path):
    with path.open('r+b') as f:
        try:
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
    return False


# Use libc directly: Python may restart os.pwrite() after a handled signal.
INTERRUPTED_CLIENT = """
import ctypes, os, signal, sys
signal.signal(signal.SIGUSR1, lambda *_: None)
signal.siginterrupt(signal.SIGUSR1, True)
libc = ctypes.CDLL(None, use_errno=True)
libc.pwrite.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_long]
libc.pwrite.restype = ctypes.c_ssize_t
fd = os.open(sys.argv[1], os.O_WRONLY)
try:
    rv = libc.pwrite(fd, b'Z' * 4096, 4096, 0)
    print(rv, ctypes.get_errno() if rv < 0 else 0, flush=True)
finally:
    os.close(fd)
"""


def interrupted(pool, work):
    report = work / 'interrupted-client.log'
    with report.open('xb') as f:
        proc = sp.Popen([sys.executable, '-Bc', INTERRUPTED_CLIENT, pool.file], stdout=f, stderr=sp.STDOUT)
    return proc, report


def trial(bin_dir, scratch, mode):
    require_private_runtime()
    workers = 1 if mode == 'one' else 2
    with tempfile.TemporaryDirectory(prefix='write-ingress-', dir=scratch) as root, ExitStack() as cleanup:
        work = Path(root)
        endpoint = Path('/run/tidefs/write-test')
        endpoint.mkdir(mode=0o700)
        for index in (0, 1):
            (endpoint / f'write-slot-{index}').touch(mode=0o600, exist_ok=False)
        slot = endpoint / 'write-slot-0'
        gate = work / 'gate'
        os.mkfifo(gate, 0o600)
        gate_fd = os.open(gate, os.O_RDWR | os.O_NONBLOCK)
        cleanup.callback(os.close, gate_fd)
        a, b = [Pool(bin_dir / 'tidefsctl', work / key, byte) for key, byte in (('a', b'a'), ('b', b'b'))]
        for index, pool in enumerate((a, b)):
            cleanup.callback(pool.close)
            pool.seed()
            pool.mount('seed-spare', '--options', 'noatime')
            (pool.mnt / 'spare').write_bytes(b'spare')
            sync(pool.mnt / 'spare')
            pool.export()
            pool.env.update(TIDEFS_EXPERIMENT_WRITE_INGRESS=str(endpoint), TIDEFS_EXPERIMENT_WRITE_SLOT=str(index))
            pool.mount('live', '--options', 'noatime')
        assert a.owner.pid != b.owner.pid and locked(slot)
        provider_log = work / 'provider.log'
        with provider_log.open('wb') as out:
            provider = sp.Popen([bin_dir / 'tidefs-host-write-ingress', endpoint, str(workers)],
                                env=dict(os.environ, TIDEFS_TEST_WRITE_INGRESS_HOLD=str(gate)),
                                stdout=out, stderr=out)
        def stop_provider():
            if provider.poll() is None:
                provider.kill()
            provider.wait(timeout=5)
        cleanup.callback(stop_provider)
        def explain():
            return '\n'.join(path.read_text() for path in (a.row/'live.log', b.row/'live.log', provider_log))
        wait_for(lambda: (endpoint / 'write-ingress').is_socket() or provider.poll() is not None, explain)
        assert provider.poll() is None, explain()
        first_body = b'Z' * 4096
        peer_body = b'Y' * 4096
        canceling = mode in ('interrupt', 'interrupt-loss')
        a_commits = mode in ('one', 'two')
        interrupted_pid = None
        with ThreadPoolExecutor(max_workers=3) as clients:
            released = False
            try:
                if canceling:
                    client, report = interrupted(a, work)
                    interrupted_pid = client.pid
                    def stop_client():
                        if client.poll() is None:
                            client.kill()
                        client.wait(timeout=5)
                    cleanup.callback(stop_client)
                    wait_for(lambda: (endpoint / 'write-held').exists() or client.poll() is not None, explain)
                    assert client.poll() is None, (report.read_text(), explain())
                else:
                    first = clients.submit(write, a.file, first_body, a_commits)
                    wait_for(lambda: (endpoint / 'write-held').exists() or first.done(), explain)
                    assert not first.done(), (first.result() if first.done() else None, explain())
                assert clients.submit(a.file.read_bytes).result(timeout=3) == a.payload
                assert clients.submit(write, a.mnt / 'spare', b'X'*4096).result(timeout=3) == -errno.EAGAIN
                peer = clients.submit(write, b.file, peer_body, True)
                if workers == 1:
                    try:
                        peer.result(timeout=.3)
                    except TimeoutError:
                        pass
                    else:
                        raise AssertionError('second write bypassed the sole worker')
                else:
                    assert peer.result(timeout=3) == len(peer_body)
                if canceling:
                    assert client.poll() is None, report.read_text()
                    client.send_signal(signal.SIGUSR1)
                    assert client.wait(timeout=5) == 0, report.read_text()
                    assert report.read_text().strip() == f'-1 {errno.EINTR}', report.read_text()
                    assert locked(slot) and provider.poll() is None
                    assert a.file.read_bytes() == a.payload
                    assert write(a.mnt / 'spare', b'X'*4096) == -errno.EAGAIN
                    if mode == 'interrupt-loss':
                        stop_provider()
                        deadline = time.monotonic() + 5
                        while (observed := write(a.mnt / 'spare', b'X'*4096)) == -errno.EAGAIN:
                            assert time.monotonic() < deadline, explain()
                            time.sleep(.005)
                        assert observed == -errno.EIO and locked(slot)
                    else:
                        assert os.write(gate_fd, b'+') == 1
                        released = True
                        deadline = time.monotonic() + 5
                        while (observed := write(a.mnt / 'spare', b'R'*4096, True)) == -errno.EAGAIN:
                            assert time.monotonic() < deadline, explain()
                            time.sleep(.005)
                        assert observed == 4096
                    assert a.file.read_bytes() == a.payload
                    sync(a.file)
                else:
                    assert not first.done()
                if mode == 'worker-loss':
                    stop_provider()
                    assert first.result(timeout=5) == -errno.EIO
                    assert write(a.file, first_body) == -errno.EIO
                    assert a.file.read_bytes() == a.payload and locked(slot)
                elif mode == 'owner-loss':
                    a.kill()
                    assert first.result(timeout=5) in (-errno.EIO, -errno.ENOTCONN, -errno.ECONNABORTED)
                    assert locked(slot), 'worker-held slot escaped on owner death'
                    assert os.write(gate_fd, b'+') == 1
                    released = True
                    wait_for(lambda: not locked(slot), lambda: 'worker did not retire the slot')
                elif not canceling:
                    assert os.write(gate_fd, b'+') == 1
                    released = True
                    assert first.result(timeout=5) == len(first_body)
                    assert peer.result(timeout=5) == len(peer_body)
            finally:
                if not released:
                    os.write(gate_fd, b'+')
        for pool, expected in ((a, first_body+a.payload[len(first_body):] if a_commits else a.payload),
                               (b, peer_body+b.payload[len(peer_body):])):
            if pool.owner is not None:
                pool.kill()
            for variable in ('TIDEFS_EXPERIMENT_WRITE_INGRESS', 'TIDEFS_EXPERIMENT_WRITE_SLOT'):
                pool.env.pop(variable)
            pool.mount('readonly', '--read-only')
            assert pool.file.read_bytes() == expected
            spare = b'R' * 4096 if mode == 'interrupt' and pool is a else b'spare'
            assert (pool.mnt / 'spare').read_bytes() == spare
            pool.export()
        print(json.dumps({'mode': mode, 'held_pwrite': True, 'same_mount_exact_read': True,
                          'same_mount_overflow_eagain': True, 'peer_b_before_release': workers == 2,
                          'interrupted_client': interrupted_pid, 'exact_reopen': 2}), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binaries', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=['one', 'two', 'worker-loss', 'owner-loss', 'interrupt', 'interrupt-loss'])
    options = parser.parse_args()
    trial(options.binaries.resolve(strict=True), options.scratch.resolve(strict=True), options.mode)
