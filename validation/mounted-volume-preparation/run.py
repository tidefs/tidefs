#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Observe an ordinary ublk fsync and an independent FUSE fsync."""
import argparse
import mmap
import os
from pathlib import Path
import re
import secrets
from select import select
import stat
import subprocess as sp
import sys
import tempfile
import time

BLOCK = 4096
PREFIX = b'A' * BLOCK
PAYLOAD = b'C' * (8 * BLOCK)
FILE = b'F' * BLOCK


def block_io(fd, offset, data, write=False):
    with mmap.mmap(-1, len(data)) as buf:
        if write:
            buf[:] = data
            assert os.pwritev(fd, [buf], offset) == len(data)
        else:
            assert os.preadv(fd, [buf], offset) == len(data)
            assert buf[:] == data


def actor(kind, path):
    fd = os.open(path, os.O_RDWR | (os.O_DIRECT if kind == 'block' else 0))
    try:
        if kind == 'block':
            block_io(fd, 2 * BLOCK, PAYLOAD, write=True)
        print('ready', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        if kind == 'file':
            assert os.write(fd, FILE) == len(FILE)
        os.fsync(fd)
    finally:
        os.close(fd)
    print('done', flush=True)


def scenario(cli, work, mode):
    assert os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert stat.S_ISCHR(Path('/dev/ublk-control').stat().st_mode)
    assert not list(Path('/sys/class/ublk-char').iterdir())
    with tempfile.TemporaryDirectory(prefix='tidefs-volume-prep-', dir=work) as row:
        row = Path(row)
        pool = 'qavprep' + secrets.token_hex(4)
        env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
        env.pop('TIDEFS_QA_VOLUME_PREPARE', None)
        mnt = row / 'mnt'
        mnt.mkdir()
        file = mnt / 'file'
        image = row / 'member'
        with image.open('xb') as f:
            f.truncate(256 << 20)
        os.mkfifo(row / 'release', 0o600)
        gate = os.open(row / 'release', os.O_RDWR | os.O_NONBLOCK)
        owner = client = block = fuse = disk = None

        def ctl(*args):
            return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=20)

        def ok(*args):
            result = ctl(*args)
            assert result.returncode == 0, (args, result.stderr, result.stdout)

        def wait_until(predicate, processes):
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                assert all(p.poll() is None for p in processes), [p.poll() for p in processes]
                if predicate():
                    return
                time.sleep(.025)
            raise AssertionError('carrier deadline expired')

        def mount(phase, instrument=False):
            nonlocal owner, client, disk
            path = row / (phase + '.owner.log')
            mounted_env = dict(env, TIDEFS_QA_VOLUME_PREPARE=row) if instrument else env
            with path.open('xb') as log:
                owner = sp.Popen([cli, 'pool', 'mount', pool, mnt, '--devices', member],
                                 env=mounted_env, stdout=log, stderr=sp.STDOUT)
            wait_until(lambda: os.path.ismount(mnt) and ctl('pool', 'status', pool).returncode == 0, [owner])
            with (row / (phase + '.client.log')).open('xb') as log:
                client = sp.Popen([cli, 'block', 'attach', pool + '/volume', '--queue-depth', '8'],
                                  env=env, stdout=log, stderr=sp.STDOUT)

            def attached():
                nonlocal disk
                match = re.search(r'^tidefs ublk carrier: serving (/dev/ublkb[0-9]+)$', path.read_text(), re.M)
                if not match:
                    return False
                disk = Path(match[1])
                return disk.is_block_device()

            wait_until(attached, [owner, client])

        def export():
            client.terminate()
            assert client.wait(timeout=15) in (0, -15)
            control = Path('/sys/class/ublk-char') / disk.name.replace('ublkb', 'ublkc')
            wait_until(lambda: not disk.exists() and not control.exists(), [owner])
            deadline = time.monotonic() + 5
            while True:
                result = ctl('pool', 'export', pool)
                if result.returncode == 0:
                    break
                assert 'block attachment \'volume\' is busy' in result.stderr, result.stderr
                assert time.monotonic() < deadline, result.stderr
                time.sleep(.025)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)

        def start(kind, path):
            proc = sp.Popen([sys.executable, __file__, 'actor', kind, path],
                            stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
            if not select([proc.stdout], [], [], 10)[0] or proc.stdout.readline() != b'ready\n':
                proc.kill()
                proc.wait(timeout=10)
                raise AssertionError(f'{kind} workload did not stage')
            return proc

        def go(proc):
            assert proc.stdin.write(b'g') == 1

        def done(proc):
            assert select([proc.stdout], [], [], 10)[0]
            assert proc.stdout.readline() == b'done\n'
            assert proc.wait(timeout=5) == 0

        member = sp.check_output(['losetup', '--find', '--show', image], text=True, timeout=10).strip()
        try:
            sp.run(['udevadm', 'settle', '--timeout=10'], check=True, timeout=12)
            ok('pool', 'create', '--no-mount', pool, '--devices', member)
            ok('volume', 'create', pool + '/volume', '--size', str(8 << 20), '--devices', member)
            mount('live', instrument=mode != 'plain')
            with file.open('xb', buffering=0) as f:
                assert f.write(b'old') == 3
                os.fsync(f.fileno())
            fd = os.open(disk, os.O_RDWR | os.O_DIRECT)
            try:
                block_io(fd, 0, PREFIX, write=True)
                os.fsync(fd)
            finally:
                os.close(fd)
            block, fuse = start('block', disk), start('file', file)
            if mode != 'plain':
                (row / 'arm').touch(exist_ok=False)
                go(block)
                wait_until((row / 'held').exists, [block, owner])
                go(fuse)
                overlap = bool(select([fuse.stdout], [], [], 1.5)[0])
                assert not select([block.stdout], [], [], 0)[0], 'block fsync replied before preparation'
                assert os.write(gate, b'g') == 1
                print('FUSE sync overlapped block preparation' if overlap else 'FUSE sync waited')
                assert overlap == (mode == 'overlap')
            else:
                go(block)
                go(fuse)
            done(block)
            done(fuse)
            export()
            mount('reopen')
            fd = os.open(disk, os.O_RDONLY | os.O_DIRECT)
            try:
                block_io(fd, 0, PREFIX + bytes(BLOCK) + PAYLOAD + bytes(BLOCK))
            finally:
                os.close(fd)
            assert file.read_bytes() == FILE
            export()
            print('exact FUSE and ublk bytes after reopen')
        except Exception:
            for path in sorted(row.glob('*.log')):
                print(f'{path.name}:\n{path.read_text()[-4000:]}', file=sys.stderr)
            raise
        finally:
            os.close(gate)
            for proc in (block, fuse, client, owner):
                if proc and proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=10)
            if os.path.ismount(mnt):
                sp.run(['umount', mnt], check=True, timeout=10)
            sp.run(['losetup', '-d', member], check=True, timeout=10)


if __name__ == '__main__':
    if len(sys.argv) > 1 and sys.argv[1] == 'actor':
        actor(sys.argv[2], sys.argv[3])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('cli', type=Path)
        parser.add_argument('scratch', type=Path)
        parser.add_argument('mode', choices=('plain', 'serial', 'overlap'))
        args = parser.parse_args()
        scenario(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode)
