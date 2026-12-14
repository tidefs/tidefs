# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One exclusive file attachment, two independent credits, one MAC."""

from litex.gen import LiteXModule
from migen import C, Cat, If, Mux, Signal

from block import READ, WRITE
from link import StorageLink
from virtqueue import FileSpan


class FrameChoice(LiteXModule):
    """Lock on offer, not acceptance. Don't release a partial frame on FLR."""

    def __init__(self):
        self.cold_reset, self.ready, self.hip, self.ordinary, self.last = (Signal() for _ in range(5))
        self.locked, self.priority_turn, self.select_hip, self.valid = (Signal() for _ in range(4))
        self.comb += [
            self.select_hip.eq(Mux(self.locked, self.priority_turn,
                                   self.hip & (self.priority_turn | ~self.ordinary))),
            self.valid.eq(~self.cold_reset & Mux(self.select_hip, self.hip, self.ordinary)),
        ]
        done = self.ready & self.last
        self.sync += If(self.cold_reset,
            self.locked.eq(0), self.priority_turn.eq(1)
        ).Elif(self.valid,
            self.locked.eq(~done), self.priority_turn.eq(self.select_hip ^ done))


class FileExchange(LiteXModule):
    """The peer dispatches once. The second command reads its saved reply."""

    def __init__(self):
        self.cold_reset, self.cancel, self.priority_lane = Signal(), Signal(), Signal()
        self.present, self.ready, self.result_valid, self.success = (Signal() for _ in range(4))
        self.response, self.capacity = Signal(32), Signal(18)
        self.operation, self.phase = Signal(64), Signal(2)
        self.idle, self.upload, self.download = Signal(), Signal(), Signal()
        self.announce, self.consume, self.fenced = Signal(), Signal(), Signal()
        idle, upload, fetch, download = range(4)
        phase = self.phase
        run = ~self.cold_reset & ~self.cancel & ~self.fenced
        full = self.operation == (1 << 64) - 1
        fits = Mux(self.priority_lane, self.response == 0,
                   (self.response >= 16) & (self.response <= self.capacity) &
                   (self.response <= FileSpan.MAX_FRAME))
        self.comb += [
            self.idle.eq(phase == idle), self.upload.eq(run & self.idle & self.present & ~full),
            self.download.eq(run & (phase == fetch)),
            self.consume.eq(run & ((phase == upload) | (phase == download))),
            self.announce.eq(run & (phase == upload) & self.result_valid & self.success & fits),
        ]
        self.sync += If(self.cold_reset,
            self.fenced.eq(0), phase.eq(idle), self.operation.eq(0)
        ).Elif(self.cancel,
            phase.eq(idle), If(self.operation != 0, self.fenced.eq(1))
        ).Elif(self.idle & self.present & full, self.fenced.eq(1))\
         .Elif(self.upload & self.ready, self.operation.eq(self.operation + 1), phase.eq(upload))\
         .Elif(self.download & self.ready, phase.eq(download))\
         .Elif(self.consume & self.result_valid,
            If(~self.success | ((phase == upload) & ~fits), self.fenced.eq(1), phase.eq(idle))
            .Elif((phase == upload) & ~self.priority_lane, phase.eq(fetch))
            .Else(phase.eq(idle)))


class FileLane(LiteXModule):
    """A padded sector transfer never extends a guest grant."""

    def __init__(self, service, priority):
        self.exchange = ex = FileExchange()
        self.link = link = StorageLink(b'TIDEHIP1' if priority else b'TIDEFUS1')
        ctrl = link.control
        self.cold_reset = ctrl.cold_reset
        self.fenced, self.abort = Signal(), Signal()
        left, response = Signal(18), Signal(18)
        size = Mux(ex.upload, service.input_bytes, response)
        # The final upload beat can contain ungranted bytes. Don't send them
        # or use the service's next request to fill the rest of the sector.
        padding = left == 0
        outgoing = Cat(*(Mux(left > i, service.request_data[8*i:8*i+8], 0) for i in range(16)))
        self.comb += [
            ex.cold_reset.eq(self.cold_reset), ex.cancel.eq(service.service_flush | self.abort),
            ex.priority_lane.eq(int(priority)), ex.present.eq(service.request_valid),
            ex.ready.eq(ctrl.admit), ex.success.eq(ctrl.success), ex.result_valid.eq(ctrl.result_valid),
            ex.response.eq(link.response), ex.capacity.eq(service.capacity),
            self.fenced.eq(ex.fenced | ctrl.fenced),
            ctrl.cancel.eq(ex.cancel), ctrl.request.eq(ex.upload | ex.download),
            ctrl.op.eq(Mux(ex.upload, WRITE, READ)), ctrl.result_ready.eq(ex.consume),
            link.operation.eq(ex.operation + ex.upload), link.flush.eq(0),
            link.address.eq(Cat(service.input_bytes, C(0, 14), service.capacity, C(0, 14))),
            link.length.eq((size + 511) & 0x3fe00),
            link.serial.eq(int.from_bytes(b'tidefs', 'little')),
            service.service_idle.eq(ex.idle & ctrl.idle),
            ctrl.put.eq(padding | service.request_valid), link.sink_data.eq(outgoing),
            service.request_ready.eq(~padding & ctrl.sink_ready),
            service.reply_valid.eq(ex.announce), service.reply_status.eq(0),
            service.reply_length.eq(link.response[:18]),
            ctrl.take.eq(padding | service.output_ready), service.output_data.eq(link.source_data),
            service.output_valid.eq(~padding & ctrl.source_valid),
        ]
        advanced = (ctrl.put & ctrl.sink_ready) | (ctrl.take & ctrl.source_valid)
        self.sync += If(ex.announce, response.eq(link.response[:18]))
        self.sync += If(ctrl.first, left.eq(size)).Elif(advanced,
            left.eq(Mux(left > 16, left - 16, 0)))


class FileLink(LiteXModule):
    """Share only the frame streams. Neither queue owns the other's credit."""

    def __init__(self, cold_reset, priority, ordinary):
        self.priority = hip = FileLane(priority, True)
        self.ordinary = normal = FileLane(ordinary, False)
        self.choice = choice = FrameChoice()
        first, second = hip.link, normal.link
        for name in ('mac_local', 'mac_peer', 'session', 'attachment', 'key', 'timeout',
                     'minimum_generation', 'online', 'rx_valid', 'rx_last', 'rx_data', 'stream_reset'):
            signal = getattr(first, name)
            setattr(self, name, signal)
            self.comb += getattr(second, name).eq(signal)
        self.generation = first.generation
        self.tx_ready, self.tx_valid = choice.ready, choice.valid
        self.tx_data, self.tx_last = Signal(64), choice.last
        self.fenced = Signal()
        select = choice.select_hip
        self.comb += [
            hip.cold_reset.eq(cold_reset), normal.cold_reset.eq(cold_reset),
            self.fenced.eq(hip.fenced | normal.fenced), choice.cold_reset.eq(cold_reset),
            hip.abort.eq(self.fenced), normal.abort.eq(self.fenced),
            priority.offline.eq(self.fenced), ordinary.offline.eq(self.fenced),
            choice.hip.eq(first.tx_valid), choice.ordinary.eq(second.tx_valid),
            first.tx_ready.eq(choice.ready & select), second.tx_ready.eq(choice.ready & ~select),
            choice.last.eq(Mux(select, first.tx_last, second.tx_last)),
            self.tx_data.eq(Mux(select, first.tx_data, second.tx_data)),
        ]
