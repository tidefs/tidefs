# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Direct split rings. Guest addresses never cross the service interface."""

from litex.gen import LiteXModule
from migen import C, Cat, If, Memory, Mux, Signal


def end_of(address, size):
    # Keep the carry even when Verilog sizes the RHS from a 64-bit comparison.
    return Cat(address, C(0, 1)) + size


class QueueDma(LiteXModule):
    """One irrevocable offer followed by one ordered endpoint retirement."""

    def __init__(self):
        self.cold_reset, self.stop = Signal(), Signal()
        self.base, self.limit = Signal(64), Signal(64)
        self.request, self.write = Signal(), Signal()
        self.address, self.size, self.data = Signal(64), Signal(5), Signal(128)
        self.accepted, self.retired, self.failed = Signal(), Signal(), Signal()
        self.idle, self.waiting = Signal(), Signal()
        self.dma_valid, self.dma_ready, self.dma_write = Signal(), Signal(), Signal()
        self.dma_address, self.dma_size, self.dma_data = Signal(64), Signal(5), Signal(128)
        self.ack_valid, self.ack_failed = Signal(), Signal()
        active = ~self.stop & ~self.cold_reset
        valid = ((self.size > 0) & (self.size <= 16) & (self.address >= self.base) &
                 (end_of(self.address, self.size) <= self.limit))
        submit = active & self.idle & self.request
        self.comb += [
            self.idle.eq(~self.dma_valid & ~self.waiting),
            self.accepted.eq(submit & valid & ~self.ack_valid),
            self.retired.eq(active & self.waiting & self.ack_valid & ~self.ack_failed),
            self.failed.eq((submit & ~valid) |
                           (active & self.ack_valid & (~self.waiting | self.ack_failed))),
        ]
        # A local stop can discard the result but can't retract a held offer
        # or discharge the eventual write into the old mapping.
        self.sync += If(self.cold_reset,
            self.dma_valid.eq(0), self.waiting.eq(0)
        ).Elif(self.accepted,
            self.dma_valid.eq(1), self.dma_write.eq(self.write),
            self.dma_address.eq(self.address), self.dma_size.eq(self.size),
            self.dma_data.eq(self.data)
        ).Elif(self.dma_valid & self.dma_ready,
            self.dma_valid.eq(0), self.waiting.eq(1)
        ).Elif(self.ack_valid, self.waiting.eq(0))


class QueueCommit(LiteXModule):
    """Retire reply bytes, optional block status, element, then index."""

    def __init__(self):
        self.clear, self.start, self.block = Signal(), Signal(), Signal()
        self.length, self.capacity, self.written = Signal(18), Signal(18), Signal(32)
        self.amount, self.advance = Signal(5), Signal()
        self.remaining, self.needs_status = Signal(18), Signal()
        self.idle, self.payload, self.status = Signal(), Signal(), Signal()
        self.element, self.release_index, self.published = Signal(), Signal(), Signal()
        idle, payload, status, element, release = range(5)
        phase = Signal(3)
        self.comb += [
            self.idle.eq(phase == idle), self.payload.eq(phase == payload),
            self.status.eq(phase == status), self.element.eq(phase == element),
            self.release_index.eq(phase == release),
            self.published.eq(self.release_index & self.advance & ~self.clear),
        ]
        amount_ok = (self.amount != 0) & (self.amount <= 16) & (self.amount <= self.remaining)
        self.sync += If(self.clear,
            phase.eq(idle), self.remaining.eq(0), self.needs_status.eq(0), self.written.eq(0)
        ).Elif(self.idle & self.start,
            self.remaining.eq(self.length), self.needs_status.eq(self.block),
            # Used length certifies an initialized prefix. A trailing status
            # store after an untouched read buffer cannot extend it.
            self.written.eq(self.length + (self.block & (self.length == self.capacity))),
            phase.eq(Mux(self.length != 0, payload, Mux(self.block, status, element)))
        ).Elif(self.advance,
            If(self.payload & amount_ok,
                self.remaining.eq(self.remaining - self.amount),
                If(self.remaining == self.amount, phase.eq(Mux(self.needs_status, status, element)))
            ).Elif(self.status, phase.eq(element))
            .Elif(self.element, phase.eq(release))
            .Elif(self.release_index, phase.eq(idle)),
        )


