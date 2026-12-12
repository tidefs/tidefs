# Local frame join: specification and proof boundary

`FrameJoin.v` is the implementation-independent safety contract for the successful
`JoinPersist` observation in the [participant design](../../openspec/changes/design-verified-tidefs/fpga-participant.md).
It imports no Rust, Kôika, or test-vector definitions. Its `step` relation is the
specification; register updates and API returns are not definitions of correctness.

`stable_return_requires_both` proves, by induction over legal histories, that a
stable-local return has a valid check of the admitted frame and a receipt for
that command since its admission, with no reset between them and return. The
receipt requires a covering medium fence after the corresponding write request.
The command includes the full destination (pool, member, extent, placement and
allocation generations), independent reference, immutable bytes and operation
identity. Equal digests alone do not identify two operations. `both_orders` proves
that success is reachable with either check or receipt first; this is not a
liveness or fairness proof.

## Receipt delivery refinement

`ReceiptRefinement.v` checks the typed Kôika expression in
[`ReceiptMatch.v`](../../gateware/frame/ReceiptMatch.v), not a copy of the
comparator written in the model. `match_true_iff` covers every raw input word,
including the valid bit and manifest digest slice. Join mode must be set and
all 512 receipt bits must match. `latch_exact` covers clear, enable, duplicate
and hold. `receipt_tick_refines` relates an ordinary receipt substep to
`FrameJoin`: it either preserves the receipt bit or emits a legal `Receipt`
for the current command. No collision-resistance hypothesis is used.

The theorem assumes the current pins represent an admitted command and a
valid incoming record was published for *some* admitted, fenced write. It
**derives** that a matching record belongs to this command (including its
extent and generations) from wire equality and admission freshness. It does
not derive a physical fence from wire equality. The environment must justify
publication of the raw bytes, and the caller must establish the pin relation.

## Clean session handoff

`SessionEpoch.v` models the session ID retained by the RTL wrapper.
`old_epoch_cannot_rearm` rules out an arm at or below an earlier floor after
any sequence of non-reset edges, including additional arms and releases.
`exhausted_epoch_refuses` rules out wrap at the maximum 64-bit ID. The model
projects the other arm conditions to one Boolean. The public RTL port tests
check the implementation across the unsigned bit-63 boundary and exercise
the handoff with the real file receipt adapter. Destructive reset clears the
floor; the proof establishes neither freshness after reset nor DMA drain.

## File-backed producer

`FileProducer.v` models one synchronous call on an already prepared, exclusively
owned member. Its contract records the first failed call, which later calls did
not run, whether the writer remains fenced, and the next free offset. The
`implements_spec` theorem checks the write program against this contract for
arbitrary I/O replies, not just for executions in which all calls succeed.
`confirmation_iff` requires successful write and sync, successful readback of
**exactly the submitted bytes**, and verification against the independent
reference. Once I/O begins, an error fences the writer without advancing it.
It does not prove that the bytes were lost. `LocalReceipt` is a candidate for
this member only; it is not a pool commit.

The Rust member writer compiles the statement sequence emitted by
`EmitFileProducer.v`. It retains the original image until it has checked the
separate readback buffer. `PreparedFrame::submit` records the full binding in
the file adapter's 16-entry session table. A completed file write returns a
`LocalReceipt`, not transport bytes. `ReceiptSession::post_receipt` queues
the 64 bytes only for an acknowledged entry whose pool, member, offset,
generations, frame reference and operation identifiers match. An early
receipt remains with the caller; a duplicate admission does not authorize a
second handoff. A full table refuses another preparation.

An abort request prevents further handoff but does not revoke bytes already
handed to the transport or make the entry reusable. An admitted command
releases its staging entry only on `observe_take`. A malformed queued
descriptor instead receives `Invalid` before admission or frame fetch. The terminal offer must name the live session, operation and
ticket; take must be high with reset low; and the next offer must be idle. Stable-local also requires
prior presentation of the queued receipt and the expected digest. Reset makes the slot idle
but is not a take. Before releasing the staging page, the file adapter publishes
the result to its reserved completion entry. Only a host poll consumes that
record. A late event for the old operation cannot affect its replacement. These host checks do not prove board admission.

