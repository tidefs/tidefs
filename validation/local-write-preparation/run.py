#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise complete-file preparation and disjoint FUSE progress."""
import argparse
import mmap
import hashlib
import os
from pathlib import Path
import secrets
from select import select
import subprocess as sp
import sys
import tempfile
import time


CHILD = hashlib.shake_256(b"child complete dirty image").digest(384 << 10)
SPARSE_START = 160 << 10
EXTENTS_KIB = {
    "split": [(0, 128), (288, 384)],
    "shared-chunk": [(0, 160), (192, 384)],
    "partial-separated": [(0, 160), (288, 384)],
    "four": [(16, 48), (64, 96), (272, 320), (352, 384)],
    "five": [(16, 48), (64, 96), (104, 112), (272, 320), (352, 384)],
}
ROOT = hashlib.shake_256(b"root must cross its durability boundary").digest(4096)
NEW_ROOT = hashlib.shake_256(b"a second complete image").digest(len(CHILD))
EXTRA = hashlib.shake_256(b"an eligible image without an attached credit").digest(len(CHILD))
LATER = hashlib.shake_256(b"an attached close arriving after an older waiter").digest(len(CHILD))
PEER = hashlib.shake_256(b"another attached preparation credit").digest(len(CHILD))
PREVIOUS = hashlib.shake_256(b"existing file before a bounded overwrite").digest(len(CHILD))
LARGE_OVERWRITE = hashlib.shake_256(b"a larger file image").digest(768 << 10)
LARGE_PREVIOUS = hashlib.shake_256(b"the larger predecessor").digest(len(LARGE_OVERWRITE))
MANIFEST_OVERWRITES = {"overwrite-manifest-5k": 128, "overwrite-manifest-over-limit": 208}
TAIL_SIZE = 320 << 10
TAIL_OVERWRITES = ("overwrite-tail", "overwrite-tail-partial")
CHUNK_EDGES = ("overwrite-chunk-prefix", "overwrite-chunk-suffix")
FULL_SIDE_CROSSINGS = ("overwrite-crossing-full-left", "overwrite-crossing-full-right")
FULL_TWO_CROSSINGS = ("overwrite-three-full-left", "overwrite-three-full-right")
PAIRED_FULL_EDGES = ("overwrite-paired-full-first", "overwrite-paired-full-last")
PAIRED_SHORT_EOF = ("overwrite-paired-short-eof", "overwrite-paired-short-eof-full-edges",
                    "overwrite-paired-short-eof-third", "overwrite-paired-short-eof-at-cap")
MIXED_CHUNK_OVERWRITES = ("overwrite-mixed-full-left", "overwrite-mixed-full-right")
INTERIOR_OVERWRITES = ("overwrite-interior-chunk", "overwrite-interior-crossing", "overwrite-interior-wide",
                       "overwrite-same-chunk", "overwrite-separate-chunks", "overwrite-skipped-chunk",
                       "overwrite-three-partials", "overwrite-three-separated", "overwrite-full-middle",
                       "overwrite-full-middle-sparse", "overwrite-four-on-two", *PAIRED_FULL_EDGES, *PAIRED_SHORT_EOF,
                       "overwrite-crossing-with-patches", "overwrite-crossing-with-third",
                       *CHUNK_EDGES, *FULL_SIDE_CROSSINGS, *FULL_TWO_CROSSINGS, *MIXED_CHUNK_OVERWRITES)
DATA_TO_HOLE = ("overwrite-data-to-hole", "overwrite-data-to-hole-zero")
TWO_HOLES = ("overwrite-two-holes", "overwrite-two-holes-zero", "overwrite-two-holes-zero-left")
INTERIOR_HOLES = ("overwrite-interior-hole", "overwrite-interior-hole-zero", "overwrite-interior-hole-crossing", *DATA_TO_HOLE, *TWO_HOLES)
INTERIOR_MEMBER_READS = (*INTERIOR_OVERWRITES, "overwrite-interior-hole-crossing", *DATA_TO_HOLE)
SPARSE_APPENDS = ("append-sparse-tail", "append-sparse-tail-zero", "append-sparse-tail-wide")
APPENDS = ("append-aligned", "append-unaligned", "append-unaligned-crossing", "append-unaligned-wide",
           "append-unaligned-over-limit", *SPARSE_APPENDS)
APPEND_BYTES = CHILD[:64 << 10]
DISJOINT_EXTENSIONS = ("extend-disjoint", "extend-disjoint-partial")
MIXED_EXTENSIONS = ("extend-mixed", "extend-mixed-partial", "extend-mixed-two-partial",
                    "extend-mixed-same-chunk", "extend-mixed-three-patches", "extend-mixed-three-split",
                    "extend-mixed-full-before-partial", "extend-mixed-partial-before-full",
                    "extend-mixed-paired-full", "extend-mixed-paired-wide", "extend-mixed-paired-prefix-gap",
                    "extend-mixed-paired-two-new", "extend-mixed-paired-two-new-separated",
                    "extend-mixed-paired-old-full", "extend-mixed-paired-old-third-partial")
MIXED_NEW_EXTENTS = ("extend-mixed-new-shared", "extend-mixed-new-separated", "extend-mixed-new-wide")
ALIGNED_CROSSINGS = ("extend-aligned-crossing", "extend-aligned-crossing-earlier",
                     "extend-aligned-crossing-with-patch", "extend-aligned-crossing-with-prior-chunk")
ALIGNED_CROSSING_GAPS = ("extend-aligned-crossing-gap", "extend-aligned-crossing-gap-wide")
TAIL_EXTENSIONS = ("extend-tail", "extend-tail-partial")
SHORT_TAIL_GROWTH = ("extend-tail-gap", "extend-tail-gap-next-chunk",
                     "extend-tail-gap-skip-chunk", "extend-tail-gap-skip-two",
                     "extend-tail-gap-skip-far", "extend-tail-gap-skip-far-wide",
                     "extend-tail-overlap", "extend-tail-overlap-earlier",
                     "extend-tail-two-in-one", "extend-tail-two-in-separate", "extend-tail-two-wide",
                     "extend-tail-mixed", "extend-tail-mixed-earlier", "extend-tail-mixed-earlier-wide",
                     "extend-tail-mixed-earlier-separated",
                     "extend-tail-four", "extend-tail-four-wide",
                     "extend-tail-crossing-patches", "extend-tail-crossing-wide",
                     "extend-tail-earlier-full", "extend-tail-earlier-partial",
                     "extend-tail-prefix-full", "extend-tail-prefix-partial",
                     "extend-tail-paired", "extend-tail-paired-wide", "extend-tail-paired-at-cap",
                     "extend-tail-paired-full-old", "extend-tail-paired-full-old-untouched",
                     "extend-tail-paired-full-old-third-partial",
                     "extend-tail-pair-within",
                     "extend-tail-pair-within-full-old", "extend-tail-pair-within-three")
