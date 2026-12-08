#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the shared host lanes through two disposable mounted Pool owners."""

import os
from pathlib import Path
import random
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time


cli, service = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
runtime = Path('/run/tidefs')
assert os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', runtime, '-o', 'FSTYPE'],
                       text=True).strip() == 'tmpfs'
directory = runtime / 'foreground-io'
directory.mkdir(mode=0o700)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
env.pop('LD_PRELOAD', None)
guard = random.Random(37).randbytes(256 << 10)
payload = random.Random(91).randbytes(1 << 20)


def until(test, stopped=None):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        if test():
            return
        if stopped and stopped.poll() is not None:
            raise AssertionError(f'process exited with {stopped.returncode}')
        time.sleep(.025)
    raise AssertionError('condition did not become ready')


def mounted(path):
    targets = sp.check_output(['findmnt', '-rn', '-o', 'TARGET'], text=True, timeout=5)
    return str(path) in targets.splitlines()


class Pool:
    def __init__(self, base):
        base.mkdir()
        self.name = 'qahio' + secrets.token_hex(4)
        self.member, self.mount, self.log = (base / x for x in ('member', 'mnt', 'log'))
        self.mount.mkdir()
        with self.member.open('xb') as f:
            f.truncate(1 << 30)
        self.owner = None
        self.ctl('create', self.name, '--file-devices', '--no-mount',
                 '--devices', self.member)
        self.start()
        self.put('guard', guard)

    def ctl(self, *args):
        p = sp.run([cli, 'pool', *args], env=env, capture_output=True, timeout=30)
        assert p.returncode == 0, (args, p.stdout, p.stderr)

    def start(self, *flags, wait=True):
        with self.log.open('ab') as log:
            self.owner = sp.Popen([cli, 'pool', 'mount', self.name, self.mount,
                                   *flags, '--devices', self.member],
                                  env=env, stdout=log, stderr=log)
        if wait:
            until(lambda: mounted(self.mount), self.owner)

    def put(self, name, data):
        with (self.mount / name).open('xb') as f:
            assert f.write(data) == len(data)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(self.mount, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def exact(self):
        data = sp.check_output(['dd', f'if={self.mount / "guard"}', 'iflag=direct',
                                'bs=256K', 'status=none'], timeout=20)
        assert data == guard

    def kill(self):
        self.owner.kill()
        assert self.owner.wait(timeout=10) == -signal.SIGKILL
        self.detach()

    def detach(self):
        if mounted(self.mount):
            sp.run(['umount', '--lazy', '--no-canonicalize', self.mount], check=True, timeout=10)

    def export(self):
        self.ctl('export', self.name)
        assert self.owner.wait(timeout=30) == 0

    def close(self):
        if self.owner and self.owner.poll() is None:
            self.kill()
        self.detach()


with tempfile.TemporaryDirectory(prefix='host-foreground-io-', dir='/var/tmp') as scratch:
    row = Path(scratch)
    gate, arm, ready = (row / label for label in ('gate', 'arm', 'ready'))
    os.mkfifo(gate, 0o600)
    with os.fdopen(os.open(gate, os.O_RDWR | os.O_NONBLOCK), 'wb', buffering=0) as release:
        shim = row / 'hold.so'
        sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
                '-o', shim, Path(__file__).with_name('hold.c'), '-ldl'], check=True)
        expected = row / 'payload'
        expected.write_bytes(payload)
        service_env = dict(env, LD_PRELOAD=str(shim),
                           TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(ready),
                           TIDEFS_TEST_STALL_RELEASE=str(gate),
                           TIDEFS_TEST_STALL_MEMBER=str(row / 'a/member'),
                           TIDEFS_TEST_STALL_WORKER='tidefs-write-')
        worker = sp.Popen([service, directory, '2', '1'], env=service_env)
        pools = []
        writers = []
        try:
            until(lambda: (directory / 'write').exists() and (directory / 'read').exists(), worker)
            for path in (row / 'a', row / 'b'):
                pools.append(Pool(path))
            a, b = pools
            arm.touch()
            writers.append(sp.Popen(['dd', f'if={expected}', f'of={a.mount / "cut"}',
                                     'bs=1M', 'conv=fsync', 'status=none']))
            until(ready.exists, writers[0])
            # The only host write worker is occupied by A. The independent
            # read pool must still serve B, and B's durable write must wait.
            b.exact()
            writers.append(sp.Popen(['dd', f'if={expected}', f'of={b.mount / "queued"}',
                                     'bs=1M', 'conv=fsync', 'status=none']))
            time.sleep(.25)
            assert writers[1].poll() is None
            a.kill()
            a.start('--read-only', wait=False)
            assert a.owner.wait(timeout=8) != 0 and not mounted(a.mount)
            assert writers[1].poll() is None
            release.write(b'g')
            assert writers[1].wait(timeout=20) == 0
            assert writers[0].wait(timeout=10) != 0
            a.start('--read-only')
            a.exact()
            a.export()
            b.export()
            b.start('--read-only')
            b.exact()
            assert (b.mount / 'queued').read_bytes() == payload
            b.export()
            print('cross-Pool write bound, independent read, dead-owner fence, and exact reopen passed')
        except BaseException:
            for pool in pools:
                print(pool.log.read_text(), file=sys.stderr)
            raise
        finally:
            try:
                release.write(b'g')
            except OSError:
                pass
            for child in writers:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=10)
            for pool in pools:
                pool.close()
            worker.terminate()
            worker.wait(timeout=10)