On the internal single-slot port,
`observe_start` checks start-ready before the tick, start with reset low on
the sampled input, and beat-ready on the next offer. The file transport first
checks the complete 128-byte command against the live staging registration
and the original owner of the command queue head.
The session then compares all 945
command bits with the live binding. Beat-ready alone is not enough: a busy
verifier can already be waiting for another word. The driver must deliver
consecutive observations from the same slot and session, route the FIFO head
to that slot, and report reset even on ticks with no start or take. The file
transport checks the sampled valid bit and record pins before consuming a live
receipt; that check does not prove that the circuit latched it. A sampled reset or explicit `quarantine` permanently stops preparation,
receipt handoff and retirement in that file session. `outstanding` lists the
live and retired-but-unpolled bindings for reconciliation; it does not report durable outcomes.
Dropping the session closes the writer instead of returning it. Reopening
media is not a substitute for draining and isolating a real DMA device.

For a matching binding, the renderer emits the byte order from `ReceiptABI.v`.
`FileDelivery.wire_exact` proves that those 64 bytes fill the gateware fields
without truncation, padding or byte reversal.
`produced_word_is_published` establishes the `published` premise of the matcher
for a confirmed write, with these boundaries:

- The session authority must give the command a fresh name, retain its full
  binding, and admit it before delivery. Transport must carry the actual record.
- `sync_all` returning success must cover the submitted write to the stated
  extent and generation. Neither a cached readback nor matching bytes prove
  that a device honored its fence. The proof does not qualify a backing store.
- The small statement/byte renderer, Rust language and library primitives,
  compiler, and the wrappers that bind them to a locked descriptor, reference
  and bounded extent are trusted here. The proof does not verify general Rust,
  the canonical verifier, the host kernel or the physical device.

Run `proofs/frame-join/check-producer.py` to compile and kernel-check the
producer model, audit its theorems and compare its output byte-for-byte with
both Rust includes. No Kôika installation is needed for this check.

## Command identity across a scheduled tick

`SlotCycle.compiled_command_word` describes the next value of the 945-bit
command register in `VerifyCircuit.verify_circuits`, for every register state
and port response function. Only a firing rule with an idle slot, start set and
reset clear loads bits 267 through 1211 of the sampled input. Otherwise the
entire old word remains. The captured word includes the manifest, tag, mode,
ticket and binding, even for a rejected start whose error must echo its tag.
A retained word after reset or retirement does not imply a live command.

`SlotIdentity.capture_exact` checks the capture action. `RegisterFrame.v`
proves why a lowered action with no writes to the command register cannot
change its most recent write. This covers the actual sample and advance
actions, including the hash update. `SlotCycle.v` accounts for a failed rule
throwing away its provisional writes before relating the result to the
compiled register circuit. It does not assume every start fires.

## Where a newly set receipt latch comes from

`ReceiptCycle.compiled_receipt` checks the next `ReceiptSeen` register in the
compiled slot. A failed atomic rule leaves it unchanged. A firing rule clears
it on release or command capture; otherwise it retains its old value or accepts a matching
receipt while the slot is listening. `WriteProjection.v` computes just this
register’s writes from the lowered action and proves the projection agrees
with the execution log. Hash updates still run in the actual rule and can
prevent it from committing.

`ReceiptOrigin.compiled_receipt_origin` starts from a **clear-to-set change**
in that register. It proves that the external reply asserted receipt-valid,
the slot was pending in Join mode (not reset or retiring), and all 512 record
bits matched the captured session, operation, ticket, binding and digest.
A wrong tag on the abort input does not by itself block a matching receipt;
an abort accepted for the current command does.

`file_receipt_edge` connects that change to the file adapter’s successful
write, sync and verified readback. Given intact transport, fence coverage,
and a captured command representing the pending admission, the resulting
abstract history contains a legal `Receipt` for **that admission**. The
producer is not assumed to be the consumer: uniqueness of admitted names
and equality of the delivered record establish identity.

## Receipt lifetime across compiled ticks

`ReceiptLifetime.stable_receipt_history` starts with a clear receipt latch and
allows an arbitrary finite sequence of port responses. If the last state
**offers stable-local**, the history contains a tick when a valid receipt
matched the command and set the latch. From that tick through the offer there
was no command capture, reset, or accepted result. The 945-bit command word
at the receipt tick equals the one producing the offer; the incoming record
matches its session, operation, ticket, binding and digest.

