#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check named ublk reads after an indexed payload record header is damaged."""

import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import signal
import struct
import subprocess as sp
import tempfile
import time

PAGE = 4096
MIB = 1 << 20
HEADER_BYTES = 96
TARGET = hashlib.shake_256(b"named ublk damaged record target").digest(64 << 10)
GUARD = hashlib.shake_256(b"named ublk damaged record guard").digest(64 << 10)
TARGET_OFFSET = 0
GUARD_OFFSET = 4 << 20

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("scratch", type=Path)
args = parser.parse_args()
cli = args.binary.resolve(strict=True)
scratch = args.scratch.resolve(strict=True)
assert __debug__ and os.geteuid() == 0 and Path("/dev/ublk-control").is_char_device()
assert os.readlink("/proc/self/ns/mnt") != os.readlink("/proc/1/ns/mnt")
assert sp.check_output(["findmnt", "-rn", "-M", "/run/tidefs", "-o", "FSTYPE"],
                       text=True, timeout=5).strip() == "tmpfs"
assert not any(Path("/run/tidefs").iterdir())
assert cli.is_file() and os.access(cli, os.X_OK)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="63" * 32)
env.pop("LD_PRELOAD", None)
case = Path(tempfile.mkdtemp(prefix="record-header-", dir=scratch))
image, hits = case / "member.img", case / "records.txt"
name = "qarecord" + secrets.token_hex(4)
target = f"{name}/test"
member = None
owner = None


def ctl(*command):
    return sp.run([cli, *command], env=env, text=True, capture_output=True, timeout=30)


def ok(*command):
    result = ctl(*command)
    assert result.returncode == 0, (command, result.returncode, result.stdout, result.stderr)
    return result.stdout


def start(phase, *, read_only=True):
    global owner
    log = case / f"{phase}.log"
    with log.open("xb") as output:
        owner = sp.Popen(
            [cli, "block", "attach", target, "--devices", member, "--queue-depth", "8"],
            env=env,
            stdin=sp.DEVNULL,
            stdout=output,
            stderr=sp.STDOUT,
        )
    end = time.monotonic() + 30
    while time.monotonic() < end:
        assert owner.poll() is None, log.read_text()
        status = ctl("pool", "status", name, "--json")
        if status.returncode == 0:
            for attachment in json.loads(status.stdout).get("block_attachments", []):
                if attachment["volume"] == "test" and attachment.get("device"):
                    device = Path(attachment["device"])
                    if device.is_block_device():
                        mode = sp.check_output(["blockdev", "--getro", device], timeout=10).strip()
                        assert mode == (b"1" if read_only else b"0"), (phase, mode)
                        return device
        time.sleep(0.025)
    raise AssertionError(log.read_text())


def stop(device):
    global owner
    owner.send_signal(signal.SIGTERM)
    assert owner.wait(timeout=45) == 0
    owner = None
    end = time.monotonic() + 10
    while device.exists() and time.monotonic() < end:
        time.sleep(0.025)
    assert not device.exists(), device


