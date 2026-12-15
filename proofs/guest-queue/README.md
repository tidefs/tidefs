# Synchronous guest queue: lifetime and Rust correspondence

`./proofs/guest-queue/check.sh` checks the queue model, its finite trace
examples, and the assumption reports. It needs Rocq 9.3.0 with Stdlib.
`./proofs/guest-queue/verify-ticket.py` checks the concrete Rust predicate.
`./proofs/guest-queue/verify-registers.py` checks the constructor and mutable
register bank together with the predicate it calls.
The Python checks need the same Rocq and `verus` on `PATH` (or set `VERUS`
to its absolute path). All checks build in a temporary directory without a
VMM or storage device. Both positive checks and all nine mutation checks ran with Verus `0.2026.11.29.f823b28` (`--no-cheating --compile`), its
bundled Z3 4.16.0 and Rust 1.100.0 on macOS ARM64. The ordinary `no_std`
crate also builds for `aarch64-unknown-linux-gnu` with the workspace toolchain.
The Verus run verifies the source predicate, not that cross-compiled binary.

The chain of evidence is:

1. `QueueLifetime.v`: `legal` is the transition relation. `eval_exact`
   proves both directions between it and the executable step. `QueueCases.v`
   lifts that result to finite traces of any length.
2. `TicketGuard.v`: `guard_touch` and `guard_finish` show that the small
   Boolean expression `guard` accepts **if and only if** that ticket may touch
   the mapping or finish in `legal`. These theorems do not assume that the
   caller already checked the ticket. `Touch` returns the unchanged state;
   `Finish` consumes the request, so a caller must apply its transition.
3. `verify-ticket.py`: Rocq prints the expression for that very `guard`.
   The script puts it in a Verus postcondition for the actual `allows_ticket`
   source in `crates/tidefs-guest-queue/src/ticket.rs`. It names the return
   value without changing the body. Removing the epoch or serial comparison
   must fail verification. Rejecting valid accesses during draining must fail
   as well: conformance is not just rejecting unsafe operations.

4. `RegisterStep.v` expresses the transition as nine guarded edits to a register
   bank. `dispatch_exact` relates the exact reply (including the issued ticket)
   and *all* four register values to `eval`. `calls_refine` lifts the result to
   arbitrary finite sequences, including refused calls. No assumption that the
   caller submits a well-ordered trace is needed.
5. `RegisterSpec.v` prints those same edits as postconditions on the entry
   and final values of Rust's mutable receiver. `verify-registers.py` checks
   `Registers::new`, `Registers::apply` and `allows_ticket` without replacing
   any executable body. The limit and slot count are immutable, and arithmetic
   is checked at the actual `u64` widths. The checker must reject changing a
   counter increment, acknowledging a busy stop, admitting head `slots`,
   changing registers on refusal, or issuing the caller's serial. The opcode,
   tag and edit printers and the constructor's entry-state annotation are small
   trusted correspondence code, not independently verified compilers.

**Ticket-expression bridge:** review the five spellings in `atom_text`, the `&&`/`||`
printer, the phase codes, and the script that passes the printed expression
and source to Verus. Each equality uses like-width unsigned fields: `u8`
phase, `u64` epoch and serial, `u16` descriptor heads. Within those widths,
unsigned equality agrees with equality on the corresponding Rocq naturals.
The checked Rust source is not a proof of Rust compiler or machine code.

The `with_queue` API owns a private register bank and gives tickets a lifetime
specific to that queue. `cargo test --locked -p tidefs-guest-queue` exercises
head reuse before and after a stop. Its two compile-fail examples check that
safe callers cannot export a ticket from the scope or use it on a second queue.
The Rust type checker and these tests cover the wrapper; the Verus register
proof does not prove the higher-ranked lifetime mechanism or the callback.

## Pinned split-ring completion

