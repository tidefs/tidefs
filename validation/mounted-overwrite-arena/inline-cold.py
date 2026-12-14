#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read an armed inline window through the private media CLI on Linux."""

import argparse
import hashlib
import os
from pathlib import Path
import socket
import subprocess as sp
import tempfile

KEY = bytes(range(32))
GRAIN = 1 << 17
FIRST_COPY = (1 << 20) + (32 + 2) * 4096


def digest(path):
    with path.open("rb") as member:
        return hashlib.file_digest(member, "sha256").hexdigest()


def run(binaries, scratch):
    media = binaries / "tidefs-compact-qa-media"
    mount = binaries / "tidefs-compact-qa-mount"
    member = scratch / "member"
    locks, sockets, target = (scratch / name for name in ("locks", "sockets", "mount"))
    for directory in (locks, sockets, target):
        directory.mkdir(mode=0o700)
    ids = tuple(f"{byte:02x}" * 16 for byte in (1, 2, 3))

    def cli(mode, args=ids, key=KEY):
        return sp.run([media, mode, member, locks, *args], input=key, capture_output=True, timeout=5)

    def cold_ok():
        result = cli("inline-cold")
        assert (result.returncode, result.stderr) == (0, b"inline records: 0\n"), result.stderr
        assert result.stdout == b"".join(bytes([b]) * GRAIN for b in b"ABCABC")
        assert not (locks / ids[0]).exists()

    def cold_refuses(args=ids, key=KEY):
        result = cli("inline-cold", args, key)
        assert result.returncode != 0 and not result.stdout, result.stderr
        assert not (locks / ids[0]).exists()

    seed = cli("inline-seed")
    assert seed.returncode == 0 and not seed.stdout, seed.stderr
    original = digest(member)
    cold_ok()
    cold_refuses((*ids[:2], "04" * 16))
    cold_refuses(key=bytes(reversed(KEY)))
    for mode in ([], ["--write"]):
        result = sp.run([mount, member, target, locks, sockets, "compact-qa-inline", *ids, *mode],
                        input=KEY, capture_output=True, timeout=5)
        assert result.returncode != 0 and b"not the exact disposable compact member" in result.stderr, result.stderr
        assert not os.path.ismount(target)
    assert digest(member) == original

    with member.open("r+b", buffering=0) as file:
        byte = os.pread(file.fileno(), 1, FIRST_COPY)
        assert byte == b"T"
        assert os.pwrite(file.fileno(), b"!", FIRST_COPY) == 1
        os.fsync(file.fileno())
        damaged = digest(member)
        cold_refuses()
        assert digest(member) == damaged
        assert os.pwrite(file.fileno(), byte, FIRST_COPY) == 1
        os.fsync(file.fileno())
    cold_ok()
    assert digest(member) == original
    print("PASS inline cold CLI: exact live and retained data, identity refusal, damaged empty refusal, compact mounts reject")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    with tempfile.TemporaryDirectory(prefix="inline-cold-", dir=args.scratch) as root:
        run(args.bin_dir.resolve(), Path(root))


if __name__ == "__main__":
    main()
