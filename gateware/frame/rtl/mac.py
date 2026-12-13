# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Whole-frame clock crossings for two sizes of TideFS Ethernet frame."""

from litex.gen import LiteXModule
from migen import Cat, ClockDomainsRenamer, If, Memory, Mux, Signal


def terminal(index):
    return (index == 19) | (index == 83)


class TxSeal(LiteXModule):
    """Store the last offer once, but acknowledge it only after MAC retirement."""

    def __init__(self):
        self.cold_reset, self.valid, self.last, self.returned = (Signal() for _ in range(4))
        self.ready, self.store, self.posted, self.waiting = (Signal() for _ in range(4))
        self.index = i = Signal(7)
        fresh = ~self.cold_reset & ~self.waiting
        self.comb += [
            self.store.eq(fresh & self.valid & Mux(self.last, terminal(i), i < 83)),
            self.ready.eq(~self.cold_reset & Mux(self.waiting,
                self.last & (self.returned == self.posted), ~self.last & (i < 83))),
        ]
        self.sync += If(self.cold_reset,
            self.waiting.eq(0), self.posted.eq(0), i.eq(0)
        ).Elif(self.store,
            If(self.last, self.waiting.eq(1), self.posted.eq(~self.posted)).Else(i.eq(i + 1))
        ).Elif(self.ready & self.valid, self.waiting.eq(0), i.eq(0))


class RxSeal(LiteXModule):
    """A refused first beat must not become a shorter frame as space returns."""

    def __init__(self):
        self.cold_reset, self.valid, self.last, self.good, self.full_word = (Signal() for _ in range(5))
        self.posted, self.returned = Signal(2), Signal(2)
        self.index = i = Signal(7)
        self.slot, self.store, self.drop, self.rejected = (Signal() for _ in range(4))
        mask = Mux(self.slot, 2, 1)
        full = ((self.posted ^ self.returned) & mask) != 0
        publish = self.store & self.last & self.good & terminal(i)
        self.comb += [
            self.store.eq(~self.cold_reset & self.valid & self.full_word & ~full & ~self.rejected),
            self.drop.eq(~self.cold_reset & self.valid & self.last & ~publish),
        ]
        self.sync += If(self.cold_reset,
            self.slot.eq(0), self.posted.eq(0), self.rejected.eq(0), i.eq(0)
        ).Elif(self.valid,
            If(self.last,
                self.rejected.eq(0), i.eq(0),
                If(publish, self.posted.eq(self.posted ^ mask), self.slot.eq(~self.slot))
            ).Elif(~self.store | (i == 83), self.rejected.eq(1)).Else(i.eq(i + 1)))


class FrameDrain(LiteXModule):
    """Read the next word only on acceptance. Hold the RAM output on stalls."""

    def __init__(self):
        self.cold_reset, self.ready, self.last, self.pair = (Signal() for _ in range(4))
        self.valid, self.fetch, self.slot = Signal(), Signal(), Signal()
        self.posted, self.returned, self.address = Signal(2), Signal(2), Signal(7)
        mask = Mux(self.slot, 2, 1)
        pending = ((self.posted ^ self.returned) & mask) != 0
        self.comb += self.fetch.eq(~self.cold_reset & Mux(self.valid, self.ready & ~self.last, pending))
        self.sync += If(self.cold_reset,
            self.returned.eq(0), self.slot.eq(0), self.valid.eq(0), self.address.eq(0)
        ).Elif(self.fetch,
            self.address.eq(self.address + 1), self.valid.eq(1)
        ).Elif(self.valid & self.ready,
            self.valid.eq(0), self.address.eq(0), self.slot.eq(self.slot ^ self.pair),
            self.returned.eq(self.returned ^ mask))


class MacBridge(LiteXModule):
    """sys to TX and RX to sys. All three resets are synchronous in their own domains."""

    def __init__(self):
        self.cold_reset, self.tx_reset, self.rx_reset = Signal(), Signal(), Signal()
        self.tx_seal = tx = TxSeal()
        self.tx_drain = send = ClockDomainsRenamer('tx')(FrameDrain())
        self.rx_seal = rx = ClockDomainsRenamer('rx')(RxSeal())
        self.rx_drain = receive = FrameDrain()
        self.sink_valid, self.sink_ready, self.sink_last = tx.valid, tx.ready, tx.last
        self.sink_data = Signal(64)
        self.tx_valid, self.tx_ready, self.tx_last = Signal(), send.ready, send.last
        self.tx_data, self.tx_keep = Signal(64), Signal(8)
        self.rx_valid, self.rx_good, self.rx_last = rx.valid, rx.good, rx.last
        self.rx_data, self.rx_keep, self.rx_drop = Signal(64), Signal(8), rx.drop
        self.source_valid, self.source_last = Signal(), receive.last
        self.source_data = Signal(64)
        self.comb += [
            tx.cold_reset.eq(self.cold_reset), send.cold_reset.eq(self.tx_reset),
            rx.cold_reset.eq(self.rx_reset), receive.cold_reset.eq(self.cold_reset),
            send.pair.eq(0), receive.pair.eq(1), receive.ready.eq(1),
            self.tx_valid.eq(send.valid & ~self.tx_reset), self.tx_keep.eq(255),
            rx.full_word.eq(self.rx_keep == 255),
            self.source_valid.eq(receive.valid & ~self.cold_reset),
        ]
        self._cross(tx, send, 'sys', 'tx', self.sink_data, self.tx_data)
        self._cross(rx, receive, 'rx', 'sys', self.rx_data, self.source_data)

    def _cross(self, writer, reader, src, dst, incoming, outgoing):
        pair = len(writer.posted) == 2
        ram = Memory(65, 256 if pair else 128)
        wp = ram.get_port(write_capable=True, clock_domain=src)
        rp = ram.get_port(has_re=True, clock_domain=dst)
        self.specials += ram, wp, rp
        self.comb += [
            wp.adr.eq(Cat(writer.index, writer.slot) if pair else writer.index),
            wp.dat_w.eq(Cat(incoming, writer.last)), wp.we.eq(writer.store),
            rp.adr.eq(Cat(reader.address, reader.slot) if pair else reader.address),
            rp.re.eq(reader.fetch), Cat(outgoing, reader.last).eq(rp.dat_r),
        ]
        # Each bit owns a different RAM slot. The two toggles are not a
        # binary count: no observer needs a coherent sample of both bits.
        def sync(bits, domain, reset):
            attrs = {('ASYNC_REG', 'TRUE'), ('SHREG_EXTRACT', 'NO')}
            first, second = Signal(len(bits), attr=attrs), Signal(len(bits), attr=attrs)
            clock = getattr(self.sync, domain)
            clock += If(reset, first.eq(0), second.eq(0)).Else(first.eq(bits), second.eq(first))
            return second
        self.comb += [
            reader.posted.eq(sync(writer.posted, dst, reader.cold_reset)),
            writer.returned.eq(sync(reader.returned[:len(writer.posted)], src, writer.cold_reset)),
        ]
