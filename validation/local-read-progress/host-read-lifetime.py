#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check real FUSE reads while an exact raw file request is held."""

import argparse
import ctypes
import errno
import hashlib
import mmap
import os
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path
from select import select

LENGTH = 128 << 10
OLD = hashlib.shake_256(b'held committed leaf').digest(LENGTH)
UPDATED = hashlib.shake_256(b'new committed leaf').digest(LENGTH)


def until(check, process, timeout=3):
    end = time.monotonic() + timeout
    while not check():
        assert process.poll() is None and time.monotonic() < end, 'rendezvous timed out'
        time.sleep(.005)


def line(process, expected, timeout=3):
    assert select([process.stdout], [], [], timeout)[0], expected
    observed = process.stdout.readline().rstrip(b'\n')
    assert observed == expected, (expected, observed)


def step(process, byte):
    process.stdin.write(byte)
    process.stdin.flush()


def read_actor(path, mode):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
    signal.signal(signal.SIGUSR1, lambda *_: None)
    signal.siginterrupt(signal.SIGUSR1, True)
    read = ctypes.CDLL(None, use_errno=True).pread
    read.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int64]
    read.restype = ctypes.c_ssize_t
    try:
        print('open', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        with mmap.mmap(-1, LENGTH) as block:
            address = ctypes.addressof(ctypes.c_char.from_buffer(block))
            size = read(fd, address, LENGTH, 0)
            if size < 0:
                print(f'error {errno.errorcode[ctypes.get_errno()]}', flush=True)
            else:
                print(f'data {size} {hashlib.sha256(block[:size]).hexdigest()}', flush=True)
            if mode == 'interrupt':
                assert sys.stdin.buffer.read(1) == b'r'
                assert os.preadv(fd, [block], 0) == LENGTH and block[:] == OLD
                print('same handle read exact bytes', flush=True)
    finally:
        os.close(fd)


def read_again(path, mode):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
    try:
        print('open', flush=True)
        with mmap.mmap(-1, LENGTH) as block:
            while (command := sys.stdin.buffer.read(1)) == b'g':
                assert os.preadv(fd, [block], 0) == LENGTH and block[:] == OLD
                print('read exact bytes', flush=True)
            assert command == b'x'
    finally:
        os.close(fd)


def mutate_actor(path, mode):
    with open(path, 'r+b', buffering=0) as writer:
        print('open', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        if mode == 'overwrite':
            assert writer.write(UPDATED) == LENGTH
        else:
            writer.truncate(LENGTH // 2)
        os.fsync(writer.fileno())
    print('synced', flush=True)


def scenario(cli, probe, scratch, mode):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    with tempfile.TemporaryDirectory(prefix='read-lifetime-', dir=scratch) as root:
        root = Path(root)
        name = 'qaread' + secrets.token_hex(4)
        point = root / 'mount'
        member = root / 'member'
        runtime = root / 'io'
        held, release, released = [root / name for name in ('held', 'release', 'released')]
        point.mkdir()
        runtime.mkdir(mode=0o700)
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        with member.open('xb') as image:
            image.truncate(128 << 20)
        procs = []

        def ctl(*args):
            return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=15, check=True)

        def mount(label, *, host=False, readonly=False):
            options = ['--read-only'] if readonly else []
            config = dict(env, TIDEFS_EXPERIMENT_HOST_FILE_READ=str(runtime)) if host else env
            with (root / f'{label}.log').open('xb') as log:
                owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                                  '-o', 'noatime', *options, '--devices', member], env=config,
                                 stdout=log, stderr=sp.STDOUT)
            procs.append(owner)
            until(lambda: os.path.ismount(point), owner)
            until(lambda: sp.run([cli, 'pool', 'status', name], env=env, stdout=sp.DEVNULL,
                                 stderr=sp.DEVNULL, timeout=2).returncode == 0, owner)
            return owner

        def unmount(owner):
            ctl('pool', 'export', name)
            assert owner.wait(timeout=8) == 0 and not os.path.ismount(point)

        def actor(verb, path):
            process = sp.Popen([sys.executable, __file__, verb, path, mode], env=env,
                               stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
            procs.append(process)
            line(process, b'open')
            return process

        try:
            ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
            owner = mount('seed')
            with (point / 'file').open('xb', buffering=0) as writer:
                assert writer.write(OLD) == LENGTH
                os.fsync(writer.fileno())
            unmount(owner)
            marks = dict(QA_READ_MEMBER=str(member), QA_READ_HELD=str(held), QA_READ_RELEASE=str(release),
                         QA_READ_RELEASED=str(released))
            with (root / 'worker.log').open('xb') as log:
                worker = sp.Popen([probe, runtime, '1'], env=dict(env, **marks), stdout=log, stderr=sp.STDOUT)
            procs.append(worker)
            until((runtime / 'manifest-read').is_socket, worker)
            owner = mount('active', host=True)
            mutator = actor('mutate', point / 'file') if mode in ('overwrite', 'truncate') else None
            read = actor('read', point / 'file')
            step(read, b'g')
            until(lambda: held.is_file() and held.stat().st_size != 0, read, timeout=1.5)
            assert not select([read.stdout], [], [], 0)[0]
            expected = OLD
            if mutator:
                step(mutator, b'g')
                line(mutator, b'synced', timeout=1.5)
                assert mutator.wait(timeout=1) == 0
                assert not select([read.stdout], [], [], 0)[0]
                os.write(gate, b'g')
                line(read, b'error EAGAIN')
                expected = UPDATED if mode == 'overwrite' else OLD[:LENGTH // 2]
            elif mode == 'interrupt':
                until(lambda: Path(f'/proc/{read.pid}/wchan').read_text() in
                      ('request_wait_answer', 'fuse_simple_request'), read, timeout=.5)
                read.send_signal(signal.SIGUSR1)
                assert not select([read.stdout], [], [], .1)[0]
                # Allow both transfers; the retry must hit the same service.
                held.unlink()
                os.write(gate, b'gg')
                line(read, b'error EINTR')
                step(read, b'r')
                line(read, b'same handle read exact bytes')
                assert held.is_file()
            elif mode == 'worker-loss':
                worker.kill()
                assert worker.wait(timeout=2) == -signal.SIGKILL
                line(read, b'error EIO')
                assert owner.poll() is None
            elif mode == 'deadline':
                line(read, b'error EIO')
                assert worker.poll() is None and owner.poll() is None and not released.exists()
                retry = actor('retry', point / 'file')
                step(retry, b'g')
                line(retry, b'read exact bytes')
                assert not released.exists()
                held.unlink()
                os.write(gate, b'g' * 64)
                until(released.is_file, worker)
                # Normal FUSE traffic may win before collection. Remove the
                # held marker once, then wait for a new worker admission.
                end = time.monotonic() + 1.5
                while not held.exists():
                    assert time.monotonic() < end, 'read slot not rearmed'
                    step(retry, b'g')
                    line(retry, b'read exact bytes')
                step(retry, b'x')
                assert retry.wait(timeout=2) == 0
                print('deadline: verified another worker admission on the same live owner', flush=True)
            else:
                raise AssertionError(mode)
            assert read.wait(timeout=3) == 0
            assert (point / 'file').read_bytes() == expected
            unmount(owner)
            reopened = mount('reopened', readonly=True)
            assert (point / 'file').read_bytes() == expected
            unmount(reopened)
            print(f'{mode}: exact live and reopened bytes', flush=True)
        except Exception:
            for log in sorted(root.glob('*.log')):
                print(f'{log.name}: {log.read_text()[-3000:]}', flush=True)
            raise
        finally:
            for process in reversed(procs):
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
            os.close(gate)
            if sp.run(['findmnt', '-rn', '-M', point], stdout=sp.DEVNULL, timeout=3).returncode == 0:
                sp.run(['umount', point], timeout=5, check=True)


if __name__ == '__main__':
    if len(sys.argv) == 4 and sys.argv[1] in ('read', 'mutate', 'retry'):
        {'read': read_actor, 'mutate': mutate_actor, 'retry': read_again}[sys.argv[1]](*sys.argv[2:])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        for arg in ('cli', 'probe', 'scratch'):
            parser.add_argument(arg, type=Path)
        parser.add_argument('mode', choices=('overwrite', 'truncate', 'interrupt', 'worker-loss', 'deadline'))
        args = parser.parse_args()
        scenario(args.cli.resolve(strict=True), args.probe.resolve(strict=True),
                 args.scratch.resolve(strict=True), args.mode)
