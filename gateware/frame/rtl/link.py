# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Authenticated sectors across a 64-bit 10 GbE MAC client port."""

from litex.gen import LiteXModule
from migen import Array, C, Cat, If, Memory, Mux, Signal

from block import DISCARD, READ, WRITE, WRITE_ZEROES, FLUSH
from frame import IV, one_round


def block_edit(kind):
    return (kind == WRITE) | (kind == DISCARD) | (kind == WRITE_ZEROES)


class Attachment(LiteXModule):
    """Trusted local owner. A guest reset never grants a replacement session."""

    def __init__(self):
        self.cold_reset, self.online, self.drained, self.quiet = (Signal() for _ in range(4))
        self.load, self.retire, self.bound, self.install = (Signal() for _ in range(4))
        self.remove = Signal()
        self.session, self.minimum_generation, self.generation = Signal(64), Signal(64), Signal(64)
        self.current, self.key, self.active_key = Signal(64), Signal(256), Signal(256)
        self.mac_local, self.mac_peer, self.attachment, self.timeout = Signal(48), Signal(48), Signal(64), Signal(32)
        safe = ~self.cold_reset & self.quiet & self.drained & ~self.online
        valid = ((self.session > self.current) & (self.minimum_generation >= self.generation) &
                 (self.minimum_generation != 0) & (self.attachment != 0) & (self.key != 0) &
                 (self.mac_local != self.mac_peer) & (self.timeout >= 512))
        self.comb += [self.install.eq(safe & ~self.bound & self.load & ~self.retire & valid),
                      self.remove.eq(safe & self.bound & self.retire & ~self.load)]
        self.sync += If(self.cold_reset,
            self.bound.eq(0), self.current.eq(0), self.active_key.eq(0)
        ).Elif(self.remove,
            self.bound.eq(0), self.active_key.eq(0)
        ).Elif(self.install,
            self.bound.eq(1), self.current.eq(self.session), self.active_key.eq(self.key))


