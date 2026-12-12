#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold an exact hosted append and check which Pool can finish an ordinary fsync."""

import argparse
import hashlib
import os
from pathlib import Path
import secrets
from select import select
import subprocess as sp
import tempfile
import time

PAYLOAD = hashlib.shake_256(b'foreground append width').digest(131072)
GUARD = PAYLOAD[::-1]


def until(predicate, witness, timeout=5):
    start = time.monotonic()
    while not predicate():
        assert witness.poll() is None and time.monotonic() - start < timeout, 'fixture event timed out'
        time.sleep(.01)


def scenario(cli, provider_bin, scratch, width):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    with tempfile.TemporaryDirectory(prefix='append-width-', dir=scratch) as root:
        row = Path(root)
        names = ['qawrite' + secrets.token_hex(4) for _ in range(2)]
        points = [row / f'mount{i}' for i in range(2)]
        members = [row / f'member{i}' for i in range(2)]
        sockets = row / 'io'
        sockets.mkdir(mode=0o700)
        held, peer, release = [row / key for key in ('held', 'peer', 'release')]
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        owners, jobs = [], []
        provider = None

        def ctl(*args):
            result = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=20)
            assert result.returncode == 0, (args, result.stderr)

        def mount(index, stage, hosted=False, readonly=False):
            config = dict(env, TIDEFS_EXPERIMENT_HOST_APPEND_WRITE=str(sockets)) if hosted else env
            opts = ['--read-only'] if readonly else []
            log = row / f'{stage}-{index}.log'
            with log.open('xb') as out:
                owner = sp.Popen([cli, 'pool', 'import', names[index], '--foreground', '--mountpoint',
                                  points[index], *opts, '--devices', members[index]], env=config,
                                 stdout=out, stderr=sp.STDOUT)
            owners.append(owner)
            until(lambda: os.path.ismount(points[index]), owner)
            until(lambda: sp.run([cli, 'pool', 'status', names[index]], env=env, stdout=sp.DEVNULL,
                                stderr=sp.DEVNULL, timeout=3).returncode == 0, owner)
            return owner

        def unmount(index, owner):
            ctl('pool', 'export', names[index])
            assert owner.wait(timeout=10) == 0 and not os.path.ismount(points[index])

        def expect(process, message):
            assert select([process.stdout], [], [], 3)[0] and process.stdout.readline() == message, message

        def request(index, operation):
            point = points[index] / ('payload' if operation == 'sync' else 'guard')
            process = sp.Popen(['python3', __file__, 'actor', operation, point], stdin=sp.PIPE,
                               stdout=sp.PIPE, env=env)
            jobs.append(process)
            expect(process, b'open\n')
            return process

        def start(process):
            process.stdin.write(b'g')
            process.stdin.flush()
            expect(process, b'issued\n')

        staged = []
        try:
            for i, member in enumerate(members):
                points[i].mkdir()
                with member.open('xb') as image:
                    image.truncate(256 << 20)
                ctl('pool', 'create', names[i], '--file-devices', '--no-mount', '--devices', member)
                owner = mount(i, 'seed')
                (points[i] / 'payload').touch(exist_ok=False)
                with (points[i] / 'guard').open('xb', buffering=0) as file:
                    assert file.write(GUARD) == len(GUARD)
                    os.fsync(file.fileno())
                unmount(i, owner)
            marks = dict(QA_APPEND_A=str(members[0]), QA_APPEND_B=str(members[1]),
                         QA_APPEND_HELD=str(held), QA_APPEND_RELEASE=str(release), QA_APPEND_PEER=str(peer))
            with (row / 'provider.log').open('xb') as log:
                provider = sp.Popen([provider_bin, sockets, str(width)], env=dict(env, **marks),
                                    stdout=log, stderr=sp.STDOUT)
            until((sockets / 'append-write').is_socket, provider)
            active = [mount(i, 'active', hosted=True) for i in range(2)]
            assert active[0].pid != active[1].pid
            # A fresh stat of a mounted root can wait behind its sync. Pin
            # the fixture's fusectl paths before it starts either writer.
            waiting = [Path(f'/sys/fs/fuse/connections/{os.minor(point.stat().st_dev)}/waiting')
                       for point in points]
            for i in range(2):
                staged.append((points[i] / 'payload').open('rb+', buffering=0))
                assert staged[-1].write(PAYLOAD) == len(PAYLOAD)
            a = request(0, 'sync')
            b = request(1, 'sync')
            guard = request(0, 'read')
            start(a)
            until(held.is_file, a)
            start(guard)
            start(b)
            if width == 1:
                until(lambda: int(waiting[1].read_text()) > 0, b, timeout=2)
                time.sleep(.3)
                assert not peer.exists() and b.poll() is None
            else:
                until(peer.is_file, b, timeout=3)
                assert b.wait(timeout=3) == 0
            assert a.poll() is None and not select([guard.stdout], [], [], .25)[0]
            os.write(gate, b'g')
            assert a.wait(timeout=5) == 0 and b.wait(timeout=5) == 0 and peer.exists()
            expect(guard, b'exact\n')
            assert guard.wait(timeout=5) == 0
            print(f'width={width}: B {"waited for release" if width == 1 else "synced before release"}; A guard waited', flush=True)
            for f in staged:
                f.close()
            for i in range(2):
                unmount(i, active[i])
                owner = mount(i, 'reopen', readonly=True)
                assert (points[i] / 'payload').read_bytes() == PAYLOAD
                assert (points[i] / 'guard').read_bytes() == GUARD
                unmount(i, owner)
            print('both Pools reopened with exact payload and guard bytes')
        finally:
            os.close(gate)
            for process in [*jobs, provider, *owners]:
                if process is not None and process.poll() is None:
                    process.kill()
                    process.wait(timeout=8)
            for f in staged:
                try:
                    f.close()
                except OSError:
                    pass
            for point in points:
                if sp.run(['findmnt', '-rn', '-M', point], stdout=sp.DEVNULL, timeout=5).returncode == 0:
                    sp.run(['umount', point], check=True, timeout=10)


def actor(operation, path):
    import mmap
    import sys
    fd = os.open(path, os.O_RDWR if operation == 'sync' else os.O_RDONLY | os.O_DIRECT)
    try:
        print('open', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        print('issued', flush=True)
        if operation == 'sync':
            os.fsync(fd)
        else:
            with mmap.mmap(-1, len(GUARD)) as block:
                assert os.preadv(fd, [block], 0) == len(GUARD) and block[:] == GUARD
            print('exact', flush=True)
    finally:
        os.close(fd)


if __name__ == '__main__':
    import sys
    if sys.argv[1:2] == ['actor']:
        actor(*sys.argv[2:])
        sys.exit(0)
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'provider', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('width', type=int, choices=(1, 2))
    args = parser.parse_args()
    scenario(args.cli.resolve(strict=True), args.provider.resolve(strict=True),
             args.scratch.resolve(strict=True), args.width)
