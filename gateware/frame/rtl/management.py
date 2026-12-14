# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One trusted, word-addressed LiteX Wishbone slave. No guest access."""

from litex.gen import LiteXModule
from litex.soc.interconnect import wishbone
from migen import Case, Cat, If, Mux, Signal


class Management(LiteXModule):
    """The next word address encodes both progress and the selected owner."""

    def __init__(self):
        self.bus = bus = wishbone.Interface(data_width=32, adr_width=7, addressing='word')
        self.cold_reset, self.waiting, self.locked, self.valid_map = (Signal() for _ in range(4))
        self.resources, self.grant, self.cursor = Signal(30*32), Signal(14*32), Signal(7)
        self.tag_words, self.mount_tag = Signal(36*8), Signal(36*8)
        self.status, self.net_generation, self.file_generation = Signal(8), Signal(64), Signal(64)
        self.net_load, self.file_load, self.net_retire, self.file_retire = (Signal() for _ in range(4))
        self.net_read_only = Signal(reset=1)
        self.net_single_block = Signal()
        self.net_installed, self.file_installed = Signal(), Signal()
        self.net_removed, self.file_removed = Signal(), Signal()

        # Wait one edge. The manager holds the bus through ACK or ERR.
        # Never act on an abandoned request or on an unselected address.
        addr, cursor, locked = bus.adr, self.cursor, self.locked
        request = bus.cyc & bus.stb & ~self.cold_reset
        fire = self.waiting & request
        full = fire & (bus.sel == 15) & (bus.cti == 0) & (bus.bte == 0)
        write = full & bus.we
        boot = write & ~locked & (addr == cursor) & (addr < 30)
        naming = write & ~locked & (addr == cursor) & (addr >= 64) & (addr <= 72)
        # A nonempty ASCII prefix with no spaces or embedded NUL. Once
        # a byte is zero its successor must be zero too, across words.
        tag_ok = self.tag_words[:8] != 0
        for i in range(36):
            byte = self.tag_words[8*i:8*(i+1)]
            tag_ok = tag_ok & ((byte == 0) | ((byte >= 33) & (byte <= 126)))
            if i:
                tag_ok = tag_ok & ((byte == 0) | (self.tag_words[8*(i-1):8*i] != 0))
        self.comb += self.mount_tag.eq(Mux(locked, self.tag_words, 0))
        # linux_block_sectors: one or more complete 4 KiB blocks and an
        # end-of-device byte offset representable by signed 64-bit Linux.
        def size_ok(count):
            return (count != 0) & (count[:3] == 0) & (count[54:] == 0)

        sectors, proposed = self.resources[32:96], self.grant[384:448]
        seal = (write & ~locked & (addr == 30) & (cursor == 73) & (bus.dat_w == 1) &
                self.valid_map & size_ok(sectors) & tag_ok)
        cancel = write & (addr == 31) & (bus.dat_w == 0)
        stage = (write & locked & (addr[5:] == 1) & (addr[:4] < Mux(addr[4], 12, 14)) &
                 Mux(cursor == 0, addr[:4] == 0, addr == cursor))
        # Generation zero marks the initial grant, which must match the
        # boot map exactly. A retired link retains its last accepted root.
        growth = ((proposed > sectors) & (self.net_generation != 0) &
                  (self.grant[64:128] > self.net_generation))
        command = write & locked & (bus.dat_w == 1)
        read_only = write & locked & (bus.dat_w == 2)
        single_block = write & locked & (bus.dat_w == 3)
        read = full & ~bus.we & ((addr == 31) | ((addr[5:] == 1) & (addr[:4] >= 14)))
        self.comb += [
            self.net_load.eq((command | read_only | single_block) & (addr == 46) & (cursor == 46) &
                             size_ok(proposed) & ((proposed == sectors) | growth)),
            self.file_load.eq(command & (addr == 60) & (cursor == 60)),
            self.net_retire.eq(command & (addr == 47) & (cursor == 0)),
            self.file_retire.eq(command & (addr == 61) & (cursor == 0)),
            bus.ack.eq(read | boot | naming | seal | cancel | stage |
                       (self.net_load & self.net_installed) | (self.file_load & self.file_installed) |
                       (self.net_retire & self.net_removed) | (self.file_retire & self.file_removed)),
            bus.err.eq(fire & ~bus.ack),
            If(read, Case(addr, {
                31: bus.dat_r.eq(Cat(locked, self.status)),
                46: bus.dat_r.eq(self.net_generation[:32]), 47: bus.dat_r.eq(self.net_generation[32:]),
                62: bus.dat_r.eq(self.file_generation[:32]), 63: bus.dat_r.eq(self.file_generation[32:]),
            })),
        ]
        self.sync += [
            self.waiting.eq(request & ~self.waiting),
            If(self.cold_reset | (self.net_retire & self.net_removed),
                self.net_read_only.eq(1), self.net_single_block.eq(0)
            ).Elif(self.net_load & self.net_installed,
                self.net_read_only.eq(read_only), self.net_single_block.eq(single_block)),
            If(self.cold_reset, locked.eq(0)).Elif(seal, locked.eq(1)),
            If(self.cold_reset, cursor.eq(0))
                .Elif(boot & (addr == 29), cursor.eq(64))
                .Elif(boot | naming | stage, cursor.eq(addr + 1))
                .Elif(fire & ~read, cursor.eq(0)),
        ]
        # Never multiplex these banks onto the read bus. A rejected
        # command consumes the staged grant just like a successful one.
        for bank, store, index, clear in (
                (self.resources, boot, addr, self.cold_reset),
                (self.tag_words, naming, addr[:4], self.cold_reset),
                (self.grant, stage, addr[:4], self.cold_reset | (fire & ~read & ~stage))):
            for i in range(len(bank)//32):
                word = bank[32*i:32*i+32]
                self.sync += If(clear, word.eq(0)).Elif(store & (index == i), word.eq(bus.dat_w))
        # Both the BAR and the range checker use this pair. Neither sees
        # a staged capacity, even if the manager is interrupted mid-grant.
        self.sync += If(self.net_load & self.net_installed, sectors.eq(proposed))

    def connect(self, region, sectors, serial, blk, fs, net, file, net_fenced, file_fenced):
        def words(first, count=1):
            return self.resources[32*first:32*(first+count)]

        self.comb += [
            region.eq(words(0)[:9]), sectors.eq(Mux(self.locked, words(1, 2), 0)),
            serial.eq(words(3, 5)), blk.read_only.eq(self.net_read_only),
            blk.single_block.eq(self.net_single_block),
            fs.mount_tag.eq(self.mount_tag),
            self.status.eq(Cat(net.bound, file.bound, net_fenced, file_fenced,
                               blk.quarantine, fs.quarantine, net.online, file.online)),
        ]
        valid = words(0) < 512
        for prefix, function, owner, aperture, link in (
                ('net_', blk, net, 8, 16), ('file_', fs, file, 12, 23)):
            local, peer = words(link, 2), words(link+2, 2)
            self.comb += [
                function.base.eq(words(aperture, 2)), function.limit.eq(words(aperture+2, 2)),
                owner.mac_local.eq(local[:48]), owner.mac_peer.eq(peer[:48]),
                owner.attachment.eq(words(link+4, 2)), owner.timeout.eq(words(link+6)),
                Cat(owner.session, owner.minimum_generation, owner.key).eq(self.grant[:384]),
                owner.load.eq(getattr(self, prefix+'load')), owner.retire.eq(getattr(self, prefix+'retire')),
                getattr(self, prefix+'installed').eq(owner.install), getattr(self, prefix+'removed').eq(owner.remove),
                getattr(self, prefix+'generation').eq(owner.generation),
            ]
            valid = (valid & (function.limit > function.base) & (function.base[:12] == 0) &
                     (function.limit[:12] == 0) & (local[48:] == 0) & (peer[48:] == 0) &
                     (local != peer) & (local != 0) & (peer != 0) & ~local[0] & ~peer[0] &
                     (owner.attachment != 0) & (owner.timeout >= 512))
        self.comb += self.valid_map.eq(valid)
