#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check ordinary writes under the retained root mount's sync policy."""

import argparse
import errno
import fcntl
import os
from pathlib import Path
import subprocess as sp
import tempfile

from cache_lifecycle import scan, unmount


PATCH = b'sync-mount reply'
OFFSET = 4093


def synchronous(mount):
    options = sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'OPTIONS'],
                              text=True, timeout=5)
    return 'sync' in options.strip().split(',')


def run(cli, scratch, fault, profile):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='root-remount-sync-', dir=scratch) as root:
        root = Path(root)
        failures = []
        for phase in ('initial-fault', 'remount-fault', 'remount-healthy', 'async-control'):
            pool = scan.Pool(cli, root / phase, b's')
            target = pool.name + '/root'
            arm, hit = pool.row / 'armed', pool.row / 'hit'
            inject = phase != 'remount-healthy'
            sync = phase != 'async-control'
            try:
                pool.seed()
                if inject:
                    pool.env.update(LD_PRELOAD=str(fault), TIDEFS_TEST_MMAP_ARM=str(arm),
                                    TIDEFS_TEST_MMAP_MEMBER=str(pool.member),
                                    TIDEFS_TEST_MMAP_HIT=str(hit))
                pool.mount('initial', '--coherency', profile, '--options',
                           'sync,noatime' if sync else 'async,noatime')
                assert synchronous(pool.mnt) == sync
                if phase != 'initial-fault':
                    identity = pool.status()['pool_uuid']
                    pid = pool.owner.pid
                    unmount(pool, target)
                    pool.ctl('fs', 'mount', target, pool.mnt)
                    assert pool.status()['pool_uuid'] == identity
                    assert pool.owner.pid == pid and pool.owner.poll() is None
                flag = synchronous(pool.mnt)
                fd = os.open(pool.file, os.O_RDWR)
                killed = False
                try:
                    assert fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_SYNC == 0
                    if inject:
                        arm.touch()
                    try:
                        outcome = os.pwrite(fd, PATCH, OFFSET)
                    except OSError as error:
                        assert error.errno == errno.EIO, error
                        outcome = 'EIO'
                    finally:
                        arm.unlink(missing_ok=True)
                    barrier = hit.read_text().strip() if hit.exists() else None
                    print(f'{profile} {phase}: sync={flag}, write={outcome}, barrier={barrier}',
                          flush=True)
                    if (flag, outcome, barrier is not None) != (
                        sync, 'EIO' if inject and sync else len(PATCH), inject and sync,
                    ):
                        failures.append(phase)
                    if sync:
                        # No explicit fsync, close, or export may settle the write before the cut.
                        pool.kill()
                        killed = True
                finally:
                    try:
                        os.close(fd)
                    except OSError as error:
                        if not killed or error.errno != errno.ENOTCONN:
                            raise
                if phase == 'remount-healthy' and outcome == len(PATCH):
                    expected = pool.payload[:OFFSET] + PATCH + pool.payload[OFFSET + len(PATCH):]
                    pool.mount('cold', '--read-only')
                    if pool.file.read_bytes() != expected:
                        failures.append('cold bytes after acknowledged write')
                    pool.export()
                elif not sync:
                    pool.export()
            except Exception:
                for log in sorted(pool.row.glob('*.log')):
                    print(log.name, log.read_text()[-4096:], flush=True)
                raise
            finally:
                pool.close()
        assert not failures, failures


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('fault', type=Path, help='validation/mounted-mapping-sync/fault.c, built as a shared library')
    parser.add_argument('--profile', choices=('strict', 'writeback'), required=True)
    args = parser.parse_args()
    assert __debug__
    run(*(path.resolve(strict=True) for path in (args.tidefs, args.scratch, args.fault)), args.profile)
