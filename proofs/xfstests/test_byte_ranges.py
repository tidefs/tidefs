#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check extracted byte-range histories and (optionally) the exact pin."""

import argparse
from pathlib import Path
import re
import subprocess as sp

from test_mmap_image import decode_hexdump, evaluate, number


def model_command(command):
    match command.split():
        case ["pwrite", offset, length]:
            return f"write {number(offset)} {number(length)} 205"
        case ["fcollapse", offset, length]:
            return f"collapse {number(offset)} {number(length)}"
        case ["fzero", "-k", offset, length]:
            return f"zero {number(offset)} {number(length)}"
        case _:
            raise ValueError(f"unknown pinned command: {command}")


def groups(row, script):
    if row == "031":
        match = re.search(r'^\$XFS_IO_PROG -f \\\n((?:\s*-c "[^"\n]+" \\\n)+)\$testfile \| _filter_xfs_io$', script, re.M)
        if not match:
            raise ValueError("missing generic/031 xfs_io history")
        commands = re.findall(r'-c "([^"\n]+)"', match[1])
        if len(commands) != 4:
            raise ValueError("expected 4 collapse/write operations")
        return [commands]
    # Deliberately recognize only the fixed shape of the two loops. Changes to
    # the loop, stride, count or flag must not silently reuse the old schedule.
    size = re.search(r'^bytes=\$\(\((\d+) \* (\d+)\)\)$', script, re.M)
    if not size or 'endoff=$((bytes - 4096))\n' not in script:
        raise ValueError("missing generic/033 length or terminal offset")
    count = int(size[1]) * int(size[2])
    setup = '$XFS_IO_PROG -f -c "pwrite 0 $bytes" $file >> $seqres.full 2>&1\n'
    if script.count(setup) != 1:
        raise ValueError("missing generic/033 initial delayed write")
    loops = re.findall(
        r'^for i in \$\(seq (\d+) (\d+) \$endoff\); do\n'
        r'\s*\$XFS_IO_PROG -c "fzero -k \$i (\d+k)" \$file >> \$seqres.full 2>&1\ndone$',
        script, re.M)
    if count != 65536 or loops != [("0", "8192", "4k"), ("4096", "8192", "4k")]:
        raise ValueError("unexpected generic/033 alternating zero schedule")
    return [[f"pwrite 0 {count}"]] + [
        [f"fzero -k {off} {length}"] for start, stride, length in loops
        for off in range(int(start), count - 4096 + 1, int(stride))]


def pinned(suite, row, oracle):
    test = suite / "tests" / "generic" / row
    batches = groups(row, test.read_text())
    commands = [model_command(c) for batch in batches for c in batch]
    expected = evaluate(oracle, commands)
    output = test.with_suffix(".out").read_text()
    if row == "031":
        # Also bind the successful pwrite lengths and offsets in the pin.
        writes = [(str(number(n)), str(number(off))) for op, off, n in
                  (c.split() for c in batches[0]) if op == "pwrite"]
        if re.findall(r'^wrote (\d+)/\1 bytes at offset (\d+)$', output, re.M) != writes:
            raise ValueError("pinned write receipts disagree with the schedule")
        dumps = re.findall(r'^==== (?:Pre|Post)-Remount ==[=]?\n((?:[0-9a-f*].*\n)+)', output, re.M)
    else:
        dumps = [output.split("\n", 1)[1]]
    if len(dumps) != (2 if row == "031" else 1) or any(decode_hexdump(d) != expected for d in dumps):
        raise ValueError(f"generic/{row} disagrees with pinned images")
    return batches, commands, expected


def controls(oracle):
    history = ["write 2 5 205", "collapse 1 3", "zero 1 2"]
    for i, expected in enumerate((b"\0\0" + b"\xcd" * 5, b"\0" + b"\xcd" * 3,
                                  b"\0\0\0\xcd"), 1):
        if evaluate(oracle, history[:i]) != expected:
            raise ValueError(f"wrong image after step {i}")
    if evaluate(oracle, history + ["zero 8 3"]) != b"\0\0\0\xcd":
        raise ValueError("keep-size zero past EOF changed file data or size")
    for op in ("collapse 0 7", "collapse 1 0", "collapse 3 6", "zero 0 0"):
        try:
            evaluate(oracle, history[:1] + [op])
        except sp.CalledProcessError as e:
            if e.returncode == 2 and not e.stdout:
                continue
            raise
        raise ValueError(f"inadmissible history accepted: {op}")
    print("byte ranges: exact collapse and keep-size zero images; invalid histories rejected")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("oracle", type=Path)
    parser.add_argument("--pinned-suite", type=Path)
    options = parser.parse_args()
    oracle = options.oracle.resolve(strict=True)
    controls(oracle)
    if options.pinned_suite:
        for row in ("031", "033"):
            _, commands, expected = pinned(options.pinned_suite, row, oracle)
            print(f"generic/{row}: {len(commands)} operations; all pinned images matched ({len(expected)} bytes)")


if __name__ == "__main__":
    main()
