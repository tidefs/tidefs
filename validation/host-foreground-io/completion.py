#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check that one occupied reply never blocks the only host read worker."""

import argparse
import array
import os
from pathlib import Path
import socket
import struct
import subprocess as sp
import tempfile
import time


def start(directory, member, ranges, old):
    peer = socket.socket(socket.AF_UNIX)
    peer.settimeout(0.8)
    peer.connect(str(directory / 'read'))
    output = None if old else os.memfd_create('foreground-test', os.MFD_CLOEXEC)
    fds = array.array('i', [member] if old else [member, output])
    if old:
        [(offset, length)] = ranges
        frame = struct.pack('<4sIQ', b'TFI1', length, offset)
    else:
        frame = struct.pack('<4sI', b'TFI3', len(ranges))
        frame += b''.join(struct.pack('<QQ', *row) for row in ranges)
    assert peer.sendmsg([frame], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, fds)]) == len(frame)
    return peer, output


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('service', type=Path)
parser.add_argument('--serial-control', action='store_true',
                    help='require that the older service cannot send the next completion')
args = parser.parse_args()
assert os.geteuid() == 0
service = args.service.resolve(strict=True)
old = args.serial_control
with tempfile.TemporaryDirectory(prefix='host-read-completion-', dir='/var/tmp') as scratch:
    directory = Path(scratch)
    data = b'first' * (1 << 19) + b'second'
    with (directory / 'member').open('w+b', buffering=0) as member:
        member.write(data)
        worker = sp.Popen([service, directory, '1', '1'])
        requests = []
        try:
            deadline = time.monotonic() + 8
            while not (directory / 'read').exists():
                assert worker.poll() is None and time.monotonic() < deadline
                time.sleep(.025)
            first_ranges = [(0, len(data) - 6)]
            if not old:
                first_ranges = [(len(data) - 6, 6), *first_ranges]
            requests.append(start(directory, member.fileno(), first_ranges, old))
            requests.append(start(directory, member.fileno(), [(len(data) - 6, 6)], old))
            first, out1 = requests[0]
            second, out2 = requests[1]
            if old:
                try:
                    second.recv(4, socket.MSG_WAITALL)
                except TimeoutError:
                    pass
                else:
                    raise AssertionError('serial control completed while the first reply was unread')
            else:
                assert second.recv(4, socket.MSG_WAITALL) == bytes(4)
                assert os.pread(out2, 6, 0) == b'second'
                assert first.recv(4, socket.MSG_WAITALL) == bytes(4)
                assert os.pread(out1, len(data), 0) == b'second' + data[:-6]
        finally:
            for peer, output in requests:
                peer.close()
                if output is not None:
                    os.close(output)
            worker.terminate()
            worker.wait(timeout=10)
print('serial control stalled as expected' if old else 'second completion precedes draining the first')
