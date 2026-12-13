# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One independent PCIe user clock for the two functions and shared requester."""

from litex.gen import LiteXModule
from migen import Cat, ClockDomainsRenamer, If, Mux, Signal

from cdc import synchronize
from requester import Requester


class PcieCall(LiteXModule):
    """Keep the command until the remote side has stored its result."""

    def __init__(self):
        self.cold_reset, self.valid, self.ready = Signal(), Signal(), Signal()
        self.posted, self.returned, self.waiting = Signal(), Signal(), Signal()
        self.capture, self.reply_valid, self.reply_ready = Signal(), Signal(), Signal()
        self.comb += [
            self.ready.eq(~self.cold_reset & ~self.waiting & ~self.reply_valid),
            self.capture.eq(~self.cold_reset & self.waiting & (self.returned == self.posted)),
        ]
        self.sync += If(self.cold_reset,
            self.posted.eq(0), self.waiting.eq(0), self.reply_valid.eq(0)
        ).Elif(self.ready & self.valid,
            self.posted.eq(~self.posted), self.waiting.eq(1)
        ).Elif(self.capture, self.waiting.eq(0), self.reply_valid.eq(1))\
            .Elif(self.reply_ready, self.reply_valid.eq(0))


class PcieServe(LiteXModule):
    """Capture before offering. A BAR completes on acceptance, DMA later."""

    def __init__(self):
        self.cold_reset, self.posted, self.returned = Signal(), Signal(), Signal()
        self.valid, self.ready, self.active = Signal(), Signal(), Signal()
        self.capture, self.complete, self.finish = Signal(), Signal(), Signal()
        accept = self.valid & self.ready
        self.comb += [
            self.capture.eq(~self.cold_reset & ~self.valid & ~self.active &
                            (self.posted != self.returned)),
            self.finish.eq(~self.cold_reset & (self.active | accept) & self.complete),
        ]
        self.sync += If(self.cold_reset,
            self.valid.eq(0), self.active.eq(0), self.returned.eq(0)
        ).Elif(self.capture, self.valid.eq(1))\
            .Elif(self.finish, self.valid.eq(0), self.active.eq(0), self.returned.eq(~self.returned))\
            .Elif(accept, self.valid.eq(0), self.active.eq(1))


class PcieFlr(LiteXModule):
    """Block this function immediately but finish its earlier BAR first."""

    def __init__(self):
        self.cold_reset, self.flr, self.earlier, self.blocked = (Signal() for _ in range(4))
        self.posted, self.returned, self.quarantine, self.done = (Signal() for _ in range(4))
        self.irq_pending, self.irq = Signal(), Signal()
        idle, pending, draining, released = range(4)
        self.phase = phase = Signal(2)
        self.comb += [
            self.blocked.eq(self.flr | (phase != idle)),
            self.irq.eq(~self.cold_reset & ~self.blocked & self.irq_pending),
            self.done.eq(~self.cold_reset & ~self.quarantine & ~self.irq_pending & (phase == draining) &
                         (self.posted == self.returned)),
        ]
        self.sync += If(self.cold_reset, phase.eq(idle), self.posted.eq(0))\
            .Elif(((phase == idle) & self.flr) | (phase == pending),
                If(self.earlier, phase.eq(pending)).Else(
                    self.posted.eq(~self.posted), phase.eq(draining)))\
            .Elif(self.done, phase.eq(Mux(self.flr, released, idle)))\
            .Elif((phase == released) & ~self.flr, phase.eq(idle))


class RoundTrip(LiteXModule):
    """Both payloads are held buses, captured on synchronized enables only."""

    def __init__(self, src, dst, src_reset, dst_reset, request, response):
        self.call = call = ClockDomainsRenamer(src)(PcieCall())
        self.serve = serve = ClockDomainsRenamer(dst)(PcieServe())
        self.comb += [
            call.cold_reset.eq(src_reset), serve.cold_reset.eq(dst_reset),
            serve.posted.eq(synchronize(self, call.posted, dst, dst_reset)),
            call.returned.eq(synchronize(self, serve.returned, src, src_reset)),
        ]
        # QueueDma and the immutable ring registers already hold the request
        # in sys. BAR inputs and both results need explicit source registers.
        send, receive = getattr(self.sync, src), getattr(self.sync, dst)
        if src == 'pcie':
            self.command = Signal(len(request))
            send += If(call.valid & call.ready, self.command.eq(request))
            request = self.command
        self.request = Signal(len(request))
        result = Signal(len(response))
        self.reply = Signal(len(response))
        receive += [If(serve.capture, self.request.eq(request)),
                    If(serve.finish, result.eq(response))]
        send += If(call.capture, self.reply.eq(result))


