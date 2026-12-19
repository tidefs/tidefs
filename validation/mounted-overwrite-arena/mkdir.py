#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the bounded root mkdir on a disposable Linux mount."""

import argparse
import concurrent.futures
import ctypes
import errno
import os
import pathlib
import signal
import stat
import subprocess
import tempfile

from run import COPIES, DATA, FRAME, GRAIN, KEY, expect_io, pread, until, word


def run(bins, work):
    shim = work / "cut.so"
    subprocess.run(["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
                    "-o", shim, pathlib.Path(__file__).with_name("cut.c"), "-ldl"], check=True, timeout=10)
    locks, sockets = work / "locks", work / "sockets"
    locks.mkdir(mode=0o700)
    sockets.mkdir(mode=0o700)
    hosts = []
    try:
        for lane in ("read", "write"):
            proc = subprocess.Popen([bins / "tidefs-arena-host", lane, sockets, locks, "2", "1"])
            hosts.append(proc)
            sock = sockets / f"arena-{lane}.sock"
            until(lambda: sock.is_socket() or proc.poll() is not None, f"{lane} ready")
            assert proc.poll() is None
        for index, stage in enumerate(("ack", "witness", "one-normal")):
            case(bins, work, locks, sockets, shim, index, stage)
    finally:
        for proc in reversed(hosts):
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=6)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=6)


