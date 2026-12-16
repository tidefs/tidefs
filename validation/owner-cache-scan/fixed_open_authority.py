#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check permission and cold refill boundaries for fixed buffered reopens."""

import argparse
import errno
import json
import os
from pathlib import Path
import struct
import subprocess as sp
import sys
import tempfile

from cache_lifecycle import scan, unmount
from fixed_remount_timing import sample


READER = 20001
DENIED = 20002
FILE = 'restricted'
ACL = 'system.posix_acl_access'
BODY = scan.data(0)


def named_acl():
    # Linux POSIX ACL xattr v2: owner rw, named reader r, group and other none.
    return struct.pack('<I', 2) + b''.join(
        struct.pack('<HHI', tag, mode, owner)
        for tag, mode, owner in [(1, 6, 0xffffffff), (2, 4, READER), (4, 0, 0xffffffff),
                                 (16, 4, 0xffffffff), (32, 0, 0xffffffff)]
    )


def read_file(path):
    with open(path, 'rb', buffering=0) as reader:
        os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
        assert reader.read(len(BODY)) == BODY
        assert reader.read(1) == b''


def as_reader(pool, user, allowed):
    # Enter the mount before dropping credentials. The scratch directory is
    # private; access to FILE is resolved using only the tested credentials.
    result = sp.run([sys.executable, '-B', '-c', '''
import errno, os, sys
uid = int(sys.argv[1])
os.setgroups([])
os.setgid(uid)
os.setuid(uid)
try:
    reader = open(sys.argv[2], 'rb', buffering=0)
except OSError as err:
    assert err.errno == errno.EACCES, err
    sys.exit(2)
with reader:
    os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
    body = reader.read(int(sys.argv[3]))
    assert reader.read(1) == b''
sys.stdout.buffer.write(body)
''', str(user), FILE, str(len(BODY))], cwd=pool.mnt, capture_output=True, timeout=30)
    assert (result.returncode, result.stdout) == ((0, BODY) if allowed else (2, b'')), result.stderr


def activity_delta(pool, before):
    after = sample(pool)
    return {key: after[key] - before[key] for key in after}


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='fixed-open-authority-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        path = pool.mnt / FILE
        try:
            pool.seed()
            pool.mount('seed-acl', '--options', 'noatime')
            assert path.write_bytes(BODY) == len(BODY)
            path.chmod(0o600)
            os.setxattr(path, ACL, named_acl())
            assert os.getxattr(path, ACL) == named_acl()
            with path.open('rb', buffering=0) as f:
                os.fsync(f.fileno())
            pool.export()

            pool.mount('fixed-acl', '--read-only', '--options', 'noatime,allow_other')
            assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
            assert os.getxattr(path, ACL) == named_acl()
            assert (path.stat().st_mode & 0o777) == 0o640
            as_reader(pool, READER, True)
            as_reader(pool, READER, True)
            before = sample(pool)
            for _ in range(4):
                as_reader(pool, DENIED, False)
                as_reader(pool, READER, True)
            warm = activity_delta(pool, before)
            assert not any(warm.values()), warm
            try:
                fd = os.open(path, os.O_WRONLY)
            except OSError as err:
                assert err.errno == errno.EROFS, err
            else:
                os.close(fd)
                raise AssertionError('read-only OPEN accepted a writer')
            print(json.dumps(dict(acl_allowed=4, acl_denied=4, warm=warm)), flush=True)

            # A managed root replacement has no inherited pages or handles.
            # It uses its own mount options; check the remount as root.
            dataset = pool.name + '/root'
            unmount(pool, dataset)
            pool.ctl('fs', 'mount', dataset, pool.mnt, '--read-only')
            before = sample(pool)
            read_file(path)
            cold = activity_delta(pool, before)
            assert cold['misses'] > 0, cold
            read_file(path)
            before = sample(pool)
            for _ in range(4):
                read_file(path)
            remount = activity_delta(pool, before)
            assert not any(remount.values()), remount
            print(json.dumps(dict(remount_cold=cold, remount_warm=remount)), flush=True)
            pool.export()
            pool.mount('verify', '--read-only')
            assert os.getxattr(path, ACL) == named_acl()
            read_file(path)
            pool.export()
        finally:
            pool.close()
    print('PASS: exact bytes and ACL after reimport', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'scratch'):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    assert __debug__ and os.geteuid() == 0 and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
