# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""LiteX datapath for one canonical 4096-byte frame. Low byte first."""

from litex.gen import LiteXModule
from migen import C, Case, Cat, If, Mux, Signal


IV = C(0x5be0cd191f83d9ab9b05688c510e527fa54ff53a3c6ef372bb67ae856a09e667, 256)
PERMUTATION = (2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8)


def wire(module, value, width=None):
    """Share a combinational result, truncating modular sums at the wire."""
    result = Signal(len(value) if width is None else width)
    module.comb += result.eq(value)
    return result


def rotate(word, n):
    return Cat(word[n:], word[:n])


def one_round(module, state, message):
    v = [state[i:i+32] for i in range(0, 512, 32)]
    m = [message[i:i+32] for i in range(0, 512, 32)]
    for layer in range(2):
        for lane in range(4):
            # Columns, then diagonals. G consumes two consecutive message words.
            indices = [4*row + (lane + layer*row) % 4 for row in range(4)]
            a, b, c, d = (v[i] for i in indices)
            for half, (rd, rb) in enumerate(((16, 12), (8, 7))):
                a = wire(module, a + b + m[8*layer + 2*lane + half], 32)
                d = wire(module, rotate(d ^ a, rd))
                c = wire(module, c + d, 32)
                b = wire(module, rotate(b ^ c, rb))
            for i, word in zip(indices, (a, b, c, d)):
                v[i] = word
    return Cat(*v), Cat(*(m[i] for i in PERMUTATION))


class FrameHash(LiteXModule):
    """Exchange: synchronous reset, start, 128 accepted beats, held digest."""

    def __init__(self):
        self.command = cmd = Signal(260)
        self.offer = Signal(259)
        idle, low, high, mix, held = range(5)
        leaf, parent, root = range(3)
        phase, round_no = Signal(3), Signal(3)
        chunk, node, block = Signal(2), Signal(2), Signal(4)
        first_half, cv, sibling, left = (Signal(256) for _ in range(4))
        message, state = Signal(512), Signal(512)
        mixed, permuted = one_round(self, state, message)
        folded = wire(self, mixed[:256] ^ mixed[256:])
        first, last = block == 0, block == 15
        start_root = (node == parent) & (chunk == 3)
        merge = start_root | ((node == leaf) & last & chunk[0])

        def seed(value, count, flags):
            return Cat(value, IV[:128], count, C(0, 64 - len(count)),
                       C(64, 32), flags, C(0, 32 - len(flags)))

        self.comb += self.offer.eq(Cat(Mux(phase == held, cv, 0), phase == held,
                                      (phase == low) | (phase == high), phase == idle))
        self.sync += If(cmd[259], phase.eq(idle)).Else(Case(phase, {
            idle: If(cmd[258], chunk.eq(0), block.eq(0), phase.eq(low)),
            low: If(cmd[257], first_half.eq(cmd[:256]), phase.eq(high)),
            high: If(cmd[257],
                message.eq(Cat(first_half, cmd[:256])),
                state.eq(seed(Mux(first, IV, cv), chunk, Cat(first, last))),
                round_no.eq(0), node.eq(leaf), phase.eq(mix)),
            mix: If(round_no != 6,
                state.eq(mixed), message.eq(permuted), round_no.eq(round_no + 1)
            ).Elif(node == root,
                cv.eq(folded), phase.eq(held)
            ).Elif(merge,
                # The final parent combines the saved left tree with the right one.
                message.eq(Cat(Mux(start_root, left, sibling), folded)),
                state.eq(seed(IV, C(0, 1), Mux(start_root, 12, 4))),
                node.eq(Mux(start_root, root, parent)), round_no.eq(0),
                If(~start_root, block.eq(0))
            ).Elif(node == parent,
                left.eq(folded), chunk.eq(2), phase.eq(low)
            ).Elif(~last,
                cv.eq(folded), block.eq(block + 1), phase.eq(low)
            ).Else(
                sibling.eq(folded), chunk.eq(chunk + 1), block.eq(0), phase.eq(low)),
            held: If(cmd[256], phase.eq(idle)),
            'default': phase.eq(idle),
        }))


