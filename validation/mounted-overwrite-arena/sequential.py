#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count publications through real sequential system calls on the arena mount."""

import argparse
import ctypes
import errno
import mmap
import os
import pathlib
import signal
import subprocess
import tempfile
from contextlib import ExitStack

from run import COPIES, DATA, FRAME, GRAIN, KEY, pread, until, word


def syncfs(fd):
    if LIBC.syncfs(fd) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


LIBC = ctypes.CDLL(None, use_errno=True)


def run(bins, work):
    sockets, locks = work / "sockets", work / "locks"
    sockets.mkdir(mode=0o700)
    locks.mkdir(mode=0o700)
    hosts = []
    try:
        for lane in ("read", "write"):
            proc = subprocess.Popen([bins / "tidefs-arena-host", lane, sockets, locks, "3", "2"])
            hosts.append(proc)
            sock = sockets / f"arena-{lane}.sock"
            until(lambda: sock.is_socket() or proc.poll() is not None, f"{lane} ready")
            assert proc.poll() is None
        case(bins, work, sockets, locks, 1, None)
        for count, cut in enumerate(("mkdir", "alpha", "beta", "syncfs"), 2):
            case(bins, work, sockets, locks, count, cut)
    finally:
        for proc in reversed(hosts):
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=6)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=6)


def case(bins, work, sockets, locks, number, cut):
    scratch = work / f"case-{number}"
    scratch.mkdir()
    member, mount = scratch / "member", scratch / "mnt"
    mount.mkdir()
    name = f"arena-qa-sequential-{number}"
    ids = [f"{number * 4 + i:02x}" * 16 for i in range(1, 4)]
    subprocess.run([bins / "tidefs-arena-seed", member, name, *ids, "6"], input=KEY, check=True, timeout=6)
    owner = None

    def start():
        nonlocal owner
        owner = subprocess.Popen([f"tidefsd {name}", member, mount, locks, sockets, name, *ids],
                                 executable=bins / "tidefs-arena-mount", stdin=subprocess.PIPE)
        with owner.stdin:
            owner.stdin.write(KEY)
        until(lambda: os.path.ismount(mount) or owner.poll() is not None, f"mount {name}")
        assert owner.poll() is None
        assert pathlib.Path(f"/proc/{owner.pid}/cmdline").read_bytes().split(b"\0")[0] == f"tidefsd {name}".encode()

    def detach(kill):
        nonlocal owner
        if kill and owner.poll() is None:
            owner.kill()
            assert owner.wait(timeout=6) == -signal.SIGKILL
        if any(line.split()[4] == str(mount) for line in pathlib.Path("/proc/self/mountinfo").read_text().splitlines()):
            subprocess.run(["umount", *(["-l"] if kill else []), mount], check=True, timeout=6)
        assert owner.wait(timeout=6) == (-signal.SIGKILL if kill else 0)
        owner = None

    def selected():
        normal, peer, witness = [pread(member, offset, FRAME) for offset in COPIES]
        assert normal == peer == witness
        return word(normal, 40)

    killed = False

    def close(fd):
        try:
            os.close(fd)
        except OSError as error:
            if not killed or error.errno not in (errno.ENOTCONN, errno.EIO, errno.ECONNABORTED):
                raise

    expected = {"alpha", "beta"}
    tags = [0x41, 0x42]
    phases = ("mkdir", "alpha", "beta", "syncfs")
    counts = dict.fromkeys(phases, 0)
    try:
        start()
        first = selected()
        previous = first
        turns = 1 if cut else 64
        with ExitStack() as stack:
            fds = []
            for leaf, flags in ((".", os.O_RDONLY | os.O_DIRECTORY), ("alpha", os.O_RDWR), ("beta", os.O_RDWR)):
                fd = os.open(mount / leaf, flags)
                stack.callback(close, fd)
                fds.append(fd)
            body = stack.enter_context(mmap.mmap(-1, GRAIN))
            for turn in range(turns):
                child = "d" * 252 + f"{turn:03d}"
                for phase in phases:
                    if phase == "mkdir":
                        (mount / child).mkdir(mode=0o750)
                        expected.add(child)
                        assert (mount / child).stat().st_nlink == 2
                    elif phase == "syncfs":
                        syncfs(fds[0])
                    else:
                        i = phases.index(phase) - 1
                        tag = 0x80 + 2 * turn + i
                        body[:] = bytes([tag]) * GRAIN
                        assert os.pwrite(fds[i + 1], body, 0) == GRAIN
                        tags[i] = tag
                        assert os.pread(fds[i + 1], GRAIN, 0) == body[:]
                    current = selected()
                    delta = current - previous
                    assert delta == (0 if phase == "syncfs" else 1), (turn, phase, delta)
                    counts[phase] += delta
                    previous = current
                    if phase == cut:
                        detach(kill=True)
                        killed = True
                        break
        if not cut:
            assert selected() == first + 3 * turns
            detach(kill=False)
            assert selected() == first + 3 * turns, "export added a selection"
        start()
        assert set(os.listdir(mount)) == expected
        assert mount.stat().st_nlink == len(expected)
        for leaf, tag in zip(("alpha", "beta"), tags):
            assert pread(mount / leaf, 0, GRAIN) == bytes([tag]) * GRAIN
        assert pread(member, DATA, 2 * GRAIN) == b"A" * GRAIN + b"B" * GRAIN
        detach(kill=False)
        print(f"PASS: {cut or '64 turns through export'}; {counts}; exact cold names, live bytes and seed grains", flush=True)
    finally:
        if owner is not None:
            detach(kill=True)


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