SUFFIX_EXTENSIONS = ("extend-suffix", "extend-suffix-over-limit")
EXTENSIONS = ("extend-sparse", "extend-sparse-unaligned", *DISJOINT_EXTENSIONS,
              *MIXED_EXTENSIONS, *MIXED_NEW_EXTENTS, *ALIGNED_CROSSINGS, *ALIGNED_CROSSING_GAPS,
              *TAIL_EXTENSIONS, *SHORT_TAIL_GROWTH,
              *SUFFIX_EXTENSIONS, "extend-shared-chunk")
EXTENSION_START = 2 << 20
LARGE_OVERWRITES = ("overwrite-large-chunk", "overwrite-large-full", "overwrite-disjoint",
                    "overwrite-disjoint-unaligned")
DISJOINT_OVERWRITES = ("overwrite-disjoint", "overwrite-disjoint-unaligned")
REGROWTH = ("regrow-from-zero", "regrow-sparse-from-zero", "regrow-sparse-over-limit")
OVERWRITES = (*MANIFEST_OVERWRITES, *REGROWTH, "overwrite", "overwrite-partial", "overwrite-zero", "overwrite-chunk",
              "overwrite-chunk-zero", "overwrite-hole-zero", *LARGE_OVERWRITES, *TAIL_OVERWRITES,
              *INTERIOR_OVERWRITES, *INTERIOR_HOLES)
NEW_FILES = {"child": CHILD, "root-new": NEW_ROOT, "extra-new": EXTRA, "later-new": LATER,
             "peer-new": PEER}


def ranges(shape):
    return [(start << 10, stop << 10) for start, stop in EXTENTS_KIB[shape]]


def overwrite(shape):
    if shape == "regrow-sparse-from-zero":
        return [(16 << 10, CHILD[:32 << 10]), (8208 << 10, CHILD[96 << 10:128 << 10])]
    if shape == "regrow-sparse-over-limit":
        return [(8192 << 10, LARGE_OVERWRITE[:512 << 10])]
    if shape in ("overwrite-crossing-with-patches", "overwrite-crossing-with-third"):
        first = (16 if shape.endswith("third") else 144) << 10
        return [(first, CHILD[:16 << 10]), (240 << 10, CHILD[240 << 10:272 << 10]),
                (304 << 10, CHILD[304 << 10:320 << 10])]
    if shape == "overwrite-mixed-full-left":
        return [(0, CHILD[:128 << 10]), (272 << 10, CHILD[272 << 10:288 << 10]),
                (320 << 10, CHILD[320 << 10:336 << 10])]
    if shape == "overwrite-mixed-full-right":
        return [(16 << 10, CHILD[16 << 10:32 << 10]), (256 << 10, CHILD[256 << 10:])]
    if shape == "overwrite-four-on-two":
        return [(16 << 10, CHILD[:16 << 10]), (64 << 10, CHILD[16 << 10:32 << 10]),
                (272 << 10, CHILD[32 << 10:48 << 10]), (320 << 10, CHILD[48 << 10:64 << 10])]
    if shape == "overwrite-three-partials":
        return [(16 << 10, CHILD[:16 << 10]), (144 << 10, CHILD[16 << 10:32 << 10]),
                (272 << 10, CHILD[32 << 10:48 << 10])]
    if shape == "overwrite-full-middle":
        return [(16 << 10, CHILD[16 << 10:32 << 10]), (128 << 10, CHILD[128 << 10:256 << 10]),
                (272 << 10, CHILD[272 << 10:288 << 10])]
    if shape == "overwrite-full-middle-sparse":
        return [(16 << 10, CHILD[16 << 10:32 << 10]), (256 << 10, LARGE_OVERWRITE[256 << 10:384 << 10]),
                (400 << 10, LARGE_OVERWRITE[400 << 10:416 << 10])]
    if shape in PAIRED_SHORT_EOF:
        if shape.endswith("-full-edges"):
            return [(0, CHILD[:128 << 10]), (144 << 10, CHILD[144 << 10:160 << 10]),
                    (272 << 10, CHILD[272 << 10:288 << 10]), (384 << 10, LARGE_OVERWRITE[384 << 10:448 << 10])]
        middle = (144 if shape.endswith("-third") else 128) << 10
        return [(16 << 10, CHILD[16 << 10:32 << 10]), (middle, LARGE_OVERWRITE[middle:384 << 10]),
                (400 << 10, LARGE_OVERWRITE[400 << 10:416 << 10])]
    if shape == "overwrite-paired-full-first":
        return [(0, CHILD[:128 << 10]), (272 << 10, CHILD[272 << 10:288 << 10]),
                (400 << 10, LARGE_OVERWRITE[400 << 10:416 << 10])]
    if shape == "overwrite-paired-full-last":
        return [(16 << 10, CHILD[16 << 10:32 << 10]), (272 << 10, CHILD[272 << 10:288 << 10]),
                (384 << 10, LARGE_OVERWRITE[384 << 10:512 << 10])]
    if shape == "overwrite-three-separated":
        return [(16 << 10, CHILD[:16 << 10]), (64 << 10, CHILD[16 << 10:32 << 10]),
                (256 << 10, LARGE_OVERWRITE[256 << 10:512 << 10])]
    if shape in ("overwrite-same-chunk", "overwrite-separate-chunks", "overwrite-skipped-chunk"):
        first = (16 if shape == "overwrite-skipped-chunk" else 144) << 10
        second = (208 if shape == "overwrite-same-chunk" else 272) << 10
        return [(first, CHILD[:16 << 10]), (second, CHILD[32 << 10:48 << 10])]
    if shape in MANIFEST_OVERWRITES:
        return [(160 << 10, CHILD[160 << 10:224 << 10])]
    if shape == "overwrite-data-to-hole-zero":
        return [(160 << 10, CHILD[160 << 10:256 << 10] + bytes(32 << 10))]
    if shape == "overwrite-two-holes-zero-left":
        return [(160 << 10, bytes(96 << 10) + CHILD[256 << 10:288 << 10])]
    if shape in CHUNK_EDGES:
        start, end = ((128, 160) if shape == "overwrite-chunk-prefix" else (224, 256))
        return [(start << 10, CHILD[start << 10:end << 10])]
    if shape in FULL_SIDE_CROSSINGS:
        start, end = ((128, 288) if shape == "overwrite-crossing-full-left" else (96, 256))
        return [(start << 10, CHILD[start << 10:end << 10])]
    if shape in FULL_TWO_CROSSINGS:
        start, end = ((0, 288) if shape.endswith("-left") else (32, 384))
        return [(start << 10, CHILD[start << 10:end << 10])]
    if shape in (*INTERIOR_OVERWRITES, *INTERIOR_HOLES):
        start = 160 << 10
        if shape == "overwrite-interior-wide":
            return [(32 << 10, CHILD[32 << 10:288 << 10])]
        end = (288 if shape.endswith("-crossing") or shape in (*DATA_TO_HOLE, *TWO_HOLES) else 224) << 10
        return [(start, bytes(end - start) if shape.endswith("-zero") else CHILD[start:end])]
    if shape in TAIL_OVERWRITES:
        start = 256 << 10
        end = TAIL_SIZE if shape == "overwrite-tail" else 288 << 10
        return [(start, CHILD[start:end])]
    if shape in DISJOINT_OVERWRITES:
        start = (128 if shape == "overwrite-disjoint" else 160) << 10
        return [(start, LARGE_OVERWRITE[start:256 << 10]),
                (512 << 10, LARGE_OVERWRITE[512 << 10:640 << 10])]
    if shape == "overwrite-large-chunk":
        return [(512 << 10, LARGE_OVERWRITE[512 << 10:640 << 10])]
    if shape == "overwrite-large-full":
        return [(0, LARGE_OVERWRITE)]
    if shape == "overwrite-partial":
        return [(SPARSE_START, CHILD[SPARSE_START:])]
    if shape == "overwrite-zero":
        return [(0, bytes(128 << 10) + CHILD[128 << 10:])]
    if shape == "overwrite-chunk":
        return [(128 << 10, CHILD[128 << 10:256 << 10])]
    if shape == "overwrite-chunk-zero":
        return [(128 << 10, bytes(128 << 10))]
    if shape == "overwrite-hole-zero":
        return [(128 << 10, bytes(128 << 10) + CHILD[256 << 10:])]
    assert shape in ("overwrite", "regrow-from-zero")
    return [(0, CHILD)]