class FrameCheck(LiteXModule):
    def __init__(self):
        self.beat = Signal(256)
        self.beat_index = Signal(7)
        self.kind_id = Signal(16)
        self.payload_len = Signal(32)
        self.object_id = Signal(128)
        self.version_id = Signal(64)
        self.ordinal_id = Signal(64)
        self.dataset_id = Signal(128)
        self.seen_header, self.seen_padding = Signal(), Signal()
        self.received = Signal(32)
        self.expected_hash, self.actual_hash = Signal(256), Signal(256)
        self.hash_done = Signal()
        self.header_error, self.padding_error = Signal(), Signal()
        self.verdict = Signal(3)

        domain = int.from_bytes(b'TIDEFRM\0', 'little')
        first = Cat(C(domain, 64), C(1, 16), self.kind_id, self.payload_len, self.object_id)
        second = Cat(self.version_id, self.ordinal_id, self.dataset_id)
        # Match the model's u32 end offset even for a rejected oversized length.
        end = wire(self, self.payload_len + 64, 32)
        padding = [((Cat(C(i, 5), self.beat_index) >= end) & (self.beat[8*i:8*i+8] != 0))
                   for i in range(32)]
        self.comb += [
            self.header_error.eq(self.seen_header |
                ((self.beat_index == 0) & (self.beat != first)) |
                ((self.beat_index == 1) & (self.beat != second))),
            self.padding_error.eq(self.seen_padding | (Cat(*padding) != 0)),
            If(self.received != 4096, self.verdict.eq(1))
            .Elif(self.payload_len > 4032, self.verdict.eq(2))
            .Elif(self.seen_header | ((self.kind_id != 1) & (self.kind_id != 2)),
                  self.verdict.eq(3))
            .Elif(self.seen_padding, self.verdict.eq(4))
            .Elif(~self.hash_done, self.verdict.eq(6))
            .Elif(self.actual_hash != self.expected_hash, self.verdict.eq(5))
            .Else(self.verdict.eq(0)),
        ]


class FrameVerify(LiteXModule):
    """One captured identity. Only its exact receipt can certify a matching frame."""

    def __init__(self):
        self.sample = s = Signal(1726)
        self.offer = Signal(455)
        self.receipt_take = Signal()
        self.engine = engine = FrameHash()
        self.check = check = FrameCheck()
        captured = Signal(945)
        tag, join = captured[688:816], captured[816]
        ticket, binding = captured[817:881], captured[881:]
        expected = captured[432:688]
        beats = Signal(8)
        bad_header, bad_padding, bad_size = Signal(), Signal(), Signal()
        refused, aborted, seen = Signal(), Signal(), Signal()
        stopped = wire(self, bad_size | refused | aborted)
        idle = wire(self, ~stopped & engine.offer[258])
        ready = wire(self, ~stopped & engine.offer[257])
        hashed = wire(self, ~stopped & engine.offer[256])
        self.comb += [
            check.beat.eq(s[:256]), check.beat_index.eq(beats[:7]),
            check.kind_id.eq(captured[:16]), check.payload_len.eq(captured[16:48]),
            check.object_id.eq(captured[48:176]), check.version_id.eq(captured[176:240]),
            check.ordinal_id.eq(captured[240:304]), check.dataset_id.eq(captured[304:432]),
            check.seen_header.eq(bad_header), check.seen_padding.eq(bad_padding),
            check.received.eq(Cat(C(0, 5), beats)), check.expected_hash.eq(expected),
            check.actual_hash.eq(engine.offer[:256]), check.hash_done.eq(hashed),
        ]
        stable = wire(self, hashed & (check.verdict == 0) & join & seen)
        held = wire(self, stopped | stable | (hashed & (~join | (check.verdict != 0))))
        code = Mux(aborted, 7, Mux(refused, 6, Mux(bad_size, 1, Mux(held, check.verdict, 6))))
        self.comb += self.offer.eq(Cat(
            Mux(held & (hashed | aborted), engine.offer[:256], 0), code,
            Mux(held, tag, 0), held, ready, idle, stable, Mux(held & join, ticket, 0)))

        admit, accept = idle & s[258], ready & s[257]
        incoming = s[955:1083]
        refuse = admit & (((s[1084:1148] == 0) == s[1083]) |
            (s[1083] & ((s[1148:1212] == 0) | (incoming[:64] == 0) | (incoming[64:] == 0))))
        wrong = beats[7] | (s[261:267] != 32) | (s[260] != (beats == 127))
        pending = ~idle & ~held
        abort = pending & s[1725] & (incoming == tag)
        discard = s[259] | (held & s[256])
        stop = abort | refuse | (accept & wrong)
        receipt = Cat(tag, ticket, binding, expected)
        self.comb += self.receipt_take.eq(~s[259] & pending & ~stop & join & ~seen &
                                          s[1212] & (s[1213:1725] == receipt))
        # If abort follows completion of hashing, the engine holds the digest
        # until discard. A partial computation, in contrast, must be cancelled.
        reset_hash = discard | (stop & ~hashed)
        self.comb += engine.command.eq(Cat(s[:256], C(0, 1), accept, admit, reset_hash))
        self.sync += If(discard,
            bad_size.eq(0), refused.eq(0), aborted.eq(0), seen.eq(0)
        ).Elif(~held,
            If(admit,
                captured.eq(s[267:1212]), beats.eq(0), bad_header.eq(0),
                bad_padding.eq(0), seen.eq(0)
            ).Elif(self.receipt_take, seen.eq(1)),
            If(abort, aborted.eq(1))
            .Elif(refuse, refused.eq(1))
            .Elif(accept & wrong, bad_size.eq(1))
            .Elif(accept,
                beats.eq(beats + 1), bad_header.eq(check.header_error),
                bad_padding.eq(check.padding_error)),
        )
