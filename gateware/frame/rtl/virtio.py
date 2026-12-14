# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Modern virtio PCI functions behind a decoded endpoint BAR."""

from litex.gen import LiteXModule
from migen import C, Case, Cat, ClockDomainsRenamer, If, Mux, Signal

from block import BlockService, DISCARD_ALIGN, RANGE_MAX_SECTORS, StagedVolume
from files import FileService
from file_link import FileLink
from link import Attachment, StorageLink
from mac import MacBridge
from management import Management
from pcie import PcieBridge
from virtqueue import BlockSpan, SplitQueue, table_ranges


# Require VERSION_1, ACCESS_PLATFORM and ORDER_PLATFORM on a physical bus.
PLATFORM = 0x13


class FunctionState(LiteXModule):
    """One reset domain. Status zero is a release of the old mapping."""

    def __init__(self):
        self.cold_reset, self.flr = Signal(), Signal()
        self.status_write, self.value, self.status = Signal(), Signal(8), Signal(8)
        self.supported, self.configured, self.drained = Signal(), Signal(), Signal()
        self.fault, self.read_isr, self.completion = Signal(), Signal(), Signal()
        self.run, self.draining, self.clear, self.isr = Signal(), Signal(), Signal(), Signal(2)
        reset = self.flr | (self.status_write & (self.value == 0)) | self.draining
        failed = self.status_write & self.value[7]
        running = self.status == 15
        self.comb += [
            self.clear.eq(self.cold_reset | (reset & self.drained)),
            self.run.eq(running & ~self.cold_reset & ~reset & ~self.fault & ~failed),
        ]
        # A simultaneous completion must survive an ISR read. A DMA fault
        # needs a configuration interrupt, not a fabricated queue completion.
        self.sync += [
            If(self.read_isr, self.isr.eq(0)),
            If(self.clear,
                self.status.eq(0), self.isr.eq(0), self.draining.eq(0)
            ).Elif(reset,
                self.draining.eq(1), self.isr.eq(0)
            ).Elif(running & self.fault,
                self.status.eq(0x4f), self.isr[1].eq(1)
            ).Elif(failed,
                self.status[7].eq(1)
            ).Else(
                If(self.completion & running, self.isr[0].eq(1)),
                If(self.status_write,
                    Case(self.status, {
                        0: If(self.value == 1, self.status.eq(1)),
                        1: If(self.value == 3, self.status.eq(3)),
                        3: If((self.value == 11) & self.supported, self.status.eq(11)),
                        11: If((self.value == 15) & self.configured, self.status.eq(15)),
                    })),
            ),
        ]


class RingRegisters:
    """Immutable from queue_enable until the entire function drains."""

    def __init__(self):
        self.enabled, self.size = Signal(), Signal(16)
        self.desc, self.avail, self.used = Signal(64), Signal(64), Signal(64)

    def ranges(self):
        return table_ranges(self.desc, self.avail, self.used, self.size[:8])


