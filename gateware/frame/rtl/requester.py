# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Share a decoded PCIe request and completion port across the three rings."""

from litex.gen import LiteXModule
from migen import Array, C, Case, Cat, If, Mux, Replicate, Signal


class DmaWindow(LiteXModule):
    """Place an authorized 1..16 byte command in at most two aligned windows."""

    def __init__(self):
        self.address, self.size, self.data = Signal(64), Signal(5), Signal(128)
        self.aligned, self.following, self.split = Signal(64), Signal(64), Signal()
        self.head_be, self.tail_be = Signal(16), Signal(16)
        self.head_data, self.tail_data = Signal(128), Signal(128)
        self.prefix, self.suffix, self.joined = Signal(128), Signal(128), Signal(128)
        offset = self.address[:4]
        shift = Cat(C(0, 3), offset)
        lanes = Signal(16)
        mask = Cat(*(Replicate(bit, 8) for bit in lanes))
        self.comb += [
            self.aligned.eq(Cat(C(0, 4), self.address[4:])),
            self.following.eq(self.aligned + 16),
            lanes.eq((1 << self.size) - 1),
            Cat(self.head_be, self.tail_be).eq(lanes << offset),
            self.split.eq(self.tail_be != 0),
            Cat(self.head_data, self.tail_data).eq((self.data & mask) << shift),
            self.joined.eq((Cat(self.prefix, self.suffix) >> shift) & mask),
        ]


class DmaArbiter(LiteXModule):
    """Rotate on issue, not on completion. Each queue owns a fixed tag."""

    def __init__(self):
        self.cold_reset, self.cursor = Signal(), Signal(2)
        self.request, self.issue, self.waiting, self.complete = (Signal(3) for _ in range(4))
        self.dma_valid, self.dma_ready, self.dma_function = Signal(), Signal(), Signal()
        self.cpl_valid, self.cpl_function = Signal(), Signal()
        self.dma_tag, self.cpl_tag = Signal(2), Signal(2)
        self.unexpected, self.quarantine = Signal(), Signal()
        pick = self.dma_tag
        choices = {}
        for i in range(3):
            j = (i + 1) % 3
            choices[i] = pick.eq(Mux(self.request[i], i, Mux(self.request[j], j, (i + 2) % 3)))
        match = Signal(3)
        for i in range(3):
            self.comb += match[i].eq(self.waiting[i] & (self.cpl_tag == i) &
                                     (self.cpl_function == int(i != 0)))
        self.comb += [
            Case(self.cursor, choices), self.dma_function.eq(pick != 0),
            self.dma_valid.eq(~self.cold_reset & (self.request != 0)),
            self.issue.eq(Mux(self.dma_valid & self.dma_ready, 1 << pick, 0)),
            self.unexpected.eq(~self.cold_reset & self.cpl_valid & (match == 0)),
            self.complete.eq(Mux(~self.cold_reset & self.cpl_valid & ~self.quarantine, match, 0)),
        ]
        # A stalled request stays first because its owner cannot withdraw it.
        self.sync += [
            If(self.cold_reset, self.cursor.eq(0)).Elif(self.dma_valid,
                self.cursor.eq(Mux(self.dma_ready, Mux(pick == 2, 0, pick + 1), pick))),
            If(self.cold_reset, self.quarantine.eq(0)).Elif(self.unexpected, self.quarantine.eq(1)),
        ]


