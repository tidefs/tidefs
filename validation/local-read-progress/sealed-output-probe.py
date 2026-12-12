#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Disposable transport peer for checking the receiver's sealed output boundary."""

import array
import fcntl
import os
from pathlib import Path
import socket
import struct
import sys


def serve(stream, root):
    n = 28
    request, ancillary, flags, _ = stream.recvmsg(n, socket.CMSG_SPACE(12), socket.MSG_CMSG_CLOEXEC)
    assert not flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC)
    assert len(ancillary) == 1 and ancillary[0][:2] == (socket.SOL_SOCKET, socket.SCM_RIGHTS)
    fds = array.array('i', ancillary[0][2])
    try:
        member, _, output = fds
        while len(request) < n:
            part = stream.recv(n - len(request))
            assert part
            request += part
        kind, receipt_at, receipt_len, unit_at, unit_len = struct.unpack('<4sQIQI', request)
        assert kind == b'TUR1' and 0 < receipt_len <= 9216 and unit_len == 131212
        assert os.fstat(member).st_ino == (root / 'member').stat().st_ino
        assert os.fstat(output).st_size == 0 and not fcntl.fcntl(output, fcntl.F_GET_SEALS)
        spans = ((receipt_at, receipt_len), (unit_at, unit_len), (unit_at + (1 << 20) + 140, 128))
        data = bytearray()
        for at, expected in spans:
            part = os.pread(member, expected, at)
            assert len(part) == expected
            data.extend(part)
        fault = (root / 'fault').read_text()
        assert fault in ('good', 'unsealed', 'length', 'digest', 'prefix')
        if fault == 'length':
            data.pop()
        elif fault == 'digest':
            data[receipt_len + 140] ^= 1
        elif fault == 'prefix':
            data[receipt_len + 96] ^= 1
        assert os.pwrite(output, data, 0) == len(data)
        if fault != 'unsealed':
            fcntl.fcntl(output, fcntl.F_ADD_SEALS, fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW
                        | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL)
        print(f'output {fault} {len(data)}', flush=True)
    finally:
        for fd in fds:
            os.close(fd)
    stream.sendall(bytes(4))


def main(runtime):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    with socket.socket(socket.AF_UNIX) as listener:
        path = runtime / 'manifest-read'
        listener.bind(str(path))
        path.chmod(0o600)
        listener.listen(2)
        while True:
            accepted, _ = listener.accept()
            with accepted:
                accepted.settimeout(2)
                serve(accepted, runtime.parent)


if __name__ == '__main__':
    main(Path(sys.argv[1]))