class VirtioFunction(LiteXModule):
    """One modern PCI function. All BAR addresses name aligned dwords."""

    def __init__(self, block):
        self.control = ctrl = FunctionState()
        self.base, self.limit = Signal(64), Signal(64)
        self.valid, self.write = Signal(), Signal()
        self.address, self.enable = Signal(12), Signal(4)
        self.data, self.result = Signal(32), Signal(32)
        self.irq, self.reset_done = Signal(), Signal()
        self.queues = []
        regs = [RingRegisters() for _ in range(1 if block else 2)]
        device_select, driver_select, select = Signal(32), Signal(32), Signal(16)
        features, platform = Signal(32), Signal(32)
        # Bound segment count and size. FLUSH is optional:
        # the service still owes stable writes when the driver declines it.
        # Access belongs to the installed grant, not the driver's feature mask.
        if block:
            self.read_only, self.single_block = Signal(), Signal()
            range_ops = ~self.read_only & ~self.single_block
            required = 6 | Mux(self.read_only, 1 << 5, 0) | Mux(self.single_block, 1 << 6, 0)
            offered = required | 0x200 | Mux(range_ops, (1 << 13) | (1 << 14), 0)
        else:
            required = offered = C(0, 32)
        address, data = self.address, self.data
        lo = data[:16]
        self.bound = Signal()
        write = self.bound & self.valid & self.write & ~ctrl.draining
        word = write & (self.enable == 15)
        half = write & (self.enable == 3)
        self.comb += [
            ctrl.status_write.eq(write & (address == 0x14) & (self.enable == 1)),
            ctrl.value.eq(data[:8]),
            ctrl.supported.eq((platform == PLATFORM) & ((features & ~offered) == 0) &
                              ((features & required) == required)),
            ctrl.read_isr.eq(self.valid & ~self.write & (address == 0x200) & self.enable[0]),
            self.irq.eq(ctrl.isr != 0), self.reset_done.eq(ctrl.clear & ~ctrl.cold_reset),
        ]
        self.sync += If(ctrl.clear,
            device_select.eq(0), driver_select.eq(0), select.eq(0), features.eq(0), platform.eq(0)
        ).Else(
            If(word & (address == 0), device_select.eq(data)),
            If(word & (address == 8), driver_select.eq(data)),
            If(word & (address == 12) & (ctrl.status == 3),
                If(driver_select == 0, features.eq(data)).Elif(driver_select == 1, platform.eq(data))),
            If(write & (address == 0x14) & (self.enable == 12), select.eq(data[16:])),
        )
        read = {
            0: device_select, 4: Mux(device_select == 0, offered, Mux(device_select == 1, PLATFORM, 0)),
            8: driver_select, 12: Mux(driver_select == 0, features, Mux(driver_select == 1, platform, 0)),
            0x10: 0xffff | (len(regs) << 16), 0x14: Cat(ctrl.status, C(0, 8), select),
            0x200: ctrl.isr,
        }
        if block:
            self.sectors = Signal(64)
            self.flush_negotiated = Signal()
            self.discard_negotiated = Signal()
            self.zeroes_negotiated = Signal()
            self.comb += [self.flush_negotiated.eq(features[9] & ctrl.run),
                          self.discard_negotiated.eq(features[13] & ctrl.run & range_ops),
                          self.zeroes_negotiated.eq(features[14] & ctrl.run & range_ops)]
            read.update({0x300: self.sectors[:32], 0x304: self.sectors[32:],
                         0x308: BlockSpan.SIZE_MAX, 0x30c: Mux(self.single_block, 1, BlockSpan.SEG_MAX),
                         0x314: Mux(self.single_block, 4096, 0),
                         0x324: RANGE_MAX_SECTORS, 0x328: 1, 0x32c: DISCARD_ALIGN,
                         0x330: RANGE_MAX_SECTORS, 0x334: 1, 0x338: 1})
        else:
            self.mount_tag = Signal(36*8)
            for i in range(9):
                read[0x300 + 4*i] = self.mount_tag[32*i:32*(i+1)]
            read[0x324] = 1  # One ordinary request queue.

        self.quarantine = Signal()
        configured, drained = ~self.quarantine, ~self.quarantine
        failed, completion = self.quarantine, C(0, 1)
        for number, r in enumerate(regs):
            protected = [] if block else regs[1 - number].ranges()
            q = SplitQueue(protected)
            self.submodules += q
            self.queues.append(q)
            configured = configured & r.enabled
            drained = drained & q.stopped & q.service_idle
            failed = failed | q.fault
            completion = completion | q.interrupt
            selected = select == number
            pending = Signal()
            kick = (half & (address == 0x100 + 4 * number) & (lo == number) & ctrl.run)
            self.comb += [
                q.cold_reset.eq(ctrl.cold_reset), q.stop.eq(~ctrl.run),
                q.bind_valid.eq(ctrl.run & q.stopped), q.block.eq(int(block)),
                q.single_block.eq(self.single_block if block else 0),
                q.hiprio.eq(int(not block and number == 0)),
                q.base.eq(self.base), q.limit.eq(self.limit), q.start_cursor.eq(0),
                q.desc.eq(r.desc), q.avail.eq(r.avail), q.used.eq(r.used), q.slots.eq(r.size[:8]),
                q.poll.eq(pending & q.ready),
            ]
            # A kick can race a poll. Revisit the ring after every publication
            # to service all heads covered by one notification.
            self.sync += If(ctrl.clear, pending.eq(0)).Elif(kick | q.published,
                pending.eq(1)).Elif(q.poll, pending.eq(0))
            fields = {0x18: Cat(r.size, C(0xffff, 16)), 0x1c: r.enabled | (number << 16)}
            valid_size = (lo > 0) & (lo <= 64) & ((lo & (lo - 1)) == 0)
            writes = [If(half & (address == 0x18), r.size.eq(Mux(valid_size, lo, 0))),
                      If(half & (address == 0x1c) & (lo == 1) & (r.size != 0), r.enabled.eq(1))]
            for i, pointer in enumerate((r.desc, r.avail, r.used)):
                for halfword in range(2):
                    off = 0x20 + 8 * i + 4 * halfword
                    bits = pointer[32 * halfword:32 * (halfword + 1)]
                    fields[off] = bits
                    writes.append(If(word & (address == off), bits.eq(data)))
            self.sync += If(ctrl.clear,
                r.enabled.eq(0), r.size.eq(64), r.desc.eq(0), r.avail.eq(0), r.used.eq(0)
            ).Elif(selected & (ctrl.status == 11) & ~r.enabled, *writes)
            for offset, value in fields.items():
                read[offset] = Mux(selected, value, read.get(offset, 0))
        self.comb += [
            ctrl.configured.eq(configured), ctrl.drained.eq(drained),
            ctrl.fault.eq(failed), ctrl.completion.eq(completion),
            Case(address, {a: self.result.eq(v) for a, v in read.items()}),
        ]


