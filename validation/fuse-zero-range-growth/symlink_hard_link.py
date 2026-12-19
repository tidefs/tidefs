#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare symlink hard links on ext4 and local Linux FUSE."""
import argparse
import errno
import os
from pathlib import Path
import stat
import subprocess as sp
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, require_private_runtime


PAYLOAD = b'unrelated regular file\n'
TARGETS = (b'existing-target', b'nonexistent-' + b'x' * 190 + b'\xff')


def require_errno(number, action, *args, **kwargs):
    try:
        action(*args, **kwargs)
    except OSError as error:
        assert error.errno == number, (action, args, error)
    else:
        raise AssertionError((action, args, number))


def sync_dirs(*paths):
    for path in paths:
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def require_symlink(path, ino, links, target):
    info = os.lstat(path)
    assert stat.S_ISLNK(info.st_mode), info
    assert (info.st_ino, info.st_nlink, info.st_size) == (ino, links, len(target)), info
    assert os.readlink(path) == target
    return info


def exercise(root, reference=False):
    (root / 'aliases').mkdir()
    referent = root / 'existing-target'
    with referent.open('xb', buffering=0) as writer:
        assert writer.write(PAYLOAD) == len(PAYLOAD)
        os.fsync(writer.fileno())
    regular = root / 'regular-alias'
    os.link(referent, regular, follow_symlinks=False)
    assert regular.stat().st_ino == referent.stat().st_ino and regular.stat().st_nlink == 2
    regular.unlink()
    require_errno(errno.EPERM, os.link, root / 'aliases', root / 'illegal-dir-link', follow_symlinks=False)
    aliases = []
    for i, target in enumerate(TARGETS):
        source = os.fsencode(root / f'original-{i}')
        alias = os.fsencode(root / 'aliases' / f'alias-{i}')
        os.symlink(target, source)
        before = os.lstat(source)
        ino = before.st_ino
        assert ino != referent.stat().st_ino
        if reference:
            require_errno(errno.EOPNOTSUPP, os.link, source, alias, follow_symlinks=False)
            assert not os.path.lexists(alias)
            require_symlink(source, ino, 1, target)
            continue
        os.link(source, alias, follow_symlinks=False)
        linked = require_symlink(source, ino, 2, target)
        assert linked.st_mtime_ns == before.st_mtime_ns and linked.st_ctime_ns >= before.st_ctime_ns
        assert require_symlink(alias, ino, 2, target).st_ctime_ns == linked.st_ctime_ns
        require_errno(errno.EEXIST, os.link, source, referent, follow_symlinks=False)
        assert referent.stat().st_nlink == 1 and referent.read_bytes() == PAYLOAD
        os.unlink(source)
        assert not os.path.lexists(source)
        require_symlink(alias, ino, 1, target)
        aliases.append((source, alias, ino, target))
    sync_dirs(root / 'aliases', root)
    return aliases


def compare(cli, scratch, reference):
    require_private_runtime()
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='symlink-hard-link-', dir=scratch) as work:
        work = Path(work)
        ext4 = work / 'ext4'
        ext4.mkdir()
        assert len(exercise(ext4)) == len(TARGETS)
        print('ext4: both symlink aliases kept their own inode and target after unlink', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            try:
                pool.seed()
                pool.mount('live', *options)
                uuid = pool.status()['pool_uuid']
                aliases = exercise(pool.mnt, reference)
                if reference:
                    print(f'{profile}: stock rejected both symlinks with EOPNOTSUPP', flush=True)
                    pool.export()
                    continue
                assert len(aliases) == len(TARGETS)
                pool.kill()
                pool.mount('recovery', *options)
                assert pool.status()['pool_uuid'] == uuid
                for source, alias, ino, target in aliases:
                    assert not os.path.lexists(source)
                    require_symlink(alias, ino, 1, target)
                    os.unlink(alias)
                sync_dirs(pool.mnt / 'aliases')
                assert (pool.mnt / 'existing-target').read_bytes() == PAYLOAD
                pool.export()
                pool.mount('read-only', *options, '--read-only')
                assert sorted(p.name for p in (pool.mnt / 'aliases').iterdir()) == []
                assert (pool.mnt / 'existing-target').read_bytes() == PAYLOAD
                pool.export()
                print(f'{profile}: exact surviving links after owner kill; final unlink and clean reopen', flush=True)
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', action='store_true', help='require the old symlink refusal')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.reference)
