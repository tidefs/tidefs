# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attach the unprivileged Linux boot to two disposable TAP pairs."""

import fcntl
import os
import struct
import sys
from contextlib import ExitStack

TUNSETIFF = 0x400454ca
TUNGETIFF = 0x800454d2
IFREQ = struct.Struct('16sH22x')  # Linux x86-64


def open_tap(stack, name):
    frame = stack.enter_context(open('/dev/net/tun', 'r+b', buffering=0))
    fcntl.ioctl(frame, TUNSETIFF, IFREQ.pack(name.encode('ascii'), 0x1002))  # TAP | NO_PI
    return frame


def bound_tap(fd, expected):
    try:
        raw = fcntl.ioctl(fd, TUNGETIFF, bytes(IFREQ.size))
    except OSError:
        return False
    name, flags = IFREQ.unpack(raw)
    # NOFILTER aliases NO_PI in this ioctl. Headerless packet format is
    # the supervisor's responsibility; reject vnet headers and multiqueue.
    return name.rstrip(b'\0') == expected and flags & 0x4503 == 2


def run():
    from boot import boot

    if os.geteuid() == 0:
        raise SystemExit('run the guest and storage processes unprivileged')
    with ExitStack() as stack:
        links = [open_tap(stack, name).fileno() for name in ('blkcard', 'blkpool', 'fscard', 'fspool')]
        boot(*sys.argv[1:], *links)


if __name__ == '__main__':
    run()
