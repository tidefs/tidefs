#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Rewrite only fixed-width, known diagnostic paths in Linux x86-64 ELF files."""

import argparse
import re
import struct
from pathlib import Path


EHDR = struct.Struct('<16sHHIQQQIHHHHHH')
SHDR = struct.Struct('<IIQQQQIIQQ')
STORE_ROOT = re.compile(rb'/nix/store/([0-9a-z]{32})-[^/\s]+')
SOURCE_FILE = re.compile(rb'[0-9A-Za-z_./+-]+?\.(?:rs|c|h|inc)')


def rodata(data):
    ident, kind, machine, _, _, _, shoff, _, size, _, _, entsize, count, stridx = EHDR.unpack_from(data)
    if (ident[:7] != b'\x7fELF\x02\x01\x01' or kind not in (1, 2, 3) or machine != 62
            or size != EHDR.size or entsize != SHDR.size or not 0 < stridx < count
            or not size <= shoff <= len(data) - entsize * count):
        raise ValueError('not a supported x86-64 ELF section table')
    sections = [SHDR.unpack_from(data, shoff + i * entsize) for i in range(count)]
    _, typ, _, _, names, names_len, *_ = sections[stridx]
    if typ != 3 or names + names_len > len(data):
        raise ValueError('invalid section names')
    ranges = []
    for name_off, typ, flags, _, offset, length, *_ in sections:
        start = names + name_off
        end = data.find(b'\0', start, names + names_len)
        if end < 0:
            raise ValueError('unterminated section name')
        if data[start:end] == b'.rodata':
            if typ != 1 or flags & 7 != 2 or offset + length > len(data):
                raise ValueError('not read-only allocated data')
            ranges.append((offset, offset + length))
    if len(ranges) != 1:
        raise ValueError('expected one .rodata section')
    return ranges[0]


def remap(data, mappings):
    low, high = rodata(data)
    edits = []
    for root, label, directory in mappings:
        match = STORE_ROOT.fullmatch(root)
        if not match or not directory.startswith(b'/') or not directory.endswith(b'/'):
            raise ValueError('invalid source prefix')
        # Preserve relative file, line/column information and byte offsets,
        # including Rust length-delimited panic locations and relocations.
        if len(label) >= len(root) or not re.fullmatch(rb'/usr/src/[0-9a-z/-]+', label):
            raise ValueError('invalid replacement label')
        replacement = label + b'/' * (len(root) - len(label))
        key = match[1]
        key_offset = match.start(1)
        prefix = root + directory
        for m in re.finditer(key, data):
            start = m.start() - key_offset
            tail = start + len(prefix)
            if (start < low or tail >= high or not data.startswith(prefix, start)
                    or not SOURCE_FILE.match(data, tail, high)):
                raise ValueError(f'non-diagnostic reference to {root.decode()} at offset {m.start()}')
            edits.append((start, len(root), replacement))
    out = bytearray(data)
    end = low
    for start, width, replacement in sorted(edits):
        if start < end:
            raise ValueError('overlapping diagnostic references')
        end = start + width
        out[start:end] = replacement
    return out, len(edits)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--path', nargs=3, action='append', required=True,
                   metavar=('STORE_ROOT', 'DIAGNOSTIC_LABEL', 'SOURCE_DIRECTORY'))
    p.add_argument('elf', nargs='+', type=Path)
    args = p.parse_args()
    mappings = [tuple(s.encode() for s in group) for group in args.path]
    # Validate all inputs before changing any; a failure stops the package.
    checked = []
    for path in args.elf:
        try:
            rewritten, count = remap(path.read_bytes(), mappings)
        except (ValueError, struct.error) as error:
            p.exit(1, f'{path}: {error}\n')
        checked.append((path, rewritten, count))
    for path, rewritten, count in checked:
        if count:
            path.write_bytes(rewritten)
        print(f'{path.name}: remapped {count} diagnostic paths')


if __name__ == '__main__':
    main()
