#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check named ACL inheritance and zero truncate under write pressure."""

import argparse
import errno
import json
import os
from pathlib import Path
import random
import stat
import struct
import subprocess


ACCESS = 'system.posix_acl_access'
DEFAULT = 'system.posix_acl_default'
USER = 'user.keep'
QUALIFIER = 65534
FILES = ('path', 'open', 'empty', 'untouched')
PREFIX = b'content before truncate\n'


def acl(path, name):
    try:
        raw = os.getxattr(path, name)
    except OSError as err:
        if err.errno != errno.ENODATA:
            raise
        return []
    if raw[:4] != b'\x02\0\0\0':
        raise ValueError(f'not a POSIX ACL xattr: {path}')
    entries = struct.iter_unpack('<HHI', raw[4:])
    return [v for tag, perm, ident in entries
            for v in (tag, 0 if ident == 0xffffffff else ident, perm)]


def snapshot(path):
    info = path.stat()
    return [[info.st_ino, stat.S_IMODE(info.st_mode)], acl(path, ACCESS),
            list(os.getxattr(path, USER))]


def check(oracle, *args, rows):
    text = ''.join(' '.join(map(str, row)) + '\n' for row in rows)
    subprocess.run([oracle, *args], input=text, text=True, check=True, timeout=20)


def fill(path):
    content = random.Random(77)
    block = content.randbytes(1024 * 1024)
    written = 0
    with path.open('xb', buffering=0) as file:
        for _ in range(300):
            try:
                # Distinct incompressible records even if dedup is enabled.
                count = file.write(written.to_bytes(8, 'little') + block[8:])
                written += count
                if count != len(block):
                    # Confirm the limit with another nonempty write.
                    file.write(block)
            except OSError as err:
                if err.errno != errno.ENOSPC:
                    raise
                print(f'077: write reached ENOSPC after {written} bytes', flush=True)
                return
    raise AssertionError('fixture did not reach ENOSPC')


def prepare(root, oracle, receipt):
    root.mkdir(mode=0o750)
    subprocess.run(['setfacl', '-dm', f'u:{QUALIFIER}:rwx,g::rwx,o::r-x,m::rwx', root],
                   check=True, timeout=20)
    child = root / 'nested'
    old_mask = os.umask(0o077)
    try:
        child.mkdir(mode=0o771)
        check(oracle, 'copy-acl', str(QUALIFIER), 'true',
              rows=[acl(child, ACCESS), acl(child, DEFAULT)])
        for name in FILES:
            path = child / name
            with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o662), 'wb') as file:
                os.setxattr(file.fileno(), USER, b'keep\0' + name.encode())
                if name != 'empty':
                    file.write(PREFIX)
                    file.flush()
                os.fsync(file.fileno())
            check(oracle, 'copy-acl', str(QUALIFIER), 'false',
                  rows=[acl(path, ACCESS), acl(path, DEFAULT)])
    finally:
        os.umask(old_mask)
    before = {name: snapshot(child / name) for name in FILES}
    fill(root / 'pressure')
    # File sizes are independent of xattr preservation. Fsync each truncate
    # before the owner can be stopped. Never claim atomicity across the calls.
    for name in FILES[:3]:
        path = child / name
        if name == 'path':
            os.truncate(path, 0)
        flags = os.O_RDWR if name == 'path' else os.O_RDWR | os.O_TRUNC
        fd = os.open(path, flags)
        try:
            if os.pread(fd, len(PREFIX), 0) != b'':
                raise AssertionError(f'nonempty file after truncate: {path}')
            os.fsync(fd)
        finally:
            os.close(fd)
    for path in (child, root, root.parent):
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    live = {name: snapshot(child / name) for name in FILES}
    for name in FILES[:3]:
        check(oracle, 'zero-truncate', str((child / name).stat().st_size),
              rows=before[name] + live[name] + live[name])
    receipt.write_text(json.dumps([before, live]))
    recover(root, oracle, receipt)


def recover(root, oracle, receipt):
    before, live = json.loads(receipt.read_text())
    child = root / 'nested'
    check(oracle, 'copy-acl', str(QUALIFIER), 'true',
          rows=[acl(child, ACCESS), acl(child, DEFAULT)])
    for name in FILES:
        path = child / name
        actual = snapshot(path)
        if name == 'untouched':
            if before[name] != live[name] or live[name] != actual or path.read_bytes() != PREFIX:
                raise AssertionError('unrelated synced file changed')
        else:
            check(oracle, 'zero-truncate', str(path.stat().st_size),
                  rows=before[name] + live[name] + actual)
    print('077: exact inode, mode, ACL and user xattr; truncated EOF and retained file verified', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('phase', choices=('prepare', 'recover'))
    parser.add_argument('mount', type=Path)
    parser.add_argument('oracle', type=Path)
    parser.add_argument('receipt', type=Path)
    args = parser.parse_args()
    fs = subprocess.check_output(['findmnt', '-nro', 'FSTYPE', '-M', args.mount], text=True).strip()
    if fs not in ('fuse', 'ext4'):
        parser.error('expected a disposable mounted FUSE or ext4 filesystem')
    (prepare if args.phase == 'prepare' else recover)(args.mount / 'subdir', args.oracle, args.receipt)


if __name__ == '__main__':
    main()
