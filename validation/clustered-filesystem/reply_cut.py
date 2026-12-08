# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Loopback fixture relay: withhold protected replies without terminating TLS."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, closing
from socket import SHUT_WR, create_connection
from socketserver import BaseRequestHandler, ThreadingTCPServer
from threading import Event, Thread

RENAME = b'tidefs-filesystem-rename/1'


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

    def __init__(self, slot, offers_alpn, cutting, result):
        self.slot = slot
        self.offers_alpn = offers_alpn
        self.cutting = cutting
        self.result = result
        super().__init__(('127.0.0.1', 17670 + slot), Exchange)


class Exchange(BaseRequestHandler):
    def handle(self):
        client = self.request
        client.settimeout(6)
        relay = self.server
        try:
            hello = first_record(client)
            cut = relay.cutting.is_set() and relay.offers_alpn(hello, RENAME)
            with closing(create_connection(('127.0.0.1', 17660 + relay.slot), timeout=6)) as server:
                server.sendall(hello)
                protected = Event()

                def upload():
                    # No TLS session tickets or resumption: once the next
                    # client flight arrives the server's own flight is over.
                    # Set the cut before forwarding any client auth or request.
                    while data := client.recv(16384):
                        protected.set()
                        server.sendall(data)
                    server.shutdown(SHUT_WR)

                def download():
                    dropped = 0
                    while data := server.recv(16384):
                        if cut and protected.is_set():
                            dropped += len(data)
                        else:
                            client.sendall(data)
                    client.shutdown(SHUT_WR)
                    return dropped

                with ThreadPoolExecutor(max_workers=1) as pool:
                    up = pool.submit(upload)
                    dropped = download()
                    up.result()
                if cut:
                    relay.result.put((relay.slot, dropped))
        except (ConnectionError, EOFError, TimeoutError, OSError):
            # Refusal/stop is expected. Evidence uses only completed legs and
            # an independently committed and applied namespace change.
            return


@contextmanager
def relays(slots, offers_alpn, cutting, result):
    live = []
    try:
        for slot in slots:
            relay = Relay(slot, offers_alpn, cutting, result)
            thread = Thread(target=relay.serve_forever, kwargs={'poll_interval': .05}, daemon=True)
            live.append((relay, thread))
            thread.start()
        yield
    finally:
        for relay, thread in live:
            relay.shutdown()
            thread.join()
            relay.server_close()
