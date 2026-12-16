#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Observe an ordinary ublk fsync and an independent FUSE fsync."""
import argparse
from contextlib import ExitStack
import errno
import fcntl
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import secrets
from select import select
import socket
import stat
import struct
import subprocess as sp
import sys
import tempfile
import time

BLOCK = 4096
# Linux _IO(0x12, 119/127); both commands take two native u64 values.
BLKDISCARD = 0x1277
BLKZEROOUT = 0x127f
PREFIX = b'A' * BLOCK
PAYLOAD = b'C' * (8 * BLOCK)
SECOND_PAYLOAD = b'D' * (8 * BLOCK)
THIRD_PAYLOAD = b'E' * (8 * BLOCK)
BLOCK_PAYLOADS = {'volume': PAYLOAD, 'sibling': SECOND_PAYLOAD, 'third': THIRD_PAYLOAD}
LARGE_PAYLOAD = PAYLOAD * 3
BOUNDARY = 1 << 20
MAPLESS_LEN = 64 * 1024
MAPLESS_START = BOUNDARY - MAPLESS_LEN // 2
RADIX_BOUNDARY = 256 * BOUNDARY
OUTER_RADIX_BOUNDARY = 256 * RADIX_BOUNDARY
DEEP_RADIX_BOUNDARY = 256 * OUTER_RADIX_BOUNDARY
FIFTH_LEVEL_BOUNDARY = 256 * DEEP_RADIX_BOUNDARY
SIXTH_LEVEL_BOUNDARY = 256 * FIFTH_LEVEL_BOUNDARY
RADIX_PAIR = b'L' * BLOCK + b'R' * BLOCK
SHARED_PREFIX_WRITES = (BOUNDARY, 2 * BOUNDARY)
DISJOINT_PREFIX_WRITES = (3 * OUTER_RADIX_BOUNDARY, 4 * OUTER_RADIX_BOUNDARY)
CROSS_START = BOUNDARY - 8 * BLOCK
MIXED_ZERO_START = BOUNDARY - BLOCK
CROSS_PAYLOAD = PAYLOAD + b'R' * len(PAYLOAD)
PLAN_CROSS_PAYLOAD = bytes(BLOCK) + b'L' * (7 * BLOCK) + b'R' * (7 * BLOCK) + bytes(BLOCK)
DIRTY_BLOCK = b'Z' * BLOCK
DISCARD_FLUSH_SEED = b'K' * (67 * BLOCK)
DISCARD_FLUSH_START = 3 * BLOCK
SCAN_PAYLOAD = bytes(2 * BLOCK) + PAYLOAD + bytes(6 * BLOCK)
SCAN_WIDE = SCAN_PAYLOAD + bytes(47 * BLOCK) + DIRTY_BLOCK
PLAN_WIDE_START = BOUNDARY - 32 * BLOCK
PLAN_WIDE_BRANCH_START = RADIX_BOUNDARY - 32 * BLOCK
PLAN_WIDE_OUTER_START = OUTER_RADIX_BOUNDARY - 32 * BLOCK
PLAN_WIDE_DEEP_START = DEEP_RADIX_BOUNDARY - 32 * BLOCK
PLAN_WIDE_TOP_START = FIFTH_LEVEL_BOUNDARY - 32 * BLOCK
PLAN_WIDE_DEEPEST_START = SIXTH_LEVEL_BOUNDARY - 32 * BLOCK
ZERO_CROSSING = {'mixed': (MIXED_ZERO_START, 2 * BLOCK),
                 'wide': (PLAN_WIDE_START, 64 * BLOCK),
                 'committed': (PLAN_WIDE_START, 64 * BLOCK),
                 'full': (PLAN_WIDE_START, BOUNDARY),
                 'oversized': (PLAN_WIDE_START, 65 * BLOCK)}
PLAN_WIDE_WRITES = {'plan-wide': SCAN_WIDE, 'plan-wide-fresh': SCAN_WIDE,
                    'plan-wide-full-fresh': SCAN_WIDE * 4,
                    'plan-wide-branch-fresh': SCAN_WIDE,
                    'plan-wide-outer-fresh': SCAN_WIDE,
                    'plan-wide-deep-fresh': SCAN_WIDE,
                    'plan-wide-top-fresh': SCAN_WIDE,
                    'plan-wide-deepest-fresh': SCAN_WIDE,
                    'plan-wide-oversized': SCAN_WIDE + b'Y' * BLOCK}
PLAN_WIDE_STARTS = {'plan-wide-branch-fresh': PLAN_WIDE_BRANCH_START,
                    'plan-wide-outer-fresh': PLAN_WIDE_OUTER_START,
                    'plan-wide-deep-fresh': PLAN_WIDE_DEEP_START,
                    'plan-wide-top-fresh': PLAN_WIDE_TOP_START,
                    'plan-wide-deepest-fresh': PLAN_WIDE_DEEPEST_START}
SCAN_WRITES = {'scan': SCAN_PAYLOAD, 'scan-wide': SCAN_WIDE,
               'scan-oversized': SCAN_WIDE + b'Y' * BLOCK}
SPAN = hashlib.shake_256(b'committed volume allocation').digest(8 * BLOCK)
PAIR_PREFIX = hashlib.shake_256(b'first volume allocation').digest(4 * BLOCK)
FILE = b'F' * BLOCK
COLD_PREFIX = hashlib.shake_256(b'not the requested range').digest(1 << 20)
COLD_DATA = hashlib.shake_256(b'cold attached filesystem').digest(1 << 20)
READ_EDITS = {
    'read-dirty-volume': ((3, DIRTY_BLOCK),),
    'read-zero-volume': ((3, bytes(BLOCK)),),
    'read-disjoint-volume': ((7, DIRTY_BLOCK),),
    'read-interior-volume': ((4, DIRTY_BLOCK),),
    'read-trailing-zero-volume': ((6, bytes(BLOCK)),),
    'read-two-edits-volume': ((4, DIRTY_BLOCK), (6, bytes(BLOCK))),
    'read-three-edits-volume': ((4, DIRTY_BLOCK), (5, b'Y' * BLOCK), (6, bytes(BLOCK))),
    'read-pending-volume': ((3, DIRTY_BLOCK), (4, bytes(BLOCK))),
}
READ_EDITS['read-four-edits-volume'] = READ_EDITS['read-three-edits-volume'] + ((7, b'X' * BLOCK),)
READ_EDITS['read-pending-partial-volume'] = READ_EDITS['read-pending-volume']


def leaf_writes(count):
    blocks = {4: (4, 4, 4, 4), 5: (4, 4, 4, 3, 1), 6: (4, 4, 4, 2, 1, 1),
              8: (2,) * 8, 9: (2,) * 7 + (1, 1)}[count]
    for leaf, length in enumerate(blocks):
        yield leaf * BOUNDARY + 2 * BLOCK, bytes([0x61 + leaf]) * (length * BLOCK)


def discard_flush_count(kind):
    return 65 if kind.endswith('oversized') else 64


def discard_flush_payload(kind):
    if kind == 'flush-discard-mixed-payload-over':
        return DIRTY_BLOCK * 17
    return DIRTY_BLOCK if kind.startswith('flush-discard-mixed') else b''


def discard_flush_image(kind):
    count = discard_flush_count(kind)
    payload = discard_flush_payload(kind)
    cleared = payload + bytes(count * BLOCK - len(payload))
    return DISCARD_FLUSH_SEED[:BLOCK] + cleared + DISCARD_FLUSH_SEED[(1 + count) * BLOCK:]


def block_io(fd, offset, data, write=False):
    with mmap.mmap(-1, len(data)) as buf:
        if write:
            buf[:] = data
            assert os.pwritev(fd, [buf], offset) == len(data)
        else:
            assert os.preadv(fd, [buf], offset) == len(data)
            assert buf[:] == data


def check_volume_node(members, disk, offsets, node, split):
    if node == 'payload':
        checks = ((3 * BLOCK, SPAN[BLOCK:5 * BLOCK]),)
        unaffected = (BOUNDARY, bytes(BLOCK))
    elif split:
        checks = ((split - 2 * BLOCK, PAIR_PREFIX[-2 * BLOCK:] + SPAN[:2 * BLOCK]),
                  (split + len(SPAN), bytes(BLOCK)))
        unaffected = (split - BLOCK, PAIR_PREFIX[-BLOCK:])
    else:
        checks = ((3 * BLOCK, SPAN[BLOCK:2 * BLOCK]), (BLOCK, bytes(BLOCK)))
        if node == 'leaf':
            unaffected = (BOUNDARY, bytes(BLOCK))
        else:
            unaffected = None
            checks += ((BOUNDARY, bytes(BLOCK)),)
    with ExitStack() as stack:
        changed = []
        fd = os.open(disk, os.O_RDONLY | os.O_DIRECT)
        stack.callback(os.close, fd)
        verified = checks + ((unaffected,) if unaffected else ())
        for offset, expected in verified:
            block_io(fd, offset, expected)
        try:
            for member, at in zip(members, offsets, strict=True):
                backing = stack.enter_context(open(member, 'r+b', buffering=0))
                child = at + {'payload': 0, 'leaf': 18, 'map': 14}[node]
                old = os.pread(backing.fileno(), 1, child)
                assert len(old) == 1
                changed.append((backing, child, old))
                assert os.pwrite(backing.fileno(), bytes([old[0] ^ 1]), child) == 1
                os.fsync(backing.fileno())
                if len(changed) < len(members):
                    for offset, expected in verified:
                        block_io(fd, offset, expected)
            for offset, expected in checks:
                with mmap.mmap(-1, len(expected)) as page:
                    sentinel = b'\xa7' * len(expected)
                    page[:] = sentinel
                    try:
                        os.preadv(fd, [page], offset)
                    except OSError as error:
                        assert error.errno in (errno.EIO, errno.EINVAL) and page[:] == sentinel, error
                    else:
                        raise AssertionError(f'warm read returned bytes under damaged volume {node}')
            if unaffected:
                block_io(fd, *unaffected)
        finally:
            for backing, child, old in changed:
                assert os.pwrite(backing.fileno(), old, child) == 1
                os.fsync(backing.fileno())
        for offset, expected in verified:
            block_io(fd, offset, expected)
    if len(members) == 2:
        print(f'one damaged {node} copy fell back to the peer', flush=True)
    print(f'warm reads rejected damage to the volume {node}; restored bytes exact', flush=True)


def allocation_positions(image, body=PREFIX + SPAN):
    with image.open('rb') as backing, mmap.mmap(backing.fileno(), 0, access=mmap.ACCESS_READ) as media:
        allocation = media.find(body)
        assert allocation >= 96 and media.find(body, allocation + 1) == -1
        header = media[allocation - 96:allocation]
        assert header[:8] == b'VLOSREC1' and int.from_bytes(header[24:32], 'little') == len(body)
        prefix = b'TFSPRC3\0' + header[56:88]
        receipt = media.find(prefix)
        assert receipt >= 96 and media.find(prefix, receipt + 1) == -1
        assert media[receipt - 96:receipt - 88] == b'VLOSREC1'
        assert int.from_bytes(media[receipt + 60:receipt + 68], 'little') == len(body)
        return allocation, receipt


def check_allocation_damage(member, disk, allocation, receipt):
    expected = SPAN[BLOCK:5 * BLOCK]
    fd = os.open(disk, os.O_RDONLY | os.O_DIRECT)
    try:
        with open(member, 'r+b', buffering=0) as backing, mmap.mmap(-1, len(expected)) as page:
            def set_byte(at, byte):
                assert os.pwrite(backing.fileno(), byte, at) == 1
                os.fsync(backing.fileno())

            block_io(fd, 3 * BLOCK, expected)
            try:
                set_byte(receipt, b'!')
                block_io(fd, 3 * BLOCK, expected)
                print('unreadable allocation receipt: guarded range exact', flush=True)
                set_byte(allocation, bytes([PREFIX[0] ^ 1]))
                sentinel = b'\xa7' * len(expected)
                page[:] = sentinel
                try:
                    os.preadv(fd, [page], 3 * BLOCK)
                except OSError as error:
                    assert error.errno in (errno.EIO, errno.EINVAL) and page[:] == sentinel, error
                else:
                    raise AssertionError('damage outside the requested slice returned data')
            finally:
                set_byte(allocation, PREFIX[:1])
                set_byte(receipt, b'T')
            block_io(fd, 3 * BLOCK, expected)
    finally:
        os.close(fd)
    print('damaged allocation refused without changing the caller buffer; restored range exact', flush=True)


def sparse_read_image(staged, uncovered=False):
    if not staged:
        return bytes(MAPLESS_LEN)
    half = MAPLESS_LEN // 2
    middle = SPAN[:BLOCK] if uncovered else bytes(BLOCK)
    return bytes(half - BLOCK) + DIRTY_BLOCK + middle + PREFIX + bytes(half - 2 * BLOCK)


def padded_pair_bytes(gap):
    return bytes(BLOCK) + PAIR_PREFIX + bytes(gap) + SPAN + bytes(BLOCK)


def one_padded_span(shape):
    if shape == 'same':
        return 2 * BLOCK, BLOCK, bytes(BLOCK) + SPAN + bytes(BLOCK)
    if shape == 'left':
        return BOUNDARY, BOUNDARY - BLOCK, bytes(BLOCK) + SPAN + bytes(BLOCK)
    assert shape == 'right'
    at = BOUNDARY - len(SPAN)
    return at, at - BLOCK, bytes(BLOCK) + SPAN + bytes(BLOCK)


