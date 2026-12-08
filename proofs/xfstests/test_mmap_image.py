#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check extracted mmap images; optionally compare the six pinned schedules."""

import argparse
from pathlib import Path
import re
import subprocess as sp


def evaluate(oracle, commands):
    return sp.run([oracle], input=("\n".join(commands) + "\n").encode(),
                  capture_output=True, check=True, timeout=30).stdout


def number(token):
    return int(token[:-1]) * 1024 if token.endswith("k") else int(token, 0)


def model_command(command):
    match command.split():
        case ["truncate", size]:
            return f"resize {number(size)}"
        case ["pwrite" | "mwrite" as op, "-S", seed, off, count]:
            return f"{'write' if op == 'pwrite' else op} {number(off)} {number(count)} {number(seed)}"
        case ["mmap", "-rw", "0", size]:
            return f"map {number(size)}"
        case ["mremap", size] | ["mremap", "-m", size]:
            return f"remap {number(size)}"
        case ["msync", "-s", "0", size]:
            return f"flush {number(size)}"
        case ["munmap"]:
            return "unmap"
        case ["close"]:
            return "close"
        case _:
            raise ValueError(f"unknown pinned command: {command}")


def histories(script):
    groups = re.findall(r'^\$XFS_IO_PROG -t -f \\\n(.*?)^\$testfile \| _filter_xfs_io$',
                        script, re.M | re.S)
    if len(groups) != 3:
        raise ValueError("expected three pinned histories")
    for group in groups:
        commands = []
        for line in group.splitlines():
            match = re.fullmatch(r'\s*-c "([^"]+)"\s*(?:`#[^`]*`\s*)?\\', line)
            if match is None:
                raise ValueError(f"unparsed pinned command line: {line}")
            commands.append(match[1])
        yield commands


def images(output):
    sections = re.findall(r'^==== (?:Pre|Post)-Remount ==[=]?\n((?:[0-9a-f*].*\n)+)', output, re.M)
    if len(sections) != 6:
        raise ValueError("expected six pinned before/after hexdumps")
    for section in sections:
        image = bytearray()
        repeat = False
        block = b""
        lines = section.splitlines()
        for line in lines[:-1]:
            if line == "*" and not repeat and len(block) == 16:
                repeat = True
                continue
            addr, *values = line.partition(">")[0].split()
            offset = int(addr, 16)
            if repeat:
                gap = offset - len(image)
                if gap < 0 or gap % 16:
                    raise ValueError("invalid hexdump repetition")
                image.extend(block * (gap // 16))
                repeat = False
            if len(image) != offset or not 1 <= len(values) <= 16:
                raise ValueError("invalid hexdump offset or width")
            block = bytes.fromhex(" ".join(values))
            if len(block) != len(values):
                raise ValueError("invalid hexdump byte")
            image.extend(block)
        size = int(lines[-1], 16)
        if repeat:
            gap = size - len(image)
            if gap < 0 or gap % 16:
                raise ValueError("invalid terminal hexdump repetition")
            image.extend(block * (gap // 16))
        if len(image) != size:
            raise ValueError("hexdump EOF mismatch")
        yield bytes(image)


def pinned(suite, row, oracle):
    test = suite / "tests" / "generic" / row
    dumps = list(images(test.with_suffix(".out").read_text()))
    for i, commands in enumerate(histories(test.read_text())):
        expected = evaluate(oracle, list(map(model_command, commands)))
        if expected != dumps[2 * i] or expected != dumps[2 * i + 1]:
            raise ValueError(f"generic/{row} history {i + 1} disagrees with pinned images")
        yield commands, expected


def controls(oracle):
    admitted = ["resize 8", "map 8", "mwrite 0 8 90", "resize 3", "resize 8",
                "mwrite 4 2 89", "close"]
    if evaluate(oracle, admitted) != b"ZZZ\x00YY\x00\x00":
        raise ValueError("mapped shrink/regrowth lost the prefix or revived discarded bytes")
    bad = [
        ["resize 8", "mwrite 3 2 89", "close"],
        ["resize 8", "map 8", "resize 3", "mwrite 3 1 89", "close"],
        ["resize 8", "map 8", "remap 3", "mwrite 3 1 89", "close"],
        ["resize 8", "remap 8", "close"],
        ["resize 8", "map 8", "flush 9", "close"],
        ["resize 8", "map 8"],
    ]
    for commands in bad:
        try:
            evaluate(oracle, commands)
        except sp.CalledProcessError as error:
            if error.returncode == 2 and not error.stdout:
                continue
            raise
        raise ValueError(f"invalid history accepted: {commands}")
    print("mmap/truncate model: discarded bytes stay zero and invalid histories are rejected")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("oracle", type=Path)
    parser.add_argument("--pinned-suite", type=Path)
    options = parser.parse_args()
    oracle = options.oracle.resolve(strict=True)
    controls(oracle)
    if options.pinned_suite:
        for row in ("029", "030"):
            sizes = [len(expected) for _, expected in pinned(options.pinned_suite, row, oracle)]
            print(f"generic/{row}: three histories matched all pinned before/after bytes: {sizes}")


if __name__ == "__main__":
    main()
