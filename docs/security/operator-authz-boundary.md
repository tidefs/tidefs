# Operator Authentication and Authorization Boundary

Current authority: `docs/OPERATOR_UAPI_AUTHORITY.md`, the checked
`tidefsctl` command classification/admission tables, and source-owned
`tidefs-auth` local-only admission helpers.

This boundary records the current local-only operator admission surface. It is
not a remote operator-authorization, production cluster, release-readiness, or
successor/comparator claim. Remote privileged-action authorization remains owned
by the live operator-authz follow-up work until transport/session/live-owner
evidence is product-grade and explicitly wired into privileged handlers.

## Posture

TideFS currently operates as a **local-only** storage system for privileged
operator actions. Every mutation of pool state, device topology, encryption
secrets, and dataset catalog requires direct local access to storage devices,
pool lock directories, and encryption secret handles. These operations refuse
to execute in a remote, proxied, or cluster-routed context.

`tidefs-auth` includes source-owned authorization and audit primitives for a
future remote privileged-action path, but current privileged CLI/API handlers do
not treat those primitives as remote admission by themselves. Until the
transport/session/live-owner path is product-grade and explicit remote context
is passed into handlers, `LocalOnlyGuard` keeps privileged mutation and data
movement local-only.

## Privileged Action Classification

The `tidefsctl` admission helper is the public CLI/UAPI boundary for command
authorization. The table is checked byte-for-byte against
`apps/tidefsctl/src/commands/classification.rs` and
`apps/tidefsctl/src/commands/authz.rs`.

`docs/OPERATOR_UAPI_AUTHORITY.md` records the operator UAPI authority decision
that relates this admission table to live-owner routing, diagnostics,
prototype cluster commands, and preview kernel/FUSE/ublk surfaces. That
decision does not freeze production Linux ioctl/statx/ublk ABI, kernel-module
ABI, kernelspace readiness, or final distributed operator UAPI; this document
keeps the current privileged-action boundary local-only until remote authz is
product-grade.

