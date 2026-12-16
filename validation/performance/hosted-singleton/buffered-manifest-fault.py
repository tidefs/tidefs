#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify cold metadata and warm body error handling on a disposable member."""

import argparse
import errno
import json
import hashlib
import mmap
import os
import secrets
import signal
import struct
import subprocess as sp
import tempfile
import time
from pathlib import Path


CHUNK = 128 << 10
SIZE = 8 * CHUNK


def command(*argv, env=None):
    p = sp.run(argv, env=env, text=True, capture_output=True, timeout=30)
    if p.returncode:
        raise RuntimeError((argv, p.returncode, p.stdout, p.stderr))
    return p.stdout.strip()


def ready(test, process):
    deadline = time.monotonic() + 10
    while not test():
        assert process.poll() is None and time.monotonic() < deadline, 'mount or service not ready'
        time.sleep(.025)


def stop(process):
    if process and process.poll() is None:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=10)
        except sp.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)


def run(cli, scratch, admission):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    assert not command('zpool', 'list', '-Ho', 'name')
    mounts = {'/run'} if admission != 'not_configured' else {'/run', '/run/tidefs'}
    found = command('findmnt', '-rn', '-T', '/run/tidefs', '-o', 'TARGET,FSTYPE')
    assert all(kind == 'tmpfs' and mount in mounts
               for mount, kind in (line.split() for line in found.splitlines())), found
    assert not any(Path('/run/tidefs').iterdir())
    if admission != 'not_configured':
        policy = Path('/run/tidefs/cache-ram')
        policy.mkdir()
        (policy / 'limit').write_text('1\n' if admission == 'reserved' else '0\n')
        if admission == 'reserved':
            (policy / 'slot-0').touch()
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32, TIDEFS_CONTENT_CHUNK_SIZE=str(CHUNK))
    name = 'qamanifest' + secrets.token_hex(4)
    with tempfile.TemporaryDirectory(prefix='manifest-fault-', dir=scratch) as root:
        root = Path(root)
        point, member = root / 'mount', root / 'member'
        point.mkdir()
        with member.open('xb') as f:
            f.truncate(128 << 20)
        a, b = point / 'a', point / 'b'
        files = {path: hashlib.shake_256(path.name.encode()).digest(SIZE) for path in (a, b)}
        owner = None

        def mount(phase, readonly=True):
            args = [cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                    '-o', 'noatime', '--devices', member]
            config = dict(env)
            if readonly:
                args.append('--read-only')
            with (root / phase).open('xb') as log:
                proc = sp.Popen(args, env=config, stdout=log, stderr=sp.STDOUT, start_new_session=True)
            try:
                ready(lambda: os.path.ismount(point), proc)
                ready(lambda: sp.run([cli, 'pool', 'status', name], env=env, stdout=sp.DEVNULL,
                                     stderr=sp.DEVNULL, timeout=2).returncode == 0, proc)
            except BaseException:
                stop(proc)
                print((root / phase).read_text(), flush=True)
                raise
            return proc

        def export():
            command(cli, 'pool', 'export', name, env=env)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(point)

        def charge():
            status = json.loads(command(cli, 'pool', 'status', name, '--json', env=env))
            assert status['mounted_cache_host_admission'] == admission, status
            data = status['mounted_read_cache']
            narrow = json.loads(command(cli, 'pool', 'status', name, '--cache-only', '--json', env=env))
            assert narrow['pool_uuid'] == status['pool_uuid'], narrow
            assert narrow['mounted_read_cache'] == data, (narrow, data)
            manifest_bytes = data['buffered_manifest_bytes']
            assert 0 <= manifest_bytes <= data['retained_bytes'], data
            rows = {row['dataset_id']: row for row in data['datasets']}
            assert sum(row['retained_bytes'] for row in rows.values()) == data['retained_bytes'], data
            assert sum(row['buffered_manifest_bytes'] for row in rows.values()) == manifest_bytes, data
            if manifest_bytes:
                row = rows['0' * 32]
                assert row['buffered_manifest_bytes'] == manifest_bytes <= row['retained_bytes'], row
            text = command(cli, 'pool', 'status', name, env=env)
            line = f'buffered manifest: {manifest_bytes} bytes'
            assert f'    {line}' in text.splitlines(), text
            if manifest_bytes:
                assert f'      {line}' in text.splitlines(), text
            return manifest_bytes

        def probe(path, chunk, damaged=False):
            fd = os.open(path, os.O_RDONLY)
            try:
                # One advised read per offset, so Linux does not prefetch a
                # later fault witness or warm the daemon's repeated window.
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                offset = chunk * CHUNK
                os.posix_fadvise(fd, offset, CHUNK, os.POSIX_FADV_DONTNEED)
                try:
                    data = os.pread(fd, CHUNK, offset)
                except OSError as error:
                    assert damaged and error.errno == errno.EIO, error
                else:
                    assert not damaged, (path, chunk, len(data))
                    assert data == files[path][offset:offset + CHUNK]
            finally:
                os.close(fd)

        def unique(image, needle):
            i = image.find(needle)
            assert i >= 0 and image.find(needle, i + 1) < 0, (i, needle[:8])
            return i

        def flip(fd, at):
            old = os.pread(fd, 1, at)
            assert len(old) == 1 and os.pwrite(fd, bytes([old[0] ^ 1]), at) == 1
            os.fsync(fd)

        try:
            command(cli, 'pool', 'create', name, '--no-mount', '--file-devices', '--devices', member, env=env)
            owner = mount('seed', readonly=False)
            for path, data in files.items():
                with path.open('xb', buffering=0) as writer:
                    assert writer.write(data) == SIZE
                    os.fsync(writer.fileno())
            fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
            inode = a.stat().st_ino
            export()
            owner = None
            with member.open('r+b', buffering=0) as disk:
                with mmap.mmap(disk.fileno(), 0, access=mmap.ACCESS_READ) as media:
                    candidates = []
                    for magic in (b'VFSCMAN1', b'VFSCMAN2'):
                        at = media.find(magic)
                        while at >= 0:
                            disk_inode, _, size, grain = struct.unpack_from('<QQQI', media, at + 12)
                            if (disk_inode, size, grain) == (inode, SIZE, CHUNK):
                                candidates.append(at)
                            at = media.find(magic, at + 1)
                    assert len(candidates) == 1, candidates
                    manifest = candidates[0] + 52 + 24
                    body = unique(media, files[a][4 * CHUNK:4 * CHUNK + 32])
                owner = mount('faults')
                assert charge() == 0
                flip(disk.fileno(), manifest)
                probe(a, 0, damaged=True)
                flip(disk.fileno(), manifest)
                probe(a, 1)
                retained = charge()
                print(f'{admission}: buffered manifest charged {retained} bytes after verified read', flush=True)
                if admission == 'bypassed':
                    assert retained == 0
                    flip(disk.fileno(), manifest)
                    try:
                        probe(a, 2, damaged=True)
                    finally:
                        flip(disk.fileno(), manifest)
                    assert charge() == 0
                else:
                    if admission == 'reserved':
                        assert 0 < retained <= 32 << 10
                    flip(disk.fileno(), manifest)
                    try:
                        probe(a, 2)
                        assert charge() == retained
                        flip(disk.fileno(), body)
                        try:
                            probe(a, 4, damaged=True)
                        finally:
                            flip(disk.fileno(), body)
                        probe(b, 1)
                        assert charge() == retained
                        probe(a, 6, damaged=True)
                        assert charge() == 0
                    finally:
                        flip(disk.fileno(), manifest)
                probe(a, 7)
            export()
            owner = mount('recovery')
            assert charge() == 0
            for path, data in files.items():
                assert path.read_bytes() == data
            export()
            owner = None
            if admission == 'bypassed':
                print('PASS: bypass retained no manifest; damaged member refused; exact reopen')
            else:
                print('PASS: cold damaged manifest EIO; retained metadata exact; damaged body EIO; eviction EIO; exact reopen')
        finally:
            stop(owner)
            if os.path.ismount(point):
                command('umount', '--no-canonicalize', point)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('cli', 'scratch'):
        parser.add_argument(key, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('--admission', choices=('not_configured', 'reserved', 'bypassed'), default='not_configured')
    args = parser.parse_args()
    run(args.cli, args.scratch, args.admission)