class LinkControl(LiteXModule):
    """One credit, one immutable retry, no transparent restart after ambiguity."""

    def __init__(self):
        self.cold_reset, self.cancel, self.request = Signal(), Signal(), Signal()
        self.file_frame = Signal()
        self.configured, self.online, self.op, self.count = Signal(), Signal(), Signal(3), Signal(9)
        self.put, self.take, self.packet_idle, self.sent = (Signal() for _ in range(4))
        self.accepted, self.expired, self.result_ready = Signal(), Signal(), Signal()
        self.refused, self.refused_result = Signal(), Signal()
        self.idle, self.admit, self.sink_ready, self.source_valid = (Signal() for _ in range(4))
        self.launch, self.listen, self.result_valid, self.success = (Signal() for _ in range(4))
        self.fenced, self.retry, self.terminal, self.next_sector = (Signal() for _ in range(4))
        self.first, self.abort_packet = Signal(), Signal()
        self.phase, self.kind, self.ordinal, self.total = Signal(3), Signal(3), Signal(9), Signal(9)
        self.beat = Signal(5)
        idle, fill, launch, tx, wait, data, good, bad = range(8)
        phase = self.phase
        run = ~self.cold_reset & ~self.cancel
        live = run & self.online & ~self.fenced
        active = (phase != idle) & (phase != good) & (phase != bad)
        range_edit = ((self.op == DISCARD) | (self.op == WRITE_ZEROES)) & ~self.file_frame
        valid = Mux(self.op == FLUSH, self.count == 0,
                    ((self.op < FLUSH) | range_edit) & (self.count != 0) &
                    (self.count <= Mux(self.file_frame, 264, 256)))
        writing = self.kind == WRITE
        may_refuse = ~self.file_frame & self.terminal & block_edit(self.kind)
        ack = self.listen & self.accepted & ~self.expired & (~self.refused | may_refuse)
        finished = self.source_valid & self.take & (self.beat == 31)
        self.comb += [
            self.idle.eq((phase == idle) & self.packet_idle), self.admit.eq(run & self.idle),
            self.first.eq(self.admit & self.request), self.terminal.eq(self.ordinal + 1 == self.total),
            self.sink_ready.eq(live & (phase == fill)), self.source_valid.eq(live & (phase == data)),
            self.launch.eq(live & (phase == launch) & self.packet_idle),
            self.listen.eq(live & (phase == wait)),
            self.next_sector.eq(~self.terminal & (finished | (ack & writing))),
            self.result_valid.eq(run & ((phase == good) | (phase == bad))),
            self.success.eq(run & (phase == good) & ~self.refused_result),
            self.abort_packet.eq(self.cancel | ~self.online | (phase == bad)),
        ]
        self.sync += (If(self.cold_reset,
            phase.eq(idle), self.ordinal.eq(0), self.total.eq(0), self.kind.eq(0),
            self.beat.eq(0), self.retry.eq(0), self.fenced.eq(0), self.refused_result.eq(0)
        ).Elif(self.cancel,
            phase.eq(idle), self.beat.eq(0), self.refused_result.eq(0), If(active, self.fenced.eq(1))
        ).Elif(active & ~self.online,
            phase.eq(bad), self.fenced.eq(1), self.beat.eq(0)
        ).Elif(self.first,
            self.kind.eq(self.op), self.total.eq(Mux((self.op == FLUSH) | range_edit, 1, self.count)),
            self.ordinal.eq(0), self.retry.eq(0),
            If(~valid | ~self.configured | self.fenced | ~self.online,
                phase.eq(bad), self.fenced.eq(1)
            ).Else(phase.eq(Mux(self.op == WRITE, fill, launch)))
        ).Elif(self.next_sector,
            self.ordinal.eq(self.ordinal + 1), self.beat.eq(0), self.retry.eq(0),
            phase.eq(Mux(writing, fill, launch))
        ).Elif(self.sink_ready & self.put,
            self.beat.eq(self.beat + 1), If(self.beat == 31, phase.eq(launch))
        ).Elif(self.launch, phase.eq(tx))
        .Elif((phase == tx) & self.sent, phase.eq(wait))
        .Elif(self.listen & self.expired,
            If(self.retry, phase.eq(bad), self.fenced.eq(1))
            .Else(phase.eq(launch), self.retry.eq(1))
        ).Elif(ack, phase.eq(Mux(self.kind == READ, data, good)), self.refused_result.eq(self.refused))
        .Elif(self.source_valid & self.take,
            self.beat.eq(self.beat + 1), If(self.beat == 31, phase.eq(good))
        ).Elif(self.result_valid & self.result_ready, phase.eq(idle), self.refused_result.eq(0)))


class MacCapture(LiteXModule):
    """Reject the entire sealed frame if the lane is busy or expires mid-frame."""

    def __init__(self):
        self.cold_reset, self.listen, self.valid, self.last = (Signal() for _ in range(4))
        self.long_frame = Signal()
        self.dropped, self.store, self.complete, self.position = Signal(), Signal(), Signal(), Signal(7)
        self.comb += [
            self.store.eq(~self.cold_reset & self.listen & self.valid & ~self.dropped),
            self.complete.eq(self.store & self.last &
                             (self.position == Mux(self.long_frame, 83, 19))),
        ]
        self.sync += If(self.cold_reset | (self.valid & self.last),
            self.position.eq(0), self.dropped.eq(0)
        ).Elif(self.valid,
            If(~self.store | (self.position == 83), self.dropped.eq(1))
            .Else(self.position.eq(self.position + 1))
        ).Elif(~self.listen & (self.position != 0), self.dropped.eq(1))


