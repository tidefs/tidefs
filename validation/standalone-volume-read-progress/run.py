#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold one standalone volume member read and probe a sibling volume."""

import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
from select import select
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time


BLOCK = 4096
ALLOCATION = 64 << 10
OFFSET = 2 * BLOCK
ABSENT_LEAF = 1 << 20
VOLUME_BYTES = 64 << 20


def payload(label):
    return hashlib.shake_256(f"standalone sibling {label}".encode()).digest(ALLOCATION)


def actor(label, path, length, offset, write):
    access = os.O_RDWR if write else os.O_RDONLY
    fd = os.open(path, access | os.O_DIRECT | os.O_CLOEXEC)
    try:
        print("open", flush=True)
        assert sys.stdin.buffer.read(1) == b"g"
        with mmap.mmap(-1, length) as buf:
            print("issuing", flush=True)
            if write:
                buf[:] = payload('sibling-append')[:length]
                assert os.pwritev(fd, [buf], offset) == length
                os.fsync(fd)
                print("synced", flush=True)
                return
            assert os.preadv(fd, [buf], offset) == length
            expected = bytes(length) if offset >= ALLOCATION else payload(label)[offset:offset + length]
            assert buf[:] == expected
        print("verified", flush=True)
    finally:
        os.close(fd)


