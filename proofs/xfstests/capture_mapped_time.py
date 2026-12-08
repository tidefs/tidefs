#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check generic/080 observations on one disposable mounted directory."""

import argparse
import errno
import mmap
import os
from pathlib import Path
import subprocess
import tempfile
import time


BEFORE = b'\x11' * 4096
AFTER = b'\x22' * 4096
SECOND = 10**9


def sample(fd):
    info = os.fstat(fd)
    payload = os.pread(fd, len(BEFORE) + 1, 0)
    tag = 1 if payload == BEFORE else 2 if payload == AFTER else 0
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns, tag


def run(root, oracle, mapped):
    with tempfile.NamedTemporaryFile(dir=root) as file:
        fd = file.fileno()
        if os.write(fd, BEFORE) != len(BEFORE):
            raise IOError('short initial write')
        os.fsync(fd)
        initial = sample(fd)
        # Cross the integral-second tick used by the pinned row. A read or
        # map must not be mistaken for the subsequent store.
        time.sleep(2)
        try:
            mapping = mmap.mmap(fd, len(BEFORE), access=mmap.ACCESS_WRITE)
        except OSError as err:
            if mapped or err.errno != errno.ENODEV:
                raise
            read_view = initial
            final = sample(fd)
            if final != initial:
                raise AssertionError('refused mapping changed the file')
        else:
            with mapping:
                if not mapped:
                    raise AssertionError('strict shared writable map unexpectedly succeeded')
                if mapping[:] != BEFORE:
                    raise AssertionError('unexpected image through mapping')
                read_view = sample(fd)
                if read_view != initial:
                    raise AssertionError('read-only mapping access changed file data or mtime/ctime')
                mapping[:] = AFTER
            # Match the row: inspect immediately after unmap, with no
            # additional msync/fsync to generate timestamp work.
            final = sample(fd)
        if any(view[0] != initial[0] for view in (read_view, final)):
            raise AssertionError('observations span distinct devices')
        def row(view):
            _, ino, size, mtime, ctime, tag = view
            return f'{ino} {size} {mtime // SECOND} {ctime // SECOND} {tag}\n'

        subprocess.run([oracle, str(mapped).lower()],
                       input=''.join(row(v) for v in (initial, read_view, final)),
                       text=True, timeout=20, check=True)
        print(f'080: mapped={mapped}; {initial[3:]} -> {read_view[3:]} -> {final[3:]}', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('profile', choices=('strict', 'writeback', 'ext4'))
    parser.add_argument('scratch_mount', type=Path)
    parser.add_argument('oracle', type=Path)
    args = parser.parse_args()
    fs = subprocess.check_output(['findmnt', '-nro', 'FSTYPE', '-M', args.scratch_mount], text=True).strip()
    if fs != ('ext4' if args.profile == 'ext4' else 'fuse'):
        parser.error(f'unexpected mount type {fs}')
    run(args.scratch_mount, args.oracle, args.profile != 'strict')


if __name__ == '__main__':
    main()
