#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Write the mounted probe's fixed newc archive from its private staging tree."""
import gzip
import os
import stat
import sys
from pathlib import Path

from probe_archive_layout import FIXED, header


def pad(out, n):
    out.write(bytes(-n % 4))


def prefix(out, ino, mode, size, name):
    name = name.encode('ascii') + b'\0'
    fields = header(ino, mode, 2 if stat.S_ISDIR(mode) else 1, size, len(name))
    if not all(0 <= x <= 0xffffffff for x in fields):
        raise ValueError('entry exceeds newc field width')
    out.write(b'070701' + ''.join(f'{x:08x}' for x in fields).encode('ascii') + name)
    pad(out, 110 + len(name))


def entries(n):
    yield from FIXED
    for i in range(1, n + 1):
        yield f'mod/{i}.ko', 0o100644
    yield 'TRAILER!!!', 0


def pack(root, count, output):
    if count < 0 or count + len(FIXED) + 1 > 0xffffffff:
        raise ValueError('invalid module count')
    with gzip.GzipFile(filename='', mode='wb', fileobj=output, mtime=0, compresslevel=9) as out:
        for ino, (name, mode) in enumerate(entries(count), 1):
            if stat.S_ISREG(mode):
                with (root / name).open('rb') as src:
                    info = os.fstat(src.fileno())
                    if not stat.S_ISREG(info.st_mode):
                        raise ValueError(f'not a regular payload: {name}')
                    size = info.st_size
                    prefix(out, ino, mode, size, name)
                    remaining = size
                    while remaining:
                        chunk = src.read(min(remaining, 1 << 20))
                        if not chunk:
                            raise ValueError(f'truncated payload: {name}')
                        out.write(chunk)
                        remaining -= len(chunk)
                    if src.read(1):
                        raise ValueError(f'payload grew: {name}')
            else:
                body = b'busybox' if stat.S_ISLNK(mode) else b''
                size = len(body)
                prefix(out, ino, mode, size, name)
                out.write(body)
            pad(out, size)


if __name__ == '__main__':
    pack(Path(sys.argv[1]), int(sys.argv[2]), sys.stdout.buffer)
