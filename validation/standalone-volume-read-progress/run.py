#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold a standalone volume member read during READ or FLUSH and probe a sibling."""

import argparse
import errno
import fcntl
import hashlib
import json
import mmap
import os
from pathlib import Path
from select import select
import secrets
import signal
import struct
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from raw_inventory_probe import span_tip


BLOCK = 4096
ALLOCATION = 64 << 10
MAPPED_PADDING_DATA = 32 << 10
OFFSET = 2 * BLOCK
ABSENT_LEAF = 1 << 20
VOLUME_BYTES = 64 << 20
PAIR_BOUNDARIES = {'branch': 256 << 20, 'outer': 64 << 30}
EDIT_BOUNDARIES = dict(PAIR_BOUNDARIES, top=1 << 52, deepest=1 << 60)
FLUSH_BOUNDARIES = dict(PAIR_BOUNDARIES, top=1 << 60)


def payload(label):
    return hashlib.shake_256(f"standalone sibling {label}".encode()).digest(ALLOCATION)


def edit_bytes(length):
    if length <= ALLOCATION:
        return payload('primary-overwrite')[:length]
    data = hashlib.shake_256(b'standalone wide overwrite').digest(length)
    # Zero an old allocation and one hole in each later mask word.
    data = bytearray(data)
    for block in (8, 64, 128, 192):
        if block * BLOCK < length:
            data[block * BLOCK:(block + 1) * BLOCK] = bytes(BLOCK)
    return data


def pending_bytes(label, length, partial):
    staged = length - BLOCK if partial else length
    overwrite = payload('primary-overwrite') + payload('primary-wide-overwrite')
    return overwrite[:staged - BLOCK] + bytes(BLOCK) + payload(label + '-tail')[:length - staged]


def empty_overlay_bytes(length=4 * BLOCK):
    return payload('primary-overwrite')[:BLOCK] + bytes(length - 2 * BLOCK) + payload('primary-right')[:BLOCK]


def full_captured_bytes(partial):
    right = payload('primary-right')[:2 * BLOCK]
    if partial:
        right = right[:BLOCK] + payload('captured-base-right')[BLOCK:2 * BLOCK]
    return payload('primary-overwrite')[:BLOCK] + bytes(ABSENT_LEAF - 3 * BLOCK) + right


def shared_padding_prefix(shape):
    if shape in ('short-shared', 'many-shared', 'many-two', 'cross-many-two', 'cross-short'):
        return payload('primary')[:2 * BLOCK]
    if shape == 'cross-shared':
        return payload('primary')[:MAPPED_PADDING_DATA]
    return b''


def mapped_padding_allocations(length, shape):
    if shape in ('short-padded-pair', 'cross-short-padded-pair', 'short-padded-wide-gap'):
        yield BLOCK, payload('primary')[:BLOCK]
        yield length - 2 * BLOCK, payload('padding-right')[:BLOCK]
        return
    if shape in ('many-shared', 'many-two', 'cross-many-two', 'cross-short'):
        yield 0, shared_padding_prefix(shape)[BLOCK:]
        yield 4 * BLOCK, payload('padding-middle')[:BLOCK]
        yield length - 2 * BLOCK, payload('padding-right')[:BLOCK]
        return
    if shape in ('short-shared', 'short-two'):
        yield 0, payload('primary')[BLOCK:2 * BLOCK]
        yield 4 * BLOCK, payload('padding-right')[:BLOCK]
        return
    if shape == 'cross-shared':
        yield 0, payload('primary')[BLOCK:MAPPED_PADDING_DATA]
        yield length // 2 - BLOCK - MAPPED_PADDING_DATA, payload('padding-right')[:MAPPED_PADDING_DATA]
        return
    if shape not in ('cross-absent-left', 'cross-mapped-hole-left'):
        first = length // 2 + BLOCK if shape == 'cross-pair-right' else BLOCK
        yield first, payload('primary')[:MAPPED_PADDING_DATA]
    if shape == 'triple':
        yield length // 2, payload('padding-middle')[:MAPPED_PADDING_DATA]
    if shape in ('pair', 'triple', 'cross', 'cross-absent-left', 'cross-pair-left', 'cross-pair-right', 'cross-mapped-hole-left'):
        end = length // 2 if shape == 'cross-pair-left' else length
        yield end - BLOCK - MAPPED_PADDING_DATA, payload('padding-right')[:MAPPED_PADDING_DATA]


def mapped_padding_outside(length, shape):
    if shape in ('cross-pair-right', 'cross-mapped-hole-left'):
        return -BLOCK
    if shape == 'cross-mapped-hole-right':
        return length
    return None


def mapped_padding_bytes(length, shape):
    expected = bytearray(length)
    for at, data in mapped_padding_allocations(length, shape):
        expected[at:at + len(data)] = data
    return expected