def extension(shape):
    tail = (EXTENSION_START, APPEND_BYTES)
    if shape.startswith("extend-tail-pair-within"):
        earlier = {
            "extend-tail-pair-within-full-old": [(0, CHILD[:128 << 10])],
            "extend-tail-pair-within-three": [(16 << 10, CHILD[16 << 10:32 << 10])],
        }.get(shape, [])
        return [*earlier, (160 << 10, CHILD[160 << 10:176 << 10]),
                (336 << 10, CHILD[336 << 10:352 << 10])]
    if shape.startswith("extend-tail-paired-full-old"):
        start = (16 if shape.endswith("-partial") else 0) << 10
        old = [(start, CHILD[start:128 << 10]), (160 << 10, CHILD[160 << 10:176 << 10])]
        if not shape.endswith("-untouched"):
            old.append((272 << 10, CHILD[272 << 10:288 << 10]))
        return [*old, (8208 << 10, CHILD[16 << 10:48 << 10])]
    if shape.startswith("extend-tail-paired"):
        length = {"extend-tail-paired": 32, "extend-tail-paired-wide": 160,
                  "extend-tail-paired-at-cap": 240}[shape] << 10
        return [(160 << 10, CHILD[160 << 10:176 << 10]), (272 << 10, CHILD[272 << 10:288 << 10]),
                (8208 << 10, CHILD[:length])]
    if shape.startswith("extend-tail-earlier-"):
        length = (128 if shape.endswith("full") else 112) << 10
        return [(0, CHILD[:length]), (8208 << 10, CHILD[192 << 10:224 << 10])]
    if shape.startswith("extend-tail-prefix-"):
        start = (128 if shape.endswith("-full") else 144) << 10
        return [(start, CHILD[start:288 << 10]), (8208 << 10, CHILD[320 << 10:352 << 10])]
    if shape.startswith("extend-tail-crossing-"):
        length = (240 if shape.endswith("wide") else 112) << 10
        return [(288 << 10, CHILD[:length]), (8208 << 10, CHILD[192 << 10:224 << 10])]
    if shape in ("extend-tail-four", "extend-tail-four-wide"):
        third = (8464 if shape.endswith("wide") else 8272) << 10
        return [(272 << 10, CHILD[:16 << 10]), (8208 << 10, CHILD[16 << 10:48 << 10]),
                (third, CHILD[64 << 10:96 << 10]), (8800 << 10, CHILD[96 << 10:128 << 10])]
    if shape.startswith("extend-tail-mixed"):
        start = (272 if shape == "extend-tail-mixed" else 224) << 10
        if shape.endswith("-separated"):
            return [(start, CHILD[:16 << 10]), (8208 << 10, CHILD[96 << 10:128 << 10]),
                    (8720 << 10, CHILD[128 << 10:160 << 10])]
        length = (160 if shape.endswith("-wide") else 32) << 10
        return [(start, CHILD[:16 << 10]), (8208 << 10, CHILD[96 << 10:(96 << 10) + length])]
    if shape.startswith("extend-tail-two-"):
        second = (8288 if shape == "extend-tail-two-in-one" else 8800) << 10
        first_len = (144 if shape == "extend-tail-two-wide" else 32) << 10
        return [(8208 << 10, CHILD[:first_len]), (second, CHILD[96 << 10:128 << 10])]
    if shape in SHORT_TAIL_GROWTH:
        start = {"extend-tail-gap": 352, "extend-tail-gap-next-chunk": 400,
                 "extend-tail-gap-skip-chunk": 528, "extend-tail-gap-skip-two": 656,
                 "extend-tail-gap-skip-far": 8208, "extend-tail-gap-skip-far-wide": 8208,
                 "extend-tail-overlap": 288, "extend-tail-overlap-earlier": 224}[shape] << 10
        length = (256 if shape.endswith("far-wide") else 96 if shape.startswith("extend-tail-gap-skip-") else 224) << 10
        return [(start, CHILD[:length])]
    if shape == "extend-shared-chunk":
        return [(EXTENSION_START + (16 << 10), CHILD[:32 << 10]),
                (EXTENSION_START + (80 << 10), CHILD[80 << 10:112 << 10])]
    if shape in SUFFIX_EXTENSIONS:
        length = (64 if shape == "extend-suffix" else 448) << 10
        return [(EXTENSION_START + (96 << 10), LARGE_OVERWRITE[:length])]
    if shape in TAIL_EXTENSIONS:
        start = (256 if shape == "extend-tail" else 288) << 10
        return [(start, CHILD[start:]), tail]
    if shape in MIXED_EXTENSIONS:
        if shape.startswith("extend-mixed-paired-"):
            old = [(16 << 10, CHILD[16 << 10:32 << 10]), (272 << 10, CHILD[272 << 10:288 << 10])]
            if shape.startswith("extend-mixed-paired-old-"):
                middle = (144 if shape.endswith("-partial") else 128) << 10
                return [old[0], (middle, CHILD[middle:256 << 10]), old[1],
                        (EXTENSION_START + (16 << 10), CHILD[16 << 10:64 << 10])]
            if shape.endswith("-two-new-separated"):
                return [*old, (EXTENSION_START, CHILD[:32 << 10]),
                        (EXTENSION_START + (400 << 10), CHILD[16 << 10:64 << 10])]
            length = (256 if shape.endswith("-wide") else 192 if shape.endswith("-two-new") else 128) << 10
            start = (16 << 10) if shape.endswith("-prefix-gap") else 0
            if start:
                length = 64 << 10
            return [*old, (EXTENSION_START + start, CHILD[start:length])]
        if shape == "extend-mixed-full-before-partial":
            return [(0, CHILD[:128 << 10]), (160 << 10, CHILD[160 << 10:192 << 10]), tail]
        if shape == "extend-mixed-partial-before-full":
            return [(32 << 10, CHILD[32 << 10:64 << 10]), (128 << 10, CHILD[128 << 10:256 << 10]), tail]
        if shape.startswith("extend-mixed-three-"):
            start = (144 if shape.endswith("-patches") else 16) << 10
            return [(start, CHILD[:16 << 10]), (176 << 10, CHILD[16 << 10:32 << 10]),
                    (224 << 10, CHILD[32 << 10:48 << 10]), tail]
        if shape == "extend-mixed-same-chunk":
            return [(160 << 10, CHILD[160 << 10:176 << 10]),
                    (224 << 10, CHILD[224 << 10:256 << 10]), tail]
        start = (128 if shape == "extend-mixed" else 160) << 10
        earlier = [(32 << 10, CHILD[32 << 10:64 << 10])] if shape == "extend-mixed-two-partial" else []
        return [*earlier, (start, CHILD[start:256 << 10]), tail]
    if shape in ALIGNED_CROSSINGS:
        if shape.startswith("extend-aligned-crossing-with-"):
            start = (272 if shape.endswith("-patch") else 144) << 10
            return [(start, CHILD[:16 << 10]), (352 << 10, CHILD[16 << 10:112 << 10])]
        start = (352 if shape == "extend-aligned-crossing" else 224) << 10
        return [(start, CHILD[:(448 << 10) - start])]
    if shape in ALIGNED_CROSSING_GAPS:
        length = (224 if shape.endswith("-wide") else 96) << 10
        return [(352 << 10, CHILD[:length]), tail]
    if shape in MIXED_NEW_EXTENTS:
        first_len = (256 if shape == "extend-mixed-new-wide" else 32) << 10
        second = EXTENSION_START + (80 << 10) if shape == "extend-mixed-new-shared" else 4 << 20
        return [(160 << 10, CHILD[160 << 10:176 << 10]), (224 << 10, CHILD[224 << 10:256 << 10]),
                (EXTENSION_START, CHILD[:first_len]), (second, CHILD[32 << 10:64 << 10])]
    if shape in DISJOINT_EXTENSIONS:
        length = (128 if shape == "extend-disjoint" else 64) << 10
        return [(1 << 20, CHILD[:length]), tail]
    return [tail]