def overlaps(a, a_end, b, b_end):
    return (a < b_end) & (b < a_end)


class BlockSpan(LiteXModule):
    """Use the same per-segment limits as the block configuration BAR."""

    SIZE_MAX = 4096
    SEG_MAX = 32

    def __init__(self):
        self.size, self.count, self.segments = Signal(32), Signal(7), Signal(6)
        self.input_bytes, self.capacity = Signal(18), Signal(18)
        self.single_block = Signal()
        self.writable, self.more, self.allowed, self.payload = (Signal() for _ in range(4))
        # Only the data portion counts against SIZE_MAX and SEG_MAX.
        size = self.size[:13]
        header = Mux(self.input_bytes < 16, 16 - self.input_bytes[:4], 0)
        framing = Mux(self.writable, self.more == 0, header)
        incoming = Cat(self.input_bytes, C(0, 1)) + Mux(self.writable, 0, size)
        outgoing = Cat(self.capacity, C(0, 1)) + Mux(self.writable, size, 0)
        status = self.writable & ~self.more
        direction = Mux(self.writable, (incoming >= 16) & ((incoming == 16) | (outgoing == status)),
                        self.more & (self.capacity == 0))
        segments = Mux(self.single_block, 1, self.SEG_MAX)
        limit = Mux(self.single_block, self.SIZE_MAX, self.SIZE_MAX * self.SEG_MAX)
        self.comb += [
            self.payload.eq(size > framing),
            self.allowed.eq((self.count < 64) & (self.size[13:] == 0) & (size != 0) & direction &
                            (size <= self.SIZE_MAX + framing) &
                            (Cat(self.segments, C(0, 1)) + self.payload <= segments) &
                            (incoming <= limit + 16) & (outgoing <= limit + status)),
        ]


class QueueBeat(LiteXModule):
    """Gather just the block header. All other transfers use low DMA lanes directly."""

    def __init__(self):
        self.filled, self.available = Signal(5), Signal(18)
        self.saved, self.incoming, self.merged = Signal(128), Signal(128), Signal(128)
        self.take, self.report, self.partial = Signal(5), Signal(5), Signal()
        # A count of 16 disables gathering for the rest of the chain.
        prior = self.filled[:4]
        room = 16 - prior
        shifted = Signal(128)
        self.comb += [
            self.take.eq(Mux(self.available < room, self.available, room)),
            self.partial.eq((self.filled != 16) & (self.available < room)),
            self.report.eq(Mux(self.filled == 16, self.take, 16)),
            shifted.eq(self.incoming << Cat(C(0, 3), prior)),
        ]
        for i in range(16):
            lane = slice(8*i, 8*i+8)
            self.comb += self.merged[lane].eq(Mux(prior > i, self.saved[lane], shifted[lane]))


class FileSpan(LiteXModule):
    """The FUSE headers can straddle spans. Validate the two byte streams."""

    MAX_FRAME = 128 * 1024 + 4096

    def __init__(self):
        self.size, self.count = Signal(32), Signal(7)
        self.input_bytes, self.capacity, self.reply_length = Signal(18), Signal(18), Signal(18)
        self.hiprio, self.writable, self.more = Signal(), Signal(), Signal()
        self.allowed, self.fits = Signal(), Signal()
        # A 32-bit descriptor length can wrap a comparison-sized sum.
        # Reject the high bits before adding, and preserve the carry.
        size = Cat(self.size[:18], C(0, 1))
        incoming = self.input_bytes + Mux(self.writable, 0, size)
        outgoing = self.capacity + Mux(self.writable, size, 0)
        # Once the writable part has started, no more input can follow.
        direction = Mux(self.writable, ~self.hiprio & (self.input_bytes >= 40), self.capacity == 0)
        complete = (incoming >= 40) & Mux(self.hiprio, outgoing == 0, outgoing >= 16)
        self.comb += [
            self.allowed.eq((self.count < 64) & (self.size[18:] == 0) & (size != 0) & direction &
                            (incoming <= self.MAX_FRAME) & (outgoing <= self.MAX_FRAME) &
                            (self.more | complete)),
            self.fits.eq(Mux(self.hiprio, self.reply_length == 0,
                             (self.reply_length >= 16) & (self.reply_length <= self.capacity))),
        ]