| Command | Class | Routing | Admission | Help | Summary |
|---|---|---|---|---|---|
| `pool cache-ram-slots` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | initialize Linux host RAM cache slots or change the count after reservations drain |
| `pool create` | `public-operator` | `offline-discovery-or-import-input` | `local-only` | `visible` | create a pool and mount its root, or leave it exported with --no-mount |
| `pool scan` | `public-operator` | `offline-discovery-or-import-input` | `unguarded` | `visible` | scan explicit devices for pool labels |
| `pool list` | `public-operator` | `live-owner` | `unguarded` | `visible` | list discovered live userspace pools |
| `pool status` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | query one or all live owners, or scan explicit offline devices |
| `pool import` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | start a userspace owner and mount the root, or query the existing owner |
| `pool export` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | export through the live owner, or operate on exported explicit devices |
| `pool destroy` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | destroy through the live owner, or operate on exported explicit devices |
| `pool get` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | read pool properties through owner authority or explicit offline devices |
| `pool set` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | set pool properties through owner authority or explicit offline devices |
| `pool list-props` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | list pool property definitions and effective values |
| `pool scrub` | `public-operator` | `live-owner` | `unguarded` | `visible` | scan current mounted Pool-backed filesystem content through the live owner |
| `pool repair` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | repair a replica through its owner or verified root copies on an offline canonical member |
| `snapshot create` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | create snapshots through the live owner or explicit offline devices |
| `snapshot list` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | list local snapshot catalog entries with kind, origin, hold, and generation metadata |
| `snapshot clone create` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | create writable local volume clones from canonical volume snapshots; filesystem snapshot aliases are explicitly unsupported |
| `snapshot clone delete` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | delete unpromoted writable volume clones through the live owner or explicit offline devices |
| `snapshot clone promote` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | promote writable volume clones into independent volumes through canonical Pool authority |
| `snapshot bookmark create` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | create local snapshot bookmarks through the live owner or explicit offline devices |
| `snapshot bookmark delete` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | delete local snapshot bookmarks through the live owner or explicit offline devices |
| `snapshot hold` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | place local deletion-prevention holds on snapshots or clones |
| `snapshot release` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | release local deletion-prevention holds on snapshots or clones |
| `snapshot holds` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | inspect local snapshot and clone hold counts |
| `snapshot prune` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | prune regular local snapshots by retention policy while excluding clones and bookmarks |
| `snapshot prune-scheduled policy` | `public-operator` | `live-owner` | `unguarded` | `visible` | inspect live scheduled snapshot prune policy admission state |
| `snapshot prune-scheduled plan` | `public-operator` | `live-owner` | `unguarded` | `visible` | inspect live scheduled snapshot prune dry-run plans |
| `snapshot prune-scheduled enable` | `public-operator` | `live-owner` | `local-only` | `visible` | admit destructive scheduled snapshot prune execution through live authority |
| `snapshot prune-scheduled disable` | `public-operator` | `live-owner` | `local-only` | `visible` | disable destructive scheduled snapshot prune execution through live authority |
| `snapshot prune-scheduled status` | `public-operator` | `live-owner` | `unguarded` | `visible` | inspect live scheduled snapshot prune job status |
| `snapshot prune-scheduled refusals` | `public-operator` | `live-owner` | `unguarded` | `visible` | inspect live scheduled snapshot prune refusal reasons |
| `snapshot prune-scheduled results` | `public-operator` | `live-owner` | `unguarded` | `visible` | inspect live scheduled snapshot prune result summaries |
| `snapshot destroy` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | destroy snapshots through the live owner or explicit offline devices |
| `snapshot export` | `public-operator` | `offline-discovery-or-import-input` | `local-only` | `visible` | mount a retained snapshot read-only from exported Pool members |
| `snapshot extract` | `public-operator` | `live-owner` | `local-only` | `visible` | extract one regular file from a snapshot through the live owner |
| `snapshot get` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | query read-only properties of an exact committed snapshot through the live owner or explicit exported members |
| `snapshot scrub` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | verify a retained filesystem or volume snapshot without repair through the live owner or explicit exported members |
| `snapshot rollback` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | roll back through the live owner or explicit offline devices |
| `snapshot send` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | export snapshot streams through owner authority or explicit offline devices |
| `snapshot receive` | `removed-or-unsupported` | `removed` | `unguarded` | `hidden` | snapshot stream receive is unavailable; use snapshot rollback for a retained local snapshot |
| `device remove` | `public-operator` | `live-owner` | `local-only` | `visible` | require live-owner authority but refuse dispatch until evacuation receipts and topology/label updates are durable |
| `device replace` | `public-operator` | `live-owner` | `local-only` | `visible` | rebuild a present readable replicated member through the live owner before same-cardinality topology commit |
| `device rebuild` | `public-operator` | `live-owner` | `local-only` | `visible` | rebuild one exact absent two-copy Pool member through a recovery-only read-only mounted owner |
| `device offline` | `public-operator` | `live-owner` | `local-only` | `visible` | durably exclude one exact present member from allocation through the live owner |
| `device online` | `public-operator` | `live-owner` | `local-only` | `visible` | verify and readmit one exact administratively offline member through the live owner |
| `device get` | `public-operator` | `live-owner` | `unguarded` | `visible` | query read-only properties for an exact member through the live owner |
| `device status` | `public-operator` | `live-owner` | `unguarded` | `visible` | query live device status through the live owner; fail closed when no live owner is reachable |
| `defrag` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | request online extent-map defragmentation for a path |
| `block attach` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | export a named Pool volume through the live owner or explicit offline devices |
| `block attach-writer` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | attach a managed Linux ublk writer authorized by the configured quorum |
| `block attach-reader` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | attach a read-only clustered volume with quorum authority and RDMA payloads |
| `block cluster-guest` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | serve a quorum-owned writer to one local vhost-user-blk VMM |
| `block guest` | `public-operator` | `offline-discovery-or-import-input` | `local-only` | `visible` | serve one ordinary local Pool volume to a private local VMM socket |
| `block guest-read-only` | `public-operator` | `offline-discovery-or-import-input` | `local-only` | `visible` | serve one verified read-only volume from an explicit member to a private local VMM socket |
| `block guest-writable` | `public-operator` | `offline-discovery-or-import-input` | `local-only` | `visible` | serve an exclusively owned canonical volume to a private local VMM socket |
| `block local-packs` | `public-operator` | `live-owner` | `local-only` | `visible` | observe or manage sealed local packs on the original named ublk attachment |
| `block reclaim` | `public-operator` | `live-owner` | `local-only` | `visible` | observe or control reclaim on an exact live canonical block attachment |
| `block snapshot` | `public-operator` | `live-owner` | `local-only` | `visible` | capture a volume snapshot on an exact live canonical block attachment |
| `block checkpoint-native` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | fold a quiesced native replayable block volume before unload |
| `block pack-move` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | inspect or queue a verified replica move directly on a native pack-backed disk |
| `block detach` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | remove a dead, unowned ublk slot by numeric id |
| `block list` | `public-operator` | `no-live-pool-state` | `unguarded` | `visible` | list attached ublk devices |
| `filesystem create` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | create mountable filesystems through owner authority or explicit devices |
| `dataset list` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | list datasets in one or all live pools, or inspect explicit offline devices |
| `dataset create filesystem` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | create a filesystem using the same options as filesystem create |
| `dataset create volume` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | create a volume using the same options as volume create |
| `dataset defrag` | `public-operator` | `live-owner` | `local-only` | `visible` | merge compatible extent-map entries in a named mounted filesystem |
| `filesystem guest` | `public-operator` | `offline-discovery-or-import-input` | `local-only` | `visible` | serve one exclusively owned local filesystem to a preauthorized virtiofs peer |
| `filesystem mount` | `public-operator` | `live-owner` | `local-only` | `visible` | mount a filesystem through the imported Pool owner |
| `filesystem umount` | `public-operator` | `live-owner` | `local-only` | `visible` | unmount a filesystem without exporting its Pool |
| `filesystem list` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | list filesystems through owner authority or explicit devices |
| `filesystem destroy` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | destroy filesystems through owner authority or explicit devices |
| `filesystem rename` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | rename filesystems through owner authority or explicit devices |
| `filesystem set-strategy` | `public-operator` | `live-owner-or-offline-input` | `local-only-when-mutating` | `visible` | set filesystem feature strategy through owner authority or explicit devices |
| `filesystem seal-key` | `public-operator` | `live-owner` | `local-only` | `visible` | seal filesystem keys through the imported Pool owner; explicit devices only identify the owner |
| `filesystem upgrade` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | enable supported filesystem features through owner authority or explicit devices |
| `filesystem get` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | read filesystem properties through owner authority or explicit devices |
| `filesystem set` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | set filesystem properties through owner authority or explicit devices |
| `filesystem list-props` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | list filesystem property definitions and effective values |
| `volume create` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | create block volumes through owner authority or explicit devices |
| `volume attach` | `public-operator` | `live-owner` | `local-only` | `visible` | expose one named block volume through its imported Pool owner |
| `volume detach` | `public-operator` | `live-owner` | `local-only` | `visible` | drain one named block volume without exporting its Pool |
| `volume scrub` | `public-operator` | `live-owner` | `unguarded` | `visible` | verify one committed local volume without repair |
| `volume list` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | list block volumes through owner authority or explicit devices |
| `volume resize` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | resize block volumes through owner authority or explicit devices |
| `volume destroy` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | destroy block volumes through owner authority or explicit devices |
| `volume rename` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | rename block volumes through owner authority or explicit devices |
| `volume seal-key` | `public-operator` | `live-owner` | `local-only` | `visible` | seal volume keys through the imported Pool owner; explicit devices only identify the owner |
| `volume get` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | read volume properties through owner authority or explicit devices |
| `volume set` | `public-operator` | `live-owner-or-offline-input` | `local-only` | `visible` | set volume properties through owner authority or explicit devices |
| `volume list-props` | `public-operator` | `live-owner-or-offline-input` | `unguarded` | `visible` | list volume property definitions and effective values |
| `pool rotate-key` | `public-operator` | `live-owner` | `local-only` | `visible` | rotate the wrapping key through the imported Pool owner; explicit devices only identify the owner |
| `merge resolve` | `public-operator` | `no-live-pool-state` | `unguarded` | `visible` | resolve receive conflicts into a local inventory document |
| `merge validate` | `public-operator` | `passive-diagnostic` | `unguarded` | `visible` | validate a resolved receive conflict inventory read-only |
| `merge show` | `public-operator` | `passive-diagnostic` | `unguarded` | `visible` | display a receive conflict inventory read-only |
| `storage-intent explain` | `public-operator` | `passive-diagnostic` | `unguarded` | `visible` | render supplied storage-intent policy, receipt, and evidence-query records read-only |
| `storage-intent policy set` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | stage filesystem or volume prefetch/residency policy source through #855 without activation |
| `storage-intent policy clear` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | stage filesystem or volume prefetch/residency policy clears through #855 without activation |
| `storage-intent policy show` | `public-operator` | `passive-diagnostic` | `unguarded` | `visible` | render staged filesystem or volume prefetch/residency policy source documents |
| `storage-intent policy dry-run` | `public-operator` | `passive-diagnostic` | `unguarded` | `visible` | compile staged filesystem or volume prefetch/residency policy source and render blocked support |
| `filesystem probe-canonical-fuse` | `userspace-harness` | `userspace-harness` | `local-only` | `visible` | probe exactly one canonical filesystem member through FUSE without importing a pool |
| `filesystem probe-selected-root` | `userspace-harness` | `userspace-harness` | `local-only` | `hidden` | exercise a legacy selected-root fixture on exactly one regular file |
| `pool mount` | `removed-or-unsupported` | `removed` | `unguarded` | `hidden` | use pool import to activate and filesystem mount to attach a dataset |
| `pool integrity-check` | `operator-diagnostic` | `live-owner-or-offline-input` | `unguarded` | `visible` | run live-owner or explicit-device integrity diagnostics |
| `kernel status` | `operator-diagnostic` | `passive-diagnostic` | `unguarded` | `visible` | passively inspect the declared kernel control endpoint |
| `diag` | `operator-diagnostic` | `passive-diagnostic` | `unguarded` | `visible` | collect a redacted diagnostic support bundle |
| `cluster fuse-client` | `userspace-harness` | `userspace-harness` | `local-only` | `visible` | mount the authenticated VFS RPC frontend without opening local Pool members |
| `cluster identity create` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | create a host-local node credential and separate shareable public identity |
| `cluster volume-voter` | `public-operator` | `offline-discovery-or-import-input` | `unguarded` | `visible` | start or check a fixed-roster block voter from one shared deployment; check is not quorum status |
| `cluster volume-status` | `public-operator` | `no-live-pool-state` | `unguarded` | `visible` | query authenticated block quorum reservations without opening local Pool or holder state |
| `cluster volume-recover-return` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | replay a checkpointed block holder return without reopening admission |
| `cluster filesystem-recover-return` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | replay a checkpointed filesystem holder return without reopening admission |
| `cluster volume-recall` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | request an exact block grant recall without confirming drain or return |
| `cluster volume-maintenance` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | quorum-confirmed block acquisition hold or exact resume |
| `cluster volume-learner` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | admit, serve or confirm a nonvoting block learner without changing quorum |
| `cluster volume-cancel-writer-ticket` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | quorum-confirm exact writer ticket cancellation without opening holder state or returning a grant |
| `cluster volume-retire-holder` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | commit permanent retirement for this block holder without releasing any grants |
| `cluster volume-create-deployment` | `public-operator` | `no-live-pool-state` | `local-only` | `visible` | publish a checked public block deployment bundle without changing membership |
| `cluster volume-install-seed` | `public-operator` | `offline-discovery-or-import-input` | `local-only` | `visible` | install one exact exported block seed onto a blank Linux member without enrollment |
| `cluster volume-credentials init-ca` | `public-operator` | `no-live-pool-state` | `unguarded` | `visible` | create a new private offline block deployment signer |
| `cluster volume-credentials request` | `public-operator` | `no-live-pool-state` | `unguarded` | `visible` | generate a host-local private key and shareable certificate request |
| `cluster volume-credentials issue` | `public-operator` | `no-live-pool-state` | `unguarded` | `visible` | sign a block deployment leaf offline without enrolling it |
| `cluster pool create` | `prototype` | `prototype-only` | `unguarded` | `visible` | prototype clustered pool creation; not final distributed operator UAPI |
| `cluster placement exercise` | `development-diagnostic` | `development-exercise` | `unguarded` | `visible` | development diagnostic exercise for placement-map code |
| `cluster heal exercise` | `development-diagnostic` | `development-exercise` | `unguarded` | `visible` | development diagnostic exercise for placement-heal code |
| `cluster status` | `public-operator` | `live-owner` | `unguarded` | `visible` | fail closed without live cluster status evidence; the current live-owner protocol does not support this request |
| `directory-backed pool media` | `removed-or-unsupported` | `removed` | `unguarded` | `hidden` | directory object-store pool media is retired for operator pool commands |
| `pool integrity-check --backing-dir` | `removed-or-unsupported` | `removed` | `unguarded` | `hidden` | directory object-store integrity scan mode is retired; use --devices or live owner |
| `snapshot --backing-dir` | `removed-or-unsupported` | `removed` | `unguarded` | `hidden` | directory object-store snapshot mode is retired |
| `block --backing-dir` | `removed-or-unsupported` | `removed` | `unguarded` | `hidden` | directory object-store block-volume mode is retired |
| `device remove --backing-dir` | `removed-or-unsupported` | `removed` | `unguarded` | `hidden` | offline directory device removal is retired |
| `device remove --surviving-dirs` | `removed-or-unsupported` | `removed` | `unguarded` | `hidden` | offline directory survivor-device removal is retired |