def direct_read(device, offset, expected, failure=None):
    fd = os.open(device, os.O_RDONLY | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with mmap.mmap(-1, len(expected)) as buffer:
            sentinel = b"!" * len(buffer)
            buffer[:] = sentinel
            try:
                count = os.preadv(fd, [buffer], offset)
            except OSError as error:
                assert failure == error.errno, (failure, error)
                assert buffer[:] == sentinel, "failed read exposed bytes"
            else:
                assert failure is None, ("read must fail", count)
                assert count == len(buffer) and buffer[:] == expected
    finally:
        os.close(fd)


def seed(device, offset, payload):
    fd = os.open(device, os.O_WRONLY | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with mmap.mmap(-1, len(payload)) as buffer:
            buffer[:] = payload
            assert os.pwritev(fd, [buffer], offset) == len(buffer)
        os.fsync(fd)
    finally:
        os.close(fd)


def locate(payload):
    with image.open("rb") as backing, mmap.mmap(backing.fileno(), 0, access=mmap.ACCESS_READ) as media:
        at = media.find(payload)
        assert at >= HEADER_BYTES and media.find(payload, at + 1) == -1, at
        header = media[at - HEADER_BYTES:at]
        assert header[:8] == b"VLOSREC1"
        assert struct.unpack_from("<HHH", header, 8) == (3, 1, HEADER_BYTES)
        assert struct.unpack_from("<Q", header, 24)[0] == len(payload)
        return at - HEADER_BYTES, header


def patch_word(header_at, field_at, before, after):
    absolute = header_at + field_at
    block = absolute // PAGE * PAGE
    within = absolute - block
    assert len(before) == len(after) and within + len(after) <= PAGE
    fd = os.open(member, os.O_RDWR | os.O_DIRECT | os.O_CLOEXEC)
    try:
        with mmap.mmap(-1, PAGE) as buffer:
            assert os.preadv(fd, [buffer], block) == PAGE
            assert buffer[within:within + len(before)] == before
            buffer[within:within + len(after)] = after
            assert os.pwritev(fd, [buffer], block) == PAGE
        os.fsync(fd)
    finally:
        os.close(fd)


def member_digest():
    with image.open("rb") as backing:
        return hashlib.file_digest(backing, "sha256").digest()


print("fixture:", case, flush=True)
try:
    with image.open("xb") as backing:
        backing.truncate(128 << 20)
    member = sp.check_output(["losetup", "--find", "--show", image], text=True, timeout=10).strip()
    sp.run(["udevadm", "settle", "--timeout=10"], check=True, timeout=12)
    ok("pool", "create", name, "--no-mount", "--devices", member)
    ok("volume", "create", target, "--size", str(16 << 20), "--devices", member)
    device = start("seed", read_only=False)
    seed(device, TARGET_OFFSET, TARGET)
    seed(device, GUARD_OFFSET, GUARD)
    stop(device)
    header_at, _ = locate(TARGET)
    guard_at, _ = locate(GUARD)
    assert header_at != guard_at
    hits.write_text(f"target_header={header_at}\nguard_header={guard_at}\n")
    ok("volume", "set", target, "access.readonly=on", "--devices", member)
    pristine = member_digest()

    device = start("intact")
    direct_read(device, TARGET_OFFSET, TARGET)
    direct_read(device, GUARD_OFFSET, GUARD)
    stop(device)
    assert member_digest() == pristine

    for phase, field_at, before, after in (
        ("unsupported-version", 8, struct.pack("<H", 3), struct.pack("<H", 0x7FFF)),
        ("unknown-kind", 10, struct.pack("<H", 1), struct.pack("<H", 0x7FFF)),
    ):
        device = start(phase)
        patch_word(header_at, field_at, before, after)
        damaged = member_digest()
        assert damaged != pristine
        direct_read(device, TARGET_OFFSET, TARGET, failure=errno.EIO)
        direct_read(device, GUARD_OFFSET, GUARD)
        assert member_digest() == damaged
        patch_word(header_at, field_at, after, before)
        stop(device)
        assert member_digest() == pristine
        print(phase, "EIO without copied bytes; guard exact", flush=True)

    device = start("restored")
    direct_read(device, TARGET_OFFSET, TARGET)
    direct_read(device, GUARD_OFFSET, GUARD)
    stop(device)
    assert member_digest() == pristine
    print("NAMED-UBLK-RECORD-HEADER-PASS", flush=True)
except Exception:
    for log in sorted(case.glob("*.log")):
        print(f"{log.name}:\n{log.read_text()}", flush=True)
    raise
finally:
    if owner is not None and owner.poll() is None:
        owner.terminate()
        try:
            owner.wait(timeout=15)
        except sp.TimeoutExpired:
            owner.kill()
            owner.wait(timeout=10)
    if member is not None:
        sp.run(["losetup", "-d", member], check=False, timeout=10)
