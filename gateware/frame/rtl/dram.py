# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One exclusive DDR page, verified from the same bank that releases its bytes."""

from litedram.common import LiteDRAMNativePort
from litex.gen import LiteXModule
from migen import C, Cat, If, Memory, Mux, Signal
from migen.fhdl.specials import READ_FIRST

from frame import FrameVerify


class DramControl(LiteXModule):
    """Keep the page across client flush until all untagged traffic drains."""

    def __init__(self):
        self.cold_reset, self.flush = Signal(), Signal()
        self.start_valid, self.start_ready = Signal(), Signal()
        self.sink_valid, self.sink_ready, self.sink_last = Signal(), Signal(), Signal()
        self.sink_bytes = Signal(6)
        self.cmd_valid, self.cmd_ready, self.cmd_we = Signal(), Signal(), Signal()
        self.wdata_valid, self.wdata_ready, self.rdata_valid = Signal(), Signal(), Signal()
        self.put, self.returned = Signal(), Signal()
        self.hash_valid, self.hash_ready, self.hash_done = Signal(), Signal(), Signal()
        self.hash_code = Signal(3)
        self.source_valid, self.source_ready = Signal(), Signal()
        self.result_valid, self.result_ready, self.result_code = Signal(), Signal(), Signal(3)

        idle, store, load, send, report = range(5)
        self.phase = phase = Signal(3)
        self.cancelled, self.short_frame = Signal(), Signal()
        self.filled, self.issued, self.served = Signal(8), Signal(8), Signal(8)
        self.visible, self.cursor = Signal(8), Signal(8)
        writing = phase == store
        reading = phase == load
        dropping = self.flush | self.cancelled
        live = ~self.cold_reset & ~dropping
        valid_size = (self.sink_bytes == 32) & (self.sink_last == (self.filled == 127))
        accept = self.sink_valid & self.sink_ready
        owed = self.served < self.issued
        self.comb += [
            self.start_ready.eq(live & (phase == idle)),
            self.sink_ready.eq(live & writing & ~self.short_frame & (self.filled < 128)),
            self.put.eq(accept & valid_size),
            # Flush must not retract a stalled command or its reserved data.
            self.cmd_valid.eq(~self.cold_reset & (writing | reading) & (self.issued < self.filled)),
            self.cmd_we.eq(writing),
            self.wdata_valid.eq(~self.cold_reset & writing & owed),
            self.returned.eq(~self.cold_reset & reading & owed & self.rdata_valid),
            self.hash_valid.eq(live & reading & (self.cursor < self.visible)),
            self.source_valid.eq(live & (phase == send)),
            self.result_valid.eq(live & (phase == report)),
        ]
        done = self.served == self.filled
        release = (dropping & (~(writing | reading) | done)) | (self.result_valid & self.result_ready)
        self.sync += If(self.cold_reset | release,
            phase.eq(idle), self.cancelled.eq(0), self.short_frame.eq(0),
            self.filled.eq(0), self.issued.eq(0), self.served.eq(0),
            self.visible.eq(0), self.cursor.eq(0), self.result_code.eq(0)
        ).Else(
            If(self.flush, self.cancelled.eq(1)),
            If(self.cmd_valid & self.cmd_ready, self.issued.eq(self.issued + 1)),
            If((self.wdata_valid & self.wdata_ready) | self.returned,
                self.served.eq(self.served + 1)),
            If(self.start_valid & self.start_ready, phase.eq(store)),
            If(writing,
                If(self.put, self.filled.eq(self.filled + 1))
                .Elif(accept, self.short_frame.eq(1)),
                If(done & self.short_frame,
                    self.result_code.eq(1), phase.eq(report)
                ).Elif(done & (self.filled == 128),
                    # No data request can straddle the direction change.
                    self.issued.eq(0), self.served.eq(0), phase.eq(load)),
            ),
            If(reading,
                # Wait a clock after a RAM write before using its read port.
                self.visible.eq(self.served),
                If(self.hash_valid & self.hash_ready, self.cursor.eq(self.cursor + 1)),
                If(done & (self.cursor == 128) & self.hash_done,
                    self.result_code.eq(self.hash_code), self.cursor.eq(0),
                    phase.eq(Mux(self.hash_code == 0, send, report))),
            ),
            If(self.source_valid & self.source_ready,
                self.cursor.eq(self.cursor + 1), If(self.cursor == 127, phase.eq(report))),
        )


