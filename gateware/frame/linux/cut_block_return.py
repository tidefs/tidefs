#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Drop one positive block return between the installed owner and its manager."""

import os
import socket
import struct
import subprocess as sp
import sys

from manager import QUORUM_GRANT, receive
from storage import require


def main():
    # The fixture delegates every frame to the installed owner on inherited
    # stdin. Only its private supervisor stream goes through this process.
    args = [os.environ['TIDEFS_TEST_CUT_BLOCK_CLI'], *sys.argv[1:]]
    require(args[1:3] == ['cluster', 'volume-card'] and '--recover-return' not in args,
            'expected a live quorum block owner')
    control, local = socket.socketpair()
    with socket.socket(fileno=1) as manager, control, local:
        owner = sp.Popen(args, stdout=local)
        try:
            local.close()
            manager.settimeout(120)
            control.settimeout(120)
            size = receive(manager, 4)
            length, = struct.unpack('<I', size)
            require(1 <= length <= 65536, 'wrong selection size')
            control.sendall(size + receive(manager, length + 32))
            ready = receive(control, 37 + QUORUM_GRANT.size)
            require(ready[36] == 2, 'not a quorum block grant')
            manager.sendall(ready)
            require(receive(manager, 1) == b'D', 'manager did not certify card drain')
            control.sendall(b'D')
            closed, *_ = struct.unpack('<6Q', receive(control, 48))
            opened, = struct.unpack_from('<Q', ready)
            require(closed > opened and not control.recv(1) and owner.wait(timeout=10) == 0,
                    'no committed owner return to withhold')
            print(f'Withheld committed quorum block return at index {closed}', file=sys.stderr, flush=True)
        finally:
            if owner.poll() is None:
                owner.kill()
            owner.wait()


if __name__ == '__main__':
    main()