`capture_is_write` identifies capture by an actual committed register write,
not by a change in the command bits. `compiled_capture_clears` proves that
even recapturing an identical command clears the latch in that tick. A receipt
on the start tick cannot qualify the new command. This rules out inheriting
a latched receipt; it does not authenticate a subsequently replayed packet or
make reuse of a session/operation identity safe.

## Completion identity and backpressure

`SlotPort.port_identity` uses the 455-bit word offered to `VerifyIO`. Whenever
bit 387 (valid) is set, bits 259–386 echo the captured tag. Bits 391–454 echo
the captured ticket for Join and are zero for Verify. Both fields are zero
when valid is clear. The theorem covers arbitrary register contents, not just
well-formed commands. `ReadPort.read_only_exec` connects evaluation of that
word to the lowered Kôika register reads; `SlotHold.callback_exact` checks the
single call and its reply against the actual sample action.

If the caller neither takes nor resets a valid result, `SlotHold.compiled_stall`
shows that **every** compiled register keeps its value. Thus the same digest,
status, tag and ticket are offered again, including on the tick a caller first
asserts take.

`SlotRetire.compiled_retirement` checks what the caller sees **after** a
valid take or a destructive reset. The next word is the idle offer:
start-ready is set, result-valid is clear, and digest, tag, stable and ticket
are zero. The internal receipt latch is clear too. `SlotRelease.v` accounts
for the read and write log, so retirement does not assume the scheduled rule
fires. A coincident start is ignored; the caller must present it on an idle
tick. Reset discards a result rather than transferring it.

These are one-tick safety properties. They do not prove that every admitted
command reaches a terminal result, that tags are fresh across admissions,
or that every stable-local return has the requisite check and fence.

## What a stable-local offer means

`SlotVerdict.port_stable_iff` characterizes bit 390 of the actual `VerifyIO`
word for every register state. It is set **if and only if** all of these hold:

- The hash engine is in its done phase, the count is 128 beats (4096 bytes),
  and the verifier has no size, header, padding, refusal, or abort error.
- The captured manifest specifies kind 1 or 2 and a payload length at most
  4032. Its expected digest equals the hash engine’s 256-bit result register.
- The captured command requests Join and the slot’s receipt latch is set.

`stable_payload` proves that this same word has valid set, status code zero,
and the captured digest, session/operation tag and ticket. `SlotStable.v`
checks the lowered status action, including its embedded comparator and its
wiring to the external port; it does not treat the verdict as an input.

## Which beats the compiled verifier counted

`BeatHistory.stable_after_capture` proves that a stable-local offer after a
committed command capture requires exactly 128 accepted words for the latest
capture. `frame_words` records the actual 256-bit input words, newest first.
Each counted word came from a firing tick with ready and valid asserted on
the external port, a byte count of 32, and `last` asserted if and only if its
zero-based position was 127. A caller presenting data during a stall is not
evidence of a transfer.

`BeatCount.compiled_count` checks the eight-bit register update. A capture
clears it, even when the new command is identical. A qualified beat adds one;
otherwise it holds. A reset or result release need not erase the old count:
the next capture erases it before it can count toward a new frame. Positions
128 and above cannot increment, so `frame_count_history` is an equality with
the sequence length, not an equality modulo 256.

## Header and padding of the accepted frame

`FlagHistory.stable_frame_layout` uses the same accepted words as the counter.
After a committed capture, a stable-local offer requires a 4096-byte frame
whose first 64 bytes encode the fixed magic and format version, followed by
the captured kind, payload length, object, version, ordinal and dataset. Every
byte from offset `64 + payload_length` through the end of the frame is zero.
For a zero-length payload this includes byte 64; at the maximum length of
4032 there is no padding. Payload bytes themselves are unconstrained here.

`FlagCycle.compiled_header` and `compiled_padding` trace the writes in the
compiled slot to the actual `FrameCheck` gates. A committed capture clears
both flags. Quiet ticks hold them; each counted word updates them using the
previous flags. A later clean word cannot hide an earlier error. The history
proof indexes words by the number of earlier transfers, so stalls do not
shift either the header comparison or the padding boundary.

