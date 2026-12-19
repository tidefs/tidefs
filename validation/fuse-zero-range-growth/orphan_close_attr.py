#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a held descriptor's final attributes after an unlinked writer closes."""
import argparse
import errno
import os
from pathlib import Path
import stat
import subprocess as sp
import tempfile
import time

from symlink_hard_link import Pool, require_errno, require_private_runtime, sync_dirs


def identity(info):
    return info.st_dev, info.st_ino, stat.S_IFMT(info.st_mode), info.st_uid, info.st_gid


def attributes(info):
    return identity(info), info.st_size, stat.S_IMODE(info.st_mode), info.st_mtime_ns, info.st_nlink


def exercise(root, profile, stock):
    path = root / 'orphan'
    with path.open('xb', buffering=0) as writer:
        writer_fd = writer.fileno()
        os.fchmod(writer_fd, 0o640)
        assert writer.write(b'initial') == 7
        os.fsync(writer_fd)
        held = os.open(path, os.O_PATH | os.O_NOFOLLOW)
        try:
            before = os.fstat(held)
            assert stat.S_ISREG(before.st_mode) and before.st_nlink == 1 and before.st_size == 7, before
            path.unlink()
            require_errno(errno.ENOENT, path.lstat)
            payload = b'written through a descriptor after the last unlink'
            assert writer.write(payload) == len(payload)
            os.fchmod(writer_fd, 0o604)
            os.fsync(writer_fd)
            final = os.fstat(writer_fd)
            assert identity(final) == identity(before) and final.st_nlink == 0, (before, final)
            assert final.st_size == 7 + len(payload) and stat.S_IMODE(final.st_mode) == 0o604, final
            writer.close()
            # Wait past the writeback attribute TTL, not just for name eviction.
            time.sleep(5.25)
            for replaced in (False, True):
                if replaced:
                    path.write_bytes(b'new')
                    new = path.lstat()
                    assert new.st_ino != before.st_ino and new.st_nlink == 1 and new.st_size == 3, new
                actual = attributes(os.fstat(held))
                if stock:
                    assert actual[0] == identity(before) and actual[-1] == 0, actual
                    assert actual[2] == stat.S_IMODE(before.st_mode), (actual, attributes(final))
                    if profile == 'strict':
                        assert actual[1:4] == attributes(before)[1:4], (actual, attributes(before))
                else:
                    assert actual == attributes(final), (actual, attributes(final))
            path.unlink()
        finally:
            os.close(held)
    sync_dirs(root)


def compare(cli, scratch, stock):
    require_private_runtime()
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='orphan-close-attr-', dir=scratch) as work:
        work = Path(work)
        ext4 = work / 'ext4'
        ext4.mkdir()
        exercise(ext4, "ext4", False)
        print('ext4: held descriptor keeps final size, mode, and mtime with zero links', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            try:
                pool.seed()
                pool.mount('live', *options)
                exercise(pool.mnt, profile, stock)
                outcome = 'stock mode from unlink' if stock else 'retained final size, mode, and mtime'
                print(f'{profile}, before and after pathname reuse: {outcome}', flush=True)
                pool.export()
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--stock', action='store_true', help='require stale unlink-time attributes after close')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.stock)