Rows with `local-only` map to `LocalOnlyGuard::new("<command>")` and emit a
consistent `tidefsctl <command>: ...` operator error if the guard cannot prove
a local process context. `local-only-when-mutating` is the same guard in the
mutating mode only. `unguarded` means the handler does not use this CLI
guard. It does not imply remote admission, nor does it bypass the handler's
own checks. The block voter checks its deployment, local credentials, and
exclusive member and journal access. The volume credential commands use
local key custody and owner-controlled output paths.

## Diagnostic Bundle Boundary

`tidefsctl diag` is an unguarded, read-only operator diagnostic. Its support
bundle is source-qualified evidence rather than authority. System, build, and
environment facts are labeled `passive-host-probe`; command-surface facts are
labeled `command-classification-registry`; explicit `--devices` facts are
labeled `offline-device-scan`; future reachable owner facts must be labeled
`live-owner`; and placeholders are labeled `unavailable`.

The diagnostic path must not reopen cached imported-pool state behind the
runtime owner. If explicit device labels show `ACTIVE` imported state, the
bundle may report label-only evidence and `live_owner_required`, but committed
roots, datasets, and claim-adjacent validation rows remain unavailable unless a
reachable live-owner or validation artifact source is actually consulted.

If the supplied members disagree on Pool state, `diag` reports limited
evidence and does not scan for a committed root. Agreeing exported labels
without a root located by the offline scanner are also limited. A missing root
in the bundle does not establish that the Pool cannot be imported. The bundle
does not hold Pool ownership or verify that the supplied members are complete.

