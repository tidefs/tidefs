#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Private fixture relay: withhold the second write reply without terminating TLS."""
import argparse
import asyncio
import json
import os
from pathlib import Path
import runpy
import subprocess as sp
import sys

OFFER = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'clustered-ublk-cut/run.py'))['offers_alpn']
BIND = '192.0.2.254'
PORT = 19300
# Synthetic P-256 credentials have a much smaller client auth flight; the
# 4 KiB write cannot finish before this floor. Count TLS wire bytes in the
# upload, not read boundaries. The test requires a full upstream response
# following the request EOF before accepting this injected loss.
WRITE_FLOOR = 3072


class Relay:
    def __init__(self, release, services):
        self.writes = 0
        self.release = release
        self.services = services

    async def stream(self, slot, front, client):
        back = None
        try:
            head = await front.readexactly(5)
            if head[:2] != b'\x16\x03':
                raise RuntimeError('expected a TLS ClientHello')
            record = head + await front.readexactly(int.from_bytes(head[3:5], 'big'))
            write = OFFER(record, b'tidefs-write/1')
            receipt = OFFER(record, b'tidefs-write-receipt/1')
            number = None
            if write:
                self.writes += 1
                number = self.writes
                print(f'RELAY-WRITE {number} {slot}', flush=True)
            cut = number == 2
            server, back = await asyncio.open_connection(*self.services[slot - 1])
            back.write(record)
            await back.drain()
            uploaded = len(record)
            response_size = dropped = 0
            request_eof = response_eof = False

            async def upload():
                nonlocal uploaded, request_eof
                while chunk := await front.read(16384):
                    uploaded += len(chunk)
                    back.write(chunk)
                    await back.drain()
                request_eof = True
                back.write_eof()
                if receipt:
                    print(f'RELAY-RECEIPT-QUERY {slot}', flush=True)

            async def download():
                nonlocal dropped, response_size, response_eof
                while chunk := await server.read(16384):
                    if number is not None and uploaded >= WRITE_FLOOR:
                        response_size += len(chunk)
                        if cut:
                            dropped += len(chunk)
                            continue
                    client.write(chunk)
                    await client.drain()
                response_eof = True
                if not cut:
                    client.write_eof()

            async with asyncio.timeout(10):
                async with asyncio.TaskGroup() as group:
                    group.create_task(upload())
                    group.create_task(download())
            if receipt and request_eof and response_eof:
                print(f'RELAY-RECEIPT-EXCHANGE {slot}', flush=True)
            if number is not None:
                if not (request_eof and response_eof and uploaded > 4096 and response_size > 0):
                    raise RuntimeError('write stream did not contain a complete exchange')
                print(f'RELAY-WRITE-REPLY {number} {slot} {response_size} {dropped}', flush=True)
                if cut:
                    if self.release is not None:
                        if await asyncio.wait_for(self.release.readline(), 2) != b'LEADER CUT\n':
                            raise RuntimeError('missing leader cut confirmation')
                        print(f'RELAY-LOSS-RELEASED {slot}', flush=True)
                    client.write_eof()
        except (ConnectionError, asyncio.IncompleteReadError, ExceptionGroup) as e:
            print(f'RELAY-CONNECTION {slot}: {e!r}', flush=True)
        except (TimeoutError, RuntimeError) as e:
            print(f'RELAY-FAIL {slot}: {e!r}', flush=True)
        finally:
            client.close()
            if back is not None:
                back.close()


async def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--await-leader-cut', action='store_true',
                   help='require cut confirmation on stdin before releasing the lost reply')
    p.add_argument('--loopback', nargs=3, type=int, metavar='PORT',
                   help='forward to three loopback voter services in the private LiteX QA namespace')
    args = p.parse_args()
    links = {link['ifname'] for link in json.loads(sp.check_output(['ip', '-j', 'link', 'show']))}
    bridge = {'lo', 'nodebr', 'nodetap1', 'nodetap2', 'nodetap3'}
    card = {'lo', 'blkcard', 'blkpool', 'fscard', 'fspool'}
    expected = ({'lo'}, card) if args.loopback else (bridge, bridge | {'nodetap4'})
    if os.readlink('/proc/self/ns/net') == os.readlink('/proc/1/ns/net') or links not in expected:
        raise SystemExit('refusing to run outside the isolated guest-block test network')
    if args.loopback and (len(set(args.loopback)) != 3 or not all(1024 <= n <= 65535 for n in args.loopback)):
        p.error('supply three distinct unprivileged ports')
    release = None
    if args.await_leader_cut:
        release = asyncio.StreamReader(limit=32)
        await asyncio.get_running_loop().connect_read_pipe(
            lambda: asyncio.StreamReaderProtocol(release), sys.stdin.buffer)
    bind = '127.0.0.1' if args.loopback else BIND
    services = [(bind, n) for n in args.loopback] if args.loopback else [(f'192.0.2.{i}', 19202) for i in (1, 2, 3)]
    relay = Relay(release, services)
    listeners = []
    for i in (1, 2, 3):
        listeners.append(await asyncio.start_server(
            lambda r, w, slot=i: relay.stream(slot, r, w), bind, 0 if args.loopback else PORT + i))
    ports = [str(server.sockets[0].getsockname()[1]) for server in listeners]
    print('RELAY-READY' + (' ' + ' '.join(ports) if args.loopback else ''), flush=True)
    await asyncio.gather(*(s.serve_forever() for s in listeners))


if __name__ == '__main__':
    asyncio.run(main())