def case(bins, work, locks, sockets, shim, index, stage):
    base = work / stage
    base.mkdir()
    member, mount = base / "member", base / "mnt"
    mount.mkdir()
    arm, ready = base / "arm", base / "ready"
    name = f"arena-qa-mkdir-{stage}"
    ids = [f"{index * 4 + i:02x}" * 16 for i in (0x51, 0x52, 0x53)]
    subprocess.run([bins / "tidefs-arena-seed", member, name, *ids, "4"], input=KEY, check=True, timeout=10)
    owner = None

    def start(env=None):
        nonlocal owner
        binary = bins / "tidefs-arena-mount"
        owner = subprocess.Popen([f"tidefsd {name}", member, mount, locks, sockets, name, *ids],
                                 executable=binary, stdin=subprocess.PIPE, env=env)
        with owner.stdin:
            owner.stdin.write(KEY)
        until(lambda: os.path.ismount(mount) or owner.poll() is not None, f"mount {name}")
        assert owner.poll() is None
        assert pathlib.Path(f"/proc/{owner.pid}/cmdline").read_bytes().split(b"\0")[0] == f"tidefsd {name}".encode()

    def mounted():
        # stat/ismount can no longer identify FUSE after the owner dies.
        return any(line.split()[4] == str(mount) for line in pathlib.Path("/proc/self/mountinfo").read_text().splitlines())

    def detach(kill=False):
        nonlocal owner
        if kill and owner.poll() is None:
            owner.kill()
            assert owner.wait(timeout=6) == -signal.SIGKILL
        if mounted():
            subprocess.run(["umount", *(["-l"] if kill else []), mount], check=True, timeout=6)
        assert owner.wait(timeout=6) == (-signal.SIGKILL if kill else 0)
        owner = None

    def check_files():
        for path, byte in (("alpha", b"A"), ("beta", b"B")):
            assert pread(mount / path, 0, GRAIN) == byte * GRAIN
        assert pread(member, DATA, 4 * GRAIN) == b"A" * GRAIN + b"B" * GRAIN + bytes(2 * GRAIN)

    def check_directory():
        child = (mount / "child").stat()
        parent = mount.stat()
        assert stat.S_ISDIR(child.st_mode) and stat.S_IMODE(child.st_mode) == 0o750
        assert (child.st_ino, child.st_nlink, child.st_uid, child.st_gid) == (4, 2, os.getuid(), os.getgid())
        assert (parent.st_nlink, parent.st_mtime_ns, parent.st_ctime_ns) == (3, child.st_mtime_ns, child.st_ctime_ns)
        assert (mount / "child" / "..").stat().st_ino == parent.st_ino and not os.listdir(mount / "child")
        return parent.st_mtime_ns, parent.st_ctime_ns, child.st_mtime_ns, child.st_ctime_ns

    def sync(path, whole=False):
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            if whole:
                libc = ctypes.CDLL(None, use_errno=True)
                if libc.syncfs(fd) != 0:
                    error = ctypes.get_errno()
                    raise OSError(error, os.strerror(error))
            else:
                os.fsync(fd)
        finally:
            os.close(fd)

    try:
        env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE=stage,
                   TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                   TIDEFS_ARENA_QA_MEMBER=str(member))
        start(env)
        before = pread(member, COPIES[0], FRAME)
        assert all(pread(member, offset, FRAME) == before for offset in COPIES)
        assert set(os.listdir(mount)) == {"alpha", "beta"} and mount.stat().st_nlink == 2
        check_files()
        arm.touch()
        stamp = None
        if stage == "ack":
            (mount / "child").mkdir(mode=0o777)
            stamp = check_directory()
            sync(mount)
            sync(mount, whole=True)
            after = pread(member, COPIES[0], FRAME)
            assert all(pread(member, offset, FRAME) == after for offset in COPIES)
            assert word(after, 40) == word(before, 40) + 1
            expect_io({errno.EEXIST}, lambda: (mount / "child").mkdir())
            expect_io({errno.EOPNOTSUPP}, lambda: (mount / "child" / "nested").mkdir())
            assert all(pread(member, offset, FRAME) == after for offset in COPIES)
            detach(kill=True)
        else:
            file_fd = os.open(mount / "beta", os.O_RDONLY)
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as threads:
                pending = threads.submit((mount / "child").mkdir, mode=0o777)
                try:
                    until(lambda: ready.exists() or pending.done(), f"{stage} cut")
                    assert not pending.done(), repr(pending.exception())
                    a, b, witness = [pread(member, offset, FRAME) for offset in COPIES]
                    assert word(witness, 40) == word(before, 40) + 1
                    if stage == "witness":
                        assert a == b == before
                    else:
                        assert (a, b) in ((witness, before), (before, witness))
                    # No new path walk while Linux holds the parent directory
                    # lock for mkdir. Exercise a file opened before that lock.
                    assert os.pread(file_fd, GRAIN, 0) == b"B" * GRAIN
                finally:
                    os.close(file_fd)
                    detach(kill=True)
                expect_io({errno.ENOTCONN, errno.EIO, errno.ECONNABORTED}, lambda: pending.result(timeout=6))
        start()
        check_files()
        if stage != "witness":
            current = check_directory()
            if stamp is not None:
                assert current == stamp
            assert set(os.listdir(mount)) == {"alpha", "beta", "child"}
        else:
            assert set(os.listdir(mount)) == {"alpha", "beta"} and mount.stat().st_nlink == 2
        if stage == "ack":
            for i in range(11):
                (mount / f"extra-{i}").mkdir()
            assert mount.stat().st_nlink == 14 and len(os.listdir(mount)) == 14
            full = [pread(member, offset, FRAME) for offset in COPIES]
            expect_io({errno.ENOSPC}, lambda: (mount / "overflow").mkdir())
            assert full == [pread(member, offset, FRAME) for offset in COPIES]
            detach()
            start()
            assert mount.stat().st_nlink == 14 and len(os.listdir(mount)) == 14
            assert not (mount / "overflow").exists()
            check_files()
            sync(mount)
        detach()
        print(f"PASS: {stage}; exact mounted recovery, original file bytes, metadata and selector", flush=True)
    finally:
        if owner is not None:
            if owner.poll() is None:
                owner.kill()
            if mounted():
                subprocess.run(["umount", "-l", mount], check=True, timeout=6)
            owner.wait(timeout=6)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=pathlib.Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    if os.getuid() != 0 or args.disposable_host != os.uname().nodename:
        parser.error("requires root on the named disposable host")
    os.umask(0o027)
    with tempfile.TemporaryDirectory(prefix="cases-", dir=args.bin_dir.parent) as temp:
        run(args.bin_dir.resolve(strict=True), pathlib.Path(temp))


if __name__ == "__main__":
    main()