def append_bytes(shape):
    if shape == "append-unaligned-over-limit":
        return CHILD[:336 << 10]
    if shape == "append-sparse-tail-wide":
        return CHILD[:192 << 10] + bytes(32 << 10)
    if shape == "append-unaligned-wide":
        return CHILD[:224 << 10]
    if shape == "append-sparse-tail-zero":
        return bytes(64 << 10) + CHILD[64 << 10:96 << 10]
    return CHILD[:96 << 10] if shape in ("append-unaligned-crossing", "append-sparse-tail") else APPEND_BYTES


def actor(kind, path, child_sync, sparse, shape):
    flags = os.O_WRONLY
    if kind == "child" and shape in APPENDS:
        flags |= os.O_APPEND
    elif kind in NEW_FILES and not (kind == "child" and shape in (*OVERWRITES, *EXTENSIONS)):
        flags |= os.O_CREAT | os.O_EXCL
    fd = os.open(path, flags, 0o600)
    if kind == "child" and shape in APPENDS:
        data = append_bytes(shape)
        assert os.write(fd, data) == len(data)
    elif kind == "child" and shape in EXTENSIONS:
        for offset, data in extension(shape):
            assert os.pwrite(fd, data, offset) == len(data)
    elif kind == "child" and shape in OVERWRITES:
        for start, data in overwrite(shape):
            assert os.pwrite(fd, data, start) == len(data)
    elif kind == "child" and shape:
        for start, stop in ranges(shape):
            assert os.pwrite(fd, CHILD[start:stop], start) == stop - start
    elif kind == "child" and sparse:
        assert os.pwrite(fd, CHILD[SPARSE_START:], SPARSE_START) == len(CHILD) - SPARSE_START
    elif kind in NEW_FILES:
        assert os.write(fd, NEW_FILES[kind]) == len(NEW_FILES[kind])
    print("ready", flush=True)
    assert sys.stdin.buffer.read(1) == b"g"
    if kind == "root":
        assert os.pwrite(fd, ROOT, 0) == len(ROOT)
        os.fsync(fd)
    if kind in ("extra-new", "later-new"):
        print("closing", flush=True)
    if kind == "child" and child_sync != "close":
        (os.fsync if child_sync == "fsync" else os.fdatasync)(fd)
        print("synced", flush=True)
        assert sys.stdin.buffer.read(1) == b"g"
    os.close(fd)
    if kind in ("root-new", "extra-new", "later-new", "peer-new"):
        with open(path, "rb", buffering=0) as f:
            os.fsync(f.fileno())
    print("done", flush=True)


