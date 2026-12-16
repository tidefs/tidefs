# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Fill, release and refill a disposable mounted raw singleton."""

import argparse
import errno
import hashlib
import os
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path


MIB = 1 << 20
CHUNK = 128 << 10
CAPACITY = 256 * MIB


def available(mount):
    stats = os.statvfs(mount)
    return stats.f_bavail * stats.f_frsize


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def bytes_at(seed, offset, length):
    return hashlib.shake_256(f'{seed}:{offset}'.encode()).digest(length)


def fill(path, seed, *, existing=False, snapshot_at=None):
    digest = hashlib.sha256()
    written = 0
    with path.open('r+b' if existing else 'xb', buffering=0) as file:
        while written < CAPACITY:
            data = bytes_at(seed, written, CHUNK)
            try:
                count = file.write(data)
            except OSError as error:
                if error.errno != errno.ENOSPC:
                    raise
                break
            digest.update(data[:count])
            written += count
            if snapshot_at is not None and written == 4 * MIB:
                os.fsync(file.fileno())
                snapshot_at(digest.hexdigest())
            if count != len(data):
                break
        os.fsync(file.fileno())
    assert 0 < written < CAPACITY, written
    assert path.stat().st_size == written
    with path.open('rb', buffering=0) as file:
        # Avoid filling the same live read cache twice before the cold check.
        for offset in {0, (written - 1) // CHUNK * CHUNK}:
            data = bytes_at(seed, offset, min(CHUNK, written - offset))
            file.seek(offset)
            assert file.read(len(data)) == data
    return written, digest.hexdigest()


def verify(path, length, digest):
    assert path.stat().st_size == length
    observed = hashlib.sha256()
    seen = 0
    with path.open('rb', buffering=0) as file:
        while data := file.read(CHUNK):
            observed.update(data)
            seen += len(data)
            if seen % (2 * MIB) == 0:
                os.posix_fadvise(file.fileno(), seen - 2 * MIB, 2 * MIB, os.POSIX_FADV_DONTNEED)
    assert seen == length and observed.hexdigest() == digest


def exercise(cli, work, profile, truncate, retain, cut_after_truncate):
    pool = 'unlink' + secrets.token_hex(5)
    env = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
    image = work / 'member'
    with image.open('xb') as file:
        file.truncate(CAPACITY)

    def command(*args, **kwargs):
        return sp.run(args, timeout=30, check=True, **kwargs)

    loop = command('losetup', '--find', '--show', image, capture_output=True, text=True).stdout.strip()
    owner = mount = None

    def start(kind, *flags):
        nonlocal owner, mount
        mount = work / kind
        mount.mkdir()
        log = work / f'{kind}.log'
        with log.open('xb') as output:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--coherency', profile,
                              '--mountpoint', mount, *flags, '--devices', loop],
                             env=env, stdin=sp.DEVNULL, stdout=output, stderr=sp.STDOUT)
        until = time.monotonic() + 15
        while time.monotonic() < until:
            assert owner.poll() is None, log.read_text()
            if mount.is_mount():
                return
            time.sleep(0.05)
        raise RuntimeError(f'{kind} import did not mount: {log}')

    def stop_after_loss():
        nonlocal owner
        if owner is None:
            return
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=15)
        mounted = sp.run(['findmnt', '-rn', '-M', mount], stdout=sp.DEVNULL, timeout=5)
        if mounted.returncode == 0:
            command('umount', '-l', mount)
        owner = None

    try:
        command('udevadm', 'settle')
        command(cli, 'pool', 'create', pool, '--zero', '--no-mount', '--devices', loop, env=env)
        start('live')
        witness = bytes_at('guard', 0, CHUNK)
        with (mount / 'guard').open('xb', buffering=0) as file:
            assert file.write(witness) == len(witness)
            os.fsync(file.fileno())
        sync_directory(mount)
        initial = available(mount)
        retained_digest = None

        def snapshot_at(digest):
            nonlocal retained_digest
            command(cli, 'snapshot', 'create', f'{pool}@prefix', env=env)
            retained_digest = digest

        target = mount / 'fill'
        if truncate:
            with target.open('xb'):
                pass
            command('setfacl', '-m', 'u:65534:r--', target)
            metadata = target.stat()
            acl = os.getxattr(target, 'system.posix_acl_access')
        first, _ = fill(target, 1, existing=truncate, snapshot_at=snapshot_at if retain else None)
        assert first > 240 * MIB, first
        print(f'{profile}: first fsynced={first}, initial available={initial}', flush=True)
        threshold = (initial * 99 + 99) // 100
        if truncate:
            with target.open('r+b', buffering=0) as file:
                file.truncate(0)
                retry_start = time.monotonic()
                os.fsync(file.fileno())
                sync_ms = (time.monotonic() - retry_start) * 1000
                assert os.fstat(file.fileno()).st_size == 0
            print(f'{profile}: zero-truncate sync={sync_ms:.3f} ms', flush=True)
            if cut_after_truncate:
                stop_after_loss()
                start('empty', '--read-only')
                target = mount / 'fill'
                cold = target.stat()
                assert cold.st_size == 0 and cold.st_ino == metadata.st_ino
                assert os.getxattr(target, 'system.posix_acl_access') == acl
                assert (mount / 'guard').read_bytes() == witness
                print(f'{profile}: exact synced zero EOF after owner loss', flush=True)
                command(cli, 'pool', 'export', pool, env=env)
                assert owner.wait(timeout=15) == 0
                owner = None
                start('refill')
                target = mount / 'fill'
            # The live arm proceeds with no delay or admin request.
            second, digest = fill(target, 2, existing=True)
        else:
            target.unlink()
            sync_directory(mount)
            start_time = time.monotonic()
            for at in (0, 1, 3, 10, 30, 120):
                time.sleep(max(0, start_time + at - time.monotonic()))
                restored = available(mount)
                assert (mount / 'guard').read_bytes() == witness
                print(f'+{at}s: available={restored}', flush=True)
                if restored >= threshold:
                    break
            second, digest = fill(mount / 'refill', 2)
        print(f'{profile}: second fsynced={second}', flush=True)
        assert owner.poll() is None
        stop_after_loss()
        start('cold', '--read-only')
        if truncate:
            target = mount / 'fill'
            cold = target.stat()
            assert (cold.st_ino, cold.st_mode, cold.st_uid, cold.st_gid, cold.st_nlink) == (
                metadata.st_ino, metadata.st_mode, metadata.st_uid, metadata.st_gid, metadata.st_nlink,
            )
            assert os.getxattr(target, 'system.posix_acl_access') == acl
            verify(target, second, digest)
            if retain:
                extracted = work / 'snapshot-file'
                command(cli, 'snapshot', 'extract', f'{pool}@prefix', 'fill', '--output', extracted, env=env)
                assert retained_digest is not None
                verify(extracted, 4 * MIB, retained_digest)
                extracted.unlink()
                print(f'{profile}: retained snapshot exact', flush=True)
        else:
            assert not (mount / 'fill').exists()
            verify(mount / 'refill', second, digest)
        assert (mount / 'guard').read_bytes() == witness
        print(f'{profile}: exact cold read after owner loss', flush=True)
        command(cli, 'pool', 'export', pool, env=env)
        assert owner.wait(timeout=15) == 0
        owner = None
        if truncate:
            floor = first - (5 * MIB if retain else 0)
            assert second >= floor, (floor, second)
        else:
            assert restored >= threshold and second >= first, (initial, restored, first, second)
    finally:
        stop_after_loss()
        command('losetup', '-d', loop)
        image.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--profile', choices=('strict', 'writeback'), required=True)
    parser.add_argument('--truncate', action='store_true', help='sync zero EOF and refill the same file immediately')
    parser.add_argument('--retain', action='store_true', help='keep a snapshot of the first 4 MiB')
    parser.add_argument('--cut-after-truncate', action='store_true',
                        help='kill the owner and verify zero EOF before writable refill')
    args = parser.parse_args()
    if (args.retain or args.cut_after_truncate) and not args.truncate:
        parser.error('--retain and --cut-after-truncate require --truncate')
    work = Path(tempfile.mkdtemp(prefix='unlink-refill-', dir=args.scratch.resolve(strict=True)))
    print(f'fixture: {work}', flush=True)
    exercise(args.cli.resolve(strict=True), work, args.profile, args.truncate,
             args.retain, args.cut_after_truncate)


if __name__ == '__main__':
    main()