def actor(label, path, length, offset, mode):
    access = os.O_RDONLY if mode == 'read' else os.O_RDWR
    fd = os.open(path, access | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with mmap.mmap(-1, length) as buf:
            if mode == 'pending-receipt':
                expected = payload('primary-overwrite')[:BLOCK] + payload(label)[offset + BLOCK:offset + length]
                buf[:BLOCK] = expected[:BLOCK]
                with memoryview(buf)[:BLOCK] as write:
                    assert os.pwritev(fd, [write], offset) == BLOCK
                buf[:] = b'\xa7' * length
            elif mode == 'pending-empty-overlay':
                expected = empty_overlay_bytes(length)
                buf[:] = expected
                for block in (0, length // BLOCK - 1):
                    at = block * BLOCK
                    with memoryview(buf)[at:at + BLOCK] as write:
                        assert os.pwritev(fd, [write], offset + at) == BLOCK
                buf[:] = b'\xa7' * length
            elif mode in ('pending-full-captured', 'pending-full-captured-partial'):
                partial = mode.endswith('-partial')
                assert length == ABSENT_LEAF
                expected = full_captured_bytes(partial)
                buf[:] = expected
                with memoryview(buf)[:BLOCK] as write:
                    assert os.pwritev(fd, [write], offset) == BLOCK
                fcntl.ioctl(fd, 0x1277, struct.pack('=QQ', offset + BLOCK, BLOCK))  # BLKDISCARD
                right_len = BLOCK if partial else 2 * BLOCK
                right_at = length - 2 * BLOCK
                with memoryview(buf)[right_at:right_at + right_len] as write:
                    assert os.pwritev(fd, [write], offset + length - 2 * BLOCK) == right_len
                buf[:] = b'\xa7' * length
            elif mode == 'pending-known-holes':
                expected = payload('primary-overwrite')[:BLOCK] + bytes(length - BLOCK)
                buf[:] = expected
                with memoryview(buf)[:BLOCK] as write:
                    assert os.pwritev(fd, [write], offset) == BLOCK
                buf[:] = b'\xa7' * length
            elif mode.startswith('pending-'):
                partial = mode.endswith('partial')
                staged = length - BLOCK if partial else length
                expected = pending_bytes(label, length, partial)
                if partial and length < ALLOCATION:
                    expected = expected[:-BLOCK] + payload(label)[offset + staged:offset + length]
                buf[:] = expected
                with memoryview(buf)[:staged] as write:
                    assert os.pwritev(fd, [write], offset) == staged
                buf[:] = b'\xa7' * length
            if mode.startswith('flush') and mode != 'flush-clean':
                # Stage before arming, so the read hold can only belong to FLUSH.
                buf[:] = payload(f'{label}-overwrite')[:length]
                assert os.pwritev(fd, [buf], offset) == length
            print("open", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            print("issuing", flush=True)
            if mode.startswith('flush'):
                if mode in ('flush-fault', 'flush-fenced'):
                    try:
                        os.fsync(fd)
                    except OSError as error:
                        assert error.errno == errno.EIO, error
                    else:
                        raise AssertionError('dirty FLUSH acknowledged the injected failure')
                    print('refused', flush=True)
                    if mode == 'flush-fenced':
                        assert sys.stdin.buffer.read(1) == b'g'
                        try:
                            os.fsync(fd)
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                        else:
                            raise AssertionError('FLUSH retried on a fenced owner')
                        print('fenced', flush=True)
                        return
                    assert sys.stdin.buffer.read(1) == b'g'
                os.fsync(fd)
                print("synced", flush=True)
                return
            if mode.startswith('edit'):
                operation = mode.removeprefix('edit').strip('-').removesuffix('-fault')
                ioctl = {'zero': 0x127f, 'discard': 0x1277}.get(operation)  # BLKZEROOUT, BLKDISCARD
                if ioctl is None:
                    buf[:] = edit_bytes(length)

                def apply_edit():
                    if ioctl is None:
                        assert os.pwritev(fd, [buf], offset) == length
                    else:
                        fcntl.ioctl(fd, ioctl, struct.pack('=QQ', offset, length))

                if mode.endswith('-fault'):
                    try:
                        apply_edit()
                    except OSError as error:
                        assert error.errno == errno.EIO, error
                    else:
                        raise AssertionError('edit used a damaged leaf')
                    print('refused', flush=True)
                    assert sys.stdin.buffer.read(1) == b'g'
                apply_edit()
                os.fsync(fd)
                print('synced', flush=True)
                return
            if mode == 'write':
                buf[:] = payload('sibling-append')[:length]
                assert os.pwritev(fd, [buf], offset) == length
                os.fsync(fd)
                print("synced", flush=True)
                return
            assert os.preadv(fd, [buf], offset) == length
            if mode in ('cross-leaf-read', 'same-leaf-read'):
                hole = BLOCK if mode == 'same-leaf-read' else 0
                assert length == 2 * BLOCK + hole
                expected = payload('primary')[-BLOCK:] + bytes(hole) + payload('primary-right')[:BLOCK]
            elif mode.startswith('mapped-padding-'):
                expected = mapped_padding_bytes(length, mode.removeprefix('mapped-padding-'))
            elif mode in ('absent-left-read', 'absent-right-read'):
                assert length == 2 * BLOCK
                expected = absent_neighbor_bytes(mode)
            elif not mode.startswith('pending-'):
                expected = bytes(length) if offset >= ALLOCATION else payload(label)[offset:offset + length]
            assert buf[:] == expected
        print("verified", flush=True)
    finally:
        os.close(fd)


def absent_neighbor_bytes(mode):
    if mode == 'absent-left-read':
        return bytes(BLOCK) + payload('primary-right')[:BLOCK]
    return payload('primary')[-BLOCK:] + bytes(BLOCK)


def churn_payload(row):
    return hashlib.shake_256(f"standalone overwrite {row}".encode()).digest(ALLOCATION)


def churn_until_refused(path, release_at, zeroout):
    fd = os.open(path, os.O_RDWR | os.O_DIRECT | os.O_CLOEXEC)
    try:
        print("open", flush=True)
        assert sys.stdin.buffer.read(1) == b"g"
        print("issuing", flush=True)
        with mmap.mmap(-1, ALLOCATION) as buf:
            for row in range(512):
                buf[:] = churn_payload(row)
                if row == release_at:
                    print("boundary", flush=True)
                try:
                    if row == release_at and zeroout:
                        fcntl.ioctl(fd, 0x127f, struct.pack('=QQ', 0, ALLOCATION))  # BLKZEROOUT
                    else:
                        assert os.pwritev(fd, [buf], 0) == ALLOCATION
                except OSError as error:
                    if row == release_at and error.errno == errno.EIO:
                        print('io-error', flush=True)
                        return
                    assert error.errno == errno.ENOSPC, (row, error)
                    print(row, flush=True)
                    return
                os.fsync(fd)
                if row == release_at:
                    print("resumed", flush=True)
                    return
        raise AssertionError("spent the bounded write count without reaching ENOSPC")
    finally:
        os.close(fd)


def raw_selector(image):
    with image.open('rb', buffering=0) as backing:
        fd = backing.fileno()
        first, second = (os.pread(fd, 88, offset) for offset in (274432, 278528))
        if len(first) != 88 or first != second or not first.startswith(b'TFRAWSEL'):
            return None
        try:
            return span_tip(fd, first)
        except ValueError:
            return None


def pool_root_generations(image):
    with image.open('rb') as backing, mmap.mmap(backing.fileno(), 0, access=mmap.ACCESS_READ) as media:
        found = set()
        at = media.find(b'TFSPOOL1')
        while at != -1:
            if media[at + 8:at + 10] in (b'\x02\x00', b'\x03\x00'):
                found.add(int.from_bytes(media[at + 10:at + 18], 'little'))
            at = media.find(b'TFSPOOL1', at + 8)
        return found


def direct_write(path, data, offset=0, *, sync=True):
    fd = os.open(path, os.O_RDWR | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with mmap.mmap(-1, len(data)) as buf:
            buf[:] = data
            assert os.pwritev(fd, [buf], offset) == len(data)
        if sync:
            os.fsync(fd)
    finally:
        os.close(fd)


def direct_check(path, data, offset=0):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with mmap.mmap(-1, len(data)) as buf:
            assert os.preadv(fd, [buf], offset) == len(data)
            assert buf[:] == data
    finally:
        os.close(fd)


def allocation_positions(image, data):
    # Match the receipt to the exact seeded allocation's subject key.
    with image.open('rb') as backing, mmap.mmap(backing.fileno(), 0, access=mmap.ACCESS_READ) as media:
        at = media.find(data)
        assert at >= 96 and media.find(data, at + 1) == -1, at
        header = media[at - 96:at]
        assert header[:8] == b'VLOSREC1' and int.from_bytes(header[24:32], 'little') == len(data)
        prefix = b'TFSPRC3\0' + header[56:88]
        receipt = media.find(prefix)
        assert receipt >= 96 and media.find(prefix, receipt + 1) == -1, receipt
        assert media[receipt - 96:receipt - 88] == b'VLOSREC1'
        assert int.from_bytes(media[receipt + 60:receipt + 68], 'little') == len(data)
        return at, receipt


def check_range_fallback(member, disk, allocation, receipt, offset, expected, damage_at):
    length = len(expected)
    fd = os.open(disk, os.O_RDONLY | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with Path(member).open('r+b', buffering=0) as backing, mmap.mmap(-1, length) as page:
            def set_byte(at, byte):
                assert os.pwrite(backing.fileno(), byte, at) == 1
                os.fsync(backing.fileno())

            original_receipt = os.pread(backing.fileno(), 1, receipt)
            damage = allocation + damage_at
            original_data = os.pread(backing.fileno(), 1, damage)
            assert original_receipt == b'T' and len(original_data) == 1
            try:
                set_byte(receipt, b'!')
                # The guarded range path can still verify the whole allocation
                # against the authenticated leaf when the receipt is unreadable.
                assert os.preadv(fd, [page], offset) == length and page[:] == expected
                print('unreadable receipt: guarded range exact', flush=True)
                # Damage the named allocation; slice-only probes choose a byte outside their reply.
                set_byte(damage, bytes([original_data[0] ^ 1]))
                sentinel = b'\xa7' * length
                page[:] = sentinel
                try:
                    os.preadv(fd, [page], offset)
                except OSError as error:
                    assert error.errno in (errno.EIO, errno.EINVAL), error
                    assert page[:] == sentinel
                else:
                    raise AssertionError('damaged allocation returned a range')
            finally:
                set_byte(damage, original_data)
                set_byte(receipt, original_receipt)
            assert os.preadv(fd, [page], offset) == length and page[:] == expected
    finally:
        os.close(fd)
    print('damaged allocation refused without a reply; restored range exact', flush=True)


def check_mirror_receipt_fallback(member, disk, receipt, offset, expected):
    with Path(member).open('r+b', buffering=0) as backing:
        original = os.pread(backing.fileno(), 1, receipt)
        assert original == b'T'
        try:
            assert os.pwrite(backing.fileno(), b'!', receipt) == 1
            os.fsync(backing.fileno())
            direct_check(disk, expected, offset)
        finally:
            assert os.pwrite(backing.fileno(), original, receipt) == 1
            os.fsync(backing.fileno())
    direct_check(disk, expected, offset)
    print('unreadable mirror receipt: guarded range and hole bytes exact', flush=True)


def map_positions(image, allocation, level=0, leaf_only=False, bottom=False):
    # Each node on this seeded path has one child at digit zero.
    # Walk back from the seeded allocation's key, not from either map's size
    # or append order. The sibling volume has a different allocation.
    with image.open('rb') as backing, mmap.mmap(backing.fileno(), 0, access=mmap.ACCESS_READ) as media:
        def parent(prefix):
            at = media.find(prefix)
            assert at >= 96 and media.find(prefix, at + 1) == -1, at
            assert media[at - 96:at - 88] == b'VLOSREC1'
            return at, media[at - 40:at - 8]

        key = media[allocation - 40:allocation - 8]
        # One span at block zero, with all 16 blocks of the allocation.
        leaf_at, leaf = parent(b'TFSVSP01\x01\0\0\0\x10\0\0\0\x10\0' + key)
        if leaf_only:
            return None, leaf_at
        key = leaf
        for depth in range(level + 1):
            at, key = parent(b'TFSVMAP1\x01\0' + bytes([depth, 1, 0, 0]) + key)
            if bottom:
                return at, leaf_at
        return at, leaf_at


def check_warmed_mapping(member, disk, at, leaf, pair_boundary=None, full_hole=None):
    # Warm these paths on the same attachment before damaging one node.
    checks = ((OFFSET, payload('primary')[OFFSET:OFFSET + BLOCK]), (ABSENT_LEAF, bytes(BLOCK)))
    if full_hole is not None:
        at_offset, length = full_hole
        checks = ((at_offset, bytes(length)),)
    elif pair_boundary is not None:
        checks = ((pair_boundary - BLOCK, payload('primary')[-BLOCK:] + payload('primary-right')[:BLOCK]),)
    elif leaf:
        checks += ((ALLOCATION, bytes(BLOCK)),)
    magic = b'TFSVSP01' if leaf else b'TFSVMAP1'
    fd = os.open(disk, os.O_RDONLY | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with Path(member).open('r+b', buffering=0) as backing, mmap.mmap(-1, len(checks[0][1])) as page:
            for offset, expected in checks:
                assert os.preadv(fd, [page], offset) == len(expected) and page[:] == expected
            assert os.pread(backing.fileno(), 8, at) == magic
            # Change the referenced object key, not the record header.
            child = at + (18 if leaf else 14)
            old = os.pread(backing.fileno(), 1, child)
            sentinel = b'\xa7' * len(page)
            try:
                assert os.pwrite(backing.fileno(), bytes([old[0] ^ 1]), child) == 1
                os.fsync(backing.fileno())
                for offset, expected in checks:
                    if leaf and offset == ABSENT_LEAF:
                        # This request must not read the damaged leaf.
                        assert os.preadv(fd, [page], offset) == len(expected) and page[:] == expected
                        continue
                    page[:] = sentinel
                    try:
                        os.preadv(fd, [page], offset)
                    except OSError as error:
                        assert error.errno in (errno.EIO, errno.EINVAL) and page[:] == sentinel, error
                    else:
                        raise AssertionError(f'warm read returned bytes under damaged {magic!r}')
            finally:
                assert os.pwrite(backing.fileno(), old, child) == 1
                os.fsync(backing.fileno())
            for offset, expected in checks:
                assert os.preadv(fd, [page], offset) == len(expected) and page[:] == expected
    finally:
        os.close(fd)
    if full_hole is not None:
        print('full-sized hole refused damaged leaf; restored zeros exact', flush=True)
    elif pair_boundary is not None:
        print('warm cross-leaf range refused damaged second leaf; restored bytes exact', flush=True)
    elif leaf:
        print('warm data and mapped hole refused damaged leaf; absent-leaf hole still exact; restored bytes exact', flush=True)
    else:
        print('warm populated and sparse reads refused damaged map; restored bytes exact', flush=True)


def check_fenced_sibling(path):
    # Use one open descriptor for both requests. Disappearance of the
    # device or failing to open the node does not count as an I/O refusal.
    fd = os.open(path, os.O_RDWR | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with mmap.mmap(-1, BLOCK) as buf:
            for call in (os.preadv, os.pwritev):
                buf[:] = payload('refuse-sibling')[:BLOCK]
                try:
                    call(fd, [buf], ALLOCATION)
                except OSError as error:
                    assert error.errno == errno.EIO, (call, error)
                else:
                    raise AssertionError(f'{call} served on a fenced sibling')
    finally:
        os.close(fd)


class PrivateProvider:
    def __init__(self, cli, env, cpus=None):
        if os.path.lexists('/run/tidefs'):
            raise RuntimeError('use a fresh private /run with no TideFS owners')
        if cpus is None:
            self.provider = sp.Popen(['tidefs-io'], executable=cli, stdin=sp.DEVNULL, env=env)
        else:
            stub = ('import os,sys; os.sched_setaffinity(0,set(map(int,sys.argv[2:]))); '
                    'os.execve(sys.argv[1],["tidefs-io"],{})')
            self.provider = sp.Popen([sys.executable, '-IBc', stub, cli, *map(str, cpus)],
                                     stdin=sp.DEVNULL, env=env)

    def ready(self, cli):
        pid = self.provider.pid
        until = time.monotonic() + 8
        while time.monotonic() < until:
            assert self.provider.poll() is None, 'private provider exited'
            if (Path('/run/tidefs/host-io/register').is_socket() and Path(f'/proc/{pid}/exe').samefile(cli)
                    and self.workers_ready(pid)):
                return
            time.sleep(.025)
        raise AssertionError('private provider not ready')

    def workers_ready(self, pid):
        return True

    def close(self):
        if self.provider.poll() is None:
            self.provider.terminate()
            self.provider.wait(timeout=10)


class HostedPayload(PrivateProvider):
    """Stop the test's own READ lane on a loop member, never a shared host."""

    def __init__(self, cli, row, env):
        self.gate = row / 'lane-gate'
        self.trace = None
        self.workers = []
        sp.run(['cc', '-std=c11', '-O2', '-Werror', '-Wall', '-Wextra',
                Path(__file__).parents[1] / 'mounted-host-capacity/lane_gate.c', '-o', self.gate],
               env=env, check=True, timeout=30)
        # Constrain only this disposable provider to the same width-two
        # guest CPU view as the cross-Pool capacity trial.
        cpus = sorted(os.sched_getaffinity(0))[:4]
        if len(cpus) != 4:
            raise RuntimeError('four guest CPUs required for two READ workers')
        super().__init__(cli, env, cpus)

    def workers_ready(self, pid):
        self.workers = [t.name for t in Path(f'/proc/{pid}/task').iterdir()
                        if (t / 'comm').read_text().strip() == 'tidefs-Read']
        return len(self.workers) == 2

    def line(self):
        assert select([self.trace.stdout], [], [], 10)[0], 'READ lane gate timeout'
        return self.trace.stdout.readline().split()

    def arm(self, member):
        assert self.provider.poll() is None
        self.trace = sp.Popen([self.gate, 'v', str(self.provider.pid), '2', *self.workers, member],
                              stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
        assert self.line() == [b'READY']

    def held(self):
        fields = self.line()
        assert len(fields) == 7 and fields[:2] == [b'HELD', b'0'], fields
        assert fields[2].decode() in self.workers and int(fields[6]) >= ALLOCATION, fields
        print('held physical volume payload:', self.provider.pid, *[field.decode() for field in fields], flush=True)

    def release(self):
        assert self.trace.poll() is None and self.provider.poll() is None
        self.trace.stdin.write(b'R')
        assert self.line() == [b'RELEASED'] and self.trace.wait(timeout=5) == 0
        self.trace = None

    def close(self):
        if self.trace is not None and self.trace.poll() is None:
            self.trace.communicate(input=b'R', timeout=10)
        super().close()


def run(cli, scratch, require_overlap, primary_blocks, hold_receipt, check_receipt, hold_map, hold_leaf, offset, write_sibling, exhaust_while_pinned, resume_at, zeroout, flush_primary, fault_flush_map, flush_pair, cold_receipts, edit_primary, edit_map_level, pair_mirror, pair_boundary, pending_read, hold_edit_copy, unseeded_primary, first_pair, hold_pair_encoding, hold_pair_map, pair_map_level, pair_map_split, hold_edit_decode, hold_read_decode, hold_payload_assembly, hold_serial_pack, short_flush_map, wide_flush_map, expected_generations, pack_during_sync, encode_during_sync, overflow_during_sync, serial_credit, credit_miss_pack, late_serial, pair_in_flight, early_follower, expired_turn, packed_pair_owner, staged_receipt, cross_leaf_receipt, same_leaf_receipt, interior_read, cross_leaf_map, absent_neighbor, mapped_padding, bottom_flush_width, short_map_occupied, first_follower_during_sync, pair_refused_reads, pair_refused_leader, disjoint_pair_read, short_mirror_map, terminal_hole, late_clean_flush, reserved_history_fault, foreground_history_fault, cold_pair, lone_ready, hosted_payload=False):
    if os.geteuid() != 0:
        raise ValueError("run as root in a disposable Linux guest")
    if not Path("/dev/ublk-control").is_char_device():
        raise ValueError("Linux ublk control is required")
    if list(Path("/sys/class/block").glob("ublkb*")):
        raise ValueError("another ublk device is active")
    clean_env = dict(os.environ)
    clean_env.pop("LD_PRELOAD", None)
    env = dict(clean_env, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="53" * 32)
    pack_then_map = pack_during_sync and pair_boundary is not None
    terminal_reentry = bool(terminal_hole and terminal_hole.startswith('reentry-'))
    row = Path(tempfile.mkdtemp(prefix="standalone-read-progress-", dir=scratch))
    images = [row / "member"]
    if pair_mirror:
        images.append(row / "mirror")
    image = images[0]
    for path in images:
        with path.open("xb") as f:
            f.truncate((16 if exhaust_while_pinned or foreground_history_fault else 256) << 20)
    pool = "qastand" + secrets.token_hex(4)
    volumes = ("primary", "sibling", "guard") if flush_pair else ("primary", "sibling")
    if expired_turn or late_clean_flush or terminal_reentry:
        volumes += ('guard',)
    if disjoint_pair_read:
        volumes += ('witness',)
    wide_volume = 'serial' if flush_pair and wide_flush_map else 'primary'
    if wide_volume == 'serial' or overflow_during_sync:
        volumes += ('serial',)
    if serial_credit:
        volumes += ('queued',)
    if short_map_occupied:
        volumes += ('serial',)
    if pair_in_flight:
        volumes += ('serial', 'queued')
    if lone_ready:
        volumes += ('serial',)
    targets = {volume: f"{pool}/{volume}" for volume in volumes}
    arm, held, release = (row / name for name in ("arm", "held", "release"))
    os.mkfifo(release, 0o600)
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    extra_sync_gate = queued_gate = followup_gate = None
    interposer = row / "stall.so"
    sp.run([
        "cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
        "-o", interposer, Path(__file__).parents[1] / "local-read-progress/stall.c", "-ldl",
    ], check=True, timeout=30, env=clean_env)
    members = []
    owner = first = second = blocker = serial = queued = None
    peers = []
    issue_trace = None
    hosted = None
    full_hole = hold_leaf and offset == ALLOCATION and primary_blocks * BLOCK in (ABSENT_LEAF // 2, ABSENT_LEAF) and not edit_primary

    def trace_requests(path):
        nonlocal issue_trace
        trace = Path('/sys/kernel/tracing/instances') / row.name
        trace.mkdir()
        issue_trace = trace
        (trace / 'events/block/block_rq_issue/enable').write_text('1')
        (trace / 'tracing_on').write_text('1')
        return (Path('/sys/class/block') / path.name / 'dev').read_text().strip().replace(':', ',')

    def issued_requests(dev):
        (issue_trace / 'tracing_on').write_text('0')
        for line in (issue_trace / 'trace').read_text().splitlines():
            fields = line.partition('block_rq_issue: ')[2].split()
            if len(fields) >= 7 and fields[0] == dev and fields[5] == '+' and int(fields[6]):
                yield fields[1], int(fields[4]) * 512, int(fields[6]) * 512

    def ctl(*args):
        return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)

    def ok(*args):
        result = ctl(*args)
        assert result.returncode == 0, (args, result.stderr, result.stdout)
        return result

    def attachments(status=None):
        if status is None:
            result = ctl("pool", "status", pool, "--json")
            if result.returncode != 0:
                return {}
            status = json.loads(result.stdout)
        return {
            attachment["volume"]: Path(attachment["device"])
            for attachment in status.get("block_attachments", [])
            if attachment.get("device")
        }

    def wait_attached(processes, expected):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            assert all(process.poll() is None for process in processes), [
                process.poll() for process in processes
            ]
            found = attachments()
            if set(found) == set(expected) and all(path.is_block_device() for path in found.values()):
                return found
            time.sleep(.025)
        raise AssertionError("standalone sibling attachment deadline expired")

    def attach(owner_env, phase):
        nonlocal owner, peers
        with (row / f"{phase}.owner.log").open("xb") as log:
            owner = sp.Popen([
                cli, "block", "attach", targets["primary"], "--devices", *members,
                "--queue-depth", "8",
            ], env=owner_env, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            assert owner.poll() is None, (row / f"{phase}.owner.log").read_text()
            found = attachments()
            if found.get("primary", Path()).is_block_device():
                break
            time.sleep(.025)
        else:
            raise AssertionError("primary attachment deadline expired")
        peers = []
        for volume in volumes[1:]:
            with (row / f"{phase}.{volume}.log").open("xb") as log:
                peer = sp.Popen([
                    cli, "block", "attach", targets[volume], "--queue-depth", "8",
                ], env=env, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
            peers.append(peer)
            devices = wait_attached((owner, *peers), volumes[:1 + len(peers)])
        return devices

    def stop(devices, status=0, *, request=True):
        nonlocal owner, peers
        if request:
            owner.send_signal(signal.SIGTERM)
        for peer in peers:
            assert peer.wait(timeout=60) == status
        assert owner.wait(timeout=60) == status
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and any(path.exists() for path in devices.values()):
            time.sleep(.025)
        assert not any(path.exists() for path in devices.values())
        owner = None
        peers = []

    def start_actor(label, path, blocks, offset=OFFSET, mode='read'):
        process = sp.Popen([
            sys.executable, __file__, "actor", label, path, str(blocks * BLOCK), str(offset), mode,
        ], env=clean_env, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
        assert select([process.stdout], [], [], 5)[0]
        assert process.stdout.readline() == b"open\n"
        return process

    def start(actor):
        actor.stdin.write(b'g')
        actor.stdin.flush()
        assert select([actor.stdout], [], [], 5)[0]
        assert actor.stdout.readline() == b'issuing\n'

    def check_wide(path):
        for at in wide_offsets:
            expected = bytearray(payload(f'wide-{at}'))
            expected[OFFSET:OFFSET + BLOCK] = payload(f'wide-overwrite-{at}')[:BLOCK]
            direct_check(path, expected, at)
            direct_check(path, bytes(BLOCK), at + ALLOCATION)

    def synced(actor):
        assert select([actor.stdout], [], [], 15)[0]
        assert actor.stdout.readline() == b'synced\n'
        assert actor.wait(timeout=15) == 0

    try:
        if hosted_payload:
            hosted = HostedPayload(cli, row, clean_env)
            hosted.ready(cli)
        for path in images:
            members.append(sp.check_output([
                "losetup", "--find", "--show", path,
            ], text=True, timeout=10).strip())
        member = members[0]
        provider_fault = cold_receipts == 'provider-fault'
        if provider_fault:
            # Instrument only the disposable provider. The CLI, import
            # owner and both kernel queues run without an interposer.
            hosted = PrivateProvider(cli, dict(
                LD_PRELOAD=str(interposer), TIDEFS_TEST_STALL_MEMBER=member,
                TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(held),
                TIDEFS_TEST_STALL_RELEASE=str(release), TIDEFS_TEST_STALL_FAIL_SYNC='1',
                TIDEFS_TEST_COLD_SYNC_LOG=str(row / 'member-syncs')))
            hosted.ready(cli)
        sp.run(["udevadm", "settle", "--timeout=10"], check=True, timeout=12)
        redundancy = ['--redundancy', 'replicated=2'] if pair_mirror else []
        # udev can briefly hold either newly assigned loop node. The pool
        # creator acquires both claims before making any media writes.
        for _ in range(20):
            created = ctl("pool", "create", pool, "--no-mount", *redundancy, "--devices", *members)
            if created.returncode == 0:
                break
            if 'is locked by another holder' not in created.stderr:
                raise AssertionError(created.stderr)
            time.sleep(.1)
        else:
            raise AssertionError(created.stderr)
        for volume in volumes:
            level = (edit_map_level if volume == 'primary' else 0)
            if volume == 'serial' and wide_flush_map:
                level = 4
            elif pair_map_level and volume != 'guard':
                level = pair_map_level
            size = ((1 << (20 + 8 * level)) + BLOCK if level else VOLUME_BYTES)
            if bottom_flush_width and volume == "primary" and level <= 2:
                size = bottom_flush_width * PAIR_BOUNDARIES["outer" if level == 2 else "branch"]
            if pair_boundary and volume == "primary":
                size = max(size, pair_boundary + 2 * ALLOCATION + BLOCK)
            if pair_map_split and volume == 'primary':
                size = max(size, pair_map_split + ALLOCATION + BLOCK)
            ok("volume", "create", targets[volume], "--size", str(size), "--devices", *members)
        devices = attach(env, "seed")
        # With the normal edit in branch zero, four 64 GiB branches need ten
        # descendants below the five-level root. Only four leaves are dirty.
        wide_offsets = [branch * PAIR_BOUNDARIES['outer'] for branch in range(1, 4)] if wide_flush_map else []
        if bottom_flush_width:
            spacing = PAIR_BOUNDARIES['outer' if edit_map_level == 2 else 'branch']
            wide_offsets = [branch * spacing for branch in range(1, bottom_flush_width)]
        for at in wide_offsets:
            direct_write(devices[wide_volume], payload(f'wide-{at}'), at)
        primary_seed = bytes(ALLOCATION) if unseeded_primary else payload('primary')
        shared_prefix = shared_padding_prefix(mapped_padding)
        if mapped_padding:
            primary_seed_at = offset + BLOCK
        else:
            primary_seed_at = pair_boundary - ALLOCATION if pair_boundary else 0
        if pair_boundary:
            # Seed two distinct allocations, with one intervening hole in the same-leaf case.
            hole = BLOCK if same_leaf_receipt else 0
            if absent_neighbor == 'left':
                primary_seed = bytes(ALLOCATION)
            else:
                direct_write(devices['primary'], primary_seed, primary_seed_at)
            right_seed = bytes(ALLOCATION) if absent_neighbor == 'right' else payload('primary-right')
            if absent_neighbor != 'right':
                direct_write(devices['primary'], right_seed, pair_boundary + hole)
            primary_seed += bytes(hole) + right_seed
        full_captured_probe = pending_read in ('full-captured', 'full-captured-partial')
        trace_read = full_captured_probe or pending_read in ('full-empty', 'full-empty-overlay', 'full-mapped-hole')
        empty_map = pending_read in ('empty', 'empty-overlay', 'full-empty', 'full-empty-overlay')
        for volume in volumes:
            if ((volume == 'primary' and (unseeded_primary or empty_map)) or (first_pair and volume != 'guard')
                    or (short_map_occupied and volume == 'serial')):
                direct_check(devices[volume], bytes(ALLOCATION))
                continue
            if volume == 'primary' and mapped_padding:
                for index, (at, data) in enumerate(mapped_padding_allocations(primary_blocks * BLOCK, mapped_padding)):
                    if mapped_padding == 'many-two' and index == 1:
                        middle = at, data
                        continue
                    if at == 0 and (shared_prefix or mapped_padding == 'short-two'):
                        at, data = -BLOCK, shared_prefix or payload('primary')[:2 * BLOCK]
                    direct_write(devices[volume], data, offset + at, sync=not shared_prefix)
                if shared_prefix:
                    flusher = start_actor('primary', devices[volume], 1, mode='flush-clean')
                    start(flusher)
                    synced(flusher)
                    if mapped_padding == 'many-two':
                        at, data = middle
                        direct_write(devices[volume], data, offset + at)
                outside = mapped_padding_outside(primary_blocks * BLOCK, mapped_padding)
                if outside is not None:
                    direct_write(devices[volume], payload('outside-hole')[:BLOCK], offset + outside)
                direct_check(devices[volume], mapped_padding_bytes(primary_blocks * BLOCK, mapped_padding), offset)
                continue
            if volume == 'primary' and pair_boundary:
                direct_check(devices[volume], primary_seed, primary_seed_at)
                continue
            direct_write(devices[volume], payload(volume))
            direct_check(devices[volume], payload(volume))
        if full_captured_probe:
            captured_at = ABSENT_LEAF - 2 * BLOCK
            for at, label in ((captured_at, 'captured-base-left'),
                              (captured_at + ABSENT_LEAF - 2 * BLOCK, 'captured-base-right')):
                data = payload(label)[:2 * BLOCK]
                direct_write(devices['primary'], data, at)
                direct_check(devices['primary'], data, at)
        if pair_map_split:
            direct_write(devices['primary'], payload('primary-right'), pair_map_split)
        wide_pending = pending_read and pending_read.startswith('wide-')
        if wide_pending:
            direct_write(devices['primary'], payload('primary-tail') + payload('primary-tail'), ALLOCATION)
        stop(devices)

        probed_env = dict(
            env,
            LD_PRELOAD=str(interposer),
            TIDEFS_TEST_STALL_MEMBER=str(member),
            TIDEFS_TEST_STALL_ARM=str(arm),
            TIDEFS_TEST_STALL_READY=str(held),
            TIDEFS_TEST_STALL_RELEASE=str(release),
            TIDEFS_TEST_STALL_READ="1",
            TIDEFS_TEST_STALL_READ_MIN=str(ALLOCATION),
        )
        if foreground_history_fault:
            fault_arm = row / 'foreground-arm'
            fault_hit = row / 'foreground-hit'
            fault_again = row / 'foreground-arm-again'
            hit_again = row / 'foreground-hit-again'
            probed_env.update(TIDEFS_QA_FOREGROUND_TRANSFER='1', TIDEFS_TEST_STALL_MANIFEST='history',
                              TIDEFS_TEST_RESERVED_HISTORY_FAULT=str(fault_arm),
                              TIDEFS_TEST_RESERVED_HISTORY_HIT=str(fault_hit),
                              TIDEFS_TEST_RESERVED_HISTORY_FAULT_AGAIN=str(fault_again),
                              TIDEFS_TEST_RESERVED_HISTORY_HIT_AGAIN=str(hit_again))
            devices = attach(probed_env, 'probe')
            sibling = devices['sibling']
            expected = payload('sibling')
            refuse = foreground_history_fault != 'resume'
            fd = os.open(sibling, os.O_RDWR | os.O_DIRECT | os.O_CLOEXEC)
            try:
                with mmap.mmap(-1, ALLOCATION) as buf:
                    for i in range(512):
                        buf[:] = churn_payload(i)
                        before = raw_selector(image)
                        fault_arm.touch(exist_ok=False)
                        if foreground_history_fault == 'exhaust':
                            fault_again.touch(exist_ok=False)
                        try:
                            assert os.pwritev(fd, [buf], 0) == ALLOCATION
                        except OSError as error:
                            assert error.errno == errno.EIO and refuse and fault_hit.exists(), (i, error)
                        else:
                            assert not (refuse and fault_hit.exists()), 'write accepted despite transfer failure'
                            os.fsync(fd)
                            expected = churn_payload(i)
                        finally:
                            fault_arm.unlink(missing_ok=True)
                            fault_again.unlink(missing_ok=True)
                        if fault_hit.exists():
                            assert hit_again.exists() == (foreground_history_fault == 'exhaust')
                            now = raw_selector(image)
                            if refuse:
                                assert now == before, (before, now)
                            else:
                                assert before is not None and now is not None and now.kind in ('full', 'held-full') and now.generation > before.generation, (before, now)
                            break
                    else:
                        raise AssertionError('foreground retirement never read a historical receipt header')
            finally:
                os.close(fd)
            direct_check(sibling, expected)
            stop(devices)
            devices = attach(env, 'reopen')
            direct_check(devices['primary'], payload('primary'))
            direct_check(devices['sibling'], expected)
            direct_check(devices['sibling'], bytes(BLOCK), ALLOCATION)
            stop(devices)
            print(f'foreground retirement {foreground_history_fault} at write {i + 1}; exact reopen', flush=True)
            return
        if pending_read:
            del probed_env['TIDEFS_TEST_STALL_READ']
            devices = attach(probed_env, 'probe')
            if wide_pending:
                max_kb = Path('/sys/class/block') / devices['primary'].name / 'queue/max_sectors_kb'
                assert int(max_kb.read_text()) >= 128, 'carrier cannot submit a 128 KiB read'
            empty_probe = pending_read in ('empty', 'mapped-hole', 'full-empty', 'full-mapped-hole')
            empty_overlay = pending_read in ('empty-overlay', 'full-empty-overlay')
            if empty_probe or empty_overlay:
                blocks = 256 if trace_read else 4 if empty_overlay else 8
                at = ABSENT_LEAF - BLOCK if empty_overlay else ALLOCATION
                mode = 'pending-empty-overlay' if empty_overlay else 'read'
                first = start_actor('primary', devices['primary'], blocks, at, mode)
            elif full_captured_probe:
                blocks, at = ABSENT_LEAF // BLOCK, captured_at
                first = start_actor('primary', devices['primary'], blocks, at, 'pending-' + pending_read)
            elif pending_read == 'known-holes':
                first = start_actor('primary', devices['primary'], 8, ALLOCATION - BLOCK, 'pending-known-holes')
            else:
                blocks, at = (32, BLOCK) if wide_pending else (8, OFFSET)
                first = start_actor('primary', devices['primary'], blocks, at, 'pending-' + pending_read)
            blocker = start_actor('sibling', devices['sibling'], 1, mode='flush-clean')
            arm.touch(exist_ok=False)
            start(blocker)
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and not held.exists() and blocker.poll() is None:
                time.sleep(.01)
            assert held.exists(), 'sibling did not reach a member sync'
            if trace_read:
                queue = Path('/sys/class/block') / devices['primary'].name / 'queue'
                assert int((queue / 'max_sectors_kb').read_text()) * 1024 >= blocks * BLOCK
                dev = trace_requests(devices['primary'])
            start(first)
            overlap = bool(select([first.stdout], [], [], 1.5)[0])
            if overlap:
                assert first.stdout.readline() == b'verified\n'
            assert not select([blocker.stdout], [], [], 0)[0], 'sibling replied before release'
            os.write(gate, b'g')
            synced(blocker)
            if not overlap:
                assert select([first.stdout], [], [], 15)[0]
                assert first.stdout.readline() == b'verified\n'
            assert first.wait(timeout=15) == 0
            if trace_read:
                reads = [(offset, size) for op, offset, size in issued_requests(dev) if op.startswith('R')]
                assert reads == [(at, blocks * BLOCK)], reads
                print(f'ublk read offset and size: {reads}', flush=True)
            if not empty_probe:
                first = start_actor('primary', devices['primary'], 1, mode='flush-clean')
                start(first)
                synced(first)
            stop(devices)
            devices = attach(env, 'reopen')
            expected = bytearray(payload('primary'))
            if empty_probe or empty_overlay:
                if empty_map:
                    expected = bytes(ALLOCATION)
                data = empty_overlay_bytes(blocks * BLOCK) if empty_overlay else bytes(blocks * BLOCK)
                direct_check(devices['primary'], data, at)
            elif full_captured_probe:
                direct_check(devices['primary'], full_captured_bytes(pending_read.endswith('-partial')), at)
                direct_check(devices['primary'], bytes(BLOCK), at + blocks * BLOCK)
            elif pending_read == 'known-holes':
                expected[-BLOCK:] = payload('primary-overwrite')[:BLOCK]
                direct_check(devices['primary'], bytes(7 * BLOCK), ALLOCATION)
            else:
                partial = pending_read.endswith('partial')
                staged = (blocks - int(partial)) * BLOCK
                if wide_pending:
                    expected += payload('primary-tail') + payload('primary-tail')
                expected[at:at + staged] = pending_bytes('primary', blocks * BLOCK, partial)[:staged]
            direct_check(devices['primary'], expected)
            direct_check(devices['sibling'], payload('sibling'))
            stop(devices)
            source = pending_read if trace_read or empty_probe or empty_overlay or pending_read == 'known-holes' else 'staged'
            print(f'{source} read ' + ('overlapped the held sibling sync' if overlap else 'waited'), flush=True)
            print('exact direct bytes after clean reopen', flush=True)
            assert overlap == require_overlap
            return

        if cold_receipts:
            count = row / 'member-syncs'
            fault = provider_fault or cold_receipts in ('fault', 'fault-right')
            del probed_env['TIDEFS_TEST_STALL_READ']
            probed_env['TIDEFS_TEST_COLD_SYNC_LOG'] = str(count)
            if cold_receipts in ('count-right', 'fault-right'):
                probed_env['TIDEFS_TEST_STALL_MEMBER'] = members[1]
            if fault:
                probed_env['TIDEFS_TEST_STALL_FAIL_SYNC'] = '1'
            else:
                del probed_env['TIDEFS_TEST_STALL_RELEASE']
            devices = attach(env if provider_fault else probed_env, 'probe')

            def live(access):
                # The control endpoint can explicitly defer a snapshot
                # during an owner turn. Never accept a different owner or
                # retry a returned snapshot with the wrong state.
                until = time.monotonic() + 5
                while True:
                    result = ctl('pool', 'status', pool, '--json')
                    status = json.loads(result.stdout)
                    if result.returncode == 0:
                        break
                    assert status.get('kind') == 'owner_busy' and time.monotonic() < until, status
                    assert owner.poll() is None
                    time.sleep(.025)
                assert status['pid'] == owner.pid and status['access'] == access, status
                assert hosted.provider.poll() is None and all(p.poll() is None for p in peers)
                assert status['host_io']['provider_pid'] == hosted.provider.pid
                assert not status['host_io']['lost'] and attachments(status) == devices
                return status['host_io']

            if provider_fault:
                initial = live('ReadWrite')['lanes']['barrier']['terminal']
            mode = 'flush-fenced' if fault else 'flush'
            first = start_actor('primary', devices['primary'], 1, mode=mode)
            before = [max(pool_root_generations(path)) for path in images]
            arm.touch(exist_ok=False)
            start(first)
            if fault:
                deadline = time.monotonic() + 5
                while not held.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                if provider_fault and not held.exists():
                    current = live('ReadWrite')['lanes']['barrier']['terminal']
                    raise AssertionError(f'provider missed FLUSH: barrier terminals {initial} -> {current}')
                assert held.exists(), 'first member sync did not run'
                if provider_fault:
                    assert live('ReadWrite')['selecting'], 'not the checkpoint barrier'
                assert not select([first.stdout], [], [], .10)[0], 'early FLUSH reply'
                os.write(gate, b'e')
                assert select([first.stdout], [], [], 15)[0]
                assert first.stdout.readline() == b'refused\n'
                first.stdin.write(b'g')
                assert select([first.stdout], [], [], 15)[0]
                assert first.stdout.readline() == b'fenced\n'
                assert first.wait(timeout=15) == 0
                if provider_fault:
                    deadline = time.monotonic() + 5
                    while 'standalone Pool retirement stopped:' not in (row / 'probe.owner.log').read_text():
                        assert owner.poll() is None and time.monotonic() < deadline, 'owner did not quiesce'
                        time.sleep(.025)
                    assert not live('ReopenRequired')['selecting']
                    check_fenced_sibling(devices['sibling'])
                    live('ReopenRequired')
                    assert count.read_bytes() == b's', 'unexpected member barrier after failure'
                    print('failed provider barrier: both FLUSHes and sibling READ/WRITE returned EIO; both disks live', flush=True)
                else:
                    assert before == [max(pool_root_generations(path)) for path in images], 'uncertain marker selected a root'
                    print('reservation sync gave EIO, retry stayed fenced, no successor was appended', flush=True)
            else:
                synced(first)
                assert [max(pool_root_generations(path)) for path in images] == [n + 1 for n in before]
            print('first dirty FLUSH member syncs:', count.stat().st_size, flush=True)
            arm.unlink()
            if provider_fault:
                # Now remove the actual provider. Do not send the owner a
                # stop signal: HUP must still stop both kernel queues.
                hosted.provider.kill()
                assert hosted.provider.wait(timeout=10) == -signal.SIGKILL
            stop(devices, status=int(fault), request=not provider_fault)
            if provider_fault:
                print('provider loss stopped both disks without an owner signal', flush=True)
            devices = attach(env, 'reopen')
            expected = bytearray(primary_seed)
            if not fault:
                expected[OFFSET:OFFSET + BLOCK] = payload('primary-overwrite')[:BLOCK]
            direct_check(devices['primary'], expected)
            direct_check(devices['sibling'], payload('sibling'))
            if provider_fault:
                direct_check(devices['sibling'], bytes(BLOCK), ALLOCATION)
                # Surviving the first read is not enough. Publish a distinct
                # successor, then prove it did not include either failed edit.
                resumed = payload('sibling-recovered')[:BLOCK]
                direct_write(devices['sibling'], resumed, ALLOCATION + BLOCK)
                stop(devices)
                devices = attach(env, 'recovered')
                direct_check(devices['primary'], expected)
                direct_check(devices['sibling'], payload('sibling'))
                direct_check(devices['sibling'], bytes(BLOCK) + resumed, ALLOCATION)
                print('new sibling FLUSH survived a second attach without either refused edit', flush=True)
            stop(devices)
            print('both named volumes reopened byte-exact', flush=True)
            return

        if flush_pair:
            del probed_env['TIDEFS_TEST_STALL_READ']  # Hold the clean member sync, not a read.
            sync_arm, sync_held, sync_gate = arm, held, gate
            if cold_pair:
                # Give the clean guard its own sync gate. The main gate
                # matches only a reservation marker on the first member.
                sync_arm, sync_held, sync_release = (row / f'sync-{name}' for name in ('arm', 'held', 'release'))
                os.mkfifo(sync_release, 0o600)
                sync_gate = extra_sync_gate = os.open(sync_release, os.O_RDWR | os.O_NONBLOCK)
                probed_env.update(TIDEFS_TEST_SYNC_FOLLOWUP='1', TIDEFS_TEST_SYNC_ARM=str(sync_arm),
                                  TIDEFS_TEST_SYNC_READY=str(sync_held), TIDEFS_TEST_SYNC_RELEASE=str(sync_release),
                                  TIDEFS_TEST_STALL_CEILING_APPEND='1', TIDEFS_TEST_STALL_FAIL_SYNC='1')
            if hold_pair_map:
                kept_side = ('sibling' if pair_refused_leader else
                             'primary-right' if pair_mirror and pair_map_split else 'primary')
                allocation, _ = allocation_positions(image, payload(kept_side))
                node, _ = map_positions(image, allocation, pair_map_level, bottom=True)
                node_offset = row / 'pair-map-offset'
                node_offset.write_text(str(node))
                sync_arm, sync_held, sync_release = (row / f'sync-{name}' for name in ('arm', 'held', 'release'))
                os.mkfifo(sync_release, 0o600)
                sync_gate = extra_sync_gate = os.open(sync_release, os.O_RDWR | os.O_NONBLOCK)
                probed_env.update(TIDEFS_TEST_SYNC_ARM=str(sync_arm),
                                  TIDEFS_TEST_SYNC_READY=str(sync_held),
                                  TIDEFS_TEST_SYNC_RELEASE=str(sync_release),
                                  TIDEFS_TEST_STALL_MANIFEST='volume-map',
                                  TIDEFS_TEST_STALL_MAP_OFFSET=str(node_offset))
                if pair_refused_reads:
                    damaged_side = 'primary' if pair_refused_leader else 'sibling'
                    damaged_allocation, _ = allocation_positions(image, payload(damaged_side))
                    damaged_node, _ = map_positions(image, damaged_allocation, pair_map_level, bottom=True)
                    damage_at = damaged_node + 14
                    read_log = row / 'healthy-map-reads'
                    probed_env['TIDEFS_TEST_VOLUME_NODE_READS'] = str(read_log)

                    def damage_pair_map():
                        with Path(member).open('r+b', buffering=0) as backing:
                            original = os.pread(backing.fileno(), 1, damage_at)
                            assert len(original) == 1
                            assert os.pwrite(backing.fileno(), bytes([original[0] ^ 1]), damage_at) == 1
                            os.fsync(backing.fileno())
                            return original
                if pair_mirror:
                    # The receipt can direct the guarded read to either copy.
                    peer_allocation, _ = allocation_positions(images[1], payload(kept_side))
                    peer_node, _ = map_positions(images[1], peer_allocation, pair_map_level, bottom=True)
                    peer_offset = row / 'pair-map-peer-offset'
                    peer_offset.write_text(str(peer_node))
                    probed_env.update(TIDEFS_TEST_STALL_MAP_PEER=members[1],
                                      TIDEFS_TEST_STALL_MAP_PEER_OFFSET=str(peer_offset))
                    if short_mirror_map:
                        short_peer = row / 'short-peer-map'
                        probed_env['TIDEFS_TEST_SHORT_PEER_MAP'] = str(short_peer)
            if disjoint_pair_read:
                allocation, _ = allocation_positions(image, payload('guard'))
                node, _ = map_positions(image, allocation, bottom=True)
                other_offset = row / 'disjoint-offset'
                other_offset.write_text(str(node))
                other_arm, other_held, other_release = (row / f'disjoint-{n}' for n in ('arm', 'held', 'release'))
                os.mkfifo(other_release, 0o600)
                followup_gate = os.open(other_release, os.O_RDWR | os.O_NONBLOCK)
                probed_env.update(TIDEFS_TEST_DISJOINT_OFFSET=str(other_offset),
                                  TIDEFS_TEST_DISJOINT_ARM=str(other_arm), TIDEFS_TEST_DISJOINT_READY=str(other_held),
                                  TIDEFS_TEST_DISJOINT_RELEASE=str(other_release))
            if pair_in_flight:
                next_arm, next_held, next_release = (row / f'followup-{n}' for n in ('arm', 'held', 'release'))
                os.mkfifo(next_release, 0o600)
                followup_gate = os.open(next_release, os.O_RDWR | os.O_NONBLOCK)
                probed_env.update(TIDEFS_TEST_SYNC_FOLLOWUP='1', TIDEFS_TEST_SYNC_ARM=str(next_arm),
                                  TIDEFS_TEST_SYNC_READY=str(next_held), TIDEFS_TEST_SYNC_RELEASE=str(next_release))
            if lone_ready:
                next_arm, next_held, next_release = (row / f'followup-{n}' for n in ('arm', 'held', 'release'))
                os.mkfifo(next_release, 0o600)
                followup_gate = os.open(next_release, os.O_RDWR | os.O_NONBLOCK)
                probed_env.update(TIDEFS_TEST_SYNC_DISJOINT='1', TIDEFS_TEST_DISJOINT_ARM=str(next_arm),
                                  TIDEFS_TEST_DISJOINT_READY=str(next_held), TIDEFS_TEST_DISJOINT_RELEASE=str(next_release),
                                  TIDEFS_QA_PACKED_PAIR=str(row))
            if hold_pair_encoding or encode_during_sync or overflow_during_sync or pair_in_flight or lone_ready:
                encoding = row / 'encoding'
                encoding.mkdir()
                os.mkfifo(encoding / 'release', 0o600)
                if serial_credit:
                    os.mkfifo(encoding / 'release.queued', 0o600)
                    queued_gate = os.open(encoding / 'release.queued', os.O_RDWR | os.O_NONBLOCK)
                probed_env['TIDEFS_QA_VOLUME_PREPARE'] = str(encoding)
            if packed_pair_owner:
                probed_env['TIDEFS_QA_PACKED_PAIR'] = str(row)
            marker_fault = cold_pair == 'fault'
            fault = flush_pair != 'success' or marker_fault
            fault_both = pair_mirror and flush_pair == 'fault'
            peer_failure = row / 'peer-selector-refused'
            failure = row / 'selector-refused'
            if fault and not marker_fault:
                probed_env.update(TIDEFS_TEST_SELECTOR_WRITE_ERROR_MARKER=str(failure),
                                  TIDEFS_TEST_FAIL_BEFORE_SELECTOR='1')
            if fault_both:
                probed_env.update(TIDEFS_TEST_SELECTOR_WRITE_ERROR_PEER=members[1],
                                  TIDEFS_TEST_SELECTOR_WRITE_ERROR_PEER_MARKER=str(peer_failure))
            devices = attach(probed_env, 'probe')
            # Warm the reservation without rewriting the exact disjoint map.
            warm = 'witness' if disjoint_pair_read else 'guard'
            if not cold_pair:
                direct_write(devices[warm], payload(warm))
            mode = 'flush-fenced' if fault else 'flush'
            first = start_actor('primary', devices['primary'], 1,
                                mode='flush-fault' if pair_refused_leader else mode)
            if pair_map_split:
                direct_write(devices['primary'], payload('primary-right-overwrite')[:BLOCK],
                             pair_map_split, sync=False)
            second = start_actor('sibling', devices['sibling'], 1,
                                 mode='flush-fault' if pair_refused_reads and not pair_refused_leader else mode)
            if wide_offsets or overflow_during_sync or pair_in_flight or lone_ready:
                serial = start_actor('serial', devices['serial'], 1, mode='flush')
                for at in wide_offsets:
                    direct_write(devices['serial'], payload(f'wide-overwrite-{at}')[:BLOCK], at + OFFSET, sync=False)
            if serial_credit or pair_in_flight:
                queued = start_actor('queued', devices['queued'], 1, mode='flush')
            blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
            before = [max(pool_root_generations(path)) for path in images]
            assert len(set(before)) == 1, before
            sync_arm.touch(exist_ok=False)
            start(blocker)
            deadline = time.monotonic() + 5
            while not sync_held.exists() and time.monotonic() < deadline:
                time.sleep(.01)
            assert sync_held.exists(), 'clean guard FLUSH did not hold the owner'
            if encode_during_sync or overflow_during_sync or pair_in_flight:
                (encoding / 'arm').touch(exist_ok=False)
            start(first)
            if packed_pair_owner or lone_ready:
                deadline = time.monotonic() + 5
                while not (row / 'leader-packed').exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert (row / 'leader-packed').is_file(), 'leader did not reach the owner wait'
            if serial and not (overflow_during_sync or pair_in_flight or lone_ready):
                assert not select([first.stdout], [], [], .15)[0], 'early primary FLUSH reply'
                start(serial)
                assert not select([serial.stdout], [], [], .15)[0], 'early wide FLUSH reply'
            if not lone_ready:
                start(second)
            assert not select([first.stdout, second.stdout], [], [], .25)[0], 'early FLUSH reply'
            if packed_pair_owner:
                deadline = time.monotonic() + 5
                while not (row / 'follower-offered').exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert (row / 'follower-offered').is_file(), 'follower did not offer before sync release'
                packs = [(row / name).read_text() for name in ('leader-packed', 'follower-offered')]
                packed = packed_pair_owner != 'late-pack'
                assert packs == (['true'] * 2 if packed else ['false'] * 2), packs
                assert [max(pool_root_generations(path)) for path in images] == before
                print('both ready packs ' + ('completed' if packed else 'waited') + ' during held member sync', flush=True)
            if overflow_during_sync:
                deadline = time.monotonic() + 5
                while not (encoding / 'paired').exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert (encoding / 'paired').exists(), 'pair did not fill its slot'
                start(serial)
            if first_follower_during_sync:
                offers = encoding / 'offers'
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline and (not offers.exists() or offers.stat().st_size != 2):
                    time.sleep(.01)
                assert offers.exists() and offers.read_bytes() == b'oo', 'both requests must reach the ready slot'
            if encode_during_sync or overflow_during_sync:
                fd = extra_sync_gate = os.open(encoding / 'release', os.O_RDWR | os.O_NONBLOCK)
                deadline = time.monotonic() + 1.5
                while not (encoding / 'held').exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                overlap = (encoding / 'held').exists()
                if serial_credit:
                    assert overlap, 'first serial request did not reach early packing'
                    if not late_serial:
                        (encoding / 'arm.queued').touch(exist_ok=False)
                        start(queued)
                        deadline = time.monotonic() + 1.5
                        while not (encoding / 'held.queued').exists() and time.monotonic() < deadline:
                            time.sleep(.01)
                        queued_overlap = (encoding / 'held.queued').exists()
                        assert not select([queued.stdout], [], [], 0)[0], 'early queued reply'
                        assert queued_overlap == (not (require_overlap or credit_miss_pack)), 'unexpected early serial permit count'
                        print('second serial FLUSH packing ' + ('overlapped the held sync' if queued_overlap else 'waited'), flush=True)
                if overlap and not credit_miss_pack:
                    os.write(fd, b'g')
                pending = (first, second, blocker, serial) if overflow_during_sync else (first, second, blocker)
                assert not select([actor.stdout for actor in pending], [], [], .25)[0], 'early FLUSH reply'
                assert [max(pool_root_generations(path)) for path in images] == before, 'selected during held sync'
            if pair_in_flight:
                extra_sync_gate = os.open(encoding / 'release', os.O_RDWR | os.O_NONBLOCK)
                if early_follower:
                    deadline = time.monotonic() + 1.5
                    while not (encoding / 'held').exists() and time.monotonic() < deadline:
                        time.sleep(.01)
                    early = (encoding / 'held').exists()
                    assert early == (early_follower == 'overlap'), 'wrong follower packing timing'
                    assert [max(pool_root_generations(path)) for path in images] == before
                    print('follower packing ' + ('overlapped the held sync' if early else 'waited'), flush=True)
            if hold_pair_encoding:
                (encoding / 'arm').touch(exist_ok=False)
            if pair_refused_leader:
                # The leader's map is read first. Damage it after staging, before either read.
                original = damage_pair_map()
            if hold_pair_map or cold_pair:
                arm.touch(exist_ok=False)
            os.write(sync_gate, b'g')
            if hold_pair_map or cold_pair:
                os.close(sync_gate)
                extra_sync_gate = None
            synced(blocker)
            if cold_pair:
                deadline = time.monotonic() + 5
                while not held.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert held.exists(), 'did not reach the exact cold receipt reservation append'
                assert not select([first.stdout, second.stdout], [], [], 0)[0], 'pair replied before reservation'
                assert [max(pool_root_generations(path)) for path in images] == before
                os.write(gate, b'e' if marker_fault else b'g')
                print('held the first receipt reservation before either FLUSH replied or selected', flush=True)
            if encode_during_sync or overflow_during_sync:
                if not overlap:
                    deadline = time.monotonic() + 5
                    while not (encoding / 'held').exists() and time.monotonic() < deadline:
                        time.sleep(.01)
                    assert (encoding / 'held').exists(), 'pair did not encode after sync release'
                    os.write(fd, b'g')
                if not credit_miss_pack:
                    os.close(fd)
                    extra_sync_gate = None
                stage = ('third FLUSH packing' if overflow_during_sync else
                         'first follower packing' if first_follower_during_sync else
                         'first FLUSH encoding' if first_pair else 'mirror leader packing')
                print(stage + (' overlapped the held member sync' if overlap else ' waited'), flush=True)
                if serial_credit:
                    if late_serial:
                        synced(first)
                        synced(second)
                        assert [max(pool_root_generations(path)) for path in images] == [n + 1 for n in before]
                        assert not select([serial.stdout], [], [], 0)[0], 'permit holder replied early'
                        (encoding / 'arm.queued').touch(exist_ok=False)
                        start(queued)
                    deadline = time.monotonic() + 5
                    while not (encoding / 'held.queued').exists() and time.monotonic() < deadline:
                        time.sleep(.01)
                    assert (encoding / 'held.queued').exists(), 'queued FLUSH never packed'
                    if credit_miss_pack:
                        # Keep the first permit occupied during the second hold.
                        blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
                        start(blocker)
                        detached = bool(select([blocker.stdout], [], [], 1.5)[0])
                        assert not select([serial.stdout, queued.stdout], [], [], 0)[0], 'serial FLUSH replied early'
                        assert detached == (credit_miss_pack == 'detached'), 'wrong owner use after permit miss'
                        stage = 'packing after immediate admission' if late_serial else 'packing after permit miss'
                        print(stage + (' released the owner' if detached else ' kept the owner'), flush=True)
                    os.write(queued_gate, b'g')
                    os.close(queued_gate)
                    queued_gate = None
                    if credit_miss_pack:
                        synced(blocker)
                        os.write(fd, b'g')
                        os.close(fd)
                        extra_sync_gate = None
                else:
                    assert overlap == require_overlap
            if pair_in_flight:
                deadline = time.monotonic() + 5
                while not (encoding / 'held').exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert (encoding / 'held').exists(), 'first pair did not reach follower packing'
                offers = encoding / 'offers'
                assert offers.read_bytes() == b'oo', 'first pair was not joined'
                leader_first = pair_in_flight == 'leader-first'
                if leader_first:
                    synced(first)
                else:
                    assert not select([first.stdout], [], [], .25)[0], 'leader bypassed the held follower'
                assert not select([second.stdout], [], [], 0)[0], 'follower replied during packing hold'
                selected = int(leader_first)
                assert [max(pool_root_generations(path)) for path in images] == [n + selected for n in before]
                print('leader FLUSH ' + ('selected during' if leader_first else 'waited behind')
                      + ' the held follower pack', flush=True)
                next_arm.touch(exist_ok=False)
                blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
                start(blocker)
                deadline = time.monotonic() + 5
                while not next_held.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert next_held.exists(), 'second unrelated sync did not hold the owner'
                start(serial)
                start(queued)
                deadline = time.monotonic() + 5
                while offers.stat().st_size != 4 and time.monotonic() < deadline:
                    time.sleep(.01)
                assert offers.read_bytes() == b'oooo', 'late requests did not both reach the ready slot'
                os.write(followup_gate, b'g')
                os.close(followup_gate)
                followup_gate = None
                synced(blocker)
                synced(serial)
                synced(queued)
                pending = [second.stdout] if leader_first else [first.stdout, second.stdout]
                assert not select(pending, [], [], 0)[0], 'unexpected reply during packing hold'
                later = 1 if pair_in_flight == 'paired' else 2
                assert [max(pool_root_generations(path)) for path in images] == [n + later + selected for n in before]
                print(f'later FLUSHes completed in {later} publication(s) while the first pair was held', flush=True)
                os.write(extra_sync_gate, b'g')
                os.close(extra_sync_gate)
                extra_sync_gate = None
            if lone_ready:
                deadline = time.monotonic() + 5
                while not held.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert held.exists(), 'lone FLUSH did not hold the exact predecessor'
                assert not select([first.stdout], [], [], 0)[0], 'lone FLUSH replied early'
                assert [max(pool_root_generations(path)) for path in images] == before
                next_arm.touch(exist_ok=False)
                blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
                start(blocker)
                deadline = time.monotonic() + 5
                while not next_held.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert next_held.exists(), 'second guard did not enter the member barrier'
                (row / 'leader-packed').unlink()
                start(second)
                offers = encoding / 'offers'
                deadline = time.monotonic() + 5
                while offers.stat().st_size != 2 and time.monotonic() < deadline:
                    time.sleep(.01)
                assert offers.read_bytes() == b'oo', 'later leader did not reach admission'
                start(serial)
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline and (offers.stat().st_size != 3
                        or (lone_ready == 'paired' and not (row / 'follower-offered').exists())):
                    time.sleep(.01)
                assert offers.read_bytes() == b'ooo', 'later follower did not reach admission'
                assert (row / 'follower-offered').exists() == (lone_ready == 'paired')
                assert [max(pool_root_generations(path)) for path in images] == before
                assert not select([first.stdout, second.stdout, serial.stdout], [], [], 0)[0]
                os.write(followup_gate, b'g')
                os.close(followup_gate)
                followup_gate = None
                for actor in (blocker, second, serial):
                    synced(actor)
                assert not select([first.stdout], [], [], 0)[0], 'lone FLUSH replied before map release'
                later = 1 if lone_ready == 'paired' else 2
                assert [max(pool_root_generations(path)) for path in images] == [n + later for n in before]
                print(f'two later FLUSHes selected {later} publication(s) during the lone predecessor read', flush=True)
                os.write(gate, b'g')
            elif hold_pair_map:
                deadline = time.monotonic() + 5
                while not held.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert held.exists(), 'pair did not read the exact requested map'
                guard_export = 'guard'
                if disjoint_pair_read:
                    other_arm.touch(exist_ok=False)
                    reader = start_actor('guard', devices['guard'], 1)
                    start(reader)
                    deadline = time.monotonic() + 5
                    while not other_held.exists() and time.monotonic() < deadline:
                        time.sleep(.01)
                    assert other_held.exists(), 'disjoint export did not read its exact map'
                    assert not select([reader.stdout], [], [], 0)[0], 'disjoint read replied early'
                    guard_export = 'witness'
                blocker = start_actor(guard_export, devices[guard_export], 1, mode='flush-clean')
                start(blocker)
                overlap = bool(select([blocker.stdout], [], [], 1.5)[0])
                if disjoint_pair_read:
                    assert overlap == (disjoint_pair_read == 'shared-pin'), 'unexpected owner during disjoint hold'
                    if overlap:
                        synced(blocker)
                    os.write(followup_gate, b'g')
                    os.close(followup_gate)
                    followup_gate = None
                    assert select([reader.stdout], [], [], 5)[0]
                    assert reader.stdout.readline() == b'verified\n'
                    assert reader.wait(timeout=5) == 0
                    print('disjoint map read ' + ('released' if overlap else 'held') + ' the Pool owner', flush=True)
                assert not select([first.stdout, second.stdout], [], [], 0)[0], 'pair replied before map release'
                assert [max(pool_root_generations(path)) for path in images] == before, 'pair selected before map release'
                if pair_refused_reads and not pair_refused_leader:
                    original = damage_pair_map()
                if overlap and not disjoint_pair_read:
                    synced(blocker)
                os.write(gate, b'g')
                if not overlap:
                    synced(blocker)
                print('unrelated clean FLUSH ' + ('overlapped the held map read' if overlap else 'waited'), flush=True)
                assert overlap == (disjoint_pair_read == 'shared-pin' if disjoint_pair_read else require_overlap)
            if hold_pair_encoding:
                deadline = time.monotonic() + 5
                while not (encoding / 'claimed').exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert (encoding / 'claimed').exists(), 'pair did not reach the preparation gate'
                fd = os.open(encoding / 'release', os.O_RDWR | os.O_NONBLOCK)
                try:
                    deadline = time.monotonic() + 5
                    while not (encoding / 'held').exists() and time.monotonic() < deadline:
                        time.sleep(.01)
                    assert (encoding / 'held').exists(), 'pair encoder did not reach the gate'
                    blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
                    start(blocker)
                    overlap = bool(select([blocker.stdout], [], [], 1.5)[0])
                    assert not select([first.stdout, second.stdout], [], [], 0)[0], 'pair replied before release'
                    assert [max(pool_root_generations(path)) for path in images] == before, 'pair selected before release'
                    if overlap:
                        synced(blocker)
                    os.write(fd, b'g')
                    if not overlap:
                        synced(blocker)
                    print('third export FLUSH ' + ('overlapped the pair encoder' if overlap else 'waited'), flush=True)
                    assert overlap == require_overlap
                finally:
                    os.close(fd)
            if pair_refused_reads:
                healthy, damaged = (second, first) if pair_refused_leader else (first, second)
                role = 'follower' if pair_refused_leader else 'leader'
                synced(healthy)
                assert select([damaged.stdout], [], [], 15)[0]
                assert damaged.stdout.readline() == b'refused\n', 'damaged request did not independently return EIO'
                assert max(pool_root_generations(image)) == before[0] + 1, 'only the healthy side may select before retry'
                reads = read_log.read_bytes()
                assert reads == b'r' * pair_refused_reads, reads
                print(f'clean pair refusal published only the {role}; exact {role} map reads: {len(reads)}', flush=True)
                with Path(member).open('r+b', buffering=0) as backing:
                    assert os.pwrite(backing.fileno(), original, damage_at) == 1
                    os.fsync(backing.fileno())
                damaged.stdin.write(b'g')
                damaged.stdin.flush()
                synced(damaged)
                print('repaired request retried on its original descriptor', flush=True)
            elif fault:
                for actor in (first, second):
                    assert select([actor.stdout], [], [], 15)[0]
                    assert actor.stdout.readline() == b'refused\n'
                if not marker_fault:
                    assert failure.is_file(), 'did not fail the first normal selector write'
                if fault_both:
                    assert peer_failure.is_file(), 'did not fail selection on the peer'
                for actor in (first, second):
                    actor.stdin.write(b'g')
                    assert select([actor.stdout], [], [], 15)[0]
                    assert actor.stdout.readline() == b'fenced\n'
                    assert actor.wait(timeout=15) == 0
                print('both FLUSHes got EIO and both retries stayed fenced', flush=True)
            else:
                if lone_ready:
                    synced(first)
                elif not late_serial:
                    for actor in (second,) if pair_in_flight == 'leader-first' else (first, second):
                        synced(actor)
                if not (pair_in_flight or lone_ready):
                    if serial:
                        synced(serial)
                    if queued:
                        synced(queued)
            if short_mirror_map:
                assert short_peer.is_file(), 'did not shorten the exact peer node read'
                print('a short peer map read fell back to the guarded mirror', flush=True)
            if packed_pair_owner:
                released = (row / 'owner-released').exists()
                assert released == (packed_pair_owner != 'keep'), 'unexpected packed-pair owner handoff'
                print('packed pair ' + ('released and reacquired the owner' if released else 'kept the owner'), flush=True)
            published = [sorted(n for n in pool_root_generations(path) if n > previous)
                         for path, previous in zip(images, before)]
            print('Pool generations written by ready requests, per member:', published, flush=True)
            stop(devices, status=int(fault))
            devices = attach(env, 'reopen')
            def check_pair(successor):
                for volume in volumes:
                    expected = bytearray(ALLOCATION if first_pair and volume != 'guard' else payload(volume))
                    if successor and (volume in ('primary', 'sibling')
                                      or (volume == 'serial' and serial is not None)
                                      or (volume == 'queued' and queued is not None)):
                        expected[OFFSET:OFFSET + BLOCK] = payload(f'{volume}-overwrite')[:BLOCK]
                    direct_check(devices[volume], expected)
                if serial:
                    check_wide(devices['serial'])
                if pair_map_split:
                    expected = bytearray(payload('primary-right'))
                    if successor:
                        expected[:BLOCK] = payload('primary-right-overwrite')[:BLOCK]
                    direct_check(devices['primary'], expected, pair_map_split)
                    direct_check(devices['primary'], bytes(BLOCK), pair_map_split + ALLOCATION)

            if flush_pair == 'fault-one':
                # Selection on one member may be enough for recovery to
                # finish a verified mirror publication. Never accept a mix.
                try:
                    check_pair(False)
                except AssertionError:
                    check_pair(True)
                    print('one-member fault recovered the complete successor', flush=True)
                else:
                    print('one-member fault recovered the complete predecessor', flush=True)
            else:
                check_pair(not fault)
            stop(devices)
            if serial:
                print(f'all {len(volumes)} named volumes reopened byte-exact', flush=True)
                if lone_ready:
                    steps = later + 1
                elif pair_in_flight:
                    steps = later + 1 + selected
                else:
                    steps = 3 if serial_credit else 2 if overflow_during_sync else expected_generations
                assert published == [list(range(previous + 1, previous + steps + 1)) for previous in before]
                return
            print(f'all {len(volumes)} named volumes reopened byte-exact', flush=True)
            steps = 0 if marker_fault else 2 if cold_pair == 'serial' else (expected_generations or (2 if pair_refused_reads else 1))
            assert published == [list(range(previous + 1, previous + steps + 1)) for previous in before]
            return

        if hold_receipt or check_receipt or hold_map or hold_leaf or hold_payload_assembly or short_flush_map or pack_then_map:
            seeded = payload('primary-right' if pair_boundary and absent_neighbor != 'right' else 'primary')
            if bottom_flush_width:
                seeded = payload(f'wide-{wide_offsets[-1]}')
            if mapped_padding:
                rows = list(mapped_padding_allocations(primary_blocks * BLOCK, mapped_padding))
                seeded = (shared_prefix + b''.join(data for _, data in rows[1:])
                          if shared_prefix else rows[-1][1])
                if mapped_padding == 'many-two':
                    first_payload = shared_prefix + rows[-1][1]
                    first_allocation, first_receipt = allocation_positions(image, first_payload)
                    seeded = rows[1][1]
                elif mapped_padding == 'short-two':
                    first_allocation, first_receipt = allocation_positions(image, payload('primary')[:2 * BLOCK])
                elif mapped_padding in ('cross-many-two', 'cross-short'):
                    first_payload = shared_prefix + rows[1][1]
                    first_allocation, first_receipt = allocation_positions(image, first_payload)
                    seeded = rows[-1][1]
            allocation, receipt = allocation_positions(image, seeded)
        if hold_receipt:
            receipt_offset = row / 'receipt-offset'
            receipt_offset.write_text(str(receipt))
            probed_env.update(TIDEFS_TEST_STALL_MANIFEST='receipt',
                              TIDEFS_TEST_STALL_RECEIPT_OFFSET=str(receipt_offset))
        held_read = 'allocation receipt' if hold_receipt else 'payload'
        if hold_map or hold_leaf or short_flush_map or pack_then_map:
            map_at, leaf_at = map_positions(image, allocation, edit_map_level, leaf_only=hold_leaf and bool(pair_boundary),
                                            bottom=bool(interior_read or (flush_primary and edit_map_level != 0)))
            node = leaf_at if hold_leaf else map_at
            node_offset = row / 'node-offset'
            node_offset.write_text(str(node))
            probed_env.update(TIDEFS_TEST_STALL_MANIFEST='volume-leaf' if hold_leaf else 'volume-map',
                              TIDEFS_TEST_STALL_MAP_OFFSET=str(node_offset))
            if pair_mirror:
                peer_allocation, _ = allocation_positions(images[1], seeded)
                peer_map, peer_leaf = map_positions(images[1], peer_allocation, edit_map_level,
                                                    leaf_only=hold_leaf, bottom=bool(interior_read or flush_primary))
                peer_node = peer_leaf if hold_leaf else peer_map
                peer_offset = row / 'serial-node-peer-offset'
                peer_offset.write_text(str(peer_node))
                probed_env.update(TIDEFS_TEST_STALL_MAP_PEER=members[1],
                                  TIDEFS_TEST_STALL_MAP_PEER_OFFSET=str(peer_offset))
                if short_mirror_map:
                    short_peer = row / 'short-peer-map'
                    probed_env['TIDEFS_TEST_SHORT_PEER_MAP'] = str(short_peer)
            held_read = ('second volume leaf' if pair_boundary and hold_leaf else 'volume leaf' if hold_leaf
                         else 'bottom volume map' if interior_read or (flush_primary and edit_map_level) else 'volume map')
        if hold_edit_copy or unseeded_primary or hold_serial_pack:
            if pack_then_map:
                probed_env['TIDEFS_QA_VOLUME_PREPARE'] = str(row)
            elif short_flush_map:
                probed_env.update(TIDEFS_QA_VOLUME_PREPARE=str(row),
                                  TIDEFS_TEST_STALL_ARM=str(row / 'short-map-arm'),
                                  TIDEFS_TEST_SHORT_MAP_MARKER=str(row / 'short-map'))
            else:
                probed_env = dict(env, TIDEFS_QA_VOLUME_PREPARE=str(row))
            held_read = ('admitted edit copy' if hold_edit_copy else 'dirty leaf packing' if hold_serial_pack
                         else 'first volume-root encoding')
        if pack_during_sync:
            # Keep the actual member barrier and the private hash on separate gates.
            sync = row / 'sync'
            sync.mkdir()
            os.mkfifo(sync / 'release', 0o600)
            extra_sync_gate = os.open(sync / 'release', os.O_RDWR | os.O_NONBLOCK)
            probed_env.update(LD_PRELOAD=str(interposer), TIDEFS_TEST_STALL_MEMBER=str(member),
                              TIDEFS_TEST_STALL_ARM=str(sync / 'arm'),
                              TIDEFS_TEST_STALL_READY=str(sync / 'held'),
                              TIDEFS_TEST_STALL_RELEASE=str(sync / 'release'))
            if pack_then_map:
                map_gate = row / 'map'
                map_gate.mkdir()
                os.mkfifo(map_gate / 'release', 0o600)
                followup_gate = os.open(map_gate / 'release', os.O_RDWR | os.O_NONBLOCK)
                probed_env.update(TIDEFS_TEST_SYNC_ARM=str(sync / 'arm'),
                                  TIDEFS_TEST_SYNC_READY=str(sync / 'held'),
                                  TIDEFS_TEST_SYNC_RELEASE=str(sync / 'release'),
                                  TIDEFS_TEST_STALL_ARM=str(map_gate / 'arm'),
                                  TIDEFS_TEST_STALL_READY=str(map_gate / 'held'),
                                  TIDEFS_TEST_STALL_RELEASE=str(map_gate / 'release'))
        if hold_payload_assembly:
            allocation_offset = row / 'allocation-offset'
            allocation_offset.write_text(str(allocation))
            probed_env['TIDEFS_TEST_STALL_EXACT_READ_OFFSET'] = str(allocation_offset)
        hold_decode = hold_edit_decode or hold_read_decode or hold_payload_assembly
        if terminal_reentry:
            reentry_release = row / 'reentry-release'
            os.mkfifo(reentry_release, 0o600)
            followup_gate = os.open(reentry_release, os.O_RDWR | os.O_NONBLOCK)
            probed_env['TIDEFS_QA_LEAF_WAKE'] = str(row)
        elif hold_decode or terminal_hole:
            decode_gate = row / 'decode-release'
            os.mkfifo(decode_gate, 0o600)
            extra_sync_gate = os.open(decode_gate, os.O_RDWR | os.O_NONBLOCK)
            probed_env['TIDEFS_QA_LEAF_WAKE'] = str(row)
        if expired_turn or late_clean_flush:
            sync_arm, sync_held, sync_release = (row / f'clean-sync-{name}' for name in ('arm', 'held', 'release'))
            os.mkfifo(sync_release, 0o600)
            sync_gate = os.open(sync_release, os.O_RDWR | os.O_NONBLOCK)
            if late_clean_flush:
                followup_gate = sync_gate
            else:
                extra_sync_gate = sync_gate
            probed_env.update(TIDEFS_TEST_SYNC_ARM=str(sync_arm), TIDEFS_TEST_SYNC_READY=str(sync_held),
                              TIDEFS_TEST_SYNC_RELEASE=str(sync_release), TIDEFS_QA_LEAF_WAKE=str(row))
        if reserved_history_fault:
            fault_arm = row / 'reserved-history-arm'
            fault_hit = row / 'reserved-history-hit'
            probed_env.update(TIDEFS_TEST_RESERVED_HISTORY_FAULT=str(fault_arm),
                              TIDEFS_TEST_RESERVED_HISTORY_HIT=str(fault_hit))
            if reserved_history_fault == 'exhaust':
                fault_again = row / 'reserved-history-arm-again'
                hit_again = row / 'reserved-history-hit-again'
                probed_env.update(TIDEFS_TEST_RESERVED_HISTORY_FAULT_AGAIN=str(fault_again),
                                  TIDEFS_TEST_RESERVED_HISTORY_HIT_AGAIN=str(hit_again))
        if full_hole:
            leaf_reads = row / 'leaf-reads'
            probed_env['TIDEFS_TEST_VOLUME_NODE_READS'] = str(leaf_reads)
        devices = attach(env if hosted else probed_env, "probe")
        crossing_terminal_hole = terminal_hole and offset == ABSENT_LEAF - BLOCK
        if crossing_terminal_hole:
            dev = trace_requests(devices['primary'])
        wide_edit = edit_primary and primary_blocks > 64
        edit_fault = edit_primary and edit_primary.endswith('fault')
        zero_edit = edit_primary and edit_primary.split('-')[0] in ('zero', 'discard')
        if wide_edit:
            block = Path('/sys/class/block') / devices['primary'].name
            queue = block / 'queue'
            if zero_edit:
                limit = 'discard_max_bytes' if edit_primary.startswith('discard') else 'write_zeroes_max_bytes'
                assert int((queue / limit).read_text()) >= primary_blocks * BLOCK
            else:
                assert int((queue / 'max_sectors_kb').read_text()) * 1024 >= primary_blocks * BLOCK
            dev = trace_requests(devices['primary'])
        if full_hole or (mapped_padding and mapped_padding != 'small'):
            queue = Path('/sys/class/block') / devices['primary'].name / 'queue'
            assert int((queue / 'max_sectors_kb').read_text()) * 1024 >= primary_blocks * BLOCK
            dev = trace_requests(devices['primary'])
        if expired_turn:
            blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
        primary_mode = 'flush-fault' if fault_flush_map else 'flush' if flush_primary else 'read'
        if staged_receipt:
            primary_mode = 'pending-receipt'
        if cross_leaf_receipt or same_leaf_receipt or cross_leaf_map:
            primary_mode = 'same-leaf-read' if same_leaf_receipt else 'cross-leaf-read'
        if mapped_padding:
            primary_mode = f'mapped-padding-{mapped_padding}'
        if absent_neighbor:
            primary_mode = f'absent-{absent_neighbor}-read'
        if edit_primary:
            primary_mode = 'edit' if edit_primary == 'write' else f'edit-{edit_primary}'
        if hold_edit_decode:
            primary_mode = 'edit'
        first = start_actor("primary", devices["primary"], primary_blocks, offset, primary_mode)
        for at in wide_offsets:
            direct_write(devices['primary'], payload(f'wide-overwrite-{at}')[:BLOCK], at + OFFSET, sync=False)
        if short_map_occupied:
            serial = start_actor('serial', devices['serial'], 1, mode='flush')
            os.mkfifo(row / 'release.serial', 0o600)
            followup_gate = os.open(row / 'release.serial', os.O_RDWR | os.O_NONBLOCK)
            (row / 'arm.serial').touch(exist_ok=False)
            start(serial)
            deadline = time.monotonic() + 5
            while not (row / 'held.serial').exists() and time.monotonic() < deadline:
                time.sleep(.01)
            assert (row / 'held.serial').exists(), 'serial permit holder did not reach packing'
        if pack_during_sync:
            blocker = start_actor('sibling', devices['sibling'], 1, mode='flush-clean')
            before = [max(pool_root_generations(path)) for path in images]
            (sync / 'arm').touch(exist_ok=False)
            start(blocker)
            deadline = time.monotonic() + 5
            while not (sync / 'held').exists() and time.monotonic() < deadline:
                time.sleep(.01)
            assert (sync / 'held').exists(), 'sibling did not reach actual member sync'
            arm.touch(exist_ok=False)
            start(first)
            deadline = time.monotonic() + 1.5
            while not held.exists() and time.monotonic() < deadline:
                time.sleep(.01)
            overlap = held.exists()
            assert not select([first.stdout, blocker.stdout], [], [], 0)[0], 'early FLUSH reply'
            if overlap:
                os.write(gate, b'g')
                assert not select([first.stdout, blocker.stdout], [], [], .25)[0], 'early FLUSH reply after packing'
            assert [max(pool_root_generations(path)) for path in images] == before, 'selected during held sync'
            if pack_then_map:
                assert overlap, 'serial pack did not run during member sync'
                (map_gate / 'arm').touch(exist_ok=False)
            os.write(extra_sync_gate, b'g')
            os.close(extra_sync_gate)
            extra_sync_gate = None
            synced(blocker)
            if not overlap:
                deadline = time.monotonic() + 5
                while not held.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert held.exists(), 'baseline never packed after release'
                os.write(gate, b'g')
            print('packing ' + ('overlapped the held member sync' if overlap else 'waited'), flush=True)
            if pack_then_map:
                deadline = time.monotonic() + 5
                while not (map_gate / 'held').exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert (map_gate / 'held').exists(), 'second bottom map was not held'
                assert [max(pool_root_generations(path)) for path in images] == before
                second = start_actor('sibling', devices['sibling'], 1, ALLOCATION, 'write')
                start(second)
                overlap = bool(select([second.stdout], [], [], 1.5)[0])
                if overlap:
                    synced(second)
                assert not select([first.stdout], [], [], 0)[0], 'FLUSH replied while its map was held'
                assert [max(pool_root_generations(path)) for path in images] == [n + int(overlap) for n in before]
                os.write(followup_gate, b'g')
                if not overlap:
                    synced(second)
                print('sibling sync ' + ('overlapped the second bottom map read' if overlap else 'waited'), flush=True)
            synced(first)
            if short_mirror_map:
                assert short_peer.is_file(), 'did not shorten the exact peer node read'
            if pack_then_map:
                assert [max(pool_root_generations(path)) for path in images] == [n + 2 for n in before]
            stop(devices)
            devices = attach(env, 'reopen')
            expected = bytearray(primary_seed)
            start_at = offset - primary_seed_at
            length = primary_blocks * BLOCK
            expected[start_at:start_at + length] = payload('primary-overwrite')[:length]
            direct_check(devices['primary'], expected, primary_seed_at)
            if pack_then_map:
                direct_check(devices['primary'], bytes(BLOCK), primary_seed_at - BLOCK)
                direct_check(devices['primary'], bytes(BLOCK), pair_boundary + ALLOCATION)
                direct_check(devices['sibling'], payload('sibling-append')[:BLOCK], ALLOCATION)
            check_wide(devices['primary'])
            direct_check(devices['sibling'], payload('sibling'))
            stop(devices)
            print('both volumes reopened byte-for-byte', flush=True)
            assert overlap == require_overlap
            return
        if exhaust_while_pinned:
            if zeroout:
                maximum = Path('/sys/class/block') / devices['sibling'].name / 'queue/write_zeroes_max_bytes'
                assert int(maximum.read_text()) >= ALLOCATION, 'need one write-zeroes request'
            second = sp.Popen([sys.executable, __file__, 'churn', devices['sibling'], str(resume_at), str(int(zeroout is not None))],
                              env=clean_env, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
            assert select([second.stdout], [], [], 5)[0]
            assert second.stdout.readline() == b"open\n"
        else:
            second = start_actor("sibling", devices["sibling"], 1,
                                 ALLOCATION if write_sibling else OFFSET,
                                 'write' if write_sibling else 'read')
        verified = b"synced\n" if write_sibling else b"verified\n"
        operation = 'synced write' if write_sibling else 'read'
        if fault_flush_map or edit_fault:
            # Damage the named node, but keep the fixture's magic recognizable.
            before = raw_selector(image)
            assert before is not None
            at = node + 14
            with Path(member).open('r+b', buffering=0) as backing:
                original = os.pread(backing.fileno(), 1, at)
                assert len(original) == 1
                assert os.pwrite(backing.fileno(), bytes([original[0] ^ 1]), at) == 1
                os.fsync(backing.fileno())
        if pair_mirror and (hold_leaf or hold_map):
            serial_before = [max(pool_root_generations(path)) for path in images]
        else:
            serial_before = None
        if hosted:
            hosted.arm(member)
        else:
            arm.touch(exist_ok=False)
        if short_flush_map:
            (row / 'short-map-arm').touch(exist_ok=False)
        first.stdin.write(b"g")
        first.stdin.flush()
        assert select([first.stdout], [], [], 5)[0]
        assert first.stdout.readline() == b"issuing\n"
        if hosted:
            hosted.held()
        else:
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline and not held.exists() and first.poll() is None:
                time.sleep(.01)
            assert held.exists(), "no held standalone member read"
        assert first.poll() is None, "primary returned during hold"
        if short_flush_map:
            assert (row / 'short-map').exists(), 'packing started before the injected short map read'
        if exhaust_while_pinned:
            before = raw_selector(image)
            assert before is not None, 'fixture needs matching inventory selectors at the hold'
        if terminal_reentry:
            at = OFFSET if terminal_hole == 'reentry-data-wait' else ALLOCATION
            serial = start_actor('guard', devices['guard'], 1, at)
            (row / 'reentry-arm').touch(exist_ok=False)
            start(serial)
            deadline = time.monotonic() + 5
            while not (row / 'reentry-held').exists() and time.monotonic() < deadline:
                time.sleep(.005)
            assert (row / 'reentry-held').exists(), 'second read did not see open admission at reentry'
        second.stdin.write(b"g")
        second.stdin.flush()
        assert select([second.stdout], [], [], 5)[0]
        assert second.stdout.readline() == b"issuing\n"
        if resume_at >= 0:
            assert select([second.stdout], [], [], 10)[0], "no boundary write during held leaf"
            boundary = second.stdout.readline()
            assert boundary == b"boundary\n", boundary
            drain_flush = expired_turn in ('drain-resume', 'drain-timeout')
            late_checkpoint = expired_turn in ('settle-resume', 'settle-refuse')
            wake_pin = late_checkpoint or expired_turn in ('wake-wait', 'wake-overlap', 'drain-resume')
            expect_refusal = (zeroout in ('early-refusal', 'timeout')
                              and expired_turn not in ('wake-wait', 'settle-resume'))
            if zeroout != 'early-refusal':
                assert not select([second.stdout], [], [], .10)[0], 'boundary request returned while pinned'
            if terminal_reentry:
                deadline = time.monotonic() + .5
                while not (row / 'turn-waiting').exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert (row / 'turn-waiting').exists(), 'no reserved checkpoint turn'
                during = raw_selector(image)
                os.write(followup_gate, b'g')
                os.close(followup_gate)
                followup_gate = None
                overlap = bool(select([serial.stdout], [], [], .25)[0])
                assert overlap == (terminal_hole == 'reentry-overlap'), 'wrong reentry completion order'
                assert not select([first.stdout, second.stdout], [], [], 0)[0]
                assert raw_selector(image) == during, 'checkpoint selected while the older pin was held'
                print('reentered read replied during drain' if overlap else 'reentered read waited during drain', flush=True)
                os.write(gate, b'g')
            elif terminal_hole:
                deadline = time.monotonic() + .5
                while not (row / 'turn-waiting').exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert (row / 'turn-waiting').exists(), 'no reserved checkpoint turn'
                during = raw_selector(image)
                if late_clean_flush == 'admit':
                    blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
                    start(blocker)
                    assert select([blocker.stdout], [], [], .25)[0], 'clean FLUSH waited with the read pin held'
                    synced(blocker)
                    assert not select([first.stdout, second.stdout], [], [], 0)[0]
                    blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
                os.write(gate, b'g')
                deadline = time.monotonic() + .4
                while not (row / 'checkpoint-wake-held').exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert (row / 'checkpoint-wake-held').exists(), 'checkpoint did not wake on pin release'
                overlap = bool(select([first.stdout], [], [], .25)[0])
                assert overlap == (terminal_hole == 'overlap'), 'wrong read completion order'
                assert not select([second.stdout], [], [], 0)[0], 'checkpoint caller replied before release'
                assert raw_selector(image) == during, 'checkpoint selected while held'
                if overlap:
                    assert first.stdout.readline() == b'verified\n' and first.wait(timeout=5) == 0
                print('read completed during checkpoint drain' if overlap else 'read waited for checkpoint admission', flush=True)
                if late_clean_flush:
                    if late_clean_flush == 'defer':
                        blocker = start_actor('guard', devices['guard'], 1, mode='flush-clean')
                    sync_arm.touch(exist_ok=False)
                    start(blocker)
                    deadline = time.monotonic() + .23
                    while not sync_held.exists() and time.monotonic() < deadline:
                        time.sleep(.005)
                    entered = sync_held.exists()
                    assert entered == (late_clean_flush == 'admit'), 'wrong late clean FLUSH admission'
                    assert raw_selector(image) == during
                    assert not select([blocker.stdout, second.stdout], [], [], 0)[0]
                    sync_arm.unlink()
                    if entered:
                        os.write(followup_gate, b'g')
                        synced(blocker)
                    print('late clean FLUSH entered the member barrier' if entered else
                          'late clean FLUSH waited for the reserved checkpoint', flush=True)
                if reserved_history_fault:
                    fault_arm.touch(exist_ok=False)
                    if reserved_history_fault == 'exhaust':
                        fault_again.touch(exist_ok=False)
                os.write(extra_sync_gate, b'g')
                os.close(extra_sync_gate)
                extra_sync_gate = None
            if late_checkpoint:
                deadline = time.monotonic() + .5
                while not (row / 'turn-waiting').exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert (row / 'turn-waiting').exists(), 'no reserved checkpoint turn'
                unchanged = raw_selector(image)
                sync_arm.touch(exist_ok=False)
                os.write(gate, b'g')
                deadline = time.monotonic() + .7
                while not sync_held.exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert sync_held.exists(), 'checkpoint did not enter the member barrier before expiry'
                assert raw_selector(image) == unchanged, 'checkpoint selected before its held barrier'
                start(blocker)
                # The checkpoint started before expiry. Hold its first real
                # sync for longer than the entire original admission budget.
                assert not select([blocker.stdout, second.stdout], [], [], 1.1)[0], 'reply during held checkpoint'
                assert raw_selector(image) == unchanged
                os.write(extra_sync_gate, b'g')
                os.close(extra_sync_gate)
                extra_sync_gate = None
                synced(blocker)
                print('checkpoint member sync crossed the admission deadline; waiting FLUSH resumed', flush=True)
            elif drain_flush:
                deadline = time.monotonic() + .5
                while not (row / 'turn-waiting').exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert (row / 'turn-waiting').exists(), 'no reserved checkpoint turn'
                unchanged = raw_selector(image)
                sync_arm.touch(exist_ok=False)
                start(blocker)
                assert not select([blocker.stdout, second.stdout], [], [], .20)[0], 'reply while pinned'
                assert not sync_held.exists(), 'clean FLUSH entered the member barrier during drain'
                assert raw_selector(image) == unchanged
                if wake_pin:
                    # Do not gate the older checkpoint's own sync.
                    sync_arm.unlink()
                    os.write(gate, b'g')
                else:
                    assert select([second.stdout], [], [], 3)[0], 'writer did not time out while pinned'
                    deadline = time.monotonic() + .5
                    while not sync_held.exists() and time.monotonic() < deadline:
                        time.sleep(.005)
                    assert sync_held.exists(), 'clean FLUSH did not resume after withdrawal'
                    assert raw_selector(image) == unchanged
                    os.write(extra_sync_gate, b'g')
                print('clean FLUSH waited during checkpoint drain', flush=True)
                synced(blocker)
            elif expired_turn:
                deadline = time.monotonic() + .5
                while not (row / 'turn-waiting').exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert (row / 'turn-waiting').exists(), 'no reserved checkpoint turn'
                sync_arm.touch(exist_ok=False)
                start(blocker)
                deadline = time.monotonic() + .5
                while not sync_held.exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert sync_held.exists(), 'clean FLUSH did not hold the member sync'
                unchanged = raw_selector(image)
                if wake_pin:
                    os.write(gate, b'g')
                    waiting = (row / 'turn-waiting').stat().st_mtime_ns
                    deadline = time.monotonic() + 1.5
                    while not (row / 'turn-woke').exists() and time.monotonic() < deadline:
                        time.sleep(.005)
                    woke = (row / 'turn-woke').stat().st_mtime_ns
                    assert 0 <= woke - waiting < 900_000_000, 'pin release did not wake the turn before expiry'
                refused = bool(select([second.stdout], [], [], 1.5)[0])
                assert refused == expired_turn.endswith('overlap'), 'wrong timeout completion order'
                assert raw_selector(image) == unchanged, 'expired turn selected an inventory'
                pending = [blocker.stdout] if wake_pin else [first.stdout, blocker.stdout]
                assert not select(pending, [], [], 0)[0], 'held request replied early'
                print('expired zeroout ' + ('returned during the held member sync' if refused else 'waited'), flush=True)
                os.write(extra_sync_gate, b'g')
                os.close(extra_sync_gate)
                extra_sync_gate = None
                synced(blocker)
            if expect_refusal:
                deadline = .9 if zeroout == 'early-refusal' else 5
                assert select([second.stdout], [], [], deadline)[0], 'ioctl did not return under the held pin'
                assert second.stdout.readline() == f'{resume_at}\n'.encode() and second.wait(timeout=5) == 0
                direct_check(devices['sibling'], churn_payload(resume_at - 1))
            if wake_pin:
                during = unchanged
            elif not terminal_hole:
                assert first.poll() is None
                during = raw_selector(image)
                assert during is not None and (not during[1] or during == before), (before, during)
            start = time.monotonic()
            if hold_decode:
                assert (row / 'turn-waiting').exists(), 'sibling did not reserve a checkpoint turn'
                (row / 'decode-arm').touch(exist_ok=False)
            if not wake_pin and not terminal_hole:
                os.write(gate, b"g")
            sibling_resumed = False
            if hold_decode:
                stage = 'range assembly' if hold_payload_assembly else 'leaf decoding'
                deadline = start + .5
                while not (row / 'decode-held').exists() and time.monotonic() < deadline:
                    time.sleep(.005)
                assert (row / 'decode-held').exists(), f'primary did not reach detached {stage}'
                sibling_resumed = bool(select([second.stdout], [], [], .6)[0])
                assert not select([first.stdout], [], [], 0)[0], f'primary replied before {stage}'
                if sibling_resumed:
                    assert second.stdout.readline() == b'resumed\n' and second.wait(timeout=5) == 0
                    selected = raw_selector(image)
                    assert selected is not None and selected.kind in ('full', 'held-full') and selected.generation > during.generation, selected
                os.write(extra_sync_gate, b'g')
                assert sibling_resumed == (hold_decode == 'overlap'), f'unexpected checkpoint wake during {stage}'
                print('append-limit sibling ' + (f'synced during held {stage}' if sibling_resumed else 'waited'), flush=True)
            fault_refused = reserved_history_fault in ('refuse', 'exhaust')
            if not expect_refusal and not sibling_resumed:
                assert select([second.stdout], [], [], 10)[0], 'no boundary result after release'
                assert second.stdout.readline() == (b'io-error\n' if fault_refused else b'resumed\n')
                assert second.wait(timeout=5) == 0
            if reserved_history_fault:
                assert fault_hit.exists() and not fault_arm.exists(), 'no historical receipt header fault'
                if reserved_history_fault == 'exhaust':
                    assert hit_again.exists() and not fault_again.exists(), 'no retry receipt header fault'
                print('original write returned EIO after fault' if fault_refused else
                      'original write synced despite the historical receipt fault', flush=True)
            if late_clean_flush == 'defer':
                synced(blocker)
            elapsed = time.monotonic() - start
            if terminal_hole != 'overlap':
                assert select([first.stdout], [], [], 10)[0]
                assert first.stdout.readline() == (b'synced\n' if hold_edit_decode else b'verified\n')
                assert first.wait(timeout=5) == 0
            if terminal_reentry:
                assert select([serial.stdout], [], [], 5)[0]
                assert serial.stdout.readline() == b'verified\n' and serial.wait(timeout=5) == 0
            if crossing_terminal_hole:
                reads = [(at, size) for op, at, size in issued_requests(dev) if op.startswith('R')]
                assert reads == [(offset, primary_blocks * BLOCK)], reads
            if fault_refused:
                assert raw_selector(image) == during, 'failed checkpoint selected an inventory'
            elif not expect_refusal or late_checkpoint:
                now = raw_selector(image)
                assert now is not None and now.kind in ('full', 'held-full') and now.generation > during.generation, (during, now)
            stop(devices)
            devices = attach(env, "reopen")
            expected_primary = bytearray(payload('primary'))
            if hold_edit_decode:
                expected_primary[offset:offset + BLOCK] = payload('primary-overwrite')[:BLOCK]
            direct_check(devices['primary'], expected_primary)
            if terminal_hole and offset >= ALLOCATION:
                direct_check(devices['primary'], bytes(primary_blocks * BLOCK), offset)
            expected = churn_payload(resume_at - 1 if expect_refusal or fault_refused else resume_at)
            if zeroout and not expect_refusal:
                expected = bytes(ALLOCATION)
            direct_check(devices['sibling'], expected)
            if zeroout:
                direct_check(devices['sibling'], bytes(BLOCK), ALLOCATION)
            if expired_turn or late_clean_flush or terminal_reentry:
                direct_check(devices['guard'], payload('guard'))
                if terminal_reentry:
                    direct_check(devices['guard'], bytes(BLOCK), ALLOCATION)
            stop(devices)
            if fault_refused:
                print('exact predecessor reopened', flush=True)
            elif expect_refusal:
                if late_checkpoint:
                    print('inventory selected, zeroout returned ENOSPC, exact predecessor reopened', flush=True)
                else:
                    print(f'BLKZEROOUT {zeroout}: ENOSPC after {resume_at} synced writes; exact predecessor reopened', flush=True)
            elif zeroout:
                shrink = ctl('volume', 'resize', targets['sibling'], '--json', '--size', str(BLOCK), '--devices', member)
                report = json.loads(shrink.stdout)
                assert shrink.returncode == 1 and not report['ok'] and 'mapped tail' in report['error'], report
                if expired_turn in ('wake-wait', 'settle-resume'):
                    print('BLKZEROOUT applied after its deadline; exact successor reopened', flush=True)
                elif expired_turn == 'drain-resume':
                    print('BLKZEROOUT synced after pin release; exact reopen and mapped-tail refusal', flush=True)
                else:
                    print(f'BLKZEROOUT synced {elapsed * 1000:.1f} ms after release; exact reopen and mapped-tail refusal', flush=True)
            else:
                print(f'write {resume_at + 1} synced {elapsed * 1000:.1f} ms after release; exact reopen', flush=True)
            return
        if exhaust_while_pinned:
            assert select([second.stdout], [], [], 10)[0], "no append refusal during held leaf"
            completed = int(second.stdout.readline())
            assert completed > 0 and second.wait(timeout=2) == 0
            assert held.exists() and first.poll() is None
            during = raw_selector(image)
            # A serial seal can advance the selector without reusing a byte.
            assert during is not None and (not during[1] or during == before), (before, during, completed)
            direct_check(devices['sibling'], churn_payload(completed - 1))
            print(f'{completed} synced overwrites, then ENOSPC with the leaf still pinned', flush=True)
            os.write(gate, b"g")
            assert select([first.stdout], [], [], 15)[0]
            assert first.stdout.readline() == b"verified\n" and first.wait(timeout=5) == 0
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                now = raw_selector(image)
                if now is not None and now.kind in ('full', 'held-full') and now.generation > during.generation:
                    break
                time.sleep(.025)
            else:
                raise AssertionError('idle checkpoint did not advance after releasing the read')
            print('matching inventory selectors advanced before retry', flush=True)
            direct_write(devices['sibling'], churn_payload(completed))
            stop(devices)
            devices = attach(env, "reopen")
            direct_check(devices['primary'], payload('primary'))
            direct_check(devices['sibling'], churn_payload(completed))
            stop(devices)
            print('retried overwrite synced and both volumes reopened exactly', flush=True)
            return
        overlap = bool(select([second.stdout], [], [], 1.5)[0])
        if overlap:
            assert second.stdout.readline() == verified
        assert overlap == require_overlap, (
            f"sibling {operation} completed during held {held_read}" if overlap
            else f"sibling {operation} waited behind the Pool owner during held {held_read}"
        )
        assert not select([first.stdout], [], [], 0)[0], "primary replied before release"
        if serial_before is not None:
            assert [max(pool_root_generations(path)) for path in images] == [n + int(overlap and write_sibling) for n in serial_before]
        if hosted:
            hosted.release()
        else:
            os.write(gate, b"g")
        assert select([first.stdout], [], [], 15)[0]
        if fault_flush_map or edit_fault:
            assert first.stdout.readline() == b'refused\n'
            if fault_flush_map:
                assert raw_selector(image) == before, 'failed FLUSH changed the selected Pool'
            with Path(member).open('r+b', buffering=0) as backing:
                assert os.pwrite(backing.fileno(), original, at) == 1
                os.fsync(backing.fileno())
            if edit_primary:
                predecessor = primary_seed
                if wide_edit:
                    predecessor += bytes(offset + primary_blocks * BLOCK - len(primary_seed))
                direct_check(devices['primary'], predecessor, primary_seed_at)
                print('damaged leaf refused the write; restoring it exposed the unchanged predecessor', flush=True)
            first.stdin.write(b'g')
            first.stdin.flush()
            assert select([first.stdout], [], [], 15)[0]
        if fault_flush_map:
            print('damaged map returned EIO without selection; retry used the staged edit', flush=True)
        assert first.stdout.readline() == (b"synced\n" if flush_primary or edit_primary else b"verified\n")
        if wide_edit:
            writes = []
            for op, _, size in issued_requests(dev):
                matches = (op.startswith('D') if edit_primary.startswith('discard') else
                           'Z' in op if zero_edit else op.startswith('W'))
                if matches:
                    writes.append((op, size))
            assert [size for _, size in writes] == [primary_blocks * BLOCK] * (2 if edit_fault else 1), writes
            print(f'ublk edit requests: {writes}', flush=True)
        if not overlap:
            assert select([second.stdout], [], [], 15)[0]
            assert second.stdout.readline() == verified
        assert first.wait(timeout=15) == second.wait(timeout=15) == 0
        first = second = None
        if short_mirror_map:
            assert short_peer.is_file(), 'did not shorten the exact peer node read'
            print('a short peer node read fell back to the guarded mirror', flush=True)
        if serial_before is not None:
            assert [max(pool_root_generations(path)) for path in images] == [n + int(bool(edit_primary or flush_primary)) + int(write_sibling) for n in serial_before]
        if short_map_occupied:
            assert not select([serial.stdout], [], [], 0)[0], 'serial permit holder completed before release'
            os.write(followup_gate, b'g')
            os.close(followup_gate)
            followup_gate = None
            synced(serial)
        if full_hole or (mapped_padding and mapped_padding != 'small'):
            reads = [(at, size) for op, at, size in issued_requests(dev) if op.startswith('R')]
            assert reads == [(offset, primary_blocks * BLOCK)], reads
            print(f'ublk read offset and size: {reads}', flush=True)
        if full_hole:
            count = len(leaf_reads.read_bytes())
            assert count > 0
            print(f'physical reads of the required leaf: {count}', flush=True)
        if check_receipt:
            if mapped_padding:
                expected = mapped_padding_bytes(primary_blocks * BLOCK, mapped_padding)
                damage_at = 0
            elif absent_neighbor:
                expected = absent_neighbor_bytes(f'absent-{absent_neighbor}-read')
                damage_at = ALLOCATION - 1 if absent_neighbor == 'left' else 0
            elif cross_leaf_receipt or same_leaf_receipt:
                expected = payload('primary')[-BLOCK:] + bytes(hole) + payload('primary-right')[:BLOCK]
                damage_at = ALLOCATION - 1
            else:
                expected = payload('primary')[offset:offset + primary_blocks * BLOCK]
                if staged_receipt:
                    expected = payload('primary-overwrite')[:BLOCK] + expected[BLOCK:]
                damage_at = 0
            if pair_mirror:
                _, peer_receipt = allocation_positions(images[1], seeded)
                check_mirror_receipt_fallback(members[1], devices['primary'], peer_receipt, offset, expected)
            else:
                check_range_fallback(member, devices['primary'], allocation, receipt, offset, expected, damage_at)
            if mapped_padding in ('many-two', 'cross-many-two', 'cross-short', 'short-two'):
                check_range_fallback(member, devices['primary'], first_allocation, first_receipt, offset, expected, 0)
        if staged_receipt:
            first = start_actor('primary', devices['primary'], 1, mode='flush-clean')
            start(first)
            synced(first)
        if not pair_mirror and (hold_map or hold_leaf) and not (flush_primary or edit_primary):
            check_warmed_mapping(member, devices['primary'], node, hold_leaf,
                                 pair_boundary if cross_leaf_map else None,
                                 full_hole=(offset, primary_blocks * BLOCK) if full_hole else None)
        stop(devices)

        devices = attach(env, "reopen")
        expected = bytearray(primary_seed)
        if flush_primary or edit_primary:
            length = primary_blocks * BLOCK
            start = offset - primary_seed_at
            expected[start:start + length] = (bytes(length) if zero_edit else edit_bytes(length)
                                              if edit_primary else payload('primary-overwrite')[:length])
        if staged_receipt:
            expected[OFFSET:OFFSET + BLOCK] = payload('primary-overwrite')[:BLOCK]
        if mapped_padding:
            direct_check(devices['primary'], mapped_padding_bytes(primary_blocks * BLOCK, mapped_padding), offset)
            if shared_prefix or mapped_padding == 'short-two':
                direct_check(devices['primary'], (shared_prefix or payload('primary'))[:BLOCK], offset - BLOCK)
            outside = mapped_padding_outside(primary_blocks * BLOCK, mapped_padding)
            if outside is not None:
                direct_check(devices['primary'], payload('outside-hole')[:BLOCK], offset + outside)
        else:
            direct_check(devices['primary'], expected, primary_seed_at)
        if full_hole:
            direct_check(devices['primary'], bytes(primary_blocks * BLOCK), offset)
        if short_map_occupied:
            direct_check(devices['serial'], bytes(OFFSET) + payload('serial-overwrite')[:BLOCK])
        check_wide(devices['primary'])
        if wide_edit:
            direct_check(devices['primary'], bytes(BLOCK), offset + primary_blocks * BLOCK)
        if pair_boundary:
            if primary_seed_at:
                direct_check(devices['primary'], bytes(BLOCK), primary_seed_at - BLOCK)
            direct_check(devices['primary'], bytes(BLOCK), pair_boundary + hole + ALLOCATION)
        direct_check(devices['sibling'], payload('sibling'))
        if write_sibling:
            direct_check(devices["sibling"], payload("sibling-append")[:BLOCK], ALLOCATION)
        stop(devices)
        if zero_edit:
            if edit_primary.startswith('zero'):
                ok('volume', 'resize', targets['primary'], '--size', str(ALLOCATION), '--devices', member)
                shrink = ctl('volume', 'resize', targets['primary'], '--json', '--size', str(offset), '--devices', member)
                report = json.loads(shrink.stdout)
                assert shrink.returncode == 1 and not report['ok'] and 'mapped tail' in report['error'], report
                print('zeroout preserved mapped blocks and left the tail hole unmapped', flush=True)
            else:
                ok('volume', 'resize', targets['primary'], '--size', str(offset), '--devices', member)
                print('discard removed the mapped tail', flush=True)
        print(
            f"standalone sibling {operation} completed during held {held_read}"
            if overlap else f"standalone sibling {operation} waited behind the Pool owner during held {held_read}",
            flush=True,
        )
        print("exact direct bytes after clean reopen", flush=True)
    finally:
        if issue_trace is not None:
            issue_trace.rmdir()
        if followup_gate is not None:
            os.write(followup_gate, b'g')
            os.close(followup_gate)
        if queued_gate is not None:
            try:
                os.write(queued_gate, b'g')
            finally:
                os.close(queued_gate)
        if extra_sync_gate is not None:
            try:
                os.write(extra_sync_gate, b'g')
            finally:
                os.close(extra_sync_gate)
        try:
            os.write(gate, b"g")
        except OSError:
            pass
        for process in (first, second, blocker, serial, queued, owner, *peers):
            if process is not None and process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=12)
                except sp.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
        if hosted:
            hosted.close()
        os.close(gate)
        for device in members:
            sp.run(["losetup", "--detach", device], check=True, timeout=10)


if __name__ == "__main__":
    if len(sys.argv) == 7 and sys.argv[1] == "actor":
        actor(sys.argv[2], sys.argv[3], int(sys.argv[4]), int(sys.argv[5]), sys.argv[6])
    elif len(sys.argv) == 5 and sys.argv[1] == "churn":
        churn_until_refused(sys.argv[2], int(sys.argv[3]), sys.argv[4] == '1')
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("cli", type=Path)
        parser.add_argument("scratch", type=Path)
        parser.add_argument("--require-overlap", action="store_true")
        parser.add_argument('--hosted-payload', action='store_true',
                            help='hold a 64 KiB payload splice on a private test provider (disposable guest only)')
        decode_hold = parser.add_mutually_exclusive_group()
        decode_hold.add_argument('--hold-read-decode', choices=('wait', 'overlap'),
                                 help='hold clean read span decoding after release of a member leaf read')
        decode_hold.add_argument('--hold-edit-decode', choices=('wait', 'overlap'),
                            help='hold fresh edit decoding after release of a member leaf read')
        decode_hold.add_argument('--hold-payload-assembly', choices=('wait', 'overlap'),
                                 help='hold range assembly after release of the exact allocation read')
        parser.add_argument('--interior-read', type=int, choices=range(1, 6),
                            help='hold the bottom map or leaf of a clean read at the given root level')
        parser.add_argument('--cross-leaf-map', choices=('flat', 'split', 'over-budget'),
                            help='hold a clean cross-leaf read at a flat or split map boundary')
        parser.add_argument("--primary-blocks", type=int, choices=(1, 8, 128, 129, 256), default=1)
        hold = parser.add_mutually_exclusive_group()
        hold.add_argument('--hold-serial-pack', action='store_true',
                          help='hold packing during a serial dirty FLUSH on an instrumented build')
        parser.add_argument('--short-flush-map', action='store_true',
                            help='shorten the first exact predecessor map read before the packing hold')
        parser.add_argument('--short-map-occupied', action='store_true',
                            help='hold a serial packing permit before injecting the short predecessor read')
        parser.add_argument('--expect-generations', type=int, choices=(2, 3),
                            help='expected Pool generations from two narrow and one wide FLUSH')
        parser.add_argument('--pack-during-sync', action='store_true',
                            help='hold a sibling member sync before issuing a wide or deepest two-path serial FLUSH')
        parser.add_argument('--wide-flush-map', action='store_true',
                            help='edit four sparse leaves across distinct 64 GiB branches')
        hold.add_argument("--hold-volume-map", action="store_true",
                          help="hold the first read of the primary volume map")
        hold.add_argument("--hold-volume-leaf", action="store_true",
                          help="hold the first read of the primary span leaf")
        hold.add_argument("--hold-allocation-receipt", action="store_true",
                            help="hold the first read of the primary allocation's exact receipt")
        hold.add_argument('--hold-edit-copy', action='store_true',
                          help='hold private staging on a build instrumented with the copy gate')
        receipt_pair = parser.add_mutually_exclusive_group()
        receipt_pair.add_argument('--cross-leaf-receipt', action='store_true',
                            help='hold the second allocation receipt of a read across a leaf boundary')
        receipt_pair.add_argument('--same-leaf-receipt', action='store_true',
                                  help='hold the second receipt of a read across one hole within a leaf')
        receipt_pair.add_argument('--mapped-padding', action='store_const', const='small',
                                  help='hold one allocation between two holes within its leaf')
        receipt_pair.add_argument('--full-mapped-padding', action='store_const', const='full', dest='mapped_padding',
                                  help='hold one allocation in a 1 MiB read at a nonzero offset')
        receipt_pair.add_argument('--full-padded-pair', action='store_const', const='pair', dest='mapped_padding',
                                  help='hold the second allocation receipt of a sparse 1 MiB read')
        receipt_pair.add_argument('--full-padded-triple', action='store_const', const='triple', dest='mapped_padding',
                                  help='hold the third allocation receipt of a sparse 1 MiB read')
        receipt_pair.add_argument('--full-cross-padded-pair', action='store_const', const='cross', dest='mapped_padding',
                                  help='hold the second allocation receipt of a sparse 1 MiB read across two leaves')
        receipt_pair.add_argument('--full-cross-absent-leaf', choices=('left', 'right'),
                                  help='hold the sole allocation receipt of a 1 MiB read across an absent leaf')
        receipt_pair.add_argument('--full-cross-pair-beside-hole', choices=('left', 'right'),
                                  help='hold a 1 MiB read with both allocations on the chosen side')
        receipt_pair.add_argument('--full-cross-mapped-hole', choices=('left', 'right'),
                                  help='hold a 1 MiB read with a mapped hole on the chosen side')
        receipt_pair.add_argument('--full-cross-shared-allocation', action='store_const', const='cross-shared', dest='mapped_padding',
                                  help='hold one allocation with two spans and one unreturned block')
        receipt_pair.add_argument('--short-shared-allocation', action='store_const', const='short-shared', dest='mapped_padding',
                                  help='hold one allocation with two spans in a 24 KiB read')
        receipt_pair.add_argument('--full-shared-spans', action='store_const', const='many-shared', dest='mapped_padding',
                                  help='hold one allocation with three sparse spans in a 512 KiB read')
        receipt_pair.add_argument('--sparse-two-allocations', action='store_const', const='many-two', dest='mapped_padding',
                                  help='hold the second receipt of three interleaved sparse spans')
        receipt_pair.add_argument('--cross-leaf-scatter', action='store_const', const='cross-many-two', dest='mapped_padding',
                                  help='hold the second receipt of three sparse spans across two leaves')
        receipt_pair.add_argument('--short-cross-leaf-scatter', action='store_const', const='cross-short', dest='mapped_padding',
                                  help='hold the second receipt of a sparse 48 KiB read across two leaves')
        receipt_pair.add_argument('--short-padded-pair', choices=('same', 'cross', 'wide-gap'),
                                  help='hold the second receipt of a bounded pair with outside holes')
        receipt_pair.add_argument('--short-sparse-pair', action='store_const', const='short-two', dest='mapped_padding',
                                  help='hold the second receipt of a sparse 24 KiB read within one leaf')
        receipt_pair.add_argument('--absent-neighbor', choices=('left', 'right'),
                                  help='hold the sole allocation receipt of a read crossing an absent leaf')
        parser.add_argument('--staged-receipt', action='store_true',
                            help='stage a leading overwrite before holding its committed allocation receipt')
        parser.add_argument("--check-range-fallback", action="store_true",
                            help="check the guarded range with an unreadable receipt and damaged data")
        hole = parser.add_mutually_exclusive_group()
        hole.add_argument("--mapped-hole", action="store_true",
                          help="read a sparse range in the existing leaf")
        hole.add_argument("--absent-leaf", action="store_true",
                            help="read a sparse range that requires the map but no leaf")
        parser.add_argument("--flush-primary", action="store_true",
                            help="stage a primary overwrite and hold its map read during fsync")
        parser.add_argument("--fault-flush-map", action="store_true",
                            help="require EIO on a damaged map, then restore and retry the staged FLUSH")
        parser.add_argument("--write-sibling", action="store_true",
                            help="append and fsync a 4 KiB block on the sibling during the hold")
        parser.add_argument("--exhaust-while-pinned", action="store_true",
                            help="spend remaining 16 MiB member append credit on synced sibling overwrites")
        parser.add_argument('--terminal-hole', choices=('wait', 'overlap', 'data-wait',
                                                         'reentry-wait', 'reentry-overlap', 'reentry-data-wait'),
                            help='hold a woken checkpoint while a hole or a data read resumes')
        parser.add_argument('--reserved-history-fault', choices=('refuse', 'resume', 'exhaust'),
                            help='inject one or two historical receipt read errors at a reserved checkpoint')
        parser.add_argument('--foreground-history-fault', choices=('refuse', 'resume', 'exhaust'),
                            help='inject historical receipt errors during foreground retirement before a write')
        parser.add_argument('--late-clean-flush', choices=('admit', 'defer'),
                            help='compare clean FLUSH before and after the last pin of a reserved checkpoint')
        parser.add_argument('--terminal-cross-hole', action='store_true',
                            help='read two blocks across the mapped and absent leaves during the terminal-hole probe')
        parser.add_argument("--resume-at", type=int, default=-1,
                            help="release the hold during this zero-based write, which must sync without a caller retry")
        parser.add_argument('--zeroout', choices=('resume', 'timeout', 'early-refusal'),
                            help='issue BLKZEROOUT at the boundary, with the selected pin-release rule')
        parser.add_argument('--flush-pair', choices=('success', 'fault', 'fault-one'),
                            help='join two ready FLUSHes; optionally fail before selection')
        parser.add_argument('--cold-pair', choices=('serial', 'success', 'fault'),
                            help='hold or fail the receipt reservation of the first ready raw FLUSH pair')
        parser.add_argument('--pair-mirror', action='store_true',
                            help='run a dedicated FLUSH probe on two mirrored raw members')
        parser.add_argument('--cold-receipts', choices=('count', 'fault', 'count-right', 'fault-right', 'provider-fault'),
                            help='probe the first dirty FLUSH after reopening a standalone owner')
        parser.add_argument('--edit-primary', choices=('write', 'fault', 'zero', 'zero-fault', 'discard', 'discard-fault'),
                            help='hold an edit during the committed leaf read')
        parser.add_argument('--edit-map-level', type=int, choices=range(1, 6), default=0,
                            help='set the primary edit map root level (zero-based)')
        bottom_hold = parser.add_mutually_exclusive_group()
        bottom_hold.add_argument('--bottom-flush-width', type=int, choices=range(3, 9), default=0,
                                 help='hold the last bottom node of a standalone FLUSH')
        bottom_hold.add_argument('--three-bottom-flush', action='store_const', const=3, dest='bottom_flush_width',
                                 help='equivalent to --bottom-flush-width 3')
        parser.add_argument('--flush-map-level', type=int, choices=range(1, 6), default=0,
                            help='hold the bottom predecessor map at the given root level (zero-based)')
        parser.add_argument('--edit-pair-boundary', choices=EDIT_BOUNDARIES,
                            help='hold the second leaf of a six-level edit across 256 MiB, 64 GiB, 4 PiB or 1 EiB')
        parser.add_argument('--flush-pair-boundary', choices=FLUSH_BOUNDARIES,
                            help='hold the second bottom map at the 256 MiB, 64 GiB or 1 EiB split')
        parser.add_argument('--pending-read', choices=('full', 'partial', 'wide-full', 'wide-partial', 'empty', 'mapped-hole', 'empty-overlay', 'known-holes', 'full-empty', 'full-empty-overlay', 'full-mapped-hole',
                                             'full-captured', 'full-captured-partial'),
                            help='read staged primary blocks while holding a sibling member sync')
        parser.add_argument('--unseeded-primary', action='store_true',
                            help='start with no volume map; hold first FLUSH encoding or probe receipt failure')
        parser.add_argument('--first-flush-pair', action='store_true',
                            help='start both participants without a committed map')
        parser.add_argument('--early-follower', choices=('wait', 'overlap'),
                            help='check follower packing before releasing the first member sync')
        parser.add_argument('--pair-in-flight', choices=('paired', 'serial', 'leader-first'),
                            help='hold the first pair while two later FLUSHes arrive under a second sync hold')
        parser.add_argument('--lone-ready', choices=('paired', 'serial'),
                            help='hold a lone map and count publications for two later FLUSHes')
        parser.add_argument('--late-serial', action='store_true',
                            help='start the second serial FLUSH after the pair has published')
        parser.add_argument('--credit-miss-pack', choices=('guarded', 'detached'),
                            help='hold both serial preparations and check whether the second holds the owner')
        parser.add_argument('--serial-credit', action='store_true',
                            help='issue two serial FLUSHes with the mirror ready slot full')
        parser.add_argument('--overflow-during-sync', action='store_true',
                            help='hold a clean mirror member sync and pack the third eligible FLUSH')
        parser.add_argument('--encode-during-sync', action='store_true',
                            help='hold a sibling member sync before encoding a first pair or packing a mirror pair')
        parser.add_argument('--hold-pair-encoding', action='store_true',
                            help='gate pair preparation on an instrumented build')
        parser.add_argument('--hold-pair-map', action='store_true',
                            help='hold the exact primary map during a populated FLUSH pair')
        parser.add_argument('--short-mirror-map', action='store_true',
                            help='shorten the peer copy after holding the first mirror map')
        parser.add_argument('--disjoint-pair-read', choices=('shared-pin', 'separate-pins'),
                            help='hold a cold third map while both FLUSH predecessors are pinned')
        parser.add_argument('--pair-refused-reads', type=int, choices=(1, 2),
                            help='count exact healthy-side map reads after clean pair refusal')
        parser.add_argument('--pair-refused-leader', action='store_true',
                            help='damage the leader instead and count follower map reads')
        parser.add_argument('--pair-map-level', type=int, choices=(1, 2, 3, 4, 5), default=0,
                            help='seed the pair with two to six map levels; a map hold targets the bottom node')
        parser.add_argument('--pair-map-split', choices=FLUSH_BOUNDARIES,
                            help='stage a second primary edit on a distinct bottom path')
        parser.add_argument('--packed-pair-owner', choices=('relock', 'keep', 'late-pack'),
                            help='check early packing and owner handoff for a ready FLUSH pair')
        parser.add_argument('--expired-turn', choices=('wait', 'overlap', 'wake-wait', 'wake-overlap', 'drain-resume', 'drain-timeout',
                                                        'settle-resume', 'settle-refuse'),
                            help='check clean FLUSH ordering during the standalone checkpoint drain')
        parser.add_argument('--first-follower-during-sync', action='store_true',
                            help='hold the empty-map follower with flush-pack-follower instrumentation')
        args = parser.parse_args()
        if args.cold_receipts == 'provider-fault' and any(
            value != parser.get_default(name) for name, value in vars(args).items()
            if name not in {'cli', 'scratch', 'cold_receipts'}
        ):
            parser.error('provider-fault requires a fresh singleton without other probes')
        if args.hosted_payload:
            allowed = {'cli', 'scratch', 'require_overlap', 'primary_blocks', 'hosted_payload', 'write_sibling'}
            if not args.require_overlap or args.primary_blocks not in (1, 8) or any(
                v != parser.get_default(k) for k, v in vars(args).items() if k not in allowed
            ):
                parser.error('--hosted-payload requires --require-overlap and the ordinary 1 or 8 block payload case')
        if args.cold_pair and (args.flush_pair != 'success' or any(
            value != parser.get_default(name) for name, value in vars(args).items()
            if name not in ('cli', 'scratch', 'cold_pair', 'flush_pair', 'pair_mirror')
        )):
            parser.error('--cold-pair requires --flush-pair success, optionally with --pair-mirror')
        if args.foreground_history_fault and any(
            value != parser.get_default(name) for name, value in vars(args).items()
            if name not in ('cli', 'scratch', 'foreground_history_fault')
        ):
            parser.error('--foreground-history-fault is a standalone probe; omit other options')
        mirror_read = (args.pair_mirror and (args.hold_volume_map or args.hold_volume_leaf)
                       and not (args.flush_primary or args.edit_primary))
        if args.first_follower_during_sync and not (args.encode_during_sync and args.first_flush_pair):
            parser.error('--first-follower-during-sync needs --encode-during-sync --first-flush-pair')
        if args.pair_map_split and (args.pair_map_level not in (3, 4, 5) or args.first_flush_pair):
            parser.error('--pair-map-split needs a populated pair with --pair-map-level 3, 4 or 5')
        deep_pair = args.pair_map_split == 'top'
        if deep_pair and (args.pair_map_level != 5 or not args.pair_mirror):
            parser.error('--pair-map-split top needs --pair-map-level 5 --pair-mirror')
        if args.pair_map_level and not args.flush_pair:
            parser.error('--pair-map-level needs --flush-pair')
        if args.hold_pair_map and (args.flush_pair != 'success' or args.first_flush_pair
                                   or args.hold_pair_encoding):
            parser.error('--hold-pair-map needs a populated --flush-pair success without an encoder hold')
        if args.short_mirror_map and (not args.pair_mirror or not (args.hold_pair_map
                or (args.flush_primary and (args.hold_volume_map or args.pack_during_sync))
                or (args.edit_primary == 'write' and args.hold_volume_leaf)
                or mirror_read)):
            parser.error('--short-mirror-map needs a bounded held mirror node')
        if args.disjoint_pair_read and (not args.hold_pair_map or args.pair_mirror or args.pair_refused_reads
                                        or args.wide_flush_map or args.pair_in_flight):
            parser.error('--disjoint-pair-read needs an ordinary singleton --hold-pair-map success')
        if args.pair_refused_leader and not args.pair_refused_reads:
            parser.error('--pair-refused-leader needs --pair-refused-reads')
        if args.pair_refused_reads and (not args.hold_pair_map or not args.require_overlap
                                       or args.pair_map_split or args.pair_mirror or args.pair_map_level):
            parser.error('--pair-refused-reads needs a flat singleton --hold-pair-map --require-overlap')
        if args.first_flush_pair and (not args.flush_pair or args.pair_mirror or args.unseeded_primary):
            parser.error('--first-flush-pair needs a singleton --flush-pair probe')
        if args.early_follower and not args.pair_in_flight:
            parser.error('--early-follower needs --pair-in-flight')
        if args.pair_in_flight and (args.flush_pair != 'success' or not args.pair_mirror or args.first_flush_pair
                                    or args.hold_pair_map or args.hold_pair_encoding or args.wide_flush_map
                                    or args.encode_during_sync or args.overflow_during_sync):
            parser.error('--pair-in-flight needs a populated mirror FLUSH pair without other holds')
        if args.lone_ready and (args.flush_pair != 'success' or not args.pair_mirror or not args.hold_pair_map
                                or args.pair_in_flight or args.packed_pair_owner or args.disjoint_pair_read
                                or args.pair_map_split or args.pair_map_level or args.short_mirror_map):
            parser.error('--lone-ready needs --flush-pair success --pair-mirror --hold-pair-map alone')
        if args.late_serial and not args.credit_miss_pack:
            parser.error('--late-serial needs --credit-miss-pack')
        if args.credit_miss_pack and not args.serial_credit:
            parser.error('--credit-miss-pack needs --serial-credit')
        if args.serial_credit and not args.overflow_during_sync:
            parser.error('--serial-credit needs --overflow-during-sync')
        if args.overflow_during_sync and (args.flush_pair != 'success' or not args.pair_mirror
                                         or args.first_flush_pair or args.wide_flush_map or args.encode_during_sync
                                         or args.hold_pair_encoding or args.hold_pair_map):
            parser.error('--overflow-during-sync needs a populated mirror FLUSH pair without other holds')
        if args.encode_during_sync and (not args.flush_pair or not (args.first_flush_pair or args.pair_mirror)
                                       or args.hold_pair_encoding or args.hold_pair_map or args.wide_flush_map):
            parser.error('--encode-during-sync requires a first FLUSH pair or a mirror pair without other holds')
        if args.hold_pair_encoding and args.flush_pair != 'success':
            parser.error('--hold-pair-encoding needs --flush-pair success')
        if args.unseeded_primary and not (args.cold_receipts or (args.flush_primary and args.write_sibling
                and not (args.hold_volume_map or args.hold_volume_leaf or args.hold_allocation_receipt
                         or args.hold_edit_copy or args.flush_map_level or args.flush_pair_boundary))):
            parser.error('--unseeded-primary needs --cold-receipts or --flush-primary --write-sibling without other holds')
        if args.hold_edit_copy and (args.edit_primary != 'write' or args.edit_pair_boundary
                                   or args.check_range_fallback):
            parser.error('--hold-edit-copy needs --edit-primary write without pair or read probes')
        if args.pending_read and (args.primary_blocks != 1 or args.hold_volume_map or args.hold_volume_leaf
                                  or args.hold_allocation_receipt or args.check_range_fallback or args.mapped_hole
                                  or args.absent_leaf or args.flush_primary or args.fault_flush_map or args.write_sibling
                                  or args.exhaust_while_pinned or args.resume_at != -1 or args.zeroout or args.flush_pair
                                  or args.cold_receipts or args.edit_primary or args.edit_map_level or args.flush_map_level
                                  or args.pair_mirror or args.edit_pair_boundary or args.flush_pair_boundary):
            parser.error('--pending-read can only be combined with --require-overlap')
        if args.edit_pair_boundary and (not args.edit_primary or args.edit_map_level != 5
                                        or args.primary_blocks != 1 or args.check_range_fallback):
            parser.error('--edit-pair-boundary needs --edit-primary --edit-map-level 5 and no read options')
        if args.flush_pair_boundary and (not args.flush_primary or args.flush_map_level not in (3, 4, 5)
                                         or args.primary_blocks != 1):
            parser.error('--flush-pair-boundary needs --flush-primary --flush-map-level 3, 4 or 5 and the default block count')
        if args.flush_pair_boundary == 'top' and args.flush_map_level != 5:
            parser.error('--flush-pair-boundary top requires --flush-map-level 5')
        pair_boundary = (EDIT_BOUNDARIES[args.edit_pair_boundary] if args.edit_pair_boundary
                         else FLUSH_BOUNDARIES.get(args.flush_pair_boundary))
        if args.interior_read and (not (args.hold_volume_map or args.hold_volume_leaf)
                                   or args.cross_leaf_map or args.edit_map_level or args.flush_map_level
                                   or args.edit_primary or args.flush_primary or args.flush_pair
                                   or args.pending_read or args.cold_receipts):
            parser.error('--interior-read requires a clean map or leaf hold')
        if args.edit_map_level and not args.edit_primary:
            parser.error('--edit-map-level requires --edit-primary')
        if args.bottom_flush_width and (not args.flush_primary or not args.hold_volume_map
                                        or not args.flush_map_level or pair_boundary
                                        or args.wide_flush_map or args.pair_mirror or args.unseeded_primary
                                        or args.primary_blocks != 1):
            parser.error('the bottom-node probe requires a standalone hold with --flush-map-level')
        if args.flush_map_level and not args.flush_primary:
            parser.error('--flush-map-level requires --flush-primary')
        if (args.edit_primary and args.edit_primary.split('-')[0] in ('zero', 'discard')
                and (args.primary_blocks != 256 or pair_boundary or args.edit_map_level)):
            parser.error('zero and discard probes need a 1 MiB edit on the default map')
        full_hole = (args.primary_blocks * BLOCK in (ABSENT_LEAF // 2, ABSENT_LEAF) and args.mapped_hole
                     and args.hold_volume_leaf and not args.edit_primary and not args.flush_primary
                     and not args.pending_read and not pair_boundary and args.resume_at < 0)
        if (args.primary_blocks > 64 and not full_hole
                and (not args.edit_primary or not args.hold_volume_leaf or pair_boundary)):
            parser.error('large requests require the single-leaf overwrite or large mapped-hole probe')
        if args.edit_primary and (not (args.hold_volume_leaf or args.hold_edit_copy) or not args.write_sibling
                or args.flush_primary or args.fault_flush_map or args.exhaust_while_pinned
                or args.absent_leaf or args.mapped_hole or args.primary_blocks not in (1, 128, 129, 256)):
            parser.error('--edit-primary requires a leaf or copy hold and --write-sibling on a populated range')
        if (args.flush_pair or args.cold_receipts) and ((args.require_overlap and not (args.hold_pair_encoding or args.hold_pair_map or args.encode_during_sync or args.overflow_during_sync))
                or args.primary_blocks != 1 or args.hold_volume_map
                or args.hold_volume_leaf or args.hold_allocation_receipt or args.check_range_fallback
                or args.mapped_hole or args.absent_leaf or args.flush_primary or args.fault_flush_map
                or args.write_sibling or args.exhaust_while_pinned or args.resume_at != -1 or args.zeroout):
            parser.error('the dedicated FLUSH probes cannot be combined with read-progress probes')
        if args.flush_pair == 'fault-one' and not args.pair_mirror:
            parser.error('--flush-pair fault-one requires --pair-mirror')
        if args.short_padded_pair:
            if not args.pair_mirror:
                parser.error('--short-padded-pair requires --pair-mirror')
            args.mapped_padding = {'same': 'short-padded-pair', 'cross': 'cross-short-padded-pair',
                                   'wide-gap': 'short-padded-wide-gap'}[args.short_padded_pair]
        mirror_receipt = args.pair_mirror and args.hold_allocation_receipt
        if mirror_receipt and (not args.write_sibling or args.staged_receipt
                               or not (args.mapped_padding == 'small' or args.short_padded_pair or args.absent_neighbor
                                       or args.same_leaf_receipt or args.cross_leaf_receipt)):
            parser.error('mirror receipt holds need --write-sibling with a padded, adjacent-hole or two-allocation read')
        if args.pair_mirror and not (args.flush_pair or args.cold_receipts or args.flush_primary
                or (args.edit_primary == 'write' and args.hold_volume_leaf) or mirror_read or mirror_receipt):
            parser.error('--pair-mirror requires a dedicated FLUSH or node hold')
        if mirror_read and (not args.write_sibling or args.check_range_fallback or args.exhaust_while_pinned
                            or args.resume_at >= 0 or args.absent_leaf or args.mapped_hole):
            parser.error('mirror read hold needs a populated primary and --write-sibling')
        if args.pair_mirror and args.fault_flush_map:
            parser.error('--fault-flush-map damages only one copy; use a singleton')
        if args.cold_receipts in ('count-right', 'fault-right') and not args.pair_mirror:
            parser.error('right member probes require --pair-mirror')
        if args.flush_pair and args.cold_receipts:
            parser.error('--flush-pair and --cold-receipts are separate probes')
        if args.packed_pair_owner and (args.flush_pair not in ('success', 'fault')
                                       or args.hold_pair_encoding
                                       or args.encode_during_sync or args.overflow_during_sync
                                       or args.pair_in_flight or args.wide_flush_map):
            parser.error('--packed-pair-owner needs a FLUSH pair without other packing holds')
        if args.packed_pair_owner == 'late-pack' and (args.pair_mirror or args.first_flush_pair):
            parser.error('late packing is the populated singleton control')
        if args.expired_turn:
            zeroout = 'resume' if args.expired_turn in ('drain-resume', 'settle-resume') else 'timeout'
            if (args.zeroout != zeroout or not args.hold_volume_leaf or args.hold_edit_decode
                    or args.hold_read_decode or args.hold_payload_assembly):
                parser.error(f'--expired-turn needs a leaf hold and --zeroout {zeroout} without another hold')
        if args.zeroout and args.resume_at < 1:
            parser.error('--zeroout requires at least one synced write before --resume-at')
        if args.resume_at != -1 and (not args.exhaust_while_pinned or not 0 <= args.resume_at < 512):
            parser.error('--resume-at requires --exhaust-while-pinned and a write index below 512')
        if args.hold_edit_decode and (args.resume_at < 0 or args.primary_blocks != 1 or args.edit_primary
                                     or args.zeroout or args.flush_primary or args.pending_read):
            parser.error('--hold-edit-decode requires a single-block edit and an ordinary --resume-at probe')
        if args.hold_read_decode and (args.resume_at < 0 or args.edit_primary or args.zeroout
                                      or args.flush_primary or args.pending_read):
            parser.error('--hold-read-decode requires a clean read and an ordinary --resume-at probe')
        if args.hold_payload_assembly and (args.resume_at < 0 or args.primary_blocks != 8 or args.edit_primary
                                          or args.zeroout or args.flush_primary or args.pending_read
                                          or args.hold_volume_leaf or args.hold_volume_map
                                          or args.hold_allocation_receipt or args.hold_edit_copy):
            parser.error('--hold-payload-assembly needs an ordinary 8-block --resume-at probe without another hold')
        if args.terminal_hole and (not args.hold_volume_leaf or not args.exhaust_while_pinned
                                  or args.resume_at < 0 or args.zeroout or args.expired_turn or args.pair_mirror
                                  or args.hold_edit_decode or args.hold_read_decode or args.hold_payload_assembly
                                  or args.mapped_hole != (not args.terminal_hole.endswith('data-wait'))):
            parser.error('--terminal-hole requires a singleton leaf hold and pressure write; use --mapped-hole unless data-wait')
        if args.reserved_history_fault and (args.terminal_hole != 'overlap' or args.late_clean_flush):
            parser.error('--reserved-history-fault requires a terminal hole without the late FLUSH probe')
        if args.late_clean_flush and args.terminal_hole != 'overlap':
            parser.error('--late-clean-flush requires --terminal-hole overlap and the third seeded volume')
        if args.exhaust_while_pinned and (not (args.hold_volume_leaf or args.hold_payload_assembly) or args.write_sibling
                or args.absent_leaf or (args.mapped_hole and not args.terminal_hole)
                or args.check_range_fallback or args.require_overlap):
            parser.error('--exhaust-while-pinned requires a leaf or payload hold without other probes')
        if args.absent_leaf and not args.hold_volume_map:
            parser.error('--absent-leaf requires --hold-volume-map')
        if args.mapped_hole and not (args.hold_volume_map or args.hold_volume_leaf):
            parser.error('--mapped-hole requires a map or leaf hold')
        if args.fault_flush_map and (not args.flush_primary or args.write_sibling):
            parser.error('--fault-flush-map requires --flush-primary and a sibling read')
        if args.short_flush_map and (not args.hold_serial_pack or args.pair_mirror or args.flush_pair_boundary):
            parser.error('--short-flush-map requires a single-path singleton --hold-serial-pack probe')
        if args.short_map_occupied and (not args.short_flush_map or args.flush_pair or args.pack_during_sync
                                        or args.wide_flush_map or args.unseeded_primary or not args.write_sibling):
            parser.error('--short-map-occupied requires the singleton short-map probe with --write-sibling')
        if deep_pair and args.expect_generations:
            if args.flush_pair != 'success' or args.expect_generations != 2 or args.hold_pair_map:
                parser.error('the serial top-split baseline needs --flush-pair success without a map hold')
        elif bool(args.expect_generations) != bool(args.wide_flush_map and args.flush_pair):
            parser.error('--expect-generations is required with --wide-flush-map --flush-pair')
        if args.wide_flush_map and args.flush_pair and (args.flush_pair != 'success' or args.first_flush_pair
                                                       or args.hold_pair_encoding or args.hold_pair_map
                                                       or args.pair_map_level or args.pair_map_split):
            parser.error('--wide-flush-map needs a populated --flush-pair success without other holds')
        if args.wide_flush_map and not args.flush_pair and (not args.flush_primary or args.flush_map_level != 4
                                   or args.flush_pair_boundary or args.fault_flush_map or args.short_flush_map
                                   or args.unseeded_primary or (args.hold_volume_map and args.pair_mirror)):
            parser.error('--wide-flush-map requires a populated five-level serial FLUSH probe')
        if args.pack_during_sync and (not args.hold_serial_pack or args.primary_blocks != 1 or args.write_sibling
                or not (args.wide_flush_map or (args.flush_pair_boundary == 'top' and not args.pair_mirror)
                        or (args.flush_pair_boundary == 'outer' and args.pair_mirror))):
            parser.error('--pack-during-sync needs a wide or split serial packing hold')
        if args.hold_serial_pack and (not args.flush_primary or not (args.flush_pair_boundary or args.short_flush_map or args.wide_flush_map)
                                      or args.fault_flush_map or args.unseeded_primary):
            parser.error('--hold-serial-pack needs a populated split --flush-primary without map fault injection')
        if args.flush_primary and (not (args.hold_volume_map or args.unseeded_primary or args.hold_serial_pack) or args.absent_leaf
                or args.mapped_hole or args.check_range_fallback):
            parser.error('--flush-primary requires --hold-volume-map with populated data')
        if args.staged_receipt and (not args.hold_allocation_receipt or args.primary_blocks != 8
                                    or args.write_sibling or args.absent_leaf or args.mapped_hole
                                    or args.flush_primary or args.flush_pair or args.edit_primary
                                    or args.pending_read or args.exhaust_while_pinned):
            parser.error('--staged-receipt needs the 8-block receipt hold without other probes')
        if args.cross_leaf_receipt or args.same_leaf_receipt:
            if (not args.hold_allocation_receipt or args.primary_blocks != 1 or pair_boundary
                    or args.staged_receipt or args.pending_read or args.absent_leaf or args.mapped_hole
                    or args.flush_primary or args.flush_pair or args.edit_primary
                    or args.exhaust_while_pinned):
                parser.error('the two-allocation probe needs the receipt hold without other probes')
            pair_boundary = ALLOCATION if args.same_leaf_receipt else ABSENT_LEAF
        cross_leaf_level = 0
        if args.cross_leaf_map:
            if (not args.hold_volume_leaf or pair_boundary or args.primary_blocks != 1
                    or args.absent_leaf or args.mapped_hole or args.flush_primary or args.flush_pair
                    or args.edit_primary or args.pending_read or args.exhaust_while_pinned
                    or args.check_range_fallback):
                parser.error('--cross-leaf-map requires a clean leaf hold')
            cross_leaf_level = {'flat': 0, 'split': 3, 'over-budget': 5}[args.cross_leaf_map]
            pair_boundary = 1 << (20 + 8 * cross_leaf_level)
        if args.absent_neighbor:
            if (not args.hold_allocation_receipt or pair_boundary or args.primary_blocks != 1
                    or args.staged_receipt or args.absent_leaf or args.mapped_hole
                    or args.flush_primary or args.flush_pair or args.edit_primary
                    or args.pending_read or args.exhaust_while_pinned):
                parser.error('--absent-neighbor requires a clean receipt hold')
            pair_boundary = ABSENT_LEAF
        if args.full_cross_absent_leaf:
            args.mapped_padding = f'cross-absent-{args.full_cross_absent_leaf}'
        if args.full_cross_pair_beside_hole:
            args.mapped_padding = f'cross-pair-{args.full_cross_pair_beside_hole}'
        if args.full_cross_mapped_hole:
            args.mapped_padding = f'cross-mapped-hole-{args.full_cross_mapped_hole}'
        if args.mapped_padding and (not args.hold_allocation_receipt or pair_boundary or args.primary_blocks != 1
                                    or args.staged_receipt or args.absent_leaf or args.mapped_hole
                                    or args.flush_primary or args.flush_pair or args.edit_primary
                                    or args.pending_read or args.exhaust_while_pinned):
            parser.error('--mapped-padding requires a clean receipt hold')
        if args.check_range_fallback and (args.absent_leaf or args.mapped_hole):
            parser.error('--check-range-fallback requires populated data')
        if args.terminal_cross_hole and (args.terminal_hole not in ('wait', 'overlap')
                                         or args.primary_blocks != 1 or pair_boundary):
            parser.error('--terminal-cross-hole selects two blocks; use it with a terminal hole verdict and no other shape')
        offset = ABSENT_LEAF if args.absent_leaf else ALLOCATION if args.mapped_hole else OFFSET
        if args.terminal_cross_hole:
            offset = ABSENT_LEAF - BLOCK
        if pair_boundary:
            offset = pair_boundary - BLOCK
        if args.short_padded_pair:
            offset = ABSENT_LEAF - 3 * BLOCK if args.short_padded_pair == 'cross' else BLOCK
        elif args.mapped_padding == 'cross-short':
            offset = ABSENT_LEAF - 6 * BLOCK
        elif args.mapped_padding and args.mapped_padding.startswith('cross'):
            offset = ABSENT_LEAF // 2
        elif args.mapped_padding in ('many-shared', 'many-two'):
            offset = ABSENT_LEAF + BLOCK
        elif args.mapped_padding in ('short-shared', 'short-two'):
            offset = BLOCK
        elif args.mapped_padding:
            offset = 0 if args.mapped_padding == 'small' else ABSENT_LEAF
        primary_blocks = (6 if args.short_padded_pair == 'wide-gap' else 5 if args.short_padded_pair else
                          12 if args.mapped_padding == 'cross-short' else
                          6 if args.mapped_padding in ('short-shared', 'short-two') else
                          ABSENT_LEAF // (2 * BLOCK) if args.mapped_padding in ('many-shared', 'many-two') else
                          ABSENT_LEAF // BLOCK if args.mapped_padding and args.mapped_padding != 'small' else
                          MAPPED_PADDING_DATA // BLOCK + 2 if args.mapped_padding else
                          3 if args.same_leaf_receipt else 2 if pair_boundary or args.terminal_cross_hole else args.primary_blocks)
        run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True),
            args.require_overlap, primary_blocks, args.hold_allocation_receipt,
            args.check_range_fallback, args.hold_volume_map, args.hold_volume_leaf, offset, args.write_sibling,
            args.exhaust_while_pinned, args.resume_at, args.zeroout, args.flush_primary,
            args.fault_flush_map, args.flush_pair, args.cold_receipts, args.edit_primary,
            args.interior_read or args.edit_map_level or args.flush_map_level or cross_leaf_level,
            args.pair_mirror, pair_boundary, args.pending_read, args.hold_edit_copy, args.unseeded_primary,
            args.first_flush_pair, args.hold_pair_encoding, args.hold_pair_map, args.pair_map_level,
            FLUSH_BOUNDARIES.get(args.pair_map_split), args.hold_edit_decode, args.hold_read_decode, args.hold_payload_assembly,
            args.hold_serial_pack, args.short_flush_map, args.wide_flush_map, args.expect_generations, args.pack_during_sync, args.encode_during_sync,
            args.overflow_during_sync, args.serial_credit, args.credit_miss_pack, args.late_serial, args.pair_in_flight, args.early_follower, args.expired_turn, args.packed_pair_owner, args.staged_receipt, args.cross_leaf_receipt, args.same_leaf_receipt, args.interior_read, args.cross_leaf_map, args.absent_neighbor, args.mapped_padding, args.bottom_flush_width, args.short_map_occupied, args.first_follower_during_sync, args.pair_refused_reads, args.pair_refused_leader, args.disjoint_pair_read, args.short_mirror_map, args.terminal_hole, args.late_clean_flush, args.reserved_history_fault, args.foreground_history_fault, args.cold_pair, args.lone_ready, args.hosted_payload)