`mount` remains explicitly standalone/local: it constructs only standalone
daemon mount authority and cannot assert cluster admission. `pool mount
--cluster` is separate from remote operator authorization; it is admitted
only after clustered pool labels are validated, the pool GUID is read from the
labels, a non-empty `PoolLeaseToken` is acquired from the storage-node, and the
daemon receives one typed cluster lease authority. The daemon rejects missing,
corrupt, invalid, or pool-mismatched lease material before opening the mounted
filesystem, and it rejects cluster lease material on standalone authority
instead of ignoring it.

## LocalOnlyGuard

The `LocalOnlyGuard` struct in `tidefs-auth::local_only` provides a runtime
check that confirms the calling process is a local POSIX process with access
to `/proc/self/status`. It is a zero-sized token that documents the local-only
boundary at the call site.

```rust
use tidefs_auth::local_only::LocalOnlyGuard;

let _guard = LocalOnlyGuard::new("pool create")
    .expect("pool create must run locally");
```

- The process has a valid PID (not PID 0)
- `/proc/self/status` is accessible (confirming a local Linux process context)

When either check fails, the guard returns `LocalOnlyError`, blocking the
privileged operation.

## Source-Owned Authorization Pipeline

When cluster-routed operator access is product-grade, privileged handlers will
use the full `tidefs-auth` pipeline instead of bare `LocalOnlyGuard`:

