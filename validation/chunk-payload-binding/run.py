#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare filesystem chunk wire bytes and cold reads on real Linux FUSE."""

import argparse
import errno
import hashlib
import mmap
import os
from pathlib import Path
import struct
import subprocess as sp
import tempfile
import time


GRAIN = 65536
WIRE = struct.Struct('<8sHHQQQQ')
PAYLOAD = hashlib.shake_256(b'chunk binding mounted fixture').digest(GRAIN) + b'x' * GRAIN + b'y' * 11000


def frames(member, inode, codec):
    found = {}
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        start = 0
        while (pos := media.find(b'VFSCHNK1', start)) != -1:
            start = pos + 8
            if pos + WIRE.size > len(media):
                continue
            _, fmt, algorithm, ino, version, index, length = WIRE.unpack_from(media, pos)
            if fmt != 6 or ino != inode:
                continue
            assert version and index < 3 and length <= GRAIN
            assert algorithm == (0 if index == 0 else codec), (index, algorithm, codec)
            wire = media[pos:pos + WIRE.size + length]
            assert len(wire) == WIRE.size + length
            if not algorithm:
                assert wire[WIRE.size:] == PAYLOAD[index * GRAIN:(index + 1) * GRAIN]
            existing = found.setdefault(index, wire)
            assert wire == existing, (ino, version, index)
    assert found.keys() == {0, 1, 2}, found.keys()
    return [found[i] for i in sorted(found)]


def exercise(algorithm, scratch, name, codec, writer, reader):
    with tempfile.TemporaryDirectory(prefix='chunk-bind.', dir=scratch) as path:
        base = Path(path)
        point = base / 'mount'
        point.mkdir()
        member = base / 'member'
        with member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 256 << 20)
            os.fsync(f.fileno())
        env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
        env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32, TIDEFS_CONTENT_CHUNK_SIZE=str(GRAIN))
        log = base / 'owner.log'
        owner = None

        def ctl(binary, *args):
            return sp.run([binary, 'pool', *args], env=env, stdin=sp.DEVNULL,
                          stdout=sp.PIPE, check=True, timeout=30)

        def mount(binary, readonly=False):
            nonlocal owner
            flags = ['--read-only'] if readonly else []
            with log.open('ab') as out:
                owner = sp.Popen([binary, 'pool', 'import', name, '--foreground', '--mountpoint',
                                  point, '-o', 'noatime', *flags, '--devices', member],
                                 env=env, stdin=sp.DEVNULL, stdout=out, stderr=out)
            until = time.monotonic() + 15
            while not point.is_mount():
                assert owner.poll() is None and time.monotonic() < until
                time.sleep(.025)

        def detach():
            sp.run(['umount', '--lazy', '--no-canonicalize', point], check=True, timeout=10)

        try:
            ctl(writer, 'create', name, '--file-devices', '--no-mount', '--devices', member)
            if codec:
                ctl(writer, 'set', name, 'compression.algorithm=' + algorithm, '--devices', member)
            mount(writer)
            p = point / 'file'
            p.touch(exist_ok=False)
            d = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(d)
            finally:
                os.close(d)
            ino = p.stat().st_ino
            fd = os.open(p, os.O_RDWR)
            cut = False
            try:
                assert os.write(fd, PAYLOAD) == len(PAYLOAD)
                os.fsync(fd)
                owner.kill()
                assert owner.wait(timeout=15) == -9
                owner = None
                detach()
                cut = True
            finally:
                try:
                    os.close(fd)
                except OSError as error:
                    if not cut or error.errno != errno.ENOTCONN:
                        raise
            wire = frames(member, ino, codec)
            mount(reader, readonly=True)
            for _ in range(2):
                assert p.stat().st_ino == ino and p.read_bytes() == PAYLOAD
            ctl(reader, 'export', name)
            assert owner.wait(timeout=20) == 0 and not point.is_mount()
            owner = None
            return wire
        except BaseException:
            if log.exists():
                print(log.read_text()[-5000:], flush=True)
            raise
        finally:
            if owner is not None and owner.poll() is None:
                owner.kill()
                owner.wait(timeout=15)
            if point.is_mount():
                detach()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('control', 'candidate', 'scratch'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run/tidefs').is_mount()
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    for alg, codec in [('off', 0), ('zstd', 1), ('lz4', 2)]:
        a = exercise(alg, args.scratch, 'qachunkbind', codec, args.control, args.candidate)
        b = exercise(alg, args.scratch, 'qachunkbind', codec, args.candidate, args.control)
        assert a == b, (alg, [len(f) for f in a], [len(f) for f in b])
        print(alg, 'exact frame lengths', [len(f) for f in a],
              'SHA-256', hashlib.sha256(b''.join(a)).hexdigest(),
              'and exact cold reads in both directions', flush=True)
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    main()
