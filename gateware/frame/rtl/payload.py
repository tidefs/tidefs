# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Volatile staging for guest I/O, not canonical frame or receipt verification."""

from litedram.common import LiteDRAMNativePort
from litex.gen import LiteXModule
from migen import C, Cat, If, Memory, Mux, Signal
from migen.fhdl.specials import READ_FIRST

from frame import FrameHash


class PayloadControl(LiteXModule):
    """Store the input, capture a full return burst, then check every page."""

    def __init__(self):
        self.cold_reset, self.cancel, self.idle, self.dropped = (Signal() for _ in range(4))
        self.file_frame = Signal()
        self.start, self.words, self.count = Signal(), Signal(13), Signal(13)
        self.packed_valid, self.consume = Signal(), Signal()
        self.cmd_valid, self.cmd_ready, self.cmd_we = Signal(), Signal(), Signal()
        self.wdata_valid, self.wdata_ready, self.rdata_valid = Signal(), Signal(), Signal()
        self.capture, self.issued, self.served = Signal(), Signal(13), Signal(13)
        self.hash_start, self.hash_idle, self.hash_valid, self.hash_ready = (Signal() for _ in range(4))
        self.hash_done, self.hash_take, self.digest_match = Signal(), Signal(), Signal()
        self.padding, self.checking, self.cursor = Signal(), Signal(), Signal(13)
        self.checked_ok, self.failed, self.release_bank = Signal(), Signal(), Signal()
        idle, start, word, offer, store, digest, load, good, bad = range(9)
        self.phase = phase = Signal(4)
        stop = self.cancel | self.dropped
        live = ~self.cold_reset & ~stop
        full = self.served == self.count
        self.comb += [
            self.idle.eq(phase == idle), self.padding.eq(self.cursor >= self.count),
            self.hash_start.eq(live & (phase == start) & self.hash_idle),
            self.hash_valid.eq(live & (phase == word) &
                               (self.checking | self.padding | self.packed_valid)),
            self.hash_take.eq(live & (phase == digest) & self.hash_done),
            # Never retract an offered command. A cancelled read burst drains
            # into its reserved bank even if the client stopped accepting data.
            self.cmd_valid.eq(~self.cold_reset & ((phase == offer) |
                              ((phase == load) & (self.issued < self.count)))),
            self.cmd_we.eq((phase == offer) | (phase == store)),
            self.wdata_valid.eq(~self.cold_reset & (phase == store)),
            self.consume.eq(self.wdata_valid & self.wdata_ready),
            self.capture.eq(~self.cold_reset & (phase == load) &
                            (self.served < self.issued) & self.rdata_valid),
            self.checked_ok.eq(live & (phase == good)), self.failed.eq(live & (phase == bad)),
        ]
        accepted = self.cmd_valid & self.cmd_ready
        busy = (phase == offer) | ((phase == store) & ~self.consume) | ((phase == load) & ~full)
        release = (stop & ~busy) | (self.release_bank & (self.checked_ok | self.failed))
        advance = self.consume | (self.hash_valid & self.hash_ready & (self.padding | self.checking))
        self.sync += If(self.cold_reset | release,
            phase.eq(idle), self.checking.eq(0), self.dropped.eq(0), self.count.eq(0),
            self.cursor.eq(0), self.issued.eq(0), self.served.eq(0)
        ).Else(
            If(self.cancel, self.dropped.eq(1)),
            If(accepted, self.issued.eq(self.issued + 1)),
            If(self.capture | self.consume, self.served.eq(self.served + 1)),
            If(self.idle & self.start & (self.words != 0) & (self.words <= Mux(self.file_frame, 4224, 4096)),
                phase.eq(start), self.count.eq(self.words)
            ).Elif(self.hash_start, phase.eq(word))
            .Elif(advance,
                self.cursor.eq(self.cursor + 1),
                phase.eq(Mux(self.cursor[:7] == 127, digest, word))
            ).Elif(self.hash_valid & self.hash_ready, phase.eq(offer))
            .Elif((phase == offer) & accepted, phase.eq(store))
            .Elif(self.hash_take,
                If(self.checking & ~self.digest_match, phase.eq(bad))
                .Elif(~self.padding, phase.eq(start))
                .Elif(self.checking, phase.eq(good))
                .Else(phase.eq(load), self.cursor.eq(0), self.issued.eq(0), self.served.eq(0))
            ).Elif((phase == load) & full, self.checking.eq(1), phase.eq(start)))


