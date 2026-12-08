#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check generic/064's extracted schedule and, optionally, mounted refusals."""
import argparse
import ctypes
import errno
import fcntl
import os
import re
import struct
import subprocess
import tempfile
from pathlib import Path


# Linux offsets are in bytes. Use the same FIEMAP ABI as linux/fiemap.h.
HEADER = struct.Struct("=QQIIII")
EXTENT = struct.Struct("=QQQQQIIII")
FIEMAP = 0xC020660B
FLAGS = {"insert": 0x20, "collapse": 0x08}


def decode(s):
    tokens = re.findall(r"-|[0-9a-f]{2}", s)
    assert "".join(tokens) == s
    return [None if token == "-" else int(token, 16) for token in tokens]


def extract(binary):
    initial, *actions = subprocess.check_output([binary, "plan"], timeout=5, text=True).splitlines()
    plan = [(op, int(offset), decode(after)) for op, offset, after in (s.split("\t") for s in actions)]
    original = decode(initial)
    assert original == list(range(1, 101))
    assert len(plan) == 100
    for n, (op, offset, image) in enumerate(plan, 1):
        if n <= 50:
            assert (op, offset) == ("insert", 2 * (n - 1))
            assert image == [v for byte in original[:n] for v in (None, byte)] + original[n:]
        else:
            assert (op, offset) == ("collapse", n - 51)
            assert image == original[:n - 50] + [v for byte in original[n - 50:50] for v in (None, byte)] + original[50:]
    allowed = set(map(int, subprocess.check_output([binary, "extent-window"], timeout=5, text=True).split()))
    assert allowed == {50, 51, 52, 53}
    return original, plan, allowed


def fallocate(fd, op, offset, unit):
    libc = ctypes.CDLL(None, use_errno=True)
    libc.fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64]
    libc.fallocate.restype = ctypes.c_int
    if libc.fallocate(fd, FLAGS[op], offset * unit, unit) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))


def seed(fd, cells, unit):
    os.ftruncate(fd, 0)
    os.ftruncate(fd, len(cells) * unit)
    for i, marker in enumerate(cells):
        if marker is not None:
            assert os.pwrite(fd, bytes([marker]) * unit, i * unit) == unit


def assert_image(fd, cells, unit):
    payload = b"".join(bytes([0 if marker is None else marker]) * unit for marker in cells)
    assert os.pread(fd, len(payload) + 1, 0) == payload
    assert os.fstat(fd).st_size == len(payload)


def extent_map(fd, size):
    capacity = 192
    buf = bytearray(HEADER.size + capacity * EXTENT.size)
    HEADER.pack_into(buf, 0, 0, size, 1, 0, capacity, 0)  # FIEMAP_FLAG_SYNC
    fcntl.ioctl(fd, FIEMAP, buf, True)
    _, _, _, count, _, _ = HEADER.unpack_from(buf)
    assert 0 < count < capacity
    records = [EXTENT.unpack_from(buf, HEADER.size + i * EXTENT.size) for i in range(count)]
    assert records[-1][5] & 1  # FIEMAP_EXTENT_LAST; a truncated map is not evidence.
    return [(e[0], e[2]) for e in records]


def check_map(records, cells, unit):
    end = 0
    covered = set()
    for offset, length in records:
        assert offset >= end and offset % unit == length % unit == 0 and length > 0
        end = offset + length
        covered.update(range(offset // unit, end // unit))
    assert covered == {i for i, v in enumerate(cells) if v is not None}


def refused(action):
    try:
        action()
    except OSError as err:
        assert err.errno == errno.EOPNOTSUPP, err
    else:
        raise AssertionError("operation unexpectedly succeeded")


def metadata(fd):
    s = os.fstat(fd)
    return s.st_ino, s.st_size, s.st_ctime_ns, s.st_mtime_ns, s.st_blocks


def check_refusals(parent, original, plan):
    unit = os.statvfs(parent).f_frsize
    with tempfile.TemporaryDirectory(prefix="xfstests-064-", dir=parent) as tmp:
        with open(Path(tmp) / "fixture", "w+b") as f:
            fd = f.fileno()
            before = original
            for op, offset, after in plan:
                # Independently prepare the successful predecessor. Do not
                # claim that earlier FUSE shifts succeeded or made holes.
                seed(fd, before, unit)
                os.fsync(fd)
                assert_image(fd, before, unit)
                previous = metadata(fd)
                refused(lambda: fallocate(fd, op, offset, unit))
                assert metadata(fd) == previous
                assert_image(fd, before, unit)
                before = after
            before = metadata(fd)
            refused(lambda: extent_map(fd, before[1]))
            assert metadata(fd) == before
    print(f"generic/064: 100 unchanged mounted shift refusals and FIEMAP refusal, unit={unit}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("oracle", help="path to extracted check-shift-roundtrip")
    parser.add_argument("--fixture-directory", type=Path, help="directory on a disposable FUSE mount")
    args = parser.parse_args()
    original, plan, _ = extract(args.oracle)
    print("generic/064: 100 extracted intermediate images and asymmetric extent-count window match")
    if args.fixture_directory is not None:
        check_refusals(args.fixture_directory.resolve(strict=True), original, plan)


if __name__ == "__main__":
    main()
