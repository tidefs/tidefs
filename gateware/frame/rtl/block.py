# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One exclusive, stable-on-write volume behind the virtio-blk ring."""

from litex.gen import LiteXModule
from migen import C, Cat, If, Mux, Signal


READ, WRITE, FLUSH, ID, IO_ERROR, UNSUPPORTED = range(6)


class BlockPlan(LiteXModule):
    """The stable guest-volume policy, with lengths excluding header and status."""

    def __init__(self):
        self.kind, self.sector, self.sectors = Signal(32), Signal(64), Signal(64)
        self.input_len, self.output_len = Signal(18), Signal(18)
        self.flush_negotiated, self.action = Signal(), Signal(3)
        write = self.kind == 1
        size = Mux(write, self.input_len, self.output_len)
        # Sector arithmetic avoids a 73-bit byte offset. Keep the final carry.
        end = Cat(self.sector, C(0, 1)) + size[9:]
        whole = (size > 0) & (size <= 131072) & (size[:9] == 0)
        fits = whole & (end <= self.sectors)
        empty = (self.sector == 0) & (self.input_len == 0)
        self.comb += If(self.kind == 0,
            self.action.eq(Mux(fits & (self.input_len == 0), READ, IO_ERROR))
        ).Elif(write,
            self.action.eq(Mux(fits & (self.output_len == 0), WRITE, IO_ERROR))
        ).Elif((self.kind == 4) & self.flush_negotiated,
            self.action.eq(Mux(empty & (self.output_len == 0), FLUSH, IO_ERROR))
        ).Elif(self.kind == 8,
            self.action.eq(Mux(empty & (self.output_len == 20), ID, IO_ERROR))
        ).Else(self.action.eq(UNSUPPORTED))


class BlockControl(LiteXModule):
    """One command and one terminal result, plus a pinned stream on read."""

    def __init__(self):
        self.cold_reset, self.cancel, self.idle, self.storage_idle = (Signal() for _ in range(4))
        self.action, self.op, self.phase = Signal(3), Signal(3), Signal(3)
        self.input_len, self.output_len, self.length = Signal(18), Signal(18), Signal(18)
        self.request_valid, self.request_ready, self.request_last = Signal(), Signal(), Signal()
        self.command_valid, self.command_ready, self.command_id = Signal(), Signal(), Signal(64)
        self.sink_valid, self.sink_ready = Signal(), Signal()
        self.result_valid, self.result_ready, self.result_id = Signal(), Signal(), Signal(64)
        self.result_ok, self.result_stable, self.result_bytes = Signal(), Signal(), Signal(18)
        self.reply_valid, self.reply_ready, self.status = Signal(), Signal(), Signal(2)
        self.output_valid, self.output_ready, self.output_size = Signal(), Signal(), Signal(5)
        self.source_valid, self.source_ready, self.remaining = Signal(), Signal(), Signal(18)

        header, issue, payload, wait, discard, reply, data = range(7)
        phase = self.phase
        live = ~self.cold_reset & ~self.cancel
        local = self.op == ID
        self.comb += [
            self.idle.eq((phase == header) & self.storage_idle),
            self.request_ready.eq(live & (self.idle | (phase == discard) |
                                          ((phase == payload) & self.sink_ready))),
            self.command_valid.eq(live & (phase == issue)),
            self.sink_valid.eq(live & (phase == payload) & self.request_valid),
            self.result_ready.eq(live & (phase == wait)),
            self.reply_valid.eq(live & (phase == reply)),
            self.output_valid.eq(live & (phase == data) & (local | self.source_valid)),
            self.source_ready.eq(live & (phase == data) & ~local & self.output_ready),
        ]
        accepted = self.request_valid & self.request_ready
        success = (self.result_ok & (self.result_bytes == self.length) &
                   ((self.op == READ) | self.result_stable))
        self.sync += If(~live,
            phase.eq(header), self.op.eq(IO_ERROR), self.status.eq(1),
            self.remaining.eq(0), self.length.eq(0),
            # Never reuse a number on function reset or after overflow.
            If(self.cold_reset, self.command_id.eq(0))
        ).Elif((phase == header) & accepted,
            self.op.eq(self.action),
            self.length.eq(Mux(self.action == WRITE, self.input_len, self.output_len)),
            If((self.action <= FLUSH) & (self.command_id != 2**64 - 1),
                self.command_id.eq(self.command_id + 1), phase.eq(issue), self.status.eq(1)
            ).Else(
                self.status.eq(Mux(self.action == ID, 0, Mux(self.action == UNSUPPORTED, 2, 1))),
                phase.eq(Mux(self.request_last, reply, discard)))
        ).Elif(self.command_valid & self.command_ready,
            phase.eq(Mux(self.op == WRITE, payload, wait))
        ).Elif(accepted & self.request_last,
            phase.eq(Mux(phase == payload, wait, reply))
        ).Elif(self.result_ready & self.result_valid & (self.command_id == self.result_id),
            self.status.eq(Mux(success, 0, 1)), phase.eq(reply)
        ).Elif(self.reply_valid & self.reply_ready,
            self.remaining.eq(self.length),
            phase.eq(Mux((self.status == 0) & (local | (self.op == READ)), data, header))
        ).Elif(self.output_valid & self.output_ready,
            self.remaining.eq(self.remaining - self.output_size),
            If(self.remaining == self.output_size, phase.eq(header)))


class BlockService(LiteXModule):
    """The queue strips the status byte and delivers a complete header first."""

    def __init__(self, q, sectors, flush_negotiated):
        self.plan = plan = BlockPlan()
        self.control = ctrl = BlockControl()
        self.serial = Signal(160)
        self.sector = Signal(64)
        self.source_data = Signal(128)
        self.sink_data, self.sink_size, self.sink_last = Signal(128), Signal(5), Signal()
        self.source_size = Signal(5)
        serial = Signal(160)
        self.comb += [
            plan.kind.eq(q.request_data[:32]), plan.sector.eq(q.request_data[64:]),
            plan.input_len.eq(q.input_bytes - 16), plan.output_len.eq(q.capacity),
            plan.sectors.eq(sectors), plan.flush_negotiated.eq(flush_negotiated),
            ctrl.action.eq(plan.action), ctrl.input_len.eq(plan.input_len),
            ctrl.output_len.eq(plan.output_len), ctrl.cold_reset.eq(q.cold_reset),
            ctrl.cancel.eq(q.service_flush), q.service_idle.eq(ctrl.idle),
            ctrl.request_valid.eq(q.request_valid), ctrl.request_last.eq(q.request_last),
            q.request_ready.eq(ctrl.request_ready),
            self.sink_data.eq(q.request_data), self.sink_size.eq(q.request_size),
            self.sink_last.eq(q.request_last),
            q.reply_valid.eq(ctrl.reply_valid), ctrl.reply_ready.eq(q.reply_ready),
            q.reply_status.eq(ctrl.status),
            q.reply_length.eq(Mux(ctrl.status == 0, q.capacity, 0)),
            q.output_valid.eq(ctrl.output_valid), ctrl.output_ready.eq(q.output_ready),
            ctrl.output_size.eq(q.output_size), self.source_size.eq(q.output_size),
            q.output_data.eq(Mux(ctrl.op == ID, serial[:128], self.source_data)),
        ]
        self.sync += If(ctrl.idle & ctrl.request_ready & ctrl.request_valid,
            self.sector.eq(plan.sector), serial.eq(self.serial)
        ).Elif(ctrl.output_valid & ctrl.output_ready & (ctrl.op == ID),
            serial.eq(serial >> Cat(C(0, 3), q.output_size)))
