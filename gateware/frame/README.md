# Canonical frame checker

LiteX is the only hardware source. [FrameHash, FrameCheck and FrameVerify](rtl/frame.py)
feed the [Join slot](rtl/join.py), with [queue registers and tagged staging
reads](rtl/ports.py). Generate Verilog into a scratch directory with
[build.py](rtl/build.py). The SystemVerilog files are testbenches. The
Rocq and Kôika definitions are independent specifications, not another
way to build the device. Their proofs do not cover the Python implementation.

From the repository root, install the pinned Python dependencies in a
virtual environment outside the checkout. Use that environment for all
commands below. For example, with Python 3.12:

```sh
python3 -m venv "$HOME/.venvs/tidefs-gateware"
. "$HOME/.venvs/tidefs-gateware/bin/activate"
python3 -m pip install -r gateware/requirements.txt
```

`FrameCheck.v` contains three combinational Kôika circuits: `header_error`,
`padding_error` and `verdict`. On each accepted 256-bit beat, the caller feeds
back the first two outputs as sticky errors. Byte 0 occupies bits 7:0. The
first two beats must match the independent manifest header exactly. On later
beats, a nonzero byte at or beyond `64 + payload_len` sets the padding error.
Lengths above 4032 fail independently of the padding calculation.

After the final beat, the caller evaluates `verdict` with the **updated**
flags. In priority order its codes are 1 (wrong received size), 2 (payload
too large), 3 (header or kind), 4 (noncanonical padding), 6 (hash not ready),
5 (digest mismatch), and 0 (matched). These are internal datapath codes,
not completion descriptors. Code 0 does not certify storage or durability.

## Standalone frame-check RTL

`FrameCheck` has no clock: the caller holds the beat index and sticky
flags and supplies both digests. The hash engine, receipt latch and storage
adapter are outside this module. To simulate it from the repository root,
put Icarus Verilog (`iverilog` and `vvp`) on `PATH` and run:

```sh
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cargo run --quiet --locked -p tidefs-canonical-frame --example circuit_vectors > "$scratch/vectors.v" &&
  python3 -B gateware/frame/rtl/replay.py "$scratch/vectors.v"
```

The simulation compares terminal status with the production Rust verifier's
replay vectors and checks both sticky outputs on each sampled beat. Separate
pin tests cover all 32 padding boundaries and fault priority when several
errors coexist. This tests the emitted block; it is not an equivalence proof
for the hardware, a synthesis result or a board test.

### BLAKE3 compression round

`one_round` takes a 512-bit mix state and a 512-bit message. It returns
the state after one column and one diagonal mixing step, and the permuted
message for the next round. Word 0 occupies bits 31:0 of each port. The
round has no clock or command state.

### Clocked frame hash engine

