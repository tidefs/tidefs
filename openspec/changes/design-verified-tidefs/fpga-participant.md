# FPGA realization: a LiteX storage card

**Device design, not board support.** The target is a Xilinx 7-series-class
card with external DDR and SFP+ or faster storage links. It presents both
virtio-fs and virtio-blk to a host. The [single-slot replay](../../../gateware/frame/README.md#single-slot-fpga-synthesis)
at `49db88baf` runs the guest queues and file-backed storage in software;
the circuit only checks frames and joins persistence receipts. That is a
reference for the inner transaction, not either hardware device.

## Device boundary and cutover

Use one LiteX implementation. Replace the verifier and Join sources, not
just their top-level instantiation. Generate RTL only in the build tree.
Keep the checked models and independent software drivers as references,
not as an alternate gateware build. For the cutover require the same
accepted and refused requests, intermediate offers, fault containment and
reopened bytes. Test against the same file-backed recovery workloads,
compare resource use on the same part and reject any lost validation or
extra cycles on the critical transaction. The old clock estimate is not a
clock constraint for the new board.

The host sees two modern virtio functions with separate feature, status,
queue, interrupt and reset state. Model the endpoint at BAR accesses,
ordered DMA requests and responses, interrupts and reset. The endpoint
provides the PCIe link and configuration space. TideFS owns descriptor
validation, DMA lifetime, request parsing, used-ring ordering and both
[guest contracts](guest-interfaces.md), including the high-priority
filesystem queue. A guest address is never a DDR offset. Validate each
transfer against its function's DMA aperture and preserve ownership until
returns and posted writes are accounted for. A reset on one function
must not complete, free or reassign work on the other.

Use a 256-bit LiteDRAM native port for external DDR3, with separate command,
write-data and read-data handshakes. Use bounded, disjoint staging extents
for in-flight work. A stalled memory consumer cannot release a buffer.
The DDR controller and PHY are outside TideFS. DDR is volatile, including
on a card with no outstanding bus writes. Neither a memory acknowledgment
nor a MAC transmit counts as a storage receipt.

Model the Ethernet MAC at frame streams on the SFP+ links. TideFS owns
framing above the MAC, flow control, peer/session and request matching,
retry and the storage protocol. A remote write needs its destination and
version bound to a verified receipt and the export's commit policy before
host success. A stale reply after link loss cannot complete a retry.
Neither the MAC nor the PCIe endpoint is a second storage backend. The
private Join port below is not a virtqueue ABI.

Reject a design that needs host software to drain the virtqueues on the
card's behalf. Test concurrent filesystem write, fsync and reopen and
block write, flush and readback through the modelled endpoints, DDR stalls
and a real storage peer. Compare results with software at equal durability,
including resets mid-transfer, damaged or reordered packets, lost commit
replies, saturation and takeover. Measure latency to guest completion and
throughput under contention, not just hash clocks. The single hash engine
and remote commit latency can each limit throughput; bound in-flight work
rather than assuming more DDR removes either limit. The software participant
must remain usable without a card or a change to the durable format.

### Attach a quorum-owned filesystem

This is the next clustered carrier, not supported board behavior. The
current card owner opens local members. Implement the file port first,
leaving the independent block port on its existing local owner. Use the
canonical `FilesystemQueue` from `cluster filesystem-mount`, with its
authenticated holder, voter roster, and retained edits. Feed the same
filesystem adapter into `GuestSession` and the existing file frame service.
Do not open a local member, mount a host filesystem, or run the software
guest-ring worker for the card.

Validate the requested Pool and dataset against the acquired grant, and
check the mounted view before admitting card traffic. The grant's applied
index and root digest identify the committed view; the card's attachment
session identifies its own lifetime. Do not compare a local Pool generation
with a quorum index, or turn a writer lease into a root approval. Bind each
card history to one authority so a failed quorum admission cannot fall
back to a local import with the same names.

A recall stops new data operations, not the hardware. The platform must
still exclude old PCIe DMA and MAC traffic. Require the authenticated
filesystem shutdown, both file lanes drained, and positive platform
retirement before releasing the queue pin. An unresolved edit retains
that pin. After drain, complete the existing quorum return of this exact
holder and grant; report a clean card handback only after its committed
receipt. A lost return reply is resolved through the existing authenticated
return recovery, not by opening a second writer or clearing card history.

Reuse the real enrolled voter fixture with Linux on the LiteX card. Start
with a seeded file: modify and sync it, stop a voter, confirm exact bytes
after a clean successor attachment, then cut majority or lose an edit
reply and require the old attachment to stay busy. The block function must
remain independently usable. Reuse the clustered mount's supported
operations and refusals rather than adding a second implementation. The
block quorum carrier is separate: its existing queue commits one 4 KiB
operation at a time; it cannot be substituted for an arbitrary card byte
range without defining the advertised geometry and partial-failure rules.

### Replay the mapped 7-series card

At `tidefs/tidefs@cf5db2a03` the file-backed card tests run before
technology mapping. Mapping changes the implementation of the payload
banks, queue tables and cross-clock frame buffers. A wrong RAM mode,
write enable or byte order can silently change guest data. The Yosys
0.33 Xilinx cell library declares `RAMB36E1` without implementing its
memory. A clean synthesis check cannot test the resulting data path.

Check the actual wires before running the long replay. The 72-bit
mapping carries every ninth payload bit on a parity pin. If the upper
four pins repeat the lower four, the two halves of a MAC word no longer
carry independent data. Drive a walking bit through both directions of
the bridge. In the full map check each external MAC word, the data
inputs for all three DDR return banks and both file overflow pages,
and the synchronizers between the six clocks. Reject unexpected RAM
layouts until the check covers them. Don't patch the emitted netlist.

Use the same LiteX top, endpoint testbench and file-backed peers on the
mapped core. Supply external simulation models, including functional
7-series block memories. Don't replace banks with ideal arrays or ignore
collision diagnostics. Respect global startup and keep unknown values
visible. Compare the observed I/O, stalled transfers, fault refusals,
recovery and reopened roots with the same checks as before mapping.

Keep the full four-state primitive simulation as the reference. For a
faster run, split the same checked netlist at the RAM pins. Leave every
block and distributed RAM in the event simulator, including independent
clocks and collision checks. Compile only the logic cells. Reconnect
the two groups by net identity, not by guessing names or regenerating
address equations. Settle the inputs before an edge and publish the
new register outputs after it. Don't claim four-state equivalence for
two-state logic. Compare observable results and cycle counts with the
RTL run. Check the split on the independent-clock bridge too.

This slower replay is for changes that affect the implemented card. It
checks function, not path delays, metastability, place and route or the
external endpoint, PHYs and memory controller. Keep independent-clock
and Linux boots on the generated RTL as separate checks.

### Name the filesystem function before Linux discovers it

At `22b39afde` all cards present `tidefs` to Linux, even if they serve
different exports. The guest needs a distinct mount tag for each function.
Choose it on the trusted local management bus. Use the existing boot lock,
not a live rename or an operation on the storage link. The 20-byte file
protocol field stays fixed. A guest label neither selects nor authorizes
a dataset. Management must choose distinct names within a guest.

Keep the original word numbers. Add one address bit for nine dedicated
words at 64–72, after the 30 resource writes and before the lock command.
Don't reuse grant addresses for a public name. Require a nonempty prefix
of up to 36 printable non-space ASCII bytes, padded with zeros. Hide the
whole field until lock. Refuse missing words, gaps, noncanonical padding
and writes after lock. Do not truncate high addresses onto grant words.

The cost is 36 bytes of registers per card plus boot validation and BAR
read logic, not per-packet parsing. Check full and partial words, both
address banks, driver reset and independent owner replacement. Linux must
reject the old name and mount the selected export on every attachment.

### Provision the card from a local LiteX bus

The configuration inputs at `tidefs/tidefs@d3c1c3114` require a board to
hold two entire grants and the static resource map on dedicated wires.
Replace them with a 32-bit LiteX Wishbone Classic slave in `sys`. Connect
one trusted manager. The two guest BARs must have no route to this slave.
Keep physical link state separate: loss must not wait for a bus access.

Write all resource words in order, then lock the map until cold reset.
Only a fresh block grant can advance the capacity as described below.
Validate the DDR region, capacity, aligned nonempty DMA intervals, MAC
identities, attachments and timeout budgets before locking. Keep guest
capacity zero and both owners detached until then. Authorize the exact
mapping in the endpoint and reserve the DDR space outside the card.

Use one staging register for either session. Address the same function
for every word, including commit. Require all words in order. Discard a
partial update on error, explicit abort or cold reset. Clear the staging
register on commit too. A manager restarting a sequence must first abort
any outstanding update. Only the attachment controller can grant or
retire a session. Return status and generations, never staged data or
keys. Require the bus master to handle error termination.

This trades registers and boot cycles for a narrow port. Keep the port
off the steady-state I/O path. Check ordered writes, isolation, reads,
refusals and lock persistence on the generated circuit. Boot Linux and
replace both sessions through the same port. The manager, its isolation
and its nonvolatile state remain outside the core.

### Bind board management to a reserved DDR aperture

Place the management slave behind a full-address decoder on a private,
32-bit word-addressed Wishbone Classic bus. Compare all upper address
bits before forwarding, and terminate rejected requests with `ERR` and
zero data. Never forward a mirrored address or expose this port to the
PCIe functions. Fix the queue aperture at elaboration; a write of a
different region must not reach the core. The platform must reserve this
region from all its other masters.

Keep management closed until the platform certifies DDR initialization
and reservation. Make that a synchronous startup indication, held high
until a coordinated cold reset. DDR/link faults after admission need an
explicit fence and recovery, not a local reset or a fabricated successful
handback. PCIe FLR still cannot change the reserved region.

Run the freestanding firmware against this board boundary before and
after DDR admission, with an alias above the valid window and a wrong
region. Neither function may acquire a grant on refusal. Reuse this
boundary for the Linux carriers with a standard LiteDRAM crossbar. The
endpoint, MACs, PHY, clocks and physical reservation remain supplied by
the platform.

### Elaborate the NetFPGA-SUME reference SoC

Use the rev. C board, its first x64 DDR3 SODIMM and the upstream LiteX
platform and LiteDRAM Virtex-7 PHY. Put the management CPU and BIOS on
local memory. Expose only the first 16 MiB of DDR to the CPU, outside the
fixed staging region at 511 MiB. Require the upstream initialization and
memory test result before publishing a management grant. Inhibit both
ports at boot; firmware gates them independently. A guest has no path to
the management bus or the controller registers.

The board instantiates one external I/O shell for a two-function endpoint
and two 10 GbE MACs, with the physical SFP+ lanes assigned separately.
Keep the endpoint front end, transceivers and oscillator programming in
that shell. Bind independent PCIe and MAC client clocks. Pass PCIe PERST
only to the I/O shell: don't reset DDR or the management CPU when a link
goes away. The shell must not assert the card transaction resets until
all affected old traffic is isolated; per-function FLR remains separate.
Preserve the card's private Wishbone error semantics in the management
path, and do not infer acceptance from a CPU store followed by a timeout.

Generate the top, physical constraints, software headers and an exact
shell port declaration without vendor tools. A bitstream build needs
actual external I/O sources and the held-payload CDC constraints; never
substitute inert logic. Qualify routing, calibration, PCIe enumeration and
10 GbE I/O separately on hardware.

### Release the links from board firmware

At `84ee04203` only a Verilator bench programs the bus from the two
owners' replies. It enables the first port before checking the second.
Move that sequence into one freestanding driver. Leave the address
decoder, individual Wishbone transfers and link gates to the platform.
Keep guest BAR traffic excluded through setup. The owner chooses the
storage object, not the board. The manager still owns durable history.

Use the existing private 77-byte records. Check the function, block
identity and mode. Let the card check map validity, session order and
capacity against its actual state. After the last write require both
halves of the requested generation and a locked, bound, offline port
without a fence or DMA quarantine. A failed transfer can hide a successful
commit. Stop, keep the affected link disabled and require recovery.
An abort discards staging only. Never report clean return on lost status.

Release neither link at boot until both pass. Later, gate only the port
being replaced. Require positive retirement before telling its owner to
drain. Serialize setup on the one management bus, not on either guest
queue. Use constant storage and no bus traffic for ordinary I/O. Reject
the driver if a bad second grant enables either port at boot, if failed
readback enables a replacement, or if Linux cannot repeat the mounted
copy and independent handoffs through the same code. Check freestanding
compilation separately from the native execution against generated RTL.

### Provision SUME from the named-owner streams

Use one private management serial connection after the stock BIOS boots a
small application. The application consumes a complete checksummed command
and calls the same C lifecycle driver as the Linux card carrier. The host
retains ownership history and the private worker streams. No endpoint or
MAC can invoke management. Never send keys in command arguments, a ROM
image, or output. A tag and checksum bind each response to the command;
this is corruption detection, not authentication. Keep the port exclusive.

Read both complete grants before issuing boot. After any lost or ambiguous
response stop issuing commands and leave unresolved histories intact. Never
retransmit. To request retirement, the platform supervisor must have stopped
guest access, completed FLR and stopped old DMA, and drained the selected
MAC at a frame boundary. Only an acknowledging retirement may send the
owner `D`; a clean storage result also requires the manager's own report.
Preserve the other link through individual retirement. The firmware and
controller do not treat serial disconnect as a fence or a clean export.

After the card positively acknowledges retirement of one of two independent
quorum ports, a missing owner receipt is a storage error for that port,
not an ambiguous board command. Emit `handback-unresolved` for its exact
session, with no closing index. Keep its recorded history for inspection
and exact receipt recovery. Wait for the supervisor's separate fence for
the other function, acknowledge its retirement, and verify its own receipt
as usual. The launcher still exits unsuccessfully. Do not retry the first
command, continue after an uncertain serial response, or split the return
of a shared Pool.

In the LiteX Linux carrier, unmount the virtio-fs source normally, then
kill and reap QEMU after it syncs a rename on the still-mounted ext4
volume. Keep the card and both owners alive until the existing FLR, DMA,
MAC and handback checks complete. The successor must see the recovery bit
and find the renamed file absent in an `ro,noload` mount before Linux
replays the journal. This tests guest loss on virtio-blk, not recovery of
an interrupted virtio-fs mount or card, voter or media power loss.

An independent quorum file owner can also return its writer after guest
loss without a FUSE `DESTROY`. The trusted supervisor sends `X` for the
file function only after stopping its guest and proving FLR, DMA isolation
and MAC drain, just as for `F`. The launcher requires a positive
`RETIRE_FILE` acknowledgement before forwarding the distinct request.
The live file owner must have no failed or partial transport exchange and
no unresolved canonical edit. It drops the guest session and its volatile
handles, retires the attachment pin, checkpoints the exact grant, and
requires the quorum's committed return. Report `guest-loss-handback`, not
a clean FUSE unmount. If a port, owner or receipt is lost, keep its history
unresolved; an already saved checkpoint can still recover a lost return
receipt. `X` is not accepted for a local or shared Pool and cannot be
used for live replacement. An ordinary `F` still requires `DESTROY` if
the guest used the filesystem. None of these commands infer fencing from
guest or management EOF.

For live replacement, the old manager returns a durable receipt that the
broker checks against the session and generation it sent at admission.
Accept a new private stream only for that retired function, with the same
enrolled attachment identity, the next session and a generation no older
than the reported handback. In firmware, compare the command's prior
session with the cached grant before calling the shared rebind driver;
never accept the caller's claimed prior key. Keep the old DMA and guest
access fenced until admission is acknowledged. A wrong successor that
never reached the card and a serial timeout after installation are
separate outcomes. Only the former permits another successor offer.

### Recover one storage attachment

At `tidefs/tidefs@941eea7fb`, a fenced link needs a cold reset to
install a new session. That disrupts unrelated I/O. Use a trusted `sys`
control port per storage attachment instead. Start unbound. Retire only
when offline, at status zero, after all queues and services on that
function drain. Exclude concurrent register accesses and resets. An
unbound function ignores guest writes. A guest reset alone can't retire
an owner, clear a fence, or discard a quarantined DMA mapping.

Keep the last session number and accepted generation across retirement.
The manager must give the [block](../../../gateware/frame/peer/src/block.rs)
and [file](../../../gateware/frame/peer/src/file.rs) peers a strictly
higher session and a nondecreasing generation. Check both on the card. Trust the manager to retire the peer's old rights,
resolve ambiguous operations at the selected root, and preserve freshness
across power loss. Keep the export, MAC addresses and serial fixed.
Install the new key, session, generation and block capacity together. Reset only
this attachment's operation numbers and protocol state. Neither the MAC
bridges nor the shared DDR and PCIe interfaces restart. Finish discarding
an old partial RX frame through its last beat. Reject delayed responses
even if the new operation uses the same number and length.

The cost is per-attachment registers and comparison logic on the control
path. Check the transition on the generated circuit. Exercise delayed
traffic, refusal with debt outstanding, independent progress, and driver
removal and reattachment. Reopen the members and check bytes and roots.
The circuit does not allocate sessions across power loss. Local management
owns that history. Peer election, key distribution across hosts and a
board management processor remain separate.

### Cross the PCIe clock once per logical transfer

At `tidefs/tidefs@8e89e52f2` the decoded endpoint runs on the 100 MHz
DDR system clock. Use an independent user clock (125 MHz in the Linux
model, Xilinx PG023 v4.1 table 2-23). Keep the requester on that side.
It must match a return to a read accepted by the endpoint, not to an
entry waiting in a crossing FIFO. Keep the queue walkers, BAR registers,
services, and DDR ports on the system side. Do not cross one queue's
split transfers or ordering reads individually.

Use a separate request and reply slot for each queue. The queue already
keeps the validated command and ring pointers until retirement. Synchronize
a single publication bit in each direction and capture the held bus into
destination registers. A stopped clock can delay a transfer indefinitely,
but can't change its owner. Require bounded source-to-capture paths in the
physical implementation (Vivado UG906, CE-controlled CDC). Cold reset
requires isolation and synchronous reset on both sides. A function reset
never clears a slot or the shared requester.

Give BARs one independent round trip. Execute each access once, even when
the endpoint stalls the reply to a read-to-clear interrupt. Register IRQ
levels before synchronization. Separate function-level reset (FLR) from
virtio device status reset. Block new accesses to the resetting function,
wait for an earlier accepted access to that function, then hold the reset
across the system clock until its queues and services drain. Mask its
interrupt from the start of FLR and wait for the synchronized level to
clear. Return one FLR completion per assertion. A stalled file reset
must not stop a block BAR or FLR. If the endpoint loses the ability to
drain, keep the old mapping until isolation. Do not use the PCIe link's
reset as a local flush.

This adds two synchronization delays and payload registers per logical
transfer. Measure area and replay cycles against the synchronous port.
Check the controls, stopped clocks, stalled replies, overlapping resets,
posted writes, and both Linux devices. These checks do not prove physical
synchronization, PCIe compliance, timing, or board behavior.

### Share one PCIe requester

At `tidefs/tidefs@f40d9eb71` the endpoint accepts three independent byte
streams and returns an ordered acknowledgment even for a write. PCIe memory
writes are posted. Sending a write into a FIFO doesn't retire it. A single
shared transfer slot would make a missing block response stop both file
queues. Instead give each queue one tag and arbitrate each request, not
each completion. Advance priority on transfer and hold a stalled choice.
Use a separate return stream. A slow tag must not monopolize either stream.

Keep the endpoint external. Model decoded memory requests, not the raw
AXI4-Stream pins. Require two functions with the full standard PCI
capability lists in the [endpoint contract](../../../gateware/frame/README.md#connect-the-virtio-functions).
The Virtex-7 Gen3 user configuration window alone does not meet that
contract. Use one 128-bit little-endian window per request.
Split an unaligned access into at most two aligned windows. Enable only
the bytes the queue validated. A window never crosses a page.
Keep the checked command in the existing queue registers until retirement.
Save only the first word of a split read. Wait for its completion before
issuing the second read. Fail the whole read on either error.

After the final write fragment, issue a one-dword read with all bytes
disabled, on the readable available-ring page. Require one traffic class,
the same requester identity, strict ordering and a coherent host memory
destination. See Intel VT-d architecture specification rev. 5.0 §3.14.
Use its successful completion to drain the posted writes, not to infer
that a write reached storage or to detect silent loss. Require valid
mappings and independent platform error handling. Prefer a round trip per
store over a queue of unretired writes until this cost is measured.

A failed drain quarantines the function. An unowned completion or wrong
function compromises routing, so quarantine both. Don't release a mapping
on a missing return, timeout or function reset. Only isolated cold reset
clears quarantine. Require the endpoint to deliver each read result once,
with the right tag and bytes, and never alias a late result to a reused
tag. A canceled command can still change RAM. Never retry it on the card.

Check the arbitration, byte placement and retirement rules against the
generated controls. Exercise out-of-order responses, backpressure, read
failure, posted stores, reset and reuse through the BARs. Repeat Linux
with both functions. Report cycle and area differences, not PCIe latency.
The endpoint still has to provide two function contexts and bridge its
user clock. Neither capability follows from a choice of datapath width.

### Cross the MAC clocks at frame boundaries

At `tidefs/tidefs@e4464ebcf` the storage engines and the external MACs
share a clock. The DDR3 model uses a 100 MHz system clock. The 64-bit
MAC profile in Xilinx PG072 v15.1 uses 156.25 MHz client clocks. An
asynchronous FIFO of words alone can underrun in the middle of a transmit
frame. A receive FIFO that discards only the words it can't store can
splice two frames. Neither failure is acceptable.

Use a separate TX and RX clock for each port. Store complete frames in
dual-clock RAM. Publish and return each slot by toggling a single bit
through two destination registers. Don't cross the address, length or
ready signal. Hold the final system-side TX word until the corresponding
MAC transfer retires. One slot suffices because the protocol has one
transmitter per port. Delaying that last handshake keeps the existing
frame arbiter locked, the reply timer stopped and function reset pending.
A lost link fences an active exchange, not the physical transfer. The MAC
must accept a held frame or the owner must isolate and reset the path.

Reserve two RX slots to accommodate adjacent replies to the two file
credits. Alternate slots only on successful publication or retirement.
The MAC cannot pause reception. Drop a frame through its last beat if
the next slot is busy, the lane mask is short, or the length or final
status is bad. Keep the existing session and tag checks on the receiving
side. The slower system side can still drop frames under sustained load.
The protocol retries once, then fails closed. Each of the six slots holds
up to 84 words. The RAM reserves 128 addresses per slot and stores `last`
alongside the data. This costs a frame of delay in each direction and
doesn't provide line-rate service.

Reset both sides of each transfer together at a system cold start. Supply
synchronous resets in their own domains and hold off traffic until all
have reset. Never reset a single side on function reset or loss of link.
Check slot ownership, publication and retirement under stalls. Reject an
implementation that leaks a partial frame, reuses a live slot, acknowledges
reset before the last TX beat, or changes the guest or recovered bytes.
Use independent clocks and overload the actual bridge. Run the card fault
replay and the Linux boot with shared LiteDRAM. Simulation cannot check
metastability, physical skew or timing closure.

### Share the DDR3 controller

The Linux test at `tidefs/tidefs@062505b8f` returned data one clock after
accepting each command on three independent memory models. It could miss
an address truncated by the controller port, a lost return at a bank
change, or a reset that breaks another queue's transfer.

Use three native ports from one LiteDRAM crossbar. Keep the queue engines
and controller in `sys`. Require 24 word address bits and 256 data bits
before connecting. The reference has two MT41K128M16 devices in one rank,
four phases and a nominal 100 MHz system clock. This gives 512 MiB and
one 32-byte word per DDR3 burst. Address bits 7 through 9 select the bank
with the default row-bank-column mapping. The first 128 words of all three
reservations therefore compete for one bank. Don't replace the crossbar
with a card-side arbiter or assume one demand per cycle. The bank lock
and delayed data phases belong to LiteDRAM. An active controller can
request a word or deliver one even after the host resets a function.

Prove the disjoint addresses for every region and legal index. Recheck
`payload_step` and `function_step` for stalls, cancellation and ownership
through reset. Those proofs assume truthful in-order data events. Check
that assumption on the actual upstream crossbar and controller with its
DFI-level PHY model, not an implementation of those IP blocks in TideFS.
Compare every store and return, force same-bank traffic and cross a bank
boundary. Reset during writes and during readback. Require no early reset
completion, no publication and safe reuse, then boot Linux on the same
build and check the same recovered bytes. Keep the native-port fault
bench for damaged or missing returns. This test cannot establish timing,
PHY calibration, fair service under arbitrary traffic or link bandwidth.

### Test both functions with Linux drivers

At `tidefs/tidefs@15109e2d4` the card replay chooses the negotiated
features, queue addresses, FUSE arguments and interrupt order. It cannot
show that Linux makes the same choices. Use the QEMU 8.2 PCI proxy on
x86-64 KVM with two functions in one slot. Model the configuration space
and route BAR accesses and level interrupts, not virtio devices. A vhost
backend or a synthetic driver would bypass part of the path under test.

Give one trusted, disposable guest both functions and fixed, shared RAM.
Route only card-issued transfers through the RAM regions supplied by each
proxy. Require bus mastering and an in-range access before touching RAM.
Return one ordered acknowledgment per transfer. Do not follow descriptors
in the proxy. The card still owns all three rings. This exercises the
`dma_step`, `publish_step`, `function_step` and `interrupt_step` contracts
in `proofs/guest-queue`. It does not test address translation or isolation
between untrusted guests. Reject migration or live memory reassignment.

Run the generated card with shared LiteDRAM. The Linux owner must use
ordinary named Pool datasets. The single-frame member and simulated Join
remain a separate fault test: at `tidefs/tidefs@95236a66b` the Linux
boot inherited a 4,032-byte file limit, a second synthetic virtqueue and
no authority to create files. Those limits belong to the fixture, not
the card or the named Pool. Keep the same authenticated packet parser,
retry cache and queue separation in both tests.

Pass one completely reassembled FUSE request, its lane and its saved
reply capacity directly to `run_named_guest`. Never give the peer guest
memory or reconstruct descriptors. Keep the mount owner until a successful
DESTROY, a completed fetch and a positive handback from the board model.
A driver replacement retires just that function. At final shutdown both
MACs must be empty and both file lanes and the block operation complete.
EOF alone must never release the owners cleanly. A failed barrier, a severed session
or a transport error requires recovery, not a clean export. Reimport the
same filesystem under a new session before testing the recovered names,
data and attributes. The file generation is the admitted Pool root at
mount, not a per-write receipt.

Bind block to an exclusive named volume in another Pool. Translate the
512-byte sector interval to its covering 4 KiB blocks. Preserve both
untouched ends of an unaligned write under the same exclusive owner.
Only a complete write followed by successful Pool publication earns a
stable reply. Read and flush the named volume, not a shadow image. Use
the Pool root generation for the reply. A failed publication must end
the session without clean export or a second write attempt. Reopen the
volume across driver replacement and check the whole test image. Two
Pools allow independent reimport without contending for one writer.

Bound the boot and fail on lost peer contact, a failed mount, missing
interrupts, missing traffic or mismatched bytes. Exercise direct block I/O,
namespace changes and multi-page files. Serial simulation pauses for the
owner. Use it for interoperability, not throughput, PCIe timing or persistence
under power loss. This test connects the ordinary owners to modeled MACs;
it doesn't supply a production network service or a supervisor.

### Parse block bytes across descriptor boundaries

At `tidefs/tidefs@c3f77aeae` the card requires a separate header and
status descriptor. VIRTIO 1.2 §2.7.4 permits a chain limit but not this
framing assumption. Keep the 64-span snapshot. Check the first 16 readable
bytes and the last writable byte as framing. Count only the data in each
span against the 32-segment and 4096-byte data limits. Reject a direction
reversal, data in both directions, a short header or missing status before
payload DMA. Include framing in the overlap and aperture checks.

Accumulate header fragments in the existing request register. Limit each
DMA to the smaller of the remaining header and the current span. The
service must still see one complete first beat, followed by any write
payload, without an extra transfer for a contiguous header. Save the
last byte's address separately so that an error can write status without
writing any preceding read data. Retire that store before publishing the
used element. Its length certifies an initialized prefix, not the number
of stores (VIRTIO 1.2 §2.7.8.2). Report zero if an error skips a nonempty
read grant and one if status was the only writable byte. The software
ring currently counts the trailing status even across a gap. Check this
field against the prefix rule and compare the other bytes with software.
Repeat with different splits on the card.

### Carry both file queues over one additional MAC

Use the second link for one exclusive filesystem session. One credit per
queue lets a forget finish while the ordinary request awaits its reply.
Keep the credits, packet buffers, counters and hash contexts independent.
Share the transmitter at frame boundaries, alternating on contention.
Lock the choice on the first offer, not the first accepted beat. Broadcast
received frames to the two decoders. Use different authenticated protocol
identifiers so neither queue can accept the other's reply.

Send a checked FUSE packet as a train of zero-padded sectors. Bind the
exact byte length, reply capacity, session and operation to every sector.
The peer dispatches only after the final sector. Its final acknowledgment
carries the exact size of the saved reply. Fetch that reply under the
same operation number. A forget ends at the acknowledgment. Retrying a
frame must return cached bytes, not run the operation a second time.
A completed dispatch is not a storage barrier. The filesystem owner owes
the FUSE operation's actual result, including any required sync.

If a function reset discards a live session, retain the fence until a
fresh binding. Do not retry on a new owner after an ambiguous outcome.
Exercise write, sync, forget, lost replies and reopened bytes through a
file-backed owner. Keep the existing block traffic and refusal cases.
This design does not implement a MAC, endpoint or cluster protocol.

### Stage one FUSE packet per queue

The queue at `724f4ff7d` admits 128 KiB of data plus up to 4 KiB of
framing. A block staging extent cannot hold the largest packet. Give each
file queue its own 33-page return bank and native port. Use the same
controller as block I/O. Decode the last page separately so the extra
address bit needn't double the block RAM. Reserve three disjoint areas
within one aligned MiB of DDR. The board supplies fair service through
one LiteDRAM crossbar. A stalled ordinary request must not hold any
resource needed by the priority queue.

Reuse a queue's extent for its reply only after transferring its checked
request. Pack bytes across descriptor boundaries, zero-fill the last
word and transfer only the exact byte count. Check the FUSE length and
queue class against the captured header. Require a zero-length completion
for a forget and a matching unique ID and length for an ordinary reply.
Do not release the first guest byte before verifying the last DDR page.
Fence the function on an invalid reply or a failed check. Function reset
must wait for both file ports to drain. It cannot revoke a remote write.

Test page 33 separately, including damage to its last word. Verify that
file traffic cannot change the block extent. Compare the area with the
block path and measure the extra staging delay. These checks do not
establish durability, remote service progress or physical DDR timing.

### Exercise the last file page through a mounted guest

Require the named worker to accept a 128 KiB write and return a 128 KiB
read. Check the packed FUSE lengths at the MAC: the header forces the
257th sector in each direction. A single Linux system call can split
into smaller requests and doesn't by itself establish either result.
Keep the lost terminal write reply and check that the owner dispatches
only the intended writes.

Follow the full write with an unaligned overwrite spanning three pages.
Shrink inside a later page and regrow to the original size. The byte
oracle follows [AuthenticatedMappingResize](../../../proofs/local-root/AuthenticatedMappingResize.v):
keep the overwritten prefix and return zeroes after the cut, including
on cold reopen. Check both endpoints of the discarded range before the
shrink so that an already empty suffix won't satisfy this test.

### Admit filesystem packets independently of descriptor boundaries

At `92de6ca86` the queue requires a separate 40-byte request header
except for a single 48-byte `FORGET`. That rejects a header split across
two buffers and accepts ordinary requests without space for the reply.
Follow VIRTIO 1.2 §2.7.4 and the framed guest path in
`tidefs-guest-ring/src/file_dispatch.rs`. Keep one descriptor snapshot
and check both directions before the first payload read. A descriptor
boundary doesn't delimit a FUSE header, argument or result.

Bound each direction to 128 KiB plus 4 KiB for framing. Reject zero-length
spans, a readable span after a writable one and a header shorter than
40 bytes in total. Require at least 16 writable bytes on the ordinary
queue. The priority queue carries forgets and permits no writable spans.
Return only the actual reply bytes, even if the last span is longer.
Check the header fields separately in the filesystem service.

Use the existing 64-entry snapshot, not another copy of the request.
Test split headers on both queues, a reply ending in the middle of a
span, and refusal before service when the final span leaves too little
space. Retain the block-specific segment limits and direction checks.

### Carry an exclusive attachment over a MAC stream

At `9f41f304d` the simulator supplies a trusted storage result directly.
Replace that boundary with a private card-to-member link. The board
supplies the 10 GbE MAC, transceiver and an authenticated session for one
exclusive attachment. The card crosses the client clocks. Use the 64-bit
PG072 client streams with FCS insertion and removal. RX has no
backpressure. Buffer an entire frame and discard it if the lane is busy
when the bridge delivers its first word. Never authenticate the suffix of
a discarded frame. Hold a stalled TX offer even across FLR.

Use a sector as the unit of credit. Each request carries the session,
attachment, operation, range, ordinal and preceding request tag. Each
reply authenticates the same context and the exact request tag. Use keyed
BLAKE3 over the full header and optional sector, with distinct request and
reply roles. This checks integrity, not confidentiality. Don't use this
private link as a cluster transport, membership protocol or key exchange.

The peer owns one bounded request. Assemble a whole write before calling
storage. Read a whole range once and hold the snapshot for later sectors.
The card sends only authenticated read sectors into DDR, then checks the
entire return bank before DMA. Only a terminal stable reply from the
exclusive owner can complete a write or flush. Require a nondecreasing
root generation within the session. A received sector isn't a commit.

Keep the last request tag and reply on the peer. Resend exactly the same
request once on timeout. A duplicate gets the same reply without a second
storage call. If the outcome stays unknown, fence the attachment through
function reset. Reopening requires retiring the old session on the peer,
rechecking the recovered root and provisioning fresh session material.
Do not treat a timeout as a rollback or reuse replay state after restart.

This serializes one round trip per sector and adds authentication work.
Measure clocks and area, not wire-rate bandwidth. Reject any prefix write,
corrupt or stale read, success on a nonterminal acknowledgment, or second
mutation after a lost reply. Compare the entire member volume on reopen.

### Separate the two storage peers

At `tidefs/tidefs@65b7cd528` the Linux test can only reach the named
owners by writing text to a single simulator process. The two ports share
its lifetime. Their packet decoders hard-code the test MAC addresses,
attachments and keys. Neither decoder can serve a provisioned card. Don't
introduce a third decoder or give a remote host a guest RAM mapping.

Use the same [peer library](../../../gateware/frame/peer) for the two
replays and the independent Ethernet endpoints. A trusted local caller
owns one admitted dataset and one private link per session. Bind the
address pair, attachment, strictly increasing session, root floor and
fresh key before I/O, as on the private Wishbone port. No packet can
select a dataset, open a Pool, supply a key or initiate a takeover.
Return the real serial and sector count of the pinned volume. Use the
ordinary named guest's fixed persona, not credentials from Ethernet.
Test-only fault injection changes a copy of the outgoing frame outside
the library. Keep fixed grants and trace vectors out of a running peer.

Match one request per frame with no FCS, as at the card MAC. Ignore
unrelated traffic, stale bindings and invalid tags without touching the
owner or its retry cache. A reply is evidence of exactly one authenticated
request on one lane. Keep one answer per lane. Authenticate a retry even
if the cached tag matches. In particular a retry of the final write may
still carry the generation from *before* publication. Dispatch once,
cache before transmission, and return the identical answer to that retry.
Once the lane advances, older operation numbers cannot dispatch again.
A storage error, invalid authenticated sequence or transport loss ends the
session. Don't risk repeating a mutation whose outcome is unknown. A
fresh session starts with empty caches after the previous owner releases
for recovery or cleanly exports. The manager must confirm card drain;
link silence isn't an acknowledgment.

A slow commit blocks its owner, not the other link. Bound memory by one
request or result per lane and one saved Ethernet response per lane,
independent of uptime. This favors a small local owner over a shared
multiplexer with unbounded completion history. Serial round trips and
synchronous barriers can limit throughput. Keep the existing Linux
workload, complete-volume comparison and precise fault replay. Reject
any duplicate dispatch, old-grant answer, premature release, failed
independent recovery or change in the guest data. Compare against the
ordinary named owner, not a byte array in a network echo server. The
cycle model cannot establish physical link speed or OpenZFS parity.

### Exercise a silent link under Linux

A frame sent on one link cannot suspend the card's clocks. Poll both MACs
with the PCI endpoints. Let the card, not the Linux test supervisor, time
out a missing reply. Keep the manager out of the data path. As in
[link_step](../../../proofs/guest-queue/Link.sv), expire one reply credit,
retry the same operation once and fence the attachment on a second expiry.
[dispatch_once](../../../proofs/guest-queue/CardPeer.v) applies only to the
same live session. Losing both answers can hide a committed write.

Submit an asynchronous direct write in the guest. Lose both answers to
that write. Require a filesystem barrier to complete before the block
error, then new filesystem work while block is fenced. Require block I/O
errors until the driver drains and the manager grants a replacement. Check
that the lost write reached the named owner once and survived reopen. No
clock ratio or latency claim follows from polling a simulated MAC.

### Preserve the filesystem generation on clean handback

The card pins one file generation for a session, including all its
retries. That generation cannot describe a later durable filesystem
publication. Returning the pre-mount probe on handback would allow the
same Pool and dataset at that old generation to serve the next guest.

Keep the probe on the held import. Check the actual mounted dataset and
its Pool generation before programming a grant. Don't change the wire
binding during a session. On a clean handback sample the same owner's
Pool generation **after** closing the mount and before releasing import
custody. Return that floor only if the export succeeds. On any failure
require recovery instead. Don't reopen the member to obtain a floor:
that would release the exclusion before observing the result.

This adds two owner observations per session, not a read per packet.
Refuse even a valid older copy with the same IDs before granting access,
then reopen the current root and read the synced bytes. This check assumes
one nonforking Pool history. It doesn't select a root after a crash or
detect two different roots at the same generation. The manager must
retain the handback floor and exclude old writers.

### Rebind a card to operator-created storage

An owner that creates its own Pool and runs both sessions can hide a
missing handoff. Have `tidefsctl` create the exported Pools and named
objects. Give the worker a preselected roster, dataset and persona, not
permission to create them. Use the same import locks as the CLI. Keep
root authentication material and session keys off the command line and
Ethernet. An internal child, not a second operator interface, suffices.

One supervisor per attachment owns the descriptors between sessions.
Launch a fresh worker with a private control socket and no inherited guest
memory. It can signal readiness only after the actual pin passes. Require
positive card drain, successful export, a complete returned generation and
successful child exit before launching a replacement. Keep the floor in
local storage; neither EOF nor a partial reply can release the session.
Use a new number and key and forget the old reply cache. Stop on failure:
the manager cannot infer rollback from a missing terminator.

Compare both links with the previous Linux boot, including the lost write,
independent progress, no extra dispatch and old-copy refusal. Read the
entire volume through Linux after driver and worker replacement. Keep
setup and teardown off the data path. Retain at most one live owner per
link, not a server per request. Expect startup and import cost on each
handoff, not on ordinary packets.

### Observe a directory tree from the guest

A read of a known path cannot tell whether another name disappeared,
directory iteration duplicates a name or metadata followed the wrong
inode. Use two unrelated directories. Give the open regular file a
binary `user.*` attribute larger than one page before moving it between
them. Keep its descriptor open through rename. Add a relative symlink
at the destination and resolve it from a different working directory.
Exercise create, conflict, replace, list, short read and removal of a
second attribute. Verify the exact surviving names without assuming
listing order. Compare target bytes and resolve the link back to the
same file. Check both directories after sync and on both restricted
remounts, including denied mutations.

Use the existing xfstests models for rename, link targets and attributes,
and the ordinary mounted dispatcher. Keep the file transport independent
of these operations. No metadata cache on the card, additional dispatch
queue or per-packet work. The test assumes a single guest with no other
writers and a successful export, not crash recovery.

### Restart local management between grants

At `02d805070` the simulator guesses the next number and the supervisor
is the only copy of the closing generation. Neither protects an operator
who restarts both processes. Give each attachment one separately enrolled
record on trusted local storage. Bind it to the MAC pair, attachment,
Pool, dataset and device kind, not the current path or read-only policy.
Retain no key. Don't initialize missing state on service startup.

Hold an exclusive lock while admitting and serving. Check the saved
floor before writable activation, even if a new caller supplies a lower
one. A failed probe exposes no grant. After pinning, sync the new session
and opening generation as busy **before** sending the first grant byte.
Give the card the actual number instead of asking it to count handoffs.
Write the clean closing generation only after positive drain, a complete
return and successful worker exit. Refuse missing, damaged, busy or
mismatched records and exhausted numbers. A crash before publishing a
grant can require manual recovery. Never infer clean return from an
unlocked file. No lock or state I/O per packet.

Assume a single non-rollback history and a local filesystem that honors
locking and sync. A checksum detects accidental damage, not substitution.
This is not replicated fencing. A worker alone cannot certify its own
exit, so put the two syncs in the manager. Do not write to the exported
Pool for this purpose: read-only grants must leave it untouched. Run a
fresh manager per session on both Linux devices, try pre-write copies,
and disconnect management with the MAC still live. Any grant on lost
return, or either device needing in-memory session history, fails the test.

### Recover a busy history without inventing a handback

At `9e77c84e7` a busy record has no supported successor. Keep the
ordinary path unchanged. An explicit recovery request names the exact
prior session. The trusted supervisor must first exclude the prior card
and its DMA (confirmed retirement, or reset and drained endpoint), stop
the old owner, and exclude other writers. The manager checks the request
under the history lock. Pool import separately checks exclusive custody
and matches the Pool UUID and name on the retained resources.

Offer the generation and BLAKE3 digest of the selected canonical Pool
root after the read-only admission probe has validated the named dataset.
Confirm those exact bytes over the private setup channel. Don't select
an older image because its generation meets the floor. Keep the same
exclusive claim and descriptors through the ordinary serving open. The
filesystem still requires its external root key before ready. Neither
this confirmation nor an unkeyed digest can override Pool recovery and
filesystem authentication. No grant on stale, mismatched or unconfirmed
selection. Recovery does not execute or replay any prior guest request.

Advance directly from busy to a newer durable busy record before issuing
bytes, with a new session key. Do not synthesize a drained report or write
clean in between. Clean still requires the new session's positive return.
Cut a real owner after acknowledged writes, prove ordinary restart
refuses, try a wrong digest and a prior-session approval, and check the
known contents through a fresh Linux device. An operator must resolve
uncertain operations against the recovered storage before resuming the
application. A lost history, nonexclusive ownership or an unverifiable
root still stops admission.

### Attach an immutable named snapshot

Use the existing private named attachment selection with the exact
`dataset@snapshot` path and the snapshot's catalog UUID. Never resolve a
snapshot path as a live head. The name is a location; the UUID binds the
manager's history and, for block, derives a distinct serial. If an operator
removes and recreates the same snapshot name, an old selection refuses it.
Do not replace an online block disk by rebinding it to a different object.

Require an explicit read-only selection before opening the Pool. Keep the
retained member claim through serve and export. The block owner pins the
verified captured geometry and volume root, not the live volume's mode,
capacity or data map. The file owner uses the authenticated read-only
snapshot engine and normal FUSE dispatcher, with no background writer or
writeback. Its callback names the snapshot UUID after the mount has opened.
Use the Pool generation, not the captured dataset generation, for the
attachment floor and card protocol. This changes neither queue feature
negotiation nor the wire format.

Seal content through the ordinary Linux devices. Create snapshots through
the product administration commands, then change both heads. A fresh
Linux guest must read the pre-change bytes and fail writes on both devices.
Try the live UUID, a missing snapshot and writable access. None may issue
a grant or change the member. Keep snapshot creation and destruction on
their existing owner paths.

### Admit a read-only named volume

The Pool decides whether the named export is writable. Require the manager's
selection to agree with the probe before opening the serving view. Check
the pin again before readiness. A read-only probe selects a read-only open,
never writer activation. Even an authenticated block write on this link
must fail before accepting payload or acknowledging a sector. Apply the
same read-only policy as the software guest; flush has no dirty data.

Keep the serial fixed. Access can change only on a fresh block grant,
after detach, never by changing driver features or a guest reset.
Install a single mode bit with the grant: write 1 for writable or 2 for
read-only to management word 46. Reject other values. Changing a file
grant cannot change this bit. Offer and require `VIRTIO_BLK_F_RO` on a
read-only grant. Reject every OUT with IOERR, consuming its descriptors
without starting a storage command. Retain the normal read and ID paths.
Use the pinned mode without another catalog lookup or round trip per read.

Exercise a driver replacement with the same serialized disk after the
operator sets `access.readonly=on`. Compare the complete member before
and after read-only service. Separately post an OUT below the driver and
try a write at the peer boundary. A guest `BLKROGET` check alone tests
neither. Keep the mounted file device available throughout the switch.

### Grow the volume between block drivers

At `73cab69eb` the resource lock also freezes the disk capacity. This
forces a cold reset of both functions even when only the block driver
has detached and the exported volume has grown. Follow the detached
resize rule in [guest interfaces](guest-interfaces.md): no live config
change, no implicit shrink and no unpinning the disk identity.

Use the initial sector count as the first grant's exact size. Stage the
pinned worker's count after the block key (words 44 and 45, low first).
Write word 46 to install and word 47 to retire. Reads of those addresses
still report the accepted generation. File grants do not change. Check the
same 4 KiB alignment and signed byte-offset range as the named owner.
Preserve the accepted count across retirement and refuse smaller counts.
For growth require a prior grant and a strictly newer Pool generation.
A manager must verify the serial and use the exact capacity and generation
returned by the new owner. The card cannot itself verify a Pool resize.

Change both halves of the visible count only on the accepted block
install edge. Feed the same register to configuration and I/O admission.
Keep the rest of the resource map locked. Test failed staging, rollback,
shrink and a live grant, then grow an exported volume with `tidefsctl`.
Have Linux reprobe it without detaching the filesystem. Check the old
extent, the zero-filled extension and the new end of device. No capacity
change notification is required: the new driver reads it at probe.

### Restrict a named filesystem session

A trusted manager can restrict a new filesystem session to read-only.
Pass that request to both the Pool claim and the ordinary mounted owner.
Use a read-only view for the identity and generation check on such a
claim. Otherwise probe without label activation and let the ordinary
mount path resolve the effective dataset policy before admitting writes.
Neither the guest's mount flags nor a new session may override an
inherited read-only property. A failed open must not retry with more
access. Keep the existing authenticated FUSE request and error paths:
the card need not replicate the catalog or classify filesystem mutations.

Test both restrictions independently. First remount a writable dataset
through a restricted owner. Then restrict only the parent and remount
without the operator restriction. Keep Linux mounted `rw` each time.
Check that mutation attempts return `EROFS`, the guest can read the
synced file and disk, and the filesystem member and generation don't
change from admission to clean export. Retain the block session across
the second filesystem replacement.

### Stage a block payload before release

At `149b51cbc` the storage test holds a whole read result on behalf of
the card. Give the card its own 128 KiB staging extent in external DDR.
A raw sector stream isn't a canonical frame. Use the fixed 4 KiB BLAKE3
engine to fingerprint each page locally, padding the last page with zeros
for hashing only. Keep the digests on chip. They check a volatile copy,
not the peer's identity, the durable format, or a storage receipt.

Pack incoming bytes into 32-byte words regardless of guest descriptor
boundaries. Hold a word from command offer through write demand. Reserve
one on-chip return bank for the **whole** operation, not one bank per
queued request. After all DDR writes retire, read the extent into that
bank. Compare each page with its input digest. Release only this frozen
copy, and only after all pages pass. Rechecking one page at a time during
release would let a bad final page change the start of a guest buffer.
A second DDR fetch after checking would trust bytes that nobody checked.

Delay the external write command until the guest data passes. For reads,
wait for the matched storage result and check all returned bytes before
offering success to the block queue. No data crosses this path for flush
or identity. Cancellation suppresses release but cannot withdraw a native
command or discard its debt. Preserve the extent through the final return.

The return bank costs 128 KiB of block RAM. One lane serializes memory,
two hash passes, and consumer stalls. Don't replicate that cost per slot.
Measure resource use and exercise maximum length, split spans, corrupt
returns, backpressure, and reset with a late return. Compare reopened
member bytes and guest completions with the direct storage replay. Reject
any early payload, storage mutation on failed staging, or cross-reset use.

### Execute a stable block operation

At `de6092afc` the card replay can complete a flush without contacting
storage. Put the decision in the device, between the block queue and a
single exclusive volume attachment. Follow `stable_request` in
`tidefs-guest-volume`: check the sector and both lengths before requesting
storage. Return the attachment's serial locally. Require a stable receipt
for every successful write, even if the driver declines flush.

Use a single outstanding command and a non-repeating operation number
within a storage session. Keep that number across function reset. The
storage side owns request staging and the complete read result. Stream
write spans into its reservation instead of duplicating a 128 KiB buffer
in the block parser. A result commits the full byte count or fails before
any read data reaches the queue. After acceptance of a successful read,
the storage side must retain exactly those bytes until consumed or reset.
It must bind the attachment, operation and data to any remote receipt.
A raw network response is not a storage result.

Cancellation discards the local request. It cannot revoke a committed
write. Don't release the attachment until storage drains, and reject a
stale result even after rebinding. Compare against the software planner
and exercise the BAR path with a real file-backed member. Reject missing
or early stable writes, changed bytes after reopening, successful short
reads and stale completions. Measure logic cost against the three-queue
front end. Single-flight DMA and synchronous storage limit progress;
this test does not measure storage throughput on the eventual card.

The named writable attachment also offers bounded discard. The card must
collect the whole 16-byte guest record, even when it spans descriptors,
and reject nonzero flags, unaligned ranges, zero length and ranges beyond
the pinned capacity before issuing storage work. A discard is one sealed
block frame, not a sector upload; the owner checks the same bounds and
returns a stable receipt only after canonical range publication. A
read-only grant does not offer discard. Verify release with a subsequent
offline shrink, not just a read of zeros. The operation does not guarantee
physical erasure.

The separate write-zeroes feature accepts one range in 512-byte sectors.
Only its `UNMAP` flag may select the discard path, and only for a range of
whole 4 KiB blocks. Otherwise the owner preserves existing mappings and
leaves bytes outside the requested range unchanged. Verify that zeroing a
mapped tail without `UNMAP` leaves it ineligible for offline shrink, then
check that the aligned `UNMAP` operation makes the tail shrinkable.

### Drive two modern virtio functions

At `057038626` the split-ring owner still takes a trusted setup pulse.
Replace that test-only control boundary on the card with common, notify,
ISR and device configuration regions on each function. Use the modern
PCI layout in the [guest reference](guest-interfaces.md), not the software
backend's vhost-user negotiation. The endpoint decodes function and BAR,
orders host transactions and provides distinct DMA contexts. The first
profile uses level interrupts, fixed apertures and no MSI-X, indirect,
packed or event-index features. Require `VERSION_1`, `ACCESS_PLATFORM` and
`ORDER_PLATFORM` for host DMA. Bound block segment size and count. Freeze
configuration for the attachment. A host reset can't reassign a live DMA
mapping.

Use three queue engines. A filesystem forget must not wait on a stalled
ordinary request. Within the filesystem function, reject overlaps with
*either* queue's tables. Keep independent interrupts and drain state per
function. A kick arriving during binding or service must survive to a
poll. A failed transfer can be ambiguous: fence the function and require
reset, never synthesize a retry. Don't report a reset as complete while
another transfer or service can still reference the old attachment.

Measure the cost of the independent engines and exercise concurrent work
through the actual BARs. A smaller multiplexed engine is not an acceptable
substitute if it blocks priority work or makes one function's reset depend
on traffic from the other. The endpoint model does not prove PCIe link
behavior or real driver attachment.

### Own a split ring on the card

At `6cfc2bfb7` only the software binding reads the guest ring. Use a single
owner per queue and a fixed DMA aperture. Capture the three tables and the
starting cursor at bind, check the used index, then accept one poll per head.
Copy each direct descriptor once. Validate the whole chain before passing
any bytes to a service. A guest changing its table later cannot redirect an
output. Keep payload addresses in the queue, not in the service. Reserve
disjoint mappings or protect every other live queue's tables at integration.

Use a 128-bit logical DMA port with one outstanding transfer per queue.
The shared requester splits unaligned accesses and reports an ordered
retirement for every accepted read and write, not just FIFO space. Don't
retire a posted write until it can no longer reach a reassigned mapping.
A PCIe transmit handshake alone doesn't provide that guarantee.
Stop must wait for both endpoint and service to drain. If a release may
have reached the host, don't replay the operation on reset.

Serial validation bounds area but costs up to one comparison per prior
span. Single-flight DMA also serializes endpoint latency. Measure the
number of transfers and clocks for 4 KiB before widening this path. Reject
an optimization that admits a chain before its last destination is checked,
lets a lost response free a mapping, or publishes an index before data,
status and used element. Compare final guest memory with the Rust binding,
including wrap and refused layouts. This implements existing queue semantics;
it does not change the exports or establish competitive throughput.

### Bind the card to a wider LiteDRAM controller

At `cf6a914ed` `connect_ddr` accepts only an exact 256-bit controller port.
Request three 256-bit ports from the standard LiteDRAM crossbar instead.
A board can supply a 512-bit native controller through its ordinary width
converter. Retain the card's 24-bit word address: zero-extend into larger
ports and reject a narrower address space. The platform still reserves the
selected 1 MiB aperture inside the first 512 MiB. Require the system clock
on both sides of the binding.

Each current card command must complete by itself. Mark it terminal before
the upstream width converter can wait to collect an adjacent half. A short
transfer, stopped producer, or function reset must not strand a write or
read return. Do not rely on a following command to deliver old data or
clear a lease. Neither guest function resets the converter, crossbar, or
PHY. Use the existing coordinated cold reset only after DMA fencing.

Use a 64-bit DDR3 model and its generated 512-bit controller as the Linux
carrier. Reuse the same queues and board firmware. Test the final word of
a short transfer, contention across independent owners, and restart across
an acknowledged durable write. Check that the three aligned queue regions
stay disjoint in 512-bit beats and that zero extension does not move the
original aperture. This is not a board clock/pin or timing acceptance test.

### A verified page from DDR

At `cffc044a1` the file model returned tagged reads one at a time. A native
LiteDRAM return has no tag and the crossbar does not wait for read-data
ready. An abort cannot simply invalidate the slot and accept a new request:
a delayed old return could supply its first beat. Nor can a consumer read
the page again after it passes the hash check and assume the bytes match.

Reserve one 4 KiB bank and one exclusive DDR page per active lane. Use the
bank first as the write queue and then to capture the ordered readback.
Reserve the entire return space before issuing reads. Hash the captured
words and release that same frozen bank only on Verify success. This costs
one write and one read per word and one bank per lane. It allows line-rate
bursts into a slow verifier without requiring line-rate hashing. A stalled
consumer holds the lane. Do not share a lane across functions until its
memory traffic and client transfers have drained.

A device reset or abort stops the client side and drains the current
memory phase; a cold reset is legal only with a reset controller and no
surviving transfers. A missing return therefore stalls reuse. The native
port must service commands in order, deliver one later data event per
command and make preceding writes visible to the following read pass.
Reject the design if stalled writes change data, a late return crosses
reuse, or corrupt readback reaches a consumer. Compare every released byte
and verdict against Rust, including when a short frame follows a full one.
This addresses incorrect buffer reuse and verification, not new filesystem
semantics or a measured performance advantage.

## What the card decides

Implementation checkpoint: the [canonical frame checker](../../../gateware/frame/README.md)
captures a manifest and operation tag at start, sends each accepted beat to both the representation checks and fixed-frame BLAKE3 engine, and returns a tagged verification result. Its single slot also checks the 64-byte receipt at its input port (the development replay supplies it from a synchronous local file adapter): stable-local needs the verified frame and matching session, operation, ticket, binding handle and digest. The file adapter earns that receipt with a write, file sync and verified readback. Its synchronous RTL path checks the committed receipt producer (`0x090/094`), absolute consumer (`0x098/09c`) and confirmed file head before presenting record bytes. A verifier acknowledgement consumes a live receipt; an acknowledged discard drains a retired receipt without reaching the verifier. Auxiliary bytes cannot supply a receipt. The synchronous completion sink must name the installed session and absolute producer position. The host checks the post-transfer producer before delivering the record and commits polled credit separately. Regular-file pools can use the clocked port for creation, writable import, attached-volume writes, and edits through a filesystem attachment selected by exact root stamp. Import on a fresh private port skips abandoned frames and requires a stable replacement allocator before publishing a changed allocation frontier. In the file-backed replay a lost completion observation or an integrity mismatch leaves the previous root recoverable, including when the failed operation is takeover itself. Namespace replay also retains the prior directory and inode bindings when a name exchange loses its catalog completion. A shared virtiofs split-ring replay exercises an exact-root export backed by that port: loss of the next catalog completion yields a header-only FUSE write error, and reopen recovers the last acknowledged bytes. A separate virtio-blk ring replay crosses two data chunks, fails an allocator Join on overwrite, and checks guest status, unchanged read buffers, and the recovered volume. These are queue-level checks, not a mounted-guest or board run. Multi-slot admission, DMA containment and physical persistence qualification remain open.
The completion-port proof covers the captured tag and ticket and the compiled slot holding its entire result under backpressure. A valid take or reset returns the compiled slot to its idle offer and clears the old receipt. The stable-bit proof checks the actual offered bit against the slot’s terminal checks and receipt latch, including the digest and identity returned on success. A newly set receipt latch requires the matching record on the actual input port; for the file-backed producer, intact delivery and file-fence coverage connect that change to the pending admission’s receipt event. Starting with a clear latch, the compiled-history proof locates the matching receipt for each stable-local offer with no intervening capture, reset or accepted result. A stable-local offer after capture requires exactly 128 committed 32-byte beats; the counter cannot wrap. The first 64 bytes of that accepted stream match the captured header, and every byte after the payload is zero. Relating the returned digest to BLAKE3 over those same bytes, proving tag freshness and establishing exactly one terminal transfer per live admission remain open.
The [standalone frame-check RTL](../../../gateware/frame/README.md#standalone-frame-check-rtl) uses the same LiteX header, padding and terminal decision logic as the verifier. For complete frames, a [clocked RTL hash engine](../../../gateware/frame/README.md#clocked-frame-hash-engine) uses the LiteX compression round to sequence leaf blocks and tree merges. Simulation checks all 256 digest bits against Rust BLAKE3 and compares the Exchange port with the scheduled Kôika rule across stalls, reset, result hold, and reuse. The [clocked VerifyIO slot](../../../gateware/frame/README.md#file-backed-join-through-clocked-rtl) also consumes receipts from a live file adapter. The file adapter looks up a published 128-byte Join and its registration by absolute position. The dispatcher checks the returned position against its consumer and a separately committed producer. In the file-backed transport the command producer registers at `0x050/0x054` implement low-shadow/high-commit with a 64-entry limit. An authentic descriptor remains invisible after the low write alone. The file adapter drives the addressed abort registers at `0x100/0x104/0x108`; only the trigger can abort a pending Join. The replay checks a partial write and a receipt arriving on the trigger edge during drain. The adapter reads the device consumer through `0x058/0x05c` using high/low/high retry; this observation does not retire the file head. In the replay, genuine later records, including a malformed one, cannot consume the current head. This is a synchronous file transport, not a DMA fetch. A separate control edge installs the session; the slot remembers the greatest unsigned operation ID it consumed, including malformed stored heads. The file replay rejects a retired registration and accepts a gap caused by a dropped preparation. A clean handover seals file submissions, closes RTL admission, then releases the addressed idle slot only after the host has drained its queues. The replay uses the returned writer for a new `StableLocal` write on the same member without resetting the slot. This does not establish physical DMA containment; destructive reset still requires quarantine and a fresh identity. The RTL issues tagged 32-byte staging reads to the file adapter. In the file replay, a delayed response for an aborted operation cannot supply a beat to the next operation at the same address. A separate replay drains the host queues while such a read is outstanding: clean release stays blocked until its tag and address return. The reader instantiates a two-entry credit table emitted from [Rocq equations](../../../proofs/frame-join/ReadCredits.v). Their history theorem equates the stored tokens with issued reads still owed a response since reset; a reply removes at most one. This proof does not cover the reader wiring or the emitter. The file session retires admitted operations from v1 records emitted by the slot on a valid/ready transfer. It does not publish a result if reset coincides with ready or the transferred record fails validation. In the malformed-head replay, the file adapter confirms the raw queue bytes separately from the canonical registration. The slot holds one v1 `Invalid` for the registered owner without a staging read, even when the descriptor names its predecessor. The host rechecks the head on transfer; reset while the error is held leaves it unresolved. This checks those histories, not equivalence for all inputs, board timing, or physical persistence.

These development checks do not establish the proposed end-to-end board role below.

For one authenticated storage-node session, `Verify(frame, expected)` reads **one immutable 4 KiB frame** and checks its BLAKE3-256 against an expected digest obtained independently from the authenticated manifest. The same bytes include the canonical domain/type/format header and payload; compare object/version/ordinal and logical length against the caller's trusted context too. A relocated physical address does not change content identity. The frame codec must reject wrong domain, malformed lengths and noncanonical padding. Large data operations use multiple frames referenced by an authenticated manifest. An empty file uses the file representation; never interpret an absent frame as 4 KiB of verified zeros.

`JoinPersist(frame, expected, ticket)` additionally requires a successful medium receipt from the trusted local storage adapter for **the same bytes, durable destination and generation**. A ticket identifies one write and its covering fence; control software binds it to `(pool, member, placement generation, physical extent, allocation generation, expected digest)` before submission. The card returns `VERIFIED` for verification alone or `VERIFIED_STABLE_LOCAL` for the successful join. This is a node-local statement. It is not a quorum vote, stable namespace publication, read lease, media sanitization or permission to answer `fsync`. Neither hashing nor PCIe completion manufactures a device flush. A caller that cannot present a trustworthy medium receipt may use `Verify` only.

**Worked path:** prepare a new data frame in owned host memory → assign its immutable identity and intended extent → issue storage write → submit the command and start hashing → successful media flush supplies the bound receipt → join completes when *both* facts match → host may include the local placement in its replication/publication protocol. Either fact may arrive first. On read/scrub there is no persistence receipt: recompute and compare to the manifest; return a typed mismatch, never silently bless an adjacent frame with the same shape. Never accept an expected digest supplied solely by the frame being checked.

### Canonical frame and trust root

For this ABI use exactly 4096 bytes; integers are unsigned little-endian. Header (64 bytes): 0–7 domain bytes `54 49 44 45 46 52 4d 00`; 8 format u16 (=1); 10 kind u16 (1 data, 2 metadata); 12 logical payload length u32 (0–4032); 16 object ID (16 opaque bytes); 32 object version u64; 40 ordinal u64; 48 dataset scope ID (16 opaque bytes). Payload begins at 64; zero-pad to 4096. Hash all 4096 bytes, not just live data. The core compares command kind, format, ID, version and ordinal, checks length bounds and padding, then compares the full digest; dataset and expected length are authenticated indirectly through the trusted digest and checked by the driver against the binding. The scope ID is not a storage-member GUID. Volume addressing uses logical byte ranges, **not** one physical frame per 4 KiB guest block; a 4 KiB block may require multiple frames in one transaction.

For reads, a validated parent/root supplies the expected identity. For *new* immutable writes the trusted software encoder derives the expected digest from the intended canonical bytes before dispatch, and binds it into the pending transaction. Until that transaction publishes, this is a candidate reference, not a pre-existing authenticated root. Count this producer work in the benchmark; computing a new digest on the card and comparing it only to itself would not verify the intended bytes.

## Hardware/software boundary and formats

One trusted kernel driver owns the board and its IOMMU domain. Userspace and guest consumers pass handles to owned frames through the storage node; no guest GPA or user pointer is a board bus address. Each command refers to an immutable staging frame owned by the driver for the duration of both hash and storage operations. If the storage stack cannot consume that same immutable generation, copy once to an owned buffer or fall back to software. Any storage buffer reuse must await *both* consumers. A volatile staging copy is not an additional persistent replica.

Reference queues: 64 command, 64 receipt and 64 completion descriptors; 16 admitted operation slots. Each ring has a 64-bit monotonically increasing producer/consumer position and power-of-two indexing. Limit producer minus consumer to the ring capacity; never compare wrapping positions as ordinary signed differences. Drain and replace the session before a 64-bit identity/position is exhausted. A slot ID alone cannot name an operation after reset. The trusted driver allocates strictly increasing nonzero operation IDs in ring order within a session. The core rejects reuse against its admission watermark; session restart requires quiescence. Do not equate this monotonic operation ID with the separate ring-position watermark. Fixed records are little-endian; unspecified bytes must be zero. Submission and receipt records are private to the host/card interface, not a format other cluster peers must speak.

| Record | Byte layout and meaning |
|---|---|
| Command (128 B) | 0: ABI version u16; 2: opcode u8 (`1` Verify, `2` Join); 3: flags u8 = 0; 4: reserved u32; 8: session u64; 16: operation u64; 24: registered frame IOVA u64; 32: byte length u32 = 4096; 36: frame kind u16; 38: format u16; 40: object ID 16 B; 56: object version u64; 64: ordinal u64; 72: expected digest 32 B; 104: ticket u64 (zero only for Verify); 112: stable storage binding handle u64; 120: reserved 8 B. The registered binding supplies expected logical length and pool/dataset context, is immutable for the request, and cannot alias another authority domain. |
| Receipt (64 B) | 0: session u64; 8: operation u64; 16: ticket u64; 24: binding handle u64; 32: expected digest 32 B. Only successful persist events use this record; storage failure takes the explicit ABORT path, never a successful receipt with an empty digest. Trusted driver publishes a receipt only after the referenced write and fence succeeded. |
| Completion (64 B) | 0: session u64; 8: operation u64; 16: ticket u64; 24: status u32; 28: reserved u32; 32: computed digest 32 B, zeroed when no complete digest exists. Status identifies verified, verified-stable-local, invalid, integrity mismatch or aborted. A late duplicate cannot emit a second terminal record. |

The binding handle is opaque to the board. The **driver** checks the full object/medium binding, including manifest context, location and logical length, before submission and before posting a receipt. The **core** checks type, version, object ID/ordinal, frame format and digest, plus equality of session/op/ticket/binding/digest on Join. A receipt can precede hash completion, but not command admission: the driver retains early receipts until a slot is acknowledged. A committed result whose return was lost is recovered from storage authority, never inferred from an empty completion queue.

Privileged MMIO control window, 32-bit aligned little-endian words: `0x00` ABI, `0x04` capability bits, `0x08` control (disabled/run/quiesce), `0x0c` state/error, `0x10/14` session low/high. Queue banks at `0x40`, `0x80`, `0xc0`: `+0/4` base IOVA, `+8` log2 depth, `+0xc` reserved, `+0x10/14` producer, `+0x18/1c` consumer. Configure split base/session fields only while disabled; latch together on RUN. Driver publishes host-owned positions through a low-shadow/high-commit write even with unchanged high word; read card positions using high/low/high retry. Single writer per position; ring ownership is unchanged by reading a register. `0x100/104` abort operation, `0x108` trigger after session/op are latched; abort is idempotent and produces at most one terminal result for a live operation. `0x10c/110` admission position: zero initially, then one past the last decided command in ring order (not its operation ID). A stored malformed head advances it when the error is held; the consumer catches up when the terminal error transfers. The watermark alone does not authorize a receipt. Posted control writes and data DMA need explicit ordering; MMIO alone is not a memory barrier.

## Datapath, resources and backpressure

Use the Kôika rules in Rocq as an independent model of the participant state and schedule. A single time-multiplexed BLAKE3 compression engine processes one frame at a time; the other slots overlap memory reads and wait for receipts. Four 1 KiB chunks per frame; retain subtree chaining values, internal parent/root flags and exact output semantics. Verify little-endian word formation and last-block handling against the [BLAKE3 specification](https://github.com/BLAKE3-team/BLAKE3-specs); CRC32C may protect transport framing but cannot discharge the identity check. Start with one compression round per active cycle as a design target; account separately for loads, parent compressions and root output. No unmeasured cycles/frame or speedup claim.

| Stage | Selected mechanism | Safety/progress condition |
|---|---|---|
| Admission | Bounded fair arbitration: when runnable, each of admission, hashing, receipt, abort and completion gets a grant within five control grants; up to 16 live slots. Reserve one terminal credit per admitted command, including an invalid command. | Never start DMA if no terminal credit or slot. Check 4 KiB length/alignment, session, command encoding, and DMA range without overflow. Registered mapping comes from the driver, not content inside a frame. |
| Fetch | Two 4 KiB ping-pong buffers in separate dual-port BRAM banks, one filling while the other drains, 256-bit payload beats. DMA wrapper provides ordered per-buffer returns or reorders before handoff. | Checked byte index, exact beat count, no simultaneous writer and hash consumer on one bank. Timeout alone does not release a live DMA mapping. |
| Hash / compare | One active context, 512-bit message blocks, 32-bit add/rotate/XOR operations; per-frame chunk/tree state reset at each frame. | Select eligible verified-length buffer fairly; captured input cannot change under comparison. Partial input, reset or mismatch cannot yield a valid digest status. |
| Receipt / join | Separate 16-entry slot scoreboard, one slot per `(session,op)`; receipt queue is independent of data fetch. | Compare **all** identity fields. Old/foreign receipt is discarded and counted, never backpressured forever behind an absent request. Do not let all slots waiting for receipts starve the receipt path. |
| Retire | Reserve space before work. Publish completion bytes, barrier, advance producer, then optional interrupt; host polls as fallback. | Exactly one terminal result per admitted live slot absent destructive reset, no success for aborted work. Return staging credit only when DMA and underlying storage ownership allow it. |

A full receipt queue backpressures the host; it never silently drops an in-scope successful receipt. A host that stops consuming completions may halt progress without weakening safety. Bound stalled-state storage by the ring depths, 16 scoreboards, 8 KiB staging and fixed compression/FIFO state. Clock-domain crossings use dual-clock FIFOs with synchronized pointer handoff, per-domain reset release and a two-sided generation handshake. Start with a 200 MHz compute-clock constraint, not a measured frequency. Bind widths, FIFO depth, clocks and vendor PCIe/DMA shell to the circuit profile. Wider datapaths or extra contexts need a new resource/timing assessment.

### Choosing the compression schedule

At `1acabd06d` the [slot](../../../gateware/frame/README.md#single-slot-fpga-synthesis)
misses 200 MHz in the ECP5 trial. The limiting path crosses both BLAKE3
layers and the final fold. The clock estimate alone does not tell us how
long a writer waits. In the file-backed `rtl_join` replay the first `Late`
descriptor was accepted on edge 588 and its completion transferred on
edge 1494. Those 906 elapsed clocks include stalled reads, receipt handling
and completion backpressure. They exclude the time the host spends writing
and flushing media between edges. They are not a storage benchmark.

**Keep one round per clock.** We tried sharing four G lanes between columns
and diagonals. The existing mix register held the intermediate words; only
the diagonal step advanced the round and permuted the message. SAT checked
that the two steps composed to the emitted round on every input. The RTL
trial reopened all eight placements. Neither check proves arbitrary
interrupted histories or an implementation of the entire participant.

| ECP5-85F, speed 8, seed 1 | Original | Shared lanes |
|---|---:|---:|
| Combinational sites | 21,731 | 20,641 |
| Flip-flops | 4,462 | 4,463 |
| Estimated clock after routing | 28.17 MHz | 36.40 MHz |
| Acceptance to transfer, same late receipt | 906 clocks | 1,375 clocks |
| Estimated elapsed time, excluding host work | 32.16 µs | 37.77 µs |

Sharing saved logic but added one cycle for each of 67 × 7 rounds. The
trial needed more than 42.75 MHz to break even. Its longest path ran from
hash phase to the receipt consumer enable (7.4 ns logic, 20.1 ns routing).
Both designs missed 200 MHz. A new schedule must address both paths, keep
receipt handling independent of hashing and beat the original transaction
under the same stalls. Duplicating engines would not shorten dependencies
within a frame, and one slot cannot supply a second independent command.
Keep software available without a card. Do not extrapolate these estimates
to 16 slots, 7-series timing closure or storage performance.

## Failure, trust and acceptance

1. On link loss, timeout or function reset, stop admission and quarantine all old mappings. Disable/drain bus mastering and outstanding PCIe/DMA transactions using the selected shell/platform's documented completion guarantee; require IOMMU invalidation completion before reusing addresses. **If containment cannot be established, leave pages pinned, isolate the board and refuse restart.** Incrementing a tag cannot cancel physical DMA. Use the [Linux DMA API](https://docs.kernel.org/core-api/dma-api-howto.html) for ownership, cache sync and publication barriers.
2. A clean quiesce ends only when queues, core, DMA, receipt and completion dependencies have drained or the operation has been safely aborted. A storage receipt may still arrive after abort; it cannot reanimate the slot. On destructive reset the host classifies outstanding results as unknown, reauthenticates media and reconstructs durable state from pool metadata before new operations. Do not persist the scoreboard as filesystem authority.
3. Prove conservation of credits, exclusive bank ownership, no out-of-range DMA *subject to the wrapper contract*, no stale/arbitrary join, faithful BLAKE3 computation for the fixed frame, and trace inclusion for the software and scheduled circuit roles. Prove progress only under finite DMA service, receipt or abort, host queue drain, clock progress and fair arbitration. The system can remain blocked forever if the storage medium never answers.
4. Check the Kôika-to-circuit theorem at the chosen revision. Its [documented flow](https://github.com/mit-plv/koika) distinguishes compilation to circuits from RTL output; do not extend that theorem to LiteX, the vendor shell, synthesis, timing or physical board. Require differential vectors, equivalence checks where supported, CDC/reset review, place-and-route reports, and board loopback with reordered receipts, ring saturation, reset between digest/fence and memory pressure. Fail the affected claim when evidence is missing. No test establishes collision resistance or authenticates media against a maliciously rewritten trusted root.
5. Benchmark software only versus host+card with the **same local receipt and caller-visible durability**. Count two DMA directions, queueing, framing, hash/transfer overlap, host CPU and media fence. If the accelerator is slower at low concurrency, route the verified role to software before submission. Never switch after an unknown outcome without resolving the old request. FPGA ownership/consensus, a direct NVMe controller and an independent durable voting node are deliberately not claims for this realization.
