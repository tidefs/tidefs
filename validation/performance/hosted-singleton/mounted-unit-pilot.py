#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure ordinary FUSE direct reads at two plain allocation grains."""

import argparse
import errno
import hashlib
import mmap
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time


MIB = 1 << 20
CASES = [('inside', 8192, 4096), ('unit_cross', 126976, 8192), ('whole', 0, MIB)]


def command(*args, env=None):
    return sp.run(args, env=env, text=True, capture_output=True, check=True, timeout=30).stdout


def mounted(point):
    return sp.run(['findmnt', '-rn', '-M', point], stdout=sp.DEVNULL, timeout=5).returncode == 0


def run(cli, scratch, grain, pilot):
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_CONTENT_CHUNK_SIZE=str(grain), TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='14' * 32)
    with tempfile.TemporaryDirectory(prefix='qa-grain-', dir=scratch) as root:
        root = Path(root)
        point = root / 'mount'
        point.mkdir()
        member = root / 'member.img'
        with member.open('xb') as f:
            f.truncate(128 * MIB)
        name = 'qagrain' + secrets.token_hex(5)
        owner = None

        def ctl(*args):
            return command(cli, *args, env=env)

        def mount(phase, *options):
            nonlocal owner
            assert owner is None and not mounted(point)
            log = root / (phase + '.log')
            with log.open('xb') as out:
                owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                                  '-o', 'noatime', *options, '--devices', member], env=env,
                                 stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
            end = time.monotonic() + 15
            while owner.poll() is None and time.monotonic() < end:
                if mounted(point):
                    status = sp.run([cli, 'pool', 'status', name], env=env, capture_output=True, timeout=5)
                    if status.returncode == 0:
                        return
                time.sleep(.025)
            raise AssertionError(log.read_text())

        def export():
            nonlocal owner
            ctl('pool', 'export', name)
            assert owner.wait(timeout=10) == 0 and not mounted(point)
            owner = None

        try:
            ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
            if pilot:
                env['TIDEFS_EXPERIMENT_CONTENT_UNITS'] = '1'
            mount('write')
            for label, _, _ in CASES:
                data = hashlib.shake_256(label.encode()).digest(MIB)
                with (point / label).open('xb') as f:
                    assert f.write(data) == len(data)
                    f.flush()
                    os.fsync(f.fileno())
            fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
            export()
            if pilot:
                # Check that the real filesystem publisher emitted the opted
                # mapping before trusting any successful read as a routing proof.
                with member.open('rb') as image:
                    stored = image.read(16 * MIB)
                hits = []
                start = 0
                while (pos := stored.find(b'VFSCMAN2', start)) != -1:
                    start = pos + 8
                    if stored[pos + 40:pos + 44] == b'NIT1':
                        hits.append(pos)
                assert hits, 'the ordinary write did not publish an authenticated mapping'
                print(f'PILOT manifest rows={len(hits)}', flush=True)
            mount('read', '--read-only')
            assert 'ro' in command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').strip().split(',')
            for label, off, count in CASES:
                expected = hashlib.shake_256(label.encode()).digest(MIB)[off:off + count]
                fd = os.open(point / label, os.O_RDONLY | os.O_DIRECT)
                try:
                    with mmap.mmap(-1, count) as buf:
                        os.write(2, f'GRAIN-BEGIN {grain} {label} {count} {int(pilot)}\n'.encode())
                        assert os.preadv(fd, [buf], off) == count
                        os.write(2, b'GRAIN-END\n')
                        assert buf[:] == expected, label
                finally:
                    os.close(fd)
            if pilot:
                expected = hashlib.shake_256(b'inside').digest(MIB)
                marker = expected[:64]
                body = stored.index(marker)
                assert stored.find(marker, body + len(marker)) == -1
                assert stored[body - 44:body - 36] == b'VFSCHNK1'
                fd = os.open(point / 'inside', os.O_RDONLY | os.O_DIRECT)
                with member.open('r+b', buffering=0) as image:
                    def fault(pos, offset, count, refused):
                        original = os.pread(image.fileno(), 1, pos)
                        assert len(original) == 1
                        assert os.pwrite(image.fileno(), bytes([original[0] ^ 1]), pos) == 1
                        try:
                            with mmap.mmap(-1, count) as buf:
                                try:
                                    actual = os.preadv(fd, [buf], offset)
                                except OSError as err:
                                    assert refused and err.errno == errno.EIO, err
                                else:
                                    assert not refused and actual == count
                                    assert buf[:] == expected[offset:offset + count]
                        finally:
                            assert os.pwrite(image.fileno(), original, pos) == 1
                    try:
                        fault(body - 44 + 20, 8192, 4096, True)
                        fault(body + 8192, 8192, 4096, True)
                        fault(body + 6 * (128 << 10), 8192, 4096, False)
                        fault(body + 6 * (128 << 10), 0, MIB, True)
                    finally:
                        os.close(fd)
                print('PILOT header/covered faults: EIO; unrelated unit exact; full read: EIO', flush=True)
            export()
        finally:
            if owner is not None:
                if owner.poll() is None:
                    owner.kill()
                owner.wait(timeout=10)
            if mounted(point):
                command('umount', '--no-canonicalize', point)
            assert not mounted(point)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('sha256')
    args = parser.parse_args()
    assert os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert command('findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE').strip() == 'tmpfs'
    assert not any(Path('/run/tidefs').iterdir())
    cli = args.cli.resolve(strict=True)
    assert hashlib.sha256(cli.read_bytes()).hexdigest() == args.sha256
    for grain, pilot in [(128 << 10, False), (MIB, False), (MIB, True)]:
        run(cli, args.scratch.resolve(strict=True), grain, pilot)


if __name__ == '__main__':
    main()
