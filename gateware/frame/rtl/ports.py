# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join queue ownership, abort register and tagged reads."""

from litex.gen import LiteXModule
from migen import C, Cat, If, Mux, Signal


class RingCursor(LiteXModule):
    """A low write stages. Only a legal whole high write can publish."""

    def __init__(self, low=0x50, consumer=False):
        self.clear = Signal()
        self.open_session, self.addressed = Signal(), Signal()
        self.producer_write, self.producer_write_ok = Signal(), Signal()
        self.producer_address = Signal(12)
        self.producer_data, self.producer_strobe = Signal(32), Signal(4)
        self.device_position = device = Signal(64)
        self.published_position = position = Signal(64)
        shadow, staged = Signal(32), Signal()
        candidate = Cat(shadow, self.producer_data)
        if consumer:
            within = candidate <= device
        else:
            within = (candidate >= device) & ((candidate - device) <= 64)
        valid = staged & (candidate >= position) & within
        write = self.addressed & self.producer_write
        lo = write & (self.producer_address == low)
        hi = write & (self.producer_address == low + 4)
        whole = self.producer_strobe == 15
        self.comb += self.producer_write_ok.eq(~self.clear & self.open_session & whole &
                                               (lo | (hi & valid)))
        self.sync += If(self.clear,
            position.eq(0), staged.eq(0)
        ).Elif(~self.open_session, staged.eq(0)
        ).Elif(lo, staged.eq(whole), If(whole, shadow.eq(self.producer_data))
        ).Elif(hi, staged.eq(0), If(whole & valid, position.eq(candidate)))


class AbortRegister(LiteXModule):
    """Staging an operation and triggering it are separate writes."""

    def __init__(self):
        self.clear, self.enabled = Signal(), Signal()
        self.address, self.data, self.strobe = Signal(12), Signal(32), Signal(4)
        self.write_ok, self.trigger = Signal(), Signal()
        self.operation = op = Signal(64)
        empty, staged, armed = range(3)
        phase = Signal(2)
        low, high, fire = (self.enabled & (self.address == a) for a in (0x100, 0x104, 0x108))
        whole = ~self.clear & (self.strobe == 15)
        load = high & whole & (phase == staged) & (Cat(op[:32], self.data) != 0)
        self.comb += [
            self.trigger.eq(fire & whole & (phase == armed) & (self.data == 1)),
            self.write_ok.eq((low & whole) | load | self.trigger),
        ]
        self.sync += If(low & whole,
            phase.eq(staged), op[:32].eq(self.data)
        ).Elif(load,
            phase.eq(armed), op[32:].eq(self.data)
        ).Elif(self.clear | low | high | fire, phase.eq(empty))


class StageReader(LiteXModule):
    """One live read per frame; aborted requests still owe their returns."""

    def __init__(self):
        self.accepted, self.beat_ready, self.held = Signal(), Signal(), Signal()
        self.proposed, self.sideband = Signal(1024), Signal(1726)
        self.read_ready, self.response_valid = Signal(), Signal()
        self.response_tag, self.response_address = Signal(128), Signal(64)
        self.response_bytes, self.response_data = Signal(6), Signal(256)
        self.read_offer, self.stream = Signal(193), Signal(1726)
        self.reads_drained = Signal()
        s = self.sideband
        active, waiting = Signal(), Signal()
        page, index, tag = Signal(52), Signal(7), Signal(128)
        token = Cat(C(0, 5), index, page, tag)
        returned = Cat(self.response_address, self.response_tag)
        cancel = s[259] | (s[1725] & (tag == s[955:1083]))
        service = active & self.beat_ready & ~cancel

        # Retirement cancels only forwarding. Spend at most one debt on a
        # matching return, even if a duplicate token is presented.
        owed = [Signal(), Signal()]
        tokens = [Signal(192), Signal(192)]
        request = service & ~waiting & ~(owed[0] & owed[1])
        issue = request & self.read_ready
        match0 = self.response_valid & owed[0] & (returned == tokens[0])
        match1 = self.response_valid & ~match0 & (returned == tokens[1])
        for i, match in enumerate((match0, match1)):
            self.sync += If(s[259], owed[i].eq(0)
            ).Elif(issue & (owed[0] == i), owed[i].eq(1), tokens[i].eq(token)
            ).Elif(match, owed[i].eq(0))

        forward = service & waiting & self.response_valid & (returned == token)
        self.comb += [
            self.reads_drained.eq(~(owed[0] | owed[1])),
            self.read_offer.eq(Mux(request, Cat(token, C(1, 1)), 0)),
            self.stream.eq(Cat(Mux(forward, self.response_data, 0), s[256], forward,
                s[258:260], forward & (index == 127), Mux(forward, self.response_bytes, 0),
                s[267:])),
        ]
        self.sync += If(s[259], active.eq(0), waiting.eq(0)
        ).Elif(self.accepted,
            active.eq(1), waiting.eq(0), index.eq(0),
            page.eq(self.proposed[204:256]), tag.eq(self.proposed[64:192])
        ).Elif(cancel | self.held, active.eq(0), waiting.eq(0)
        ).Elif(forward,
            waiting.eq(0),
            If((self.response_bytes != 32) | (index == 127), active.eq(0))
            .Else(index.eq(index + 1))
        ).Elif(issue, waiting.eq(1))