## From two accepted words to one compression block

`HashPair.compiled_block_pair` starts with the compiled slot ready for a low
word. If two successive ticks accept words, compression starts with bytes
0–31 from the first transfer and bytes 32–63 from the second. The theorem
uses the same `Data` events as the frame counter, not a second copy of the
input stream. `quiet_low` shows that a quiet tick cannot overwrite the saved
half. `compiled_block_after_wait` allows any number of quiet ticks, provided
the engine is in the high-word phase at the second transfer. It does not
assume that reset or abort leaves the engine ready for that transfer.

The proof follows the verifier's packed hash bus to the scheduled writes
of `LowBeat`, `Message`, and `Phase`. It stops before the first compression
round. It does not yet link all 64 block loads into a four-chunk tree.

## State at the first compression round

`LeafStart.compiled_leaf_start` describes the tick that accepts the high word
of a leaf block. The compiled slot starts round 0 in leaf mode, with the
saved low word and the accepted high word as its message. `LeafSeed.leaf_seed`
specifies all 16 initial 32-bit lanes, from low to high:

| Lanes | Value |
| --- | --- |
| 0–7 | Full BLAKE3 IV for block 0; otherwise the prior chaining value |
| 8–11 | First four IV words |
| 12–13 | Chunk index, zero-extended to 64 bits |
| 14 | Block length: 64 bytes |
| 15 | `CHUNK_START` (1) for block 0, `CHUNK_END` (2) for block 15, zero otherwise |

The theorem takes the chunk and block indices from the actual registers. It
does not show that they track the accepted frame offset or that the chaining
value came from the required preceding rounds.

## Message words for each compression round

`RoundHistory.leaf_final_round_words` starts at the high-word transfer that
loads a leaf block. Six committed round steps later, the engine is still in
compression, with round index 6 (the seventh and final round). For each of
its 16 message lanes, the theorem identifies the source 32-bit word in the
original block: apply the BLAKE3 message permutation six times. The prefix
theorem gives the same result after zero through six committed steps.

The proof counts scheduled verifier updates, not elapsed clocks. A tick on
which the verifier rule does not fire preserves the message and round index.
On firing ticks the sampled control must neither release/reset the slot nor
request an addressed abort. No frame word is accepted during this span.
This establishes the word order, not the value of the next compression state.

## Arithmetic of one compression round

`MixLayer.round_executes` checks the lowered `FrameHash.one_round` expression
for every 512-bit state and message. The reference round uses explicit state
and message indices for the four column calls to G and the four diagonal
calls. The diagonal calls use the column results. Each G uses addition modulo
2³², XOR, and right rotations by 16, 12, 8 and 7 bits. `QuarterProof.g_refines`
checks the same G expression on six arbitrary 32-bit operands.

`MixCycle.compiled_mix_step` checks the scheduled write for rounds 0–5:
when the verifier fires in the compression phase without reset or an
addressed abort, the next `MixState` is `mix_round` of the **old** `MixState`
and `Message`. It does not use the permuted message being stored on the same
tick. `MixStore` checks both the source of the write and the guard values
that select it; neither alone would establish the register update.

`leaf_final_round_state` starts when the high word of a leaf block is
accepted. After six committed, uninterrupted round steps, `MixState` equals
six applications of the word-level round, starting from the leaf seed and
using the accepted block’s message schedule. Nonfiring ticks do not count.
This identifies the input to round 6.

## Completing an ordinary leaf block

`FoldHistory.ordinary_leaf_block` follows a block from its accepted high
word through all seven committed rounds. For block numbers 0–14, the next
chaining value is the XOR of the low and high 256-bit halves of the final
round result. The seed uses the block and chunk numbers and the chaining
register at high-word acceptance. The compression message is the saved low
word followed by the accepted high word.

The proof checks that the block number and leaf mode survive the first six
rounds. It then checks the final write to `CV`, the increment to `BlockNo`
and the return to the low-word input phase on the same tick. The compression
ticks do not accept another frame word. They need not be consecutive, but a
firing tick must not reset or abort this slot. Block 15 ends the chunk and
is excluded from this theorem; its two paths are checked separately below.

## Completing the last block of a chunk