class PacketHash(LiteXModule):
    """Keyed BLAKE3 of two or ten full blocks, within a single chunk."""

    def __init__(self):
        self.clear, self.start, self.long_frame = Signal(), Signal(), Signal()
        self.key, self.word, self.index = Signal(256), Signal(64), Signal(7)
        self.done, self.digest = Signal(), Signal(256)
        idle, load, mix, finish = range(4)
        phase, round_no = Signal(2), Signal(3)
        message, state = Signal(512), Signal(512)
        mixed, permuted = one_round(self, state, message)
        last = self.index == Mux(self.long_frame, 79, 15)
        flags = Cat(self.index == 7, last, C(0, 1), last, C(1, 1), C(0, 27))
        self.comb += self.done.eq(phase == finish)
        self.sync += If(self.clear,
            phase.eq(idle)
        ).Elif(self.start,
            phase.eq(load), self.index.eq(0), self.digest.eq(self.key)
        ).Elif(phase == load,
            message.eq(Cat(message[64:], self.word)),
            If(self.index[:3] == 7,
                phase.eq(mix), round_no.eq(0),
                state.eq(Cat(self.digest, IV[:128], C(0, 64), C(64, 32), flags))
            ).Else(self.index.eq(self.index + 1))
        ).Elif(phase == mix,
            If(round_no == 6,
                self.digest.eq(mixed[:256] ^ mixed[256:]),
                phase.eq(Mux(last, finish, load)), self.index.eq(self.index + 1)
            ).Else(round_no.eq(round_no + 1), message.eq(permuted), state.eq(mixed)))


def word_at(value, index):
    return Array(value[i:i+64] for i in range(0, len(value), 64))[index]


