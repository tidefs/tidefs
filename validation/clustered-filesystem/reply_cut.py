# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Loopback fixture relay: withhold protected replies without terminating TLS."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, closing
from socket import IPPROTO_TCP, SHUT_RDWR, SHUT_WR, TCP_NODELAY, create_connection
from socketserver import BaseRequestHandler, ThreadingTCPServer
from threading import Event, Lock, Thread
from time import monotonic

EDIT = b'tidefs-filesystem-edit/1'
OBSERVE = b'tidefs-filesystem-observe/2'
RETURN_REPLIES = {'recall': b'tidefs-self-close/1', 'release': b'tidefs-return/1'}


class HeldReply:
    def __init__(self, protocol):
        self.protocol = protocol
        self.resume = Event()
        self.edit_streams = {}


class PausedReply:
    def __init__(self, protocol, seconds, *, armed_only=False, pause_result=None, cut_protocol=None):
        self.protocol = protocol
        self.cut_protocol = cut_protocol or protocol
        self.seconds = seconds
        self.armed_only = armed_only
        self.pause_result = pause_result
        self.resume = Event()


class DirectGrantReply(HeldReply):
    def __init__(self, *, paused=False):
        super().__init__(QueueReply.protocol)
        if not paused:
            self.resume.set()

    @staticmethod
    def acquire_result(records):
        # Protected records after client authentication. The fixture uses
        # unpadded TLS 1.3: each record has a 16-byte tag and content type.
        # The close alert adds two plaintext bytes, not part of the frame.
        size = 0
        while records:
            if len(records) < 5 or records[:3] != b'\x17\x03\x03':
                return False
            length = int.from_bytes(records[3:5], 'big')
            if not 17 <= length <= len(records) - 5:
                return False
            if length != 19:
                size += length - 17
            records = records[5 + length:]
        # Only the 81-byte acquisition reply, not the 74-byte status with
        # one grant (both have the same 84-byte envelope).
        return size == 84 + 81


class EditConnectCut:
    protocol = EDIT

    def __init__(self):
        self.blocked = Event()


class EditGate:
    protocol = EDIT

    def __init__(self):
        self.allow = Event()


class DelayedReply:
    def __init__(self, protocol):
        self.protocol = protocol
        self.leader = None
        self.retired = Event()
        self.reused = Event()
        self.fresh = Event()


class QueueReply:
    protocol = b'tidefs-acquire/1'

    def __init__(self):
        self.leader = None
        self.poll = Event()
        self.allow_poll = Event()
        self.resume = Event()


class ObservationStreams:
    def __init__(self):
        self.lock = Lock()
        self.live = set()
        self.accepted = 0
        self.close_once = set()
        self.closed_until = 0
        self.prefix = {}
        self.truncated = Event()

    def truncate_after(self, size, refuse=()):
        # Only a connection already open when the application makes its
        # call can trigger the cut. Optionally refuse the next sweep.
        with self.lock:
            self.truncated.clear()
            self.prefix = dict.fromkeys(self.live, size)
            self.close_once = set(refuse)
            return self.accepted

    def split_at(self, conn, size):
        with self.lock:
            left = self.prefix.get(conn)
            if left is None:
                return None
            if size <= left:
                self.prefix[conn] -= size
                return None
            self.prefix.clear()
            return left

    @contextmanager
    def interrupt(self, slots, seconds=0):
        with self.lock:
            self.close_once = set(slots)
            self.closed_until = monotonic() + seconds
        try:
            self.disconnect()
            yield
        finally:
            with self.lock:
                self.closed_until = 0

    def interrupted_all(self):
        with self.lock:
            return not self.close_once

    def accept(self, slot, conn):
        with self.lock:
            self.accepted += 1
            if slot in self.close_once or monotonic() < self.closed_until:
                self.close_once.discard(slot)
                return False
            self.live.add(conn)
            return True

    def discard(self, conn):
        with self.lock:
            self.live.discard(conn)
            self.prefix.pop(conn, None)

    def count(self):
        with self.lock:
            return self.accepted

    def disconnect(self):
        with self.lock:
            closed = 0
            for conn in self.live:
                try:
                    conn.shutdown(SHUT_RDWR)
                    closed += 1
                except OSError:
                    pass
            return closed


def first_record(sock):
    def exact(size):
        data = bytearray()
        while len(data) != size:
            part = sock.recv(size - len(data))
            if not part:
                raise EOFError('incomplete TLS record')
            data.extend(part)
        return bytes(data)
    head = exact(5)
    if head[:2] != b'\x16\x03':
        raise ValueError('expected a TLS ClientHello')
    return head + exact(int.from_bytes(head[3:], 'big'))


class Relay(ThreadingTCPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, slot, offers_alpn, cutting, result, streams, hold, upstream):
        self.slot = slot
        self.upstream = upstream
        self.offers_alpn = offers_alpn
        self.cutting = cutting
        self.result = result
        self.streams = streams
        self.hold = hold
        super().__init__(('127.0.0.1', 17670 + slot), Exchange)