def scenario(cli, work, mode, child_sync, sparse, shape, member_read_gate=None, manifest_gate=None):
    with tempfile.TemporaryDirectory(prefix="tidefs-preparation-", dir=work) as row:
        row = Path(row)
        mnt = row / "mnt"
        mnt.mkdir()
        name = "qaprep" + secrets.token_hex(4)
        member = row / "member"
        with member.open("xb") as f:
            f.truncate(256 << 20)
        dual = mode.startswith("ready-")
        fifo = mode.startswith("fifo-")
        siblings = mode.startswith("siblings-")
        suffixes = (".first", ".second") if dual or siblings else ("",)
        if mode == "fifo-ordered":
            suffixes += (".peer",)
        releases = {}
        for suffix in (*suffixes, ".waiter") if fifo or mode == "siblings-overlap" else suffixes:
            gate = row / f"release{suffix}"
            os.mkfifo(gate, 0o600)
            releases[suffix] = os.open(gate, os.O_RDWR | os.O_NONBLOCK)
        env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32)
        env.pop("TIDEFS_QA_PREP_CUT", None)
        env.pop("TIDEFS_QA_PREP_CHUNK", None)
        env.pop("TIDEFS_CONTENT_CHUNK_SIZE", None)
        owner = child = root = extra = later = peer = None

        def ctl(*args):
            return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)

        def ok(*args):
            result = ctl(*args)
            assert result.returncode == 0, (args, result.stderr, result.stdout)

        def mount(phase, instrument):
            with (row / f"{phase}.log").open("xb") as log:
                mounted_env = dict(env, TIDEFS_QA_PREP_CUT=row) if instrument else env
                if instrument and member_read_gate:
                    mounted_env.update(
                        LD_PRELOAD=str(member_read_gate),
                        TIDEFS_TEST_STALL_MEMBER=str(member),
                        TIDEFS_TEST_STALL_READ="1",
                        TIDEFS_TEST_STALL_READ_MIN=str((126 if shape in INTERIOR_MEMBER_READS else 60) << 10),
                        TIDEFS_TEST_STALL_ARM=str(row / "arm"),
                        TIDEFS_TEST_STALL_READY=str(row / "held"),
                        TIDEFS_TEST_STALL_RELEASE=str(row / "release"),
                    )
                    if manifest_gate:
                        mounted_env["TIDEFS_TEST_STALL_MANIFEST"] = (
                            "receipt" if manifest_gate == "chunk-receipt" else manifest_gate
                        )
                        if "receipt" in manifest_gate:
                            mounted_env["TIDEFS_TEST_STALL_RECEIPT_OFFSET"] = str(row / "receipt-offset")
                gate_chunk = {"shared-chunk": "1", "four": "2", "five": "2",
                              "overwrite-chunk": "1", "overwrite-chunk-zero": "1",
                              "overwrite-hole-zero": "2", "overwrite-tail": "2",
                              "overwrite-interior-hole": "1", "overwrite-interior-hole-crossing": "1",
                              "overwrite-tail-partial": "2", "append-aligned": "3",
                              "append-unaligned": "2", "append-unaligned-crossing": "2", "append-unaligned-wide": "2",
                              "append-sparse-tail": "2", "append-sparse-tail-wide": "2",
                              "extend-sparse": "16", "extend-sparse-unaligned": "16",
                              "extend-disjoint": "16", "extend-disjoint-partial": "16",
                              "extend-mixed": "16", "extend-mixed-partial": "16",
                              "extend-tail": "2", "extend-tail-partial": "2",
                              "extend-suffix": "17", "extend-suffix-over-limit": "17",
                              "extend-shared-chunk": "16",
                              "overwrite-large-chunk": "4", "overwrite-disjoint": "4",
                              "overwrite-disjoint-unaligned": "4"}.get(shape)
                if instrument and gate_chunk:
                    mounted_env["TIDEFS_QA_PREP_CHUNK"] = gate_chunk
                process = sp.Popen([cli, "pool", "import", name, "--foreground",
                                      "--mountpoint", mnt, "--devices", member],
                                   env=mounted_env,
                                   stdout=log, stderr=sp.STDOUT)
            deadline = time.monotonic() + 15
            while process.poll() is None and time.monotonic() < deadline:
                if os.path.ismount(mnt) and ctl("pool", "status", name).returncode == 0:
                    return process
                time.sleep(.025)
            if process.poll() is None:
                process.kill()
                process.wait(timeout=10)
            raise AssertionError((phase, (row / f"{phase}.log").read_text()))

        def start(kind, path):
            return sp.Popen([sys.executable, __file__, "actor", kind, path, child_sync,
                             str(int(sparse)), shape or ""],
                            stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)

        def expect(process, token, timeout=8):
            assert select([process.stdout], [], [], timeout)[0], token
            assert process.stdout.readline() == token

        def go(process):
            process.stdin.write(b"g")
            process.stdin.flush()

        def finish_child():
            if child_sync != "close":
                expect(child, b"synced\n")
                go(child)
            expect(child, b"done\n")

        def fsync(path, flags):
            fd = os.open(path, flags)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)

        def hold(process, suffix):
            (row / "arm").write_text(suffix)
            go(process)
            wait_held(process, suffix)

        def locate_predecessor_receipt(file_size):
            # Fixture only: find the last committed manifest of this size,
            # then the sole receipt naming it or the selected chunk.
            with member.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as image:
                def records(magic):
                    pos = image.rfind(magic)
                    while pos >= 0:
                        if pos >= 96 and image[pos - 96:pos - 88] == b"VLOSREC1":
                            yield pos
                        pos = image.rfind(magic, 0, pos)
                manifest = next(pos for pos in records(b"VFSCMAN")
                                if int.from_bytes(image[pos + 28:pos + 36], "little") == file_size)
                if shape in MANIFEST_OVERWRITES:
                    rows = int.from_bytes(image[manifest + 44:manifest + 52], "little")
                    assert rows == MANIFEST_OVERWRITES[shape], (shape, rows)
                record = manifest
                if manifest_gate == "chunk-receipt":
                    # Match the inode and data version of the chosen row.
                    inode = image[manifest + 12:manifest + 20]
                    grain = int.from_bytes(image[manifest + 36:manifest + 40], "little")
                    patches = overwrite(shape)
                    index = patches[int(shape == "overwrite-paired-full-first")][0] // grain
                    if shape == "overwrite-crossing-full-left":
                        index += 1  # Only the partially covered side is read.
                    count = int.from_bytes(image[manifest + 44:manifest + 52], "little")
                    rows = range(manifest + 52, manifest + 52 + count * 40, 40)
                    entry = next(row for row in rows if int.from_bytes(image[row:row + 8], "little") == index)
                    version = image[entry + 8:entry + 16]
                    chunk = inode + version + index.to_bytes(8, "little")
                    record = next(pos for pos in records(b"VFSCHNK1") if image[pos + 12:pos + 36] == chunk)
                key = image[record - 40:record - 8]
                receipt = next(records(b"TFSPRC3\0" + key))
            (row / "receipt-offset").write_text(str(receipt))

        def wait_held(process, suffix):
            deadline = time.monotonic() + 8
            while not (row / f"held{suffix}").exists() and time.monotonic() < deadline:
                assert not select([process.stdout], [], [], 0.01)[0], "child replied before the hold"
            assert (row / f"held{suffix}").exists(), "child did not enter the hold"

        try:
            ok("pool", "create", name, "--file-devices", "--no-mount", "--devices", member)
            owner = mount("initial", mode != "plain")
            ok("dataset", "create", "filesystem", name + "/child")
            assert os.path.ismount(mnt / "child")
            child_path, root_path = mnt / "child" / "new", mnt / "root"
            if shape in SPARSE_APPENDS:
                prefix = PREVIOUS[:128 << 10]
                with child_path.open("xb", buffering=0) as f:
                    assert f.write(prefix) == len(prefix)
                    os.fsync(f.fileno())
                    os.ftruncate(f.fileno(), TAIL_SIZE)
                    os.fsync(f.fileno())
                previous = prefix + bytes(TAIL_SIZE - len(prefix))
            elif shape in (*APPENDS, *EXTENSIONS):
                short = (shape.startswith("append-unaligned") or shape == "extend-sparse-unaligned"
                         or shape in (*TAIL_EXTENSIONS, *SHORT_TAIL_GROWTH))
                previous = PREVIOUS[:TAIL_SIZE] if short else PREVIOUS
                child_path.write_bytes(previous)
                fsync(child_path, os.O_RDONLY)
            elif shape in OVERWRITES:
                previous = LARGE_PREVIOUS if shape in (
                    *LARGE_OVERWRITES, *DATA_TO_HOLE, *TWO_HOLES, "overwrite-three-separated",
                    "overwrite-full-middle-sparse", *PAIRED_FULL_EDGES,
                ) else PREVIOUS
                if shape in MANIFEST_OVERWRITES:
                    previous = hashlib.shake_256(b"dense predecessor manifest").digest(
                        MANIFEST_OVERWRITES[shape] * (128 << 10)
                    )
                if shape in TAIL_OVERWRITES:
                    previous = previous[:TAIL_SIZE]
                if shape in PAIRED_SHORT_EOF:
                    previous = LARGE_PREVIOUS[:(512 if shape.endswith("-at-cap") else 448) << 10]
                if shape in (*DISJOINT_OVERWRITES, *INTERIOR_HOLES, "overwrite-hole-zero", "overwrite-skipped-chunk",
                             "overwrite-four-on-two", "overwrite-mixed-full-left", "overwrite-three-separated",
                             "overwrite-full-middle-sparse", *PAIRED_FULL_EDGES):
                    hole_start = (256 if shape in (*DISJOINT_OVERWRITES, *DATA_TO_HOLE) else 128) << 10
                    hole_end = hole_start + ((256 if shape in TWO_HOLES else 128) << 10)
                    with child_path.open("xb", buffering=0) as f:
                        assert f.write(previous[:hole_start]) == hole_start
                        f.seek(hole_end)
                        assert f.write(previous[hole_end:]) == len(previous) - hole_end
                    previous = previous[:hole_start] + bytes(hole_end - hole_start) + previous[hole_end:]
                else:
                    child_path.write_bytes(previous)
                fsync(child_path, os.O_RDONLY)
                if shape in REGROWTH:
                    with child_path.open("r+b", buffering=0) as f:
                        f.truncate(0)
                        os.fsync(f.fileno())
                    previous = b""
            if not dual:
                root_path.write_bytes(b"." * len(ROOT))
                fsync(root_path, os.O_RDONLY)
            root = start("root-new" if dual else "root", root_path)
            child = start("child", child_path)
            expect(root, b"ready\n")
            expect(child, b"ready\n")
            if siblings:
                attached = ("peer", "extra") if mode == "siblings-overlap" else ("peer",)
                for dataset in attached:
                    ok("dataset", "create", "filesystem", name + "/" + dataset)
                    assert os.path.ismount(mnt / dataset)
                peer_path = mnt / "peer" / "new"
                peer = start("peer-new", peer_path)
                expect(peer, b"ready\n")
                if mode == "siblings-overlap":
                    extra_path = mnt / "extra" / "new"
                    extra = start("extra-new", extra_path)
                    expect(extra, b"ready\n")
                hold(child, ".first")
                if extra:
                    hold(peer, ".second")
                    (row / "wait-arm").touch(exist_ok=False)
                    go(extra)
                    expect(extra, b"closing\n")
                    wait_held(extra, ".waiter")
                else:
                    go(peer)
                    assert not select([peer.stdout], [], [], 1.5)[0], "baseline peer did not wait"
                go(root)
                expect(root, b"done\n")
                if extra:
                    os.write(releases[".second"], b"g")
                    expect(peer, b"done\n")
                    assert peer_path.read_bytes() == PEER
                    assert not select([child.stdout, extra.stdout], [], [], 0)[0], "held close replied early"
                    os.write(releases[".waiter"], b"g")
                    expect(extra, b"done\n")
                    assert extra.wait(timeout=10) == 0
                    assert not select([child.stdout], [], [], 0)[0], "first close replied early"
                os.write(releases[".first"], b"g")
                expect(child, b"done\n")
                if not extra:
                    expect(peer, b"done\n")
                assert peer.wait(timeout=10) == 0
                for dataset in attached:
                    fsync(mnt / dataset, os.O_RDONLY | os.O_DIRECTORY)
                print("ready sibling synced during held encode" if extra else "ready sibling waited for held encode")
            elif fifo:
                extra_path, later_path = mnt / "extra" / "new", mnt / "later" / "new"
                for dataset in ("extra", "later"):
                    ok("dataset", "create", "filesystem", name + "/" + dataset)
                    assert os.path.ismount(mnt / dataset)
                extra = start("extra-new", extra_path)
                later = start("later-new", later_path)
                expect(extra, b"ready\n")
                expect(later, b"ready\n")
                if mode == "fifo-ordered":
                    ok("dataset", "create", "filesystem", name + "/peer")
                    peer_path = mnt / "peer" / "new"
                    peer = start("peer-new", peer_path)
                    expect(peer, b"ready\n")
                hold(child, "")
                if peer:
                    hold(peer, ".peer")
                (row / "wait-arm").touch(exist_ok=False)
                go(extra)
                expect(extra, b"closing\n")
                wait_held(extra, ".waiter")
                os.write(releases[""], b"g")
                expect(child, b"done\n")
                go(later)
                expect(later, b"closing\n")
                overtook = bool(select([later.stdout], [], [], 1.5)[0])
                if overtook:
                    expect(later, b"done\n")
                assert overtook == (mode == "fifo-baseline"), "wrong preparation admission order"
                go(root)
                expect(root, b"done\n")
                assert not select([extra.stdout], [], [], 0)[0], "older close escaped its hold"
                os.write(releases[".waiter"], b"g")
                expect(extra, b"done\n")
                if not overtook:
                    expect(later, b"done\n")
                if peer:
                    os.write(releases[".peer"], b"g")
                    expect(peer, b"done\n")
                    assert peer.wait(timeout=10) == 0
                    fsync(mnt / "peer", os.O_RDONLY | os.O_DIRECTORY)
                assert extra.wait(timeout=10) == later.wait(timeout=10) == 0
                for directory in (mnt / "extra", mnt / "later"):
                    fsync(directory, os.O_RDONLY | os.O_DIRECTORY)
                print("newer close overtook older waiter" if overtook else "older waiter kept its credit")
            elif dual:
                hold(child, ".first")
                hold(root, ".second")
                status = sp.run([cli, "pool", "status", name], env=env, text=True, capture_output=True, timeout=3)
                if mode == "ready-overlap":
                    assert status.returncode == 0, (status.stderr, status.stdout)
                else:
                    assert status.returncode == 1 and "retry pool status" in status.stderr, status
                os.write(releases[".second"], b"g")
                expect(root, b"done\n")
                assert not select([child.stdout], [], [], 0)[0], "unready close already replied"
                assert root_path.read_bytes() == NEW_ROOT
                os.write(releases[".first"], b"g")
                expect(child, b"done\n")
                detail = "owner available" if mode == "ready-overlap" else "serial baseline held owner"
                print(f"ready primary synced before held child; {detail}")
            elif mode != "plain":
                if manifest_gate and "receipt" in manifest_gate:
                    locate_predecessor_receipt(len(previous))
                hold(child, "")
                go(root)
                completed = bool(select([root.stdout], [], [], 1.5)[0])
                if completed:
                    expect(root, b"done\n")
                assert not select([child.stdout], [], [], 0)[0], "held operation already replied"
                os.write(releases[""], b"g")
                finish_child()
                if not completed:
                    expect(root, b"done\n")
                print("root fsync completed during preparation" if completed else "root fsync waited for preparation")
                assert completed == (mode == "overlap")
            else:
                go(child)
                go(root)
                finish_child()
                expect(root, b"done\n")
            assert child.wait(timeout=10) == root.wait(timeout=10) == 0
            fsync(child_path, os.O_RDONLY)
            for directory in (mnt / "child", mnt):
                fsync(directory, os.O_RDONLY | os.O_DIRECTORY)
            ok("pool", "export", name)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
            owner = mount("reopen", False)
            if shape in APPENDS:
                assert child_path.read_bytes() == previous + append_bytes(shape)
                if shape in SPARSE_APPENDS:
                    with child_path.open("rb", buffering=0) as f:
                        assert os.lseek(f.fileno(), 0, os.SEEK_HOLE) == 128 << 10
                        next_data = (384 if shape == "append-sparse-tail-zero" else 256) << 10
                        assert os.lseek(f.fileno(), 128 << 10, os.SEEK_DATA) == next_data
                        if shape == "append-sparse-tail-wide":
                            assert os.lseek(f.fileno(), 384 << 10, os.SEEK_HOLE) == 512 << 10
            elif shape in SHORT_TAIL_GROWTH:
                expected = bytearray(previous)
                for start, data in extension(shape):
                    expected.extend(bytes(max(0, start + len(data) - len(expected))))
                    expected[start:start + len(data)] = data
                assert child_path.read_bytes() == expected
                if shape.startswith("extend-tail-pair-within"):
                    with child_path.open("rb", buffering=0) as f:
                        assert os.lseek(f.fileno(), 0, os.SEEK_HOLE) == len(expected)
                if shape.startswith(("extend-tail-mixed", "extend-tail-four", "extend-tail-crossing-",
                                     "extend-tail-earlier-", "extend-tail-prefix-", "extend-tail-paired")):
                    with child_path.open("rb", buffering=0) as f:
                        hole = {"extend-tail-crossing-patches": 512, "extend-tail-crossing-wide": 640}.get(shape, 384) << 10
                        assert os.lseek(f.fileno(), 320 << 10, os.SEEK_HOLE) == hole
                        assert os.lseek(f.fileno(), hole, os.SEEK_DATA) == 8192 << 10
                        if shape in ("extend-tail-four", "extend-tail-mixed-earlier-separated"):
                            assert os.lseek(f.fileno(), 8192 << 10, os.SEEK_HOLE) == 8320 << 10
                            assert os.lseek(f.fileno(), 8320 << 10, os.SEEK_DATA) == 8704 << 10
                if shape.startswith(("extend-tail-gap-skip-", "extend-tail-two-")):
                    first, _ = extension(shape)[0]
                    with child_path.open("rb", buffering=0) as f:
                        assert os.lseek(f.fileno(), 320 << 10, os.SEEK_HOLE) == 384 << 10
                        assert os.lseek(f.fileno(), 384 << 10, os.SEEK_DATA) == (first // (128 << 10)) * (128 << 10)
                        if shape == "extend-tail-two-in-separate":
                            assert os.lseek(f.fileno(), 8192 << 10, os.SEEK_HOLE) == 8320 << 10
                            assert os.lseek(f.fileno(), 8320 << 10, os.SEEK_DATA) == 8704 << 10
            elif shape in EXTENSIONS:
                expected = bytearray(previous)
                extents = extension(shape)
                for offset, data in extents:
                    if offset > len(expected):
                        expected.extend(bytes(offset - len(expected)))
                    expected[offset:offset + len(data)] = data
                with child_path.open("rb", buffering=0) as f:
                    assert f.read() == expected
                    if shape in ALIGNED_CROSSINGS:
                        assert os.lseek(f.fileno(), 0, os.SEEK_HOLE) == len(expected)
                    elif shape in ALIGNED_CROSSING_GAPS:
                        hole_start = (640 if shape.endswith("-wide") else 512) << 10
                        assert os.lseek(f.fileno(), 0, os.SEEK_HOLE) == hole_start
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == EXTENSION_START
                    else:
                        hole_start = len(previous) if shape.startswith("extend-mixed-paired-") else 512 << 10
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_HOLE) == hole_start
                        first_extension = next(offset for offset, _ in extents if offset >= len(previous))
                        if shape == "extend-mixed-paired-prefix-gap" or shape.startswith("extend-mixed-paired-old-"):
                            # The unwritten prefix of a materialized chunk reads as zeros.
                            first_extension = EXTENSION_START
                        next_data = os.lseek(f.fileno(), hole_start, os.SEEK_DATA)
                        if shape in SUFFIX_EXTENSIONS or shape == "extend-shared-chunk":
                            assert EXTENSION_START <= next_data <= first_extension
                        else:
                            assert next_data == first_extension
                    if shape in DISJOINT_EXTENSIONS:
                        hole_start = (1 << 20) + (128 << 10)
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_HOLE) == hole_start
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == EXTENSION_START
                    if shape in MIXED_NEW_EXTENTS[1:]:
                        hole_start = EXTENSION_START + ((256 if shape == "extend-mixed-new-wide" else 128) << 10)
                        assert os.lseek(f.fileno(), EXTENSION_START, os.SEEK_HOLE) == hole_start
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == 4 << 20
                    if shape == "extend-mixed-paired-two-new-separated":
                        hole_start = EXTENSION_START + (128 << 10)
                        assert os.lseek(f.fileno(), EXTENSION_START, os.SEEK_HOLE) == hole_start
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == EXTENSION_START + (384 << 10)
            elif shape in OVERWRITES:
                expected = bytearray(previous)
                for start, data in overwrite(shape):
                    if start > len(expected):
                        expected.extend(bytes(start - len(expected)))
                    expected[start:start + len(data)] = data
                with child_path.open("rb", buffering=0) as f:
                    assert f.read() == expected
                    if shape == "regrow-sparse-from-zero":
                        assert os.lseek(f.fileno(), 0, os.SEEK_HOLE) == 128 << 10
                        assert os.lseek(f.fileno(), 128 << 10, os.SEEK_DATA) == 8192 << 10
                    if shape == "regrow-sparse-over-limit":
                        assert os.lseek(f.fileno(), 0, os.SEEK_HOLE) == 0
                        assert os.lseek(f.fileno(), 0, os.SEEK_DATA) == 8192 << 10
                    if shape in ("overwrite-zero", "overwrite-chunk-zero"):
                        assert os.lseek(f.fileno(), start, os.SEEK_DATA) == start
                    if shape in (*DISJOINT_OVERWRITES, "overwrite-hole-zero", "overwrite-interior-hole-zero",
                                 "overwrite-data-to-hole-zero", "overwrite-skipped-chunk", "overwrite-four-on-two",
                                 "overwrite-mixed-full-left", "overwrite-three-separated", "overwrite-full-middle-sparse",
                                 *PAIRED_FULL_EDGES):
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_HOLE) == hole_start
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == hole_end
                    if shape in ("overwrite-interior-hole", "overwrite-interior-hole-crossing", "overwrite-data-to-hole"):
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == hole_start
                    if shape in TWO_HOLES:
                        if shape == "overwrite-two-holes-zero-left":
                            assert os.lseek(f.fileno(), hole_start, os.SEEK_HOLE) == hole_start
                            assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == 256 << 10
                        elif shape.endswith("-zero"):
                            assert os.lseek(f.fileno(), hole_start, os.SEEK_HOLE) == hole_start
                            assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == hole_end
                        else:
                            assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == hole_start
                            assert os.lseek(f.fileno(), hole_start, os.SEEK_HOLE) == len(expected)
            elif shape:
                expected = bytearray(len(CHILD))
                extents = ranges(shape)
                for start, stop in extents:
                    expected[start:stop] = CHILD[start:stop]
                with child_path.open("rb", buffering=0) as f:
                    assert f.read() == expected
                    if shape in ("split", "four", "five"):
                        hole_start = 128 << 10
                        next_start = next(start for start, _ in extents if start >= hole_start)
                        assert os.lseek(f.fileno(), hole_start, os.SEEK_HOLE) == hole_start
                        assert 256 << 10 <= os.lseek(f.fileno(), hole_start, os.SEEK_DATA) <= next_start
            elif sparse:
                with child_path.open("rb", buffering=0) as f:
                    assert f.read() == bytes(SPARSE_START) + CHILD[SPARSE_START:]
                    assert os.lseek(f.fileno(), 0, os.SEEK_HOLE) == 0
                    assert 128 << 10 <= os.lseek(f.fileno(), 0, os.SEEK_DATA) <= SPARSE_START
            else:
                assert child_path.read_bytes() == CHILD
            assert root_path.read_bytes() == (NEW_ROOT if dual else ROOT)
            if extra:
                assert extra_path.read_bytes() == EXTRA
            if later:
                assert later_path.read_bytes() == LATER
            if peer:
                assert peer_path.read_bytes() == PEER
            ok("pool", "export", name)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
            print("exact contents after reopen")
        finally:
            for release in releases.values():
                os.close(release)
            for process in (peer, later, extra, child, root, owner):
                if process and process.poll() is None:
                    process.kill()
                    process.wait(timeout=10)
            for point in (mnt / "peer", mnt / "later", mnt / "extra", mnt / "child", mnt):
                if sp.run(["findmnt", "-rn", "-M", point], stdout=sp.DEVNULL, timeout=6).returncode == 0:
                    sp.run(["umount", point], check=True, timeout=10)


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "actor":
        actor(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5] == "1", sys.argv[6])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("cli", type=Path)
        parser.add_argument("scratch", type=Path)
        parser.add_argument("mode", choices=("plain", "serial", "overlap", "ready-serial", "ready-overlap",
                                             "fifo-baseline", "fifo-ordered", "siblings-serial", "siblings-overlap"))
        parser.add_argument("--child-sync", choices=("close", "fsync", "fdatasync"), default="close")
        parser.add_argument("--member-read-gate", type=Path, help="use local-read-progress/stall.c's pread gate")
        parser.add_argument("--manifest-gate", nargs="?", const="second",
                            choices=("first", "second", "receipt", "receipt-second", "chunk-receipt"),
                            help="hold a manifest body/receipt read, or the predecessor chunk's receipt")
        geometry = parser.add_mutually_exclusive_group()
        geometry.add_argument("--sparse", action="store_true", help="write one child extent after a leading hole")
        geometry.add_argument("--extents", choices=(*EXTENTS_KIB, *OVERWRITES, *APPENDS, *EXTENSIONS),
                              help="write a sparse extent layout, overwrite, append, or extension")
        args = parser.parse_args()
        if (args.child_sync != "close" or args.sparse or args.extents) and args.mode not in ("plain", "serial", "overlap"):
            parser.error("--child-sync, --sparse and --extents apply to plain, serial, and overlap")
        if args.manifest_gate:
            if args.manifest_gate == "chunk-receipt" and args.extents not in (
                "overwrite-interior-crossing", "overwrite-interior-wide", "overwrite-full-middle",
                "overwrite-full-middle-sparse", *PAIRED_FULL_EDGES, *CHUNK_EDGES,
                *FULL_SIDE_CROSSINGS, "overwrite-mixed-full-right",
            ):
                parser.error("--manifest-gate chunk-receipt requires a supported predecessor chunk overwrite")
            if not args.member_read_gate or args.mode not in ("serial", "overlap") or args.extents not in (
                *INTERIOR_OVERWRITES, *INTERIOR_HOLES, *MANIFEST_OVERWRITES,
                "overwrite-chunk", "overwrite-disjoint", *REGROWTH,
                *APPENDS, *SHORT_TAIL_GROWTH, *MIXED_EXTENSIONS, *MIXED_NEW_EXTENTS, *ALIGNED_CROSSINGS,
                *ALIGNED_CROSSING_GAPS, "extend-sparse", "extend-suffix-over-limit",
            ):
                parser.error("--manifest-gate requires --member-read-gate, serial or overlap, and a supported write shape")
        elif args.member_read_gate and (args.mode not in ("serial", "overlap")
                                       or args.extents not in ("append-unaligned-crossing", "append-unaligned-wide", *INTERIOR_MEMBER_READS)):
            parser.error("--member-read-gate requires serial or overlap with a supported append or interior overwrite")
        scenario(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode,
                 args.child_sync, args.sparse, args.extents,
                 args.member_read_gate.resolve(strict=True) if args.member_read_gate else None, args.manifest_gate)