class DmaLane(LiteXModule):
    def __init__(self, q, cold_reset, pcie_reset):
        self.dma_address, self.dma_size, self.dma_data = Signal(64), Signal(5), Signal(128)
        self.dma_write, self.avail = Signal(), Signal(64)
        self.ack_data, self.ack_failed = Signal(128), Signal()
        self.slot = slot = RoundTrip('sys', 'pcie', cold_reset, pcie_reset,
            Cat(q.dma_address, q.dma_size, q.dma_data, q.dma_write, q.avail),
            Cat(self.ack_data, self.ack_failed))
        self.dma_valid, self.dma_ready, self.ack_valid = (
            slot.serve.valid, slot.serve.ready, slot.serve.complete)
        self.comb += [
            Cat(self.dma_address, self.dma_size, self.dma_data, self.dma_write, self.avail).eq(slot.request),
            slot.call.valid.eq(q.dma_valid), q.dma_ready.eq(slot.call.ready), slot.call.reply_ready.eq(1),
            q.ack_valid.eq(slot.call.reply_valid), Cat(q.ack_data, q.ack_failed).eq(slot.reply),
        ]


class PcieBridge(LiteXModule):
    def __init__(self, cold_reset, blk, fs):
        self.pcie_reset = reset = Signal()
        self.bar_valid, self.bar_ready, self.bar_function, self.bar_write = (Signal() for _ in range(4))
        self.bar_address, self.bar_enable, self.bar_data = Signal(12), Signal(4), Signal(32)
        command = Cat(self.bar_function, self.bar_write, self.bar_address, self.bar_enable, self.bar_data)
        result = Signal(32)
        self.bar = bar = RoundTrip('pcie', 'sys', reset, cold_reset, command, result)
        self.bar_reply_valid, self.bar_reply_ready = bar.call.reply_valid, bar.call.reply_ready
        self.bar_result = bar.reply
        function = bar.request[0]
        self.comb += [bar.serve.ready.eq(1), bar.serve.complete.eq(1),
                      result.eq(Mux(function, fs.result, blk.result))]
        lanes = [DmaLane(q, cold_reset, reset) for q in blk.queues + fs.queues]
        self.submodules += lanes
        self.requester = port = ClockDomainsRenamer('pcie')(Requester(lanes))
        self.comb += port.cold_reset.eq(reset)
        blocked = []
        for number, (prefix, f) in enumerate((('blk', blk), ('fs', fs))):
            flr = ClockDomainsRenamer('pcie')(PcieFlr())
            self.submodules += flr
            blocked.append(flr.blocked)
            poison = getattr(port, prefix + '_quarantine')
            quarantine, irq, done = Signal(), Signal(), Signal()
            posted = synchronize(self, flr.posted, 'sys', cold_reset)
            pending = posted != done
            self.comb += [
                f.control.cold_reset.eq(cold_reset), f.control.flr.eq(pending),
                f.valid.eq(bar.serve.valid & (function == number)),
                Cat(f.write, f.address, f.enable, f.data).eq(bar.request[1:]),
                f.quarantine.eq(synchronize(self, quarantine, 'sys', cold_reset)),
                flr.cold_reset.eq(reset), flr.quarantine.eq(poison),
                flr.earlier.eq(~bar.call.ready & (bar.command[0] == number)),
                flr.returned.eq(synchronize(self, done, 'pcie', reset)),
                flr.irq_pending.eq(synchronize(self, irq, 'pcie', reset)),
            ]
            self.sync += [
                If(cold_reset, done.eq(0)).Elif(pending & f.reset_done, done.eq(posted)),
                irq.eq(~cold_reset & ~f.reset_done & f.irq),
            ]
            self.sync.pcie += quarantine.eq(~reset & poison)
            setattr(self, prefix + '_irq', flr.irq)
            setattr(self, prefix + '_flr', flr.flr)
            setattr(self, prefix + '_reset_done', flr.done)
        allowed = ~Mux(self.bar_function, blocked[1], blocked[0])
        self.comb += [bar.call.valid.eq(self.bar_valid & allowed),
                      self.bar_ready.eq(bar.call.ready & allowed)]