class DmaControl(LiteXModule):
    """One logical command. Only an ordered read can retire posted stores."""

    def __init__(self):
        self.cold_reset, self.valid, self.write, self.split = (Signal() for _ in range(4))
        self.issue, self.complete, self.failed = Signal(), Signal(), Signal()
        self.request, self.tail, self.flush, self.waiting = (Signal() for _ in range(4))
        self.accepted, self.retire, self.save, self.trapped = (Signal() for _ in range(4))
        self.phase = phase = Signal(3)
        start, tail, flush, prefix, final, trapped = range(6)
        first = (phase == start) & self.valid
        response = self.complete & self.waiting & ~self.cold_reset
        lost = (phase == final) & self.write & self.failed
        self.comb += [
            self.tail.eq(phase == tail), self.flush.eq(phase == flush),
            self.waiting.eq((phase == prefix) | (phase == final)), self.trapped.eq(phase == trapped),
            self.request.eq(~self.cold_reset & (first | self.tail | self.flush)),
            self.accepted.eq(~self.cold_reset & first & self.issue),
            self.save.eq(response & (phase == prefix) & ~self.failed),
            self.retire.eq(response & ~self.save & ~lost),
        ]
        self.sync += If(self.cold_reset, phase.eq(start))\
            .Elif(self.accepted,
                If(self.split, phase.eq(Mux(self.write, tail, prefix)))
                .Else(phase.eq(Mux(self.write, flush, final))))\
            .Elif(self.tail & self.issue, phase.eq(Mux(self.write, flush, final)))\
            .Elif(self.flush & self.issue, phase.eq(final))\
            .Elif(self.save, phase.eq(tail))\
            .Elif(self.retire, phase.eq(start))\
            .Elif(response, phase.eq(trapped))


class Requester(LiteXModule):
    """Keep the command in QueueDma until the last return, including on FLR."""

    def __init__(self, queues):
        self.arbiter = arb = DmaArbiter()
        self.cold_reset = arb.cold_reset
        self.dma_valid, self.dma_ready = arb.dma_valid, arb.dma_ready
        self.dma_function, self.dma_tag = arb.dma_function, arb.dma_tag
        self.dma_write, self.dma_address, self.dma_be, self.dma_data = (
            Signal(), Signal(64), Signal(16), Signal(128))
        self.cpl_valid, self.cpl_function, self.cpl_tag = arb.cpl_valid, arb.cpl_function, arb.cpl_tag
        self.cpl_failed, self.cpl_data = Signal(), Signal(128)
        self.tx, self.rx = tx, rx = DmaWindow(), DmaWindow()
        lanes, saved = [], []
        for i, q in enumerate(queues):
            lane, word = DmaControl(), Signal(128)
            self.submodules += lane
            lanes.append(lane)
            saved.append(word)
            self.comb += [
                lane.cold_reset.eq(self.cold_reset), lane.valid.eq(q.dma_valid),
                lane.write.eq(q.dma_write), lane.split.eq(tx.split), lane.failed.eq(self.cpl_failed),
                lane.issue.eq(arb.issue[i]), lane.complete.eq(arb.complete[i]),
                arb.request[i].eq(lane.request), arb.waiting[i].eq(lane.waiting),
                q.dma_ready.eq(lane.accepted), q.ack_valid.eq(lane.retire),
                q.ack_failed.eq(self.cpl_failed), q.ack_data.eq(rx.joined),
            ]
            self.sync += If(lane.save, word.eq(self.cpl_data))
        # Independent selection lets a return and a request share a clock edge.
        # Only the selected lane uses tx.split, on its first issue.
        send, receive = Array(queues)[arb.dma_tag], Array(queues)[arb.cpl_tag]
        selected = Array(lanes)[arb.dma_tag]
        # A readable dword entirely inside even the smallest available ring.
        drain = Cat(C(0, 2), (send.avail + 2)[2:64])
        poison = arb.quarantine | arb.unexpected
        self.blk_quarantine, self.fs_quarantine = Signal(), Signal()
        self.comb += [
            self.blk_quarantine.eq(poison | lanes[0].trapped),
            self.fs_quarantine.eq(poison | lanes[1].trapped | lanes[2].trapped),
            tx.address.eq(send.dma_address), tx.size.eq(send.dma_size), tx.data.eq(send.dma_data),
            self.dma_write.eq(send.dma_write & ~selected.flush),
            self.dma_address.eq(Mux(selected.flush, drain,
                                    Mux(selected.tail, tx.following, tx.aligned))),
            self.dma_be.eq(Mux(selected.flush, 0, Mux(selected.tail, tx.tail_be, tx.head_be))),
            self.dma_data.eq(Mux(self.dma_write, Mux(selected.tail, tx.tail_data, tx.head_data), 0)),
            rx.address.eq(receive.dma_address), rx.size.eq(receive.dma_size),
            rx.prefix.eq(Mux(rx.split, Array(saved)[arb.cpl_tag], self.cpl_data)),
            rx.suffix.eq(self.cpl_data),
        ]