class PayloadStore(LiteXModule):
    """A 32-page block payload or a 33-page framed filesystem packet."""

    def __init__(self, file_frame=False):
        self.control = ctrl = PayloadControl()
        self.comb += ctrl.file_frame.eq(int(file_frame))
        address_bits = 13 if file_frame else 12
        self.hash = engine = FrameHash()
        self.dram = dram = LiteDRAMNativePort('both', address_width=24, data_width=256)
        self.cold_reset, self.cancel, self.idle = ctrl.cold_reset, ctrl.cancel, ctrl.idle
        self.start, self.words, self.extent = ctrl.start, ctrl.words, Signal(24 - address_bits)
        self.verified, self.damaged, self.release_bank = ctrl.checked_ok, ctrl.failed, ctrl.release_bank
        self.sink_valid, self.sink_ready, self.sink_size = Signal(), Signal(), Signal(5)
        self.source_valid, self.source_ready, self.source_size = Signal(), Signal(), Signal(5)
        self.sink_data, self.source_data = Signal(128), Signal(128)
        self.cmd_valid, self.cmd_ready = dram.cmd.valid, dram.cmd.ready
        self.cmd_we, self.cmd_addr = dram.cmd.we, dram.cmd.addr
        self.wdata_valid, self.wdata_ready = dram.wdata.valid, dram.wdata.ready
        self.wdata_data, self.wdata_we = dram.wdata.data, dram.wdata.we
        self.rdata_valid, self.rdata_ready = dram.rdata.valid, dram.rdata.ready
        self.rdata_data = dram.rdata.data

        # A beat can cross a DDR word. Keep the extra bytes above it, and
        # don't accept another beat until the pending word leaves the port.
        extent, packed, fill = Signal(len(self.extent)), Signal(384), Signal(6)
        incoming = Cat(*(Mux(self.sink_size > i, self.sink_data[8*i:8*i+8], 0) for i in range(16)))
        self.comb += [
            ctrl.packed_valid.eq(fill >= 32),
            self.sink_ready.eq(~self.cancel & ~self.cold_reset & ~ctrl.idle & ~ctrl.dropped &
                               ~ctrl.checking & ~ctrl.padding & ~ctrl.packed_valid),
            dram.cmd.valid.eq(ctrl.cmd_valid), ctrl.cmd_ready.eq(dram.cmd.ready),
            dram.cmd.we.eq(ctrl.cmd_we), dram.cmd.addr.eq(Cat(ctrl.issued[:address_bits], extent)),
            dram.wdata.valid.eq(ctrl.wdata_valid), ctrl.wdata_ready.eq(dram.wdata.ready),
            dram.wdata.we.eq(Mux(ctrl.wdata_valid, 0xffffffff, 0)),
            dram.wdata.data.eq(packed[:256]), dram.rdata.ready.eq(1),
            ctrl.rdata_valid.eq(dram.rdata.valid),
        ]
        self.sync += If(ctrl.idle,
            packed.eq(0), fill.eq(0), extent.eq(self.extent)
        ).Elif(ctrl.consume,
            packed.eq(packed[256:]), fill.eq(fill - 32)
        ).Elif(self.sink_valid & self.sink_ready,
            packed.eq(packed | (incoming << Cat(C(0, 3), fill[:5]))), fill.eq(fill + self.sink_size))

        # The input and readback use the same hasher, with zero padding only
        # at its input. The final partial page never touches adjacent DDR.
        digests = Memory(256, 33 if file_frame else 32, name='digests')
        tag = digests.get_port(write_capable=True, async_read=True)
        self.specials += digests, tag

        # All ports have one read cycle. Decode page 33 explicitly rather
        # than inferring a second 4096-word bank for 128 more words.
        address = Signal(13)

        def returns(name, depth, enable):
            bank = Memory(256, depth, name=name)
            wp = bank.get_port(write_capable=True)
            rp = bank.get_port(mode=READ_FIRST)
            self.specials += bank, wp, rp
            self.comb += [wp.we.eq(ctrl.capture & enable), wp.adr.eq(ctrl.served[:len(wp.adr)]),
                          wp.dat_w.eq(dram.rdata.data), rp.adr.eq(address[:len(rp.adr)])]
            return rp.dat_r

        captured = returns('returns', 4096, ~ctrl.served[12] if file_frame else 1)
        if file_frame:
            extra = returns('last_page', 128, ctrl.served[12])
            last_page = Signal()
            self.sync += last_page.eq(address[12])
            captured = Mux(last_page, extra, captured)
        word = Mux(ctrl.checking, captured, packed[:256])
        advance = ctrl.hash_valid & ctrl.hash_ready
        self.comb += [
            engine.command.eq(Cat(Mux(ctrl.padding, C(0, 256), word), ctrl.hash_take,
                                  ctrl.hash_valid, ctrl.hash_start, self.cold_reset | self.cancel)),
            ctrl.hash_idle.eq(engine.offer[258]), ctrl.hash_ready.eq(engine.offer[257]),
            ctrl.hash_done.eq(engine.offer[256]),
            tag.adr.eq(ctrl.cursor[7:] - 1), tag.dat_w.eq(engine.offer[:256]),
            tag.we.eq(ctrl.hash_take & ~ctrl.checking),
            ctrl.digest_match.eq(engine.offer[:256] == tag.dat_r),
        ]

        # Read ahead one word. A short descriptor can leave up to 15 bytes
        # in front of the next word. The consumer chooses each beat's size.
        index, available, window = Signal(13), Signal(6), Signal(384)
        refill = self.verified & (available < 16) & (index < ctrl.count)
        self.comb += [
            address.eq(Mux(self.verified, index + refill,
                           Mux(ctrl.hash_take, 0, ctrl.cursor + advance))),
            self.source_valid.eq(self.verified & ~refill & (available != 0)),
            self.source_data.eq(window[:128]),
        ]
        self.sync += If(~self.verified,
            index.eq(0), available.eq(0), window.eq(0)
        ).Elif(refill,
            window.eq(window | (captured << Cat(C(0, 3), available[:4]))),
            index.eq(index + 1), available.eq(available + 32)
        ).Elif(self.source_valid & self.source_ready,
            window.eq(window >> Cat(C(0, 3), self.source_size)),
            available.eq(available - self.source_size))
