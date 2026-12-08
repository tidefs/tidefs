#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Tie the extracted logical images to the pin's four insert-range rows."""
import hashlib
import subprocess
import sys

# SHA-256 of the newline-terminated, ordered MD5 lines in the pinned *.out
# files (33144e0693b5d70c81e5cf142d02e5e6dd7bd5ce). These do not describe
# FIEMAP, and the mounted companion compares bytes rather than MD5s.
FRESH = "aed9242fe54f0da01074101d4cffc3e1eac4e0e63c31d12227d72709cef24532"
RETAINED = "e5cf4433ffa9b41072a29b4eede6ae1a8457652abc41a3560b7e22eac7436d19"

for variant, retain, sync, digest in (
    ("058", False, True, FRESH),
    ("060", False, False, FRESH),
    ("061", True, True, RETAINED),
    ("063", True, False, RETAINED),
):
    lines = subprocess.check_output([sys.argv[1], variant], text=True, timeout=5).splitlines()
    assert len(lines) == 15
    hashes = []
    for number, line in enumerate(lines, start=1):
        fresh, ops, pos, width, source, result = line.split("\t")
        assert fresh == str(not retain or number in (1, 14)).lower()
        assert ops.split(",").count("s") == (
            (2 if number == 13 else 1 if number in (2, 4, 6, 7, 9, 10, 11, 12, 14, 15) else 0)
            if sync else int(number == 13)
        )
        pos, width = int(pos), int(width)
        source, result = (list(map(int, cells.split(","))) for cells in (source, result))
        assert len(source) == 5
        assert result == source[:pos] + [0] * width + source[pos:]
        payload = b"".join(bytes([cell]) * 65536 for cell in result)
        hashes.append(hashlib.md5(payload, usedforsecurity=False).hexdigest())
    actual = hashlib.sha256(("\n".join(hashes) + "\n").encode()).hexdigest()
    assert actual == digest, (variant, actual)
print("insert range: all 60 stage images match pinned checksums, with independent refusal controls")
