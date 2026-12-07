# Witness histories and a conformance oracle design

These are hand-worked examples for the [observable filesystem](observable-filesystem.md), not test results. They discriminate between plausible but incompatible implementations. Evaluate each against a named profile and fault domain. A successful response, an unobserved reply, and an operation that never ran are three different inputs.

## Durable replacement with a live reader

Let directory `D` initially have two **already durable** names: `old → A` and `tmp → B`, with distinct immutable test payloads `A0` and `B0`. Reader R holds `old` open on A. Writer W now overwrites B with `B1`, checks that the full length was written, calls `fsync(B)`, renames `tmp` over `old`, then calls `fsync(D)`. Use no concurrent mutations for this example. The durable starting names eliminate an unrelated question about persistence of a freshly created temp name.

| Last observed event | Live observation | Recovery allowed by the candidate contract |
|---|---|---|
| Write to B returned; file sync not completed | W can read `B1` in its coherent attachment. R still reads `A0`. | Original names if rename was not invoked. For B's bytes permit the unsynced outcomes of the data-block profile. Do not equate loss of W alone with loss of the host cache. |
| File sync returned success; rename not invoked | `old` still opens A; `tmp` opens B. | The original stable names and B's `B1` bytes. A recovered B with `B0`, short size, or missing extent below its sync floor is forbidden within the fault envelope. |
| Rename invoked; reply missing | R remains on A. Any overlapping `open(old)` sees A or B. | Old pair, or `old → B` with `tmp` absent. No duplicated source under both names or missing destination: this atomic namespace recovery rule is a *TideFS proposal* stronger than accepting arbitrary partial persistence of multi-entry rename. |
| Rename returned; directory sync not completed | A new `open(old)` reads `B1`. R can still read `A0`; pathname `tmp` is gone. | Same two namespace states as previous row. File sync alone did not choose the namespace result. If the post-rename state is selected, B must contain `B1`. |
| Directory sync succeeded; no subsequent mutation | New opens of `old` select B. If R survived the fault domain, it still identifies A or reports loss of its session; never B through the old handle. | Only `old → B` with `B1` and no `tmp`. If the entire host rebooted, R's old FD no longer exists. No rollback to A disguised as successful mount; out-of-envelope damage is reported distinctly. |
| Recovery is interrupted before exposing a mount | No partially reconstructed namespace is accessible to ordinary clients. | Restart must preserve the same acknowledged floors. Repeated recovery cannot turn either pre-barrier option into a third namespace or resurrect A after the successful barrier. |

**Generalize carefully.** If `tmp` was newly created and its parent never synced, before the final barrier it may lack a durable name entirely. If two parents change, the rename is still a single candidate namespace transaction; write the portable application sequence with both directory syncs. If a later intentional write/rename supersedes a durable result, checking against a frozen earlier image is a false alarm.

## Other distinguishing histories