def table_ranges(desc, avail, used, slots):
    return [(desc, end_of(desc, slots << 4)),
            (avail, end_of(avail, (slots << 1) + 6)),
            (used, end_of(used, (slots << 3) + 6))]


class QueueInterrupt(LiteXModule):
    """Remember a completion until the post-release flags read retires."""

    def __init__(self):
        self.clear, self.published, self.polled, self.suppress = (Signal() for _ in range(4))
        self.due, self.interrupt = Signal(), Signal()
        self.comb += self.interrupt.eq(self.due & self.polled & ~self.suppress & ~self.clear)
        self.sync += If(self.clear | self.polled,
            self.due.eq(0)
        ).Elif(self.published,
            self.due.eq(1))


class SplitQueue(LiteXModule):
    """One direct split ring, fixed mapping, one service request at a time."""

    def __init__(self, protected=()):
        self.dma = dma = QueueDma()
        self.commit = commit = QueueCommit()
        self.cold_reset, self.stop, self.stopped = dma.cold_reset, Signal(), Signal()
        self.bind_valid, self.block, self.hiprio, self.single_block = (Signal() for _ in range(4))
        self.base, self.limit = Signal(64), Signal(64)
        self.desc, self.avail, self.used = Signal(64), Signal(64), Signal(64)
        self.slots, self.start_cursor = Signal(8), Signal(16)
        self.poll, self.ready, self.empty, self.fault = Signal(), Signal(), Signal(), Signal()
        self.interrupt = Signal()
        self.published, self.cursor, self.head = commit.published, Signal(16), Signal(16)
        self.dma_valid, self.dma_ready, self.dma_write = dma.dma_valid, dma.dma_ready, dma.dma_write
        self.dma_address, self.dma_size, self.dma_data = dma.dma_address, dma.dma_size, dma.dma_data
        self.ack_valid, self.ack_failed, self.ack_data = dma.ack_valid, dma.ack_failed, Signal(128)
        self.service_flush, self.service_idle = Signal(), Signal()
        self.request_valid, self.request_ready, self.request_last = Signal(), Signal(), Signal()
        self.request_data, self.request_size = Signal(128), Signal(5)
        self.input_bytes, self.capacity = Signal(18), Signal(18)
        self.reply_valid, self.reply_ready = Signal(), Signal()
        self.reply_length, self.reply_status = Signal(18), Signal(8)
        self.output_valid, self.output_ready = Signal(), Signal()
        self.output_data, self.output_size = Signal(128), Signal(5)

        (off, resume, ready, index, head, fetch, check, compare, read, deliver,
         reply, publish) = range(12)
        state = Signal(4)
        stopping = Signal()
        stop = self.stop | stopping
        cancel = stop | self.fault | self.cold_reset
        active = ~cancel & ~dma.failed
        # No client reset can reuse DMA addresses or release a service lease.
        self.comb += [
            dma.stop.eq(cancel), commit.clear.eq(cancel | dma.failed),
            # A rejected address already blocks the handshake via active.
            # Flush it on the registered fault, not combinationally through
            # the service's own output_valid. Failed returns cancel at once.
            self.service_flush.eq(cancel | (self.ack_valid & (~dma.waiting | self.ack_failed))),
            self.stopped.eq((state == off) & ~stopping & ~self.fault & dma.idle),
            self.ready.eq((state == ready) & active),
        ]
        desc, avail, used = Signal(64), Signal(64), Signal(64)
        block, hiprio, slots = Signal(), Signal(), Signal(8)
        slot = self.cursor[:7] & (slots - 1)[:7]
        ranges = table_ranges(desc, avail, used, slots)
        layout = ((slots != 0) & (slots <= 128) & ((slots & (slots - 1)) == 0) &
                  (desc[:4] == 0) & (avail[:1] == 0) & (used[:2] == 0))
        for i, (start, end) in enumerate(ranges):
            layout = layout & (start >= dma.base) & (end <= dma.limit)
            for previous, stop_at in (*ranges[:i], *protected):
                layout = layout & ~overlaps(start, end, previous, stop_at)

        # Walk once. Every subsequent address comes from private memory.
        current, seen = Signal(16), Signal(128)
        count, readable, scan, part = Signal(7), Signal(7), Signal(6), Signal(6)
        raw = Signal(128)
        address, size, flags, link = raw[:64], raw[64:96], raw[96:112], raw[112:]
        more, writable = flags[0], flags[1]
        status = block & ~more
        status_at = Signal(64)
        bit = C(1, 128) << current[:7]
        valid_index = (current < slots) & ((seen & bit) == 0)
        within = (address >= dma.base) & (end_of(address, size) <= dma.limit)
        for start, end in (*ranges, *protected):
            within = within & ~overlaps(address, end_of(address, size), start, end)
        # Preserve the full descriptor extent for overlap checks, including
        # the status byte. Reserve that byte only in the output budget.
        self.span_check = span_check = BlockSpan()
        self.file_span = file_span = FileSpan()
        for check_span in (span_check, file_span):
            self.comb += [
                check_span.size.eq(size), check_span.count.eq(count),
                check_span.writable.eq(writable), check_span.more.eq(more),
                check_span.input_bytes.eq(self.input_bytes), check_span.capacity.eq(self.capacity),
            ]
        self.comb += [span_check.single_block.eq(self.single_block),
                      file_span.hiprio.eq(hiprio), file_span.reply_length.eq(self.reply_length)]
        descriptor_ok = (flags <= 3) & within & Mux(block, span_check.allowed, file_span.allowed)
        spans = Memory(82, 64, name='spans')
        wp = spans.get_port(write_capable=True)
        rp = spans.get_port(async_read=True)
        self.specials += spans, wp, rp
        span, length = rp.dat_r[:64], rp.dat_r[64:]
        clash = overlaps(address, end_of(address, size), span, end_of(span, length))
        self.comb += [
            wp.adr.eq(count[:6]), wp.dat_w.eq(Cat(address, size[:18])),
            wp.we.eq(active & (state == compare) & (scan == count)),
            rp.adr.eq(Mux(state == compare, scan, part)),
        ]

        offset = Signal(18)
        available = length - offset
        self.beat = beat = QueueBeat()
        take = beat.take
        self.comb += [beat.available.eq(available), beat.saved.eq(self.request_data),
                      beat.incoming.eq(self.ack_data)]
        amount = Signal(5)
        next_index = self.cursor + 1
        # Reuse the post-publication poll to sample suppression *after*
        # the release store. The driver may reenable notifications mid-chain.
        pending = (self.ack_data[16:32] - self.cursor)[:16]
        self.interrupt_control = irq = QueueInterrupt()
        polled = (state == index) & dma.retired
        self.comb += [
            irq.clear.eq(cancel), irq.published.eq(commit.published),
            irq.polled.eq(polled), irq.suppress.eq(self.ack_data[0]),
            self.interrupt.eq(irq.interrupt),
        ]
        code = Signal(8)
        reply_ok = Mux(block,
            Mux(self.reply_status == 0, self.reply_length == self.capacity,
                (self.reply_status <= 2) & (self.reply_length == 0)),
            file_span.fits & (self.reply_status == 0))
        self.comb += [
            amount.eq(Mux(commit.remaining < take, commit.remaining, take)),
            self.request_valid.eq(active & (state == deliver)),
            self.request_last.eq((Cat(part, C(0, 1)) + 1 == readable) & (available == take)),
            self.request_size.eq(beat.report),
            self.reply_ready.eq(active & (state == reply)),
            commit.start.eq(self.reply_valid & self.reply_ready & reply_ok),
            commit.block.eq(block), commit.length.eq(self.reply_length), commit.capacity.eq(self.capacity),
            commit.amount.eq(amount), commit.advance.eq(dma.retired & (state == publish)),
            self.output_size.eq(amount),
            self.output_ready.eq(active & (state == publish) & commit.payload & dma.idle),
        ]

        def transfer(addr, n, data=None):
            return [dma.request.eq(1), dma.address.eq(addr), dma.size.eq(n),
                    dma.write.eq(int(data is not None)), dma.data.eq(0 if data is None else data)]

        self.comb += [
            If((state == resume) & layout, *transfer(used + 2, 2))
            .Elif(state == index, *transfer(avail, 4))
            .Elif(state == head, *transfer(avail + 4 + (slot << 1), 2))
            .Elif((state == fetch) & valid_index, *transfer(desc + (current << 4), 16))
            .Elif(state == read, *transfer(span + offset, take))
            .Elif(state == publish,
                If(commit.payload & self.output_valid, *transfer(span + offset, amount, self.output_data))
                .Elif(commit.status, *transfer(status_at, 1, code))
                .Elif(commit.element, *transfer(used + 4 + (slot << 3), 8,
                                               Cat(self.head, C(0, 16), commit.written)))
                .Elif(commit.release_index, *transfer(used + 2, 2, next_index[:16]))),
        ]

        def move(n):
            return If(available == n, part.eq(part + 1), offset.eq(0)).Else(offset.eq(offset + n))

        refuse = self.fault.eq(1)
        self.sync += [
            self.empty.eq(0),
            If(self.cold_reset,
                state.eq(off), self.fault.eq(0), stopping.eq(0)
            ).Elif(stop,
                If(dma.idle & self.service_idle,
                    state.eq(off), self.fault.eq(0), stopping.eq(0)
                ).Else(stopping.eq(1))
            ).Elif(self.fault | dma.failed, refuse)
            .Elif((state == off) & self.bind_valid,
                dma.base.eq(self.base), dma.limit.eq(self.limit), block.eq(self.block),
                hiprio.eq(self.hiprio), desc.eq(self.desc), avail.eq(self.avail), used.eq(self.used),
                self.cursor.eq(self.start_cursor), slots.eq(self.slots), state.eq(resume)
            ).Elif(state == resume,
                If(~layout, refuse).Elif(dma.retired,
                    If(self.ack_data[:16] == self.cursor, state.eq(ready)).Else(refuse))
            ).Elif((state == ready) & self.poll, state.eq(index))
            .Elif((state == index) & dma.retired,
                If(pending == 0, self.empty.eq(1), state.eq(ready))
                .Elif(pending > slots, refuse).Else(state.eq(head))
            ).Elif((state == head) & dma.retired,
                self.head.eq(self.ack_data[:16]), current.eq(self.ack_data[:16]),
                seen.eq(0), count.eq(0), readable.eq(0), self.input_bytes.eq(0),
                span_check.segments.eq(0), beat.filled.eq(Mux(block, 0, 16)),
                self.capacity.eq(0), state.eq(fetch)
            ).Elif(state == fetch,
                If(~valid_index, refuse).Elif(dma.retired,
                    raw.eq(self.ack_data), seen.eq(seen | bit), state.eq(check))
            ).Elif(state == check,
                If(~descriptor_ok, refuse).Else(scan.eq(0), state.eq(compare))
            ).Elif(state == compare,
                If(scan != count, If(clash, refuse).Else(scan.eq(scan + 1)))
                .Else(
                    count.eq(count + 1),
                    If(block & span_check.payload, span_check.segments.eq(span_check.segments + 1)),
                    If(status, status_at.eq(address + size - 1)),
                    If(writable, self.capacity.eq(self.capacity + size - status))
                    .Else(self.input_bytes.eq(self.input_bytes + size), readable.eq(readable + 1)),
                    If(more, current.eq(link), state.eq(fetch))
                    .Else(part.eq(0), offset.eq(0), state.eq(read)))
            ).Elif((state == read) & dma.retired,
                self.request_data.eq(beat.merged),
                If(beat.partial, move(take), beat.filled.eq(beat.filled + take)).Else(state.eq(deliver))
            ).Elif((state == deliver) & self.request_ready,
                beat.filled.eq(16), move(take), If(self.request_last, state.eq(reply)).Else(state.eq(read))
            ).Elif((state == reply) & self.reply_valid,
                If(~reply_ok, refuse).Else(
                    code.eq(self.reply_status), state.eq(publish))
            ).Elif((state == publish) & dma.retired,
                If(commit.payload, move(amount)),
                If(commit.published, self.cursor.eq(next_index), state.eq(ready))),
        ]
