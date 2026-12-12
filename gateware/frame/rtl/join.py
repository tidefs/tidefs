# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Single-slot file-backed Join. All decisions use pre-edge positions."""

from litex.gen import LiteXModule
from migen import C, Case, Cat, If, Mux, Signal

from frame import FrameVerify, wire
from ports import AbortRegister, RingCursor, StageReader


def descriptor_ok(p, length):
    kind = p[288:304]
    return ((p[:64] == 0x20001) & (p[960:] == 0) &
            (p[208:256] == 0x1000000) & (p[192:204] == 0) &
            (p[256:288] == 4096) & (p[304:320] == 1) & ((kind == 1) | (kind == 2)) &
            (p[64:128] != 0) & (p[128:192] != 0) & (p[832:896] != 0) &
            (p[896:960] != 0) & (length <= 4032))


def completion_record(offer):
    code = offer[256:259]
    status = Mux(code == 0, 2, Mux(code == 7, 5, Mux((code >= 3) & (code <= 5), 4, 3)))
    # Verify-only success is not a successful Join. Neither is an error with
    # the stable bit set. Stall rather than transferring either as a receipt.
    valid = offer[387] & (offer[390] == (code == 0))
    return Mux(valid, Cat(offer[259:387], offer[391:], status, C(0, 61),
                          offer[:256], C(1, 1)), 0)


