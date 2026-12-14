#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Private host supervisor for the SUME management application."""

import argparse
import fcntl
import json
import os
import select
import socket
import stat
import struct
import termios
import time
import zlib
from pathlib import Path

from manager import receive


MAGIC = b'TFS1'
BOOT, RETIRE_BLOCK, RETIRE_FILE = 1, 2, 3
GRANT = 77


def plan(config):
    tag = config['tag'].encode('ascii')
    if not 1 <= len(tag) <= 36 or any(not 33 <= b <= 126 for b in tag):
        raise ValueError('invalid mount tag')
    region = config['region']
    if not 0 <= region < 512:
        raise ValueError('invalid DDR region')
    raw = struct.pack('<I', region)
    for key in ('block', 'file'):
        p = config[key]
        macs = [bytes.fromhex(p[n].replace(':', '')) for n in ('card_mac', 'owner_mac')]
        if any(len(mac) != 6 for mac in macs):
            raise ValueError('invalid MAC address')
        raw += struct.pack('<QQ8s8sQI', p['dma_base'], p['dma_limit'], *macs,
                           p['attachment'], p['timeout'])
    return raw + tag.ljust(36, b'\0')


def checksum(frame):
    return struct.pack('<I', zlib.crc32(frame))


def exchange(fd, op, payload=b'', timeout=5):
    # The private serial endpoint is neither a guest channel nor a retry
    # protocol. Unknown results must leave the histories unresolved.
    head = MAGIC + os.urandom(8) + bytes([op])
    frame = head + payload
    frame += checksum(frame)
    deadline = time.monotonic() + timeout

    def ready(read):
        left = deadline - time.monotonic()
        reading, writing, _ = select.select([fd] if read else [], [] if read else [fd], [], max(left, 0))
        if left <= 0 or not (reading if read else writing):
            raise TimeoutError('uncertain board command result')

    while frame:
        ready(False)
        n = os.write(fd, frame)
        if n <= 0:
            raise OSError('uncertain board command write')
        frame = frame[n:]
    reply = bytearray()
    while len(reply) < 18:
        ready(True)
        part = os.read(fd, 18 - len(reply))
        if not part:
            raise EOFError('uncertain board command EOF')
        reply.extend(part)
    if reply[:13] != head or checksum(reply[:-4]) != reply[-4:]:
        raise ValueError('uncertain board command reply')
    if reply[13]:
        raise ValueError(f'board command failed (status {reply[13]})')


def serve(fd, mapping, owners, fences):
    if len(mapping) != 128:
        raise ValueError('invalid board map length')
    # Ownership stays with the managers. The host never sends D on an
    # incomplete grant, a board disconnect, or a failed command.
    for owner in owners:
        owner.settimeout(120)
    grants = [receive(owner, GRANT) for owner in owners]
    exchange(fd, BOOT, mapping + b''.join(grants))
    del grants
    live = dict(zip(b'BF', owners, strict=True))
    while live:
        readers, _, _ = select.select([fences, *live.values()], [], [])
        if any(owner in readers for owner in live.values()):
            raise EOFError('storage owner disconnected before retirement')
        token = os.read(fences, 1)
        if not token or token[0] not in live:
            raise ValueError('missing or invalid platform fence')
        owner = live.pop(token[0])
        exchange(fd, RETIRE_BLOCK if token == b'B' else RETIRE_FILE)
        owner.sendall(b'D')
        if owner.recv(1):
            raise ValueError('unexpected data after retirement')


def open_serial(path):
    fd = os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        if not stat.S_ISCHR(os.fstat(fd).st_mode):
            raise ValueError('expected a local serial character device')
        fcntl.ioctl(fd, termios.TIOCEXCL)
        attrs = termios.tcgetattr(fd)
        attrs[:6] = [0, 0, termios.CS8 | termios.CREAD | termios.CLOCAL, 0,
                     termios.B115200, termios.B115200]
        attrs[6][termios.VMIN] = 1
        attrs[6][termios.VTIME] = 0
        termios.tcsetattr(fd, termios.TCSANOW, attrs)
    except BaseException:
        os.close(fd)
        raise
    return fd


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('serial', type=Path, help='exclusive physical 115200 baud management TTY')
    parser.add_argument('map', type=Path, help='platform DMA, MAC and mount-tag JSON (no keys)')
    parser.add_argument('block_owner', type=int, help='inherited manager-side grant stream for block')
    parser.add_argument('file_owner', type=int, help='inherited manager-side grant stream for file')
    args = parser.parse_args()
    try:
        if min(args.block_owner, args.file_owner) < 3 or args.block_owner == args.file_owner:
            raise ValueError('expected two distinct inherited owner streams')
        mapping = plan(json.loads(args.map.read_bytes()))
        serial = open_serial(args.serial)
        try:
            with socket.socket(fileno=args.block_owner) as block, socket.socket(fileno=args.file_owner) as files:
                serve(serial, mapping, (block, files), 0)
        finally:
            os.close(serial)
    except (OSError, EOFError, ValueError, KeyError, TypeError, struct.error) as error:
        # Do not log request bytes or JSON values, even on a malformed command.
        raise SystemExit(f'SUME management stopped: {type(error).__name__}; inspect owner histories') from None


if __name__ == '__main__':
    main()