def actor(kind, path, branch_offset=RADIX_BOUNDARY, third_offset=0):
    if kind.startswith('read-padded-span-'):
        _, at, expected = one_padded_span(kind.removeprefix('read-padded-span-'))
        fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
        try:
            print('ready', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
            block_io(fd, at, expected)
            print('done', flush=True)
        finally:
            os.close(fd)
        return
    if kind == 'read-padded-pair':
        fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
        try:
            print('ready', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
            block_io(fd, branch_offset, padded_pair_bytes(third_offset))
            print('done', flush=True)
        finally:
            os.close(fd)
        return
    if kind in ('read-mapless', 'read-mapless-staged', 'read-captured', 'read-captured-partial'):
        staged = kind != 'read-mapless'
        fd = os.open(path, (os.O_RDWR if staged else os.O_RDONLY) | os.O_DIRECT)
        try:
            if staged:
                block_io(fd, BOUNDARY - BLOCK, DIRTY_BLOCK, write=True)
                block_io(fd, BOUNDARY + BLOCK, PREFIX, write=True)
            print('ready', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
            block_io(fd, MAPLESS_START, sparse_read_image(staged, kind == 'read-captured-partial'))
            print('done', flush=True)
            if staged:
                os.fsync(fd)
        finally:
            os.close(fd)
        return
    if kind in ('read-pending-cross', 'read-pending-cross-partial'):
        fd = os.open(path, os.O_RDWR | os.O_DIRECT)
        try:
            block_io(fd, BOUNDARY - BLOCK, DIRTY_BLOCK + bytes(BLOCK), write=True)
            print('ready', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
            tail = SPAN[BLOCK:2 * BLOCK] if kind.endswith('partial') else b''
            block_io(fd, BOUNDARY - BLOCK, DIRTY_BLOCK + bytes(BLOCK) + tail)
            print('done', flush=True)
            os.fsync(fd)
        finally:
            os.close(fd)
        return
    if kind.startswith('read-cross-leaf'):
        dirty = kind in ('read-cross-leaf-dirty', 'read-cross-leaf-two-edits')
        same_side = kind == 'read-cross-leaf-same-side'
        zero = same_side or kind in ('read-cross-leaf-zero', 'read-cross-leaf-two-edits')
        gap_edit = kind in ('read-cross-leaf-gap-edit', 'read-cross-leaf-wide-gap-edit')
        gap = bytes(BLOCK * {'read-cross-leaf-gap': 1, 'read-cross-leaf-gap-edit': 1,
                             'read-cross-leaf-wide-gap': 2, 'read-cross-leaf-wide-gap-edit': 2,
                             'read-cross-leaf-three-gap': 3}.get(kind, 0))
        fd = os.open(path, (os.O_RDWR if dirty or zero or gap_edit else os.O_RDONLY) | os.O_DIRECT)
        try:
            if dirty:
                block_io(fd, BOUNDARY, DIRTY_BLOCK, write=True)
            if zero:
                block_io(fd, BOUNDARY - BLOCK, bytes(BLOCK), write=True)
            if same_side:
                block_io(fd, BOUNDARY - 2 * BLOCK, DIRTY_BLOCK, write=True)
            if gap_edit:
                block_io(fd, BOUNDARY, DIRTY_BLOCK, write=True)
            print('ready', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
            suffix = DIRTY_BLOCK + SPAN[BLOCK:2 * BLOCK] if dirty else SPAN[:2 * BLOCK]
            prefix = PAIR_PREFIX[2 * BLOCK:3 * BLOCK] + bytes(BLOCK) if zero else PAIR_PREFIX[2 * BLOCK:]
            if same_side:
                prefix = PAIR_PREFIX[BLOCK:2 * BLOCK] + DIRTY_BLOCK + bytes(BLOCK)
            gap_bytes = DIRTY_BLOCK + gap[BLOCK:] if gap_edit else gap
            block_io(fd, branch_offset - len(prefix), prefix + gap_bytes + suffix)
            print('done', flush=True)
            if dirty or zero or gap_edit:
                os.fsync(fd)
        finally:
            os.close(fd)
        return
    if kind in ('read-pair', 'read-gap', 'read-wide-gap'):
        fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
        try:
            print('ready', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
            gap = bytes(BLOCK * {'read-pair': 0, 'read-gap': 1, 'read-wide-gap': 2}[kind])
            block_io(fd, 4 * BLOCK, PAIR_PREFIX[2 * BLOCK:] + gap + SPAN[:2 * BLOCK])
            print('done', flush=True)
        finally:
            os.close(fd)
        return
    if kind == 'read-volume' or kind in READ_EDITS:
        edits = READ_EDITS.get(kind, ())
        fd = os.open(path, os.O_RDWR | os.O_DIRECT)
        try:
            for edit_offset, data in edits:
                block_io(fd, edit_offset * BLOCK, data, write=True)
            print('ready', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
            end = 8 if kind == 'read-four-edits-volume' else 7
            if kind.startswith('read-pending-'):
                end = 6 if kind == 'read-pending-partial-volume' else 5
            expected = bytearray(SPAN[BLOCK:(end - 2) * BLOCK])
            for edit_offset, data in edits:
                if 3 <= edit_offset < end:
                    at = (edit_offset - 3) * BLOCK
                    expected[at:at + BLOCK] = data
            block_io(fd, 3 * BLOCK, expected)
            print('done', flush=True)
            if edits:
                os.fsync(fd)
        finally:
            os.close(fd)
        return
    if kind == 'cold':
        fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
        try:
            print('ready', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
            block_io(fd, len(COLD_PREFIX), COLD_DATA)
            # RELEASE may need the owner even when READ finishes without it.
            print('done', flush=True)
        finally:
            os.close(fd)
        return
    fd = os.open(path, os.O_RDWR | (os.O_DIRECT if kind != 'file' else 0))
    try:
        if kind == 'plan-dirty':
            block_io(fd, 2 * BLOCK, SPAN, write=True)
        elif kind in ('plan-cross', 'plan-cross-fresh'):
            block_io(fd, CROSS_START, SPAN, write=True)
            if kind == 'plan-cross':
                block_io(fd, BOUNDARY, PAIR_PREFIX, write=True)
        elif kind in PLAN_WIDE_WRITES and kind not in ('plan-wide-fresh', 'plan-wide-full-fresh'):
            block_io(fd, PLAN_WIDE_START, SPAN, write=True)
        elif kind in ('plan-discard', 'plan-zeroout'):
            # Replace a committed block and stage data over a hole.
            block_io(fd, 3 * BLOCK, PAYLOAD[:2 * BLOCK], write=True)
        elif kind.startswith(('plan-discard-', 'plan-zeroout-')) and kind.rsplit('-', 1)[-1] in ZERO_CROSSING:
            if not kind.endswith(('-committed', '-full')):
                start, _ = ZERO_CROSSING[kind.rsplit('-', 1)[-1]]
                block_io(fd, start, DIRTY_BLOCK, write=True)
        elif kind.startswith('flush-discard-'):
            count = discard_flush_count(kind)
            fcntl.ioctl(fd, BLKDISCARD, struct.pack('=QQ', DISCARD_FLUSH_START, count * BLOCK))
            payload = discard_flush_payload(kind)
            if payload:
                block_io(fd, DISCARD_FLUSH_START, payload, write=True)
            block_io(fd, 2 * BLOCK, discard_flush_image(kind))
        elif kind.startswith('flush-leaves-'):
            for offset, data in leaf_writes(int(kind.rsplit('-', 1)[1])):
                block_io(fd, offset, data, write=True)
        elif kind == 'flush-map-first':
            block_io(fd, 0, bytes(3 * BLOCK + len(BLOCK_PAYLOADS['volume'])))
            block_io(fd, 2 * BLOCK, BLOCK_PAYLOADS['volume'], write=True)
            block_io(fd, 0, bytes(2 * BLOCK) + BLOCK_PAYLOADS['volume'] + bytes(BLOCK))
        elif kind == 'flush-map-two':
            block_io(fd, RADIX_BOUNDARY - BLOCK, RADIX_PAIR, write=True)
            block_io(fd, RADIX_BOUNDARY - 2 * BLOCK, bytes(BLOCK) + RADIX_PAIR + bytes(BLOCK))
        elif kind in ('flush-map-two-rewrite', 'flush-map-three-rewrite', 'flush-map-three-rewrite-wide',
                      'flush-map-three-rewrite-disjoint'):
            boundary = RADIX_BOUNDARY if kind == 'flush-map-two-rewrite' else OUTER_RADIX_BOUNDARY
            block_io(fd, 0, PREFIX + bytes(BLOCK))
            block_io(fd, 2 * boundary, DIRTY_BLOCK + bytes(BLOCK))
            fcntl.ioctl(fd, BLKDISCARD, struct.pack('=QQ', 0, BLOCK))
            block_io(fd, boundary - BLOCK, RADIX_PAIR, write=True)
            if boundary == OUTER_RADIX_BOUNDARY:
                offsets = (DISJOINT_PREFIX_WRITES if kind.endswith('-disjoint') else
                           SHARED_PREFIX_WRITES if kind.endswith('-wide') else SHARED_PREFIX_WRITES[:1])
                for offset in offsets:
                    block_io(fd, offset, PREFIX, write=True)
            block_io(fd, 0, bytes(2 * BLOCK))
            block_io(fd, boundary - 2 * BLOCK, bytes(BLOCK) + RADIX_PAIR + bytes(BLOCK))
        elif kind.startswith(('flush-map-four-rewrite', 'flush-map-four-first')):
            boundary = DEEP_RADIX_BOUNDARY
            extra = RADIX_BOUNDARY if kind.endswith('-over-budget') else BOUNDARY
            empty = kind.startswith('flush-map-four-first')
            block_io(fd, 0, bytes(2 * BLOCK) if empty else PREFIX + bytes(BLOCK))
            block_io(fd, boundary - BLOCK, bytes(2 * BLOCK) if empty else DIRTY_BLOCK * 2)
            block_io(fd, 2 * boundary, bytes(2 * BLOCK) if empty else DIRTY_BLOCK + bytes(BLOCK))
            if empty:
                block_io(fd, 0, PREFIX, write=True)
            else:
                fcntl.ioctl(fd, BLKDISCARD, struct.pack('=QQ', 0, BLOCK))
            block_io(fd, boundary - BLOCK, RADIX_PAIR, write=True)
            block_io(fd, extra, PREFIX, write=True)
            block_io(fd, 0, PREFIX + bytes(BLOCK) if empty else bytes(2 * BLOCK))
            block_io(fd, boundary - 2 * BLOCK, bytes(BLOCK) + RADIX_PAIR + bytes(BLOCK))
        elif kind in ('flush-map-branch', 'flush-map-two-branches', 'flush-map-three-branches'):
            block_io(fd, 0, PREFIX + bytes(BLOCK))
            block_io(fd, BOUNDARY, SECOND_PAYLOAD[:BLOCK] + bytes(BLOCK))
            fcntl.ioctl(fd, BLKDISCARD, struct.pack('=QQ', 0, BLOCK))
            block_io(fd, 2 * BOUNDARY, PAYLOAD, write=True)
            if kind != 'flush-map-branch':
                block_io(fd, branch_offset + BLOCK, PREFIX, write=True)
            if kind == 'flush-map-three-branches':
                block_io(fd, third_offset + BLOCK, PREFIX, write=True)
        elif kind == 'flush-map-flat-rewrite':
            block_io(fd, 0, PREFIX + bytes(BLOCK))
            block_io(fd, BOUNDARY, SECOND_PAYLOAD[:BLOCK] + bytes(BLOCK))
            fcntl.ioctl(fd, BLKDISCARD, struct.pack('=QQ', 0, BLOCK))
            block_io(fd, 2 * BOUNDARY, PAYLOAD, write=True)
            block_io(fd, 0, bytes(2 * BLOCK))
            block_io(fd, 2 * BOUNDARY - BLOCK, bytes(BLOCK) + PAYLOAD + bytes(BLOCK))
        elif kind in ('cross', 'cross-large'):
            data = CROSS_PAYLOAD + DIRTY_BLOCK if kind == 'cross-large' else CROSS_PAYLOAD
            block_io(fd, CROSS_START, data, write=True)
        elif kind not in ('file', 'copy', *SCAN_WRITES, 'clean', 'clean-error',
                          'plan-fresh', 'plan-discard-fresh', 'plan-cross-clean', 'plan-wide-fresh', 'plan-wide-full-fresh',
                          *PLAN_WIDE_STARTS):
            block_io(fd, 2 * BLOCK, LARGE_PAYLOAD if kind == 'large' else BLOCK_PAYLOADS[kind], write=True)
        print('ready', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        if kind == 'file':
            assert os.write(fd, FILE) == len(FILE)
        elif kind in ('plan-dirty', 'plan-fresh'):
            block_io(fd, 2 * BLOCK, SCAN_PAYLOAD, write=True)
            print('written', flush=True)
            block_io(fd, BLOCK, bytes(BLOCK) + SCAN_PAYLOAD + bytes(BLOCK))
        elif kind.startswith('plan-cross'):
            block_io(fd, CROSS_START, PLAN_CROSS_PAYLOAD, write=True)
            print('written', flush=True)
            block_io(fd, CROSS_START - BLOCK, bytes(BLOCK) + PLAN_CROSS_PAYLOAD + bytes(BLOCK))
        elif kind in PLAN_WIDE_WRITES:
            data = PLAN_WIDE_WRITES[kind]
            start = PLAN_WIDE_STARTS.get(kind, PLAN_WIDE_START)
            block_io(fd, start, data, write=True)
            print('written', flush=True)
            if branch_offset == 1:
                assert sys.stdin.buffer.read(1) == b'g'
            left, right = ((PAIR_PREFIX[:BLOCK], PAIR_PREFIX[-BLOCK:])
                           if kind == 'plan-wide-full-fresh' else (bytes(BLOCK), bytes(BLOCK)))
            block_io(fd, start - BLOCK, left + data + right)
        elif kind.startswith(('plan-discard', 'plan-zeroout')):
            command = BLKZEROOUT if kind.startswith('plan-zeroout') else BLKDISCARD
            crossing = ZERO_CROSSING.get(kind.rsplit('-', 1)[-1])
            start, size = crossing or (2 * BLOCK, 3 * BLOCK)
            fcntl.ioctl(fd, command, struct.pack('=QQ', start, size))
            print('written', flush=True)
            if crossing:
                block_io(fd, start - BLOCK, PAIR_PREFIX[:BLOCK] + bytes(size) + PAIR_PREFIX[-BLOCK:])
            else:
                block_io(fd, BLOCK, bytes(5 * BLOCK) + DIRTY_BLOCK + bytes(BLOCK))
        elif kind == 'copy' or kind in SCAN_WRITES:
            data = PAYLOAD if kind == 'copy' else SCAN_WRITES[kind]
            block_io(fd, 2 * BLOCK, data, write=True)
            # Observe WRITE completion before readback or submitting FLUSH.
            print('written', flush=True)
            block_io(fd, BLOCK, bytes(BLOCK) + data + bytes(BLOCK))
        if kind == 'clean-error':
            try:
                os.fsync(fd)
            except OSError as error:
                assert error.errno == errno.EIO, error
            else:
                raise AssertionError('failed member barrier acknowledged')
            os.fsync(fd)
            print('member EIO propagated; clean retry succeeded', file=sys.stderr, flush=True)
        else:
            os.fsync(fd)
    finally:
        os.close(fd)
    print('done', flush=True)


def scenario(cli, work, mode, mirror=False, short_peer=False, read_map_level=0, read_split=False,
             outer_padding=False, single_padding=None, guarded_root_reads=None, pack_during_sync=False):
    assert os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert stat.S_ISCHR(Path('/dev/ublk-control').stat().st_mode)
    assert not list(Path('/sys/class/ublk-char').iterdir())
    destroy_error = mode == 'fuse-destroy-sync-error'
    integrity_limits = mode == 'pool-integrity-limits'
    remount = mode in ('fuse-root-remount', 'fuse-root-exit-on-unmount', 'fuse-child-remount')
    child_remount = mode == 'fuse-child-remount'
    exit_on_unmount = mode in ('fuse-root-exit-on-unmount', 'fuse-child-remount')
    fuse_abort = mode in ('fuse-abort-root', 'fuse-abort-child')
    mixed_read = mode.startswith('mixed-read-')
    cold = mode.startswith('cold-') or mixed_read
    clean_flush = mode.startswith('cold-clean-')
    clean_error = mode == 'cold-clean-error-overlap'
    fallback = mode == 'cold-fallback'
    block_read = mode.startswith('block-read-') or mixed_read
    node_hold = mode.split('-')[3] if mode.startswith('block-read-node-') else None
    split = BOUNDARY << (8 * read_map_level) if read_split else 0
    edit_pair_hold = mode.startswith('plan-wide-committed-leaf-')
    edit_leaf_hold = edit_pair_hold or mode.startswith('plan-committed-leaf-')
    payload_hold = mode.startswith('block-read-allocation-payload-')
    mapless_read = mode.startswith('block-read-mapless-')
    mapless_staged = mode.startswith('block-read-mapless-staged-')
    mapped_control = mode == 'block-read-mapless-mapped-serial'
    captured_read = mode.startswith('block-read-captured-')
    captured_partial = mode == 'block-read-captured-partial'
    pending_read = mode.startswith('block-read-pending-') or mapless_read or captured_read
    pending_cross = mode.startswith('block-read-pending-cross-')
    dirty_read = mode.startswith('block-read-dirty')
    zero_read = mode.startswith('block-read-zero')
    interior_read = mode.startswith('block-read-interior')
    trailing_zero = mode.startswith('block-read-trailing-zero')
    disjoint_read = mode.startswith('block-read-disjoint-')
    pair_read = mode.startswith('block-read-pair-')
    leaf_read = mode.startswith('block-read-leaves-')
    pair_receipt_hold = mirror and (pair_read or leaf_read)
    receipt_hold = pair_receipt_hold or mode.startswith('block-read-allocation-receipt-')
    if single_padding:
        span_at, padded_span_at, padded_span = one_padded_span(single_padding)
    leaf_gap = bytes(BLOCK * (3 if mode == 'block-read-leaves-three-gap'
                              else 2 if mode.startswith('block-read-leaves-wide-gap')
                              else int(mode.startswith('block-read-leaves-gap'))))
    leaf_gap_edit = mode.startswith(('block-read-leaves-gap-edit', 'block-read-leaves-wide-gap-edit'))
    leaf_two = mode.startswith('block-read-leaves-two-edits')
    leaf_same_side = mode == 'block-read-leaves-same-side'
    leaf_dirty = mode.startswith('block-read-leaves-dirty') or leaf_two
    leaf_zero = leaf_two or leaf_same_side or mode.startswith('block-read-leaves-zero')
    gap = bytes(BLOCK * (2 if mode == 'block-read-pair-wide-gap'
                         else int(mode.startswith('block-read-pair-gap'))))
    padded_offset = BOUNDARY - len(PAIR_PREFIX) - BLOCK if leaf_read else BLOCK
    padded_gap = len(leaf_gap if leaf_read else gap)
    cross = mode.startswith('cross-')
    flush_discard = mode.startswith('flush-discard-')
    flat_rewrite = mode.startswith('flush-map-flat-rewrite-')
    # Keep the existing dirty image and exact bottom-node hold, but vary
    # capacity independently so each run exercises the intended map depth.
    branch_map_floor = 0
    branch_actor = mode.rsplit('-', 1)[0]
    for label, floor in (('three-level', OUTER_RADIX_BOUNDARY),
                         ('four-level', DEEP_RADIX_BOUNDARY),
                         ('five-level', FIFTH_LEVEL_BOUNDARY),
                         ('six-level', SIXTH_LEVEL_BOUNDARY)):
        prefix = f'flush-map-{label}-'
        if mode.startswith(prefix):
            branch_map_floor = floor
            branch_actor = 'flush-map-' + branch_actor.removeprefix(prefix)
            break
    branch_offset = {
        'flush-map-outer-branches': OUTER_RADIX_BOUNDARY,
        'flush-map-deep-branches': DEEP_RADIX_BOUNDARY,
        'flush-map-top-branches': FIFTH_LEVEL_BOUNDARY,
        'flush-map-last-branches': SIXTH_LEVEL_BOUNDARY,
    }.get(branch_actor)
    if branch_offset is not None:
        branch_actor = 'flush-map-two-branches'
    else:
        branch_offset = RADIX_BOUNDARY
    third_offset = 0
    old_third_control = branch_actor == 'flush-map-three-branches'
    deep_third = branch_actor in ('flush-map-three-branches-eight', 'flush-map-three-branches-nine')
    if old_third_control:
        third_offset = 2 * RADIX_BOUNDARY
    if deep_third:
        nine_descendants = branch_actor.endswith('-nine')
        branch_offset = OUTER_RADIX_BOUNDARY if nine_descendants else RADIX_BOUNDARY
        third_offset = 2 * OUTER_RADIX_BOUNDARY if nine_descendants else OUTER_RADIX_BOUNDARY
        branch_actor = 'flush-map-three-branches'
    branch_hold = branch_actor in ('flush-map-branch', 'flush-map-two-branches', 'flush-map-three-branches')
    branch_split = branch_actor in ('flush-map-two-branches', 'flush-map-three-branches')
    short_map = mode == 'flush-map-six-level-last-branches-short'
    map_wait = branch_hold or edit_leaf_hold or mode.startswith('flush-map-flat-rewrite-read-')
    two_level_rewrite = mode.startswith('flush-map-two-rewrite-')
    three_level_rewrite = mode.startswith('flush-map-three-rewrite-')
    prefix_rewrite = mode.startswith('flush-map-three-rewrite-prefix-')
    four_level_map = mode.startswith('flush-map-four-') and not branch_hold
    rewrite_boundary = (DEEP_RADIX_BOUNDARY if four_level_map else
                        OUTER_RADIX_BOUNDARY if three_level_rewrite else RADIX_BOUNDARY)
    deep_extra = RADIX_BOUNDARY if mode.endswith('-over-budget') else BOUNDARY
    first_map = mode.startswith('flush-map-') and not (branch_hold or mode.endswith('-existing') or '-rewrite-' in mode)
    two_level_map = mode.startswith('flush-map-two-')
    fragmented = mode == 'leaves-eight-fragmented'
    # Together with PREFIX, the first leaf has 65 committed spans.
    fragment_start = 16 * BLOCK
    fragments = (b'S' * BLOCK + bytes(BLOCK)) * 64
    leaves = (9 if mode == 'leaves-nine-guarded'
              else 8 if mode.startswith('leaves-eight-')
              else 6 if mode == 'leaves-six-guarded'
              else 5 if mode == 'leaves-guarded' or mode.startswith('leaves-five-')
              else 4 if mode.startswith('leaves-') else 0)
    gated = not mode.endswith('plain')
    copy = mode.startswith('copy-')
    scan = mode.startswith('scan-')
    plan = mode.startswith('plan-')
    plan_empty = mode.startswith('plan-empty-')
    plan_committed = mode.startswith('plan-committed-')
    plan_cross = mode.startswith('plan-cross-')
    plan_wide = mode.startswith('plan-wide-')
    five_level_edit = mode.startswith('plan-wide-committed-leaf-five-level-')
    six_level_edit = mode.startswith('plan-wide-committed-leaf-six-level-')
    split_outer = mode.startswith(('plan-wide-committed-leaf-cross-outer-',
                                   'plan-wide-committed-leaf-five-level-shared-',
                                   'plan-wide-committed-leaf-six-level-over-budget-',
                                   'plan-wide-committed-leaf-six-level-outer-'))
    split_deep = mode.startswith(('plan-wide-committed-leaf-cross-deep-',
                                  'plan-wide-committed-leaf-five-level-over-budget-',
                                  'plan-wide-committed-leaf-six-level-deep-'))
    split_edit_branch = (split_deep or split_outer or six_level_edit
                         or mode.startswith('plan-wide-committed-leaf-cross-branch-'))
    split_top = six_level_edit and '-top-' in mode
    split_deepest = six_level_edit and '-deepest-' in mode
    full_write = mode.startswith('plan-wide-committed-full-')
    wide_kind = ('plan-wide-full-fresh' if full_write else
                 'plan-wide-deepest-fresh' if split_deepest else
                 'plan-wide-top-fresh' if split_top else
                 'plan-wide-deep-fresh' if split_deep else
                 'plan-wide-outer-fresh' if split_outer else
                 'plan-wide-branch-fresh' if split_edit_branch else
                 'plan-wide-fresh' if mode.startswith('plan-wide-committed-') else
                 mode if mode in PLAN_WIDE_WRITES else 'plan-wide')
    wide_start = PLAN_WIDE_STARTS.get(wide_kind, PLAN_WIDE_START)
    plan_zero = mode.startswith(('plan-discard-', 'plan-zeroout-'))
    zero_kind = mode.rsplit('-', 1)[0] if mode.endswith(('-serial', '-overlap', '-plain')) else mode
    zero_crossing = ZERO_CROSSING.get(zero_kind.rsplit('-', 1)[-1]) if plan_zero else None
    scan_kind = ('scan-oversized' if mode == 'scan-oversized' else
                 'scan-wide' if mode.startswith('scan-wide-') else 'scan')
    read_kind = ('read-pending-partial-volume' if mode == 'block-read-pending-partial'
                 else 'read-pending-volume' if pending_read
                 else 'read-dirty-volume' if dirty_read else 'read-zero-volume' if zero_read
                 else 'read-disjoint-volume' if disjoint_read else 'read-interior-volume' if interior_read
                 else 'read-trailing-zero-volume' if trailing_zero
                 else 'read-two-edits-volume' if mode.startswith('block-read-two-edits')
                 else 'read-three-edits-volume' if mode.startswith('block-read-three-edits')
                 else 'read-four-edits-volume' if mode == 'block-read-four-edits'
                 else 'read-volume')
    with tempfile.TemporaryDirectory(prefix='tidefs-volume-prep-', dir=work) as row:
        row = Path(row)
        pool = 'qavprep' + secrets.token_hex(4)
        env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
        env.pop('TIDEFS_QA_VOLUME_PREPARE', None)
        env.pop('LD_PRELOAD', None)
        mnt = row / 'mnt'
        mnt.mkdir()
        writer_path = mnt / 'file'
        file = mnt / 'child' / 'file' if cold else writer_path
        interposer = row / 'stall.so'
        image = row / 'member'
        images = [image, row / 'peer'] if mirror else [image]
        for path in images:
            with path.open('xb') as f:
                f.truncate(int(os.environ.get('QA_MEMBER_MIB', 256)) << 20)
        saturated = mode.startswith('full-')
        dual = saturated or mode.startswith('dual-') or mode == 'mixed-signal-drain'
        volumes = ('volume', 'sibling', 'third') if saturated else ('volume', 'sibling') if dual else ('volume',)
        suffixes = ('', '.second', '.third')[:len(volumes)]
        gates = {}
        for suffix in (*suffixes, '.sync') if mixed_read or pack_during_sync else suffixes:
            path = row / ('release' + suffix)
            os.mkfifo(path, 0o600)
            gates[suffix] = os.open(path, os.O_RDWR | os.O_NONBLOCK)
        owner = block = fuse = second = third = writer = None
        clients = {}
        disks = {}

        def ctl(*args):
            return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=20)

        def ok(*args):
            result = ctl(*args)
            assert result.returncode == 0, (args, result.stderr, result.stdout)

        def wait_until(predicate, processes):
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                assert all(p.poll() is None for p in processes), [p.poll() for p in processes]
                if predicate():
                    return
                time.sleep(.025)
            raise AssertionError('carrier deadline expired')

        def mount(phase, instrument=False, attach=True, read_only=False, drain_deadline=30):
            nonlocal owner
            path = row / (phase + '.owner.log')
            mounted_env = env
            if instrument and (cold or block_read or map_wait):
                mounted_env = dict(env, LD_PRELOAD=str(interposer), TIDEFS_TEST_STALL_MEMBER=member,
                                   TIDEFS_TEST_STALL_ARM=str(row / 'arm'),
                                   TIDEFS_TEST_STALL_READY=str(row / 'held'),
                                   TIDEFS_TEST_STALL_RELEASE=str(row / 'release'))
                if block_read and not pending_read:
                    mounted_env.update(TIDEFS_TEST_STALL_READ='1', TIDEFS_TEST_STALL_READ_MIN=str(len(SPAN)))
                if payload_hold:
                    # Scope the stall to the exact allocation, whichever
                    # replica is first. Keep other reads and syncs unheld.
                    mounted_env.update(TIDEFS_TEST_STALL_READ_MIN=str(1 << 30),
                                       TIDEFS_TEST_STALL_EXACT_READ_OFFSET=str(row / 'allocation-offset'))
                    if mirror:
                        mounted_env.update(TIDEFS_TEST_EXACT_READ_PEER=members[1],
                                           TIDEFS_TEST_EXACT_READ_PEER_OFFSET=str(row / 'peer-allocation-offset'))
                if map_wait or node_hold:
                    mounted_env.update(TIDEFS_TEST_STALL_MANIFEST='volume-leaf' if edit_leaf_hold else f'volume-{node_hold or "map"}',
                                       TIDEFS_TEST_STALL_MAP_OFFSET=str(row / 'map-offset'))
                if mirror:
                    mounted_env.update(TIDEFS_TEST_STALL_MAP_PEER=members[1],
                                       TIDEFS_TEST_STALL_MAP_PEER_OFFSET=str(row / 'peer-map-offset'))
                    if short_peer:
                        mounted_env['TIDEFS_TEST_SHORT_PEER_MAP'] = str(row / 'short-peer-map')
                    if guarded_root_reads is not None:
                        mounted_env.update(TIDEFS_TEST_GUARDED_MAP_READS=str(row / 'guarded-map-reads'),
                                           TIDEFS_TEST_GUARDED_MAP_OFFSET=str(row / 'guarded-map-offset'),
                                           TIDEFS_TEST_GUARDED_MAP_PEER_OFFSET=str(row / 'guarded-map-peer-offset'))
                if short_map:
                    mounted_env.update(TIDEFS_TEST_SHORT_MAP_MARKER=str(row / 'short-map'),
                                       TIDEFS_TEST_VOLUME_NODE_READS=str(row / 'map-reads'))
                if receipt_hold:
                    mounted_env.update(TIDEFS_TEST_STALL_MANIFEST='receipt',
                                       TIDEFS_TEST_STALL_RECEIPT_OFFSET=str(row / 'receipt-offset'))
                    if mirror:
                        mounted_env['TIDEFS_TEST_STALL_RECEIPT_MEMBER'] = members[1]
                if clean_error:
                    mounted_env['TIDEFS_TEST_STALL_FAIL_SYNC'] = '1'
                if mixed_read:
                    mounted_env.update(TIDEFS_TEST_SYNC_ARM=str(row / 'arm.sync'),
                                       TIDEFS_TEST_SYNC_READY=str(row / 'held.sync'),
                                       TIDEFS_TEST_SYNC_RELEASE=str(row / 'release.sync'))
            elif instrument and pack_during_sync:
                mounted_env = dict(env, TIDEFS_QA_VOLUME_PREPARE=row, LD_PRELOAD=str(interposer),
                                   TIDEFS_TEST_STALL_MEMBER=member,
                                   TIDEFS_TEST_SYNC_FOLLOWUP='1', TIDEFS_TEST_SYNC_ARM=str(row / 'arm.sync'),
                                   TIDEFS_TEST_SYNC_READY=str(row / 'held.sync'),
                                   TIDEFS_TEST_SYNC_RELEASE=str(row / 'release.sync'))
            elif instrument:
                mounted_env = dict(env, TIDEFS_QA_VOLUME_PREPARE=row)
            if destroy_error and phase == 'live':
                mounted_env = dict(env, LD_PRELOAD=str(interposer),
                                   TIDEFS_TEST_DESTROY_ARM=str(row / 'destroy-arm'),
                                   TIDEFS_TEST_DESTROY_MEMBER=member)
            with path.open('xb') as log:
                owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground',
                                  '--mountpoint', mnt, '--devices', *members,
                                  *(['--read-only'] if read_only else []),
                                  *(['--exit-on-unmount'] if exit_on_unmount else [])], stdin=sp.DEVNULL,
                                 env=mounted_env, stdout=log, stderr=sp.STDOUT)
            wait_until(lambda: os.path.ismount(mnt) and ctl('pool', 'status', pool).returncode == 0, [owner])
            disks.clear()
            clients.clear()
            if not attach:
                return
            for volume in volumes:
                previous = set(disks.values())
                with (row / f'{phase}.{volume}.client.log').open('xb') as log:
                    client = sp.Popen([cli, 'block', 'attach', pool + '/' + volume, '--queue-depth', '8',
                                       '--drain-deadline-secs', str(drain_deadline)],
                                      env=env, stdout=log, stderr=sp.STDOUT)
                clients[volume] = client

                def attached():
                    for raw in re.findall(r'^tidefs ublk carrier: serving (/dev/ublkb[0-9]+)$',
                                          path.read_text(), re.M):
                        disk = Path(raw)
                        if disk not in previous and disk.is_block_device():
                            disks[volume] = disk
                            return True
                    return False

                wait_until(attached, [owner, client])

        def export():
            for client in clients.values():
                client.terminate()
            for volume, client in clients.items():
                assert client.wait(timeout=15) in (0, -15)
                disk = disks[volume]
                control = Path('/sys/class/ublk-char') / disk.name.replace('ublkb', 'ublkc')
                wait_until(lambda: not disk.exists() and not control.exists(), [owner])
            deadline = time.monotonic() + 5
            while True:
                result = ctl('pool', 'export', pool)
                if result.returncode == 0:
                    break
                assert any(f"block attachment '{volume}' is busy" in result.stderr
                           for volume in disks), result.stderr
                assert time.monotonic() < deadline, result.stderr
                time.sleep(.025)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)

        def start(kind, path, *args):
            proc = sp.Popen([sys.executable, __file__, 'actor', kind, path, *args],
                            stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
            if not select([proc.stdout], [], [], 10)[0] or proc.stdout.readline() != b'ready\n':
                proc.kill()
                proc.wait(timeout=10)
                raise AssertionError(f'{kind} workload did not stage')
            return proc

        def go(proc):
            assert proc.stdin.write(b'g') == 1

        def done(proc):
            assert select([proc.stdout], [], [], 10)[0]
            assert proc.stdout.readline() == b'done\n'
            assert proc.wait(timeout=5) == 0

        members = []
        try:
            for path in images:
                members.append(sp.check_output(['losetup', '--find', '--show', path], text=True, timeout=10).strip())
            member = members[0]
            sp.run(['udevadm', 'settle', '--timeout=10'], check=True, timeout=12)
            redundancy = ['--redundancy', 'replicated=2'] if mirror else []
            for attempt in range(10):
                result = ctl('pool', 'create', '--no-mount', pool, '--devices', *members, *redundancy)
                if result.returncode == 0:
                    break
                assert attempt < 9 and 'is locked by another holder' in result.stderr, result
                time.sleep(.15)
            if cold or block_read or map_wait or pack_during_sync:
                sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
                        '-o', interposer, Path(__file__).parent.parent / 'local-read-progress/stall.c', '-ldl'],
                       check=True, timeout=30)
            elif destroy_error:
                sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
                        '-o', interposer, Path(__file__).with_name('fail-fuse-destroy.c'), '-ldl'],
                       check=True, timeout=30)
            if mode == 'named-ublk-drain-deadline':
                target = pool + '/volume'
                ok('volume', 'create', target, '--size', str(8 << 20), '--devices', member)
                mount('invalid', attach=False)
                # The old binary may serve with 301s. Use a graceful client
                # stop on that control before testing an overflowing value.
                with (row / 'invalid-attach.log').open('xb') as log:
                    client = sp.Popen([cli, 'block', 'attach', target, '--drain-deadline-secs', '301'],
                                      env=env, stdout=log, stderr=sp.STDOUT)
                try:
                    wait_until(lambda: client.poll() is not None or any(Path('/sys/class/ublk-char').iterdir()),
                               [owner])
                    assert client.poll() == 1, 'mounted attach admitted a 301-second drain deadline'
                    assert 'drain deadline must be 1..=300 seconds' in (row / 'invalid-attach.log').read_text()
                finally:
                    if client.poll() is None:
                        client.terminate()
                        client.wait(timeout=10)
                        wait_until(lambda: not any(Path('/sys/class/ublk-char').iterdir()), [owner])
                for seconds in ('0', str((1 << 64) - 1)):
                    result = ctl('block', 'attach', target, '--drain-deadline-secs', seconds)
                    assert result.returncode == 1 and 'drain deadline must be 1..=300 seconds' in result.stderr, result
                assert not list(Path('/sys/class/ublk-char').iterdir())
                export()
                before = hashlib.file_digest(image.open('rb'), 'sha256').digest()
                for seconds in ('0', '301', str((1 << 64) - 1)):
                    result = ctl('block', 'attach', target, '--devices', member, '--drain-deadline-secs', seconds)
                    assert result.returncode == 1 and 'drain deadline must be 1..=300 seconds' in result.stderr, result
                    assert not list(Path('/sys/class/ublk-char').iterdir())
                assert hashlib.file_digest(image.open('rb'), 'sha256').digest() == before
                backing = row / 'direct-image'
                daemon = cli.with_name('tidefs-block-volume-adapter-daemon')
                result = sp.run([daemon, 'ublk-serve', '--backing-file', backing, '--create',
                                 '--drain-deadline', str((1 << 64) - 1)],
                                text=True, capture_output=True, timeout=10)
                assert result.returncode != 0 and 'drain deadline must be 1..=300 seconds' in result.stderr, result
                assert not backing.exists() and not list(Path('/sys/class/ublk-char').iterdir())
                mount('seed', drain_deadline=1)
                fd = os.open(disks['volume'], os.O_RDWR | os.O_DIRECT)
                try:
                    block_io(fd, 0, PREFIX, write=True)
                    os.fsync(fd)
                finally:
                    os.close(fd)
                export()
                mount('reopen', drain_deadline=300)
                fd = os.open(disks['volume'], os.O_RDONLY | os.O_DIRECT)
                try:
                    block_io(fd, 0, PREFIX)
                finally:
                    os.close(fd)
                export()
                print('invalid ublk deadlines left no disk or backing changes; both bounds served and reopened exact bytes',
                      flush=True)
                return
            if mode == 'fuse-bind-export':
                alias = row / 'alias space'
                child = row / 'child'
                for path in (alias, child):
                    path.mkdir()
                dataset = pool + '/child'
                mount('live', attach=False)
                ok('filesystem', 'create', dataset, '--no-mount')
                ok('filesystem', 'mount', dataset, child)
                seed = bytes(range(256)) * 64
                for carrier in (mnt, child):
                    (carrier / 'directory').mkdir()
                    with (carrier / 'directory/file').open('xb', buffering=0) as f:
                        assert f.write(seed) == len(seed)
                        os.fsync(f.fileno())
                for carrier in (mnt, child):
                    sp.run(['mount', '--bind', carrier / 'directory', alias], check=True, timeout=10)
                    try:
                        try:
                            result = sp.run([cli, 'pool', 'export', pool], env=env,
                                            text=True, capture_output=True, timeout=4)
                        except sp.TimeoutExpired as error:
                            raise AssertionError('export waited for the FUSE bind mount') from error
                        assert result.returncode == 1, result
                        assert 'remove the alias' in result.stderr, result
                        assert owner.poll() is None
                        assert all(os.path.ismount(path) for path in (mnt, child, alias))
                        assert (alias / 'file').read_bytes() == seed
                        # Refusal did not close admission or detach either carrier.
                        status = ctl('pool', 'status', pool, '--json')
                        assert status.returncode == 0 and json.loads(status.stdout)['pid'] == owner.pid, status
                    finally:
                        sp.run(['umount', alias], check=True, timeout=10)
                export()
                mount('reopen', attach=False)
                ok('filesystem', 'mount', dataset, child)
                assert all((path / 'directory/file').read_bytes() == seed for path in (mnt, child))
                export()
                print('root and child aliases refused export without detach; clean retry recovered exact bytes', flush=True)
                return
            if mode == 'fuse-detached-drain':
                alias, child = row / 'foreign-alias', row / 'child'
                for path in (alias, child):
                    path.mkdir()
                dataset = pool + '/child'
                seed, successor = b'first\n', b'after timeout\n'
                for phase, target, request in (
                    ('root', mnt, ('pool', 'export', pool)),
                    ('child', child, ('filesystem', 'unmount', dataset)),
                ):
                    mount(phase, attach=False)
                    if target == child:
                        ok('filesystem', 'create', dataset, '--no-mount')
                        ok('filesystem', 'mount', dataset, child)
                    path = target / 'file'
                    with path.open('wb', buffering=0) as f:
                        assert f.write(seed) == len(seed)
                        os.fsync(f.fileno())
                    # Remove the inherited original in the nested namespace
                    # so only its bind mount keeps this carrier alive there.
                    with sp.Popen(['unshare', '--mount', '--propagation', 'private', 'bash', '-ec',
                                   'mount --bind "$1" "$2"; umount "$1"; cat "$2/file"; '
                                   'read -r; printf "%s\\n" "after timeout" | dd of="$2/file" conv=fsync status=none; '
                                   'cat "$2/file"; umount "$2"', 'bash', target, alias],
                                  stdin=sp.PIPE, stdout=sp.PIPE) as holder:
                        try:
                            assert select([holder.stdout], [], [], 10)[0] and holder.stdout.readline() == seed
                            assert not os.path.ismount(alias)
                            try:
                                result = sp.run([cli, *request], env=env, text=True, capture_output=True, timeout=4)
                            except sp.TimeoutExpired as error:
                                assert not os.path.ismount(target)
                                raise AssertionError('admin waited for the foreign FUSE alias') from error
                            assert result.returncode == 1 and 'carrier is still draining' in result.stderr, result
                            assert not os.path.ismount(target) and owner.poll() is None
                            status = ctl('pool', 'status', pool, '--json')
                            assert status.returncode == 0 and json.loads(status.stdout)['pid'] == owner.pid, status
                            # A new mount at the old path is not the detached carrier.
                            sp.run(['mount', '-t', 'tmpfs', 'none', target], check=True, timeout=10)
                            try:
                                (target / 'guard').write_bytes(seed)
                                retry = ctl(*request)
                                assert retry.returncode == 1 and (target / 'guard').read_bytes() == seed, retry
                            finally:
                                sp.run(['umount', target], check=True, timeout=10)
                            out, _ = holder.communicate(b'release\n', timeout=10)
                            assert holder.returncode == 0 and out == successor, (holder.returncode, out)
                        finally:
                            if holder.poll() is None:
                                holder.terminate()
                                try:
                                    holder.wait(timeout=5)
                                except sp.TimeoutExpired:
                                    holder.kill()
                                    holder.wait(timeout=5)
                    if target == child:
                        ok(*request)
                    export()
                    mount(phase + '-reopen', attach=False)
                    if target == child:
                        ok('filesystem', 'mount', dataset, child)
                    assert path.read_bytes() == successor
                    export()
                print('foreign root and child aliases kept serving; retry exported and reopened exact synced bytes',
                      flush=True)
                return
            if mode == 'mixed-signal-drain':
                alias = row / 'foreign-alias'
                alias.mkdir()
                for volume in volumes:
                    ok('volume', 'create', pool + '/' + volume, '--size', str(8 << 20), '--devices', member)
                mount('live')
                prop = 'perf.write-workers'
                ok('pool', 'set', pool, f'{prop}=2')
                manifests = [json.loads(p.read_text()) for p in Path('/run/tidefs/pools').glob('*/owner.json')]
                endpoint, = (m['socket_path'] for m in manifests if m['pool_name'] == pool)

                def owner_streams():
                    # Wait for accept, not just connect. Skip fd slots closed
                    # while procfs enumerates them.
                    fd_targets = set()
                    for entry in Path(f'/proc/{owner.pid}/fd').iterdir():
                        try:
                            fd_targets.add(os.readlink(entry))
                        except FileNotFoundError:
                            continue
                    streams = set()
                    for line in Path('/proc/net/unix').read_text().splitlines()[1:]:
                        fields = line.split(maxsplit=7)
                        if (len(fields) == 8 and fields[5] == '03' and fields[7] == endpoint
                                and f'socket:[{fields[6]}]' in fd_targets):
                            streams.add(fields[6])
                    return streams
                with file.open('xb', buffering=0) as f:
                    assert f.write(b'before\n') == 7
                    os.fsync(f.fileno())
                idle_disk, busy_disk = (disks[name] for name in volumes)
                idle_slot, busy_slot = (Path('/sys/class/ublk-char') / disk.name.replace('ublkb', 'ublkc')
                                        for disk in (idle_disk, busy_disk))
                fd = os.open(idle_disk, os.O_RDWR | os.O_DIRECT)
                try:
                    block_io(fd, 0, PREFIX, write=True)
                    os.fsync(fd)
                finally:
                    os.close(fd)
                with socket.socket(socket.AF_UNIX) as late, sp.Popen(['unshare', '--mount', '--propagation', 'private', 'bash', '-ec',
                               'mount --bind "$1" "$2"; umount "$1"; cat "$2/file"; '
                               'read -r; printf "after\\n" | dd of="$2/file" conv=fsync status=none; '
                               'cat "$2/file"; umount "$2"', 'bash', mnt, alias],
                              stdin=sp.PIPE, stdout=sp.PIPE) as holder:
                    try:
                        assert select([holder.stdout], [], [], 10)[0] and holder.stdout.readline() == b'before\n'
                        assert not os.path.ismount(alias)
                        fd = os.open(busy_disk, os.O_RDWR | os.O_DIRECT)
                        try:
                            before = owner_streams()
                            late.settimeout(3)
                            late.connect(endpoint)
                            wait_until(lambda: owner_streams() - before, [owner, holder])
                            owner.terminate()
                            wait_until(lambda: not os.path.ismount(mnt), [owner, holder])
                            # The idle worker's stop confirms the owner has left
                            # its accept loop while the other carriers are still held.
                            deadline = time.monotonic() + 6
                            while (idle_disk.exists() or idle_slot.exists()) and time.monotonic() < deadline:
                                assert owner.poll() is None and holder.poll() is None
                                time.sleep(.025)
                            assert not idle_disk.exists() and not idle_slot.exists()
                            assert busy_disk.is_block_device() and busy_slot.exists() and owner.poll() is None
                            # The request is sent only after the listener stopped.
                            request = dict(version=1, command='pool_set', pool=pool, output='human',
                                           args={'assignment': dict(type='string', value=f'{prop}=3')})
                            late.sendall(json.dumps(request).encode() + b'\n')
                            with late.makefile('rb') as reply_stream:
                                late_reply = json.loads(reply_stream.readline())
                            try:
                                status = sp.run([cli, 'pool', 'status', pool, '--json'], env=env,
                                                text=True, capture_output=True, timeout=3)
                            except sp.TimeoutExpired:
                                status = None
                            scan = ctl('pool', 'scan', '--devices', member)
                            assert scan.returncode == 0 and 'pool_state=ACTIVE' in scan.stdout, scan
                            block_io(fd, 0, SECOND_PAYLOAD[:BLOCK], write=True)
                            os.fsync(fd)
                        finally:
                            os.close(fd)
                        out, _ = holder.communicate(b'release\n', timeout=10)
                        assert holder.returncode == 0 and out == b'after\n', (holder.returncode, out)
                    finally:
                        if holder.poll() is None:
                            holder.kill()
                            holder.wait(timeout=5)
                assert owner.wait(timeout=15) == 0
                assert all(not path.exists() for path in (idle_disk, idle_slot, busy_disk, busy_slot))
                scan = ctl('pool', 'scan', '--devices', member)
                assert scan.returncode == 0 and 'pool_state=EXPORTED' in scan.stdout, scan
                assert status is not None, 'new pool status hung while the owner was draining'
                assert status.returncode == 1, status
                reply = json.loads(status.stdout)
                assert reply['ok'] is False and reply['owner_required'] is True, status
                mount('reopen')
                result = ctl('pool', 'get', pool, prop, '--json')
                assert result.returncode == 0, result
                value = json.loads(result.stdout)['value']
                assert file.read_bytes() == b'after\n'
                for volume, want in zip(volumes, (PREFIX, SECOND_PAYLOAD[:BLOCK])):
                    fd = os.open(disks[volume], os.O_RDONLY | os.O_DIRECT)
                    try:
                        block_io(fd, 0, want)
                    finally:
                        os.close(fd)
                export()
                assert (late_reply['exit_code'] == 1 and late_reply['body']['kind'] == 'error'
                        and 'shutting down' in late_reply['body']['value']['message'] and value == 2), (late_reply, value)
                print('new status and late property edit refused; retained carriers synced and clean reopen matched',
                      flush=True)
                return
            if mode == 'pool-read-only-reimport':
                seed = bytes(range(256)) * 64
                mount('live', attach=False)
                for roster in ((), ('--mountpoint', mnt, '--devices', member)):
                    result = ctl('pool', 'import', pool, '--read-only', '--json', *roster)
                    assert result.returncode == 1, ('read-only repeat did not refuse', result)
                    error = json.loads(result.stdout)
                    assert error['ok'] is False and 'writable owner' in error['error'], error
                    result = ctl('pool', 'import', pool, '--json', *roster)
                    assert result.returncode == 0, result
                    active = json.loads(result.stdout)
                    assert active['already_owned'] and active['pid'] == owner.pid, active
                    assert active['mountpoint'] == str(mnt), active
                with file.open('xb', buffering=0) as f:
                    assert f.write(seed) == len(seed)
                    os.fsync(f.fileno())
                export()
                mount('read-only', attach=False, read_only=True)
                for flags in ((), ('--read-only',), ('--read-only', '--mountpoint', mnt, '--devices', member)):
                    result = ctl('pool', 'import', pool, '--json', *flags)
                    assert result.returncode == 0, result
                    active = json.loads(result.stdout)
                    assert active['already_owned'] and active['pid'] == owner.pid, active
                    assert active['mountpoint'] == str(mnt), active
                assert file.read_bytes() == seed
                try:
                    with (mnt / 'write-refused').open('xb'):
                        pass
                except OSError as error:
                    assert error.errno == errno.EROFS, error
                else:
                    raise AssertionError('read-only FUSE mount accepted create')
                export()
                print('read-only import refused a writable owner; clean read-only reopen kept exact bytes', flush=True)
                return
            if remount:
                alternate = row / 'alternate'
                alternate.mkdir()
                first = row / 'first-child' if child_remount else mnt
                dataset = pool + '/child' if child_remount else pool
                mount('live', attach=False)
                if child_remount:
                    first.mkdir()
                    ok('filesystem', 'create', dataset, '--no-mount')
                    ok('filesystem', 'mount', dataset, first)
                def filesystem_paths():
                    result = ctl('filesystem', 'list', '--pool', pool, '--json')
                    assert result.returncode == 0, result
                    return {row['name']: row['mountpoint'] for row in json.loads(result.stdout)['items']}

                assert filesystem_paths()[dataset] == str(first)
                seed = bytes(range(256)) * 64
                with (first / 'file').open('xb', buffering=0) as f:
                    assert f.write(seed) == len(seed)
                    os.fsync(f.fileno())
                result = ctl('filesystem', 'mount', dataset, alternate)
                assert result.returncode == 1 and 'already' in result.stderr, result
                assert os.path.ismount(first) and not os.path.ismount(alternate)
                sp.run(['umount', first], check=True, timeout=10)
                if exit_on_unmount and not child_remount:
                    result = ctl('filesystem', 'mount', dataset, alternate)
                    assert result.returncode != 0 and not os.path.ismount(alternate), result
                    assert owner.wait(timeout=15) == 0
                    print('external root unmount honored automatic export', flush=True)
                    return

                if not child_remount:
                    def has_no_root():
                        result = ctl('pool', 'status', pool, '--json')
                        if result.returncode != 0:
                            return False
                        status = json.loads(result.stdout)
                        return status['pid'] == owner.pid and status['mountpoint'] is None

                    wait_until(has_no_root, [owner])
                listed = filesystem_paths()
                assert listed[dataset] is None, ('detached dataset listed as mounted', listed)
                if child_remount:
                    assert listed[pool] == str(mnt), listed
                # A different mount at the old location is never retired by remount.
                sp.run(['mount', '-t', 'tmpfs', 'none', first], check=True, timeout=10)
                try:
                    (first / 'guard').write_bytes(seed)
                    result = ctl('filesystem', 'mount', dataset, alternate)
                    assert result.returncode == 1 and 'already' in result.stderr, result
                    assert (first / 'guard').read_bytes() == seed and not os.path.ismount(alternate)
                    assert filesystem_paths()[dataset] is None
                finally:
                    sp.run(['umount', first], check=True, timeout=10)
                ok('filesystem', 'mount', dataset, alternate)
                try:
                    assert os.path.ismount(alternate) and (alternate / 'file').read_bytes() == seed
                    assert filesystem_paths()[dataset] == str(alternate)
                    status = ctl('pool', 'status', pool, '--json')
                    assert status.returncode == 0, status
                    state = json.loads(status.stdout)
                    assert state['pid'] == owner.pid, state
                    assert state['mountpoint'] == str(mnt if child_remount else alternate), state
                    export()
                finally:
                    if os.path.ismount(alternate):
                        sp.run(['umount', alternate], check=True, timeout=10)
                mount('reopen', attach=False)
                try:
                    if child_remount:
                        ok('filesystem', 'mount', dataset, first)
                    assert (first / 'file').read_bytes() == seed
                    export()
                finally:
                    if child_remount and os.path.ismount(first):
                        sp.run(['umount', first], check=True, timeout=10)
                carrier = 'named child' if child_remount else 'root'
                print(f'same-owner {carrier} remount kept exact bytes; clean export and fresh reopen passed', flush=True)
                return
            if integrity_limits:
                def check_limits(route, source):
                    for limits in (('--max-records', '0'), ('--max-bytes', '1'),
                                   ('--max-records', '1', '--max-bytes', '1')):
                        result = ctl('pool', 'integrity-check', pool, *route, *limits, '--json')
                        assert result.returncode == 2, (source, limits, result)
                        report = json.loads(result.stdout)
                        assert report['pass'] is False and 'omit both' in report['error'], report
                        assert 'verifier' not in report, report
                    result = ctl('pool', 'integrity-check', pool, *route, '--max-bytes', '1')
                    assert result.returncode == 2 and 'omit both' in result.stderr, result
                    result = ctl('pool', 'integrity-check', pool, *route, '--json')
                    assert result.returncode == 0, (source, result)
                    report = json.loads(result.stdout)
                    assert report['pass'] is True and report['state_source'] == source, report
                    print(f'{source}: limits refused; full authenticated check passed', flush=True)

                mount('live', attach=False)
                seed = bytes(range(256)) * 64
                with file.open('xb', buffering=0) as f:
                    assert f.write(seed) == len(seed)
                    os.fsync(f.fileno())
                check_limits((), 'live-owner')
                export()
                with image.open('rb') as f:
                    before = hashlib.file_digest(f, 'sha256').digest()
                check_limits(('--devices', member), 'offline-explicit-devices')
                with image.open('rb') as f:
                    assert hashlib.file_digest(f, 'sha256').digest() == before
                mount('reopen', attach=False)
                assert file.read_bytes() == seed
                export()
                print('offline inspection left the member unchanged; mounted reopen exact', flush=True)
                return
            for volume in volumes:
                deep_edit = mode.startswith(('plan-committed-leaf-deep-', 'plan-wide-committed-leaf-deep-'))
                size = RADIX_BOUNDARY + 2 * BLOCK if two_level_map or deep_edit else (12 if leaves > 8 else 8) << 20
                if split:
                    size = split + len(SPAN) + 2 * BLOCK
                elif read_map_level:
                    size = (BOUNDARY << (8 * read_map_level)) + BLOCK
                if mode == 'plan-committed-leaf-three-level-serial':
                    size = OUTER_RADIX_BOUNDARY + 2 * BLOCK
                if mode == 'plan-committed-leaf-four-level-serial':
                    size = DEEP_RADIX_BOUNDARY + 2 * BLOCK
                if mode == 'plan-committed-leaf-five-level-serial':
                    size = FIFTH_LEVEL_BOUNDARY + 2 * BLOCK
                if split_edit_branch:
                    size = (SIXTH_LEVEL_BOUNDARY + BOUNDARY if six_level_edit
                            else FIFTH_LEVEL_BOUNDARY + BOUNDARY if five_level_edit
                            else wide_start + 32 * BLOCK + BOUNDARY)
                if branch_hold:
                    size = max(branch_map_floor, branch_offset, third_offset) + 3 * BLOCK
                if two_level_rewrite or three_level_rewrite or four_level_map:
                    parents = 256 if mode.endswith('-deeper') else 4 if prefix_rewrite else 2
                    size = parents * rewrite_boundary + 2 * BLOCK
                ok('volume', 'create', pool + '/' + volume, '--size',
                   str(size), '--devices', *members)
            if cold:
                mount('seed', attach=False)
                ok('dataset', 'create', 'filesystem', pool + '/child')
                assert os.path.ismount(file.parent)
                with file.open('xb', buffering=0) as f:
                    assert f.write(COLD_PREFIX + COLD_DATA) == len(COLD_PREFIX) + len(COLD_DATA)
                    os.fsync(f.fileno())
                export()
            if destroy_error:
                mount('live', attach=False)
                seed = bytes(range(256)) * 64
                with file.open('xb', buffering=0) as f:
                    assert f.write(seed) == len(seed)
                    os.fsync(f.fileno())
                arm = row / 'destroy-arm'
                arm.touch()
                result = ctl('pool', 'export', pool)
                assert result.returncode == 1 and owner.wait(timeout=15) == 1, result
                log = (row / 'live.owner.log').read_text()
                assert not arm.exists() and log.count('QA: FUSE destroy member sync returned EIO') == 1, log
                original = 'FUSE filesystem teardown: Input/output error (os error 5)'
                status = ctl('pool', 'status', pool, '--devices', member, '--json')
                report = json.loads(status.stdout or status.stderr)
                assert status.returncode != 0 and report['state'] == 'ACTIVE' and report['owner_required'], status
                assert original in result.stderr and original in log, result
                assert not os.path.ismount(mnt)
                mount('recovered', attach=False)
                assert file.read_bytes() == seed
                export()
                print('FUSE destroy EIO reached the export caller; ACTIVE retained; exact reopen and clean export',
                      flush=True)
                return
            if fuse_abort:
                child = mode == 'fuse-abort-child'
                mount('live')
                if child:
                    ok('dataset', 'create', 'filesystem', pool + '/child')
                target = mnt / 'child' if child else mnt
                assert os.path.ismount(target)
                seed = bytes(range(256)) * 64
                with (target / 'acknowledged').open('xb', buffering=0) as f:
                    assert f.write(seed) == len(seed)
                    os.fsync(f.fileno())
                disk = disks['volume']
                control = Path('/sys/class/ublk-char') / disk.name.replace('ublkb', 'ublkc')
                with os.fdopen(os.open(disk, os.O_RDWR | os.O_DIRECT), 'wb', buffering=0) as handle:
                    block_io(handle.fileno(), BLOCK, PREFIX, write=True)
                    os.fsync(handle.fileno())
                dev, fs_type = sp.check_output(['findmnt', '-nr', '-o', 'MAJ:MIN,FSTYPE',
                                                '--mountpoint', target], text=True, timeout=10).split()
                major, minor = dev.split(':')
                assert fs_type.startswith('fuse') and major == '0' and minor.isdecimal()
                connections = Path('/sys/fs/fuse/connections')
                (connections / minor / 'abort').write_text('1')
                if child:
                    wait_until(lambda: 'Software caused connection abort' in (row / 'live.owner.log').read_text(),
                               [owner])
                    for client in clients.values():
                        client.terminate()
                        assert client.wait(timeout=15) in (0, -15)
                    wait_until(lambda: not disk.exists() and not control.exists(), [owner])
                    result = ctl('pool', 'export', pool)
                    assert result.returncode == 1 and 'FUSE carrier:' in result.stderr, result
                assert owner.wait(timeout=15) == 1
                for client in clients.values():
                    client.wait(timeout=15)
                log = (row / 'live.owner.log').read_text()
                assert 'FUSE carrier:' in log and 'Pool label export withheld' in log, log
                assert 'tidefsctl: pool exported:' not in log, log
                assert not os.path.ismount(mnt) and not (connections / minor).exists()
                assert not disk.exists() and not control.exists()
                status = ctl('pool', 'status', pool, '--devices', member, '--json')
                report = json.loads(status.stdout or status.stderr)
                assert status.returncode != 0 and report['state'] == 'ACTIVE' and report['owner_required'], status
                print(f'{mode}: connection failure reported; carriers retired; Pool still ACTIVE', flush=True)
                mount('recovered')
                assert (target / 'acknowledged').read_bytes() == seed
                fd = os.open(disks['volume'], os.O_RDONLY | os.O_DIRECT)
                try:
                    block_io(fd, 0, bytes(BLOCK) + PREFIX + bytes(BLOCK))
                finally:
                    os.close(fd)
                export()
                print(f'{mode}: acknowledged file and block bytes exact after reopen; clean export', flush=True)
                return
            if mode == 'nomination-pressure':
                chunk_size = int(os.environ.get('QA_CHUNK_SIZE', 131072))
                rounds = int(os.environ.get('QA_ROUNDS', 128))
                import hashlib
                def data(seed, n):
                    return hashlib.shake_256(str(seed).encode()).digest(n)

                mount('pressure')
                guard = mnt / 'guard'
                guard_data = data(-2, 65536)
                with guard.open('xb', buffering=0) as f:
                    assert f.write(guard_data) == len(guard_data)
                    os.fsync(f.fileno())
                committed = data(-1, chunk_size)
                with writer_path.open('xb', buffering=0) as f:
                    assert f.write(committed) == len(committed)
                    os.fsync(f.fileno())
                dirfd = os.open(mnt, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(dirfd)
                finally:
                    os.close(dirfd)
                begin = time.monotonic()
                expected = {}
                stats = []
                failure = None
                for idx in range(rounds):
                    fs_bytes = data(idx, chunk_size)
                    vol_bytes = data(idx + rounds, BLOCK)
                    start = time.monotonic()
                    with writer_path.open('r+b', buffering=0) as f:
                        assert f.write(fs_bytes) == len(fs_bytes)
                        os.fsync(f.fileno())
                    committed = fs_bytes
                    after_file = time.monotonic()
                    offset = (idx % 16) * BLOCK
                    fd = os.open(disks['volume'], os.O_RDWR | os.O_DIRECT)
                    try:
                        block_io(fd, offset, vol_bytes, write=True)
                        after_write = time.monotonic()
                        os.fsync(fd)
                        after_sync = time.monotonic()
                        expected[offset] = vol_bytes
                    except OSError as e:
                        failure = (idx, offset, e.errno, str(e))
                        print('WRITE_REFUSED', failure, flush=True)
                        break
                    finally:
                        os.close(fd)
                    assert guard.read_bytes() == guard_data
                    stats.append(tuple(round((b-a)*1000,3) for a,b in
                                 [(start,after_file),(after_file,after_write),(after_write,after_sync)]))
                duration = time.monotonic()-begin
                report = (row / 'pressure.owner.log').read_text()
                for line in report.splitlines():
                    if 'QA nomination' in line:
                        print(line)
                print('PRESSURE',json.dumps(dict(rounds=len(stats), elapsed=duration, sizes=chunk_size,
                    timings=stats, refusal=failure)), flush=True)
                export_started = time.monotonic()
                export()
                print('EXPORT', round(time.monotonic()-export_started,3), flush=True)
                mount('recovered', read_only=True)
                assert writer_path.read_bytes() == committed and guard.read_bytes() == guard_data
                fd = os.open(disks['volume'], os.O_RDONLY | os.O_DIRECT)
                try:
                    if failure:
                        # Failure after pwrite but before fsync need not leave its old sector.
                        expected.pop(failure[1], None)
                    for offset, payload in expected.items():
                        block_io(fd, offset, payload)
                    block_io(fd, 16 * BLOCK, bytes(BLOCK))
                finally:
                    os.close(fd)
                export()
                print('PRESSURE EXACT', flush=True)
                return
            mount('live', instrument=gated)
            if not cold or mixed_read:
                with writer_path.open('xb', buffering=0) as f:
                    assert f.write(b'old') == 3
                    os.fsync(f.fileno())
            for disk in disks.values():
                fd = os.open(disk, os.O_RDWR | os.O_DIRECT)
                try:
                    if mapless_read:
                        if mapped_control:
                            block_io(fd, 0, PREFIX, write=True)
                            os.fsync(fd)
                        continue
                    if captured_read:
                        block_io(fd, BOUNDARY - BLOCK, SPAN[:BLOCK], write=True)
                        block_io(fd, BOUNDARY + BLOCK, SPAN[BLOCK:2 * BLOCK], write=True)
                        if captured_partial:
                            block_io(fd, BOUNDARY, SPAN[:BLOCK], write=True)
                        os.fsync(fd)
                        continue
                    if not first_map and not plan_empty:
                        block_io(fd, 0, PREFIX, write=True)
                    if flat_rewrite or branch_hold:
                        block_io(fd, BOUNDARY, SECOND_PAYLOAD[:BLOCK], write=True)
                    if branch_hold:
                        block_io(fd, branch_offset, DIRTY_BLOCK, write=True)
                    if deep_third:
                        # Give the middle bottom node two entries so the
                        # last bottom node is the unique one-entry frame.
                        block_io(fd, branch_offset + BOUNDARY, SECOND_PAYLOAD[:BLOCK], write=True)
                        block_io(fd, third_offset, DIRTY_BLOCK, write=True)
                    if two_level_rewrite or three_level_rewrite or (four_level_map and not first_map):
                        block_io(fd, 2 * rewrite_boundary, DIRTY_BLOCK, write=True)
                    if four_level_map and not first_map:
                        block_io(fd, rewrite_boundary - BLOCK, DIRTY_BLOCK * 2, write=True)
                    if flush_discard:
                        block_io(fd, 2 * BLOCK, DISCARD_FLUSH_SEED, write=True)
                    if fragmented:
                        block_io(fd, fragment_start, fragments, write=True)
                    if plan_wide:
                        if split_edit_branch:
                            # Leave only the right leaf with one span at offset zero.
                            block_io(fd, 2 * BLOCK, PREFIX, write=True)
                        block_io(fd, wide_start, DIRTY_BLOCK, write=True)
                        block_io(fd, wide_start + 32 * BLOCK, DIRTY_BLOCK, write=True)
                        if full_write:
                            block_io(fd, wide_start - BLOCK, PAIR_PREFIX[:BLOCK], write=True)
                            block_io(fd, wide_start + len(PLAN_WIDE_WRITES[wide_kind]), PAIR_PREFIX[-BLOCK:], write=True)
                    elif zero_crossing:
                        offset, size = zero_crossing
                        block_io(fd, offset - BLOCK, PAIR_PREFIX[:2 * BLOCK], write=True)
                        block_io(fd, offset + size - BLOCK, PAIR_PREFIX[2 * BLOCK:], write=True)
                    elif plan_zero:
                        block_io(fd, 2 * BLOCK, PAIR_PREFIX[:2 * BLOCK], write=True)
                        block_io(fd, 6 * BLOCK, DIRTY_BLOCK, write=True)
                    if pair_read:
                        block_io(fd, 2 * BLOCK, PAIR_PREFIX, write=True)
                        os.fsync(fd)
                        block_io(fd, 6 * BLOCK + len(gap), SPAN, write=True)
                    elif split:
                        block_io(fd, split - len(PAIR_PREFIX), PAIR_PREFIX, write=True)
                        os.fsync(fd)
                        block_io(fd, split, SPAN, write=True)
                    elif leaf_read or pending_cross:
                        block_io(fd, BOUNDARY - len(PAIR_PREFIX), PAIR_PREFIX, write=True)
                        block_io(fd, BOUNDARY + len(leaf_gap), SPAN, write=True)
                    elif block_read:
                        block_io(fd, span_at if single_padding else 2 * BLOCK, SPAN, write=True)
                    if scan or plan_committed:
                        # The scan turns this committed block and its adjacent hole into zeros.
                        block_io(fd, 2 * BLOCK, PREFIX, write=True)
                    os.fsync(fd)
                finally:
                    os.close(fd)
            if map_wait or node_hold:
                # The left child has two entries. In the split rows, hold
                # the right child, which has one entry and is read second.
                # Target the frame payload, not a time delay or any member read.
                with image.open('rb') as member_file, mmap.mmap(member_file.fileno(), 0, access=mmap.ACCESS_READ) as media:
                    # The wide row seeds two spans on the left and one starting at zero on the right.
                    prefix = (b'TFSVSP01\x01\0\0\0\x08\0\0\0\x08\0' if split else
                              b'TFSVSP01\x01\0\0\0' if edit_pair_hold else
                              b'TFSVSP01' if node_hold == 'leaf' or edit_leaf_hold else
                              b'TFSVMAP1\x01\0\0' + bytes([1 if node_hold or branch_split else 2, 0, 0]))
                    at = media.find(prefix)
                    assert at >= 96 and media[at - 96:at - 88] == b'VLOSREC1'
                    assert media.find(prefix, at + 1) == -1
                (row / 'map-offset').write_text(str(at))
                if mirror:
                    with images[1].open('rb') as peer_file, mmap.mmap(peer_file.fileno(), 0, access=mmap.ACCESS_READ) as media:
                        peer_at = media.find(prefix)
                        assert peer_at >= 96 and media[peer_at - 96:peer_at - 88] == b'VLOSREC1'
                        assert media.find(prefix, peer_at + 1) == -1
                    (row / 'peer-map-offset').write_text(str(peer_at))
            if guarded_root_reads is not None:
                level = 4 if five_level_edit else 0
                entries = 1 if five_level_edit else 2
                root = b'TFSVMAP1\x01\0' + bytes([level, entries, 0])
                for name, path in zip(('guarded-map-offset', 'guarded-map-peer-offset'), images, strict=True):
                    with path.open('rb') as backing, mmap.mmap(backing.fileno(), 0, access=mmap.ACCESS_READ) as media:
                        root_at = media.find(root)
                        assert root_at >= 96 and media[root_at - 96:root_at - 88] == b'VLOSREC1'
                        assert media.find(root, root_at + 1) == -1
                    (row / name).write_text(str(root_at))
            if payload_hold:
                allocations = [allocation_positions(path)[0] for path in images]
                for name, allocation_at in zip(('allocation-offset', 'peer-allocation-offset'), allocations):
                    (row / name).write_text(str(allocation_at))
            if receipt_hold:
                # The offset-zero prefix is packed with SPAN only when
                # both were seeded in the first leaf of this flush.
                body = SPAN if pair_receipt_hold or single_padding == 'left' else PREFIX + SPAN
                allocation, receipt = allocation_positions(images[1] if mirror else image, body)
                (row / 'receipt-offset').write_text(str(receipt))
            if saturated:
                third = start('third', disks['third'])
            if dual:
                second = start('sibling', disks['sibling'])
            if single_padding:
                block = start(f'read-padded-span-{single_padding}', disks['volume'])
            elif outer_padding:
                block = start('read-padded-pair', disks['volume'], str(padded_offset), str(padded_gap))
            elif pair_read:
                kind = 'read-wide-gap' if len(gap) > BLOCK else 'read-gap' if gap else 'read-pair'
                block = start(kind, disks['volume'])
            elif split:
                block = start('read-cross-leaf', disks['volume'], str(split))
            elif leaf_read:
                kind = {BLOCK: 'read-cross-leaf-gap', 2 * BLOCK: 'read-cross-leaf-wide-gap',
                        3 * BLOCK: 'read-cross-leaf-three-gap'}.get(
                    len(leaf_gap), 'read-cross-leaf-dirty' if leaf_dirty else 'read-cross-leaf')
                if leaf_zero:
                    kind = 'read-cross-leaf-two-edits' if leaf_dirty else 'read-cross-leaf-zero'
                if leaf_same_side:
                    kind = 'read-cross-leaf-same-side'
                if leaf_gap_edit:
                    kind += '-edit'
                block = start(kind, disks['volume'], str(BOUNDARY))
            elif mapless_read:
                block = start('read-mapless-staged' if mapless_staged else 'read-mapless', disks['volume'])
            elif captured_read:
                block = start('read-captured-partial' if captured_partial else 'read-captured', disks['volume'])
            elif pending_cross:
                kind = 'read-pending-cross-partial' if mode.endswith('partial') else 'read-pending-cross'
                block = start(kind, disks['volume'])
            elif block_read:
                block = start(read_kind, disks['volume'])
            elif cross:
                block = start('cross-large' if mode == 'cross-guarded' else 'cross', disks['volume'])
            elif flush_discard:
                block = start(mode, disks['volume'])
            elif four_level_map:
                kind = 'flush-map-four-first' if first_map else 'flush-map-four-rewrite'
                if mode.endswith('-over-budget'):
                    kind += '-over-budget'
                block = start(kind, disks['volume'])
            elif three_level_rewrite:
                kind = ('flush-map-three-rewrite-disjoint' if mode.endswith('-over-budget') else
                        'flush-map-three-rewrite-wide' if prefix_rewrite or mode.endswith('-wide') else
                        'flush-map-three-rewrite')
                block = start(kind, disks['volume'])
            elif two_level_rewrite:
                block = start('flush-map-two-rewrite', disks['volume'])
            elif two_level_map:
                block = start('flush-map-two', disks['volume'])
            elif branch_hold:
                block = start(branch_actor, disks['volume'], str(branch_offset), str(third_offset))
            elif flat_rewrite:
                block = start('flush-map-flat-rewrite', disks['volume'])
            elif first_map:
                block = start('flush-map-first', disks['volume'])
            elif leaves:
                block = start(f'flush-leaves-{leaves}', disks['volume'])
            elif copy:
                block = start('copy', disks['volume'])
            elif plan:
                if plan_zero:
                    zeroout = mode.startswith('plan-zeroout-')
                    attr = 'write_zeroes_max_bytes' if zeroout else 'discard_max_bytes'
                    queue = Path('/sys/block') / disks['volume'].name / 'queue'
                    assert int((queue / attr).read_text()) >= (zero_crossing[1] if zero_crossing else 3 * BLOCK)
                    kind = zero_kind
                elif plan_wide:
                    maximum = Path('/sys/block') / disks['volume'].name / 'queue/max_sectors_kb'
                    assert int(maximum.read_text()) * 1024 >= len(PLAN_WIDE_WRITES[wide_kind])
                    kind = wide_kind
                elif plan_cross:
                    if mode.startswith('plan-cross-fresh'):
                        kind = 'plan-cross-fresh'
                    elif mode == 'plan-cross-clean':
                        kind = mode
                    else:
                        kind = 'plan-cross'
                else:
                    fresh = mode == 'plan-fresh' or plan_empty or plan_committed
                    kind = 'plan-fresh' if fresh else 'plan-dirty'
                block = start(kind, disks['volume'], *(['1'] if guarded_root_reads is not None else []))
            elif scan:
                maximum = Path('/sys/block') / disks['volume'].name / 'queue/max_sectors_kb'
                assert int(maximum.read_text()) * 1024 >= len(SCAN_WRITES[scan_kind])
                block = start(scan_kind, disks['volume'])
            elif clean_flush:
                block = start('clean-error' if clean_error else 'clean', disks['volume'])
            else:
                block = start('large' if fallback else 'volume', disks['volume'])
            fuse = start('cold' if cold else 'file', file)
            if mixed_read:
                writer = start('file', writer_path)
            if pack_during_sync:
                (row / 'arm.sync').touch(exist_ok=False)
                go(fuse)
                wait_until((row / 'held.sync').exists, [fuse, owner])
                (row / 'arm').touch(exist_ok=False)
                go(block)
                deadline = time.monotonic() + 1.5
                overlap = False
                while time.monotonic() < deadline:
                    assert not select([fuse.stdout, block.stdout], [], [], .025)[0], 'reply during member hold'
                    if (row / 'held').exists():
                        overlap = True
                        break
                assert overlap == mode.endswith('overlap'), 'wrong packing order'
                print('mounted packing ' + ('overlapped the held member sync' if overlap else 'waited'), flush=True)
                if overlap:
                    assert os.write(gates[''], b'g') == 1
                    assert not select([fuse.stdout, block.stdout], [], [], .25)[0], 'early reply after pack release'
                assert os.write(gates['.sync'], b'g') == 1
                if not overlap:
                    wait_until((row / 'held').exists, [block, owner])
                    assert os.write(gates[''], b'g') == 1
            elif short_map:
                (row / 'arm').touch(exist_ok=False)
                go(block)
                go(fuse)
            elif gated and pending_read:
                (row / 'arm').touch(exist_ok=False)
                go(fuse)
                wait_until((row / 'held').exists, [fuse, owner])
                go(block)
                overlap = bool(select([block.stdout], [], [], 1.5)[0])
                if overlap:
                    assert block.stdout.readline() == b'done\n'
                assert not select([fuse.stdout], [], [], 0)[0], 'FUSE replied before barrier release'
                print('pending block read ' + ('overlapped the FUSE hold' if overlap else 'waited'), flush=True)
                assert os.write(gates[''], b'g') == 1
            elif gated:
                (row / 'arm').touch(exist_ok=False)
                go(block)
                wait_until((row / 'held').exists, [block, owner])
                if plan_wide and not edit_pair_hold:
                    assert (row / 'write-range').read_text() == (
                        f'{PLAN_WIDE_START // BLOCK} {len(PLAN_WIDE_WRITES[wide_kind])}'
                    )
                if scan and scan_kind != 'scan':
                    assert (row / 'write-range').read_text() == f'2 {len(SCAN_WRITES[scan_kind])}'
                if plan_zero:
                    marker = row / 'zero-callback'
                    if zero_crossing:
                        offset, size = zero_crossing
                        assert marker.exists() and marker.read_text() == f'{offset // BLOCK} {size // BLOCK}', (
                            'expected one cross-leaf zero/discard callback', marker.read_text() if marker.exists() else None,
                        )
                    else:
                        assert marker.exists(), 'request fell back to an ordinary write'
                if mixed_read:
                    (row / 'arm.sync').touch(exist_ok=False)
                    go(writer)
                    wait_until((row / 'held.sync').exists, [writer, block, owner])
                if dual:
                    (row / 'arm.second').touch(exist_ok=False)
                    go(second)
                    wait_until((row / 'held.second').exists, [block, second, owner])
                if saturated:
                    (row / 'arm.third').touch(exist_ok=False)
                    go(third)
                    marker = 'queued.third' if mode == 'full-overlap' else 'held.third'
                    wait_until((row / marker).exists, [third, owner])
                    if mode == 'full-overlap':
                        assert not (row / 'held.third').exists(), 'third hash bypassed the full credits'
                go(fuse)
                overlap = bool(select([fuse.stdout], [], [], 1.5)[0])
                held = [p for p in (block, second, third, writer) if p is not None]
                assert not select([p.stdout for p in held], [], [], 0)[0], 'held block request replied before release'
                operation = 'cold FUSE read' if cold else 'FUSE sync'
                print(f'{operation} ' + ('overlapped the block hold' if overlap else 'waited'), flush=True)
                if mode == 'full-serial':
                    assert os.write(gates['.third'], b'g') == 1
                    done(third)
                if dual:
                    assert os.write(gates['.second'], b'g') == 1
                    done(second)
                    done(fuse)
                    if mode == 'full-overlap':
                        wait_until((row / 'held.third').exists, [third, owner])
                        assert os.write(gates['.third'], b'g') == 1
                        done(third)
                        print('queued volume synced after one credit was released', flush=True)
                    assert not select([block.stdout], [], [], 0)[0], 'the earlier block fsync replied before release'
                    print('later volume published before the earlier volume', flush=True)
                if mixed_read:
                    assert os.write(gates['.sync'], b'g') == 1
                    done(writer)
                assert os.write(gates[''], b'e' if clean_error else b'g') == 1
            else:
                go(block)
                go(fuse)
            if copy or scan or plan:
                assert select([block.stdout], [], [], 10)[0]
                assert block.stdout.readline() == b'written\n'
                if guarded_root_reads is not None:
                    assert (row / 'short-peer-map').is_file(), 'did not shorten the exact peer leaf'
                    trace = row / 'guarded-map-reads'
                    reads = len(trace.read_bytes()) if trace.exists() else 0
                    print(f'{reads} guarded root reads before write completion', flush=True)
                    assert reads == guarded_root_reads, (reads, guarded_root_reads)
                    go(block)
            if pending_read and gated and overlap:
                assert block.wait(timeout=15) == 0
            else:
                done(block)
            if not dual:
                done(fuse)
            if short_map:
                assert (row / 'short-map').exists(), 'short read was not injected'
                assert len((row / 'map-reads').read_bytes()) >= 2, 'guarded path did not reread the map'
                print('short pinned map read fell back to the guarded map', flush=True)
            if short_peer:
                assert (row / 'short-peer-map').is_file(), 'did not shorten the exact peer map read'
                print('short peer node read fell back to the guarded mirror', flush=True)
            if node_hold:
                offsets = [at, peer_at] if mirror else [at]
                check_volume_node(members, disks['volume'], offsets, node_hold, split)
            if payload_hold:
                check_volume_node(members, disks['volume'], allocations, 'payload', 0)
            if receipt_hold:
                if mirror:
                    if single_padding:
                        read_at, expected = padded_span_at, padded_span
                    elif outer_padding:
                        read_at, expected = padded_offset, padded_pair_bytes(padded_gap)
                    elif pair_read:
                        read_at, expected = 4 * BLOCK, PAIR_PREFIX[2 * BLOCK:] + gap + SPAN[:2 * BLOCK]
                    elif leaf_read:
                        read_at, expected = BOUNDARY - 2 * BLOCK, PAIR_PREFIX[2 * BLOCK:] + leaf_gap + SPAN[:2 * BLOCK]
                    else:
                        read_at, expected = 3 * BLOCK, SPAN[BLOCK:5 * BLOCK]
                    with open(members[1], 'r+b', buffering=0) as backing, open(disks['volume'], 'rb', buffering=0, opener=lambda path, flags: os.open(path, flags | os.O_DIRECT)) as disk:
                        try:
                            assert os.pwrite(backing.fileno(), b'!', receipt) == 1
                            os.fsync(backing.fileno())
                            block_io(disk.fileno(), read_at, expected)
                        finally:
                            assert os.pwrite(backing.fileno(), b'T', receipt) == 1
                            os.fsync(backing.fileno())
                        block_io(disk.fileno(), read_at, expected)
                    print('unreadable peer receipt: guarded range exact; restored range exact', flush=True)
                else:
                    check_allocation_damage(member, disks['volume'], allocation, receipt)
            export()
            mount('reopen')
            for volume, disk in disks.items():
                if clean_flush:
                    payload = b''
                elif pair_read:
                    payload = PAIR_PREFIX + gap + SPAN
                elif block_read:
                    payload = bytearray(SPAN)
                    for edit_offset, data in READ_EDITS.get(read_kind, ()):
                        at = (edit_offset - 2) * BLOCK
                        payload[at:at + BLOCK] = data
                elif plan_zero:
                    payload = bytes(4 * BLOCK) + DIRTY_BLOCK
                elif plan:
                    payload = SCAN_PAYLOAD
                elif scan:
                    payload = SCAN_WRITES[scan_kind]
                else:
                    payload = LARGE_PAYLOAD if fallback else BLOCK_PAYLOADS[volume]
                fd = os.open(disk, os.O_RDONLY | os.O_DIRECT)
                try:
                    if cross:
                        data = CROSS_PAYLOAD + DIRTY_BLOCK if mode == 'cross-guarded' else CROSS_PAYLOAD
                        block_io(fd, 0, PREFIX + bytes(BLOCK))
                        block_io(fd, CROSS_START - BLOCK, bytes(BLOCK) + data + bytes(BLOCK))
                    elif plan_cross:
                        block_io(fd, 0, PREFIX + bytes(BLOCK))
                        block_io(fd, CROSS_START - BLOCK, bytes(BLOCK) + PLAN_CROSS_PAYLOAD + bytes(BLOCK))
                    elif plan_wide:
                        block_io(fd, 0, PREFIX + bytes(BLOCK))
                        if split_edit_branch:
                            block_io(fd, 2 * BLOCK, PREFIX + bytes(BLOCK))
                        left, right = ((PAIR_PREFIX[:BLOCK], PAIR_PREFIX[-BLOCK:])
                                       if full_write else (bytes(BLOCK), bytes(BLOCK)))
                        block_io(fd, wide_start - BLOCK, left + PLAN_WIDE_WRITES[wide_kind] + right)
                    elif zero_crossing:
                        offset, size = zero_crossing
                        block_io(fd, 0, PREFIX + bytes(BLOCK))
                        block_io(fd, offset - 2 * BLOCK,
                                 bytes(BLOCK) + PAIR_PREFIX[:BLOCK] + bytes(size)
                                 + PAIR_PREFIX[-BLOCK:] + bytes(BLOCK))
                    elif mapless_read:
                        block_io(fd, 0, PREFIX if mapped_control else bytes(BLOCK))
                        block_io(fd, MAPLESS_START, sparse_read_image(mapless_staged))
                    elif captured_read:
                        block_io(fd, MAPLESS_START, sparse_read_image(True, captured_partial))
                    elif pending_cross:
                        block_io(fd, 0, PREFIX + bytes(BLOCK))
                        block_io(fd, BOUNDARY - len(PAIR_PREFIX) - BLOCK,
                                 bytes(BLOCK) + PAIR_PREFIX[:-BLOCK] + DIRTY_BLOCK
                                 + bytes(BLOCK) + SPAN[BLOCK:] + bytes(BLOCK))
                    elif split:
                        block_io(fd, 0, PREFIX + bytes(BLOCK))
                        block_io(fd, split - len(PAIR_PREFIX) - BLOCK,
                                 bytes(BLOCK) + PAIR_PREFIX + SPAN + bytes(BLOCK))
                    elif pair_read:
                        block_io(fd, 0, PREFIX + bytes(BLOCK) + payload + bytes(BLOCK))
                    elif single_padding:
                        block_io(fd, 0, PREFIX)
                        block_io(fd, padded_span_at, padded_span)
                    elif node_hold or (receipt_hold and not leaf_read) or payload_hold:
                        block_io(fd, 0, PREFIX + bytes(BLOCK) + SPAN + bytes(BLOCK))
                        block_io(fd, BOUNDARY, bytes(BLOCK))
                    elif leaf_read:
                        block_io(fd, 0, PREFIX + bytes(BLOCK))
                        right = DIRTY_BLOCK + SPAN[BLOCK:] if leaf_dirty else SPAN
                        left = PAIR_PREFIX[:-BLOCK] + bytes(BLOCK) if leaf_zero else PAIR_PREFIX
                        if leaf_same_side:
                            left = PAIR_PREFIX[:2 * BLOCK] + DIRTY_BLOCK + bytes(BLOCK)
                        block_io(fd, BOUNDARY - len(PAIR_PREFIX) - BLOCK,
                                 bytes(BLOCK) + left + (DIRTY_BLOCK + leaf_gap[BLOCK:] if leaf_gap_edit else leaf_gap)
                                 + right + bytes(BLOCK))
                    elif flush_discard:
                        block_io(fd, 0, PREFIX + bytes(BLOCK) + discard_flush_image(mode) + bytes(BLOCK))
                    elif two_level_rewrite or three_level_rewrite or four_level_map:
                        block_io(fd, 0, PREFIX + bytes(BLOCK) if first_map else bytes(2 * BLOCK))
                        block_io(fd, rewrite_boundary - 2 * BLOCK, bytes(BLOCK) + RADIX_PAIR + bytes(BLOCK))
                        marker = bytes(BLOCK) if first_map else DIRTY_BLOCK
                        block_io(fd, 2 * rewrite_boundary - BLOCK, bytes(BLOCK) + marker + bytes(BLOCK))
                        if four_level_map:
                            for offset in (BOUNDARY, RADIX_BOUNDARY):
                                payload = PREFIX if offset == deep_extra else bytes(BLOCK)
                                block_io(fd, offset - BLOCK, bytes(BLOCK) + payload + bytes(BLOCK))
                        if three_level_rewrite:
                            extra = (DISJOINT_PREFIX_WRITES if mode.endswith('-over-budget') else
                                     SHARED_PREFIX_WRITES if prefix_rewrite or mode.endswith('-wide') else
                                     SHARED_PREFIX_WRITES[:1])
                            for offset in SHARED_PREFIX_WRITES + (DISJOINT_PREFIX_WRITES if prefix_rewrite else ()):
                                payload = PREFIX if offset in extra else bytes(BLOCK)
                                block_io(fd, offset - BLOCK, bytes(BLOCK) + payload + bytes(BLOCK))
                    elif two_level_map:
                        block_io(fd, 0, bytes(2 * BLOCK) if first_map else PREFIX + bytes(BLOCK))
                        block_io(fd, RADIX_BOUNDARY - 2 * BLOCK, bytes(BLOCK) + RADIX_PAIR + bytes(BLOCK))
                    elif branch_hold:
                        block_io(fd, 0, bytes(2 * BLOCK))
                        block_io(fd, BOUNDARY - BLOCK, bytes(BLOCK) + SECOND_PAYLOAD[:BLOCK] + bytes(BLOCK))
                        block_io(fd, 2 * BOUNDARY - BLOCK, bytes(BLOCK) + PAYLOAD + bytes(BLOCK))
                        block_io(fd, branch_offset - BLOCK, bytes(BLOCK) + DIRTY_BLOCK
                                 + (PREFIX if branch_split else bytes(BLOCK)) + bytes(BLOCK))
                        if third_offset:
                            head = DIRTY_BLOCK if deep_third else bytes(BLOCK)
                            block_io(fd, third_offset - BLOCK, bytes(BLOCK) + head + PREFIX + bytes(BLOCK))
                        if deep_third:
                            block_io(fd, branch_offset + BOUNDARY - BLOCK,
                                     bytes(BLOCK) + SECOND_PAYLOAD[:BLOCK] + bytes(BLOCK))
                    elif flat_rewrite:
                        block_io(fd, 0, bytes(2 * BLOCK))
                        block_io(fd, BOUNDARY - BLOCK, bytes(BLOCK) + SECOND_PAYLOAD[:BLOCK] + bytes(BLOCK))
                        block_io(fd, 2 * BOUNDARY - BLOCK, bytes(BLOCK) + PAYLOAD + bytes(BLOCK))
                    elif leaves:
                        block_io(fd, 0, PREFIX + bytes(BLOCK))
                        for offset, data in leaf_writes(leaves):
                            block_io(fd, offset - BLOCK, bytes(BLOCK) + data + bytes(BLOCK))
                        if fragmented:
                            block_io(fd, fragment_start, fragments)
                    else:
                        prefix = bytes(BLOCK) if first_map or plan_empty else PREFIX
                        block_io(fd, 0, prefix + bytes(BLOCK) + payload + bytes(BLOCK))
                finally:
                    os.close(fd)
            assert file.read_bytes() == (COLD_PREFIX + COLD_DATA if cold else FILE)
            if mixed_read:
                assert writer_path.read_bytes() == FILE
            export()
            print('exact FUSE and ublk bytes after reopen', flush=True)
            if gated and not short_map:
                assert overlap == mode.endswith('overlap')
        except Exception:
            for path in sorted(row.glob('*.log')):
                print(f'{path.name}:\n{path.read_text()[-4000:]}', file=sys.stderr)
            raise
        finally:
            for gate in gates.values():
                os.close(gate)
            for proc in (block, second, third, fuse, writer, *clients.values(), owner):
                if proc and proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=10)
            if fuse_abort or mode in ('fuse-bind-export', 'fuse-detached-drain'):
                targets = (mnt / 'child', mnt) if fuse_abort else (row / 'child', mnt)
                for target in targets:
                    # lstat/is_mount can fail on an aborted mount. Only these
                    # exact paths belong to this disposable mount namespace.
                    visible = sp.run(['findmnt', '-nr', '--mountpoint', target], capture_output=True, timeout=10)
                    if visible.returncode == 0:
                        sp.run(['umount', target], check=True, timeout=10)
            else:
                if cold and os.path.ismount(file.parent):
                    sp.run(['umount', file.parent], check=True, timeout=10)
                if os.path.ismount(mnt):
                    sp.run(['umount', mnt], check=True, timeout=10)
            if members:
                sp.run(['losetup', '-d', *members], check=True, timeout=10)


if __name__ == '__main__':
    if len(sys.argv) > 1 and sys.argv[1] == 'actor':
        actor(sys.argv[2], sys.argv[3], *map(int, sys.argv[4:]))
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('cli', type=Path)
        parser.add_argument('scratch', type=Path)
        parser.add_argument('mode', choices=('fuse-root-remount', 'fuse-root-exit-on-unmount',
                                             'fuse-child-remount', 'fuse-bind-export', 'fuse-detached-drain',
                                             'pool-read-only-reimport', 'named-ublk-drain-deadline', 'mixed-signal-drain',
                                             'pool-integrity-limits', 'fuse-destroy-sync-error',
                                             'fuse-abort-root', 'fuse-abort-child',
                                             'plain', 'serial', 'overlap', 'dual-serial', 'dual-overlap',
                                             'flush-map-serial', 'flush-map-overlap', 'flush-map-plain',
                                             'flush-map-existing',
                                             'flush-map-two-serial', 'flush-map-two-overlap',
                                             'flush-map-two-plain', 'flush-map-two-existing',
                                             'flush-map-two-rewrite-serial', 'flush-map-two-rewrite-overlap',
                                             'flush-map-two-rewrite-deeper', 'flush-map-two-rewrite-plain',
                                             'flush-map-three-rewrite-serial', 'flush-map-three-rewrite-overlap',
                                             'flush-map-three-rewrite-wide', 'flush-map-three-rewrite-plain',
                                             'flush-map-three-rewrite-prefix-serial', 'flush-map-three-rewrite-prefix-overlap',
                                             'flush-map-three-rewrite-prefix-over-budget', 'flush-map-three-rewrite-prefix-plain',
                                             'flush-map-four-rewrite-serial', 'flush-map-four-rewrite-overlap',
                                             'flush-map-four-rewrite-over-budget', 'flush-map-four-rewrite-plain',
                                             'flush-map-four-first-serial', 'flush-map-four-first-overlap',
                                             'flush-map-four-first-over-budget', 'flush-map-four-first-plain',
                                             'flush-map-flat-rewrite-serial', 'flush-map-flat-rewrite-overlap',
                                             'flush-map-flat-rewrite-plain',
                                             'flush-map-flat-rewrite-read-serial', 'flush-map-flat-rewrite-read-overlap',
                                             'flush-map-branch-serial', 'flush-map-branch-overlap',
                                             'flush-map-two-branches-serial', 'flush-map-two-branches-overlap',
                                             'flush-map-three-branches-serial',
                                             'flush-map-three-branches-overlap',
                                             'flush-map-six-level-three-branches-eight-serial',
                                             'flush-map-six-level-three-branches-eight-overlap',
                                             'flush-map-six-level-three-branches-nine-serial',
                                             'flush-map-three-level-two-branches-serial',
                                             'flush-map-three-level-two-branches-overlap',
                                             'flush-map-four-level-two-branches-serial',
                                             'flush-map-four-level-two-branches-overlap',
                                             'flush-map-five-level-branch-serial',
                                             'flush-map-five-level-branch-overlap',
                                             'flush-map-five-level-two-branches-serial',
                                             'flush-map-five-level-two-branches-overlap',
                                             'flush-map-six-level-branch-serial',
                                             'flush-map-six-level-branch-overlap',
                                             'flush-map-six-level-two-branches-serial',
                                             'flush-map-six-level-two-branches-overlap',
                                             'flush-map-six-level-outer-branches-serial',
                                             'flush-map-six-level-outer-branches-overlap',
                                             'flush-map-six-level-deep-branches-serial',
                                             'flush-map-six-level-deep-branches-overlap',
                                             'flush-map-six-level-top-branches-serial',
                                             'flush-map-six-level-top-branches-overlap',
                                             'flush-map-six-level-last-branches-serial',
                                             'flush-map-six-level-last-branches-overlap',
                                             'flush-map-six-level-last-branches-short',
                                             'full-serial', 'full-overlap',
                                             'cold-serial', 'cold-overlap', 'cold-fallback',
                                             'cold-clean-serial', 'cold-clean-overlap',
                                             'cold-clean-error-overlap',
                                             'block-read-serial', 'block-read-overlap', 'block-read-dirty',
                                             'block-read-node-map-serial', 'block-read-node-map-overlap',
                                             'block-read-node-leaf-serial', 'block-read-node-leaf-overlap',
                                             'block-read-allocation-payload-serial', 'block-read-allocation-payload-overlap',
                                             'block-read-allocation-receipt-serial',
                                             'block-read-allocation-receipt-overlap',
                                             'block-read-zero', 'block-read-disjoint-serial',
                                             'block-read-dirty-overlap', 'block-read-zero-overlap',
                                             'block-read-interior', 'block-read-dirty-plain',
                                             'block-read-interior-overlap', 'block-read-interior-plain',
                                             'block-read-trailing-zero', 'block-read-trailing-zero-overlap',
                                             'block-read-two-edits', 'block-read-two-edits-overlap',
                                             'block-read-two-edits-plain', 'block-read-three-edits',
                                             'block-read-three-edits-overlap', 'block-read-three-edits-plain',
                                             'block-read-four-edits',
                                             'block-read-mapless-empty-serial', 'block-read-mapless-empty-overlap',
                                             'block-read-mapless-staged-serial', 'block-read-mapless-staged-overlap',
                                             'block-read-mapless-mapped-serial',
                                             'block-read-captured-serial', 'block-read-captured-overlap',
                                             'block-read-captured-partial',
                                             'block-read-pending-serial', 'block-read-pending-overlap',
                                             'block-read-pending-partial', 'block-read-pending-plain',
                                             'block-read-pending-cross-serial', 'block-read-pending-cross-overlap',
                                             'block-read-pending-cross-partial', 'block-read-pending-cross-plain',
                                             'block-read-disjoint-overlap',
                                             'block-read-pair-serial', 'block-read-pair-overlap',
                                             'block-read-pair-gap', 'block-read-pair-gap-overlap',
                                             'block-read-pair-wide-gap', 'block-read-pair-gap-plain',
                                             'block-read-leaves-serial', 'block-read-leaves-overlap',
                                             'block-read-leaves-gap', 'block-read-leaves-gap-overlap',
                                             'block-read-leaves-gap-edit', 'block-read-leaves-gap-edit-overlap',
                                             'block-read-leaves-gap-edit-plain',
                                             'block-read-leaves-wide-gap', 'block-read-leaves-gap-plain',
                                             'block-read-leaves-wide-gap-overlap', 'block-read-leaves-wide-gap-edit-overlap',
                                             'block-read-leaves-wide-gap-edit-plain', 'block-read-leaves-three-gap',
                                             'block-read-leaves-dirty',
                                             'block-read-leaves-dirty-overlap', 'block-read-leaves-dirty-plain',
                                             'block-read-leaves-zero-overlap', 'block-read-leaves-two-edits',
                                             'block-read-leaves-two-edits-overlap', 'block-read-leaves-two-edits-plain',
                                             'block-read-leaves-same-side',
                                             'block-read-leaves-plain',
                                             'mixed-read-serial', 'mixed-read-overlap',
                                             'cross-serial', 'cross-overlap', 'cross-guarded',
                                             'leaves-serial', 'leaves-overlap', 'leaves-guarded', 'leaves-plain',
                                             'leaves-five-overlap', 'leaves-five-plain', 'leaves-six-guarded',
                                             'leaves-eight-serial', 'leaves-eight-overlap', 'leaves-eight-plain',
                                             'leaves-eight-fragmented', 'leaves-nine-guarded',
                                             'flush-discard-serial', 'flush-discard-overlap', 'flush-discard-plain',
                                             'flush-discard-oversized', 'flush-discard-mixed',
                                             'flush-discard-mixed-overlap', 'flush-discard-mixed-plain',
                                             'flush-discard-mixed-payload-over',
                                             'copy-serial', 'copy-overlap',
                                             'plan-serial', 'plan-overlap', 'plan-fresh', 'plan-plain',
                                             'plan-empty-serial', 'plan-empty-overlap', 'plan-empty-plain',
                                             'plan-committed-serial', 'plan-committed-overlap', 'plan-committed-plain',
                                             'plan-committed-leaf-serial', 'plan-committed-leaf-overlap',
                                             'plan-committed-leaf-deep-serial', 'plan-committed-leaf-deep-overlap',
                                             'plan-committed-leaf-three-level-serial',
                                             'plan-committed-leaf-four-level-serial',
                                             'plan-committed-leaf-five-level-serial',
                                             'plan-cross-serial', 'plan-cross-overlap',
                                             'plan-cross-fresh', 'plan-cross-plain',
                                             'plan-cross-fresh-overlap', 'plan-cross-fresh-plain',
                                             'plan-cross-clean',
                                             'plan-wide-serial', 'plan-wide-overlap', 'plan-wide-plain',
                                             'plan-wide-fresh', 'plan-wide-oversized',
                                             'plan-wide-committed-serial', 'plan-wide-committed-overlap',
                                             'plan-wide-committed-plain',
                                             'plan-wide-committed-full-serial', 'plan-wide-committed-full-overlap',
                                             'plan-wide-committed-leaf-serial', 'plan-wide-committed-leaf-overlap',
                                             'plan-wide-committed-leaf-deep-serial', 'plan-wide-committed-leaf-deep-overlap',
                                             'plan-wide-committed-leaf-cross-branch-serial',
                                             'plan-wide-committed-leaf-cross-branch-overlap',
                                             'plan-wide-committed-leaf-cross-outer-serial',
                                             'plan-wide-committed-leaf-cross-outer-overlap',
                                             'plan-wide-committed-leaf-cross-deep-serial',
                                             'plan-wide-committed-leaf-cross-deep-overlap',
                                             'plan-wide-committed-leaf-five-level-shared-serial',
                                             'plan-wide-committed-leaf-five-level-shared-overlap',
                                             'plan-wide-committed-leaf-five-level-over-budget-serial',
                                             'plan-wide-committed-leaf-six-level-shared-serial',
                                             'plan-wide-committed-leaf-six-level-shared-overlap',
                                             'plan-wide-committed-leaf-six-level-over-budget-serial',
                                             'plan-wide-committed-leaf-six-level-outer-overlap',
                                             'plan-wide-committed-leaf-six-level-deep-serial',
                                             'plan-wide-committed-leaf-six-level-deep-overlap',
                                             'plan-wide-committed-leaf-six-level-top-serial',
                                             'plan-wide-committed-leaf-six-level-top-overlap',
                                             'plan-wide-committed-leaf-six-level-deepest-serial',
                                             'plan-wide-committed-leaf-six-level-deepest-overlap',
                                             'plan-discard-serial', 'plan-discard-overlap',
                                             'plan-discard-fresh', 'plan-discard-plain',
                                             'plan-zeroout-serial', 'plan-zeroout-overlap',
                                             'plan-discard-mixed-serial', 'plan-discard-mixed-overlap',
                                             'plan-discard-mixed-plain',
                                             'plan-zeroout-mixed-serial', 'plan-zeroout-mixed-overlap',
                                             'plan-discard-wide-serial', 'plan-discard-wide-overlap',
                                             'plan-zeroout-wide-serial', 'plan-zeroout-wide-overlap',
                                             'plan-discard-wide-plain', 'plan-discard-oversized',
                                             'plan-discard-committed-serial', 'plan-discard-committed-overlap',
                                             'plan-discard-committed-plain', 'plan-zeroout-committed-serial',
                                             'plan-zeroout-committed-overlap', 'plan-zeroout-committed-plain',
                                             'plan-discard-full-serial', 'plan-discard-full-overlap',
                                             'plan-zeroout-full-serial', 'plan-zeroout-full-overlap',
                                             'scan-serial', 'scan-overlap',
                                             'scan-wide-serial', 'scan-wide-overlap',
                                             'scan-oversized', 'scan-wide-plain'))
        parser.add_argument('--mirror', action='store_true', help='use two raw members for the mounted map or leaf hold')
        parser.add_argument('--short-peer-map', action='store_true', help='shorten the held node on its peer')
        parser.add_argument('--read-map-level', type=int, choices=range(1, 6), default=0,
                            help='hold a clean leaf or bottom map at the given root level')
        parser.add_argument('--read-split', action='store_true', help='hold the second leaf of a clean split read')
        parser.add_argument('--outer-padding', action='store_true',
                            help='include a hole at each end of a mirrored allocation pair')
        parser.add_argument('--single-padding', choices=('same', 'left', 'right'),
                            help='hold a sole allocation receipt with holes in or across a leaf')
        parser.add_argument('--guarded-root-reads', type=int, choices=(1, 2),
                            help='expected exact root reads after a short peer leaf, before WRITE replies')
        parser.add_argument('--pack-during-sync', action='store_true',
                            help='hold FUSE member sync, then gate a mounted committed-map pack')
        args = parser.parse_args()
        if args.pack_during_sync and args.mode not in ('flush-map-flat-rewrite-serial',
                                                       'flush-map-flat-rewrite-overlap'):
            parser.error('--pack-during-sync requires a flat committed-map rewrite')
        if args.guarded_root_reads is not None and (not args.mirror or not args.short_peer_map
                or args.mode not in ('plan-wide-committed-leaf-overlap',
                                     'plan-wide-committed-leaf-five-level-shared-overlap')):
            parser.error('--guarded-root-reads requires a supported mounted mirror write and --short-peer-map')
        if args.single_padding and (not args.mirror or args.mode not in (
                'block-read-allocation-receipt-serial', 'block-read-allocation-receipt-overlap')):
            parser.error('--single-padding requires a mounted mirror single receipt hold')
        if args.outer_padding and (not args.mirror or args.mode not in (
                'block-read-pair-serial', 'block-read-pair-overlap', 'block-read-pair-wide-gap',
                'block-read-leaves-gap', 'block-read-leaves-gap-overlap')):
            parser.error('--outer-padding requires a mounted mirror pair receipt hold')
        if args.read_split and not args.mode.startswith('block-read-node-leaf-'):
            parser.error('--read-split requires a clean leaf hold')
        if args.read_map_level and not args.mode.startswith('block-read-node-'):
            parser.error('--read-map-level requires a clean map or leaf hold')
        if args.mirror and args.mode not in ('block-read-allocation-receipt-serial',
                                              'block-read-allocation-receipt-overlap',
                                              'block-read-allocation-payload-serial',
                                              'block-read-allocation-payload-overlap',
                                              'block-read-pair-serial', 'block-read-pair-overlap',
                                              'block-read-pair-wide-gap',
                                              'block-read-leaves-gap', 'block-read-leaves-gap-overlap',
                                              'block-read-node-map-serial',
                                              'block-read-node-map-overlap',
                                              'block-read-node-leaf-serial',
                                              'block-read-node-leaf-overlap',
                                              'flush-map-flat-rewrite-serial', 'flush-map-flat-rewrite-overlap',
                                              'flush-map-five-level-two-branches-serial',
                                              'flush-map-five-level-two-branches-overlap',
                                              'flush-map-six-level-last-branches-serial',
                                              'flush-map-six-level-last-branches-overlap',
                                              'flush-map-six-level-three-branches-nine-serial',
                                              'plan-wide-committed-leaf-overlap',
                                              'plan-wide-committed-leaf-five-level-shared-overlap',
                                              'plan-wide-committed-leaf-cross-branch-serial',
                                              'plan-wide-committed-leaf-cross-branch-overlap',
                                              'plan-committed-leaf-deep-overlap'):
            parser.error('--mirror requires a supported mounted map or leaf hold')
        if args.short_peer_map and (not args.mirror or not args.mode.endswith('-overlap')):
            parser.error('--short-peer-map requires a mirror overlap run')
        scenario(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode,
                 args.mirror, args.short_peer_map, args.read_map_level, args.read_split,
                 args.outer_padding, args.single_padding, args.guarded_root_reads,
                 args.pack_during_sync)