| History and controlled inputs | Allowed / forbidden observation | Defect or unjustified promise it catches |
|---|---|---|
| Two clients call exclusive create on an absent component, parent remains writable, space and permissions sufficient, no deletes | Exactly one successful creator; other observes existence. Distinguish ordinary errors under different preconditions. | Splitting absent check and insertion; falsely assuming kernel-only dentry caching arbitrates cross-client creates. |
| Open `x` twice, duplicate first FD, read two equal-length chunks through original and duplicate with no seeks | Two reads on the shared description consume consecutive ranges in one of the invocation-compatible orders. Separate open starts at its own offset. | Modeling every FD as its own file cursor or giving FUSE lookup references a cursor. |
| Two successful appends of distinct records, large enough to exceed one FUSE write request; no truncation | For the selected atomic append profile, bytes are record A then B or B then A, not interleaved chunks. A short successful count contributes only its prefix. | Treating each negotiated message as an independently atomic syscall. The old [append workload](../../../nix/vm/fuse-o-append-validation.nix) is a source of examples, not proof this holds across kernels. |
| File size 12, append-open description initially at offset 2; positional write of one byte to offset 4 | Distinguish Issue 8 positional result from Linux `pwrite` using inherited append flags. On the regular Linux path the target is EOF; shared open-description offset is not updated by this positional call. The `RWF_NOAPPEND` variant is a separate operation. | Evaluating a Linux carrier against an unqualified POSIX oracle. |
| A read after a write in one attachment; then a second, disconnected kernel tries to return a previously cached page | First observes the latest ordered overlapping bytes. Second cannot claim strong coherence without current read authority; a partition may prevent a response. | Treating a notification subscription, timeout or old capability as permission to serve indefinitely. |
| `fallocate` guaranteed space on file A, B now attempts to exhaust the pool, partial write on a different file reaches a quota | Enforce the advertised reservation; distinguish logical quota, global ENOSPC, return count and delayed I/O failure. No unexplained positive count for bytes that never became live. | Counting free space from stale labels; accepting a short operation into the model as complete. |
| Append succeeds in cache, storage fails while writing back, two separately opened descriptions later sync | Model writeback error reporting plus each caller's sync result; a successful FUSE callback cannot erase an earlier kernel-side error. A failed sync does not require the medium to contain *none* of the data. | Collapsing filesystem, kernel and media completion into one event. |
| Last name unlinked with open FD and mapping retained; application closes FD then touches mapping | Reclamation cannot invalidate a permitted access through the surviving mapping. After last pin, snapshots/replay may still prevent extent reuse. | Equating namespace link count, FUSE nlookup, process reference count and durable reachability. |
| Directory iteration runs while another thread creates or removes an entry | Compare only the allowed stream semantics for that mutation interval; never interpret an obsolete cookie as authority to enumerate another directory. | Fixed-list oracle that marks legal changes as failures or ignores wrong-directory data. |
| Daemon dies after mutation before reply; guest queue is reset/reused; old completion arrives | If that mutation took effect, never blindly perform it again under a new ID. An old generation cannot complete an unrelated guest request or write into recycled memory. | Assuming reconnect, `EINTR` or queue reset implies rollback. |
| Guest dirties file pages then guest alone resets; separate run resets host; third run loses one specified replica | Validate each run against its own trusted persistence set and returned barriers. A guest volatile cache cannot count as a host or replica persistent acknowledgment. | Inferring power-cut or quorum durability from restarting a userspace process. |

## The oracle is a relation, not the old implementation

**Inputs.** Record the fixture and named profile, initial stable/live state, actor identities, syscall invocations/returns, explicit synchronization, surviving observers, controlled interference, and typed fault injection points. Capture backend requests, native call sites, cache actions and guest completions in separate optional diagnostic streams; do not require one request per syscall. Model stable IDs separately from recycled Linux integers. Use tagged, distinct payloads and object identities so a wrong name and a wrong extent cannot appear equal by accident.

**Decision procedure to design.** Consider schedules consistent with observed order and operations still pending at the cut. For each, allow internal steps only where the service or selected kernel profile permits them. Apply visibility rules and sync floors; at a crash discard only the state in its failure domain. Project each surviving state to the observations actually taken. A complete observation outside the union of allowed projections is a violation. If at least one history explains it, it is *consistent with that profile*, not proof of the implementation. A missing required fault/sync witness, instrumentation loss or exceeded exploration bound is **inconclusive**, never a pass or counterexample. An explicitly unsupported negotiation is a separate expected outcome.

**Independence checks.** Describe the abstract state and return predicates without calling TideFS code, replaying its own log parser as the oracle, or treating a kernel callback as a false second witness. Include pairs a useful oracle must separate: swap `fsync(file)` with `fsync(dir)`; independently open instead of `dup`; erase a mapping pin before unlink; swap a medium fault with a guest reset. Avoid overfitting: permuting operations on independent objects, choosing another valid directory order or using a kernel cache hit must not by itself flip a conforming history to a violation. Record applicable Linux source rules for any trusted kernel behavior. A later executable oracle would need its own soundness boundary.

The legacy [rename/crash](../../../apps/tidefs-posix-filesystem-adapter-daemon/tests/orphan_tmpfile_rename_crash_recovery.rs) and [clean-remount sync](../../../apps/tidefs-posix-filesystem-adapter-daemon/tests/fsync_durability.rs) examples are deliberately distinguished. Neither alone can distinguish all the failure cuts above. No harness ran as part of this design.

## xfstests observation models

The [xfstests observation models](../../../proofs/xfstests/README.md) implement sequential
projections for copy-chain byte preservation, regular-file link counts under name
reuse, bounded symlink traversal, exact directory-name coverage after parallel creates,
create/unlink/stat histories and cleanup, access/modify/change timestamps across mount cycles,
zero-range contents and EOF, byte relocation across collapse, logical extent coverage,
DBM record identity across reopen, directory-stress worker
completion and quiescent cleanup, fsstress worker identity and dispatch counts,
and anonymous-file publication through a live descriptor. Their proof and runtime
boundaries are separate; neither is a crash oracle or a mounted support claim.
