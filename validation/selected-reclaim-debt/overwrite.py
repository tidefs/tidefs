#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check debt admission and cold recovery through a private local FUSE mount."""
import argparse
import contextlib
import errno
import hashlib
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time


def run(args, area):
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_TEST_DEBT_MEDIA=str(area), TIDEFS_FUSE_OP_DIAGNOSTICS='1')
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='41' * 32)
    fixture = [args.fixture, 'mounted_overwrite_debt_media', '--ignored', '--nocapture']
    sp.run(fixture, env=env, check=True, timeout=30)
    mount = area / 'mount'
    mount.mkdir()
    old = bytes([0x31]) * 8192
    new = bytes([0x5C]) * 8192

    @contextlib.contextmanager
    def mounted(name, *, read_only=False, want_trial=True):
        member = area / name
        log = area / f'{name}.log'
        guid, _, _ = (area / f'{name}.meta').read_text().splitlines()
        flags = ['--read-only'] if read_only else []
        child = env | {'TIDEFS_TEST_DEBT_POOL_GUID': guid} if want_trial and not read_only else env
        with log.open('wb') as out:
            owner = sp.Popen([args.cli, 'pool', 'import', 'tidefs', '--foreground', '--mountpoint',
                              mount, '--coherency', 'strict', '-o', 'noatime', *flags, '--devices', member],
                             env=child, stdin=sp.DEVNULL, stdout=out, stderr=out)
        try:
            deadline = time.monotonic() + 15
            while not mount.is_mount() and owner.poll() is None:
                assert time.monotonic() < deadline, log.read_text()
                time.sleep(.025)
            if not read_only and not want_trial:
                assert not mount.is_mount() and owner.wait(timeout=5) != 0, log.read_text()
                assert 'selected reclaim debt format requires read-only open' in log.read_text(), log.read_text()
            else:
                assert mount.is_mount(), log.read_text()
            yield owner
        except BaseException:
            print(log.read_text(), flush=True)
            raise
        finally:
            if owner.poll() is None:
                if read_only:
                    sp.run([args.cli, 'pool', 'export', 'tidefs'], check=True, timeout=15,
                           env=env, stdout=sp.DEVNULL)
                else:
                    owner.kill()  # No destructor sync before the recovery check.
                owner.wait(timeout=15)
            if any(line.split()[4] == str(mount) for line in Path('/proc/self/mountinfo').read_text().splitlines()):
                sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)
        assert not list(Path('/sys/fs/fuse/connections').iterdir())

    def refuses(call, errors):
        try:
            call()
        except OSError as error:
            assert error.errno in errors, error
        else:
            raise AssertionError('operation did not refuse')

    with mounted('cut', want_trial=False):
        pass
    for name in ('cut', 'selected', 'full', 'damaged'):
        with mounted(name) as owner:
            path = mount / 'file'
            fd = os.open(path, os.O_RDWR)
            try:
                assert os.pread(fd, len(old), 0) == old
                refuses(lambda: os.unlink(path), (errno.EIO, errno.EROFS))
                if name == 'full':
                    with (area / name).open('rb') as disk:
                        prior = hashlib.file_digest(disk, 'sha256').digest()
                    refuses(lambda: os.pwrite(fd, new, 0), (errno.ENOSPC,))
                    assert os.pread(fd, len(old), 0) == old
                    with (area / name).open('rb') as disk:
                        assert hashlib.file_digest(disk, 'sha256').digest() == prior
                    continue
                assert os.pwrite(fd, new, 0) == len(new)
                assert os.pread(fd, len(new), 0) == new
                refuses(lambda: os.pwrite(fd, old, 0), (errno.ENOSPC,))
                if name == 'damaged':
                    offset = int((area / 'damaged.meta').read_text().splitlines()[1])
                    with (area / name).open('r+b', buffering=0) as disk:
                        prior = os.pread(disk.fileno(), 1, offset)
                        assert len(prior) == 1
                        try:
                            assert os.pwrite(disk.fileno(), bytes([prior[0] ^ 1]), offset) == 1
                            os.fsync(disk.fileno())
                            disk.seek(0)
                            before = hashlib.file_digest(disk, 'sha256').digest()
                            refuses(lambda: os.fsync(fd), (errno.EIO,))
                            disk.seek(0)
                            assert hashlib.file_digest(disk, 'sha256').digest() == before
                        finally:
                            assert os.pwrite(disk.fileno(), prior, offset) == 1
                            os.fsync(disk.fileno())
                if name in ('selected', 'damaged'):
                    os.fsync(fd)
                owner.kill()
                owner.wait(timeout=10)
            finally:
                try:
                    os.close(fd)
                except OSError as error:
                    assert error.errno in (errno.ENOTCONN, errno.EIO), error
    for name in ('cut', 'selected', 'full', 'damaged'):
        with mounted(name, read_only=True):
            assert (mount / 'file').read_bytes() == (new if name in ('selected', 'damaged') else old)
    sp.run(fixture, env=env, check=True, timeout=30)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'fixture', 'scratch'):
        parser.add_argument(name, type=lambda p: Path(p).resolve(strict=True))
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run/tidefs').is_mount()
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    with tempfile.TemporaryDirectory(prefix='mounted-overwrite.', dir=args.scratch) as root:
        run(args, Path(root))


if __name__ == '__main__':
    main()