`tidefs-guest-ring` owns one fixed `MmapRegion` and the queue registers. For a
nonempty available ring, it admits the head and runs the decoder and writes
under one ticket. It checks every output range before the first payload write.
It releases its mapping before `stop()` returns an index fit to acknowledge.
Failure after *any* attempted write requires closing the connection, not
retrying or replying to stop. Some bytes, or even the final used index, may
already be visible. There is no rollback promise.

`Completion.v` proves the program attempts a prefix of payload → status → used
element → release-index, never retries a step, and reopens admission only on
successful publication and ticket retirement. It also checks the guard that
arms before entering fallible work. `proofs/guest-queue/check-completion.py`
compares the two Rust expressions included by the real ring code byte for byte
with Rocq's output. Run it alongside `check.sh`; only use `--write` to update
the expressions after reviewing a model change.

`cargo test --locked -p tidefs-guest-ring` uses two shared mappings of one
real file. It checks index wrap, same-head reuse, normal stop, a bad late
output range, an unwind, a partial payload copy, and a reported error *after*
each of the four stores. The observer sees the new index after a failed
release, but the backend still refuses both retry and stop. These are CPU
shared-memory tests, not a Linux virtio driver or a physical DMA run.

**Trusted boundaries:** the small emitters and ordinary Rust error/unwind
semantics; the audited `Stores` and stop call sites; the atomics and mapping
lifetime supplied by `vm-memory` and the OS. The VMM must authorize and keep
the backing file fixed. Translation of a VMM memory table, notification, and
control replies are not verified by the completion model. The adapter is not
yet a block export.

## Direct block descriptors

The service receives an owned header projection (`kind`, `sector`), copied
input bytes, and the number of writable payload bytes. It returns bytes or an
error status, never a guest address. The ring adapter uses the admitted head
to find the header, payload, and terminal status. It saves the destinations
before calling the service; later guest edits cannot redirect a write. The
single-region profile requires a separate 16-byte header, up to 32 nonempty
data segments of one direction (128 KiB total), and a one-byte writable status.
It refuses table overlaps, aliased extents, unsupported flags, and revisits.
An error status leaves even a valid writable payload untouched.

In `Descriptor.v`, `walked_response_authorized` proves that every byte in a
planned payload or status write lies in a reachable writable descriptor.
Used-ring metadata has its own authorization in the completion path. The model
uses private per-index observations, not an atomic snapshot of all guest RAM.
The Rust role classifier is the emitted four-row model (`rows_exact`). The
byte decoder, GPA translation, loop, and byte scatter are hand-written; the
model theorem is **not** a source proof of those functions. Rust also rejects
mixed data directions and enforces the finite profile limits.

`check-completion.py` checks the emitted classifier and a 512-case Rocq
oracle. `cargo test --locked -p tidefs-guest-ring` feeds that entire family to
the actual ring and compares service admission, destination bytes, used length,
and publication. Other tests change descriptors after admission and exercise
out-of-range addresses, aliases, and wrong-length service replies. The family
is exhaustive only for the chosen four-slot graph, not for the wire protocol.

The shared ring does not constitute a guest block export. For the mounted filesystem consumer see the [virtiofs probe](../../validation/guest-virtiofs/README.md).

## Read-only block requests

`python3 proofs/guest-queue/check-readonly.py` checks the Rocq read bounds, opcode decisions, and the integer widths used by the Rust planner, then compares the generated Rust expression with the one compiled by `tidefs-guest-volume`. The theorem starts at a decoded request for a selected fixed-capacity volume; it does not prove socket negotiation, storage integrity or the Rust compiler. `cargo test --locked -p tidefs-guest-volume` exercises the service using two views of the same ring memory, including errors after a successful read-only open.

To repeat the fresh handoff **inside a disposable Linux VM with working ublk, io_uring, prlimit, a local writable TMPDIR, and no existing ublk exports**, use a new capture path and run the producer before the consumer:

