# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One read-only or stable-on-write volume behind the virtio-blk ring."""

from litex.gen import LiteXModule
from migen import C, Cat, If, Mux, Signal

from payload import PayloadStore


READ, WRITE, FLUSH, ID, IO_ERROR, UNSUPPORTED, DISCARD, WRITE_ZEROES = range(8)
RANGE_MAX_SECTORS = 256
DISCARD_ALIGN = 8


class BlockPlan(LiteXModule):
    """The stable guest-volume policy, with lengths excluding header and status."""

    def __init__(self):
        self.kind, self.sector, self.sectors = Signal(32), Signal(64), Signal(64)
        self.input_len, self.output_len = Signal(18), Signal(18)
        self.read_only, self.flush_negotiated, self.discard_negotiated = (Signal() for _ in range(3))
        self.zeroes_negotiated, self.single_block = Signal(), Signal()
        self.action = Signal(3)
        write = self.kind == 1
        size = Mux(write, self.input_len, self.output_len)
        # Sector arithmetic avoids a 73-bit byte offset. Keep the final carry.
        end = Cat(self.sector, C(0, 1)) + size[9:]
        whole = (size > 0) & (size <= 131072) & (size[:9] == 0)
        fits = Mux(self.single_block, (size == 4096) & (self.sector[:3] == 0), whole) & (end <= self.sectors)
        empty = (self.sector == 0) & (self.input_len == 0)
        self.comb += If(self.kind == 0,
            self.action.eq(Mux(fits & (self.input_len == 0), READ, IO_ERROR))
        ).Elif(write,
            self.action.eq(Mux(~self.read_only & fits & (self.output_len == 0), WRITE, IO_ERROR))
        ).Elif((self.kind == 4) & self.flush_negotiated,
            self.action.eq(Mux(empty & (self.output_len == 0), FLUSH, IO_ERROR))
        ).Elif(self.kind == 8,
            self.action.eq(Mux(empty & (self.output_len == 20), ID, IO_ERROR))
        ).Elif(~self.single_block & (((self.kind == 11) & self.discard_negotiated) |
                                     ((self.kind == 13) & self.zeroes_negotiated)),
            self.action.eq(Mux(~self.read_only & (self.sector == 0) &
                               (self.input_len == 16) & (self.output_len == 0),
                               Mux(self.kind == 11, DISCARD, WRITE_ZEROES), IO_ERROR))
        ).Else(self.action.eq(UNSUPPORTED))