class StorageLink(LiteXModule):
    """The active binding stays fixed until the entire function drains."""

    def __init__(self, domain):
        self.control = ctrl = LinkControl()
        self.capture = rx = MacCapture()
        self.auth = auth = PacketHash()
        self.mac_local, self.mac_peer = Signal(48), Signal(48)
        self.session, self.attachment, self.key = Signal(64), Signal(64), Signal(256)
        self.minimum_generation, self.generation = Signal(64), Signal(64)
        self.online, self.fenced, self.timeout = ctrl.online, ctrl.fenced, Signal(32)
        self.tx_valid, self.tx_ready, self.tx_last = Signal(), Signal(), Signal()
        self.tx_data = Signal(64)
        self.rx_valid, self.rx_last = rx.valid, rx.last
        self.rx_data = Signal(64)
        self.stream_reset = Signal()

        file_frame = domain != b'TIDEBLK1'
        self.operation, self.address, self.length = Signal(64), Signal(64), Signal(18)
        self.serial, self.flush = Signal(160), Signal()
        self.sink_data, self.source_data = Signal(128), Signal(128)
        self.response = Signal(32)
        cold = ctrl.cold_reset
        self.result_id = command = Signal(64)
        self.result_bytes = length = Signal(18)
        sector, flush = Signal(64), Signal()
        writable = ctrl.kind == WRITE
        reading = ctrl.kind == READ
        self.sync += If(ctrl.first,
            command.eq(self.operation), sector.eq(self.address), length.eq(self.length),
            flush.eq(self.flush))
        self.comb += [
            ctrl.file_frame.eq(int(file_frame)), ctrl.count.eq(self.length[9:]),
            ctrl.configured.eq((self.session != 0) & (self.attachment != 0) & (self.key != 0) &
                               (self.generation != 0) & (self.mac_local != self.mac_peer) &
                               (self.timeout >= 512)),
        ]

        # Keep the request sector intact through retry, including while a
        # candidate response occupies the independent receive bank.
        idle, sign, send, verify = range(4)
        phase = Signal(2)
        cursor = Signal(7)
        position = Mux(phase == send, cursor, auth.index)
        request_tag, previous_tag, received_tag = (Signal(256) for _ in range(3))
        generation = Signal(64)
        tag_at = Mux(reading, 80, 16)
        rx_header = rx.position < 16
        rx_sector = (rx.position >= 16) & (rx.position < tag_at)
        tx_halves, rx_halves = [], []
        for high in range(2):
            for writing, halves in ((True, tx_halves), (False, rx_halves)):
                memory = Memory(64, 32)
                wp = memory.get_port(write_capable=True)
                rp = memory.get_port(async_read=True)
                self.specials += memory, wp, rp
                halves.append(rp.dat_r)
                if writing:
                    self.comb += [
                        wp.we.eq(ctrl.sink_ready & ctrl.put), wp.adr.eq(ctrl.beat),
                        wp.dat_w.eq(self.sink_data[64*high:64*high+64]),
                        rp.adr.eq((position - 16)[1:6]),
                    ]
                else:
                    self.comb += [
                        wp.we.eq(rx.store & rx_sector & (rx.position[0] == high)),
                        wp.adr.eq((rx.position - 16)[1:6]), wp.dat_w.eq(self.rx_data),
                        rp.adr.eq(Mux(phase == verify, (auth.index - 16)[1:6], ctrl.beat)),
                    ]
        self.comb += self.source_data.eq(Cat(*rx_halves))

        # Reconstruct the expected reply. The generation and the terminal
        # file response length must be covered by the same tag as the data.
        refused = Signal()

        def header(reply):
            dest, src = self.mac_peer, self.mac_local
            if reply:
                dest, src = src, dest
            refusal = refused if reply and not file_frame else C(0, 1)
            flags = Cat(C(int(reply), 1), ctrl.terminal & ~reading & ~refusal if reply else C(0, 1),
                        flush, refusal, C(0, 4))
            return Cat(dest, src, C(0xb588, 16), C(1, 8), C(2 if reply else 1, 8),
                       C(int.from_bytes(domain, 'little'), 64), self.session,
                       self.attachment, command, sector, length, C(0, 14), ctrl.ordinal,
                       C(0, 7), ctrl.kind, C(0, 5), flags,
                       request_tag if reply else previous_tag,
                       generation if reply else self.generation, self.serial,
                       self.response if reply and file_frame else C(0, 32))

        tx_header, reply_header = header(False), header(True)
        assert len(tx_header) == len(reply_header) == 1024
        tx_word = Mux(position < 16, word_at(tx_header, position[:4]),
                      Mux(position[0], tx_halves[1], tx_halves[0]))
        end = Mux(writable, 83, 19)
        self.comb += [
            self.tx_valid.eq(~cold & (phase == send)),
            self.tx_last.eq(cursor == end),
            self.tx_data.eq(Mux(cursor >= Mux(writable, 80, 16),
                                word_at(request_tag, cursor[:2]), tx_word)),
            ctrl.sent.eq(self.tx_valid & self.tx_ready & self.tx_last),
            ctrl.packet_idle.eq(phase == idle),
        ]
        timer = Signal(32)
        self.sync += If(~ctrl.listen, timer.eq(0)).Else(timer.eq(timer + 1))
        self.comb += ctrl.expired.eq(ctrl.listen & (timer >= self.timeout - 1))
        matched = Signal()
        expected = word_at(reply_header, rx.position[:4])
        # Every sector in a read must name the same pinned version. A write
        # prefix is only buffered; it cannot move the generation floor.
        version_ok = Mux((reading & (ctrl.ordinal != 0)) | (writable & ~ctrl.terminal),
                         self.rx_data == self.generation, self.rx_data >= self.generation)
        matches = Mux(rx.position == 12, version_ok, self.rx_data == expected)
        if file_frame:
            # File lanes share an immutable export generation. Only a
            # terminal upload acknowledgment may announce a reply length.
            announces = writable & ctrl.terminal
            matches = Mux(rx.position == 15,
                          (self.rx_data[:32] == expected[:32]) & (announces | (self.rx_data[32:] == 0)),
                          Mux(rx.position == 12, self.rx_data == self.generation, self.rx_data == expected))
            self.sync += If(rx.store & (rx.position == 15), self.response.eq(self.rx_data[32:]))
        else:
            # Byte 63 is the high lane of word 7. A terminal edit refusal
            # replaces STABLE with REFUSED; neither bit can be inferred.
            reject = self.rx_data[56:] == Cat(C(1, 1), C(0, 1), flush, C(1, 1), C(0, 4))
            normal = self.rx_data[56:] == Cat(C(1, 1), ctrl.terminal & ~reading, flush, C(0, 5))
            matches = Mux(rx.position == 7,
                          (self.rx_data[:56] == expected[:56]) &
                          (normal | (block_edit(ctrl.kind) & ctrl.terminal & reject)),
                          Mux(rx.position == 12, version_ok & (~refused | (self.rx_data == self.generation)),
                              self.rx_data == expected))
            self.sync += If(rx.store & (rx.position == 7), refused.eq(reject))
        self.comb += ctrl.refused.eq(refused if not file_frame else 0)
        self.comb += [
            # A local handoff must not turn a suffix of an old frame into
            # a new frame. Only the MAC bridge reset restarts framing.
            rx.cold_reset.eq(self.stream_reset), rx.listen.eq(ctrl.listen & ~ctrl.expired & (phase == idle)),
            rx.long_frame.eq(reading),
        ]
        self.sync += If(rx.store,
            If(rx_header,
                matched.eq(((rx.position == 0) | matched) & matches),
                If(rx.position == 12, generation.eq(self.rx_data))
            ).Elif(~rx_sector, received_tag.eq(Cat(received_tag[64:], self.rx_data))))

        verify_start = rx.complete & matched
        check_word = Mux(auth.index < 16, word_at(reply_header, auth.index[:4]),
                         Mux(auth.index[0], rx_halves[1], rx_halves[0]))
        discard = ctrl.abort_packet | ctrl.expired
        self.comb += [
            auth.clear.eq(cold | discard), auth.start.eq(ctrl.launch | verify_start),
            auth.key.eq(self.key), auth.long_frame.eq(Mux(phase == sign, writable, reading)),
            auth.word.eq(Mux(phase == sign, tx_word, check_word)),
            ctrl.accepted.eq((phase == verify) & auth.done & (received_tag == auth.digest)),
        ]
        # Once the bridge sees valid, finish the frame even across FLR. No new
        # command can replace its data. A lost link fences the attachment.
        self.sync += If(cold,
            phase.eq(idle), self.generation.eq(self.minimum_generation)
        ).Elif(phase == send,
            If(self.tx_ready, cursor.eq(cursor + 1), If(self.tx_last, phase.eq(idle)))
        ).Elif(discard, phase.eq(idle))\
        .Elif(ctrl.launch, phase.eq(sign))\
        .Elif((phase == sign) & auth.done,
            request_tag.eq(auth.digest), cursor.eq(0), phase.eq(send)
        ).Elif(verify_start, phase.eq(verify))\
        .Elif((phase == verify) & auth.done,
            phase.eq(idle), If(ctrl.accepted, self.generation.eq(generation)))
        self.sync += If(ctrl.first, previous_tag.eq(0))\
            .Elif(ctrl.next_sector, previous_tag.eq(request_tag))

    def connect_volume(self, volume, staging, negotiated):
        ctrl, blk = self.control, volume.control
        self.comb += [
            ctrl.cold_reset.eq(blk.cold_reset), ctrl.cancel.eq(blk.cancel), ctrl.op.eq(blk.op),
            self.flush.eq(negotiated), self.serial.eq(volume.serial),
            self.operation.eq(blk.command_id), self.address.eq(volume.sector), self.length.eq(blk.length),
            ctrl.request.eq(staging.route.offer), staging.command_ready.eq(ctrl.admit),
            staging.storage_idle.eq(ctrl.idle), self.sink_data.eq(staging.sink_data),
            ctrl.put.eq(staging.sink_valid), staging.sink_ready.eq(ctrl.sink_ready),
            ctrl.take.eq(staging.source_ready), staging.source_valid.eq(ctrl.source_valid),
            staging.source_data.eq(self.source_data), ctrl.result_ready.eq(staging.route.receive),
            staging.result_valid.eq(ctrl.result_valid), staging.result_id.eq(self.result_id),
            staging.result_bytes.eq(self.result_bytes), staging.result_ok.eq(ctrl.success),
            staging.result_stable.eq(ctrl.success & (ctrl.kind != READ)),
        ]
