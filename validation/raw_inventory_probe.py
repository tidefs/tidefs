# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Classify an observed selector tip for validation; never a replay reader."""

import os
import struct
from typing import NamedTuple


class SpanTip(NamedTuple):
    generation: int
    offset: int
    kind: str
    size: int


def span_tip(fd, selector, *, offset=0, member_bytes=None):
    """Inspect one caller-chosen copy, without choosing or authenticating a chain."""
    available = os.fstat(fd).st_size - offset
    member_bytes = available if member_bytes is None else member_bytes
    limit = member_bytes - (256 << 10)  # trailing label
    if member_bytes > available or len(selector) != 88 or selector[:8] != b'TFRAWSEL':
        raise ValueError('invalid raw span selector or truncated member')
    generation, tip = struct.unpack_from('<QQ', selector, 8)
    if generation == 1 and selector[16:56] == bytes(40):
        return SpanTip(generation, 0, 'genesis', 0)
    if generation < 2 or tip < 294912 or tip % 4096 or tip + 4096 > limit:
        raise ValueError(f'invalid raw span pointer: {generation=} {tip=}')
    descriptor = os.pread(fd, 144, offset + tip)
    if (len(descriptor) != 144 or descriptor[:8] != b'TFRAWDES'
            or descriptor[8:16] != selector[8:16] or descriptor[112:] != selector[24:56]):
        raise ValueError(f'ordinary descriptor differs from selector: {tip=}')
    encoded, = struct.unpack_from('<Q', descriptor, 72)
    if encoded == 0:
        return SpanTip(generation, tip, 'sealed', 0)
    delta = bool(encoded & (1 << 63))
    size = encoded & ((1 << 63) - 1)
    if not 17 <= size <= (4096 if delta else 32 << 20) or tip + 4096 + size > limit:
        raise ValueError(f'invalid inventory extent: {tip=} {size=} {delta=}')
    width = os.pread(fd, 1, offset + tip + 4096 + 16)
    if len(width) != 1 or not 1 <= (width[0] & 0x7f) <= 8:
        raise ValueError(f'invalid inventory row width at {tip=}')
    held = bool(width[0] & 0x80)
    if held and (delta or size < 17 + 16):
        raise ValueError(f'invalid held workspace at {tip=}')
    kind = 'delta' if delta else 'held-full' if held else 'full'
    return SpanTip(generation, tip, kind, size)
