#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the full-size provider request, including post-barrier reread."""
import argparse
import array
import errno
import fcntl
import hashlib
import os
from pathlib import Path
import socket
import struct
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('service', type=Path)
parser.add_argument('--control', action='store_true')
parser.add_argument('--corrupt', action='store_true')
args = parser.parse_args()
length = 16 << 20
prefix = 137
data = hashlib.shake_256(b'bounded host io scratch').digest(length)
seals = fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL


def call(lane, ranges, fds, stable=False):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
        peer.settimeout(8)
        peer.connect(str(root / lane))
        wire = struct.pack('<4sI', b'TFI4', len(ranges) | ((1 << 31) if stable else 0))
        wire += b''.join(struct.pack('<QQ', *row) for row in ranges)
        assert peer.sendmsg([wire], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', fds))]) == len(wire)
        return struct.unpack('<i', peer.recv(4, socket.MSG_WAITALL))[0]


def rss(pid):
    return int(next(line.split()[1] for line in Path(f'/proc/{pid}/status').read_text().splitlines()
                    if line.startswith('VmRSS:')))


with tempfile.TemporaryDirectory(prefix='host-media-scratch-', dir='/var/tmp') as scratch:
    root = Path(scratch)
    member = root / 'member'
    with member.open('xb') as f:
        f.truncate(prefix + length + 19)
    job = dict(os.environ)
    if args.corrupt:
        shim = root / 'damage.so'
        sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror', '-o', shim,
                Path(__file__).with_name('damage-tail.c'), '-ldl'], check=True)
        job.update(LD_PRELOAD=str(shim), TIDEFS_QA_DAMAGE_MEMBER=str(member),
                   TIDEFS_QA_DAMAGE_OFFSET=str(prefix + length - 31))
    source = os.memfd_create('media-scratch-input', os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
    output = os.memfd_create('media-scratch-output', os.MFD_CLOEXEC)
    fence = os.memfd_create('media-scratch-fence', os.MFD_CLOEXEC)
    disk = os.open(member, os.O_RDWR)
    worker = sp.Popen([args.service.resolve(strict=True), root, '1', '1'], env=job)
    try:
        deadline = time.monotonic() + 8
        while not all((root / lane).is_socket() for lane in ('read', 'write')):
            assert worker.poll() is None and time.monotonic() < deadline
            time.sleep(.02)
        assert os.write(source, data) == length
        if not args.control:
            assert call('write', [(prefix, length)], [disk, fence, source], True) == errno.EIO
            assert os.pread(disk, 4096, prefix) == bytes(4096)
        fcntl.fcntl(source, fcntl.F_ADD_SEALS, seals)
        result = call('write', [(prefix, length)], [disk, fence, source], True)
        if args.corrupt:
            assert result == errno.EIO
            tail = length - 31
            assert os.pread(disk, 1, prefix + tail) == bytes([data[tail] ^ 1])
            print('tail corruption after the real stable barrier was refused')
        else:
            assert result == 0
            assert os.pread(disk, prefix, 0) == bytes(prefix)
            assert os.pread(disk, 19, prefix + length) == bytes(19)
            ranges = [(prefix + length - 97, 97), (prefix, length - 97)]
            assert call('read', ranges, [disk, output]) == 0
            assert os.pread(output, length, 0) == data[-97:] + data[:-97]
            print(f'worker_rss_kib={rss(worker.pid)}; exact 16 MiB stable write and reordered read')
    finally:
        worker.terminate()
        worker.wait(timeout=10)
        for fd in (source, output, fence, disk):
            os.close(fd)
