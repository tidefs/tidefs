# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Observe only RoCEv2 UDP header fields on the private source/sink link."""
from collections import Counter


class RxeLink:
    def __init__(self, flight=False, loss=False, attach=False, no_send=False):
        self.attach = attach
        self.loss = loss
        self.no_send = no_send
        self.flight = flight
        self.allowed = False
        self.returned = False
        self.packets = Counter()
        self.done = set()
        self.passed = set()
        self.exited = set()

    def source_step(self, stops):
        if not self.flight or self.allowed or stops != 1 or self.packets:
            raise RuntimeError('invalid late-send boundary')
        self.allowed = True
        return b'RECALL-SOURCE' if self.no_send else b'SEND-ALLOWED'

    def observe(self, phase, src, dst, frame):
        if frame[12:14] == b'\x86\xdd' and len(frame) >= 62 and frame[20] == 17:
            udp = 54  # The fixture RXE provider uses no IPv6 extension headers.
        elif frame[12:14] == b'\x08\x00' and len(frame) >= 42 and frame[23] == 17:
            ihl = (frame[14] & 15) * 4
            if ihl < 20 or len(frame) < 14 + ihl + 8 or int.from_bytes(frame[20:22], 'big') & 0x1fff:
                return
            udp = 14 + ihl
        else:
            return
        if int.from_bytes(frame[udp+2:udp+4], 'big') != 4791:
            return
        if {src, dst} != {4, 5}:
            raise RuntimeError('unexpected RDMA route')
        if self.attach and phase != 1:
            raise RuntimeError('RDMA before the pre-attachment stop')
        if self.loss or self.no_send:
            raise RuntimeError('unexpected RDMA packet from unsubmitted source')
        if self.flight and (phase != 1 or not self.allowed):
            raise RuntimeError('RDMA before leader stop and sink recall')
        self.packets[phase, src, dst] += 1

    def check(self, boot_ids, stopped, traffic):
        if self.loss:
            if (self.done != {5} or self.passed != self.done or stopped != [4] or self.packets or
                    len(set(boot_ids.values())) != 5):
                raise RuntimeError('missing source loss or surviving receiver result')
            if not any(traffic[1, 5, n, 19202] and traffic[1, n, 5, 19202] for n in (1, 2, 3)):
                raise RuntimeError('receiver did not contact authority after source loss')
            print('five boots; source 4 reaped before send; no RDMA data forwarded')
            return
        if not self.returned or self.done != {4, 5} or self.passed != self.done or len(stopped) != 1:
            raise RuntimeError('both endpoints must pass after one leader stop')
        if len(set(boot_ids.values())) != 5:
            raise RuntimeError('missing a guest boot identity')
        if self.no_send and (not self.allowed or self.packets):
            raise RuntimeError('missing source recall boundary or unexpected RDMA')
        phases = () if self.no_send else (1,) if self.flight or self.attach else (0, 1)
        for phase in phases:
            if not (self.packets[phase, 4, 5] and self.packets[phase, 5, 4]):
                raise RuntimeError('missing RDMA traffic on one side of the stop')
        x, y = sorted({1, 2, 3} - set(stopped))
        if not (traffic[1, x, y, 19201] and traffic[1, y, x, 19201]):
            raise RuntimeError('surviving voters did not exchange Raft traffic')
        for holder in (4, 5):
            if not any(traffic[1, holder, n, 19202] and traffic[1, n, holder, 19202] for n in (x, y)):
                raise RuntimeError('holder did not exchange service traffic with a survivor')
        print('five boots; stopped voter', stopped, '; RXE packets (stop count, source, sink):', dict(self.packets))
