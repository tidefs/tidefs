#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check real append WRITE worker isolation after a partially drained pipe."""
from array import array
import errno
import fcntl
import os
from pathlib import Path
import socket
import struct
import subprocess as sp
import sys
import tempfile
import time

provider, scratch = (Path(arg).resolve(strict=True) for arg in sys.argv[1:3])
expected_pipe = {'fresh': 0, 'reuse': 1}[sys.argv[3]]
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
with tempfile.TemporaryDirectory(prefix='wpf-', dir=scratch) as root:
    work = Path(root)
    endpoint = work / 'append-write'
    report = work / 'log'
    # Cut the destination's permitted write one byte into the second
    # request. This exercises the real kernel splice, not an interposer.
    launch = """
import os, resource, signal, sys
resource.setrlimit(resource.RLIMIT_FSIZE, (65537, 65537))
signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
os.execv(sys.argv[1], sys.argv[1:])
"""
    with report.open('xb') as log:
        worker = sp.Popen([sys.executable, '-Bc', launch, provider, work, '1'],
                          stdout=log, stderr=log)
    try:
        deadline = time.monotonic() + 5
        while not endpoint.is_socket():
            assert worker.poll() is None and time.monotonic() < deadline, report.read_text()
            time.sleep(.025)

        def pipes():
            return {target for fd in Path(f'/proc/{worker.pid}/fd').iterdir()
                    if int(fd.name) > 2 and (target := read_fd(fd)).startswith('pipe:')}

        def read_fd(fd):
            try:
                return os.readlink(fd)
            except FileNotFoundError:
                return ''

        def write(member, fence, at, byte, expected):
            payload = bytes([byte]) * 4096
            fd = os.memfd_create('fixture', os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
            try:
                assert os.write(fd, payload) == len(payload)
                fcntl.fcntl(fd, fcntl.F_ADD_SEALS, fcntl.F_SEAL_WRITE | fcntl.F_SEAL_SEAL |
                            fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK)
                frame = struct.pack('<4sQI', b'TAW1', at, len(payload))
                fcntl.flock(fence, fcntl.LOCK_SH)
                with socket.socket(socket.AF_UNIX) as s:
                    s.settimeout(4)
                    s.connect(str(endpoint))
                    assert s.sendmsg([frame], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                      array('i', [member, fence, fd]))]) == len(frame)
                    message = bytearray()
                    while len(message) < 4:
                        part = s.recv(4 - len(message))
                        assert part
                        message.extend(part)
                    assert struct.unpack('<I', message)[0] == expected, message
                actual = os.pread(member, len(payload), at)
                assert actual == (payload if expected == 0 else payload[:1] + bytes(len(payload)-1))
            finally:
                os.close(fd)

        with (work / 'member-a').open('x+b') as a, (work / 'member-b').open('x+b') as b, \
             (work / 'fence-a').open('x+b') as fa, (work / 'fence-b').open('x+b') as fb:
            for f in (a, b):
                f.truncate(128 << 10)
            assert not pipes()
            write(a.fileno(), fa.fileno(), 0, 0x11, 0)
            assert len(pipes()) == expected_pipe
            write(a.fileno(), fa.fileno(), 65536, 0x22, errno.EIO)
            assert not pipes()
            write(b.fileno(), fb.fileno(), 32768, 0x33, 0)
            retained = pipes()
            assert len(retained) == expected_pipe
            write(b.fileno(), fb.fileno(), 49152, 0x44, 0)
            assert pipes() == retained
    finally:
        worker.terminate()
        worker.wait(timeout=5)
print(f'idle worker pipes={expected_pipe}; short member transfer returned EIO with no retained pipe; subsequent bytes exact')