class DdrLayout(LiteXModule):
    """Disjoint queue reservations inside one aligned MiB of DDR."""

    def __init__(self):
        self.region = Signal(9)
        self.hip, self.fs, self.blk = Signal(11), Signal(11), Signal(12)
        self.comb += [self.hip.eq(Cat(C(0, 2), self.region)),
                      self.fs.eq(Cat(C(1, 2), self.region)),
                      self.blk.eq(Cat(C(7, 3), self.region))]


class VirtioCard(LiteXModule):
    """Function 0: one block queue. Function 1: hiprio and file requests."""

    def __init__(self):
        self.cold_reset = Signal()
        self.blk = blk = VirtioFunction(True)
        self.fs = fs = VirtioFunction(False)
        self.flush_negotiated = blk.flush_negotiated
        self.host = host = PcieBridge(self.cold_reset, blk, fs)
        for field in ('pcie_reset', 'bar_valid', 'bar_ready', 'bar_function', 'bar_write',
                      'bar_address', 'bar_enable', 'bar_data', 'bar_result', 'bar_reply_valid',
                      'bar_reply_ready', 'blk_flr', 'fs_flr', 'blk_reset_done', 'fs_reset_done',
                      'blk_irq', 'fs_irq'):
            setattr(self, field, getattr(host, field))
        for field in ('dma_valid', 'dma_ready', 'dma_write', 'dma_address', 'dma_be', 'dma_data',
                      'dma_function', 'dma_tag', 'cpl_valid', 'cpl_function', 'cpl_tag',
                      'cpl_failed', 'cpl_data', 'blk_quarantine', 'fs_quarantine'):
            setattr(self, field, getattr(host.requester, field))
        self.layout = layout = DdrLayout()
        stores, services = [], []
        for number, (prefix, queue) in enumerate(zip(('hip', 'fs'), fs.queues)):
            q = FileService(queue, number == 0)
            self.submodules += q
            self.comb += q.store.extent.eq((layout.hip, layout.fs)[number])
            stores.append((prefix + '_ddr_', q.store))
            services.append(q)
        self.net_owner = net = Attachment()
        self.file_owner = file = Attachment()
        self.file_link = files = FileLink(self.cold_reset | file.install, *services)
        # A file storage fence still allows queue completion with EIO.
        # PCIe/DMA faults continue to stop the function and require reset.
        self.volume = volume = BlockService(
            blk.queues[0], blk.sectors, blk.read_only, blk.single_block, self.flush_negotiated,
            blk.discard_negotiated, blk.zeroes_negotiated, net.install)
        self.staging = staging = StagedVolume(volume)
        self.link = link = StorageLink(b'TIDEBLK1')
        link.connect_volume(volume, staging, self.flush_negotiated)
        self.manager = manager = Management()
        self.bus = manager.bus
        self.comb += manager.cold_reset.eq(self.cold_reset)
        manager.connect(layout.region, blk.sectors, volume.serial, blk, fs, net, file, link.fenced, files.fenced)
        for prefix, f, owner, port in (('net_', blk, net, link), ('file_', fs, file, files)):
            ctrl = f.control
            self.comb += [
                owner.cold_reset.eq(self.cold_reset), owner.drained.eq(ctrl.drained),
                owner.quiet.eq((ctrl.status == 0) & ~ctrl.draining & ~ctrl.flr & ~f.valid),
                f.bound.eq(owner.bound), owner.generation.eq(port.generation),
                port.session.eq(owner.current), port.key.eq(owner.active_key),
                port.minimum_generation.eq(Mux(self.cold_reset, 0, owner.minimum_generation)),
                port.stream_reset.eq(self.cold_reset), port.online.eq(owner.online & owner.bound),
            ]
            for field in ('mac_local', 'mac_peer', 'attachment', 'timeout'):
                self.comb += getattr(port, field).eq(getattr(owner, field))
            setattr(self, prefix + 'online', owner.online)
            setattr(self, prefix + 'fenced', port.fenced)
            domains = {d: prefix + d for d in ('tx', 'rx')}
            mac = ClockDomainsRenamer(domains)(MacBridge())
            self.submodules += mac
            self.comb += [
                mac.cold_reset.eq(self.cold_reset), mac.sink_valid.eq(port.tx_valid),
                mac.sink_last.eq(port.tx_last), mac.sink_data.eq(port.tx_data),
                port.tx_ready.eq(mac.sink_ready), port.rx_valid.eq(mac.source_valid),
                port.rx_last.eq(mac.source_last), port.rx_data.eq(mac.source_data),
            ]
            for field in ('tx_reset', 'tx_valid', 'tx_ready', 'tx_last', 'tx_keep', 'tx_data',
                          'rx_reset', 'rx_valid', 'rx_last', 'rx_good', 'rx_keep', 'rx_data', 'rx_drop'):
                setattr(self, prefix + field, getattr(mac, field))
        self.comb += staging.store.extent.eq(layout.blk)
        stores.append(('ddr_', staging.store))
        self._ddr_clients = tuple(store.dram for _, store in stores)
        for prefix, store in stores:
            for field in ('cmd_valid', 'cmd_ready', 'cmd_we', 'cmd_addr',
                          'wdata_valid', 'wdata_ready', 'wdata_data', 'wdata_we',
                          'rdata_valid', 'rdata_ready', 'rdata_data'):
                setattr(self, prefix + field, getattr(store, field))

    def connect_ddr(self, crossbar):
        """Bind once before finalization. Do not silently drop high address bits."""
        if not self._ddr_clients:
            raise ValueError('TideFS DDR ports already connected')
        for client in self._ddr_clients:
            # The standard crossbar converts width and counts addresses in
            # the requested 32-byte words, not in the controller's beats.
            port = crossbar.get_port(mode='both', data_width=client.data_width, clock_domain='sys')
            if (port.address_width < client.address_width or port.data_width != client.data_width
                    or port.clock_domain != 'sys'):
                raise ValueError('TideFS requires at least 24-bit word addresses and 256-bit sys data')
            # A store can stop after one command. Don't wait for the other
            # half of a wider beat before handing back DDR data or demand.
            self.comb += [client.cmd.last.eq(1), *client.connect(port)]
        self._ddr_clients = ()