class DramFrame(LiteXModule):
    """Store and verify a single immutable frame. No persistence receipt."""

    def __init__(self):
        self.dram = dram = LiteDRAMNativePort('both', address_width=24, data_width=256)
        self.control = ctrl = DramControl()
        self.verify = verify = FrameVerify()
        self.cold_reset, self.flush = ctrl.cold_reset, ctrl.flush
        self.start_valid, self.start_ready = ctrl.start_valid, ctrl.start_ready
        self.start_page, self.start_tag, self.manifest = Signal(17), Signal(128), Signal(688)
        self.sink_valid, self.sink_ready = ctrl.sink_valid, ctrl.sink_ready
        self.sink_data = Signal(256)
        self.sink_bytes, self.sink_last = ctrl.sink_bytes, ctrl.sink_last
        self.source_ready, self.source_valid = ctrl.source_ready, ctrl.source_valid
        self.source_data, self.source_last = Signal(256), Signal()
        self.result_valid, self.result_ready = ctrl.result_valid, ctrl.result_ready
        self.result_code, self.owner = ctrl.result_code, Signal(128)
        # Expose only the native data path at the out-of-context boundary.
        self.cmd_valid, self.cmd_ready = dram.cmd.valid, dram.cmd.ready
        self.cmd_we, self.cmd_addr = dram.cmd.we, dram.cmd.addr
        self.wdata_valid, self.wdata_ready = dram.wdata.valid, dram.wdata.ready
        self.wdata_data, self.wdata_we = dram.wdata.data, dram.wdata.we
        self.rdata_valid, self.rdata_ready = dram.rdata.valid, dram.rdata.ready
        self.rdata_data = dram.rdata.data

        page = Signal(17)
        start = ctrl.start_valid & ctrl.start_ready
        self.sync += If(start, page.eq(self.start_page), self.owner.eq(self.start_tag))
        self.comb += [
            dram.cmd.valid.eq(ctrl.cmd_valid), ctrl.cmd_ready.eq(dram.cmd.ready),
            dram.cmd.we.eq(ctrl.cmd_we), dram.cmd.addr.eq(Cat(ctrl.issued[:7], page)),
            dram.wdata.valid.eq(ctrl.wdata_valid), ctrl.wdata_ready.eq(dram.wdata.ready),
            dram.wdata.we.eq(Mux(ctrl.wdata_valid, 0xffffffff, 0)),
            dram.rdata.ready.eq(1), ctrl.rdata_valid.eq(dram.rdata.valid),
        ]

        # First queue accepted writes, then capture the entire read burst.
        # The LiteDRAM crossbar cannot be stalled on a return. Wait for all
        # writes before overwriting any of this bank, and never reread DDR
        # after verification: release only the bytes the verifier consumed.
        bank = Memory(256, 128, name='bank')
        wp = bank.get_port(write_capable=True)
        rp = bank.get_port(mode=READ_FIRST)
        self.specials += bank, wp, rp
        write = ctrl.wdata_valid & ctrl.wdata_ready
        advance = (ctrl.hash_valid & ctrl.hash_ready) | (ctrl.source_valid & ctrl.source_ready)
        self.comb += [
            wp.we.eq(ctrl.put | ctrl.returned),
            wp.adr.eq(Mux(ctrl.put, ctrl.filled, ctrl.served)),
            wp.dat_w.eq(Mux(ctrl.put, self.sink_data, dram.rdata.data)),
            rp.adr.eq(Mux(ctrl.cmd_we, ctrl.served + write, ctrl.cursor + advance)),
            dram.wdata.data.eq(rp.dat_r),
            self.source_data.eq(Mux(ctrl.source_valid, rp.dat_r, 0)),
            self.source_last.eq(ctrl.source_valid & (ctrl.cursor == 127)),
        ]

        # Verify mode: no ticket, binding or external receipt. The manifest
        # is sampled on start, never supplied by the untrusted DDR page.
        discard = self.cold_reset | self.flush | (ctrl.result_valid & ctrl.result_ready)
        self.comb += [
            verify.sample.eq(Cat(rp.dat_r, C(0, 1), ctrl.hash_valid, start, discard,
                                 ctrl.cursor == 127, C(32, 6), self.manifest, self.start_tag)),
            ctrl.hash_ready.eq(verify.offer[388]), ctrl.hash_done.eq(verify.offer[387]),
            ctrl.hash_code.eq(verify.offer[256:259]),
        ]