```sh
export TIDEFS_TEST_CUT_IMAGE="$(mktemp -d)/member.img" TIDEFS_TEST_ISOLATED_UBLK=1
cargo test --locked -p tidefsctl --features block-volume --test canonical_block \
  acknowledged_block_write_survives_server_loss_and_torn_takeover -- --exact --ignored
cargo test --locked -p tidefs-guest-volume --test guest_volume \
  fresh_ublk_cut_serves_the_guest_ring -- --exact --ignored
```

The consumer uses the observed generation, reads all 128 KiB including holes, checks the last valid and first invalid sectors, and compares the member file before and after. The test does not connect a VMM.

### Stopping before or after queue binding

`python3 proofs/guest-unbound-stop/check.py` checks the pre-bind stop rule and emits the eight owner/request/base cases compared against `Setup::apply`. With no bound ring there is no completed-I/O index to recover. A valid stop releases queue state, preserves the device-wide region and returns the configured base exactly once. A stop with no base does not acknowledge index zero. For a live or disabled bound ring, the existing transport stop rule still requires the binding to retire successfully before any reply. Run `cargo test --locked -p tidefs-guest-block --lib` on Linux for socket tests of both paths, including a reconfiguration on the same connection and a cursor crossing 65535.

### Stable guest writes

`sh proofs/guest-queue/check-stable-write.sh` checks the guest OUT range classifier, the link from observed success to the root publication model, and the distinction between an unknown outcome and a rollback. It compares the emitted Rust address check and success/error mapping with the expressions compiled into `StableExport`. The storage primitive and the device honoring its durability contract are assumptions at this layer. See the [backend-loss test](../../validation/guest-block/README.md) for what was exercised on Linux.

[CardPeer.v](CardPeer.v) models a single stop-and-wait lane during a
single grant. The same script checks that foreign traffic cannot change
the lane, that the saved answer is returned on retry without dispatch,
that an older operation cannot dispatch again, and that a failed call
fences the session. Admission, fresh ordinals, stable tag identity and
storage outcomes are inputs, not proofs of the Rust parser, BLAKE3 or
safe grant replacement across restarts.

For named filesystem handback, `file_successor_floor` requires clean close,
successful export and a matching dataset. The next grant cannot precede
the closing generation. `old_file_copy_refused` rules out an earlier
probe even if its writable open could advance the generation. These checks
assume the caller retains the returned floor and the selected Pool has a
single history. They don't detect forks at the same generation.

`HostPorts.tap_owners_require_exact_pair` checks that the launcher can
start the two TAP-backed owners only after observing both distinct names
in the required mode. The check assumes trusted names and truthful kernel
observations; it does not prove bridge topology or physical connectivity.

`HostPacket.packet_requires_exact_binding` checks that raw Ethernet
admission requires the expected interface and MAC, exact protocol, whole
frames and suppression of outgoing copies. It assumes the kernel reports
the binding correctly and the supervisor keeps it stable.

`PacketBootstrap.launch_after_capability_drop` checks that the direct
startup transition requires both sockets, a non-root service account,
no retained capabilities, and a barrier against privilege gain. The
carrier checks the resulting process credentials, not the kernel itself.

`PairedPool` checks the paired admission and return gates. Both typed
datasets and durable busy records are required for admission; two port
drains, export and worker exit are required for a clean return. It uses
the existing exclusive import claim, not a second Pool writer.
Paired recovery additionally requires a platform fence, at least one
unresolved history, both exact recorded sessions, and a matching approval
of the same Pool root. A clean record on one side cannot admit the pair.
A read-only block export cannot stage or publish an edit on a writable
Pool. File publication does not advance its attachment's block generation.
Conversely, a writable block sibling cannot authorize filesystem replay
or publication. The shared reopen fence stops mutations on both sides.