class Exchange(BaseRequestHandler):
    def handle(self):
        client = self.request
        client.settimeout(6)
        client.setsockopt(IPPROTO_TCP, TCP_NODELAY, 1)
        relay = self.server
        stream = None
        try:
            hello = first_record(client)
            if relay.streams is not None and relay.offers_alpn(hello, OBSERVE):
                stream = relay.streams
                if not stream.accept(relay.slot, client):
                    return
            hold = relay.hold
            protocol = hold.protocol if hold else EDIT
            if isinstance(hold, PausedReply):
                protocol = hold.cut_protocol
            selected = relay.offers_alpn(hello, protocol)
            pause_reply = isinstance(hold, PausedReply) and (
                selected if hold.protocol == protocol else relay.offers_alpn(hello, hold.protocol))
            if selected and isinstance(relay.hold, EditConnectCut) and relay.hold.blocked.is_set():
                # Drop the ClientHello before opening the voter connection.
                relay.result.put(relay.slot)
                return
            # The refill cut spans one synchronous write. A connection
            # opened before the cut served an earlier request.
            opened_during_cut = relay.cutting.is_set()
            delay = False
            if selected and isinstance(relay.hold, DelayedReply) and relay.slot == relay.hold.leader:
                if relay.hold.retired.is_set():
                    relay.hold.fresh.set()
                else:
                    delay = True
            if selected and isinstance(relay.hold, QueueReply) and relay.cutting.is_set():
                if relay.hold.leader is not None:
                    # Only withhold the leader's ticket and withdrawal replies.
                    selected = relay.slot == relay.hold.leader
                else:
                    # Park the next queue poll until the first writer returns.
                    relay.hold.poll.set()
                    if not relay.hold.allow_poll.wait(timeout=6):
                        return
            with closing(create_connection(relay.upstream, timeout=6)) as server:
                server.setsockopt(IPPROTO_TCP, TCP_NODELAY, 1)
                server.sendall(hello)
                protected = Event()

                def upload():
                    # No TLS session tickets or resumption: once the next
                    # client flight arrives the server's own flight is over.
                    # Set the cut before forwarding any client auth or request.
                    while data := client.recv(16384):
                        if selected and isinstance(relay.hold, EditGate) and not protected.is_set():
                            # The inode check has succeeded but no edit has
                            # reached this voter. Gate only the client flight.
                            relay.result.put(relay.slot)
                            if not relay.hold.allow.wait(timeout=5):
                                return
                        if delay and relay.hold.retired.is_set():
                            relay.hold.reused.set()
                            if protocol == OBSERVE:
                                continue  # The voter already closed its end.
                        protected.set()
                        server.sendall(data)
                    server.shutdown(SHUT_WR)

                def download():
                    dropped = 0
                    buffered = bytearray() if delay else None
                    direct = bytearray() if selected and isinstance(relay.hold, DirectGrantReply) else None
                    while data := server.recv(16384):
                        if (pause_reply and protected.is_set() and not relay.hold.resume.is_set()
                                and (not relay.hold.armed_only or relay.cutting.is_set())):
                            (relay.hold.pause_result or relay.result).put((relay.slot, len(data)))
                            if not relay.hold.resume.wait(timeout=relay.hold.seconds):
                                client.shutdown(SHUT_RDWR)
                                return 0
                        if stream is not None:
                            prefix = stream.split_at(client, len(data))
                            if prefix is not None:
                                client.sendall(data[:prefix])
                                stream.truncated.set()
                                break
                        if delay and protected.is_set():
                            if len(buffered) + len(data) > 4096:
                                raise ValueError('oversized protected reply')
                            buffered.extend(data)
                        elif direct is not None and protected.is_set() and relay.cutting.is_set():
                            if len(direct) + len(data) > 4096:
                                raise ValueError('oversized protected acquisition reply')
                            direct.extend(data)
                        elif selected and protected.is_set() and relay.cutting.is_set():
                            dropped += len(data)
                        else:
                            client.sendall(data)
                    if buffered:
                        # The voter has already retired this connection. The
                        # holder must still get the complete original reply.
                        relay.result.put((relay.slot, len(buffered)))
                        relay.hold.retired.set()
                        client.sendall(buffered)
                        if protocol == OBSERVE:
                            # Delay EOF too. The upload worker waits for the
                            # holder to close this leg, bounded by its timeout.
                            return 0
                    if direct:
                        if relay.hold.acquire_result(direct):
                            dropped = len(direct)
                        else:
                            client.sendall(direct)
                    if dropped and isinstance(relay.hold, (HeldReply, QueueReply)):
                        # The voter finished its reply. Let the test stop it
                        # before the holder sees EOF and tries the next route.
                        if protocol == EDIT and isinstance(relay.hold, HeldReply):
                            relay.hold.edit_streams[relay.slot] = 'new' if opened_during_cut else 'reused'
                        relay.result.put((relay.slot, dropped))
                        relay.hold.resume.wait(timeout=6)
                        dropped = 0
                    client.shutdown(SHUT_WR)
                    return dropped

                with ThreadPoolExecutor(max_workers=1) as pool:
                    up = pool.submit(upload)
                    dropped = download()
                    up.result()
                if dropped:
                    relay.result.put((relay.slot, dropped))
        except (ConnectionError, EOFError, TimeoutError, OSError):
            # Refusal/stop is expected. Evidence uses only completed legs and
            # an independently committed and applied namespace change.
            return
        finally:
            if stream is not None:
                stream.discard(client)


@contextmanager
def relays(slots, offers_alpn, cutting, result, streams=None, hold=None, *, upstream=None):
    live = []
    try:
        for slot in slots:
            target = ('127.0.0.1', 17660 + slot) if upstream is None else upstream(slot)
            relay = Relay(slot, offers_alpn, cutting, result, streams, hold, target)
            thread = Thread(target=relay.serve_forever, kwargs={'poll_interval': .05}, daemon=True)
            live.append((relay, thread))
            thread.start()
        yield
    finally:
        for relay, thread in live:
            relay.shutdown()
            thread.join()
            relay.server_close()
