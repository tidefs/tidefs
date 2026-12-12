#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold an extra read worker in each of two mounted owners on one node."""

import argparse
from contextlib import ExitStack
import fcntl
import os
from pathlib import Path
from select import select
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time

from run import PAYLOAD, UPDATE


def mounted(point):
    # stat() can fail on a disconnected parent FUSE mount while a child
    # mount remains attached. Read the mount table without walking it.
    return str(point) in sp.check_output(['findmnt', '-rn', '-o', 'TARGET'],
                                         text=True, timeout=5).splitlines()


class Pool:
    def __init__(self, cli, row, env, interposer, payload):
        self.cli = cli
        self.row = row
        self.env = env
        self.interposer = interposer
        self.payload = payload
        self.name = 'qawn' + secrets.token_hex(4)
        self.member = row / 'member'
        self.mnt = row / 'mnt'
        self.child = self.mnt / 'child'
        self.arm, self.ready, self.release = (row / name for name in ('arm', 'ready', 'release'))
        self.owner = self.reader = None
        self.gate = None

    def ctl(self, *args):
        p = sp.run([self.cli, *args], env=self.env, text=True, capture_output=True, timeout=30)
        assert p.returncode == 0, (args, p.stdout, p.stderr)
        return p.stdout

    def mount(self, phase, *flags, **env):
        with (self.row / f'{phase}.log').open('xb') as log:
            self.owner = sp.Popen([self.cli, 'pool', 'import', self.name, '--foreground', '--mountpoint', self.mnt,
                                   '--active-worker-limit', '2', *flags, '--devices', self.member],
                                  stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, env=self.env | env)
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and self.owner.poll() is None:
            if mounted(self.mnt):
                status = sp.run([self.cli, 'pool', 'status', self.name], env=self.env,
                                text=True, capture_output=True, timeout=5)
                if status.returncode == 0:
                    return
            time.sleep(.025)
        raise AssertionError(f'owner did not mount: {self.row}')

    def export(self):
        self.ctl('pool', 'export', self.name)
        assert self.owner.wait(timeout=15) == 0 and not mounted(self.mnt)
        self.owner = None

    def prepare(self):
        self.row.mkdir()
        self.mnt.mkdir()
        with self.member.open('xb') as f:
            f.truncate(256 << 20)
        os.mkfifo(self.release, 0o600)
        self.gate = os.open(self.release, os.O_RDWR | os.O_NONBLOCK)
        self.ctl('pool', 'create', self.name, '--file-devices', '--no-mount', '--devices', self.member)
        self.mount('initial')
        self.ctl('dataset', 'create', 'filesystem', self.name + '/child')
        assert mounted(self.child)
        with (self.child / 'payload').open('xb') as f:
            assert f.write(self.payload) == len(self.payload)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(self.child, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        self.export()
        self.mount('cold', LD_PRELOAD=str(self.interposer), TIDEFS_TEST_STALL_MEMBER=str(self.member),
                   TIDEFS_TEST_STALL_ARM=str(self.arm), TIDEFS_TEST_STALL_READY=str(self.ready),
                   TIDEFS_TEST_STALL_RELEASE=str(self.release), TIDEFS_TEST_STALL_READ='1',
                   TIDEFS_TEST_STALL_WORKER='tidefs-read-')
        assert mounted(self.child)
        self.open_reader()

    def open_reader(self):
        self.arm.unlink(missing_ok=True)
        self.ready.unlink(missing_ok=True)
        kind = 'read' if self.payload == PAYLOAD else 'read-replaced'
        self.reader = sp.Popen([sys.executable, Path(__file__).with_name('run.py'), 'actor',
                                kind, self.child / 'payload', '0', '0', str(len(self.payload)), ''], env=self.env,
                               stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
        assert select([self.reader.stdout], [], [], 5)[0]
        assert self.reader.stdout.readline() == b'open\n'

    def start_read(self):
        self.arm.touch(exist_ok=False)
        self.reader.stdin.write(b'g')
        self.reader.stdin.flush()

    def wait_worker(self):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and not self.ready.exists() and self.reader.poll() is None:
            time.sleep(.01)
        assert self.ready.exists() and self.reader.poll() is None, self.name
        names = []
        for path in Path(f'/proc/{self.owner.pid}/task').glob('*/comm'):
            try:
                name = path.read_text().strip()
            except FileNotFoundError:
                continue
            if name.startswith('tidefs-read-'):
                names.append(name)
        assert sorted(names) == ['tidefs-read-0', 'tidefs-read-1'], names

    def finish_read(self, worker=True):
        if worker:
            os.write(self.gate, b'g')
        assert self.reader.wait(timeout=6) == 0, (self.name, self.reader.stderr.read())
        assert self.reader.stdout.read() == b'verified\n'
        if not worker:
            assert not self.ready.exists(), self.name
            assert not any(path.read_text().startswith('tidefs-read-')
                           for path in Path(f'/proc/{self.owner.pid}/task').glob('*/comm'))

    def recover(self, kill):
        if kill:
            self.owner.kill()
            assert self.owner.wait(timeout=10) == -signal.SIGKILL
            self.owner = None
            assert self.reader.wait(timeout=10) != 0
            self.unmount()
        else:
            self.export()
        self.mount('reopen', '--read-only')
        assert (self.child / 'payload').read_bytes() == self.payload, self.name
        self.export()

    def unmount(self):
        if mounted(self.mnt):
            # After owner death the child pathname cannot be resolved through
            # the disconnected FUSE parent. Detach this private subtree.
            sp.run(['umount', '--lazy', '--no-canonicalize', self.mnt], check=True, timeout=10)
        assert not mounted(self.child) and not mounted(self.mnt)

    def close(self):
        for process in (self.reader, self.owner):
            if process and process.poll() is None:
                process.kill()
                process.wait(timeout=10)
        if self.gate is not None:
            os.close(self.gate)
        self.unmount()


def setup_policy(policy):
    runtime = Path('/run/tidefs')
    # Only the caller's private tmpfs may receive the test configuration.
    if (os.readlink('/proc/self/ns/mnt') == os.readlink('/proc/1/ns/mnt')
            or sp.check_output(['findmnt', '-rn', '-M', runtime, '-o', 'FSTYPE'],
                               text=True, timeout=5).strip() != 'tmpfs'):
        raise ValueError('mount a fresh private tmpfs at /run/tidefs before running this test')
    directory = runtime / 'worker-slots'
    directory.mkdir(mode=0o755)
    (directory / 'limit').write_text({'zero': '0', 'invalid': 'oops'}.get(policy, '2') + '\n')
    if policy in ('join', 'kill', 'headroom', 'missing'):
        (directory / 'slot-0').touch(exist_ok=False)
    if policy in ('join', 'kill', 'headroom'):
        (directory / 'slot-1').touch(exist_ok=False)
    return directory


def main(cli, scratch, policy):
    slots = setup_policy(policy) if policy else None
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    env.pop('LD_PRELOAD', None)
    with tempfile.TemporaryDirectory(prefix='two-worker-owners-', dir=scratch) as root:
        row = Path(root)
        interposer = row / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                '-o', interposer, Path(__file__).with_name('stall.c'), '-ldl'],
               env=env, check=True, timeout=30)
        with ExitStack() as cleanup:
            a = Pool(cli, row / 'a', env, interposer, PAYLOAD)
            b = Pool(cli, row / 'b', env, interposer, UPDATE)
            try:
                for pool in (a, b):
                    cleanup.callback(pool.close)
                    pool.prepare()
                if policy == 'headroom':
                    # Model an optional permit in a different owner. Do not
                    # enable rebake or make its member perform any I/O.
                    assert slots is not None
                    with (slots / 'slot-0').open('rb') as held, (slots / 'slot-1').open('rb') as free:
                        fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        a.start_read()
                        a.finish_read(worker=False)
                        b.start_read()
                        b.finish_read(worker=False)
                        # The two-slot refusals must not strand the free slot.
                        fcntl.flock(free, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    b.open_reader()
                    b.start_read()
                    b.wait_worker()
                    b.finish_read()
                    a.recover(kill=False)
                elif policy in ('zero', 'invalid', 'missing'):
                    a.start_read()
                    a.finish_read(worker=False)
                    b.start_read()
                    b.finish_read(worker=False)
                    a.recover(kill=False)
                else:
                    a.start_read()
                    a.wait_worker()
                    b.start_read()
                    if policy:
                        b.finish_read(worker=False)
                        assert a.reader.poll() is None
                        if policy == 'join':
                            a.finish_read()
                        else:
                            a.recover(kill=True)
                        # B did not spawn workers in its first read; it must
                        # acquire both returned slots on its second one.
                        b.open_reader()
                        b.start_read()
                        b.wait_worker()
                        b.finish_read()
                        if policy == 'join':
                            a.recover(kill=False)
                    else:
                        b.wait_worker()
                        assert a.reader.poll() is None
                        b.finish_read()
                        assert a.reader.poll() is None
                        a.recover(kill=True)
                b.recover(kill=False)
            except BaseException:
                for log in sorted(row.glob('*/*.log')):
                    print(log.relative_to(row), log.read_text(), flush=True)
                raise
    print(f'{policy or "owner-local"}: both owners reopened with exact committed data')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--node-policy', choices=('join', 'kill', 'headroom', 'zero', 'invalid', 'missing'))
    args = parser.parse_args()
    if os.geteuid() != 0:
        parser.error('run as root in a disposable Linux FUSE guest')
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.node_policy)