`FileAccess.restricted_file_grant` combines the session restriction with
resolved catalog access. Under either restriction, the [mount model](../mount-admission/MountLabelActivation.v)
allows neither a writable reopen nor label writes on export for a standalone
filesystem. A shared writable block import holds that authority separately. Correct catalog
resolution and FUSE error handling are assumptions. The [Linux test](../../gateware/frame/README.md#boot-linux-against-the-litex-card)
checks the two restrictions separately on the same child filesystem.

`successor_requires_return` checks the [manager's replacement rule](../../gateware/frame/linux/manager.py).
Advancing the session requires drain, successful worker exit and a complete
return with a generation at least as new as the opening pin. In `Handoff`,
`grant_is_durable` requires the matching identity, an unexhausted session
number and a synced busy record. `unfinished_refuses` rules out a grant
from that record. `restarted_grant` connects clean return to the next
manager's probe and opening generation. The model assumes exclusive access,
correct framing and durable storage without rollback. It doesn't prove
filesystem sync, process isolation, key freshness or crash recovery.

The same script checks [SectorWindow.v](SectorWindow.v) for the
[Linux card peer](../../gateware/frame/peer/src/named.rs).
`covered_window` uses `write_exact` and a whole-block capacity to bound
a sector write by at most 33 covering 4 KiB blocks. `patch_exact` shows
that publishing those blocks changes only the requested interval, even
when both edge blocks are partial. This assumes the owner reads the current
blocks and excludes intervening writers. It doesn't prove the Rust code or
the media's durability.

## Card DMA and publication

Run `proofs/guest-queue/card.sh` with Yosys and the gateware Python
environment. [CardDma.sv](CardDma.sv) checks the elaborated LiteX controls
with a reset case and an inductive step for each module.

- `dma_step` checks the exclusive upper address bound without wrapping,
  compares the accepted command with the held offer, and accounts for one
  outstanding transfer until its acknowledgment. A stop cannot erase an
  outstanding offer or response. The command stays stable even after
  acceptance, while the requester issues fragments or waits for a drain.
  Cold reset requires an already isolated endpoint.
- `publish_step` checks the order in [Completion.v](Completion.v) with a
  counter for payload bytes and no status store on a file queue. Each
  `advance` denotes one successful retirement. The check tracks the used
  length from admission through publication. It includes the status byte
  only when no gap separates it from the initialized prefix. `clear`
  cancels publication. A DMA fault cannot authorize a shorter reply.

[Requester.sv](Requester.sv) checks three parts of the shared port:

- `window_check` compares both 16-byte windows with the authorized byte
  interval for every valid command. It checks address carry, byte enables,
  zeroing of unused lanes, and the order of the reassembled read data.
- `arbiter_step` checks the rotating grant and its priority on a stall,
  matching by function and tag, and quarantine on an unexpected response.
- `lane_step` checks when a fragment can retire the queue command, when a
  read needs a saved prefix, and when a posted store still needs an
  ordering read. A failed drain cannot retire or return to idle on its own.

The two clocked checks cover reset and an inductive step. They assume the
queue holds the command and the endpoint never confuses a reused tag with
an older transaction. The [card replay](../../gateware/frame/README.md#connect-the-shared-dma-requester)
checks the wiring, including cancellation while the port is stalled.

These are control proofs, not a proof of the descriptor walker, service
semantics or host memory ordering. The [split-ring replay](../../gateware/frame/README.md#own-a-guest-split-ring)
checks the wiring, including faults on the release store itself.

[FunctionState.sv](FunctionState.sv) checks the function controls in the
same run. `function_step` checks the status sequence, the feature and queue
gates, the read-to-clear ISR and reset while a queue is draining.
`interrupt_step` checks that the completion latch survives until the flags
read or cancellation and that suppression blocks the interrupt.
`segment_check` uses 33-bit sums to subtract framing before counting
block data. It checks the direction, the 4 KiB limit per data segment
and the maximum of 32 data segments in 64 spans. `beat_check` compares
one header assembly step with a byte-by-byte model for every valid fill
level and nonempty span. It also checks the transfer size and when the
queue can pass the bytes to the service.
`file_span_check` compares the file admission and reply predicates with
33-bit sums. It checks the span count, direction change, room for both
headers, per-direction limit and the zero-byte reply for forgets. The two
clocked checks cover reset and an inductive step. Both span checks cover
all binary inputs, including descriptor sizes that overflow 32-bit sums.

The proof treats setup validity, drain and retirement as inputs. The
[BAR replay](../../gateware/frame/README.md#connect-the-virtio-functions)
checks the wiring. Neither check exercises a PCIe link or a guest driver.

### PCIe clock crossings

`card.sh` checks the generated [PCIe bridge controls](../../gateware/frame/rtl/pcie.py)
against [PcieClock.sv](PcieClock.sv) at reset and for one inductive step:

- `call_step` checks exclusive ownership from request acceptance to
  result capture and holds the reply until its consumer is ready.
- `serve_step` checks one capture, offer, and return per command, allowing
  completion on the accepting edge for BARs or a later edge for DMA.
- `flr_step` checks the interrupt mask, admission block, wait for an
  earlier BAR, and one completion for a held reset. A pending synchronized
  interrupt or quarantine prevents completion.

Each check treats the remote toggle as an input. The [slot model](#mac-clock-crossings)
checks the two-stage handoff separately. The [card replay](../../gateware/frame/rtl/card_tb.sv)
stops each clock, holds a read-to-clear reply through a second interrupt,
and stalls one function's BAR across both resets. The checks don't prove
physical crossing delays, signal integrity, or progress on a stopped clock.

### Block service

`card.sh` also runs [BlockService.ys](BlockService.ys) on the generated
planner and controller. In [BlockService.sv](BlockService.sv),
`block_plan_check` compares the sector calculation against widened byte
arithmetic for every binary input. Its predicates follow `read_exact`,
`id_exact`, `flush_exact`, and `write_exact` for a writable attachment.
For a read-only grant every OUT selects a local I/O error, as required by
[ReadOnlyBlock.write_refused](ReadOnlyBlock.v). The [card test](../../gateware/frame/linux/contention.h)
posts an OUT after negotiating read-only and checks that no command reaches
the MAC or the DDR buffer.
`block_step` checks reset and an inductive step. The controller reserves
a nonrepeating command number, ignores mismatched results, and requires
exact byte counts and stable write or flush confirmation for success.

The model takes the parsed header, lengths, and storage result as inputs.
It doesn't prove the validity of the attachment, the contents of the read
stream, or the storage receipt. The [file-backed replay](../../gateware/frame/README.md#execute-a-block-request)
checks the wiring and compares reopened bytes with the guest writes.

### Block payload staging

`card.sh` runs [Payload.ys](Payload.ys) on the generated LiteX layout and
controls. For any region and legal word indices, `ddr_partition` in
[Payload.sv](Payload.sv) checks the three base offsets, strict separation
and containment in the reserved MiB. It checks address construction, not
which address the controller selects. Two reset and induction pairs check
the controls:

- `payload_step` tracks accepted commands and data events, the page
  cursor, and digest decisions. The port retains each write offer until
  acceptance and drains the current memory phase on cancellation. It
  cannot report a checked extent until the last page matches. Admission
  allows 4,096 words for a block payload and 4,224 for a file packet.
- `volume_step` checks routing. The storage write offer and guest read
  result both require a verified extent. A failed check releases the bank
  only with the error result or on cancellation.

These checks assume the queue and attachment obey the lengths, that the
operation stays fixed, and that data events and hash verdicts are truthful.
They don't prove data contents or progress. The [DDR replay](../../gateware/frame/README.md#stage-block-payloads-in-ddr)
compares the transferred bytes and injects faults at the native port.
The [shared controller test](../../gateware/frame/README.md#boot-linux-against-the-litex-card)
checks the upstream crossbar and controller in simulation, not by SAT.

### Filesystem staging

`card.sh` runs [File.ys](File.ys) on the generated LiteX controls.
[File.sv](File.sv) checks three properties:

- `file_step` checks reset and one inductive step. The service must check
  the request before transmission and the reply before publication. A
  forget acknowledgment needs no reply bank. A storage fence stops new
  transmission and selects a local error for a checked ordinary request.
  Cancellation still stops both transfers.
- `file_header_check` compares the length, lane, identifier and error
  predicates for all binary inputs. The checker uses the full wire fields,
  including length bits above the queue counters.
- `file_error_check` verifies the 16-byte `EIO` header for every remaining
  byte count, including headers split across writable descriptors.

These checks assume truthful transfer events and hash verdicts. The
[BAR replay](../../gateware/frame/rtl/card_tb.sv) exercises the connections,
including a damaged return, a wrong ID and a reset with unread DDR data.
The controls don't establish remote filesystem semantics. The replay
checks the storage effects through a file-backed attachment.

### Management bus

`card.sh` checks reset and one inductive step for `management_step` in
[Management.sv](Management.sv) against the generated [Wishbone slave](../../gateware/frame/rtl/management.py).
The model checks the response edge, every resource and grant word, order,
owner selection and the lock. Only an accepted block install can enable
writes. Retirement or cold reset returns the block mode to read-only.
A rejected transfer discards grant staging without changing mode or size.
The first block count must match the boot map. After retirement, only an
accepted block install with a newer generation can increase the count.
Both halves change together. The checker enforces the named volume's
4 KiB alignment and signed byte-offset range at lock and install.
Reads return only status and generation inputs. An error returns zero.

The check covers all seven address bits, including unused high addresses.
The guest mount tag output stays zero until lock, which requires all nine
words and a nonempty printable ASCII prefix without spaces, followed only
by zero padding. The tag is immutable until cold reset. The BAR replay
checks the register offsets and byte order through file owner replacement.

The model takes map validity and attachment decisions as inputs. The
[card replay](../../gateware/frame/rtl/card_tb.sv) checks the wiring with
invalid regions and DMA bounds, aborted and mixed grants, attempted key
reads through the bus and both BARs, and resource writes after lock. It
also checks a two-word capacity increase and rejects shrink and live
growth. The proof assumes the manager uses the actual pinned geometry.
It doesn't cover manager isolation or the external address decoder.

`Handoff.recovered_grant` covers an explicit replacement for a busy
record. Approval must name the exact fenced session and the offered
root's generation and digest. A new durable busy session follows;
recovery never reports the prior session clean. The theorem assumes
fencing and a pinned root; it does not prove a supervisor fenced a board
or a file-backed test survived drive power loss.

`CardPeer.Board.cold_release` and `Board.isolated_release` model the
[firmware driver's](../../gateware/frame/firmware/card.c) release decision.
A grant with uncertain acknowledgement, incomplete or incorrect generation
readback, or unsafe status cannot permit a link. Cold boot requires both
confirmations. Single-port replacement preserves the other link's permission.
`Board.paired_replacement_requires_both` also requires a completed shared
return and both durable successor records. `Board.lost_pair_reply_keeps_exclusion`
models the supervisor's duty to keep the guest out even if link enable took
effect. These lemmas don't establish that a platform callback implements the transaction
or gating contract. The Linux harness checks failures across the actual
Wishbone slave and the generated card.

### Storage attachment

`card.sh` checks `attachment_step` in [Attachment.sv](Attachment.sv)
against the generated [controller](../../gateware/frame/rtl/link.py).
Reset leaves it unbound. The inductive step checks that only a quiet,
drained, offline function can load or retire a grant. A load requires
an unbound function, valid configuration, a higher session and no
generation rollback. Retirement clears the active key register but
preserves the session number. Refusal leaves those registers unchanged.

The proof takes drain, quiet and the link's accepted generation as inputs.
The [card replay](../../gateware/frame/rtl/card_tb.sv) checks the wiring
with a pending DMA return, a delayed file sync, stalled DDR, stale replies
and quarantine. The manager must enforce freshness across cold reset and
retire the old peer. The checks don't prove peer exclusion or key erasure
throughout the device.

### Storage link

`card.sh` runs [Link.ys](Link.ys) on the generated LiteX controllers.
[Link.sv](Link.sv) checks reset and one inductive step for each:

- `link_step` tracks the sector credit, 16-byte transfers and retry.
  Success requires the last sector. An expired reply cannot advance the
  ordinal. An accepted refusal on a terminal block write, discard, or
  write-zeroes produces a failed completion without fencing. A reply with
  the refusal bit on any other sector or operation cannot advance the lane.
  A second expiry, loss during an operation, or cancellation of an active
  exchange fences the session until a new grant or cold reset.
  A stalled packet prevents a new admission. The limit is 256 sectors for
  block data and 264 for file packets.
- `capture_step` tracks the 64-bit words of a frame. Completion requires
  the expected length. If the lane is busy when a frame starts or stops
  listening during capture, it discards through `last`. The bridge checks
  the MAC status and lane masks before this controller sees the frame.

`volume_step` now starts read staging with the request. An early storage
result interrupts the stream instead of releasing partial data. Read
success requires the full stream, the result and verified DDR readback.

The checks treat authentication and packet completion as inputs. They
don't prove the hash datapath, peer persistence, session provisioning or
liveness. The [MAC replay](../../gateware/frame/README.md#connect-the-storage-mac)
compares tags with Rust BLAKE3, injects validly tagged but mismatched
replies and compares the member's operation history and reopened bytes.

### MAC clock crossings

`card.sh` checks [MacClock.sv](MacClock.sv) at reset and for one inductive
step. The first property is a protocol model. The other three check the
generated [LiteX bridge controls](../../gateware/frame/rtl/mac.py).

- `slot_step` models one slot with independent clock enables. Either first
  synchronizer stage may delay observing a change. At most one change can
  be in flight around the publish and return path. Neither side can act
  on a stale toggle that grants it ownership twice.
- `tx_seal_step` checks the single TX slot. Only word 20 or 84 can seal
  the frame. The final offer waits for a matching return toggle. The
  internal sender must hold valid, last and data until acceptance.
- `rx_seal_step` checks the alternating RX slots. A busy slot or short
  word rejects the entire frame. Only a good frame of the right size
  changes a publish bit or moves to the next slot.
- `drain_step` checks the read address, enable and slot handoff. After
  the first fetch, a stalled word prevents further reads. Only a final
  transfer changes the return bit. This assumes a one-cycle RAM that
  holds its output when disabled and supplies `last` with the data.

The checks don't prove the wiring between controllers, RAM contents,
clock progress or analog behavior. The [clock crossing replay](../../gateware/frame/rtl/mac_tb.sv)
checks the RAM and slot order. The [Linux test](../../gateware/frame/README.md#boot-linux-against-the-litex-card)
also checks reset during a stalled transfer with both links down.

### Filesystem link

`card.sh` runs [FileLink.ys](FileLink.ys) on the generated LiteX controls.
[FileLink.sv](FileLink.sv) checks reset and one inductive step for each:

- `frame_choice` checks the transmitter owner on contention, stalled
  offers and accepted frame boundaries. It assumes each owner retains
  its own offer. Progress requires the MAC to accept all words.
- `exchange_step` checks the operation number, upload, acknowledgment
  and fetch. A transfer failure, a response outside the grant or reset
  after admission fences the session. A forget must not start a fetch.

The [filesystem MAC replay](../../gateware/frame/README.md#connect-the-filesystem-mac)
checks the packet bytes, dispatch count, guest memory and recovered roots.
It is not a proof of the peer, timeout budget or physical link.
