#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check replacement of an ordinary whole-grain write before a covering barrier."""

import argparse
import errno
import mmap
import os
from pathlib import Path
import runpy
import signal
import socket
import subprocess as sp
import tempfile
import threading

helpers = runpy.run_path(str(Path(__file__).with_name('compact-write.py')))
Case, GRAIN, exact, until = [helpers[key] for key in ('Case', 'GRAIN', 'exact', 'until')]


def write(fd, byte):
    with mmap.mmap(-1, GRAIN) as buf:
        buf[:] = bytes([byte]) * GRAIN
        assert os.pwrite(fd, buf, 0) == GRAIN


def exercise(case, mode):
    case.lane('read')
    case.lane('write')
    cut = {'held': 'before-witness', 'error': 'witness-sync'}.get(mode)
    owner = case.mount(0, cut=cut, generation=4 if cut else None)
    peer = case.mount(1) if mode == 'held' else None
    old = case.choices(0)
    fd = os.open(case.targets[0] / 'beta', os.O_RDWR | (os.O_DSYNC if mode == 'dsync' else 0))
    observer = os.open(case.targets[0] / 'beta', os.O_RDONLY)
    try:
        if mode == 'dsync':
            write(fd, 0xa2)
            assert case.head(0) == (4, 15, 2, 2)
        else:
            for b in (0x81, 0x92, 0xa2):
                write(fd, b)
                assert os.pread(observer, GRAIN, 0) == bytes([b]) * GRAIN
                assert case.choices(0) == old
                case.grain(0, 3, 0)
        if cut:
            (case.path / 'arm').touch()
            result = []

            def sync():
                try:
                    os.fsync(fd)
                except OSError as error:
                    result.append(error.errno)
                else:
                    result.append(0)

            barrier = threading.Thread(target=sync, daemon=True)
            barrier.start()
            try:
                until(lambda: (case.path / 'cut-ready').exists(), 'frozen WRITE did not reach publisher')
                assert not result
                if mode == 'held':
                    # No fork/exec here: closing an inherited file handle can issue FLUSH.
                    with (case.targets[1] / 'alpha').open('r+b', buffering=0) as other:
                        write(other.fileno(), 0xbd)
                        os.fsync(other.fileno())
                    assert not result
                else:
                    (case.path / 'cut-fail').touch()
            finally:
                (case.path / 'cut-release').touch()
                barrier.join(4)
            assert result == [0 if mode == 'held' else errno.EIO], result
            if mode == 'held':
                assert case.head(0) == (4, 15, 2, 2)
            else:
                assert case.choices(0)[:2] == old[:2]
        elif mode == 'fsync':
            os.fsync(fd)
            assert case.head(0) == (4, 15, 2, 2)
        elif mode == 'close':
            closed = fd
            fd = None
            os.close(closed)
            assert case.head(0) == (4, 15, 2, 2)
        case.kill(0, owner)
        assert owner.returncode == -signal.SIGKILL
    finally:
        if cut:
            (case.path / 'cut-release').touch()
        if owner.poll() is None:
            case.kill(0, owner)
        for handle in (observer, fd):
            if handle is not None:
                try:
                    os.close(handle)
                except OSError as error:
                    if error.errno != errno.ENOTCONN or owner.poll() is None:
                        raise
    owner = case.mount(0, writable=False)
    exact(case.read(0, 'beta'), bytes([ord('C') if mode in ('before', 'error') else 0xa2]) * GRAIN)
    for i, orig in enumerate(b'ABC'):
        case.grain(0, i, orig)
    case.stop(0, owner)
    if peer is not None:
        case.stop(1, peer)
    print(f'PASS {mode}: exact selected live and retained grains', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', type=Path, required=True)
    parser.add_argument('--disposable-host', required=True)
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    assert os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    with tempfile.TemporaryDirectory(prefix='cdr.') as temp:
        root = Path(temp)
        shim = root / 'cut.so'
        sp.run(['cc', '-shared', '-fPIC', '-o', shim, Path(__file__).with_name('cut.c'), '-ldl'],
               check=True, timeout=15)
        for mode in ('before', 'fsync', 'close', 'dsync', 'held', 'error'):
            path = root / mode
            path.mkdir()
            case = Case(path, args.bin_dir.resolve(), shim, None, False)
            try:
                exercise(case, mode)
            except BaseException:
                print(os.pread(case.log.fileno(), 8192, 0).decode(errors='replace'), flush=True)
                raise
            finally:
                case.close()


if __name__ == '__main__':
    main()
