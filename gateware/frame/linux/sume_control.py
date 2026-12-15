#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Private host supervisor for the SUME management application."""

import argparse
import array
import fcntl
import json
import os
import select
import socket
import stat
import struct
import subprocess as sp
import termios
import time
import zlib
from pathlib import Path

from manager import REPORT, receive


MAGIC = b'TFS1'
BOOT, RETIRE_BLOCK, RETIRE_FILE, REBIND_BLOCK, REBIND_FILE, REBIND_PAIR = range(1, 7)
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
        base, limit = p['dma_base'], p['dma_limit']
        attachment, timeout = p['attachment'], p['timeout']
        macs = [bytes.fromhex(p[n].replace(':', '')) for n in ('card_mac', 'owner_mac')]
        # Match the card's static map checks before collecting storage grants.
        if not (0 <= base < limit < 1 << 64) or (base | limit) & 4095:
            raise ValueError(f'{key} DMA window must be nonempty and 4 KiB aligned')
        if macs[0] == macs[1] or any(len(mac) != 6 or not any(mac) or mac[0] & 1 for mac in macs):
            raise ValueError(f'{key} requires two distinct nonzero unicast MAC addresses')
        if not (0 < attachment < 1 << 64 and 512 <= timeout < 1 << 32):
            raise ValueError(f'{key} requires a nonzero attachment ID and a timeout of at least 512 clocks')
        raw += struct.pack('<QQ8s8sQI', base, limit, *macs, attachment, timeout)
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


def attachment(owner):
    owner.settimeout(120)
    grant = receive(owner, GRANT)
    owner.sendall(b'I')
    identity = receive(owner, 32)
    return grant, identity


