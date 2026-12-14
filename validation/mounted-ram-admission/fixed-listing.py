#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check fixed local directory listing reuse on a disposable Linux FUSE mount."""

import argparse
from contextlib import contextmanager, ExitStack
import ctypes
import errno
import json
import os
from pathlib import Path
import re
import statistics
import struct
import subprocess as sp
import sys
import tempfile
import time

from compare import trace_origin
from run import Pool, configure, require_private_runtime

NAMES = {f'item-{i:04d}-' + 'x' * 83 for i in range(512)}
OPCODES = {27: 'opendir', 28: 'readdir', 29: 'releasedir', 44: 'readdirplus'}
# read(...</dev/fuse>, ...) with strace -xx -s8 -yy. Decode only the header.
HEADER = re.compile(r'^read\(\d+<\\x2f\\x64\\x65\\x76\\x2f\\x66\\x75\\x73\\x65[^,]*, '
                    r'"((?:\\x[0-9a-f]{2}){8})"')
DIRENT = struct.Struct('=QqHB')  # Linux getdents64: inode, offset, length, type


@contextmanager
def unprivileged():
    groups, gid = os.getgroups(), os.getegid()
    try:
        os.setgroups([])
        os.setegid(65534)
        os.seteuid(65534)
        yield
    finally:
        os.seteuid(0)
        os.setegid(gid)
        os.setgroups(groups)


def trace_listings(pool):
    counts = dict.fromkeys(OPCODES.values(), 0)
    for path in pool.row.glob('origin.*'):
        for line in path.read_text().splitlines():
            if match := HEADER.match(line):
                raw = bytes.fromhex(match[1].replace('\\x', ''))
                opcode = int.from_bytes(raw[4:], sys.byteorder)
                if opcode in OPCODES:
                    counts[OPCODES[opcode]] += 1
    return counts


def check_cookies(path, expected, parent=None):
    # Use small buffers to force a multi-page stream. Rewind and seek a
    # cookie on a new handle after the directory reached EOF.
    libc = ctypes.CDLL(None, use_errno=True)
    getdents = libc.getdents64
    getdents.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t]
    getdents.restype = ctypes.c_ssize_t
    buf = ctypes.create_string_buffer(768)

    def entries(fd):
        rows = []
        while True:
            count = getdents(fd, buf, len(buf))
            if count < 0:
                raise OSError(ctypes.get_errno(), 'getdents64')
            if count == 0:
                return rows
            data = buf.raw[:count]
            offset = 0
            while offset < count:
                ino, cookie, size, kind = DIRENT.unpack_from(data, offset)
                assert DIRENT.size < size <= count - offset, (offset, size, count)
                name = data[offset + DIRENT.size:offset + size].split(b'\0', 1)[0]
                rows.append((ino, cookie, kind, os.fsdecode(name)))
                offset += size

    def open_dir():
        return os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC, dir_fd=parent)

    fd = open_dir()
    try:
        first = entries(fd)
        assert len(first) == len(expected) + 2
        assert [row[-1] for row in first[:2]] == ['.', '..']
        assert {row[-1] for row in first[2:]} == expected
        assert os.lseek(fd, 0, os.SEEK_SET) == 0
        assert entries(fd) == first
    finally:
        os.close(fd)
    fd = open_dir()
    try:
        cut = len(first) // 2
        cookie = first[cut - 1][1]
        assert os.lseek(fd, cookie, os.SEEK_SET) == cookie
        assert entries(fd) == first[cut:]
    finally:
        os.close(fd)


def list_at(parent, name):
    fd = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC, dir_fd=parent)
    try:
        return os.listdir(fd)
    finally:
        os.close(fd)


def timed_listings(parent, reads):
    samples = []
    start = time.perf_counter_ns()
    for _ in range(reads):
        began = time.perf_counter_ns()
        listing = list_at(parent, 'public')
        samples.append(time.perf_counter_ns() - began)
        assert len(listing) == len(NAMES) and set(listing) == NAMES
    elapsed = time.perf_counter_ns() - start
    ordered = sorted(samples)
    return dict(batch_ns=elapsed, p50_ns=statistics.median(samples),
                p95_ns=ordered[(95 * reads - 1) // 100])


def run(cli, scratch, reads, mode, trace):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='fixed-listing-', dir=scratch) as work, ExitStack() as stack:
        pool = Pool(cli, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.member.chmod(0o600)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        opts = ('--options', 'noatime,allow_other')
        pool.mount('seed', *opts)
        public, private = pool.mnt / 'public', pool.mnt / 'private'
        public.mkdir(mode=0o755)
        private.mkdir(mode=0o700)
        (private / 'hidden').touch()
        for name in sorted(NAMES):
            (public / name).touch()
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
        pool.export()

        pool.mount('fixed', '--read-only', *opts)
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        # Hand the reader only a mount-relative search fd. Its own
        # credentials still authorize each directory open.
        root = os.open(pool.mnt, os.O_PATH | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            with unprivileged():
                check_cookies('public', NAMES, root)
            with trace_origin(pool, trace):
                with unprivileged():
                    timing = timed_listings(root, reads)
            assert list_at(root, 'private') == ['hidden']
            assert list_at(root, 'private') == ['hidden']
            with unprivileged():
                try:
                    list_at(root, 'private')
                except OSError as error:
                    assert error.errno == errno.EACCES, error
                else:
                    raise AssertionError('warm private listing bypassed OPENDIR permission')
        finally:
            os.close(root)
        if trace:
            calls = trace_listings(pool)
            assert calls['opendir'] == reads, calls
            requested = calls['readdir'] + calls['readdirplus']
            assert (requested == 0 if mode == 'retained' else requested >= reads), calls
            print(json.dumps({'phase': 'warm-trace', 'lists': reads, 'requests': calls}), flush=True)
        else:
            print(json.dumps({'phase': 'warm-timing', 'lists': reads, **timing}), flush=True)
        pool.export()

        pool.mount('mutable', *opts)
        assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        check_cookies(public, NAMES)
        old = min(NAMES)
        (public / old).rename(public / 'renamed')
        changed = NAMES - {old} | {'renamed'}
        check_cookies(public, changed)
        pool.export()
        pool.mount('fixed-new', '--read-only', *opts)
        check_cookies(public, changed)
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=('before', 'retained'))
    parser.add_argument('--reads', type=int, default=64)
    parser.add_argument('--trace', action='store_true', help='count FUSE requests instead of reporting times')
    args = parser.parse_args()
    assert __debug__ and sys.platform == 'linux' and 1 <= args.reads <= 4096
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.reads, args.mode, args.trace)