`ChunkHistory.chunk_ending_leaf_block` starts at high-word acceptance for
block 15. After six committed rounds and an uninterrupted final-round tick,
the verifier resets the block number to zero. The chunk index at acceptance
determines where the seven-round result goes:

- **Chunk 0 or 2:** save the result in `EarlierLeaf`, increment the chunk
  index and return to the low-word input phase.
- **Chunk 1 or 3:** keep the chunk index and start a non-root parent at
  round 0. Its 64-byte message is the previously saved child followed by the
  new result. Its seed uses the IV, counter zero, length 64 and flag 4
  (`PARENT`). No additional frame word is accepted during compression.

The proof checks that the saved child and chunk index survive the high-word
load and any intervening nonfiring ticks. It does not assume that the saved
child came from the preceding chunk: proving that relationship requires a
history spanning both chunks, as in `accepted_pair` below.

## From 64 accepted words to a parent message

`ChunkStream.accepted_pair` starts at block 0 of an even-numbered chunk in
the low-word input phase. Each of the two chunks contains 16 blocks. For
each block the trace supplies two accepted words, six committed compression
rounds and an uninterrupted final round. The sender may pause before either
word, including the first word of the frame. The six-round interval may contain
nonfiring ticks. The trace supplies no intermediate chaining values, child
hashes or block indices.

The theorem checks two results on the same compiled execution:

- The accepted-word history consists of the 64 supplied 32-byte words, in
  order (`frame_words` stores them newest first). No extra word was accepted
  during compression.
- The parent starts at round 0 with flag 4 and a message containing the
  first chunk's hash followed by the second's. Each hash folds its 16 blocks
  in order, starts from the IV regardless of stale `CV`, and uses the actual
  chunk number. The parent reads its left child from the register written
  when the first chunk ended; the trace does not supply that child.

This covers either 2048-byte pair on the stated timing. It does not derive
that timing from an arbitrary host trace or show that the saved first parent
survives the second pair.

## From the final parent to the stored digest

`ParentHistory.parent_block` follows a non-root parent from round 0 through
all seven committed rounds. After the first pair of chunks, the verifier saves
the folded result in `LeftTree`, sets the chunk index to 2 and requests the
next low word. After the second pair, the verifier starts the root instead.
The saved `LeftTree` goes in the first 32 message bytes and the new result
in the last 32. The root seed uses counter zero, length 64 and flags 12
(`PARENT | ROOT`), distinct from the ordinary parent's flags 4 (`PARENT`).

`ParentHistory.final_parent_to_digest` composes that last parent with all
seven root rounds in the compiled verifier. Neither compression accepts
another frame word. Nonfiring ticks may intervene; a firing tick must not
reset or abort the slot. The result is a 256-bit value in `CV`, with phase 4
(holding the digest). This does not assert that a consumer has accepted it.
The theorem starts from the saved subtree and the current parent message;
it does not establish that they summarize the first and last 2048 accepted
bytes, respectively.

## From command capture to the digest of the accepted frame

`CapturedDigest.captured_frame_digest` starts with a valid command capture.
It proves that the compiled verifier reaches phase 4 holding the fixed-frame
BLAKE3 digest of the 128 words it actually accepted. The conclusion reads
both the input history and the digest from the same execution. It does not
assume initial counters, intermediate hashes or the contents of `LeftTree`.

`TreePreserve.chunk_tree_held` checks that all leaf-block writes leave the
first parent intact while the verifier processes chunks 2 and 3.
`FrameDigest.full_frame` then traces that saved value and the newly computed
second parent through the root. `FrameWordsDigest.digest_words` takes only
32-byte words in arrival order, rejects lengths other than 128, and computes
the two-level tree from four 1024-byte chunks. It does not inspect timing,
commands or registers.

The theorem covers completed traces with the timing specified by
`complete_block` and `completes`. `InputPause.input_pause_span` permits any
finite number of ticks before either 32-byte word of every block. During
such a pause the slot has no valid result, and the sender holds data-valid,
reset and abort low. The data, length, LAST, command and receipt pins need
not stay constant. The proof follows the saved low word, phase, chaining
value, indices and saved children; it does not freeze the receipt latch.
None of the pause ticks adds a word to the accepted history.