def supervisor_request(control):
    # Always take custody of received descriptors, including on refusal.
    raw, cmsgs, flags, _ = control.recvmsg(2, socket.CMSG_SPACE(8), socket.MSG_CMSG_CLOEXEC)
    fds = array.array('i')
    try:
        for level, kind, value in cmsgs:
            if (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS):
                fds.frombytes(value[:len(value) // fds.itemsize * fds.itemsize])
        if flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC) or len(raw) != 2 or raw[1] not in b'BF':
            raise ValueError('bad replacement request')
        if raw[0] == ord('r') and not fds:
            return raw, None
        if raw[0] == ord('a') and len(fds) == 1:
            successor = socket.socket(fileno=fds[0])
            fds.pop()
            if successor.type != socket.SOCK_STREAM or successor.family != socket.AF_UNIX:
                successor.close()
                raise ValueError('bad successor stream')
            return raw, successor
        raise ValueError('bad replacement request')
    finally:
        for fd in fds:
            os.close(fd)


def serve(fd, mapping, owners, fences, control=None, *, admitted=None, handed_back=None,
          paired_grants=None, paired_prior=None, prepared_block=None, file_guest_lost=None,
          handback_unresolved=None):
    if len(mapping) != 128:
        raise ValueError('invalid board map length')
    if handback_unresolved is not None and (control is not None or paired_grants is not None):
        raise ValueError('independent retirement requires separate owners')
    # Keep only public identity, session and generation off the board.
    live, retired, pending = {}, {}, []
    boot = []
    try:
        for index, (key, owner) in enumerate(zip(b'BF', owners, strict=True)):
            if paired_grants is not None:
                owner.settimeout(120)
                grant, identity = paired_grants[index], None
            elif control is None:
                owner.settimeout(120)
                grant, identity = receive(owner, GRANT), None
            else:
                grant, identity = attachment(owner)
            live[key] = owner, identity, grant[37:45], grant[:8]
            boot.append(grant)
    except (OSError, EOFError, ValueError):
        if prepared_block is not None and (block := live.get(ord('B'))) is not None:
            owner, _, session, opened = block
            owner.sendall(b'A')
            if owner.recv(1):
                raise ValueError('unexpected data after unused block return')
            prepared_block(int.from_bytes(session, 'little'), int.from_bytes(opened, 'little'))
        raise
    if paired_prior is None:
        exchange(fd, BOOT, mapping + b''.join(boot))
    else:
        exchange(fd, REBIND_PAIR, b''.join(struct.pack('<Q', prior) + grant
                                           for prior, grant in zip(paired_prior, boot, strict=True)))
    del boot, grant
    if prepared_block is not None:
        live[ord('B')][0].sendall(b'S')
    if admitted is not None:
        admitted(tuple(int.from_bytes(entry[2], 'little') for entry in live.values()))
    successors = []
    missing_return = False
    try:
        while live or retired:
            readers, _, _ = select.select([fences, *(entry[0] for entry in live.values()),
                                            *([control] if control is not None else [])], [], [])
            if any(entry[0] in readers for entry in live.values()):
                raise EOFError('storage owner disconnected before retirement')
            if control is not None and control in readers:
                request, successor = supervisor_request(control)
                key = request[1]
                if successor is not None:
                    successors.append(successor)
                    if key not in retired:
                        raise ValueError('replacement before clean retirement')
                    identity, prior, closed = retired[key]
                    grant, incoming = attachment(successor)
                    new, = struct.unpack_from('<Q', grant, 37)
                    if (identity != incoming or new != int.from_bytes(prior, 'little') + 1
                            or int.from_bytes(grant[:8], 'little') < closed):
                        # No serial command was issued. Refuse this grant without
                        # changing the retired record or disturbing the sibling.
                        successors.remove(successor)
                        successor.close()
                        del grant
                        control.sendall(bytes((ord('x'), key)))
                        continue
                    exchange(fd, REBIND_BLOCK if key == ord('B') else REBIND_FILE, prior + grant)
                    live[key] = successor, identity, grant[37:45], grant[:8]
                    del grant, retired[key]
                    control.sendall(request + struct.pack('<Q', new))
                    continue
                replacing = True
            else:
                request = os.read(fences, 1)
                if not request:
                    raise EOFError('platform did not retire all attachments')
                key, replacing = request[0], False
                if key == ord('X'):
                    if file_guest_lost is None or control is not None or paired_grants is not None:
                        raise ValueError('guest loss requires an independent quorum file owner')
                    key = ord('F')
            if key not in live:
                raise ValueError('missing or invalid platform fence')
            owner, identity, session, opened = live.pop(key)
            exchange(fd, RETIRE_BLOCK if key == ord('B') else RETIRE_FILE)
            guest_lost = request == b'X'
            action = b'X' if guest_lost else (b'C' if replacing else b'D')
            if paired_grants is not None:
                # The shared import is still serving the other port after
                # the first drain. Do not wait for a receipt until both stop.
                if replacing:
                    raise ValueError('paired owner cannot replace only one port')
                owner.sendall(action)
                pending.append((key, owner, session, opened))
                if live:
                    continue
                for given, channel, number, generation in pending:
                    if channel.recv(1):
                        raise ValueError('unexpected data after paired retirement')
                    handed_back(given, int.from_bytes(number, 'little'), int.from_bytes(generation, 'little'))
                continue
            number, generation = (int.from_bytes(raw, 'little') for raw in (session, opened))
            try:
                owner.sendall(action)
                receipt = receive(owner, REPORT.size) if replacing else None
                if owner.recv(1):
                    raise ValueError('unexpected data after retirement')
                if guest_lost:
                    file_guest_lost(number, generation)
                elif handed_back is not None:
                    handed_back(key, number, generation)
            except InterruptedError:
                raise
            except (OSError, EOFError, ValueError, struct.error, sp.TimeoutExpired):
                if handback_unresolved is None:
                    raise
                # The serial acknowledgement above is not a storage receipt.
                # Do not retry this port or close the sibling's owner stream.
                missing_return = True
                handback_unresolved(key, number)
                owner.close()
                continue
            if replacing:
                given, first, closed, *_ = REPORT.unpack(receipt)
                if struct.pack('<QQ', given, first) != session + opened or closed < first:
                    raise ValueError('wrong durable handback')
                retired[key] = identity, session, closed
                control.sendall(request + receipt)
            if owner in successors:
                successors.remove(owner)
                owner.close()
        if missing_return:
            raise ValueError('one or more quorum owner receipts unresolved after retirement')
    finally:
        for successor in successors:
            successor.close()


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
    parser.add_argument('--replacement-fd', type=int, help='private supervisor Unix seqpacket FD')
    args = parser.parse_args()
    try:
        if min(args.block_owner, args.file_owner) < 3 or args.block_owner == args.file_owner:
            raise ValueError('expected two distinct inherited owner streams')
        mapping = plan(json.loads(args.map.read_bytes()))
        serial = open_serial(args.serial)
        try:
            with socket.socket(fileno=args.block_owner) as block, socket.socket(fileno=args.file_owner) as files:
                if args.replacement_fd is None:
                    serve(serial, mapping, (block, files), 0)
                else:
                    if args.replacement_fd < 3 or args.replacement_fd in (args.block_owner, args.file_owner):
                        raise ValueError('expected a distinct replacement descriptor')
                    with socket.socket(fileno=args.replacement_fd) as control:
                        if control.family != socket.AF_UNIX or control.type != socket.SOCK_SEQPACKET:
                            raise ValueError('expected a local replacement control socket')
                        serve(serial, mapping, (block, files), 0, control)
        finally:
            os.close(serial)
    except (OSError, EOFError, ValueError, KeyError, TypeError, struct.error) as error:
        # Do not log request bytes or JSON values, even on a malformed command.
        raise SystemExit(f'SUME management stopped: {type(error).__name__}; inspect owner histories') from None


if __name__ == '__main__':
    main()
