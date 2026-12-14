#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check writable mapping lifetime with a private anonymous-file transport."""

import argparse
from array import array
from contextlib import contextmanager
import errno
import fcntl
import json
import mmap
import os
import pathlib
import signal
import socket
import subprocess as sp
import sys

GRAIN = 128 * 1024
WIDTH = 2 * GRAIN
TIMEOUT = 4
# Linux v7.0 include/uapi/linux/fcntl.h. Python versions differ in whether
# the wrapper exports this Linux constant.
FUTURE_WRITE = 0x0010


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


def expect_errno(action, wanted):
    try:
        action()
    except OSError as error:
        if error.errno == wanted:
            return
        raise
    raise RuntimeError(f"operation unexpectedly succeeded, expected errno {wanted}")


def expect_byte(channel, expected):
    actual = channel.recv(1)
    require(actual == expected, f"expected {expected!r}, got {actual!r}")


def peer(offer_fd, control_fd):
    with socket.socket(fileno=control_fd) as control, socket.socket(fileno=offer_fd) as offer:
        offer.settimeout(TIMEOUT)
        control.settimeout(TIMEOUT)
        fds = array("i")
        receive_flags = getattr(socket, "MSG_CMSG_CLOEXEC", 0)
        data, messages, flags, _ = offer.recvmsg(1, socket.CMSG_SPACE(fds.itemsize), receive_flags)
        try:
            for level, kind, message in messages:
                if (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS):
                    fds.frombytes(message[:len(message) // fds.itemsize * fds.itemsize])
            require(data == b"B" and len(messages) == len(fds) == 1
                    and not flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC), "expected one exact fixture buffer")
            fd, = fds
            require(os.fstat(fd).st_size == WIDTH, "fixture buffer has wrong length")
            with mmap.mmap(fd, WIDTH, flags=mmap.MAP_SHARED,
                           prot=mmap.PROT_READ | mmap.PROT_WRITE) as mapping:
                offer.close()
                control.sendall(b"M")
                expect_byte(control, b"W")
                mapping[GRAIN:] = b"X" * GRAIN
                control.sendall(b"W")
                expect_byte(control, b"D")
            # Keep the received descriptor after unmapping; the broker
            # must be able to seal the inode rather than trust this peer.
            control.sendall(b"D")
            expect_byte(control, b"C")
            expect_errno(lambda: os.pwrite(fd, b"!", 0), errno.EPERM)
            control.sendall(b"C")
        finally:
            for fd in fds:
                os.close(fd)


@contextmanager
def mapped_peer(fd, kind):
    offer, offer_child = socket.socketpair(socket.AF_UNIX, kind)
    control, control_child = socket.socketpair(socket.AF_UNIX, kind)
    with offer, offer_child, control, control_child:
        offer.settimeout(TIMEOUT)
        control.settimeout(TIMEOUT)
        child = sp.Popen([sys.executable, str(pathlib.Path(__file__).resolve()), "--peer",
                          str(offer_child.fileno()), str(control_child.fileno())],
                         stdin=sp.DEVNULL, pass_fds=(offer_child.fileno(), control_child.fileno()))
        try:
            offer_child.close()
            control_child.close()
            require(socket.send_fds(offer, [b"B"], [fd]) == 1, "short buffer offer")
            expect_byte(control, b"M")
            expect_byte(offer, b"")
            yield child, control
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=TIMEOUT)


@contextmanager
def buffer(byte):
    fd = os.memfd_create("tidefs-prepaid-transport-probe", os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
    try:
        require(os.pwrite(fd, byte * WIDTH, 0) == WIDTH, "short fixture write")
        yield fd
    finally:
        os.close(fd)


def seal(fd):
    expected = fcntl.F_SEAL_WRITE | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SEAL
    fcntl.fcntl(fd, fcntl.F_ADD_SEALS, expected)
    require(fcntl.fcntl(fd, fcntl.F_GET_SEALS) & expected == expected, "missing immutable-file seal")


def probe(kill):
    with buffer(b"A") as old, mapped_peer(old, socket.SOCK_SEQPACKET) as (child, control):
        # EOF was already observed while the child holds the old mapping.
        expect_errno(lambda: fcntl.fcntl(old, fcntl.F_ADD_SEALS, fcntl.F_SEAL_WRITE), errno.EBUSY)
        fcntl.fcntl(old, fcntl.F_ADD_SEALS, FUTURE_WRITE)
        expect_errno(lambda: os.pwrite(old, b"!", 0), errno.EPERM)

        def new_writable_mapping():
            with mmap.mmap(old, WIDTH, flags=mmap.MAP_SHARED, prot=mmap.PROT_READ | mmap.PROT_WRITE):
                pass

        expect_errno(new_writable_mapping, errno.EPERM)
        with buffer(b"N") as fresh:
            require(os.fstat(old).st_ino != os.fstat(fresh).st_ino, "fresh use aliases old inode")
            seal(fresh)
            control.sendall(b"W")
            expect_byte(control, b"W")
            require(os.pread(old, WIDTH, 0) == b"A" * GRAIN + b"X" * GRAIN,
                    "old mapping did not change exact bytes after EOF")
            require(os.pread(fresh, WIDTH, 0) == b"N" * WIDTH, "old mapping affected fresh sealed use")
            expect_errno(lambda: fcntl.fcntl(old, fcntl.F_ADD_SEALS, fcntl.F_SEAL_WRITE), errno.EBUSY)
            if kill:
                child.kill()
                require(child.wait(timeout=TIMEOUT) == -signal.SIGKILL, "expected the mapped peer to be killed")
                seal(old)
            else:
                control.sendall(b"D")
                expect_byte(control, b"D")
                seal(old)
                control.sendall(b"C")
                expect_byte(control, b"C")
                require(child.wait(timeout=TIMEOUT) == 0, "peer did not confirm denial on its old descriptor")
            require(os.pread(old, WIDTH, 0) == b"A" * GRAIN + b"X" * GRAIN,
                    "sealing changed the exact old bytes")
    print(json.dumps({"width": WIDTH, "retired_by": "kill" if kill else "unmap",
                      "eof_without_release": True, "future_write_left_old_mapping_live": True,
                      "fresh_inode_unchanged": True, "full_seal_after_mapping_release": True}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    if sys.platform != "linux" or args.disposable_host != socket.gethostname():
        parser.error("requires the named disposable Linux guest")
    probe(kill=False)
    probe(kill=True)


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--peer":
        peer(*map(int, sys.argv[2:]))
    else:
        main()