class BlockControl(LiteXModule):
    """One command and one terminal result, plus a pinned stream on read."""

    def __init__(self):
        self.cold_reset, self.cancel, self.idle, self.storage_idle = (Signal() for _ in range(4))
        self.action, self.op, self.phase = Signal(3), Signal(3), Signal(3)
        self.input_len, self.output_len, self.length = Signal(18), Signal(18), Signal(18)
        self.request_valid, self.request_ready, self.request_last = Signal(), Signal(), Signal()
        self.range_taken, self.range_valid, self.range_aligned = (Signal() for _ in range(3))
        self.range_flags = Signal(32)
        self.range_length = Signal(18)
        self.command_valid, self.command_ready, self.command_id = Signal(), Signal(), Signal(64)
        self.sink_valid, self.sink_ready = Signal(), Signal()
        self.result_valid, self.result_ready, self.result_id = Signal(), Signal(), Signal(64)
        self.result_ok, self.result_stable, self.result_bytes = Signal(), Signal(), Signal(18)
        self.reply_valid, self.reply_ready, self.status = Signal(), Signal(), Signal(2)
        self.output_valid, self.output_ready, self.output_size = Signal(), Signal(), Signal(5)
        self.source_valid, self.source_ready, self.remaining = Signal(), Signal(), Signal(18)

        header, issue, payload, wait, discard, reply, data, read_range = range(8)
        phase = self.phase
        live = ~self.cold_reset & ~self.cancel
        local = self.op == ID
        self.comb += [
            self.idle.eq((phase == header) & self.storage_idle),
            self.request_ready.eq(live & (self.idle | (phase == discard) | (phase == read_range) |
                                          ((phase == payload) & self.sink_ready))),
            self.range_taken.eq(live & (phase == read_range) & self.request_valid),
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
        flags_ok = Mux(self.op == DISCARD, self.range_flags == 0, self.range_flags[1:] == 0)
        self.sync += If(~live,
            phase.eq(header), self.op.eq(IO_ERROR), self.status.eq(1),
            self.remaining.eq(0), self.length.eq(0),
            # Never reuse a number on function reset or after overflow.
            If(self.cold_reset, self.command_id.eq(0))
        ).Elif((phase == header) & accepted,
            self.op.eq(self.action),
            self.length.eq(Mux(self.action == WRITE, self.input_len, self.output_len)),
            If((self.action >= DISCARD) & ~self.request_last & (self.command_id != 2**64 - 1),
                phase.eq(read_range), self.status.eq(1)
            ).Elif((self.action <= FLUSH) & (self.command_id != 2**64 - 1),
                self.command_id.eq(self.command_id + 1), phase.eq(issue), self.status.eq(1)
            ).Else(
                self.status.eq(Mux(self.action == ID, 0, Mux(self.action == UNSUPPORTED, 2, 1))),
                phase.eq(Mux(self.request_last, reply, discard)))
        ).Elif(self.range_taken & self.request_last,
            If(self.range_valid & flags_ok & ((self.op != DISCARD) | self.range_aligned),
                # Only a complete aligned range can reuse the discard opcode.
                If(self.range_flags[0] & self.range_aligned, self.op.eq(DISCARD)),
                self.length.eq(self.range_length), self.command_id.eq(self.command_id + 1), phase.eq(issue)
            ).Else(self.status.eq(Mux(flags_ok, 1, 2)), phase.eq(reply))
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


class BlockRange(LiteXModule):
    """Gather the one 16-byte range even across readable descriptors."""

    def __init__(self):
        self.clear, self.accept = Signal(), Signal()
        self.data, self.size, self.capacity = Signal(128), Signal(5), Signal(64)
        self.sector, self.length = Signal(64), Signal(18)
        self.valid, self.aligned, self.flags = Signal(), Signal(), Signal(32)
        data, offset, merged, shifted = Signal(128), Signal(5), Signal(128), Signal(128)
        total = offset + self.size
        self.comb += shifted.eq(self.data << Cat(C(0, 3), offset[:4]))
        for i in range(16):
            # Only copy bytes delivered in this beat; unused DMA lanes are
            # not part of the range and must not affect its flags or count.
            lane = slice(8*i, 8*i + 8)
            self.comb += merged[lane].eq(Mux((offset <= i) & (i < total), shifted[lane], data[lane]))
        count = merged[64:96]
        end = Cat(merged[:64], C(0, 1)) + count
        self.comb += [self.sector.eq(merged[:64]), self.length.eq(Cat(C(0, 9), count[:9])),
                      self.flags.eq(merged[96:]), self.aligned.eq((self.sector[:3] | count[:3]) == 0),
                      self.valid.eq((total == 16) & (count != 0) &
                                    (count <= RANGE_MAX_SECTORS) & (end <= self.capacity))]
        self.sync += If(self.clear, data.eq(0), offset.eq(0)).Elif(self.accept,
            data.eq(merged), offset.eq(total))


class BlockService(LiteXModule):
    """The queue strips the status byte and delivers a complete header first."""

    def __init__(self, q, sectors, read_only, single_block, flush_negotiated,
                 discard_negotiated, zeroes_negotiated, install):
        self.plan = plan = BlockPlan()
        self.control = ctrl = BlockControl()
        self.range = span = BlockRange()
        self.serial = Signal(160)
        self.sector = Signal(64)
        self.source_data = Signal(128)
        self.sink_data, self.sink_size, self.sink_last = Signal(128), Signal(5), Signal()
        self.source_size = Signal(5)
        serial = Signal(160)
        self.comb += [
            plan.kind.eq(q.request_data[:32]), plan.sector.eq(q.request_data[64:]),
            plan.input_len.eq(q.input_bytes - 16), plan.output_len.eq(q.capacity),
            plan.sectors.eq(sectors), plan.read_only.eq(read_only), plan.single_block.eq(single_block),
            plan.flush_negotiated.eq(flush_negotiated),
            plan.discard_negotiated.eq(discard_negotiated), plan.zeroes_negotiated.eq(zeroes_negotiated),
            ctrl.action.eq(plan.action), ctrl.input_len.eq(plan.input_len),
            ctrl.output_len.eq(plan.output_len), ctrl.cold_reset.eq(q.cold_reset | install),
            ctrl.cancel.eq(q.service_flush), q.service_idle.eq(ctrl.idle),
            ctrl.request_valid.eq(q.request_valid), ctrl.request_last.eq(q.request_last),
            span.clear.eq(ctrl.cold_reset | ctrl.cancel | ctrl.idle), span.accept.eq(ctrl.range_taken),
            span.data.eq(q.request_data), span.size.eq(q.request_size), span.capacity.eq(sectors),
            ctrl.range_valid.eq(span.valid), ctrl.range_flags.eq(span.flags), ctrl.range_length.eq(span.length),
            ctrl.range_aligned.eq(span.aligned),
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
        ).Elif(ctrl.range_taken & q.request_last,
            self.sector.eq(span.sector)
        ).Elif(ctrl.output_valid & ctrl.output_ready & (ctrl.op == ID),
            serial.eq(serial >> Cat(C(0, 3), q.output_size)))


class VolumeControl(LiteXModule):
    """Route a single reserved operation through its DDR integrity check."""

    def __init__(self):
        self.cold_reset, self.cancel, self.op, self.phase = Signal(), Signal(), Signal(3), Signal(4)
        self.request, self.word_last, self.start_ready = Signal(), Signal(), Signal()
        self.verified, self.damaged, self.source_last = Signal(), Signal(), Signal()
        self.offer_ready, self.sent, self.response, self.matched = (Signal() for _ in range(4))
        self.read_ok, self.accept_result = Signal(), Signal()
        self.idle, self.admit, self.start, self.write_input, self.read_input = (Signal() for _ in range(5))
        self.offer, self.transmit, self.receive, self.pass_result = (Signal() for _ in range(4))
        self.local_result, self.local_ok, self.deliver, self.release_bank = (Signal() for _ in range(4))
        self.premature = Signal()
        idle, write, test, issue, send, wait, read, check, data = range(9)
        phase = self.phase
        live = ~self.cold_reset & ~self.cancel
        ok = self.verified & ~self.damaged
        writing = self.op == WRITE
        admit_write = self.admit & self.request & writing
        result = self.receive & self.response & self.matched
        fetch = self.offer & self.offer_ready & (self.op == READ)
        streaming = (phase == send) | (phase == read)
        check_read = (phase == wait) & (self.op == READ) & self.read_ok
        reject = ((phase == check) | (phase == test)) & self.damaged
        self.comb += [
            self.idle.eq(phase == idle), self.admit.eq(live & self.idle & self.start_ready),
            self.start.eq(admit_write | fetch), self.write_input.eq(live & (phase == write)),
            self.read_input.eq(live & (phase == read)),
            self.offer.eq(live & (phase == issue) & Mux(writing, ok, self.start_ready)),
            self.transmit.eq(live & (phase == send) & ok),
            self.receive.eq(live & ((phase == wait) | streaming) & self.accept_result),
            self.premature.eq(result & streaming),
            self.pass_result.eq(result & ~check_read),
            self.local_ok.eq(live & (phase == check) & ok),
            self.local_result.eq(self.local_ok | (live & reject)),
            self.deliver.eq(live & (phase == data) & ok),
            self.release_bank.eq((self.transmit & self.sent) | (self.deliver & self.source_last) |
                                 (live & reject & self.accept_result)),
        ]
        self.sync += (If(~live | self.pass_result, phase.eq(idle)
        ).Elif(self.admit & self.request, phase.eq(Mux(writing, write, issue)))
        .Elif(self.write_input & self.word_last, phase.eq(test))
        .Elif((phase == test) & ok, phase.eq(issue))
        .Elif(self.offer & self.offer_ready, phase.eq(Mux(writing, send, Mux(fetch, read, wait))))
        .Elif((self.transmit & self.sent) | (self.read_input & self.word_last), phase.eq(wait))
        .Elif(result, phase.eq(check))
        .Elif(self.local_result & self.accept_result, phase.eq(Mux(self.local_ok, data, idle)))
        .Elif(self.deliver & self.source_last, phase.eq(idle)))


class StagedVolume(LiteXModule):
    """The storage attachment exchanges full 16-byte beats, not guest spans."""

    def __init__(self, service):
        ctrl = service.control
        self.route = route = VolumeControl()
        self.store = store = PayloadStore()
        self.storage_idle, self.command_ready = Signal(), Signal()
        self.sink_valid, self.sink_ready, self.sink_last = Signal(), Signal(), Signal()
        self.sink_data = Signal(128)
        self.result_valid, self.result_id, self.result_ok = Signal(), Signal(64), Signal()
        self.result_stable, self.result_bytes = Signal(), Signal(18)
        self.source_valid, self.source_ready, self.source_data = Signal(), Signal(), Signal(128)
        # A storage transfer is always sector sized, so the final beat is
        # full. Guest beats are variable sized and can cross DDR words.
        left = Signal(14)
        incoming = self.source_valid & self.source_ready
        outgoing = self.sink_valid & self.sink_ready
        self.sync += If(route.start,
            left.eq(ctrl.length[4:])
        ).Elif(incoming | outgoing, left.eq(left - 1))
        self.comb += [
            route.cold_reset.eq(ctrl.cold_reset), route.cancel.eq(ctrl.cancel),
            route.op.eq(ctrl.op), route.request.eq(ctrl.command_valid),
            ctrl.command_ready.eq(route.admit),
            ctrl.storage_idle.eq(self.storage_idle & route.idle & store.idle),
            route.offer_ready.eq(self.command_ready), route.sent.eq(outgoing & self.sink_last),
            route.response.eq(self.result_valid), route.matched.eq(self.result_id == ctrl.command_id),
            route.read_ok.eq(self.result_ok & (self.result_bytes == ctrl.length)),
            route.accept_result.eq(ctrl.result_ready),
            ctrl.result_valid.eq(route.pass_result | route.local_result),
            ctrl.result_id.eq(Mux(route.local_result, ctrl.command_id, self.result_id)),
            ctrl.result_bytes.eq(Mux(route.local_result, ctrl.length, self.result_bytes)),
            ctrl.result_ok.eq(Mux(route.local_result, route.local_ok, self.result_ok & ~route.premature)),
            ctrl.result_stable.eq(route.pass_result & self.result_stable),
            store.cold_reset.eq(ctrl.cold_reset),
            # A network failure may arrive partway through either stream.
            store.cancel.eq(ctrl.cancel | route.premature |
                            (route.pass_result & (ctrl.op == READ))),
            store.start.eq(route.start), store.words.eq(ctrl.length[5:]),
            route.start_ready.eq(store.idle), store.release_bank.eq(route.release_bank),
            route.verified.eq(store.verified), route.damaged.eq(store.damaged),
            store.sink_valid.eq((route.write_input & ctrl.sink_valid) |
                                (route.read_input & self.source_valid)),
            store.sink_data.eq(Mux(route.write_input, service.sink_data, self.source_data)),
            store.sink_size.eq(Mux(route.write_input, service.sink_size, 16)),
            ctrl.sink_ready.eq(route.write_input & store.sink_ready),
            self.source_ready.eq(route.read_input & store.sink_ready),
            route.word_last.eq((ctrl.sink_valid & ctrl.sink_ready & service.sink_last) |
                               (incoming & (left == 1))),
            self.sink_data.eq(store.source_data), self.sink_last.eq(left == 1),
            self.sink_valid.eq(route.transmit & store.source_valid),
            service.source_data.eq(store.source_data),
            ctrl.source_valid.eq(route.deliver & store.source_valid),
            store.source_ready.eq((route.transmit & self.sink_ready) |
                                  (route.deliver & ctrl.source_ready)),
            store.source_size.eq(Mux(route.transmit, 16, service.source_size)),
            route.source_last.eq(ctrl.source_valid & ctrl.source_ready &
                                 (ctrl.remaining == service.source_size)),
        ]
