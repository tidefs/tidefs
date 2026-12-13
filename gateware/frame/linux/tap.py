# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attach the unprivileged Linux boot to two disposable TAP pairs."""

import fcntl
import os
import struct
import sys
from contextlib import ExitStack

from boot import boot


def run():
    if os.geteuid() == 0:
        raise SystemExit('run the guest and storage processes unprivileged')
    with ExitStack() as stack:
        links = []
        for name in (b'blkcard', b'blkpool', b'fscard', b'fspool'):
            fd = stack.enter_context(open('/dev/net/tun', 'r+b', buffering=0))
            # Linux x86-64 TUNSETIFF, IFF_TAP | IFF_NO_PI. These devices
            # belong to this uid in a new network namespace, not the host.
            fcntl.ioctl(fd, 0x400454ca, struct.pack('16sH22x', name, 0x1002))
            links.append(fd.fileno())
        boot(*sys.argv[1:], *links)


if __name__ == '__main__':
    run()