1. **Principal resolution** — `resolve_principal_from_presented_credential_chain()`
   maps the caller's credentials to a `Principal` with class, roles, and
   node binding.
2. **Session binding** — authenticated session material such as a
   `SessionToken` binds the principal to a short-lived session id.
3. **Authorization request** — an `AuthorizationRequest` is constructed with
   the principal, session_id, ActionClass, and resource ScopeSelector.
4. **Decision** — `derive_authorization_decision_for_request()` evaluates
   the request against the principal's role bindings, capabilities, scope,
   and any override tickets.
5. **Audit** — `append_audit_event_and_seal_chain_if_needed()` records the
   decision in the audit log with chain sealing.

The record-level pipeline and remote privileged-action decision/audit helper are
source-owned in `tidefs-auth`, but they are not wired to any CLI/API privileged
action handler as a remote control path. Issue #1801 and PR #1982 own that
follow-up surface. Until that work lands with explicit transport, session,
admin-peer, live-owner, authorization, and audit evidence, handlers remain
local-only by default.

## Related Documents

- `docs/OPERATOR_UAPI_AUTHORITY.md` — operator UAPI authority decision and
  preserved non-claims for preview ABI/UAPI scope
- `docs/security/unified-storage-encryption-threat-model.md` — encryption claims
- `docs/CLAIMS_GATE_POLICY.md` — claim wording and evidence-gate alignment
- `docs/security/transport-security-boundary.md` — transport-level session
  security and ADMIN service gating
- `docs/security/pool-encryption-secret-handle-boundary.md` — encryption secret
  handle and key lease model
