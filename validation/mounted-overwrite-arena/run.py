#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run only on the disposable Linux QA host, against the three candidate binaries."""

import argparse
import concurrent.futures
import errno
import mmap
import os
import pathlib
import signal
import subprocess
import tempfile
import threading
import time

GRAIN = 128 * 1024
KEY = bytes([0x44]) * 32


def until(predicate, description):
    stop = time.monotonic() + 6
    while not predicate():
        if time.monotonic() >= stop:
            raise AssertionError(f"timed out waiting for {description}")
        time.sleep(0.01)


def pread(path, offset, size):
    fd = os.open(path, os.O_RDONLY)
    try:
        return os.pread(fd, size, offset)
    finally:
        os.close(fd)


def overwrite(path, byte, started=None):
    fd = os.open(path, os.O_RDWR)
    try:
        # A grain spans exactly 32 kernel pages only with a page-aligned
        # source. Keep that alignment in the qualification workload.
        with mmap.mmap(-1, GRAIN) as body:
            body[:] = bytes([byte]) * GRAIN
            if started:
                started.set()
            assert os.pwrite(fd, body, 0) == GRAIN
        os.fsync(fd)
    finally:
        os.close(fd)


def run(binaries, scratch):
    sockets, locks = (scratch / name for name in ("sockets", "locks"))
    sockets.mkdir(mode=0o700)
    locks.mkdir(mode=0o700)
    children = []
    mounted = []

    def spawn(program, args, stdin=None, title=None):
        executable = binaries / program
        proc = subprocess.Popen([title or str(executable), *map(str, args)],
                                executable=executable,
                                stdin=subprocess.PIPE if stdin is not None else None)
        children.append(proc)
        if stdin is not None:
            with proc.stdin:
                proc.stdin.write(stdin)
        return proc

    def mount(member, target, name, pool, dev, dataset):
        owner = spawn("tidefs-arena-mount", [member, target, locks, sockets, name, pool, dev, dataset],
                      KEY, f"tidefsd {name}")
        mounted.append(target)
        until(lambda: os.path.ismount(target) or owner.poll() is not None, f"mount {name}")
        assert owner.poll() is None
        args = pathlib.Path(f"/proc/{owner.pid}/cmdline").read_bytes().split(b"\0")
        assert args[0] == f"tidefsd {name}".encode()
        return owner

    def unmount(target, owner):
        subprocess.run(["umount", str(target)], check=True, timeout=6)
        assert owner.wait(timeout=6) == 0
        mounted.remove(target)

    try:
        spawn("tidefs-arena-host", ["read", sockets, locks, 2, 1])
        write = spawn("tidefs-arena-host", ["write", sockets, locks, 2, 1])
        for lane in ("read", "write"):
            until((sockets / f"arena-{lane}.sock").is_socket, f"{lane} endpoint")
        pools = []
        for i in range(2):
            member, target = scratch / f"member-{i}", scratch / f"mnt-{i}"
            target.mkdir()
            name = f"arena-qa-mounted-{i}"
            pool, dev, dataset = (f"{n + i * 16:02x}" * 16 for n in (1, 2, 3))
            subprocess.run([binaries / "tidefs-arena-seed", member, name, pool, dev, dataset, "4"],
                           input=KEY, check=True, timeout=6)
            args = member, target, name, pool, dev, dataset
            pools.append((args, mount(*args), member.stat().st_size))
            assert sorted(os.listdir(target)) == ["alpha", "beta"]
            assert pread(target / "alpha", 31, 4) == b"AAAA"
            assert pread(target / "beta", GRAIN - 2, 8) == b"BB"
            assert pread(target / "beta", GRAIN, 8) == b""
            try:
                fd = os.open(target / "alpha", os.O_WRONLY)
                try:
                    os.pwrite(fd, b"short", 1)
                finally:
                    os.close(fd)
            except OSError as error:
                assert error.errno == errno.EOPNOTSUPP
            else:
                raise AssertionError("partial write was accepted")
        print("PASS: native lookup, directory, byte clipping, EOF, unsupported write and exact process titles", flush=True)

        # Quiesce WRITE before issuing one syscall. The READ service and
        # kernel receiver remain live; neither read touches alpha's grain.
        first = pools[0][0][1]
        second = pools[1][0][1]
        started = threading.Event()
        def owner_socket_count():
            path = pathlib.Path(f"/proc/{pools[0][1].pid}/fd")
            sockets = 0
            for child in path.iterdir():
                try:
                    sockets += os.readlink(child).startswith("socket:[")
                except FileNotFoundError:
                    continue
            return sockets

        idle_sockets = owner_socket_count()
        os.kill(write.pid, signal.SIGSTOP)
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as threads:
            try:
                held = threads.submit(overwrite, first / "alpha", 0x51, started)
                assert started.wait(timeout=2)
                until(lambda: owner_socket_count() > idle_sockets or held.done(), "posted WRITE socket")
                assert not held.done(), f"WRITE settled before it posted: {held.exception()!r}"
                read = threads.submit(pread, first / "beta", 9, 6)
                assert read.result(timeout=3) == b"BBBBBB"
                read = threads.submit(pread, second / "alpha", 9, 6)
                assert read.result(timeout=3) == b"AAAAAA"
                assert not held.done(), f"WRITE settled before worker resumed: {held.exception()!r}"
            finally:
                os.kill(write.pid, signal.SIGCONT)
            held.result(timeout=6)
        print("PASS: same-mount and second-Pool kernel reads complete while WRITE is stopped", flush=True)

        for i in range(12):
            overwrite(first / "alpha", 0x60 + i)
            assert pread(first / "alpha", 0, GRAIN) == bytes([0x60 + i]) * GRAIN
        overwrite(second / "beta", 0x77)
        for index, (args, owner, initial_size) in enumerate(pools):
            member, target = args[:2]
            assert member.stat().st_size == initial_size
            # Seed grains stay pinned by the retained view after overwrites.
            assert pread(member, 65 << 20, GRAIN) == b"A" * GRAIN
            assert pread(member, (65 << 20) + GRAIN, GRAIN) == b"B" * GRAIN
            unmount(target, owner)
            owner = mount(*args)
            name, expected = ("alpha", 0x6B) if index == 0 else ("beta", 0x77)
            assert pread(target / name, 0, GRAIN) == bytes([expected]) * GRAIN
            unmount(target, owner)
        print("PASS: fixed four-grain media sustain twelve overwrites with exact cold bytes and retained seed grains", flush=True)
    finally:
        for target in reversed(mounted):
            if os.path.ismount(target):
                subprocess.run(["umount", "-l", str(target)], timeout=6, check=True)
        for proc in reversed(children):
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=6)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", required=True, type=pathlib.Path)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    if os.geteuid() != 0 or args.disposable_host != os.uname().nodename:
        parser.error("requires root on the named disposable host")
    with tempfile.TemporaryDirectory(prefix="tidefs-arena-", dir="/tmp") as directory:
        run(args.bin_dir.resolve(strict=True), pathlib.Path(directory))


if __name__ == "__main__":
    main()
