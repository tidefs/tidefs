#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Inject read-only media EIO into an ordinary named ublk erasure stripe."""

import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import tempfile
import time


PAYLOAD = hashlib.shake_256(b"named ublk erasure media read").digest(64 << 10)


def run(cli, row, expect_refusal):
    assert os.geteuid() == 0 and Path("/dev/ublk-control").is_char_device()
    assert not list(Path("/sys/class/block").glob("ublkb*")), "guest must be isolated"
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="63" * 32)
    env.pop("LD_PRELOAD", None)
    fault = row / "fault.so"
    sp.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", "-O2", "-shared", "-fPIC",
            "-o", fault, Path(__file__).with_name("fault.c"), "-ldl"], check=True, timeout=30)
    config, hits = row / "ranges", row / "hits"
    fault_env = dict(env, LD_PRELOAD=str(fault), TIDEFS_TEST_FAULT_RANGES=str(config),
                     TIDEFS_TEST_FAULT_HITS=str(hits))
    name = "qaec" + secrets.token_hex(4)
    target = f"{name}/test"
    images = [row / f"member-{i}" for i in range(3)]
    members = []
    owner = None

    def ctl(*args):
        return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)

    def ok(*args):
        result = ctl(*args)
        assert result.returncode == 0, (args, result.stderr, result.stdout)
        return result.stdout

    def start(phase, start_env):
        nonlocal owner
        log = row / f"{phase}.log"
        with log.open("xb") as output:
            owner = sp.Popen([cli, "block", "attach", target, "--devices", *members,
                              "--queue-depth", "8"], env=start_env, stdin=sp.DEVNULL,
                             stdout=output, stderr=sp.STDOUT)
        end = time.monotonic() + 30
        while time.monotonic() < end:
            assert owner.poll() is None, log.read_text()
            status = ctl("pool", "status", name, "--json")
            if status.returncode == 0:
                for attachment in json.loads(status.stdout).get("block_attachments", []):
                    if attachment["volume"] == "test" and attachment.get("device"):
                        device = Path(attachment["device"])
                        if device.is_block_device():
                            return device
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def stop(device):
        nonlocal owner
        owner.send_signal(signal.SIGTERM)
        assert owner.wait(timeout=45) == 0
        owner = None
        deadline = time.monotonic() + 10
        while device.exists() and time.monotonic() < deadline:
            time.sleep(.025)
        assert not device.exists(), device

    def exact(device, *, expected_errno=None):
        fd = os.open(device, os.O_RDONLY | os.O_DIRECT | os.O_CLOEXEC)
        try:
            with mmap.mmap(-1, len(PAYLOAD)) as buf:
                sentinel = b"!" * len(buf)
                buf[:] = sentinel
                try:
                    count = os.preadv(fd, [buf], 0)
                except OSError as exc:
                    assert exc.errno == expected_errno, exc
                    assert buf[:] == sentinel, "failed read exposed bytes"
                else:
                    assert expected_errno is None, ("read must fail", count)
                    assert count == len(buf) and buf[:] == PAYLOAD
        finally:
            os.close(fd)

    def witness(data):
        found = []
        for image, member in zip(images, members):
            with image.open("rb") as backing, mmap.mmap(backing.fileno(), 0, access=mmap.ACCESS_READ) as media:
                pos = media.find(data)
                if pos != -1:
                    assert media.find(data, pos + 1) == -1, (member, pos)
                    found.append(f"{member} {pos}")
        assert len(found) == 1, found
        return found[0]

    def set_fault(*ranges):
        hits.unlink(missing_ok=True)
        pending = config.with_suffix(".next")
        pending.write_text("".join(f"{item}\n" for item in ranges))
        pending.replace(config)

    def observed(*ranges):
        assert hits.exists(), ("no backing fault delivered", ranges)
        assert set(hits.read_text().splitlines()) == set(ranges)

    try:
        for image in images:
            with image.open("xb") as backing:
                backing.truncate(128 << 20)
            members.append(sp.check_output(["losetup", "--find", "--show", image],
                                           text=True, timeout=10).strip())
        sp.run(["udevadm", "settle", "--timeout=10"], check=True, timeout=12)
        ok("pool", "create", name, "--no-mount", "--redundancy", "erasure=2+1", "--devices", *members)
        ok("volume", "create", target, "--size", str(64 << 20), "--devices", *members)
        device = start("seed", env)
        fd = os.open(device, os.O_WRONLY | os.O_DIRECT | os.O_CLOEXEC)
        try:
            with mmap.mmap(-1, len(PAYLOAD)) as buf:
                buf[:] = PAYLOAD
                assert os.pwritev(fd, [buf], 0) == len(buf)
            os.fsync(fd)
        finally:
            os.close(fd)
        stop(device)
        first = witness(PAYLOAD[2333:2397])
        second = witness(PAYLOAD[32768 + 2333:32768 + 2397])
        assert first.split()[0] != second.split()[0], (first, second)
        device = start("faults", fault_env)
        exact(device)
        set_fault(first)
        exact(device, expected_errno=errno.EINVAL if expect_refusal else None)
        observed(first)
        print("one shard: " + ("EINVAL (control)" if expect_refusal else "exact bytes"), flush=True)
        if not expect_refusal:
            set_fault(first, second)
            exact(device, expected_errno=errno.EIO)
            observed(first, second)
            print("two shards: EIO without copying data", flush=True)
        set_fault()
        exact(device)
        stop(device)
        device = start("cold", env)
        exact(device)
        stop(device)
        print("exact bytes after clean reopen", flush=True)
    except Exception:
        for log in sorted(row.glob("*.log")):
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
        for member in reversed(members):
            sp.run(["losetup", "--detach", member], check=True, timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--expect-refusal", action="store_true", help="negative control only")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="named-ec-media-read-") as temp:
        run(args.cli.resolve(strict=True), Path(temp), args.expect_refusal)