class JoinSlot(LiteXModule):
    def __init__(self):
        self.command_valid, self.registration_valid, self.stored_match = Signal(), Signal(), Signal()
        self.arm, self.close_req, self.release_req = Signal(), Signal(), Signal()
        self.control_session = control = Signal(64)
        self.armed_now, self.closed_now, self.released_now = Signal(), Signal(), Signal()
        self.command_position, self.command_consumer = Signal(64), Signal(64)
        self.reg_write, self.reg_read = Signal(), Signal()
        self.command_reg_address = Signal(12)
        self.reg_read_ok, self.reg_read_data = Signal(), Signal(32)
        self.reg_data, self.reg_strobe, self.reg_write_ok = Signal(32), Signal(4), Signal()
        self.proposed, self.registered = p, reg = Signal(1024), Signal(1024)
        self.dataset, self.payload_len = Signal(128), Signal(32)
        self.sideband = side = Signal(1726)
        self.read_ready, self.response_valid = Signal(), Signal()
        self.response_tag, self.response_address = Signal(128), Signal(64)
        self.response_bytes, self.response_data = Signal(6), Signal(256)
        self.read_offer = Signal(193)
        self.receipt_valid, self.receipt_head_match, self.receipt_discard_req = Signal(), Signal(), Signal()
        self.receipt_position, self.receipt_record = Signal(64), Signal(512)
        self.receipt_take, self.receipt_discard = Signal(), Signal()
        self.completion_ready, self.completion_position = Signal(), Signal(64)
        self.completion_offer = Signal(513)
        self.accepted, self.rejected = Signal(), Signal()
        self.sample, self.offer = Signal(1726), Signal(455)

        self.verifier = verifier = FrameVerify()
        self.reader = reader = StageReader()
        self.abort = abort = AbortRegister()
        self.commands = commands = RingCursor()
        self.receipts = receipts = RingCursor(0x90)
        self.ack = ack = RingCursor(0xd8, consumer=True)
        self.published_position = commands.published_position
        ack.published_position.name_override = 'completion_consumer'
        reader.reads_drained.name_override = 'reads_drained'

        # 11 is a real upset, not a don't-care. Keep these two flops intact
        # through FSM extraction; latch quarantine until destructive reset.
        disarmed, opened, draining, reserved = range(4)
        state = Signal(2, name_override='lifecycle', attr={('fsm_encoding', 'none')})
        fault = Signal(name_override='lifecycle_fault')
        session, watermark = Signal(64), Signal(64)
        reset = side[259]
        healthy = wire(self, ~reset & ~fault & (state != reserved))
        service = wire(self, healthy & ((state == opened) | (state == draining)))
        addressed = (session != 0) & (control == session)
        access = wire(self, service & addressed & ~self.arm & ~self.close_req & ~self.release_req)
        self.sync += If(reset, fault.eq(0)).Elif(state == reserved, fault.eq(1))

        cmd_in, cmd_out = commands.published_position, self.command_consumer
        rx_in, rx_out = receipts.published_position, Signal(64, name_override='receipt_consumer')
        tx_in, tx_out = Signal(64, name_override='completion_producer'), ack.published_position
        offer = self.offer
        idle, ready, held = offer[389], offer[388], offer[387]
        self.comb += [
            self.armed_now.eq(healthy & self.arm & ~self.close_req & ~self.release_req &
                (state == disarmed) & (control > session) & idle & ~self.command_valid),
            self.closed_now.eq(service & self.close_req & ~self.arm & ~self.release_req &
                addressed & (state == opened) & (cmd_out == cmd_in)),
            self.released_now.eq(service & self.release_req & ~self.arm & ~self.close_req &
                addressed & (state == draining) & idle & reader.reads_drained &
                (rx_out == rx_in) & (tx_out == tx_in) & ~self.command_valid),
        ]
        clear = reset | self.armed_now
        # Closing bars new commands, not receipts or acknowledgements.
        for cursor, position, enabled in (
            (commands, cmd_out, service & (state == opened) & ~self.closed_now),
            (receipts, rx_out, service), (ack, tx_in, service),
        ):
            self.comb += [
                cursor.clear.eq(clear), cursor.open_session.eq(enabled),
                cursor.addressed.eq(access & ~self.reg_read), cursor.device_position.eq(position),
                cursor.producer_address.eq(self.command_reg_address), cursor.producer_data.eq(self.reg_data),
                cursor.producer_strobe.eq(self.reg_strobe), cursor.producer_write.eq(self.reg_write),
            ]
        invalid = Signal()
        decided = Signal(64, name_override='decided_position')
        self.comb += decided.eq(cmd_out + invalid)
        words = {}
        for address, position in ((0x58, cmd_out), (0x98, rx_out), (0xd0, tx_in),
                                  (0xd8, tx_out), (0x10c, decided)):
            for i in range(2):
                words[address + 4*i] = [self.reg_read_ok.eq(1),
                    self.reg_read_data.eq(position[i*32:(i+1)*32])]
        self.comb += If(access & self.reg_read & ~self.reg_write,
                        Case(self.command_reg_address, words))
        self.comb += [
            abort.clear.eq(~service | self.released_now),
            abort.enabled.eq(access & self.reg_write & ~self.reg_read),
            abort.address.eq(self.command_reg_address), abort.data.eq(self.reg_data),
            abort.strobe.eq(self.reg_strobe),
            self.reg_write_ok.eq(abort.write_ok | commands.producer_write_ok |
                                 receipts.producer_write_ok | ack.producer_write_ok),
        ]
        cancel = wire(self, abort.trigger & ~idle & ~held & (abort.operation == watermark))

        # A completion consumes the reserved credit only when the addressed
        # sink takes this exact position. Never honor an auxiliary TAKE.
        space = wire(self, (tx_in != (1 << 64) - 1) & ((tx_in - tx_out)[:64] < 64))
        self.comb += self.completion_offer.eq(Mux(service, completion_record(offer), 0))
        take = wire(self, self.completion_offer[512] & self.completion_ready & access &
                    (self.completion_position == tx_in) & space)
        self.sync += If(clear, tx_in.eq(0)).Elif(take, tx_in.eq(tx_in + 1))

        record = self.receipt_record
        op = record[64:128]
        head = wire(self, service & self.receipt_valid & self.receipt_head_match &
                    (record[:64] == session) & (op != 0) & (self.receipt_position == rx_out) &
                    (rx_out < rx_in))
        present = head & ~self.receipt_discard_req
        self.comb += [
            self.receipt_discard.eq(head & self.receipt_discard_req &
                ((op < watermark) | ((op == watermark) & idle))),
            self.receipt_take.eq(verifier.receipt_take),
        ]
        self.sync += If(clear, rx_out.eq(0)).Elif(self.receipt_take | self.receipt_discard,
                                                 rx_out.eq(rx_out + 1))

        # Only the independently registered head can own the slot, including
        # an error completion for a malformed stored command.
        owner = reg[128:192]
        fresh = (self.stored_match & (self.command_position == cmd_out) & (cmd_out < cmd_in) &
                 (state == opened) & ~self.closed_now & (reg[64:128] == session) & (owner > watermark))
        inspect = wire(self, healthy & idle & space & self.command_valid & self.registration_valid)
        valid = wire(self, fresh & (p == reg) & descriptor_ok(p, self.payload_len))
        self.comb += [self.accepted.eq(inspect & valid), self.rejected.eq(inspect & ~valid)]
        reject_owned = self.rejected & fresh
        self.sync += If(reset, state.eq(disarmed), session.eq(0), watermark.eq(0)
        ).Elif(self.armed_now, state.eq(opened), session.eq(control), watermark.eq(0)
        ).Elif(self.closed_now, state.eq(draining)
        ).Elif(self.released_now, state.eq(disarmed)
        ).Elif(self.accepted | reject_owned, watermark.eq(owner))
        invalid_owner = Signal(192)
        self.sync += If(reset | take, invalid.eq(0)).Elif(reject_owned,
            invalid.eq(1), invalid_owner.eq(Cat(reg[64:192], reg[832:896])))
        self.sync += If(clear, cmd_out.eq(0)).Elif(self.accepted | (invalid & take),
                                                  cmd_out.eq(cmd_out + 1))
        error = Cat(C(0, 256), C(6, 3), invalid_owner[:128], C(1, 4), invalid_owner[128:])
        self.comb += offer.eq(Mux(invalid, error, verifier.offer))

        # Receipt and abort pins are exclusively driven by the queue and
        # control logic. The reader alone owns valid, count and last.
        self.comb += [
            reader.accepted.eq(self.accepted), reader.beat_ready.eq(service & ready),
            reader.held.eq(held), reader.proposed.eq(p), reader.read_ready.eq(self.read_ready),
            reader.response_valid.eq(self.response_valid), reader.response_tag.eq(self.response_tag),
            reader.response_address.eq(self.response_address), reader.response_bytes.eq(self.response_bytes),
            reader.response_data.eq(self.response_data), self.read_offer.eq(reader.read_offer),
            reader.sideband.eq(Cat(side[:955], Mux(cancel, Cat(control, abort.operation), side[955:1083]),
                                   side[1083:1212], present, Mux(present, record, 0), cancel)),
        ]
        identity = Cat(p[288:304], self.payload_len, p[320:576], self.dataset, p[576:832],
                       p[64:192], C(1, 1), p[832:960])
        stream = reader.stream
        self.comb += [
            self.sample.eq(Cat(stream[:256], take, stream[257], self.accepted, stream[259:267],
                               Mux(self.accepted, identity, stream[267:1212]), stream[1212:])),
            verifier.sample.eq(self.sample),
        ]