Each compression still commits seven rounds. Its six-round prefix may include
nonfiring ticks. The theorem does not prove that the sender eventually
presents another word or that a result must be offered.

## What the consumer takes

`FrameTransfer.captured_frame_transfer` follows the same execution out to the
`VerifyIO` port. A matching receipt may arrive before, during or after the last
root round. If the hash finishes first, the caller can still assert `take` but
there is no result to take. `HeldDigest.pending_digest` proves that during any
finite wait without a committed reset, retirement or addressed abort, the
compiled slot keeps its digest and command and accepts no further frame words.
The receipt latch is *not* required to stay unchanged during this wait.

`SlotProgress.slot_fires_iff` rules out a silent scheduler stall. The only
reason this slot's atomic rule can fail is that a valid result is on the port
and neither take nor reset is asserted. `WorkProgress.v` checks the lowered
advance action for conflicting register writes on each path. It reserves the
command register for capture and checks both sides of each branch.

`ReceiptOffer.late_receipt_offer` starts with a completed hash and result-valid
low. Without reset or an addressed abort, **both result-valid and stable-local
on the next offer equal the receipt match on this tick**. The match requires
receipt-valid and all 512 record bits. Premature take, start, data and an abort
addressed to another command cannot delay a matching receipt. A missing or
foreign receipt leaves both pins low. The proof derives the successful local
verdict and the empty receipt latch from the starting pins; it does not assume
that the rule fired or that a successful result was later observed.

`CommandStream.captured_pins` identifies the entire 945-bit command with the
reply sampled at the committed start. The verifier then accepts all 128 words
and completes the hash without a second command capture. This matters even
if the command pins present the same bits twice: recapturing them would start
a new receipt lifetime, not just rewrite a register with its old value.

Once the slot offers stable-local, the consumer may delay take for any finite
number of ticks with reset clear. The theorem relates three observations:

- **Start:** The accepted words have the header and zero padding prescribed by
  the submitted manifest. Their computed digest equals its expected digest.
- **Receipt:** A specific later input tick latches a 512-bit record matching
  the original tag, ticket, binding handle and expected digest. There is no
  reset, retirement or capture between that latch edge and the stable offer.
- **Take:** The consumer sees a valid, stable result with status zero, that
  digest, and the tag and ticket from the start pins. On the next tick the
  slot is idle and the receipt latch is clear. Reset with take asserted is
  not a transfer.

This does not establish that a receipt must arrive, that a stable result
must eventually be offered, or that a physical device honored a fence.

**Open refinement obligations.** Relate the actual slot registers, accepted beats,
command/binding map and outstanding storage effects to the abstract slot and
trace. For each admitted concrete execution, each tick or software step must
stutter or emit legal abstract events, including reset/abort and result transfer.
The execution history must still establish tag freshness at admission and
show that an arbitrary successful offer has a history satisfying the frame
and compression schedule, rather than taking that schedule as a premise.
Justify the mapping of successful file/device fences separately for
each admitted backing profile. An unknown fence return need not mean the bytes
are absent. The present projection allows conservative rejection and does not
specify every error, the physical crash state of the disk, quorum publication
or `fsync`. It is one component of the portable semantics, not the whole system.

Recheck with Coq 8.20.1 (no Kôika installation needed):

```sh
set -eu
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cp proofs/frame-join/FrameJoin.v "$scratch/"
(cd "$scratch" && coqc -q FrameJoin.v && coqchk -silent FrameJoin)
```

To check the implementation substep as well, use the compiled Kôika modules
and revision named in `gateware/frame/README.md`:

```sh
proofs/frame-join/check.sh "$KOIKA_COQ_DIR"
```

### Staging read credits

`ReadCredits.credit_history` compares the two register entries with an
independent list of reads owed a response. After any finite sequence of
edges the lists agree up to order, including multiplicity. A reply removes
at most one pre-edge token; issuing a read on that edge adds a new one.
`drained_iff_no_debt` characterizes the empty indication, `request_iff_room`
checks capacity before issue, and `reset_clears_validity` explains why reset
is not evidence that a read returned. None requires eventual responses.

