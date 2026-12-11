# Growing-file recovery on the selected-ledger singleton

The [hosted owner trace](HOSTED-APPEND-OWNER-SYNC.md) measured a private
runtime from before `bad2b54e6`. That revision's post-selection filesystem
counter writes are not a remaining cost on the current native path.
TideFS now authenticates those counters in the selected filesystem
transaction and uses them on reopen. The separate Store `SpaceBook` and
reclaim authority are not thereby part of the filesystem usage ledger.

## Native Linux control

Build `692fcf016` without hosted features. Use the same 512 MiB
file-backed raw singleton and the same 16-by-64 KiB growing-file workload
as the older trace. Both native rows reopened read-only and compared all
file bytes twice. No body was routed to the provider.

| Timed owner stack phase | 1 client | 4 clients |
| --- | ---: | ---: |
| File data/extent dependency batch | 16 | 9 |
| Shared checkpoint prepare | 16 | 5 |
| Live selector publication | 32 | 10 |
| Final scoped Store `fsync` | 16 | 5 |
| **Total member sync calls** | **80** | **29** |

There were 16 and 5 selector publications, respectively. All 21 scoped
`fsync` calls ran after the selector's last sync; the trace saw no member
`pwrite` between that sync and the file `fsync` reply. Neither a
post-selection filesystem counters write nor a Store accounting, anchor,
or reclaim append was observed in those windows. The member `fsync` is
still part of the owner path: `PoolDatasetOwner::sync_inode` calls
`finish_scoped_sync` after commit, and fences the owner on an uncertain
final barrier. This is a syscall census, not proof that the final `fsync`
is redundant for all states. The older 224-call native single-client
trace used a different binary and guest conditions; it is not a timing
baseline. No current hosted or OpenZFS bracket ran here.

## Cut the real selector

On the same executable, a fresh mounted file grew from empty to 65,536
bytes. Two read-only reads checked the file and a disjoint 22-byte guard.
The fixture checked `st_blocks`, public filesystem properties, all three
selector slots, and a hash of the stopped member. Read-only import and
inspection left the image unchanged.

| Owner-process cut | Live copy A / B / witness receipt birth | Reopened file | Logical / accounted physical bytes | `fsync` acknowledged |
| --- | --- | ---: | --- | --- |
| Prepared witness, before first live copy | 48 / 48 / 80 | 0 bytes | 22 / 22 | No |
| First live copy written, before second | 48 / 80 / 80 | 65,536 bytes | 65,558 / 65,558 | No |
| Both live copies selected, before scoped Store `fsync` | 80 / 80 / 80 | 65,536 bytes | 65,558 / 65,558 | No |
| After successful `fsync` | 80 / 80 / 80 | 65,536 bytes | 65,558 / 65,558 | Yes |

Reserved, orphan and snapshot-pinned bytes were zero in every case. The
first two cuts stop the owner at the exact 80-byte writes to the live
selector slots. The third holds the stack-matched owner syscall before
entry, then kills the owner. These are process cuts, not power cuts: in
particular, the first live copy is visible to reopen, but its physical
persistence on sudden power loss was not established. The filesystem
properties measure the selected ledger, not the Store `SpaceBook` or
the retention of old reclaim entries.

## What to change next

The [scoped seal trial](NATIVE-SCOPED-FILE-SYNC.md) tested this narrow
reuse on the native path. It did not qualify for promotion.

Keep the selected filesystem ledger. Test whether the current exact
fresh-selector seal can cover the final scoped sync **only** when no
post-selection authority remains dirty and the same member frontier and
birth still hold. Start by tracing which guard rejects that seal on the
sampled path; do not infer eligibility just from the absence of `pwrite`.
Include a control with a real pending reclaim, Store group, or accounting
row, and require the full barrier on that control. Require exact raw
reclaim exclusion and Store accounting on reopen, and refusal after an
uncertain barrier. If the clean path qualifies, rerun the same-build
native/hosted comparison with OpenZFS. The old hosted prototype cannot be
used for that comparison until it runs on the current raw inventory and
selector format. No runtime was promoted.

| Item | Revision or SHA-256 |
| --- | --- |
| Native Linux runtime | `692fcf016427c68a7be0d8ed34dd749dc88cee7e` |
| `tidefsctl` | `23c9c62e5881e673f8e81dde1fe4bd60d6a8810b535137df13c2efc073fec234` |
| Workload / stack trace fixture | `98a66e826cac627f68093946546b5555eb838f68` (`native --routing --phase-trace … --sync-stacks`) |
| Private selector cut fixture | `3ac919a2227ebcd8073e079f3256de071905dfeb` |
| Retained log and trace manifest | `90dd1a111dcd470766ce16b111517f405aef48d673877aa4aad66e44c14d598e` |