def direct_write(path, data):
    fd = os.open(path, os.O_RDWR | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with mmap.mmap(-1, len(data)) as buf:
            buf[:] = data
            assert os.pwritev(fd, [buf], 0) == len(data)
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


def check_range_fallback(member, disk, allocation, receipt, blocks):
    length = blocks * BLOCK
    expected = payload('primary')[OFFSET:OFFSET + length]
    fd = os.open(disk, os.O_RDONLY | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with Path(member).open('r+b', buffering=0) as backing, mmap.mmap(-1, length) as page:
            def set_byte(at, byte):
                assert os.pwrite(backing.fileno(), byte, at) == 1
                os.fsync(backing.fileno())

            original_receipt = os.pread(backing.fileno(), 1, receipt)
            original_data = os.pread(backing.fileno(), 1, allocation)
            assert original_receipt == b'T' and original_data == payload('primary')[:1]
            try:
                set_byte(receipt, b'!')
                # The guarded range path can still verify the whole allocation
                # against the authenticated leaf when the receipt is unreadable.
                assert os.preadv(fd, [page], OFFSET) == length and page[:] == expected
                print('unreadable receipt: guarded range exact', flush=True)
                # Damage a byte outside the requested slice of that allocation.
                set_byte(allocation, bytes([original_data[0] ^ 1]))
                sentinel = b'\xa7' * length
                page[:] = sentinel
                try:
                    os.preadv(fd, [page], OFFSET)
                except OSError as error:
                    assert error.errno in (errno.EIO, errno.EINVAL), error
                    assert page[:] == sentinel
                else:
                    raise AssertionError('damaged allocation returned a range')
            finally:
                set_byte(allocation, original_data)
                set_byte(receipt, original_receipt)
            assert os.preadv(fd, [page], OFFSET) == length and page[:] == expected
    finally:
        os.close(fd)
    print('damaged allocation refused without a reply; restored range exact', flush=True)


def map_positions(image, allocation):
    # The fixture has one leaf of one span and a level-zero map of one child.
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
        at, _ = parent(b'TFSVMAP1\x01\0\0\x01\0\0' + leaf)
        return at, leaf_at


def check_warmed_mapping(member, disk, at, leaf):
    # Warm these paths on the same attachment before damaging one node.
    checks = ((OFFSET, payload('primary')[OFFSET:OFFSET + BLOCK]), (ABSENT_LEAF, bytes(BLOCK)))
    if leaf:
        checks += ((ALLOCATION, bytes(BLOCK)),)
    magic = b'TFSVSP01' if leaf else b'TFSVMAP1'
    fd = os.open(disk, os.O_RDONLY | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with Path(member).open('r+b', buffering=0) as backing, mmap.mmap(-1, BLOCK) as page:
            for offset, expected in checks:
                assert os.preadv(fd, [page], offset) == BLOCK and page[:] == expected
            assert os.pread(backing.fileno(), 8, at) == magic
            # Change the referenced object key, not the record header.
            child = at + (18 if leaf else 14)
            old = os.pread(backing.fileno(), 1, child)
            sentinel = b'\xa7' * BLOCK
            try:
                assert os.pwrite(backing.fileno(), bytes([old[0] ^ 1]), child) == 1
                os.fsync(backing.fileno())
                for offset, expected in checks:
                    if leaf and offset == ABSENT_LEAF:
                        # This request must not read the damaged leaf.
                        assert os.preadv(fd, [page], offset) == BLOCK and page[:] == expected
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
                assert os.preadv(fd, [page], offset) == BLOCK and page[:] == expected
    finally:
        os.close(fd)
    if leaf:
        print('warm data and mapped hole refused damaged leaf; absent-leaf hole still exact; restored bytes exact', flush=True)
    else:
        print('warm populated and sparse reads refused damaged map; restored bytes exact', flush=True)


def run(cli, scratch, require_overlap, primary_blocks, hold_receipt, check_receipt, hold_map, hold_leaf, offset, write_sibling):
    if os.geteuid() != 0:
        raise ValueError("run as root in a disposable Linux guest")
    if not Path("/dev/ublk-control").is_char_device():
        raise ValueError("Linux ublk control is required")
    if list(Path("/sys/class/block").glob("ublkb*")):
        raise ValueError("another ublk device is active")
    clean_env = dict(os.environ)
    clean_env.pop("LD_PRELOAD", None)
    env = dict(clean_env, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="53" * 32)
    row = Path(tempfile.mkdtemp(prefix="standalone-read-progress-", dir=scratch))
    image = row / "member"
    with image.open("xb") as f:
        f.truncate(256 << 20)
    pool = "qastand" + secrets.token_hex(4)
    volumes = ("primary", "sibling")
    targets = {volume: f"{pool}/{volume}" for volume in volumes}
    arm, held, release = (row / name for name in ("arm", "held", "release"))
    os.mkfifo(release, 0o600)
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    interposer = row / "stall.so"
    sp.run([
        "cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
        "-o", interposer, Path(__file__).parents[1] / "local-read-progress/stall.c", "-ldl",
    ], check=True, timeout=30, env=clean_env)
    member = owner = sibling = first = second = None

    def ctl(*args):
        return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)

    def ok(*args):
        result = ctl(*args)
        assert result.returncode == 0, (args, result.stderr, result.stdout)
        return result

    def attachments():
        result = ctl("pool", "status", pool, "--json")
        if result.returncode != 0:
            return {}
        status = json.loads(result.stdout)
        return {
            attachment["volume"]: Path(attachment["device"])
            for attachment in status.get("block_attachments", [])
            if attachment.get("device")
        }

    def wait_attached(processes):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            assert all(process.poll() is None for process in processes), [
                process.poll() for process in processes
            ]
            found = attachments()
            if set(found) == set(volumes) and all(path.is_block_device() for path in found.values()):
                return found
            time.sleep(.025)
        raise AssertionError("standalone sibling attachment deadline expired")

    def attach(owner_env, phase):
        nonlocal owner, sibling
        with (row / f"{phase}.owner.log").open("xb") as log:
            owner = sp.Popen([
                cli, "block", "attach", targets["primary"], "--devices", member,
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
        with (row / f"{phase}.sibling.log").open("xb") as log:
            sibling = sp.Popen([
                cli, "block", "attach", targets["sibling"], "--queue-depth", "8",
            ], env=env, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        return wait_attached((owner, sibling))

    def stop(devices):
        nonlocal owner, sibling
        owner.send_signal(signal.SIGTERM)
        assert sibling.wait(timeout=60) == 0
        assert owner.wait(timeout=60) == 0
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and any(path.exists() for path in devices.values()):
            time.sleep(.025)
        assert not any(path.exists() for path in devices.values())
        owner = sibling = None

    def start_actor(label, path, blocks, offset=OFFSET, write=False):
        process = sp.Popen([
            sys.executable, __file__, "actor", label, path, str(blocks * BLOCK), str(offset), str(int(write)),
        ], env=clean_env, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
        assert select([process.stdout], [], [], 5)[0]
        assert process.stdout.readline() == b"open\n"
        return process

    try:
        member = sp.check_output([
            "losetup", "--find", "--show", image,
        ], text=True, timeout=10).strip()
        sp.run(["udevadm", "settle", "--timeout=10"], check=True, timeout=12)
        ok("pool", "create", pool, "--no-mount", "--devices", member)
        for volume in volumes:
            ok("volume", "create", targets[volume], "--size", str(VOLUME_BYTES), "--devices", member)
        devices = attach(env, "seed")
        for volume in volumes:
            direct_write(devices[volume], payload(volume))
            direct_check(devices[volume], payload(volume))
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
        if hold_receipt or check_receipt or hold_map or hold_leaf:
            allocation, receipt = allocation_positions(image, payload('primary'))
        if hold_receipt:
            receipt_offset = row / 'receipt-offset'
            receipt_offset.write_text(str(receipt))
            probed_env.update(TIDEFS_TEST_STALL_MANIFEST='receipt',
                              TIDEFS_TEST_STALL_RECEIPT_OFFSET=str(receipt_offset))
        held_read = 'allocation receipt' if hold_receipt else 'payload'
        if hold_map or hold_leaf:
            map_at, leaf_at = map_positions(image, allocation)
            node = leaf_at if hold_leaf else map_at
            node_offset = row / 'node-offset'
            node_offset.write_text(str(node))
            probed_env.update(TIDEFS_TEST_STALL_MANIFEST='volume-leaf' if hold_leaf else 'volume-map',
                              TIDEFS_TEST_STALL_MAP_OFFSET=str(node_offset))
            held_read = 'volume leaf' if hold_leaf else 'volume map'
        devices = attach(probed_env, "probe")
        first = start_actor("primary", devices["primary"], primary_blocks, offset)
        second = start_actor("sibling", devices["sibling"], 1,
                             ALLOCATION if write_sibling else OFFSET, write_sibling)
        verified = b"synced\n" if write_sibling else b"verified\n"
        operation = 'synced write' if write_sibling else 'read'
        arm.touch(exist_ok=False)
        first.stdin.write(b"g")
        first.stdin.flush()
        assert select([first.stdout], [], [], 5)[0]
        assert first.stdout.readline() == b"issuing\n"
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and not held.exists() and first.poll() is None:
            time.sleep(.01)
        assert held.exists() and first.poll() is None, "no held standalone member read"
        second.stdin.write(b"g")
        second.stdin.flush()
        assert select([second.stdout], [], [], 5)[0]
        assert second.stdout.readline() == b"issuing\n"
        overlap = bool(select([second.stdout], [], [], 1.5)[0])
        if overlap:
            assert second.stdout.readline() == verified
        assert overlap == require_overlap, (
            f"sibling {operation} completed during held {held_read}" if overlap
            else f"sibling {operation} waited behind the Pool owner during held {held_read}"
        )
        assert first.poll() is None, "held read returned before release"
        os.write(gate, b"g")
        assert select([first.stdout], [], [], 15)[0]
        assert first.stdout.readline() == b"verified\n"
        if not overlap:
            assert select([second.stdout], [], [], 15)[0]
            assert second.stdout.readline() == verified
        assert first.wait(timeout=15) == second.wait(timeout=15) == 0
        first = second = None
        if check_receipt:
            check_range_fallback(member, devices['primary'], allocation, receipt, primary_blocks)
        if hold_map or hold_leaf:
            check_warmed_mapping(member, devices['primary'], node, hold_leaf)
        stop(devices)

        devices = attach(env, "reopen")
        for volume in volumes:
            direct_check(devices[volume], payload(volume))
        if write_sibling:
            direct_check(devices["sibling"], payload("sibling-append")[:BLOCK], ALLOCATION)
        stop(devices)
        print(
            f"standalone sibling {operation} completed during held {held_read}"
            if overlap else f"standalone sibling {operation} waited behind the Pool owner during held {held_read}",
            flush=True,
        )
        print("exact direct bytes after clean reopen", flush=True)
    finally:
        try:
            os.write(gate, b"g")
        except OSError:
            pass
        for process in (first, second, sibling, owner):
            if process is not None and process.poll() is None:
                process.kill()
                process.wait(timeout=10)
        os.close(gate)
        if member is not None:
            sp.run(["losetup", "--detach", member], check=True, timeout=10)


if __name__ == "__main__":
    if len(sys.argv) == 7 and sys.argv[1] == "actor":
        actor(sys.argv[2], sys.argv[3], int(sys.argv[4]), int(sys.argv[5]), sys.argv[6] == "1")
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("cli", type=Path)
        parser.add_argument("scratch", type=Path)
        parser.add_argument("--require-overlap", action="store_true")
        parser.add_argument("--primary-blocks", type=int, choices=(1, 8), default=1)
        hold = parser.add_mutually_exclusive_group()
        hold.add_argument("--hold-volume-map", action="store_true",
                          help="hold the first read of the primary volume map")
        hold.add_argument("--hold-volume-leaf", action="store_true",
                          help="hold the first read of the primary span leaf")
        hold.add_argument("--hold-allocation-receipt", action="store_true",
                            help="hold the first read of the primary allocation's exact receipt")
        parser.add_argument("--check-range-fallback", action="store_true",
                            help="check the guarded range with an unreadable receipt and damaged data")
        hole = parser.add_mutually_exclusive_group()
        hole.add_argument("--mapped-hole", action="store_true",
                          help="read a sparse range in the existing leaf")
        hole.add_argument("--absent-leaf", action="store_true",
                            help="read a sparse range that requires the map but no leaf")
        parser.add_argument("--write-sibling", action="store_true",
                            help="append and fsync a 4 KiB block on the sibling during the hold")
        args = parser.parse_args()
        if args.absent_leaf and not args.hold_volume_map:
            parser.error('--absent-leaf requires --hold-volume-map')
        if args.mapped_hole and not (args.hold_volume_map or args.hold_volume_leaf):
            parser.error('--mapped-hole requires a map or leaf hold')
        if args.check_range_fallback and (args.absent_leaf or args.mapped_hole):
            parser.error('--check-range-fallback requires populated data')
        offset = ABSENT_LEAF if args.absent_leaf else ALLOCATION if args.mapped_hole else OFFSET
        run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True),
            args.require_overlap, args.primary_blocks, args.hold_allocation_receipt,
            args.check_range_fallback, args.hold_volume_map, args.hold_volume_leaf, offset, args.write_sibling)