Run `gateware/frame/rtl/check-ports.sh` (Rocq, Python 3; no Kôika
build required) to check the register models and their assumptions.
Token equality is modeled over binary naturals; the port compares all 192
bits of tag and address. The proof does not verify LiteX, pin wiring,
response source, four-state simulation or synthesis. The separate
`gateware/frame/rtl/check-join.sh` exercises the wired module.

### Host-owned ring cursors

`RingCursor.cursor_history` covers any finite sequence of decoded word writes,
idle edges, closes and clears, for either cursor role. It compares all write
acknowledgements, the committed position, and the optional staged low word
with an independent protocol specification. A producer can publish at most
64 entries ahead of the device; a consumer cannot return credit beyond the
device producer. Neither can commit a smaller position. The upper bound in
the spec uses unbounded addition. The implementation uses guarded subtraction
so a window near the last 64-bit position does not wrap.

`gateware/frame/rtl/check-ports.sh` checks the transition theorems.
`gateware/frame/rtl/check-join.sh` exercises the wired register. The proof
assumes binary inputs, the correct decoded address, and unsigned 32-bit words
and 64-bit positions. It does not verify LiteX, surrounding session and
readback logic, synthesis, or physical MMIO delivery.

### Position readback

`PositionRead.read_exact` characterizes an acknowledged 32-bit read: the caller
is the nonzero installed owner, the slot is open or draining, no lifecycle
request or write races the read, and the address selects the specified half of
one of the five positions. `refusal_zero` requires both a clear acknowledgement
and zero data on refusal. `host_word` and `no_alias` relate the host offsets to
the decoded register words in both directions.

`PositionSample.ordered_sample` covers three successive reads of one bank. If
the position is nondecreasing, matching outer high words mean that combining
the first high with the middle low gives exactly the middle position. A carry
requires a fresh triple. `reject_regression` rules out a decrease within a
triple or below the high retained from a previous attempt. `bounded_observation`
shows that any returned position comes from a middle read within the attempt
budget; it does not promise that a rapidly moving counter can be sampled.

`gateware/frame/rtl/check-position-read.sh` checks both proofs and compares
the generated Rust offsets and three-attempt sampler with the checked-in
implementations. The dispatcher replay checks all 4,096 addresses with distinct
data in the ten halves. These checks assume ordered reads from one incarnation
and no counter wrap. They do not establish physical MMIO delivery or detect
a reset or corrupted sample that happens to give indistinguishable words.

### Abort register writes

`AbortWords.abort_history` relates the register bank to an independent bus
contract for every finite sequence of qualified writes. A low word starts a
pair; a high word completes it only if the operation is nonzero. A full trigger
of value `1` consumes the prepared pair. A bad addressed write discards it;
an unrelated write leaves it alone. `clear_erases_prefix` shows that behavior
after a clear is independent of every previously staged word, including a
complete pair. This invalidates the register contents; it does not scrub them.

`gateware/frame/rtl/check-ports.sh` checks the register model. The proof assumes binary pins, 32-bit data,
and the correct address, write-enable and clear signals. It does not prove
the LiteX implementation or delivery over a physical bus. The surrounding
dispatcher, not the bank, decides whether the triggered ID owns a pending Join;
`gateware/frame/rtl/check-join.sh` exercises that path in simulation.

### Untagged DDR returns

[DramDrain.sv](DramDrain.sv) checks the elaborated LiteX `DramControl` under
arbitrary stalls. The reset case establishes the invariant. The induction
step shows that the number of serviced words never exceeds the number of
accepted commands, that all accepted commands fit the bank and that neither
a stalled command nor an unpaid return can cross a direction or ownership
change. A client flush suppresses delivery and blocks reuse until drain.
Sending a frame requires 128 read returns, 128 words offered to and accepted
by the verifier and its successful verdict.

This proves control safety, not progress, tag or RAM wiring, digest
correctness or controller behavior. The [native port](../../gateware/frame/README.md#verify-a-frame-through-litedram)
must deliver one ordered data event per accepted command. A cold reset must
also eliminate every outstanding physical transfer. The proof doesn't
assume that a client flush resets the controller.

From the repository root with the gateware environment active, run:

```sh
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
python3 -B gateware/frame/rtl/build.py dram_control "$work/control.v"
yosys -p "read_verilog -sv $work/control.v proofs/frame-join/DramDrain.sv; script proofs/frame-join/DramDrain.ys"
```