`FrameHash` drives the round. After synchronous reset, it accepts a start
and 128 ordered 32-byte beats on the [Exchange port](#fixed-frame-hash-engine).
It sequences the leaf blocks and three tree merges internally. It holds the
256-bit digest until the caller takes it or resets the engine. Reset invalidates
the operation; it does not erase the datapath registers.

The replay command above sends beats, not compression blocks or tree nodes.
For each complete frame it checks the engine's digest against Rust BLAKE3,
then uses that digest for the frame verdict. It tests short and long inputs
for size rejection without submitting them to the fixed-size hash engine.

`check.sh` also runs a cycle comparison. [`HashClockTrace.v`](rtl/HashClockTrace.v)
steps the Kôika rule and records the complete pre-edge offer. Icarus replays
the same commands and compares every ready bit, result-valid bit, and digest,
including the final idle offer. The trace resets after half a block and on
the last root round; it then completes two frames, consuming one result and
resetting the other. The comparison covers these histories, not all possible
traces. Neither the engine nor this test handles storage receipts or DMA.

### Verify a frame through LiteDRAM

[The DDR lane](rtl/dram.py) accepts a trusted manifest, operation tag and
exclusive page number on `start_valid && start_ready`. The 688-bit manifest
packs kind, payload length, object, version, ordinal, dataset and expected
digest from low to high. Supply exactly 128 beats of 32 bytes and assert
`sink_last` only on the last beat. A short beat or misplaced `sink_last`
ends the input with code 1. A producer that disappears without a final beat
must cancel the transaction.

Connect `dram` to a 256-bit, 24-bit-address LiteDRAM native port in the
same clock domain. Addresses count 32-byte words, not bytes. The controller
must consume write data and return read data in command order, once per
accepted command on a later edge. It must make preceding writes visible
before readback. The lane reserves space for the whole return burst since
the native crossbar can deliver data without waiting for `rdata.ready`.

The lane hashes the returned bytes and sends that same frozen copy on
`source` only after a match. `owner` identifies the transaction. Accept the
held `result_code` with `result_ready` after consuming the frame or on
failure. Code 0 means verified, **not durable**. The frame never supplies
its own expected digest.

To abort or reset a client, assert `flush` for at least one edge. Stop the
old input stream and discard any partial output. The lane suppresses its
result and drains the current DDR pass before `start_ready` returns. Don't
reuse the page sooner. If the controller stops responding, the page stays
unavailable. Use `cold_reset` only for initialization or when the controller
and all its queues have reset together. A local reset can't cancel physical
memory traffic.

The Rust replay above also runs the [native-port bench](rtl/dram_tb.sv).
It checks every transferred word, stalls each channel, changes DDR after
readback, corrupts a return and attempts reuse during drain. The
[control proof](../../proofs/frame-join/README.md#untagged-ddr-returns)
checks the handshakes independently of the memory contents.

### Connect the virtio functions

[The LiteX card front end](rtl/virtio.py) drives one virtio-blk queue on
function 0 and two virtio-fs queues on function 1. Filesystem queue 0 handles
priority requests and queue 1 handles ordinary requests. The [BAR replay](rtl/card_tb.sv)
drives all three engines through the decoded PCIe interface. Two MAC
interfaces carry the packets to separate file-backed TideFS owners.

To elaborate the front end in a scratch directory, run:

```sh
work=$(mktemp -d)
python3 -B gateware/frame/rtl/build.py virtio_card "$work/card.v"
```

Before targeting a 7-series part, [check the memory mapping](#check-the-7-series-card-mapping).
Unpatched Yosys 0.33 corrupts data in this design despite passing synthesis checks.

The endpoint must provide two independently enumerable modern virtio
functions. Each needs 88 bytes of capabilities in its **standard PCI
configuration capability list**: common (16), notification (20), ISR (16),
device-specific (16), and PCI configuration access (20). The last capability
must forward the selected accesses to the BAR. See [Virtio 1.2 §4.1.4](https://docs.oasis-open.org/virtio/virtio/v1.2/cs01/virtio-v1.2-cs01.html#x1-1240004)
and the [Linux endpoint model](linux/endpoint.h).

The documented user-defined standard configuration window of the
[Virtex-7 Gen3 core](https://docs.amd.com/api/khub/documents/nF1QPlRcWBX7WCl_MBOx6g/content#page=61)
is only 64 bytes per function (DWORDs `0x10`–`0x1f`). It cannot hold this
list on its own. PCIe extended configuration space does not substitute:
[Linux virtio-pci](https://github.com/torvalds/linux/blob/v6.12/drivers/virtio/virtio_pci_modern_dev.c#L105-L131)
searches the standard capability list. Verify that the external endpoint
can expose both complete lists before selecting it for the board.
The [LitePCIe 7-series hard-IP wrapper](https://github.com/enjoy-digital/litepcie/blob/2d7377ad52eac5a0f17871f23d98e08a7cad3faf/litepcie/phy/s7pciephy.py#L86-L96)
is single-function; it is not a drop-in shell for this profile.
The 7-series Gen2 core (PG054) implements [only function 0](https://docs.amd.com/r/en-US/pg054-7series-pcie/cfg_bus_number-7-0-cfg_device_number-4-0-cfg_function_number-2-0)
and [does not support function-level reset (FLR)](https://docs.amd.com/r/en-US/pg054-7series-pcie/Configuration-Interface?tocId=jME~ae3ulpX1YuWqr045fw).
It is not a substitute for the two-function endpoint.

Use these byte offsets in a separate 4 KiB BAR on each function:

| Offset | Region | Access |
| --- | --- | --- |
| `0x000` | Common configuration | 56 bytes, including the three 64-bit queue pointers |
| `0x100` | Notifications | Write the 16-bit queue number at `0x100 + 4 * number` |
| `0x200` | Interrupt status | Read the low byte to clear this function's pending interrupts |
| `0x300` | Device configuration | Block capacity in sectors and transfer limits, or the 36-byte mount tag and one request queue |

#### Check PCI function enumeration before storage I/O

On an isolated Linux test host, run the installed read-only
[PCI preflight](linux/pci-preflight.c). Substitute the card's two PCI
addresses and the offline installation directory:

```sh
sudo "$install_dir/profile/bin/tidefs-sume-pci-preflight" \
  /sys/bus/pci/devices/0000:01:00.0 /sys/bus/pci/devices/0000:01:00.1
```

The check reads both standard capability lists and verifies the IDs,
BAR0 resources, INTx pins, and the card's region offsets. It does not
write configuration or map BARs. It checks the `PCI_CFG` header, not
its live data field.
A pass does not verify how the endpoint forwards `PCI_CFG` accesses,
handles DMA and FLR, or drives the physical links. The Linux guest test
runs this same executable from the selected profile before starting its
storage workload.

#### Select an external endpoint for a physical build

No external shell is qualified for the NetFPGA-SUME target. Before choosing
one, obtain the endpoint configuration and the corresponding board build:

- Require a stable, complete capability list for each function. The host
  must be able to reread capability headers in any order. Do not rely on
  the Linux driver's enumeration order or put the descriptors in PCIe
  extended configuration space.
- Check that the shell routes alternate `PCI_CFG` accesses to the same
  BAR decoder as normal MMIO and preserves the function number on BAR,
  DMA, completion, interrupt and reset paths. Do not acknowledge FLR for
  one function before its traffic has drained or been isolated, or reset
  the sibling to make the acknowledgement possible. Verify INTx delivery
  for each function; the current card supplies no MSI-X vectors.
- Run the read-only preflight on an isolated host, then verify both stock
  Linux drivers, per-function FLR and DMA isolation while the sibling
  remains active, calibrated LiteDRAM, and storage I/O through both SFP+
  links. The configuration check alone does not qualify the shell.

The [Rambus PCIe 3.1 controller with AXI](https://www.rambus.com/interface-ip/pci-express/pcie3-controller/)
is a multifunction FPGA IP candidate to check with the supplier. Its
public description does not establish support for this part's PCIe PHY,
five fixed conventional capabilities per function, or the required FLR
handshake. Request the exact part/PHY build and configuration map before
adopting it.

As a reference for a replacement board, the Altera P-Tile streaming IP
documents [all five standard Virtio capabilities per physical function](https://docs.altera.com/r/docs/683059/25.3/p-tile-avalon-streamingip-for-pci-express-user-guide/virtio-supported-features-list).
Its documented [Virtio setup enables SR-IOV](https://docs.altera.com/r/docs/683059/25.3/p-tile-avalon-streamingip-for-pci-express-user-guide/virtio-parameters),
which [requires MSI or MSI-X](https://docs.altera.com/r/docs/683059/25.3/p-tile-avalon-streamingip-for-pci-express-user-guide/sr-iov-supported-features-list).
Do not assume that configuration can route the card's INTx interrupts on
both physical functions. A compatible shell must also
[forward `PCI_CFG` accesses](https://docs.altera.com/r/docs/683059/25.3/p-tile-avalon-streamingip-for-pci-express-user-guide/virtio-pci-configuration-access-interface)
and [report completion for the selected FLR](https://docs.altera.com/r/docs/683059/25.3/p-tile-avalon-streamingip-for-pci-express-user-guide/function-level-reset-flr).
Test reset with DMA outstanding. Dropping a completion is not proof that
the original DMA did not reach host memory.
The [Agilex 7 DK-DEV-AGF014EB](https://www.altera.com/products/devkit/po-3202/agilex-7-fpga-f-series-development-kit-p-tile-and-e-tile)
has P-Tile PCIe, DDR4 sockets and QSFP-DD cages. It is not a SUME drop-in.
[Upstream LiteDRAM](https://github.com/enjoy-digital/litedram#-features)
does not list an Agilex 7 DDR4 PHY, and no two-port MAC integration for
this target has been qualified here. Keep the existing SUME target until
a replacement meets both requirements.

#### Connect the decoded BAR interface

Drive the [PCIe bridge](rtl/pcie.py) on `pcie_clk`. Select the function
with `bar_function`. Use a dword-aligned byte offset in `bar_address`,
little-endian lanes in `bar_data`, and `bar_enable` for the accessed bytes.
Hold each request until `bar_valid && bar_ready`. The bridge accepts one
access at a time across both functions. Each accepted access, including a
write, produces one local response. Accept it with `bar_reply_ready` when
`bar_reply_valid` is high. Sample `bar_result` on this edge for a read.
Don't send a PCIe completion for a posted BAR write.

Reading the ISR clears it when the system side executes the read, not
when the endpoint takes the reply. A stalled reply keeps the original
value. A later interrupt remains pending. Route `blk_irq` and `fs_irq`
as levels. Keep the sector count and authorized system-side DMA apertures
fixed for the attachment. Use a distinct DMA context for each function.

Both functions require `VERSION_1`, `ACCESS_PLATFORM` and `ORDER_PLATFORM`.
The block function also requires `SIZE_MAX` and `SEG_MAX`. It offers `FLUSH`
but doesn't authorize volatile writes when the driver declines it. On a
writable grant it offers `DISCARD`: one 4 KiB-aligned range up to 128 KiB
with flags zero. It also offers `WRITE_ZEROES`: one range in 512-byte
sectors up to 128 KiB. Zeroing preserves existing mappings unless the
driver sets `UNMAP` and the range covers only whole 4 KiB blocks. For an
unaligned range, the owner zeroes the requested bytes without unmapping.
The block device configuration capability spans 60 bytes from BAR offset
`0x300`. Update the gateware and named owner together. Each
queue accepts a power-of-two size up to 64. Enable all queues on a function
before setting `DRIVER_OK`. There is no MSI-X, packed ring or indirect table.
These are the [guest reference](../../openspec/changes/design-verified-tidefs/guest-interfaces.md)
request layouts, not a claim that arbitrary descriptor layouts work.

A queue fault raises a configuration interrupt and fences the function
until reset. A queue interrupt comes from the flags read after used-index
retirement. There are two ways to reset a function:

- For a virtio reset, write zero to device status, then poll for zero.
  The write response acknowledges the register access, not the drain.
- For a function-level reset (FLR), assert `blk_flr` or `fs_flr` for at
  least one PCIe clock. Stop issuing BAR requests for that function, but
  accept any earlier reply. Keep servicing DMA. The bridge masks the
  interrupt and blocks BAR admission for the resetting function. Wait for
  one pulse of its `*_reset_done`, then release `*_flr` if still high.
  Allow an idle edge before the next assertion. FLR doesn't wait for an
  outstanding BAR reply on the other function. A virtio reset alone never
  pulses `*_reset_done`.

Neither reset releases a quarantined mapping. See the [requester error
rules](#connect-the-shared-dma-requester). Don't reset just the PCIe side
if the link or user clock stops. A timeout is not permission to reuse a
mapping.

### Constrain the PCIe clock crossing

Supply the `pcie` clock domain in addition to `sys`. The bridge uses a
separate request and response slot for each DMA lane and one pair for BARs.
A two-stage synchronizer transfers each slot's ownership. A capture enable
then samples the payload, which stays fixed until its consumer has taken
it. Split accesses and posted-write drains stay on the PCIe side.

Constrain both clocks. On the held payload buses, apply
`set_max_delay -datapath_only` from the source registers to the destination
capture registers. Budget at most one destination period, leaving the
other for setup and clock uncertainty. Inspect the routed paths, clock
enables, and both stages of every synchronizer. Don't cut all paths
between `sys` and `pcie` with asynchronous clock groups. See Vivado
UG906, *CE-Controlled CDC*. The standalone build doesn't supply board
constraints. The [BAR replay](rtl/card_tb.sv) stops each clock during a
BAR transaction and an ordering read. It checks logic, not routing or
metastability.

### Connect the shared DMA requester

The [requester](rtl/requester.py) presents decoded transactions in the
PCIe user clock domain. The port is not a raw AXI4-Stream interface.
The external endpoint handles PCI configuration for both functions,
packet encoding, wire tags, completion validation, and error reporting.

- Accept one request on each `dma_valid && dma_ready` edge. Route tag 0
  to function 0 (block), and tags 1 and 2 to function 1 (priority and
  ordinary file requests). Preserve `dma_function` and `dma_tag` through
  tag translation. Arbitration rotates after each accepted request.
- For a nonzero `dma_be`, bit *i* selects byte `dma_address + i` in a
  16-byte aligned window. Lane zero is the low byte. Encode the contiguous
  mask using the first enabled dword's address, the number of dwords it
  spans, and the first and last byte enables. Set the last enable to zero
  for a single dword. Never expand a partial write to a full dword.
- For `dma_write`, post the enabled bytes of `dma_data`. Don't send a
  completion. After one or two fragments, the requester sends an ordering
  read with `dma_be = 0`. Issue a real one-dword memory read with both byte
  enables zero at the supplied **dword** address in the readable available
  ring. Don't skip it or answer it locally. Keep all traffic strictly
  ordered in one traffic class to coherent host RAM, with the same
  requester ID for a function's stores and reads.
- Return exactly one `cpl_valid` edge per read, strictly after acceptance.
  Supply `cpl_function`, `cpl_tag`, `cpl_failed`, and `cpl_data` in the
  original window lanes. Data is ignored for ordering reads. There is no
  completion backpressure. Tags can return in any order. Never reuse a
  wire tag while an old completion can still arrive. The card can detect
  an unowned tag, not a stale result mislabeled as a current read.

A successful ordering read drains posted writes. It doesn't establish
storage durability or detect a lost write. Keep mappings valid, handle
platform errors independently, and let accepted traffic drain across
function reset. If the endpoint can't do that, isolate the card before
reassigning memory. A missing return prevents reset completion. A failed
data read faults its function. A failed ordering read asserts that
function's `blk_quarantine` or `fs_quarantine`. A completion without a
matching function and outstanding tag asserts both. In quarantine, don't
release the mapping even if status was already zero. Isolate the endpoint,
resolve all old DMA, then apply `cold_reset` to the whole card.

The [BAR replay](rtl/card_tb.sv) delays posted writes until the drain
and checks page crossings, a split read error, and reset with a stalled
write. The Linux model instead applies writes on acceptance. Neither
model verifies a host bridge's ordering or the PCIe link.

### Boot Linux against the LiteX card

Use [the Linux boot test](linux/check.sh) to drive both functions from the
stock `virtio_pci`, `virtio_blk` and `virtiofs` drivers. The test uses
QEMU 8.2's `x-pci-proxy-dev` twice in one PCI slot. The [endpoint model](linux/endpoint.h)
provides configuration space, translates BAR accesses, performs the DMA
transfers requested by the card and routes level interrupts. It does not
parse descriptors. Verilator runs the same LiteX card as the fault replay,
connected to [one shared DDR3 controller](#connect-the-three-ddr-ports).
The [bench](linux/card.cpp) checks the DDR transfers without driving them
and connects the two MAC streams to the file-backed storage owners.
It schedules a 125 MHz PCIe clock, four MAC clocks near 156.25 MHz, and
a 100 MHz system clock. The MACs have different phases and up to 79 ppm
offset from nominal. The model samples each PCIe edge, even when two
fall between consecutive system clocks.

Use a disposable Linux x86-64 host with KVM and a single trusted guest.
Run unprivileged with access to `/dev/kvm`. Give the test user a private,
disposable `/run/tidefs` with writable `import` and `pools` subdirectories,
for example on a temporary filesystem in a private mount namespace. Use
that namespace for the CLI and all workers. Don't share a runtime or Pool
members with another deployment. Discard the runtime after the test.

In addition to the Python environment above, install Verilator, Make, GCC
and G++, static libc, static BusyBox with `mke2fs`, `sync`, `stat` and `cmp`,
cpio, zstd and QEMU with the PCI proxy. The default checkout build also needs
the repository Rust toolchain, pkg-config and libfuse3 development headers. The test ran
with QEMU 8.2.2, Verilator 5.020 and Ubuntu's `6.8.0-155-generic` kernel.
The proxy uses QEMU's internal message layout. The test refuses other
QEMU minor versions.

Pass a readable kernel image and its matching compressed `virtiofs` module.
Build native AIO, FUSE, virtio PCI, virtio block and ext2 support into the
kernel. The tested kernel uses `CONFIG_EXT4_USE_FOR_EXT2`. For example:

```sh
release=6.8.0-155-generic
gateware/frame/linux/check.sh "/boot/vmlinuz-$release" \
    "/lib/modules/$release/kernel/fs/fuse/virtiofs.ko.zst"
```

To test an [offline installation](../../validation/offline-transfer/README.md#install-a-transferred-pilot-bundle),
use the source at the installed revision and pass its profile before the
kernel path. The fixture runs the launcher, storage owners and PCI preflight
from that profile. The packaged kernel has virtio-fs built in. The fixture
still needs a C compiler and RTL simulation tools for the card model.

```sh
gateware/frame/linux/check.sh --shared-pool --wide-ddr --profile "$install_dir/profile" \
    "$install_dir/profile/bzImage" builtin
```

Run `--sparse` to punch a hole across content-chunk boundaries and copy the
384 KiB file with `copy_file_range`. The card model checks that a FUSE copy
request for the full range crossed the file link. After cold handback,
Linux checks the hole in both files with `SEEK_DATA` and `SEEK_HOLE` and
checks that changing the copy left the source bytes intact. The partial
edges stay mapped but read back as zero. The test also checks a separate
block payload on both boots.

Run `--rename-flags` to check cross-directory `renameat2` through virtio-fs.
`RENAME_NOREPLACE` must return `EEXIST` without changing either binding.
`RENAME_EXCHANGE` swaps the two names while open descriptors retain their
original inodes and data. A second boot checks the swapped names and both
payloads from the reopened Pool.

Run `--file-allocation` to check two Linux `fallocate` modes on virtio-fs.
`KEEP_SIZE` reserves 4 KiB beyond EOF without extending the file.
`ZERO_RANGE` clears only the requested bytes inside a file. The second
boot checks the reservation in `st_blocks`, the unchanged EOF, and the
zeroed bytes and their neighbors.

Run `--file-sync-loss` to drop the successful reply to a file `fsync` and
the reply to its identical fetch retry. Linux must receive `EIO` and still
be able to sync the independent block device. The file owner cannot certify
handback; open the file again only after approving the exact Pool root.
Run `--paired-file-sync-loss` for two writable datasets on one Pool import.
The block sync still succeeds, but neither attachment has a clean handback.
The next Linux boot checks both payloads after approval of the same Pool
root for both sessions.

Run `--provision-tap` to exercise the trusted SUME launcher with Ethernet
forwarding. Use the same isolated TAP pairs described below. The fixture
rejects an unbound or swapped owner port before sending a board command,
then writes, syncs and reads both devices across cold handback.

Run `--provision-packet` with a trusted supervisor that creates two
isolated `veth` pairs (`blkcard`/`blkpool` and `fscard`/`fspool`) and opens
the sockets before dropping privileges. Set their MACs to
`02:00:00:00:00:01` through `02:00:00:00:00:04`, respectively. Keep the
interfaces up without IP addresses or external peers. Pass seven inherited
descriptors as a comma-separated `TIDEFS_TEST_PACKET_FDS` value: the four
interfaces in that order, then an unbound socket, an `fspool` socket with
the wrong EtherType, and an `fspool` socket with outgoing copies enabled.
[packet.py](linux/packet.py) contains the socket setup. Alternatively, run
`--open-ports` with the same two `veth` pairs and start the check as a
non-root user with only `CAP_NET_RAW`. This mode needs no inherited frame
descriptors. It checks the launcher and both owner process trees for zero
capabilities and `NoNewPrivs`, then exercises both guest devices across a
cold reattach. Neither test qualifies physical SFP+.

To test two quorum-backed ports over those `veth` pairs, add
`--litex-card-packet` to the clustered filesystem `voter.py` run with
`--litex-card-both`. Run the fixture with `sudo` in the private mount and
network namespaces, using the installed profile and a kernel with both
virtio drivers built in. Keep `lo` up for voter traffic. The fixture
starts the unprivileged carrier with `CAP_NET_RAW` and checks that the
installed launcher and its storage workers drop their capabilities.

For the healthy dual-quorum test, install `mkfs.ext4` on the fixture host
and use a guest kernel with ext4 and JBD2 built in. The guest seeds an 8 MiB
ext4 image with 4 KiB blocks onto the disposable virtio-blk volume and
mounts it with `data=journal`. It copies a file from virtio-fs, syncs the
copy, renames it, syncs the filesystem and checks that JBD2 committed a
transaction. After clean handback, a fresh guest and new holders verify
that ext4 does not need journal recovery and that both files match byte
for byte.

Add `--litex-card-guest-loss` to `--litex-card-both` to test ext4 journal
replay. The guest unmounts the virtio-fs source, syncs the rename on the
still-mounted ext4 volume and waits. The harness kills QEMU, then drains
both card functions and checks the exact handbacks. With new holders, the
cold guest first mounts ext4 with `ro,noload` and requires the renamed file
to be absent. It then lets Linux replay the journal, compares both files
byte for byte and checks that ext4 no longer needs recovery. This does not
test an interrupted virtio-fs mount, storage power loss, or physical SFP+.

Add `--litex-card-failover` to stop the block leader and one follower
after a guest sync. The guest syncs a file while the block quorum is
unavailable, then syncs another block on the same attachment after a new
leader confirms its writer. A cold guest verifies both writes, the hole,
and the file. The cut is between block requests, not during a write.

Use `--litex-card-cut-write` instead of `--litex-card-failover` to stop
the block leader after it commits the second write, before the holder
receives the reply. The fixture checks the committed records, a receipt
exchange with a surviving voter, and no new write submission. The same
guest syncs both devices; a fresh guest checks both blocks, the untouched
hole, and the renamed file.

Run `--bridge-loss` in that same private namespace with a fresh rule
dropping stable block write replies for sector 32 on the card-facing TAP:

```sh
tc qdisc add dev blkcard clsact
tc filter add dev blkcard egress protocol 0x88b5 prio 1 u32 \
    match u16 0x2000 0xffff at 34 match u16 0x0103 0xfffb at 48 action drop
```

These offsets follow the block frame layout below, measured after the
Ethernet header. The kernel must drop both the original stable reply and
the retry reply. Linux sees an I/O error on block, syncs a file through
the other bridge, and reopens both devices. Only the block successor
needs explicit recovery approval after the old card and DMA are gone.

By default each link carries one Ethernet frame per local `SOCK_SEQPACKET`
message. To exercise Linux Ethernet forwarding, run the same command with
`--tap` before the kernel path. First have the test supervisor create a
private network namespace with two isolated bridges. On one bridge put
`blkcard` and `blkpool`, on the other `fscard` and `fspool`. Bring all
four TAP devices and both bridges up. Assign the TAP devices to the test
user. Disable address configuration, including IPv6 autoconfiguration,
and don't attach a host NIC. [The TAP launcher](linux/tap.py) opens only
these four ports. The guest, card and both peers still run unprivileged.

The script first disconnects management during a live grant on each link.
The worker must report an error instead of exporting its Pool cleanly. A
fresh manager must refuse the unresolved handback. The script also tries
concurrent managers, a different attachment, a truncated record and an
exhausted session counter. It then runs a [contention test](linux/contention.h)
on the card executable. All three queues stage different 8 KiB inputs
in the last MiB of DDR. The test resets each function during a pending
write while the other continues. It also resets both during readback.
It checks every store against guest RAM and every return against the
stored bytes. The card must drain before reset completes, send nothing
to the peer, leave guest memory untouched and accept new work without
a controller reset. Look for `PASSED shared DDR arbitration`.

The test then stalls both MACs for 1,100 card clocks with a reply budget
of 512 clocks. Neither exchange should time out before transmission. It
cuts both links and resets both functions. Each reset must wait for its
own MAC to accept all 672 bytes. The block reset must finish even while
file TX remains stalled. Both sessions must stay fenced. Look for
`PASSED independent MAC drain`.

The guest has no host disk or network device. For each function, the
[launcher](linux/boot.py) runs an unprivileged [provisioner](linux/storage.py).
It uses `tidefsctl` to create a temporary file-backed Pool and a named
dataset. A fresh [manager](linux/manager.py) starts a [worker](peer/owner.rs)
for each grant. Only the worker serves frames. It shares the CLI's import
lock directory and can't create a Pool.

The board model drops
the first terminal write acknowledgment on each link. The card must retry
the identical frame and get the identical answer without a second write.
Look for `PASSED identical terminal write retries on both MACs`.

- Block exports `cardblk/disk`. Linux writes 4 KiB, flushes and reads it
  back, then overwrites sectors 7 and 8 across a block boundary and writes
  the last sector. The owner reads the covering blocks for partial writes,
  changes only the requested bytes and publishes the volume before replying.
  The [sector model](../../proofs/guest-queue/SectorWindow.v) assumes one
  exclusive writer. The board checks write extents and the initial write,
  flush and read sequence. With the block driver detached and virtio-fs
  still mounted, the provisioner grows the exported volume from 128 to 136 KiB
  using `tidefsctl volume resize`, then sets `access.readonly=on`.
  A stale writer must fail before grant. Linux checks `BLKGETSIZE64` and
  `BLKROGET`, tries a direct write, compares all original bytes and checks
  the 16 new sectors for zeroes. The read-only session must leave the
  generation, member digest and modification time unchanged.
- Filesystem exports `cardfs/parent/home`. The guest first tries `tidefs`.
  Expect a mount failure: the board selected the full 36-byte tag
  `cardfs-parent-home-01-lab-0123456789`. All three mounts must use that
  name. Linux creates `stage/tmp`, writes 128 KiB and overwrites 8,193
  bytes at offset 4,093.
  It shrinks the file to 122,997 bytes and regrows it. Linux checks the
  surviving prefix and zero-filled suffix before and after each remount.
  The MAC must see a 131,152-byte FUSE write request and a 131,088-byte
  read reply. Both need 257 sectors. The owner must report exactly two
  successful writes despite the lost acknowledgment.

Linux sets two user attributes on the open file, replaces one with a
4,097-byte binary value and checks that another create fails with `EEXIST`.
It moves the file to `work/ready` and removes the second attribute through
its original descriptor. It adds a relative symlink `work/current`, adds
and removes a hard link and deletes a second inode to exercise the priority
queue. The test requires successful sync replies for the file, both
directories and the filesystem.

The guest also submits an asynchronous direct write to sector 32. The
[board model](linux/card.cpp) discards both acknowledgments. After the
first loss it forwards a pending file `FSYNC`. The full reply must cross
file RX before the second loss. Linux must finish `fsync` while the block
write still has no completion. Expect **two I/O errors on sector 32**:
the write times out and a later read fails without another transmission.
The guest continues renaming and linking files while block is fenced.
The owner must count just one write to sector 32. Linux reads those bytes
back after replacement. An I/O error doesn't mean the write rolled back.

The guest unbinds and rebinds the filesystem driver, remounts the export,
then does the same driver cycle for block while the mount stays live.
The [board model](linux/card.cpp) replaces each storage session after its
driver resets the device. After the worker exports the Pool, both the
worker and manager exit. The test substitutes a pre-write copy with the
same IDs on each link. The fresh manager must reject that copy using only
its saved history, then grant the current one. The test starts both
session counters above 2³² so counting probes won't work.

Linux mounts the current copy twice more. Both mounts are `rw` in the
**guest**. First the manager requests a read-only session on a writable
dataset. Then it sets `access.readonly=on` on `cardfs/parent` and opens
its child without the session restriction. The block driver stays attached
across this last filesystem replacement.

In each case Linux must get `EROFS` on truncate, create, unlink, rename,
symlink creation and attribute replacement and removal. The board checks
for error replies on the filesystem link. On all three mounts Linux lists
both directories and checks each name exactly once, in either order. It
checks the link target and reads the file and attribute through the link.
An undersized buffer must give `ERANGE` and the removed attribute must
give `ENODATA`. The test compares the member digest, modification time
and generation across each read-only session. All three mounts must finish
`DESTROY` before their owners can return cleanly.

After checking the entire raw disk, the guest leaves the third virtio-fs
mount in place. The provisioner clears the volume's read-only property
and grows the same disk to 2 MiB while its driver is detached. Linux
formats `/dev/vda` as ext2 with 4 KiB blocks. It copies `work/ready` from
virtio-fs to the new filesystem, syncs the file, renames it and syncs
the directory. Only the guest formats a device. Never run the init script
on the host.

Linux unmounts ext2 and detaches the disk driver again. The provisioner
sets the volume read-only, tries the stale writer and starts a fresh
read-only owner. Linux remounts ext2 read-only and compares all 128 KiB
against the live virtio-fs file. The temporary name must be gone. The
board checks for writes and a subsequent flush on the third block grant
and fresh reads on the fourth. The worker reports actual storage calls,
not the number of frames. This tests a clean unmount, not ext2 crash
recovery. Expect `PASSED Linux` from both owners and the guest, both
MACs drained and a zero exit status.

Both functions share one fixed guest RAM object. The test excludes the
first MiB from DMA. It doesn't test IOMMU translation, migration, hostile
guests or PCIe link timing. The model polls both MACs without stopping
clocks for storage replies. It assumes ordered test links up to the loss
point. Management can still pause the model for a new grant. Don't use
this boot as a throughput or board result.

### Serve a named dataset on a private link

The [storage library](peer/src/lib.rs) serves both card ports:
[block](peer/src/block.rs) and
[filesystem](peer/src/file.rs). Both replays use these decoders. Enable
`named-pool` on Linux to use [the named owners](peer/src/named.rs).
The library doesn't depend on a simulator, open network interfaces,
allocate session numbers or expose a management command.

1. Reserve one [frame descriptor](peer/src/link.rs) and a private local
   management stream per owner. The former reads and writes whole Ethernet
   frames without FCS or extra headers, for example `IFF_TAP | IFF_NO_PI`
   without a vnet header. Only this owner may use the descriptors.
2. Set `Target` to the admitted Pool UUID, roster, lock and metadata
   directories, dataset path and ID, and minimum generation. Use the same
   import lock directory as other owners. `serve_volume` requires a 4 KiB
   volume and an expected `read_only` value. The worker checks the effective
   property before and after opening the serving view. A read-only session
   doesn't activate writer labels. `serve_filesystem` takes a root
   authentication key, a fixed local UID and GID, and a `read_only` request.
   For files this flag can restrict a mount but can't grant write access.
   Pass `false` to follow the effective dataset policy, including inheritance.
   Each call owns one standalone Pool import for one session. These aren't
   clustered exports.
3. In `ready`, use the checked generation and, for block, the exact
   capacity, serial and access mode. [Program the card](#provision-the-card-from-litex)
   over a trusted path. Return the matching `Grant` with a fresh key,
   session, attachment and distinct unicast addresses. Never transmit
   grant material on the storage link. The test passes it through a local
   socket, not a persistent management service.
4. After card drain, write `D` to the management stream. A file port that
   accepted any request also needs a completed `DESTROY` and both receive
   and reply queues drained. A port that never accepted a request can retire
   without a mount. Wait for the serving call to return before replacing the
   owner. Save its returned generation
   as `minimum_generation` for the next import of that dataset. The file
   owner samples it after mount close and returns it only on successful
   export. Don't substitute the generation from the original grant.
5. On loss, close management even if the Ethernet descriptor doesn't
   report link status. Recover the selected root before granting another
   session. Don't replay an uncertain operation on the replacement.

The internal `tidefs-card-owner` worker uses this interface on little-endian
Linux. It accepts no arguments. The manager gives it an Ethernet descriptor
on stdin and a private, full-duplex Unix stream on stdout. Diagnostics go
to stderr. The [local manager](linux/manager.py) follows this sequence:

- Send the 32-bit little-endian size of the JSON `Selection` (1–65,536
  bytes), then the selection (Pool name and UUID), a fresh 32-byte session
  key and, for a filesystem, its 32-byte root authentication key. Prepare
  the metadata directory under `/run/tidefs/pools` using the lowercase Pool UUID without
  dashes. Never pass the root key to the card.
- Wait for a 37-byte ready record: two little-endian 64-bit values for
  generation and sector count, the 20-byte serial and a byte for read-only
  block access (1 for read-only, 0 for writable). The filesystem leaves the
  last 29 bytes zero: the mounted owner enforces access through the normal
  FUSE dispatcher, not a feature bit on the card. Only after receiving the
  whole record can the manager install the grant.
- After `D`, read six little-endian 64-bit values: closing generation and
  five dispatch counts. Block counts reads, writes and flushes followed by
  two zeros. File counts successful `WRITE`, `FSYNC`, `FSYNCDIR`, `SYNCFS`
  and all priority requests. Require a complete record, EOF and successful
  exit before recording a clean handback.

A lane saves one answer. A valid retry of the final write can still name
its **old** generation. Authenticate it before looking in the cache, then
return the saved answer before comparing generations. [The lane model](../../proofs/guest-queue/CardPeer.v)
assumes authenticated tags identify requests. It doesn't prove the Rust
parser or filesystem durability.

### Attach an immutable snapshot

Create a snapshot through the Pool's ordinary administration path. For
its private card selection, set `name` to the relative `dataset@snapshot`
path and `dataset` to the snapshot UUID (the `identity.guid` from
`snapshot get`), not the source dataset UUID. Request `read_only` for
either export. Enroll a distinct attachment history. A snapshot with the
same name but a different UUID does not satisfy the selection.

Virtio-blk reports the captured capacity, a distinct serial, and
read-only access. Virtio-fs uses the authenticated snapshot mount and
refuses writes even if the guest mounts it read-write. Both
use the selected Pool generation for attachment freshness; neither
opens the live dataset for writes. `linux/check.sh --snapshots` seeds
both sources, creates the snapshots, changes the live heads, then checks
captured bytes and write refusals in Linux.

### Restart the local manager

Use one history file per attachment on trusted local storage outside the
exported Pool. Enroll it once with `enroll(path, selection, last)`, where
`last` is the highest session ever issued (zero for a new attachment).
Use a private, persistent directory. The file binds the two MAC addresses,
attachment, device kind, Pool and dataset IDs to the session, generation
and unresolved flag. It contains no keys. The checksum detects damage,
not deliberate replacement. Never restore an old copy, remove the file
or enroll a second history for the same attachment.

Start [manager.py](linux/manager.py) unprivileged for one grant. Pass the
worker executable, history path and number of an inherited private setup
socket as arguments. Supply the frame descriptor on stdin and a private
board stream on stdout. The [Linux test](linux/storage.py) uses these
internal interfaces:

- Send the length-prefixed selection without `session` over the setup
  socket, followed by the filesystem root key for file grants only. The
  manager locks the history, chooses the next number and uses the higher
  of the supplied and saved generation floors. It generates a fresh key.
- Read 77 bytes from the board stream: the worker's 37-byte ready record,
  the little-endian 64-bit session and the 32-byte session key. The
  manager syncs the unresolved record before sending any grant bytes.
  Check the serial and geometry and [install the grant](#install-or-replace-a-storage-session).
- After drain, send `D` on the board stream. The manager waits for a clean
  worker return and exit, syncs the closing generation and releases the
  lock. On the setup socket read the session and opening generation as
  little-endian 64-bit values followed by the worker's 48-byte return.
  Check manager exit. No state-file access occurs on the frame path.

A missing, damaged, busy or mismatched record stops admission. A manager
crash may leave the link unavailable even if the worker has exited. The
manager doesn't select a recovery root, detect forks at equal generation
or authorize takeover. This requires local locking, reliable sync and a
single history. The Linux test uses disposable storage and tests process
replacement, not power loss.

### Recover a busy attachment

After stopping the old launcher, inspect each affected port with the original
deployment and service account:

```sh
tidefs-sume-launch --inspect-history block /etc/tidefs/sume.json
tidefs-sume-launch --inspect-history file /etc/tidefs/sume.json
```

Each `attachment-history` event reports the recorded `session`, `generation`,
and `unresolved` flag. For quorum ports, `generation` is the recorded applied
index. If the launcher lost its admission reply, use the unresolved session
from the history rather than the last `admitted` event. Inspection opens no
card or storage devices, changes no history, and refuses a locked or invalid
record. It does not confirm a platform fence, validate a Pool root, or grant
permission to recover.

Do not remove or edit the history file. An owner that dies before
positive drain leaves the record busy. Ordinary restart must refuse it.
The trusted supervisor can ask for explicit recovery only after it has
retired the prior card session, or reset the card and stopped its DMA,
and confirmed the old worker cannot access the Pool. The local import
lock and retained member checks still apply. The manager can't observe
the physical link or DMA gate; the supervisor owns that check.

1. On the existing private setup stream, add `retired_session` to the
   selection. Give the exact number of the fenced session from the busy
   record. This request is not allowed on a clean record.
2. Before supplying a new grant, the manager sends 40 bytes on setup:
   the selected Pool generation (8 bytes, little-endian) and the
   BLAKE3 digest of the canonical Pool root (32 bytes). Compare these
   to the root authorized for recovery. Send the exact 40 bytes to
   confirm, or close the stream without approving it. Never approve
   blindly based on the generation alone. The offer is not an export
   result. The ordinary filesystem root-key check still applies.
3. Only after a verified serving view opens does the manager sync a
   new busy record and send the usual 77-byte grant to the card. The
   successor uses a higher session and fresh key. Resolve any prior
   uncertain operation from the recovered data, not by resending it
   on this attachment. The normal `D` and report close the new session.

`linux/check.sh --recovery` runs two Linux guests on the generated card.
The first syncs data to both real TideFS owners, which the supervisor
then kills before handback. The second reads the exact synced bytes on
new sessions after the refusals and explicit root confirmation.

After a lost SUME admission reply, the same procedure applies to every
unresolved attachment. The last acknowledged session is not necessarily
the one to fence: the successor's history can already be busy. After the
old card and its DMA are fenced, confirm each exact busy session and its
own Pool root on the private manager setup stream. The serial broker
receives the resulting grants and boots the cold card. It does not
approve recovery on the supervisor's behalf.

`linux/check.sh --replace --wide-ddr` cuts the reply after block admission,
stops the old card and guest, and recovers both unresolved attachments
over the serial path. Linux verifies the writes made immediately before
the cut and earlier untouched data. These tests do not emulate drive
power loss or qualify a physical board.

`linux/check.sh --mirrors --wide-ddr` serves both devices from separate
two-member `replicated=2` Pools. After a clean handback, it opens each
owner with one member missing. Neither writable owner issues a grant,
and neither the Pool media nor the handback history changes. Linux
then verifies the synced data after both original members return to
each Pool. This checks offline roster loss and return, not live drive
failure, intentional degraded serving, or replacement with a new member.

`linux/check.sh --rebuild-mirrors --wide-ddr` instead leaves the original
member out of each Pool and uses `tidefsctl device rebuild` from a
read-only recovery mount to install a blank member. Run this variant
where the unprivileged test user can mount FUSE. It checks the rebuild
receipts, reopens each new roster, and verifies the synced guest data and
clean handback through the configured launcher. Rebuild is a separate
host operation; it never grants guest access by itself.

### Execute a block request

[BlockService](rtl/block.py) handles one operation at a time for an
exclusive volume pin. [Program the capacity and serial](#provision-the-card-from-litex)
from the same attachment before enabling the function. The card returns the
20-byte serial locally. It checks lengths, direction, capacity, and the
negotiated flush policy before issuing a storage command. Invalid requests
return an error status. Invalid descriptor chains fence the function.

On a read-only grant the card offers and requires `VIRTIO_BLK_F_RO`.
The [queue test](linux/contention.h) first omits the feature, then negotiates
it and submits a valid OUT. The card must return `IOERR` without staging
payload in DDR or sending a frame. The [storage peer](peer/src/block.rs)
independently rejects writes before accepting the first sector. Read-only
flush acknowledges no writes and never calls the backend's flush method.

The card sends admitted writes and flushes to the storage peer.
It accepts read sectors into DDR only after authentication. It publishes
read data only after the whole request passes the DDR check. A timeout
can mean that a write committed and the reply was lost.

Run `gateware/frame/rtl/check-queue.sh` from the repository root. The
[volume replay](replay/rtl_join/card.rs) compares local decisions with
`stable_request` and exchanges Ethernet frames with an exclusive
`AttachedVolume`. It checks the entire 8 KiB volume on reopen, including
a write whose two replies never reached the card and a write that stopped
after the first of two sectors. The former survived. The latter changed
no bytes. This tests a file-backed member, not physical power loss.

### Check the 7-series card mapping

Use a Yosys build with the `RAMB36E1` parity fix from
`YosysHQ/yosys@aba5b279c` (included in v0.65). The test used Yosys
0.33 with that one change to `techlibs/xilinx/brams_xc6v_map.v`,
Icarus 12.0 and `Xilinx/XilinxUnisimLibrary@1c8e05fd1`. The Yosys
simulation library alone doesn't model the block RAM contents.

Set `UNISIM` to the root of your XilinxUnisimLibrary checkout, outside
the TideFS tree. From the repository root, run:

```sh
gateware/frame/rtl/check-queue.sh --xc7 "$UNISIM"
```

The [MAC test](rtl/mac_tb.sv) walks a bit through all 64 lanes with
independent clocks. It must give the same result on LiteX RTL and the
mapped bridge. In 72-bit simple dual-port mode, every ninth bit uses a
parity pin. With the broken mapper, bits 44, 53 and 62 read back as
copies of bits 8, 17 and 26. The test stops at receive word 8. This
fault also corrupts the first flush frame on the block link.

The [card check](rtl/check_xc7.py) reads the mapped `virtio_card` netlist.
It checks the external MAC data and last pins, the inputs of all three
DDR return banks and both file overflow pages, and the 28 two-stage
control synchronizers. If the mapper selects a different RAM layout,
inspect it before changing the check. With `--xc7` the file-backed replay
still runs on generated RTL.

### Replay both devices after mapping

To run the same file-backed tests on the mapped card as well, use a
little-endian Linux host with Verilator, GNU Make and a C++17 compiler.
Set `YOSYS_DATDIR` to the data directory of the Yosys build on `PATH`
if it isn't `/usr/share/yosys`.

```sh
gateware/frame/rtl/check-queue.sh --xc7-replay "$UNISIM"
```

The [netlist split](rtl/split_xc7.py) leaves the block RAMs and
distributed RAMs in Icarus with the Xilinx models. Verilator compiles
the mapped logic, including the registers. A [VPI task](rtl/mapped_logic.cpp)
connects the two simulators at the RAM and top-level pins. This avoids
simulating each logic cell as a separate UNISIM instance. The bridge
test must match the all-UNISIM version at independent clock rates before
the script builds the full card.

The card test runs the real storage peers twice, each time on new
members. It checks readback after reopen, retries, injected faults,
and independent reset. The two logs must match, including operation
cycle counts and the simulation finish time. A RAM collision message
also fails the comparison.

Compiled logic treats unknown and high-impedance inputs as zero. This
isn't a four-state equivalence check. Neither replay establishes timing,
safe physical clock crossings or board operation.

### Generate the NetFPGA-SUME reference design

The [LiteX target](rtl/sume.py) generates the design for rev. C
NetFPGA-SUME. It uses SODIMM slot 0, the standard Virtex-7 LiteDRAM PHY,
a trusted VexRiscv management CPU, and separate SFP+ cages 0 (block) and
1 (file). Only 16 MiB of DDR is CPU-addressable. The card's 1 MiB staging
reservation starts at controller byte offset `0x1ff00000`, outside that
CPU window. The unmodified LiteX BIOS sets the DDR initialization and
error registers; the board refuses card management until initialization
has succeeded. Don't connect other masters to the reserved region.

Use LiteX and LiteDRAM 2024.12, Migen 0.10.0, and a LiteX-Boards checkout
at `litex-hub/litex-boards@861a53982` on `PYTHONPATH`. Building the BIOS
also needs the LiteX `pythondata-cpu-vexriscv`, `pythondata-software-picolibc`
and `pythondata-software-compiler-rt` packages, Meson, Ninja, and a
RISC-V cross-compiler. From the repository root, run:

```sh
python3 -B gateware/frame/rtl/sume.py --bios build/tidefs-sume
python3 -B gateware/frame/rtl/check_sume.py build/tidefs-sume
```

This produces Verilog, XDC, an embedded DDR initialization BIOS,
management CSR headers and `tidefs_sume_io.ports`. Omit `--bios` to
inspect the hardware interface without compiling the BIOS. The BIOS
initializes DDR; it does not fetch storage grants. Use the private serial
management application below to supply grants. Keep the serial and JTAG
interfaces private.

The external `tidefs_sume_io` module implements neither storage nor
virtqueues. Supply the two-function PCIe endpoint, MACs, transceivers and
SFP+ reference-clock setup there. Match the generated declaration; it
is not an implementation. The module supplies the PCIe and MAC client
clocks and resets. It synchronizes physical link status to `sys`,
including a loss held long enough to reach the storage link. Until
`admission_complete` reaches PCIe, do not expose guest access to BARs
or issue DMA. Keep that boot permission separate from the two session
link permissions and from FLR. Route PCIe PERST to the endpoint, not to
DDR or the management CPU. Use the existing
[PCIe](#connect-the-shared-dma-requester) and
[MAC](#connect-the-storage-mac) contracts for data and reset behavior.

To invoke Vivado, additionally pass `--build`, `--io-source` for each
external source or XCI file, and `--timing-xdc` with the shell constraints
and the [held-payload CDC constraints](#constrain-the-pcie-clock-crossing).
Do not use the generated port declaration as an IP substitute. The
reference build has been elaborated and its BIOS cross-compiled. It has
not been placed and routed with those IP blocks or qualified on a board.

### Provision SUME from named storage owners

Build the [management application](firmware/sume_main.c) against the
reference build's generated headers and the same RISC-V toolchain:

```sh
root=$PWD
mkdir -p build/tidefs-sume-manager
make -C build/tidefs-sume-manager -f "$root/gateware/frame/firmware/sume.mk" \
    BUILD_DIR="$root/build/tidefs-sume"
```

On the trusted board console, load `tidefs-sume-manager.bin` at
`0x40000000` using the LiteX BIOS serial loader. Do not send grant bytes
until the application has started and the loader has closed the TTY. The
application uses binary serial at 115200 baud, 8-N-1. It does not print
keys, use a network management port, or write durable history on the FPGA.
A CRC detects transmission errors; it does not authenticate the supervisor.
Keep the console connection exclusive and physically trusted.

For cold deployment, start `"$install_dir/profile/bin/tidefs-sume-launch"
deployment.json` under the trusted, unprivileged platform supervisor.
Use the local serial character device in `serial` and the path to the
`tidefs-card-owner` executable in `peer`. In the top-level `block` and
`file` objects, set `selection` to the [manager's selection](#restart-the-local-manager),
`history` to its already enrolled private history file, and `frame_fd`
to an inherited whole-frame descriptor. For a Linux packet socket, set
`frame_interface` to the expected interface name. The launcher checks an
already bound, blocking `AF_PACKET`/`SOCK_RAW` socket with EtherType
`0x88b5`, the configured owner MAC, no vnet header and
`PACKET_IGNORE_OUTGOING=1`. Give each owner a dedicated interface. The
supervisor opens the sockets, then drops privileges before launching
TideFS. Don't rebind the sockets or repurpose the interfaces while the
owners are active. An already connected local `SOCK_SEQPACKET` peer can
still carry frames in fixtures.

To have the launcher open both raw interfaces itself, set `frame_interface`
and omit `frame_fd` in both port objects, and use `--open-ports`. Run the
installed launcher and its modules from a trusted path, not a checkout
writable by other users. For example, from a trusted supervisor that
already holds the fence stream and the filesystem key pipe:

```sh
/usr/bin/setpriv --reuid="$TIDEFS_UID" --regid="$TIDEFS_GID" --init-groups \
    --bounding-set=-all,+net_raw --inh-caps=-all,+net_raw \
    --ambient-caps=-all,+net_raw --no-new-privs \
    "$install_dir/profile/bin/tidefs-sume-launch" \
    --open-ports /etc/tidefs/sume.json
```

Use a non-root service account that can access the serial port, private
histories and Pool members. Only the launcher starts with `CAP_NET_RAW`.
It closes any partial set of sockets on failure. After opening both ports,
it clears its ambient, effective, permitted and inheritable capabilities
before it opens the serial port or starts an owner. The inherited frame
sockets still carry data; the owner cannot create another raw socket. The
fence stream, root key pipe, and board recovery procedure are unchanged.

For a TAP, set `frame_tap` to the expected kernel interface name. Use distinct TAP
names without packet information, vnet headers, or multiple queues. The
launcher checks the inherited TAP binding before starting either owner;
the supervisor is responsible for the frame format and network topology.
By default each port uses a separate Pool. In `file`, set `root_fd` to an
inherited pipe containing exactly 32 root key bytes followed by EOF. Put
no keys in the JSON.

For a local filesystem, you can unmount it in Linux and mount the same tag
again without detaching either virtio device. Keep the launcher running. The
owner starts a fresh FUSE session only after a successful unmount and drained
queues. Remounting does not return the Pool grant or reset either transport.
To retire the attachment, still unbind the guest driver and fence the card
before requesting handback. See the [quorum filesystem procedure](#attach-virtio-fs-to-a-quorum-filesystem)
for the additional quorum check on remount.

For two datasets in one Pool, set top-level `shared_pool`
to `true`. Both selections must name the same Pool UUID, name, and member
roster, but use distinct datasets, ports, and enrolled histories. The
launcher admits both datasets before boot and uses one mounted Pool owner
for both ports. It confirms neither handback until both ports drain and
the worker closes and exports the Pool. Run `--shared-pool` to check
wrong-dataset refusal and both devices across a cold reattach. Linux
writes and syncs an unnamed `O_TMPFILE` inode, verifies the destination
name is absent, and publishes the same inode with `linkat`. After a
directory sync and clean handback, a fresh guest checks the exact file
and the block payload written by the sibling device. Either
device can serve a read-only dataset or snapshot while its sibling is
writable. The Pool is opened read-only when both selections are read-only.
Set `read_only` for every snapshot; for a live volume it must match the
effective catalog property. A read-only filesystem does not replay or
publish changes, even when the volume can publish.

Run `linux/check.sh --paired-snapshots --wide-ddr` to verify both snapshot
identities and read-only access across a commit by either sibling.

#### Attach virtio-fs to a quorum filesystem

Use the [canonical three-voter filesystem](../../validation/clustered-filesystem/README.md)
to supply the file port. The block port still uses an independent named
volume. Use a dedicated frame socket for each port; the quorum file port
does not support TAP or `shared_pool`.

This port uses the same flat filesystem as the canonical quorum FUSE
mount. It can overwrite and resize existing files up to 4,032 bytes and
rename a file to a vacant name. It does not create, unlink, or hard-link
files. These are storage limits, not limits on the card's FUSE transfers.
To check resize and cold handback with Linux, run the clustered filesystem
`voter.py` fixture with `--litex-card PROFILE --guest-kernel KERNEL
--litex-card-resize`. Use `tidefsctl` from that profile and a kernel with
built-in virtio-fs and virtio-blk.

Keep `/run/tidefs` owned by root and not writable by the service account.
Grant the account write access to the `import` and `pools` subdirectories,
not the parent. The quorum filesystem uses the trusted runtime policy to
admit directory captures.

1. In `file.selection`, set `pool` and `dataset` to their 16-byte IDs and
   retain `card`, `owner`, `attachment`, and `minimum_generation`. For
   `export`, use `QuorumFilesystem` with `authority`, `uid`, and `gid`.
   Encode `authority` as the 32 bytes of the enrolled logical seed, not
   the moving filesystem root. Do not include local member paths, names,
   or `root_fd`. The generation floor for this port is a quorum applied index.
2. Set `file.quorum_cli` to the absolute path to the installed `tidefsctl`.
   Set `file.quorum_args` to the holder options used for
   `cluster filesystem-mount`, without that subcommand or a mountpoint.
   Keep the authenticated holder state and key files private to the
   launcher service account. [Enroll one history](#restart-the-local-manager)
   for this selection. Its binding includes the logical seed.
3. Before retiring the attachment, unmount virtio-fs and detach its Linux
   driver. Confirm the platform DMA fence and card drain as for a local
   attachment. The launcher reports clean handback only after quorum commits
   the return of that grant. Verify the reported closing index before
   handing the filesystem to another holder.

After a clean Linux unmount, mount the same tag again without unbinding
both devices or restarting the launcher. The file owner checks a fresh
quorum view under the same writer grant before accepting the new mount.
An unresolved edit blocks remount and grant return.

If the file owner reports an unresolved edit or the launcher loses the
handback receipt, do not erase or re-enroll its history. The local
`approved_root` recovery procedure does not apply to a quorum attachment.
Keep the old card fenced. If the file port drained cleanly, use
[receipt recovery](#recover-a-lost-quorum-handback-receipt). Inspect the
quorum reservation if the edit remains unresolved. Do not resume the old
guest after recall.

For a quorum-backed block port, use `QuorumVolume` under `block.selection.export`.
Set its `authority` to the 32 bytes of `roster_seal` from a confirmed
`tidefsctl cluster volume-status --json` response. Use that response's Pool
and dataset IDs. Set `block.quorum_cli` to the installed `tidefsctl` and
`block.quorum_args` to `--deployment`, `--holder`, `--private-key`, and
`--state-dir` with their values. Keep the key and state private to the
launcher account. The block port uses no local member or consumer socket.
Enroll a separate history for the port. Its generation floor is a quorum
applied index, not a local Pool generation.

Linux sees one aligned 4 KiB data segment per request. The port supports
read, write, and flush. Discard and write-zeroes are not advertised. A
successful write already has a quorum receipt, whether or not Linux
negotiated flush. Quiesce Linux, detach the block driver, and fence its DMA
and MAC before requesting handback. An unconfirmed write or a missed
retirement receipt is not a clean export. Keep the old card fenced and its
history intact; inspect the exact reservation with `volume-status`. Do not
use local root approval on this port.

When both ports use quorum storage, the launcher checks both enrolled
histories before starting either owner. If it reports that a history is
unavailable, keep the history intact, stop any old launcher using it, and
resolve any recorded handback before retrying. This check does not reserve
either history or authorize a grant; each owner still checks it under its
own lock.

For dual quorum, the launcher collects the complete prepared block grant
before it starts the file owner. If block admission fails, it does not
start the file owner or send `BOOT`. If the file owner then refuses
admission, the launcher can return the prepared block grant without sending
`BOOT`. An `unused-return` event reports the exact committed return; the
launcher still exits with an error. If the launcher sent `BOOT` but did not
receive its acknowledgement, keep both histories intact and fence the card.
That timeout does not prove that the card remained idle. To test both cases
with the installed profile, run `voter.py` with `--litex-card-both
--litex-card-preboot` instead of `--litex-card-packet`.

#### Recover quorum virtio-fs after a guest stops abruptly

If the guest stopped before unmounting virtio-fs, do not report an ordinary
`F` retirement. Have the platform supervisor exclude the old guest from the
file function, complete function-level reset, fence its DMA and drain its MAC.
Only then send `X` to the launcher's private fence stream. The launcher waits
for a successful `RETIRE_FILE` response and the exact quorum return before
reporting `guest-loss-handback`. That event permits a new holder; it does not
mean that the guest unmounted or that unsynced operations were saved.

This path needs a live independent quorum file owner. It does not apply to
local or shared Pools. A partial exchange, an unresolved edit or a missing
retirement response leaves the history unresolved. Keep the port fenced and
retain the original history. Guest exit, EOF and Linux driver unbind alone
are not fencing evidence.

Run the installed-profile `voter.py` fixture with
`--litex-card-file-guest-loss`. It kills a guest after a synced rename and
checks the exact file under a new holder. Add `--litex-card-lost-edit` to
withhold an edit reply and verify that the same recovery request cannot
release the unresolved writer. Neither case qualifies physical fencing.

#### Recover a lost quorum handback receipt

With two independent quorum ports, a missing owner receipt after the card
acknowledges retirement produces `handback-unresolved` for that port and
session, without a closing index. Give the launcher the other function's
fence only after verifying that function's own reset, DMA isolation and
MAC drain. Its grant can still return normally. The launcher exits nonzero
even if the second return succeeds. This does not apply when the card's
serial response is missing or uncertain; in that case, stop issuing serial
commands and keep the affected histories for recovery.

If you lost the receipt after the holder saved its drain checkpoint, keep
the old card fenced.
Stop its supervisor and keep the original private history, deployment,
holder key, and holder state. Use the same non-root service account and
the original port configuration, before changing it for a successor. For
the block port, run:

```sh
tidefs-sume-launch --recover-block-return "$SESSION" /etc/tidefs/sume.json
```

For the file port, run:

```sh
tidefs-sume-launch --recover-file-return "$SESSION" /etc/tidefs/sume.json
```

Use the port's recorded `SESSION` from [history inspection](#recover-a-busy-attachment)
if the `admitted` event is missing or stale. Recover each port separately.
Neither command opens the card,
serves storage requests, or acquires a grant. The launcher uses the
original holder's authenticated drain checkpoint to confirm the exact
recorded return with quorum. A `recovered-handback` event reports the
closing index after the card history is synced. You can then configure the
next holder and boot the card normally.

If the command refuses, keep the history intact. It cannot resolve an
uncertain write or edit, a missing drain checkpoint, or a busy history
written by an older launcher that did not record the quorum grant. Neither
command accepts a local `approved_root`.

The top-level `map` contains `region` (511 for this design), the virtio-fs
mount `tag`, and `block` and `file` objects. Each object supplies
`dma_base`, `dma_limit`, `card_mac`, `owner_mac`, `attachment`, and `timeout`
in system clocks. Use the same MAC addresses and attachment IDs as the
owner selections. Derive the DMA ranges from the external endpoint's
actual host mappings, never from a guest request. The map contains no keys.
Give each port a nonempty DMA window with both endpoints aligned to 4 KiB,
two distinct nonzero unicast MAC addresses, a nonzero attachment ID and a
timeout of at least 512 clocks. The launcher checks the map before it opens
the card or starts either owner. The card still checks the map independently.

For [explicit recovery](#recover-a-busy-attachment), include the exact
`retired_session` in each affected selection and an `approved_root` beside
it with the `generation` and 64 hexadecimal digits in `digest`. Send `R`
on the launcher's private standard input only after fencing the old card
and its DMA and stopping its owners. The launcher checks every requested
root before confirming any of them. It does not choose a root for you.

For `shared_pool`, specify `retired_session` for both selections. Use
the exact numbers recorded in the histories, even if a crash between
history writes left one clean. At least one history must be busy. A
history with a torn or invalid record still stops admission; do not edit
it to force a restart. To inspect the candidate, run `tidefs-sume-launch
--probe-paired-root` with the same configuration, frame descriptors and
key pipe, but omit both `approved_root` entries. Send `R` only after
fencing. This prints the selected generation and digest without opening
the board, activating a writer, or changing either history. Validate the
candidate before approving it. To recover, run without the probe option,
supply the identical approved generation and digest on both ports, and
send the fence again. The launcher checks the selected root again under
the retained import claim before admitting either port.

`linux/check.sh --recover-paired --wide-ddr` kills the shared owner after
Linux syncs both datasets, checks refusal without both exact sessions and
matching root approval, and verifies both datasets on the successors.

Wait for the JSON `admitted` record on stdout before letting the guest
probe the devices. The record includes both session numbers. For final
retirement, send one `B` or `F` on the same private standard input only
after excluding that function, completing FLR, fencing old DMA, and
draining its MAC. The launcher emits a JSON `handback` record only after
the corresponding owner returns a matching durable report and exits
successfully. A nonzero exit is not proof of fencing or a clean handback.

For `shared_pool`, pass `--replace-pair` to keep the serial connection open
between paired owners. Fence and retire both functions as above, and wait
for both `handback` records. The launcher holds the history locks but no
Pool import between owners. Send `P` to reopen the same selections using
the sealed map. Wait for a new `admitted` record before releasing either
function to the guest. The card enables both links in one register write
after it verifies both installations. The launcher does not accept a
change of dataset identity or replace only one member of a pair. Close
the input after both final handbacks to stop without reopening.

On an uncertain command, keep both functions excluded and use explicit
paired recovery after stopping the old card, DMA and worker. Do not retry
`P` or infer rollback from a missing reply. Run
`linux/check.sh --replace-pair --wide-ddr` to exercise this lifecycle.

For independent-Pool live replacement, run the lower-level [`sume_control.py`](linux/sume_control.py)
under a supervisor that starts and replaces the owner processes itself.
Pass the serial device, the board map and the two private grant streams
in block/file order. The supervisor sends a single `B` or `F` on the broker's private standard
input only after it has excluded the selected guest function, completed
FLR, fenced old DMA and drained that MAC. The broker sends `D` to that
owner only after a positive retirement. Require a clean report and exit
from each manager separately; serial success alone does not prove a clean
Pool export. Losing a reply is not permission to retry, reset or release
mappings. Leave the unresolved history for explicit recovery. Restarting
the broker or application does not reattach to an already-running board.

For live replacement, give the broker `--replacement-fd` with a connected,
private Unix `SOCK_SEQPACKET` descriptor. Keep the affected guest function
excluded through the following exchange; the other function can keep
serving I/O:

1. After FLR, DMA fencing and MAC drain, send `rB` or `rF`. The reply
   echoes the request and appends the manager's 64-byte durable handback
   report. Verify the manager's separate report and successful exit.
2. Start a successor with the same enrolled attachment history. Send
   `aB` or `aF` with its private grant stream in a single `SCM_RIGHTS`
   message. The broker checks the attachment identity, next session and
   generation against the old owner's durable report. An `xB` or `xF`
   means the grant was rejected without sending a command to the board.
3. Wait for the echoed admission request and the successor's 8-byte
   little-endian session number. Only then let the guest reprobe the PCI
   transport. An absent reply is not a rejection; treat the grant as
   unresolved. Do not retry it or release its DMA mappings.

`linux/check.sh --provision --wide-ddr` tests cold provisioning, readback
and lost retirement replies. `linux/check.sh --replace --wide-ddr` tests
live replacement and continued sibling I/O with real named owners and
Linux. Both use a private PTY and the freestanding serial handler in the
LiteX carrier. Neither runs the RISC-V binary or physical UART on a card.

### Provision the card from LiteX

Use [BoardCard](rtl/board.py) in a LiteX shell. Call
`card.connect_ddr(soc.sdram.crossbar)` before finalization. Reserve its
configured DDR staging region from the CPU, other DMA masters and memory
tests. Hold `ddr_admitted` low until the platform has initialized DDR and
verified that reservation. This signal is synchronous to `sys`; keep it
high until a coordinated cold reset. A runtime fault requires fencing and
recovery, not an independent reset of the controller.

Connect the trusted manager to `card.bus` in `sys`. This 512-byte window
must not be accessible from either guest function or from guest DMA. The
board interface decodes the full 30-bit Wishbone **word** address. The
reference `board_card` and `ddr_sim` builds place it at byte address
`0x20000000` and reserve DDR region 511. The lower-level `virtio_card`
test top exposes the inner 7-bit register address instead. See
[the management driver](#use-the-management-driver-in-board-firmware)
and the [Linux board model](linux/card.cpp) for the bus adapter.

Drive `cyc`, `stb`, `adr`, `we` and `dat_w` on the generated `mgmt_`
ports. Set `sel = 15`, `cti = 0` and `bte = 0`. Keep the request stable
through `ack` or `err`; the inner slave inserts one wait cycle and a
board-side rejection can terminate immediately. Sample `dat_r` on the
acknowledging edge. An address outside the window, an unadmitted DDR
reservation, or a write of the wrong region returns `err` with zero
data, without reaching the inner slave. After any failed or interrupted
setup sequence, write zero to word 31 before restarting it.

Write words 0–29, then 64–72, in order, least significant word first.
Write 1 to word 30 to lock the map. A manager that skips the mount tag
cannot lock the map. Lock rejects further map writes until cold reset. Only a
new block grant can increase the sector count. The card reports zero
capacity before lock and ignores guest writes to unbound functions.
None of the resource or grant words support readback.

| Word | Value |
| --- | --- |
| 0 | [DDR region](#connect-the-three-ddr-ports), 0–511 |
| 1–2 | Initial block capacity in 512-byte sectors, a nonzero multiple of 8 below 2⁵⁴ |
| 3–7 | Block serial, 20 bytes in wire order |
| 8–11, 12–15 | Block, file: 64-bit DMA base then exclusive limit. Both must be 4 KiB aligned, with base below limit. |
| 16–22, 23–29 | Block, file: local MAC, peer MAC and nonzero attachment ID (two words each), then reply timeout in system clocks (at least 512) |
| 64–72 | Guest virtio-fs mount tag, nine words in byte order, first byte in bits 7:0 of word 64 |

Choose a distinct name per filesystem function visible to the guest.
Use 1–36 bytes of printable ASCII (`0x21`–`0x7e`) and fill the rest with
zeros. A full-width tag has no terminator. Until lock the guest reads
zeros at `0x300`–`0x323` on function 1. After lock, reset of either
function and replacement of either storage owner leave the tag intact.
The name does not select a dataset or change the file protocol.

Use distinct nonzero unicast addresses on each link. Place the first
wire byte in bits 7:0 and set the unused top 16 bits to zero. The card
checks the values, not the manager's ownership of RAM or storage. Scope
DMA ranges to the corresponding PCIe function and authorize them in the
endpoint. Only share memory between functions when the same guest owns it.

### Install or replace a storage session

Use the [management bus](#provision-the-card-from-litex). The two file
queues share one grant. Select one column for the entire transaction.

| Operation | Block word | File word |
| --- | --- | --- |
| Write session, generation and key, in that order | 32–43 | 48–59 |
| Write sector count, low then high | 44–45 | Not used |
| Install | 46: write 1 for writable or 2 for read-only | 60: write 1 |
| Write 1 to retire | 47 | 61 |
| Read accepted generation, low then high, while drained | 46–47 | 62–63 |

Read word 31 for status. Bit 0 indicates lock. Bits 1–2 indicate bound,
3–4 fenced, 5–6 synchronized DMA quarantine, and 7–8 online. Block comes
first in each pair. A status read doesn't change the pending sequence.
Writing zero to word 31 discards any pending sequence, not a live grant.
A block driver reset alone changes neither access mode nor capacity.

Use the sector count returned by the pinned owner. The first grant must
match the boot map. A replacement can keep the same count or increase it
at a strictly newer Pool generation. After growth, require the next
owner to open above the previous closing **Pool** generation. Don't use
`volume resize`'s `generation` as the floor: it describes the volume root,
not Pool changes such as setting `access.readonly`. Check the requested
size and the same serial before installing the grant. The card rejects
shrink, partial grants and counts outside the initial alignment and size
limits. Both capacity words change on the same successful install edge.
There is no live resize notification: detach the driver before retiring
the grant and reprobe after installation.

Run `linux/check.sh --grow --wide-ddr` to exercise this procedure with
independent Pools. Linux keeps virtio-fs mounted and syncs a file while
the block function is offline. The volume grows from 128 KiB to 2 TiB
plus 8 KiB without allocating the sparse extension. Linux checks the exact
sector count, reads the final two blocks as zeroes, and syncs a write above
sector 2³². A cold boot checks that write, the untouched low-sector alias,
the remaining hole, end-of-device, and the filesystem data. This result is
from the wide-DDR LiteX model with Linux 6.8.0-155-generic, not a physical card.

A cleanly exported volume can shrink offline if the removed range is
unmapped. Boot a cold card with a new grant to expose the smaller capacity;
an in-place replacement still refuses shrink. `linux/check.sh --shrink
--wide-ddr` checks that cutting off a mapped block changes neither media
nor history. After a successful shrink, Linux verifies the new end of the
disk, the last mapped block, and the same virtio-fs data.

For the first grant after lock, start at step 3. To replace one session:

1. Stop guest I/O. [Reset the function](#connect-the-virtio-functions),
   wait for the drain, and stop BAR traffic to it. Keep the MAC clocks
   running and finish any accepted TX frame. Set `net_online` or
   `file_online` low. If the DMA requester reports quarantine, follow the
   [isolation procedure](#connect-the-shared-dma-requester) instead.
2. Retire the grant. This clears the active key register, not the last
   session number or generation. Revoke the peer's old rights, including
   open file handles. Resolve uncertain writes at the recovered root.
   Don't replay them on a fresh owner.
3. Keep the link offline. Write the grant words in ascending order:
   a strictly increasing 64-bit session number, a nonzero 64-bit generation
   at least as high as the accepted generation, and a nonzero 256-bit key.
   For block, append the 64-bit sector count. Send the low word first for
   each field.
4. Install the grant. Check the acknowledgment and the bound bit before
   taking the link online and enabling the driver. Success clears the fence
   and restarts the operation counter. Commit consumes the staged grant
   even on refusal. Restage all 14 block or 12 file words before retrying.

Neither install nor retirement succeeds during a BAR access to that
function, reset, drain, nonzero device status or while online. The
[attachment controller](rtl/link.py) doesn't select a root or prove that
the old peer stopped. Keep session numbers and generation floors durable
outside the FPGA. A cold reset forgets both. Never reuse a session after a
peer restart.

### Use the management driver in board firmware

Build [the freestanding driver](firmware/card.c) as C11. The Linux
[board model](linux/card.cpp) calls the same driver, including for
independent replacement of both owners. The driver needs no C library,
allocator, clock or network stack. The platform supplies two callbacks:

- `transfer` performs one full-width Wishbone Classic transaction. It
  returns `TIDEFS_ACK` on ACK, `TIDEFS_REFUSED` on definite ERR, or
  `TIDEFS_UNCERTAIN` if no trustworthy result was received. Do not retry
  a write internally after a missing response.
- `enable` gates only the selected storage link. Drive its online input
  from that permission **and** synchronized physical link status. On a
  disable, the gate must be effective before the next bus transaction.
  Keep clocks running for drain. Neither callback is guest-accessible.

Hold guest BAR traffic during admission and serialize driver calls. After
cold reset, pass the resource map and two complete private 77-byte owner
records to `tidefs_boot`. It only permits either link after installing and
checking both grants. DMA mappings and DDR reservation remain platform
responsibilities. To replace a grant, stop guest I/O, reset the selected
function and call `tidefs_retire`. Only after positive retirement and
link drain send `D` to the old owner. Use `tidefs_rebind` with the actual
prior grant and the authenticated replacement record after clean handback.
Preserve custody of each active record as secret material and discard
it when the platform no longer needs it.

After any failure keep the affected function isolated. The driver does
not retry an ambiguous transaction, undo a committed install or certify
clean export. If an install happened but confirmation was lost, the port
can still be bound with its link disabled. Inspect the board and recover
storage authority before trying again. `--contention` checks that an
invalid second grant cannot release either link, lost install or readback
cannot enable a link, and lost retirement cannot report success.

### Connect the storage MAC

Connect each [frame bridge](rtl/mac.py) to a 64-bit 10 GbE client port
modeled on Xilinx PG072 v15.1. Supply the MAC, FCS insertion and removal,
PHY and transceiver. Use `net_*` for block and `file_*` for the filesystem.
In a LiteX SoC provide the `net_tx`, `net_rx`, `file_tx` and `file_rx`
clock domains alongside `sys` and `pcie`. The generated Verilog uses these ports:

| Clock | Signals | Nominal frequency |
| --- | --- | --- |
| `clk` | DDR, `mgmt_*`, `*_online`, `*_fenced` | 100 MHz |
| `pcie_clk` | BAR, DMA requests and completions, IRQ, FLR, `*_reset_done`, `*_quarantine` | 125 MHz |
| `net_tx_clk`, `file_tx_clk` | Respective `*_tx_*` signals | 156.25 MHz |
| `net_rx_clk`, `file_rx_clk` | Respective `*_rx_*` signals | 156.25 MHz |

Assert `cold_reset`, `pcie_reset`, and all four MAC-domain `*_reset`
inputs together while the endpoint and MACs are isolated. Each reset is
active high and synchronous to its clock. Hold them until every domain
has sampled reset.
Release each synchronously. Resume at a frame boundary after all resets
have cleared. Don't reset one side of a bridge on link loss or function
reset. Supply link status in `sys`, not a raw asynchronous pin. Latch
loss long enough for the card to observe it even if a MAC clock stops.

For the block port:

- Transfer `net_tx_data` when `net_tx_valid` and `net_tx_ready` are high.
  The bridge holds stalled words and emits a complete frame without gaps.
  `net_tx_keep` is `0xff`. `net_tx_last` marks the final word. Tie the
  PG072 transmit abort input `tx_axis_tuser` low.
- Present `net_rx_data` with `net_rx_valid`, lane zero first. There is no
  RX ready signal. Assert `net_rx_last` on the final beat. Connect PG072
  `rx_axis_tuser` to `net_rx_good` (high for good). Check the polarity if
  you use a different MAC. The bridge pulses `net_rx_drop` on the last
  beat of a frame rejected for a short lane mask (`net_rx_keep != 0xff`),
  wrong length, bad status or lack of buffer space. This pulse doesn't
  count later rejections by the [storage engine](rtl/link.py).
- Provision the block MAC pair in words 16–19.
  [Install the session](#install-or-replace-a-storage-session)
  for one authenticated owner of the exact volume and root.
  The replay uses test values, not a key exchange or production secrets.
- Set `net_online` while the link can carry the operation. Set
  word 22 to a reply budget in card clocks (at least 512) covering
  the peer's storage latency, return frame, clock crossing and tag check.
  The timer starts after the MAC accepts the last TX beat. If TX stalls,
  drain the MAC or isolate and reset the whole path. A timeout cannot
  withdraw the offer.

Each port has one TX slot and two RX slots in dual-clock RAM. Each slot
has its own publish and return toggles. Constrain each clock and inspect
both stages of every `ASYNC_REG` synchronizer after implementation. Don't
exempt the path between the stages from timing. The [crossing test](rtl/mac_tb.sv)
in `gateware/frame/rtl/check-queue.sh` stops clocks, changes clock ratios,
overloads both RX slots, and checks stalled and malformed frames. It
doesn't test physical timing, reset distribution or metastability.

The block port uses the following wire format. One request frame permits
one reply. Each frame has a 128-byte header,
zero or one 512-byte sector, then a 32-byte keyed BLAKE3 tag covering
all preceding bytes. Only write requests and read replies include sector
data. Integers after the Ethernet header are little-endian.

| Bytes | Field |
| --- | --- |
| 0–15 | Destination and source MAC, EtherType `0x88b5`, version 1, request 1 or reply 2 |
| 16–39 | `TIDEBLK1`, session and attachment (8 bytes each) |
| 40–55 | Operation number and first sector (8 bytes each) |
| 56–63 | Total bytes (4), zero-based sector ordinal (2), read 0, write 1, flush 2, discard 6 or mapping-preserving zero 7 (1), flags (1) |
| 64–95 | Previous request tag or zero for ordinal zero. Replies echo the current request tag. |
| 96–127 | Generation (8), volume serial (20), zeros (4) |

Flag bits 0, 1, 2 and 3 mean reply, stable, negotiated flush and refused.
Other bits are zero. Discard and zero carry the validated range in one header, with
ordinal zero and no sector payload. The named owner publishes the edit before
replying successfully. Require stable on the final write, flush, discard or zero reply,
even when the driver declines flush. Releasing a logical mapping does not
erase physical media contents. `net_generation` tracks the accepted
version. A read uses one snapshot. A write prefix cannot advance it.
Only a terminal write, discard, or write-zeroes reply can replace `stable`
with `refused`. The named Pool sends this reply when space admission
fails before staging the edit. The reply must echo the request's generation.
The card returns a virtio-blk I/O error for that operation and keeps the
attachment usable. An error during publication still fences the session.
Update the named owner and card together; older card logic rejects range
refusals.
The link authenticates data but does not encrypt it or implement cluster
membership. It is a private attachment, not a node transport protocol.

If a reply times out, the card resends the same frame once. The peer
returns its cached reply without repeating the storage call. If both
attempts fail, the link goes down mid-operation, or a function reset
interrupts an active exchange, `net_fenced` blocks further remote I/O.
Function reset preserves that fence and the operation counter. To resume,
[replace the block session](#install-or-replace-a-storage-session).
A peer exception stops the replay rather than simulating recovery.

Run the named Pool pressure test on a disposable Linux QA system. In a
private mount and network namespace with a private `/run/tidefs`, run
`python3 -B gateware/frame/linux/prefill_space.py "$profile/bin/tidefsctl" "$scratch"`
as root. `$scratch` must be empty and dedicated to this test. After native
TideFS exports, give the unprivileged carrier account access to the
private `/run/tidefs/{import,pools}`, `$scratch/member` and `$scratch/space.json`.
Keep `space.json` owner-only: it contains the disposable Pool key. Then run
the following as that account in the same namespace:

```sh
TIDEFS_TEST_SPACE_POOL="$scratch/space.json" \
  sh gateware/frame/linux/check.sh --block-space-refusal --wide-ddr \
  --profile "$profile" "$kernel" builtin
```

Supply absolute paths. The test checks terminal write and write-zeroes
refusals at the old generation, exact unchanged bytes, and a successful
flush. It releases the file reservation and retries the refused write
on the same attachment. After a clean handback, a fresh guest checks
both devices. Delete the disposable Pool and key when finished. Do not
pass an existing Pool to this test.

### Connect the filesystem MAC

Connect `file_*` to a second MAC with the same stream handshakes as
`net_*`. Provision a distinct key, session, attachment and address pair.
Set the file generation to the mounted owner's Pool generation at grant
time. This identifies the export, not the latest write. Use the [clean
handback](#serve-a-named-dataset-on-a-private-link) for the next floor.
Set word 29 to cover the longest dispatch, including sync and the peer's
handling of both queues.

[FileLink](rtl/file_link.py) alternates between ready queues at frame
boundaries. It holds the selected frame across stalls, including a stalled
first beat. Each queue has its own counter, retry buffer and tag checker.
Both decoders see the same RX stream. The authenticated protocol identifier
selects the queue. Neither queue waits for the other's reply.

Use the block frame format with these changes:

| Bytes | File interpretation |
| --- | --- |
| 16–23 | `TIDEFUS1` for the request queue or `TIDEHIP1` for priority |
| 40–47 | Operation number within this queue, shared by upload and fetch |
| 48–55 | Exact request length and writable capacity, 4 bytes each |
| 56–59 | Length of this transfer rounded up to 512 bytes, at most 264 sectors |
| 62–63 | Upload 1 or fetch 0. Bit 0 of the flags marks a reply. Bit 1 confirms dispatch on the last upload reply. No other flags. |
| 96–123 | Export generation and the fixed protocol field `tidefs` padded to 20 bytes with zeros, not the guest mount tag |
| 124–127 | Exact FUSE response length on the last upload reply. Zero elsewhere. |

Send request sectors in order, zero-filling the last sector. The peer must
validate the entire request before dispatch. It must save the result and
return the same answer to an identical retry. The card fetches the saved
reply in sectors under the same operation number. The first request of
each direction starts a fresh tag chain. A priority forget ends at the
upload acknowledgment, with no fetch. Confirmation means the peer handled
the request. It does not imply success or replace a FUSE sync operation.

An invalid length, a failed transfer or a function reset after admission
fences the file session. When the storage link fences, the card completes
checked ordinary requests with `EIO` and consumes forget requests locally;
neither queue may start another network request. This is not a PCIe DMA
fault. A function reset alone cannot clear `file_fenced`. Block traffic
may continue. Use the approved-root recovery procedure if the owner cannot
certify handback.

The [file peer](peer/src/file.rs) checks the authenticated
packets and caches the last answer on each lane. The [Linux boot](#boot-linux-against-the-litex-card)
passes each complete FUSE message directly to the named Pool dispatcher
used by `tidefsctl filesystem guest`. The storage peer never sees guest
memory or virtqueues. The separate [Join fault replay](replay/rtl_join/guest.rs)
feeds a private ring pair to `FileExport::open_with_file_port` and clocks
a second simulator for the storage-side Join port. Its single-frame member,
one-page buffers and single `FORGET` limit do not apply to the Linux boot.
Neither test provides a production network service.

### Connect the three DDR ports

Reserve one aligned MiB of DDR. Set management word 0 to the upper 9 bits of
its 24-bit **word** address. Keep the reservation until all three queues
drain. The card fixes each offset. A guest pointer, sector number or
packet length cannot move a queue into another queue's space.

| Native port | Queue | Byte offset in region | Maximum payload including headers |
| --- | --- | --- | --- |
| `hip_ddr_*` | Filesystem priority | 0 | 132 KiB |
| `fs_ddr_*` | Filesystem ordinary | 256 KiB | 132 KiB |
| `ddr_*` | Block | 896 KiB | 128 KiB of sector data |

Before finalizing a LiteX SoC, call `card.connect_ddr(soc.sdram.crossbar)`
once on the [VirtioCard](rtl/virtio.py) instance. The card requests three
256-bit bidirectional ports in `sys`. The standard LiteDRAM crossbar can
adapt them to a wider controller. A port must represent all 24 address
bits in 32-byte words; the card zero-extends the address on larger ports.
Reserve the 1 MiB aperture inside the first 512 MiB even if the controller
can address more. Don't drive those ports from another controller.

Each command is terminal, so a width converter must not wait for a
following half-beat. Return one data event per accepted command, in order,
on a later clock. Make writes visible to the following read pass. A guest
function reset must not reset the converters, crossbar, controller or PHY.
Coordinate `cold_reset` with the whole memory path after DMA fencing.

The [simulation build](rtl/ddr_sim.py) uses the upstream LiteDRAM crossbar,
controller and `SDRAMPHYModel` at 100 MHz `sys`, DDR3-800 and four phases.
The default model uses two x16 parts and a 256-bit controller port. Run
`linux/check.sh --recovery --wide-ddr` to use four x16 parts and a
512-bit controller port instead. The scoreboard checks the converted user
ports separately from the one shared controller, so a converter can have
buffered data ready without creating a second physical bus owner. Use
`ddr_sim` only for simulation; it doesn't qualify PHY calibration or
board timing.

### Stage filesystem packets in DDR

[FileService](rtl/files.py) packs each request across descriptor boundaries,
zero-fills the last DDR word and checks the full readback before sending a
byte to the MAC. The storage owner sees the exact packet size and writable
capacity, not guest addresses. It must check the arguments, permissions,
session and storage outcome.

The card checks the returned copy, length, error field and request ID
before writing guest memory. A valid FUSE error has a 16-byte header
and no body. A framing or verification failure stops the function without
a used-ring entry. It does not undo a remote operation.

### Stage block payloads in DDR

[PayloadStore](rtl/payload.py) sends guest writes and storage reads
through the block extent. It hashes each 4 KiB page before storage in DDR,
then captures the entire DDR return burst in block RAM. It hashes the
captured bytes again. The last partial page gets zero padding at the hash
input only. This is a check on a temporary copy of raw sectors, not a
canonical frame check or evidence of durability.

The card releases the captured copy only if all pages match. A mismatch
returns an I/O error without issuing a storage write or changing guest
read data. Cancellation stops delivery but drains outstanding memory
traffic. A missing return prevents reuse. Reset the whole memory path
before asserting `cold_reset` if a transfer can no longer retire.

`check-queue.sh` also runs the [extent test](rtl/payload_tb.sv). It
checks the full 128 KiB block payload and 132 KiB file packet, rejection
of one more word, a partial last page, damage to the final word and
cancellation with either a stalled command or an outstanding write.
The [control proofs](../../proofs/guest-queue/README.md#block-payload-staging)
check the native port and storage handshakes separately.

### Own a guest split ring

[SplitQueue](rtl/virtqueue.py) fetches a direct descriptor chain, checks its
spans and transfers the request and response. The service sees only bytes,
not DMA addresses. It must parse the operation, enforce access policy and
establish any required storage guarantee before replying. This is the queue
engine, not a PCIe endpoint or a storage backend.

1. Bind a fixed, authorized `[base, limit)` mapping with `bind_valid` while
   `stopped` is high. Set `block` for the block queue, `hiprio` for the
   priority file queue, or neither for the ordinary file queue. Supply the
   three table addresses, a power-of-two `slots` count up to 128 for the
   standalone engine (64 on the card) and the `start_cursor`. Protect
   other queues' tables separately. The owner checks the used index before
   asserting `ready`.
2. Assert `poll` when `ready` is high. An empty poll pulses `empty`. Otherwise
   the engine copies the direct chain and checks all extents before sending
   the request. Use at most 64 nonempty, disjoint spans. On a block queue,
   the first 16 readable bytes form the header. The last writable byte holds
   status. Either can share a span with data. The queue counts only the
   data part of each span against the limits of 32 segments and 4 KiB per
   segment. Send data in one direction only.

   The file layout allows up to 132 KiB in each direction. The
   40-byte input header can cross spans. The ordinary queue needs at least
   16 writable bytes. The priority queue accepts no writable bytes in the
   TideFS forget-only profile. The file service must check the opcode and
   sizes. This profile does not support `FUSE_INTERRUPT`.
3. Accept the low `request_size` bytes on `request_valid && request_ready`
   through `request_last`. The first block beat delivers the complete
   header, even if it crosses spans. `input_bytes` includes the header.
   `capacity` excludes block status. Return `reply_length` and `reply_status`
   with `reply_valid`, then supply the low `output_size` bytes on each
   output handshake. Block success fills the grant exactly. A block error
   writes only status. The used length counts consecutive bytes written from the
   start of the writable buffers. On error this is zero if the card skipped
   a nonempty data buffer, or one if status was the only writable byte.
   An ordinary file reply includes a 16-byte header and may
   be shorter than the grant. Return zero bytes for forgets.
4. After `published`, poll again for notification suppression and more
   work. Use `interrupt`, not `published`, to notify the host. A DMA fault
   or malformed chain fences the queue. Assert `stop` to cancel, then wait
   for `stopped` before unmapping. The service must drain on `service_flush`
   and signal `service_idle`. Don't use `cold_reset` with live transfers.

At the standalone queue boundary, the [shared requester](#connect-the-shared-dma-requester)
or its test substitute accepts `dma_valid && dma_ready` and reports one
later `ack_valid` per logical command. It transfers `dma_size` bytes at
`dma_address`, including unaligned accesses, and preserves byte order. A
write acknowledgment means ordered retirement, not acceptance into a FIFO.
An `ack_failed` store may have changed RAM. A lost acknowledgment prevents
reuse. An already offered index write can still reach RAM during reset.

With the gateware environment active, run these checks from the repository
root:

```sh
proofs/guest-queue/card.sh
gateware/frame/rtl/check-queue.sh
```

The [testbench](rtl/queue_tb.sv) uses guest mappings from the
[Rust owner](replay/queue_vectors.rs). It also moves framing in those
mappings to exercise every header split and a shared status byte. On a
failed read, it checks the used length independently because the software
owner counts the status store despite the gap. It injects endpoint faults
and reset at each transfer stage. The service data comes from the test,
not a storage peer. The [formal checks](../../proofs/guest-queue/README.md#card-dma-and-publication)
cover span admission, header assembly, DMA and publication separately.

### File-backed Join through clocked RTL

`FrameVerify` implements one
`VerifyIO` slot. It captures the manifest and command identity, then sends each
accepted word both to the representation checks and to the clocked hash engine.
A clean frame in Join mode stays pending until the receipt-valid bit is set
with the captured session, operation, ticket, binding handle **and** digest.
An addressed abort suppresses a receipt on the same edge. An offered result
stays unchanged until reset or take.

`JoinSlot` connects that
slot to the file transport's 128-byte Join descriptor. The file session uses
the queue position to supply the canonical registration (expected descriptor,
dataset and logical payload length). Separately, `stored_match` confirms that
the proposed bytes equal the **raw** descriptor stored at that position. If
they differ, the dispatcher refuses the observation without starting a read
or producing a completion. This also prevents a corrected copy from starting
a write whose stored descriptor is malformed.

The slot owns `command_consumer`, the absolute 64-bit position of its next
command. The file adapter looks up a record at that position without consuming
it. A descriptor response carries its absolute position, **not** permission to
advance the producer. Position 64 and position 0 use the same ring cell but
are not interchangeable.

To publish submitted records, the host snapshots the session and one-past
producer with `ReceiptSession::command_publication`. It writes two full
32-bit words to the [command producer port](rtl/ports.py):

| Offset | Effect for the addressed open session |
|---|---|
| `0x050` | Stage the low word. No new command is visible. |
| `0x054` | Combine this high word with the staged low word and commit the pair. Write it even if the high word is unchanged. |

A commit cannot move backward or put the producer more than 64 entries ahead
of the consumer. Repeating the current position is harmless. A high-word
attempt consumes its staged low word even when the value or byte mask is
invalid; retry with a complete pair. Reset and session replacement discard
the staged word. A descriptor racing a commit sees the old producer until
the next edge. These are synchronous write-port checks, not PCIe posting,
DMA ordering, or a full MMIO register bank.

The command and receipt producers and the completion consumer use the same
[LiteX cursor](rtl/ports.py). Its [Rocq proof](../../proofs/frame-join/RingCursor.v)
compares every write acknowledgement and the final cursor state with a
specification that remembers only the published position and an optional low
word. Run `gateware/frame/rtl/check-ports.sh` for the register proofs and
`gateware/frame/rtl/check-join.sh` for the integrated hardware replay.

Both positions start at zero in a fresh session. A valid admission advances
the consumer on the start edge; a malformed stored head keeps its position
until its error completion transfers. An out-of-order record spends neither
read nor completion credit. The slot cannot close admission while a committed
head remains unconsumed. A closed slot cannot publish new work. These positions
are separate from operation IDs.

To read the device consumer, `ReceiptSession::read_command_consumer` reads
`0x05c` (high), `0x058` (low), then `0x05c` again. If the high word advances,
the host discards the low word and starts another triple. The observed high
is a lower bound for that retry. Three carries return `WouldBlock`; a high
word that decreases within or between attempts returns `InvalidData` without
another read. On a non-wrapping counter in one incarnation, a successful
sample equals the full position at the middle read.
A refused read is an error, not a cursor of zero. Reads are allowed for the
addressed session while open or draining, but not after release or reset.

The host's register offsets and the [read decoder](rtl/join.py)
follow the same [word map](../../proofs/frame-join/PositionRead.v). An invalid
address, reserved lifecycle value, or read coincident with arm, close, release,
reset, or a register write returns no acknowledgement and zero data. Run
`gateware/frame/rtl/check-position-read.sh` to check the model, host offsets and generated sampling loop.
The dispatcher replay exercises all 4,096 addresses.

The file adapter uses the sampled position to look up a descriptor. Reading
it does not advance the file queue, authorize a staging read, or prove that
a command completed. Those transitions still require the corresponding
admission or completion transfer. The register checks assume ordered reads
and a fresh ID for each session; they do not establish PCIe ordering.

**Admission position (`0x10c` low, `0x110` high).** This is the one-past
ring position of the last command the slot accepted or rejected as a stored
malformed head. It is zero in a fresh session. It counts entries, not
operation IDs; a dropped preparation can leave a gap in IDs without moving
this position. Read it with the same high/low/high retry as the consumer.

For example, if entry 7 is malformed, the admission position becomes 8
while the consumer stays at 7. When the `Invalid` completion transfers,
the consumer catches up to 8. The admission position does not move again.
An altered copy of a queued descriptor does not move either register.

For a successful start, `ReceiptSession::observe_rtl_start` requires both a
matching start-edge sample and an admission position exactly one past the
file head. A lost register read leaves the head and its receipt untouched.
The single-slot adapter can retry with the saved edge in the same live
session; it must not dispatch another command in between. Reading either
position alone does not establish admission or durable storage.

**Abort an admitted Join.** `ReceiptSession::write_abort` suppresses new
storage receipts for that binding and sends three ordered, full 32-bit writes
for the addressed session: operation low at `0x100`, operation high at `0x104`,
then `1` at `0x108`. A single control writer must serialize each sequence.
A partial word, missing low/high pair, zero operation, or invalid trigger value
cannot cancel a command. After a refused write, retry from the low word in
the same live session. Reset and release discard staged aborts.
`gateware/frame/rtl/check-ports.sh` checks the abort history proof. The
file replay exercises the register through `JoinSlot`.

A trigger is consumed once. It affects only a matching, already pending Join;
a stale operation or a command with a held result gets no new completion.
Abort remains available while admission is closed for drain. If a valid
trigger and matching receipt arrive together, abort wins. Neither a register
acknowledgement nor the auxiliary input's abort bit retires a file write: the
host waits for the completion record. Outstanding reads still have to return.

Reset leaves the slot disarmed. A trusted controller installs a nonzero
`control_session` on a separate idle edge (`arm` and `armed_now`, no command or
reset). A descriptor cannot install a session. An armed slot refuses another
installation, even while idle. For each confirmed head, the registered owner
must name that session and have an unsigned operation ID strictly greater
than the last one consumed. Gaps are allowed; IDs need not match ring
positions. Admission and a stored malformed head each consume the owner's
ID. A replay, a foreign session, or an unconfirmed proposal gets no read or
completion and does not change the stored ID. After the maximum ID, no
further operation qualifies in that session.

**Clean handover uses no reset.** `ReceiptSession::begin_drain` stops new
preparations but leaves submitted commands in order. When the last queued
head advances, the host requests `close_req` for that session. An acknowledged
close wins over a simultaneous command: it prevents new admission without
cancelling the current read, receipt, abort or held completion.

Closing admission does not release the session. The host waits until all its
slots and queues are empty, including unread completions and stale receipts.
Only then does it send `release_req`. The closed slot acknowledges on a later
idle edge, after both published rings (receipts and completions) have drained
and every issued staging read has received its tagged response.
An idle verifier alone is not enough. After observing the acknowledgement, the
host can return the locked writer and install a strictly greater unsigned
session ID. The slot retains that floor across clean release, refuses every
older ID, and cannot wrap at the maximum. Destructive reset clears the
floor. The controller must establish freshness and containment across reset
before it installs another session.

If the slot enters its reserved lifecycle encoding, it stops issuing staging
reads, exposing completions, and accepting ring traffic. A clock edge in that
state quarantines the slot until reset; returning the state bits to `OPEN` or
`DRAINING` does not restore service. An already-issued read still owes its
matching return. The slot accounts for that return without forwarding its bytes.

The [fault replay](rtl/lifecycle_fault_tb.sv) checks these cases and refuses
clean release even from an otherwise idle quarantined slot. In the file-pool
replay, the same fault hides an allocator's held `StableLocal` result before
transfer. Neither the overwrite nor a failed writable takeover publishes a
successor root. This tests the reserved encoding, not arbitrary state corruption.

Reset is destructive: it forgets the session and does not drain queues,
cancel DMA or resolve writes. The file adapter quarantines live work on
reset. The clean release handshake does not establish physical DMA containment.

For a fresh, confirmed owner, the dispatcher checks the entire descriptor against the
registration, including the v1 fields and 16-page staging window. A valid
head starts the verifier. For an invalid head, RTL captures the registered
session, operation and ticket, never the identity in the malformed bytes.
It holds an `Invalid` completion with a zero digest until transfer or reset.
Neither path accepts another command while busy. The file adapter supplies
both the registration and `stored_match` for the current queue position;
this port does not fetch queue entries or implement DMA.

`StageReader` issues one 32-byte
read at a time for the active Join. The 193-bit offer consists
of valid, the 128-bit operation/session tag, and the 64-bit byte address, high
to low. A read issues on a valid/ready edge. A response on a later edge must
echo both the tag and address. A nonmatching response is discarded; the read
stays outstanding. The reader advances after a matching full beat and sets
LAST on beat 127. A short response reports its actual byte count to the
verifier and stops the reader. The auxiliary bus cannot inject data or LAST.

The reader keeps two entries for issued reads, each holding its tag and
address until a matching response arrives. Aborting a Join stops forwarding
bytes to the verifier but does not erase its entry. One remaining entry lets
a later Join read while the first reply is delayed. When both entries are
occupied, no further read issues. A reply for a retired Join frees its entry
without producing a frame beat or a second completion. If a reply never
arrives, clean release stays blocked. Reset discards the bookkeeping and
requires quarantine; it is not evidence that the read returned.

The stage reader tracks two credits.
Its [Rocq model](../../proofs/frame-join/ReadCredits.v) proves that the two
entries contain exactly the issued reads still owed a response since reset,
counting repetitions. A single reply cannot clear two entries, even if they
hold the same token. Run `gateware/frame/rtl/check-ports.sh` from the repository
root. The proof covers the model, not LiteX, synthesis or a physical DMA engine.

The file adapter answers each request from the admitted operation's immutable
staging image. It rejects reads before admission or after retirement, and
unaligned or out-of-page addresses. While a read is outstanding, an addressed
abort cancels the reader, **not** any external storage activity. In the replay,
an aborted operation's first response arrives after the same page address has
been issued for a new operation in the same session. Its old tag prevents that
beat from reaching the verifier.

`completion_record` formats the
held Join result as the 64-byte v1 completion record. Bit 512 is valid; bits
511:0 are the record, with byte 0 in the low bits. The verifier retains the
record until the sink asserts `completion_ready` for the installed session and
the current absolute producer position. A response for another ring lap cannot
take the slot. On a matching edge the sink gets the record, the producer
advances, and the slot becomes idle.
Reset suppresses both valid and take, even if the consumer is ready.

The file session compares the transferred bytes with the captured binding,
status and computed digest before queuing those same bytes for polling. A
corrupt transfer quarantines the session; returning to idle does not authorize
a replacement completion. For rejection before admission, the file session
also checks that the binding owns the current queue head and that its stored
bytes differ from the canonical descriptor. Only then does it advance the
queue and publish the transferred `Invalid` record.

From the repository root, run `gateware/frame/rtl/check-join.sh` with Icarus
Verilog on `PATH` and `TMPDIR` on a filesystem admitted by the file member.
A directed port test crosses bit 63, consumes operation `0xffffffffffffffff`,
and refuses a duplicate, zero and one without a completion. The Rust
`rtl_join` example writes, syncs and reads back real temporary file
placements. It drives the simulated port and passes the actual sampled offers
to the file session's admission and completion code. The run exercises early
and late receipts, a receipt racing an abort, a damaged data beat despite an
earlier valid receipt, and a 17-byte response to a 32-byte read. Another queue
entry contains the exact descriptor of its predecessor. It completes once
for its original owner without a staging read. The run closes admission while
the final Join of the first session still needs its frame. After the abort,
polling the completion and discarding the stale receipt allow release. The
returned writer then completes a `StableLocal` Join in a fresh session on
the same member, without resetting the slot. All eight placements reopen. The damaged data beat changes the wire bytes, not the stored bytes.

Separate runs reset the slot as the consumer signals ready for a `StableLocal`
or a pre-admission `Invalid`, or change a reserved bit after a `StableLocal`
transfer. None publishes a result. Each retains both unresolved bindings,
rejects replay, and reopens the stored bytes without a committed pool root.
`StableLocal` here denotes the file adapter's local fence. The handwritten
RTL is not covered by the Kôika compiler proof; this test has no PCIe, DMA,
or physical storage target.

## Single-frame verifier

`FrameVerify.v` captures the expected manifest and `(session, operation)` tag
when it accepts a start. Its scheduled rule samples one input bus per tick.
On each accepted beat the header and padding checks see the same data as the
hash engine. The rule counts beats internally. No transfer occurs while the
sink is not ready, even if the caller changes the data or asserts `last`.
The caller supplies 128 ordered, 32-byte beats, with `last` on beat 128 only.
A short beat, early `last`, or missing final `last` terminates the operation
with code 1 and a zero digest. Silence stalls the operation; it is not an end
marker. If the hash engine requests more data after all 128 beats, the
verifier treats another valid beat as a size error rather than incrementing
the counter. `BeatBoundary.v` tests this by forcing ready at counts 128 and
255. After an error, the caller must discard the rest of that stream.

| Internal `VerifyIO` port | Fields, least significant first |
| --- | --- |
| Caller to verifier | beat (256 bits), take result (1), beat valid (1), start (1), reset (1), last (1), byte count (6), manifest (688), tag (128), join (1), ticket (64), binding (64), receipt valid (1), receipt (512), abort (1) |
| Manifest at start | kind (16), payload length (32), object (128), version (64), ordinal (64), dataset (128), expected digest (256) |
| Verifier to caller | computed digest (256), status (3), captured tag (128), result valid (1), beat ready (1), start ready (1), stable local (1), captured join ticket (64) |

The result stays valid until taken or reset. Reset wins over every transfer
on its tick. A terminal status of 0 means the frame matched; **stable local**
also requires a matching receipt. A completed hash is returned even on a
header, padding or digest mismatch. A framing error has no complete digest.

### Join with a local write

Verify uses ticket zero; Join needs a nonzero session, operation, ticket and
binding handle. The tag packs session low, operation high. For Join, the rule
compares the entire receipt against the captured session, operation, ticket,
handle and expected digest. A receipt can arrive on any tick **after** admission
while the command is pending. Capture clears the receipt latch, even for an
identical command word; a receipt on the start tick is ignored. A mismatch
on a later tick is ignored. A match is remembered,
but cannot override bad frame bytes. When hashing succeeds first, the slot waits
without exposing a result, even if the caller asserts `take`. It cannot accept
another command while waiting. The storage adapter, not this slot, earns the
receipt. With no receipt or abort the slot can wait indefinitely.

An addressed abort uses the input tag: it ends a pending command with status
7 and returns its computed digest only if one was complete. A terminal result
is immutable under further aborts or receipts. A refused command returns valid
status 6 (distinct from *not valid* with status 6). Destructive reset discards
the slot; it does not cancel DMA or decide an unknown storage outcome. The
session authority must drain old I/O, authenticate commands and prevent tag
reuse. This one-slot engine does not implement that authority or a PCIe ring.

**Software Join in the local pool.** The [synchronous software participant](../../crates/tidefs-local-member/src/software_join.rs)
serves the regular-file pool's volume and namespace writes, including their
metadata frames. It uses the same command, receipt and completion records as
the verifier replay, without synthesizing clock or port observations. It hashes
the registered canonical frame against the original reference and compares
the queued receipt with the captured command IDs, storage handle and computed
digest. Only a matching polled completion returns a placement to the transaction.
If the file write succeeded but the receipt does not match, the writer is
fenced. Reopen still selects the published root, not the abandoned frame.
This path is software only; it does not dispatch to a physical FPGA. Raw
`FreshMember` writes remain available below the pool transaction boundary.

**Clocked Join in a regular-file pool.** `LocalPool::create_new_with_file_port`
uses an exclusively owned synchronous port instead of the default software
Join. The pool still owns the locked file, writes and syncs each candidate
frame, and checks its readback. The port supplies clock observations; it cannot
submit a placement or publish a root. The [pool driver](../../crates/tidefs-local-member/src/pool_join.rs)
requires a checked `StableLocal` completion for every new data or metadata
frame and returns completion credit before giving the placement to the transaction.

`rtl/check-join.sh` creates a volume through this path and overwrites it.
It then fails a second overwrite on its allocator leaf, either by losing the
post-take producer read or by changing a staging beat before hashing. Both
cases fence the writer. Reopening recovers the previous root and volume bytes,
even though the replacement data can be read directly from the abandoned extent.

A callback can also unwind after the RTL accepts the final completion credit
but before the writer gets the placement. Catching that unwind does not make
the write successful: reads, retries, and flushes on the same attached volume
return `WriterFenced`. The replay reopens the prior root and finds the four
frames from the interrupted overwrite outside its allocation frontier.

`LocalPool::import_with_file_port` opens an existing pool for writing;
`AttachedVolume::open_with_file_port` selects an existing volume under the same
exclusive lock. Import verifies the retained graph, checks the requested volume
(if any), and scans the free suffix before arming the port. A refused arm leaves
the member unchanged, even if a descriptor copy needs repair. Once armed, import
can repair a copy of the old root without publishing a successor.

If the suffix contains abandoned frames, takeover writes a replacement allocator
after them and requires its `StableLocal` completion before publishing the new
root. If that Join fails, the next import must skip the failed allocator too.
A clean takeover reuses the existing allocator. The replay covers both cases
and reopens a subsequent volume write. Each import owns a fresh private simulator;
these checks do not establish physical DMA containment or power-loss durability.

`AttachedNamespace::writable_exact_with_file_port` opens a filesystem only if
both the generation and digest match the selected root. The same lock covers
this check, dataset selection, and writable takeover. In the namespace replay,
replacing a name leaves the displaced inode readable through its existing pin;
it cannot be written through that pin. Losing the catalog completion during a
later name exchange fences the writer. Read-only reopen sees neither half of
the exchange. A fresh writer can repeat it and publish both names together.
This exercises the filesystem attachment, not a mounted FUSE or guest session.

`FileExport::open_with_file_port` binds the guest file queue to an exact root,
explicit edit grants, and a private file port selected by the supervisor. It
checks the initial used indices before taking writer custody. The Linux
`serve_authorized_edits_peer_with_file_port` entry point also requires the usual
memory-window, ring, and eventfd checks. The command-line worker is unchanged.

The [split-ring replay](replay/rtl_join/guest.rs)
sends FUSE INIT, LOOKUP, OPEN, WRITE, and FSYNC through a shared mapping. After
one acknowledged write it loses the catalog completion on the next write. The
reply and used entry both report 16 bytes: an `EIO` header, no write count, and
no change to the reply body. A retry and FSYNC return `EIO`; reopening the member
recovers the acknowledged bytes. This replay runs without a mounted guest or a
physical FPGA.

For block exports, `StableExport::open_with_file_port` checks the root stamp,
selected volume, and Linux sector geometry before arming the port. The Linux
`serve_writable_with_file_port` entry point reserves the private socket before
writable takeover; the existing command-line backend still uses software Join.
The [block-ring replay](replay/rtl_join/block.rs) writes across two canonical
chunks. If the allocator Join detects an integrity mismatch on an overwrite,
OUT returns `VIRTIO_BLK_S_IOERR`. A subsequent IN returns only the status byte
and leaves its data buffer unchanged. Reopening retains both committed chunks.
OUT is stable without FLUSH; a negotiated FLUSH fails once the writer is fenced.
These checks use shared ring memory and a simulated slot, not a Linux guest.

The [regular-file adapter](../../crates/tidefs-local-member/src/receipt.rs)
provides a read-only view of the prepared bytes and an immutable binding to the
member, pool, frame offset, fixed placement generation, allocation generation
and expected reference. Dropping a preparation burns its operation number, not
its extent. `submit()` records the binding; `persist()` returns a confirmation
after write, `sync_all` and verified readback through the locked member.

The file transport emits the 128-byte little-endian v1 Join record from the
submitted binding. Its 16 staging pages have simulated addresses; they are
not file offsets, host pointers or DMA mappings. The session owns each 4096-byte
image until terminal take. The file write and `resolve_join` use that same
image. Both lookup and admission check every descriptor byte against the live
registration. Dataset and logical length come from the binding, not the
frame header. A stale record cannot select a new occupant of the same page.

The 64-entry command queue publishes on submission, not preparation. Its
positions count entries, not operation IDs. A dropped preparation consumes an
operation ID but no entry. Only the head can supply start pins. A busy tick,
a stale observation or a duplicate start cannot advance the consumer. A
malformed head is rejected without fetching a frame: the file adapter posts
one `Invalid` completion for the original registration, even when the bytes
are identical to a different live command. A storage receipt alone cannot
undo that rejection. Requesting an abort does not skip an earlier command.

The session releases the 64-byte record only after observing admission. This is the
file backend's fence, not a physical power-loss qualification or a committed
namespace update. This synchronous path permits one outstanding preparation
and requires a fresh session ID from its caller. The session owns the locked
writer. `try_finish` returns it only after every submitted command has been
taken or rejected, every completion was polled, and neither the session nor
the writer was fenced. Reset quarantines the
whole session; timeout or link loss must be reported through `quarantine`.

**Receipt delivery in the file transport.** After admission, `post_receipt`
puts the generated 64-byte record into an independent 64-entry FIFO. On full,
the caller keeps the confirmation and can retry it. Reading the head does not
consume it. To publish, the driver writes the session's one-past receipt
position (`receipt_publication`) to `0x090` (low) and `0x094` (high). Only a
full high-word commit makes the new entries visible, starting on the next
edge. This register pair remains writable after command admission closes so
an in-flight Join can receive its receipt. It cannot move backwards or expose
more than 64 entries beyond the device consumer.

The file adapter confirms the head's absolute position and all 64 bytes. RTL
also requires that position to equal its receipt consumer and lie below its
committed producer. On a matching verifier acknowledgement, RTL advances its
consumer and `observe_rtl_receipt` reconciles the file head. The driver reads
the device cursor at `0x09c/0x098/0x09c` (high/low/high). A receipt transfer
is not success: the adapter still needs the stable-local completion.

If abort wins the receipt edge, the head remains queued. After terminal
transfer the adapter may request a discard for the same head. RTL checks
retirement before advancing the cursor; it neither presents discarded bytes
to the verifier nor emits another completion. `observe_rtl_discard` spends
the stale file head only on that acknowledgement. A reported transfer that
does not reconcile quarantines the session. Release requires the published
receipt ring to be empty. This is a synchronous transport, not PCIe DMA.

**Completion delivery in the file transport.** Before submission the host
reserves one of 64 entries for each live operation. The single RTL slot also
checks for space before admission, including before taking responsibility for
a malformed stored head. A full ring stalls admission without fetching data.

After an addressed sink transfer, `observe_rtl_completion` reads the device
producer (`0x0d4/0x0d0/0x0d4`, high/low/high). It must equal the expected
destination plus one. Only then can the checked record enter the file queue.
A lost or inconsistent read after take quarantines the session; do not retry
the transfer. A record becoming pollable says nothing about a pool root.

Polling frees a file entry. To return its device credit, the host commits the
one-past polled position at `0x0d8/0x0dc` (low/high). The consumer cannot go
backward or pass the producer. Reads of the same words return the committed
consumer, never the staged low word. Before returning a placement, the pool
reads high/low/high and checks the absolute position against its polled count.
If the high write is dropped, the readback is lost, or the sampled high word
regresses, the pool fences its writer without publishing the candidate root.
These cases are exercised on volume
overwrite and writable takeover. Clean release waits for the committed consumer
to catch up; polling alone cannot release the device. These synchronous checks
do not establish DMA ordering.

The v1 file transport uses little-endian status codes 2 (verified-stable-local),
3 (invalid size, length or refused command), 4 (header, padding or digest
mismatch), and 5 (aborted). Code 1 is reserved for Verify-only; zero is not
success. The digest is the one offered by the verifier, not a reconstruction
from the expected digest. This queue uses exclusive Rust access, not PCIe DMA
barriers or interrupts. A stable-local completion does not publish a pool root.

The [receipt substep proof](../../proofs/frame-join/README.md) applies to the
`ReceiptMatch.receipt_next` expression which writes `ReceiptSeen`. Its pins
are the sampled bus and captured fields. `ReceiptOrigin.compiled_receipt_origin`
checks the whole scheduled tick: a newly set latch requires a valid reply
matching the captured tag, ticket, binding and digest. `file_receipt_edge`
connects this transition to the file producer under intact delivery and the
file-fence coverage assumption. Starting with a clear latch,
`ReceiptLifetime.stable_receipt_history` shows that no capture, reset or
accepted result separates the matching receipt from a stable-local offer.
`SlotVerdict.port_stable_iff`
connects the outgoing stable bit to the actual receipt latch, Join mode,
terminal hash and frame checks. This describes the registers at the port,
not how a write became durable. A separate theorem checks the
compiled command register across the entire scheduled tick: it holds its old
word or captures the whole new word on a firing idle, non-reset start.
The completion proof checks the tag and ticket on the offered word and shows
that no compiled register changes while valid is set and take and reset are
clear. On a valid take or a reset the compiled slot clears its receipt latch
and offers only the idle word on the next tick. A simultaneous start is not
admitted. Reset takes precedence over transfer. This does not prove that
every admission completes or that every transfer implements the abstract
return event.

`BeatHistory.stable_after_capture` proves that a stable-local offer requires
128 committed 32-byte input words since the latest capture. The proof checks
the external ready, valid, length and final-marker bits. Starting in the
low-word phase, `HashPair.compiled_block_pair` proves that two successive
accepted words enter the compression message in transfer order. Quiet ticks
preserve the saved low half; after a gap the high-word phase is required.
`LeafStart.compiled_leaf_start` checks the compression setup on that same
high-word tick: leaf mode, round 0, chaining value or IV, chunk counter,
64-byte length and flags. These checks use the current block and chunk
registers. `RoundHistory.leaf_final_round_words` follows that block through
six uninterrupted, committed round steps. It checks all 16 message lanes at
entry to the final round, without assuming one step per elapsed clock.
`MixLayer.round_executes` separately checks the lowered arithmetic for a
whole round, for arbitrary state and message words. `MixCycle.compiled_mix_step`
proves that a nonfinal round writes that result to `MixState` using the old
registers. `leaf_final_round_state` follows those writes from the accepted
high word to the start of round 6. `FoldHistory.ordinary_leaf_block` also
covers round 6 for blocks 0–14 of a chunk: the verifier writes the folded
256-bit chaining value, increments the block number and returns to the
low-word input phase. For block 15, `ChunkHistory.chunk_ending_leaf_block`
checks both destinations: chunks 0 and 2 save their chaining value; chunks
1 and 3 start a parent with the saved child in the low half of its message
and the new child in the high half. `ChunkStream.accepted_pair` connects each parent's message to the 64 accepted
words in its two chunks. Any finite number of input-pause ticks may precede
either half of a block: with data-valid, reset and abort clear and no result
offered, changing the data pins cannot change the hash or count as input. `ParentHistory.parent_block`
checks that the first completed parent is saved and the second starts the root.
`final_parent_to_digest` follows the second parent through all seven root
rounds to the 256-bit digest in `CV`. `CapturedDigest.captured_frame_digest`
starts at valid command capture and proves that `CV` holds the fixed-frame
BLAKE3 digest of the 4096 accepted bytes for the completed traces described
above. If the hash finishes first, the slot keeps the digest and command while
waiting for a receipt; a premature take cannot consume a pending result.
`ReceiptOffer.late_receipt_offer` proves the timing at this boundary. With
result-valid low and no reset or addressed abort, a matching valid receipt
raises both result-valid and stable-local on the very next offer. If the
receipt is absent or mismatched, both stay low.
`FrameTransfer.captured_frame_transfer` ties the transfer to the command
sampled at start. The accepted bytes match its header and padding rules, and
the computed digest, returned tag and returned ticket match its fields. The
receipt must also match its binding handle, whether it arrives before or
after the hash finishes. It assumes a stable offer and an uninterrupted wait,
not eventual delivery. A take with reset clear leaves the slot idle on the next
tick. These results do not validate a physical device.

`JoinReplay.v` drives the scheduled slot with an actual file adapter receipt
and with a receipt for identical bytes written to a second extent. While the
file session is still open, `StartReplay.v` independently packs the expected
command records and checks the resolved start pins before driving them. It
runs scheduled start transactions and returns the input and both complete
output offers of each tick to Rust. The
host withholds receipts for a refused start, a busy slot, or a start with a
different dataset. The host hands off the first receipt;
the verifier must consume it with the frame, offer the exact stable result,
and accept a take before the second start can succeed. Holding the result
or resetting to idle does not let the host retire the first command. A late
abort request cannot undo its stable result; an addressed abort on the second
command returns `Aborted`, not `StableLocal`. No reset separates the two
commands. On the third command, reset wins over a take while a framing error
is held. The host rejects both a delayed file receipt and a stale take. The
third command and another queued write remain unresolved; the first two do
not reappear. This tests the simulator boundary, not a physical board.

The early
receipt arrives with the first data word; block halves then arrive on
consecutive ticks. A second case sends the receipt between block halves while
data-valid is clear, the length is one byte and LAST is asserted. The receipt
counts; the bogus word does not. The late-receipt case inserts a pause before
every input word. After hashing,
a foreign receipt arrives with take, start and data asserted. The driver then
presents the matching record on two consecutive ticks, changing only
receipt-valid from low to high. The first leaves the slot pending; the second
makes the complete stable result available on the following tick. In both
orders the consumer checks the entire offered word on take and verifies that
the next command starts with no receipt. On a mismatch it withholds take and
reset, so a reset cannot masquerade as retirement. The replay also checks
changed receipt fields, a damaged frame, abort and reset/reuse. A two-write
case uses the same slot and identical frame bytes for two extents. It injects
the first receipt after the second start; only the second write’s receipt
allows transfer with the second tag and ticket.
`VerifyReplay.v` tests the combined rule at that port, including command
changes after start and cancellation before the last root round.
`VerifyCircuit.v` checks the compiler's one-step correspondence theorem for
the combined rule. `FlagHistory.stable_frame_layout` checks the two embedded
header and padding comparators against the history of accepted words. On a
stable-local offer the header matches the captured manifest and every byte
after the payload is zero. This is a proof about these comparator instances,
not a general correctness theorem for `embed` or the hash engine.

## Fixed-frame hash engine

`FrameHash.v` is the scheduled Kôika engine. It consumes 128 ordered beats,
compressing each pair as one 64-byte block. One round datapath serves all 64
leaf blocks, the two parents of adjacent chunks, and the final root. The root
uses the `PARENT | ROOT` flags; an ordinary parent chaining value is not the
frame digest. Input counters, flags, and chaining values are internal. No caller
can supply a candidate digest to the engine.

The engine samples one `Exchange` port per tick. The two buses use the
following bit assignments; bits 255:0 carry the earliest byte in bits 7:0.

| Direction | Control bits (high to low) | Bits 255:0 |
| --- | --- | --- |
| Engine to caller | 258 ready for start, 257 ready for beat, 256 result valid | Digest if valid, otherwise zero |
| Caller to engine | 259 reset, 258 start, 257 beat valid, 256 take result | Beat if accepted |

Reset wins over every transfer on that tick. Outside reset, a transfer needs
both signals (e.g. beat valid **and** ready). Start does not transfer a beat
on the same tick. The engine stalls on missing input, ignores new commands
while busy, and holds the result until taken or reset. Reset invalidates the
context; it does not erase every register or cancel DMA. The caller must not
resume an old stream after reset. The engine has no operation ID and does
not establish storage identity or fence completion.

`HashReplay.v` drives the actual scheduled rule and supplies its result to
the frame-checker testbench. Cases cover a partial last block, stalls, reset
one round before root completion, reuse with a different frame, an altered
payload and nonzero padding. `HashCircuit.v` applies the pinned compiler
theorem to this rule and the constant-propagated next-register circuits.
It establishes one-step correspondence, not correctness of BLAKE3 for every
input. The LiteX controller is checked by differential simulation,
not by this theorem. The multi-slot controller and board integration remain
separate obligations.

## Single-slot FPGA synthesis

The synthesis top is `tidefs_join_slot`, not just the hash unit. The
Xilinx target is 7-series. Keep ECP5 as an independent comparison with the
pre-cutover clock trial. The wide registration, ring and trace ports are
internal signals. Do not assign each bit to a package pin. These runs exclude a board shell, host DMA, clock
crossings and physical reset isolation.

The `11` lifecycle word is a fault input even though software cannot request
it. With default FSM extraction Yosys 0.33 changed the controller to one-hot
and tied the sticky fault low. A multi-hot upset could expose a completion.
The slot now disables recoding for that register alone. The
[quarantine proof](../../proofs/frame-join/SlotQuarantine.ys) checks immediate
refusal, capture, retention with arbitrary subsequent lifecycle bits, and
reset. Run it after coarse synthesis and again on each exported netlist.
The second check reads the same cell models as the simulator and removes
power-up assumptions before SAT. Otherwise the proof could pass just
because a flip-flop cannot power up in the state under test. These are
checks of the quarantine properties, not full netlist equivalence.

Use Yosys, Verilator, a C++ compiler, nextpnr-ecp5 and the repository's Rust
compiler. From the repository root, put the scratch directory outside the
checkout and the file member on an admitted filesystem:

```sh
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/target}"
python3 -B gateware/frame/rtl/build.py join_slot "$work/slot.v"
yosys -p "read_verilog $work/slot.v; script proofs/frame-join/SlotQuarantine.ys"
yosys -p "read_verilog $work/slot.v; synth_ecp5 -top tidefs_join_slot -json $work/slot.json; check -assert; write_verilog -noattr -noexpr $work/ecp5.v"
yosys -p "read_verilog $work/slot.v; synth_xilinx -top tidefs_join_slot -family xc7 -flatten -noiopad -noclkbuf; check -assert; write_verilog -noattr -noexpr $work/xilinx.v"
# Make changes made by $sscanf visible to the compiled testbench.
cat >"$work/tb.vlt" <<'EOF'
`verilator_config
public_flat_rw -module "verify_io_test" -var "*"
EOF
for family in ecp5 xilinx; do
  cells=${YOSYS_DATDIR:-/usr/share/yosys}/$family
  read_cells="read_verilog -sv -I$cells $cells/cells_sim.v $work/$family.v"
  yosys -p "$read_cells; script proofs/frame-join/SlotQuarantine.ys mapped:"
  # The cut is only for simulation. Prove the unmodified netlist above.
  yosys -p "$read_cells; hierarchy -check -top tidefs_join_slot;
    expose -cut tidefs_join_slot/lifecycle; proc; flatten;
    opt_clean; opt_expr; opt_clean; check -assert; scc -expect 0;
    rename -hide w:*; splitnets; write_verilog -noattr $work/$family-flat.v"
  verilator --binary --timing -j 3 --top-module verify_io_test \
    --Mdir "$work/$family-obj" -Wno-UNOPTFLAT -DTIDEFS_SLOT_CUT \
    "$work/tb.vlt" gateware/frame/rtl/verify_io_tb.sv "$work/$family-flat.v"
  cargo run --quiet --locked -p tidefs-frame-rtl-replay --example rtl_join \
    -- --native "$work/$family-obj/Vverify_io_test"
done
# Keep the original constraint. A timing miss must fail this command.
nextpnr-ecp5 --85k --package CABGA381 --speed 8 --out-of-context \
  --freq 200 --seed 1 --threads 2 --json "$work/slot.json" --report "$work/timing.json"
```

The compiled replay uses two-state, zero-delay models. Yosys checks for
combinational loops before the build ignores Verilator's vector-level
`UNOPTFLAT` warning. Cut the lifecycle wires **before** flattening: the
bench feeds the register outputs back unchanged except for one injected
fault. Forcing a surviving name after flattening can change an unused
alias instead of the signal the gates see. Neither the cut nor the bench
is present in the routed circuit.

Use `rtl/check-join.sh` for the four-state source RTL replay. Both paths
use the same Rust driver. Append `--handoff-only` to `rtl_join` for just
the eight placements, refusals, session handoffs and upset before rearm;
this omits Pool recovery, guest I/O and lost-completion tests.

## Recheck

Use Python 3, Icarus Verilog (`iverilog` and `vvp`), the repository's Rust toolchain, Coq 8.20.1 (`coqc` and `coqchk`), OCaml (`ocamlopt`), and
Kôika `mit-plv/koika` at `8921e30434d9e351c49df84c9aa14e72b0456ad0`.
`KOIKA_COQ_DIR` must contain `CircuitSemantics.vo`, `TypeInference.vo`,
`Parsing.vo`, `Desugaring.vo`, `TypedSemantics.vo`,
`CompilerCorrectness/Correctness.vo` and their dependencies, compiled with
that Coq and the logical path `-R . Koika`. Only those modules are required;
the full Kôika frontend is not used. From the TideFS root:

```sh
set -eu
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$scratch/target}"
cargo run --quiet --locked -p tidefs-canonical-frame --example circuit_vectors \
  > "$scratch/FrameVectors.v"
# TMPDIR must be on a filesystem admitted by the local file member.
# The runner raises the soft stack limit to 256 MiB for clock trace evaluation.
gateware/frame/check.sh "$KOIKA_COQ_DIR" "$scratch/FrameVectors.v"
```

The generated examples compare the interpreted circuits with the production
Rust verifier on completed hashes, including malformed frames with matching
hashes. Pending-hash examples check that neither equality nor inequality
is terminal success before the producer signals completion. The scheduled
hash and verifier runs use a native executable extracted from the same Kôika
interpreter. The runner requires all nine named frame histories and the file-backed
receipt history to pass. Extraction
and OCaml are trusted for these test results; the results are not proofs of
individual histories. The script rechecks the comparator examples and general
theorem proof objects separately with `coqchk`. The lane reduction and decision theorems quantify over
all pin assignments; they do not prove that the Rust verifier and an entire
FPGA participant refine one another.
