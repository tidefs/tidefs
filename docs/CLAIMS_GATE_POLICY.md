# Claims Gate Policy

Maturity: current policy guardrail.

Publishing-facing docs and output may describe ambition, but must not present
future capability as current product fact. This policy applies only to
publication, release, support, and comparison decisions, not ordinary
implementation or its definition of done.

## Required command

Run this directly before publishing a tarball, tag, external capability or
support summary, comparison, or handoff that a reader could treat as a
capability statement:

```text
cargo run -p tidefs-xtask -- check-claims-gate
```

The command is absent from aggregate check groups. Ordinary work uses the
focused carrier or invariant validation named by its issue; claim ids,
manifests, generated registries, and release verdicts neither establish
capability nor complete that work. The command does not validate ownership;
GitHub issues and pull requests do. Use separate worktree diagnostics for local
worker ownership.

## Claim Registry Authority

Stable claim ids live in `validation/claims.toml`. That registry records the
claim status, scope, required evidence classes, current blockers, and the text
that may appear in generated claim documentation.

The same registry records generated product-admission gates. Those gates are
the product-spine map for local pool/device lifecycle, mounted POSIX behavior,
crash recovery, integrity/scrub/rebuild, snapshots/reclaim, capacity,
page-cache/writeback, block-device export, kernel residency, distributed mode,
operator truth, and aggregate proof packets. Each gate must point at registered
claim ids and only at evidence classes required by those claims; otherwise the
claims gate fails. A blocked gate is a non-claim boundary, not a product-shape
promise.

The generated claim document is `docs/CLAIM_REGISTRY.md`. It is checked by
`cargo run -p tidefs-xtask -- check-claims-gate`; manual edits to that document
must fail unless they match the registry-derived output exactly.

Use `cargo run -p tidefs-xtask -- validate-claim <id>` before treating a
registered claim as validated evidence. Planned, blocked, and invalid claims
fail closed; validated claims also fail closed when required evidence artifacts
are missing or older than `validation/claims.toml`.

When a claim evidence requirement names a `manifest_path`,
`validate-claim <id>` treats that unified evidence manifest as the evidence
record for the requirement. The manifest must be version 2, workspace-relative,
schema-valid, digest-matched to its artifact, current for the checked source,
and must match the claim id, evidence class, validation tier, artifact path,
run id, source ref, pass outcome, residual risk, source, scope, and blocking
issue state expected by the registry. Missing, stale, malformed, mismatched,
non-pass, or blocked manifests fail closed; receipt integrity may support
evidence integrity, but it does not replace the registry or `validate-claim`
as claim-status authority.

The `blocking_issues` fields in registry evidence requirements and evidence
manifests mean current unresolved GitHub blockers. Closed issues and merged
pull requests must be removed from those fields; historical lineage or bounded
evidence context belongs in claim blocker text, generated wording, or authority
docs without keeping the evidence class blocked through `blocking_issues`.

## Successor And Comparator Wording

The publishing-facing successor and comparator boundary is split in
`validation/claims.toml`:

- `storage.local.successor_comparator.v1` covers local-storage comparisons
  against OpenZFS, DRBD, ext4/XFS, and local filesystems.
- `storage.distributed.successor_comparator.v1` covers distributed-storage
  comparisons against OpenZFS, Ceph, DRBD, and clustered storage systems.
- `storage.intent.successor_comparator.v1` is the blocked umbrella boundary
  tying storage-intent wording back to those split claim ids.

The OpenZFS/Ceph successor claim remains a blocked publishing boundary unless
the exact local, distributed, and umbrella claim ids validate with current
evidence.

The generated product-admission gates in `docs/CLAIM_REGISTRY.md` name the
only registry-backed path by which successor/comparator wording can consume
product-spine evidence. A design document, proof-train label, implementation
issue, CI workflow, benchmark row, or gate-local receipt may inform one of
those gates, but it cannot bypass the referenced claim ids or the
explicit operator-owned publication decision.

Until the matching split claim id and the umbrella boundary validate with
current evidence manifests, TideFS docs, release notes, generated claim text,
operator output, issue closeouts, and PR summaries must not say or imply that
TideFS is a successor, replacement, superior alternative, or
comparator-performance winner against OpenZFS, Ceph, DRBD, local filesystems,
or clustered storage systems.

Allowed wording may describe ambition and target class, blocked claim ids and
missing evidence, historical design inputs from incumbent systems, or bounded
local claims that already validate under their own claim ids.

Disallowed wording includes:

- unqualified OpenZFS/Ceph-class fulfillment;
- average benchmark wins used as superiority permission;
- storage-intent row labels treated as product admission;
- blocked release-ready, production-ready, GA-ready, or stable-release statements
  without matching Product Contract behavior and an explicit operator-owned
  publication decision.

The successor comparator claims remain blocked until their registry-required
evidence classes are present and current, including:

- `local-storage-comparator-equivalence-evidence`;
- `local-storage-successor-performance-fault-set`;
- `distributed-storage-comparator-equivalence-evidence`;
- `distributed-storage-successor-performance-fault-set`;
- `storage-intent-successor-claim-boundary-review`;
- `storage-intent-operator-explanation-evidence`;
- `claims-gate-review`.

Use the relevant direct claim command only when a change edits product claims,
successor wording, comparator baselines, publication evidence, or
release-readiness wording. Preserve blocked status unless matching evidence
exists for the exact scope under publication review.

## Validation Tier Evidence Map

This policy document is the claims-facing reference for mapping the validation
tiers implemented by `tidefs-validation` to the evidence classes required by
`validation/claims.toml`. Historical roadmap documents may describe lineage,
but they do not override the claim registry, evidence manifests, or this
policy.

The rule is intentionally conservative: the claim registry names the required
evidence classes, while the validation tier describes where the artifact came
from. A tier does not substitute for a missing evidence class. Lower-tier
evidence may diagnose, reproduce, narrow, or motivate a higher-tier claim, but
it cannot validate that higher-tier claim. For example, a `source-model`
crash matrix may satisfy `model-crash-matrix`, but it cannot satisfy
`runtime-crash-oracle`; a `qemu-guest` uBLK smoke artifact may diagnose block
runtime behavior, but it cannot close distributed or RDMA evidence classes.

Use the smallest tier whose artifact source and scope match the claim:

| Tier labels | Artifact source and examples | Evidence classes this tier can satisfy |
| --- | --- | --- |
| `source-model` | Deterministic models, schemas, static manifests, and bounded proof outputs. Examples include `validation/artifacts/crash-oracle/model-crash-matrices.json`, `validation/artifacts/ublk/qid-tag-state-model.json`, and model-scoped teardown artifacts. | Model-only or source-model classes such as `model-crash-matrix`, `qid-tag-state-model`, `kernel-context-token-model`, or other registry classes whose scope is explicitly model-only. |
| `cargo-unit` | Focused crate tests, parser/schema/golden-vector checks, registry loaders, and source/registry review helpers run without a mounted product path. | Source, registry, codec, manifest, and helper-tool evidence classes whose required scope is source review or unit-level behavior. |
| `harness-only` | Offline harnesses and simulations that do not mount FUSE, start a uBLK export, load a TideFS kernel module, or run a distributed transport. | Harness/model evidence classes such as admission-budget or isolation-model artifacts when the claim explicitly asks for harness-level evidence. |
| `mounted-userspace` | A live mounted userspace path, normally a FUSE or userspace owner harness artifact with command, commit, backend, and output. | Runtime evidence classes for mounted local userspace behavior, such as `runtime-crash-oracle`, `runtime-namespace-crash-artifact`, or mounted performance artifacts when the artifact scope matches the claim. |
| `qemu-guest` | Runtime evidence collected inside a QEMU guest, including focused uBLK or mounted userspace rows. | QEMU-scoped runtime evidence classes. For uBLK claims, examples include `runtime-ublk-completion-artifact` and `runtime-ublk-started-export-admission-artifact` when the artifact came from the relevant qemu-ublk workflow and verifier. |
| `kbuild` | Kernel build evidence only. | Kernel source/build classes and review evidence that require compilation, but not mounted kernel runtime behavior. |
| `qemu-module-load` | QEMU evidence that the kernel module can load and expose the expected control surface. | Module-load evidence classes. This tier does not satisfy mounted kernel VFS, block I/O, or full-kernel no-daemon classes by itself. |
| `mounted-kernel-vfs` | Mounted kernel VFS runtime rows, usually from QEMU/kernel workflows with artifact output. | Runtime kernel VFS evidence classes whose claim scope is the mounted kernel filesystem path. |
| `kernel-block-io` | Kernel block-device I/O runtime rows, including uBLK/kernel block interaction when the artifact scope names that path. | Runtime kernel block I/O evidence classes whose claim scope is block-device behavior. |
| `full-kernel-no-daemon` | Mounted operation through the kernel-resident no-daemon path. | Not yet full-kernel no-daemon evidence; applies only when the artifact proves the specific claim scope. |
| `multi-process-distributed` | Multi-process transport, cluster, or RDMA runtime rows with captured commands, topology, backend, and outputs. | Distributed or RDMA runtime evidence classes when the claim explicitly requires that class and the artifact scope matches the topology and transport. |

`claims-gate-review` is an evidence class, not a runtime tier. A
claims-gate review artifact may be produced by source/registry review and
should document which model, source, runtime, or distributed artifacts were
reviewed, which claim ids are covered, and which stronger classes remain
missing. It can satisfy a `claims-gate-review` requirement, but it cannot
replace the other required classes in `validation/claims.toml`.

When choosing GitHub Actions validation, dispatch the smallest workflow that
can produce the missing evidence class. Source and registry slices normally
need only `git diff --check`, docs review, and a focused Rust workflow when a
crate/tool changed. Mounted userspace, QEMU, kernel, uBLK, xfstests,
distributed, and RDMA claims need the corresponding runtime workflow artifact.
Model-only evidence must remain model-only in claim receipts and product
wording until the required runtime class and claims-gate review both exist.

## Claims rule

Current capability wording is blocked for these claim families unless the same
line clearly frames the capability as absent today, future work, or a goal:

- must not publish local or distributed OpenZFS/Ceph/DRBD successor claims;
- must not claim production-ready status;
- must not claim POSIX-complete behavior;
- must not claim distributed storage capability;
- must not claim kernelspace-ready or full-kernel operation;
- must not claim an RDMA data path.
- must not claim mounted device-level compression or mounted device-level
  encryption while the TFR-006 raw-store inventory has blocked production
  rows.
- must not claim final distributed operator UAPI status for prototype or
  development-exercise `tidefsctl` commands.

A line may mention one of those topics only when it is clearly framed as one of:

- not true today;
- future or aspirational work;
- a goal or ambition rather than current product state.

## Proof Before Stronger Claims

Stronger wording requires all of the following:

1. a tracked GitHub issue naming the claim;
2. recorded proof that covers the full claimed behavior;
3. an updated current-status or review-register row;
4. an updated claims gate rule that allows the specific stronger claim.

## Crash Evidence Scope

Crash-oracle model matrices are model-only evidence. A
`runtime-crash-oracle` or `runtime-namespace-crash-artifact` evidence entry
must point at runtime evidence whose declared source and scope are runtime,
not model-only. Crash-safety and rename-crash claims must keep planned,
blocked, or fail-closed wording until the registry records fresh model
evidence, runtime evidence for the required runtime class, and a
`claims-gate-review` artifact that reviews the model/runtime evidence
boundary.

## Mounted Transform Authority

The mounted local-filesystem compression/encryption claim is blocked behind
`docs/MOUNTED_TRANSFORM_AUTHORITY_RAW_STORE_INVENTORY.md`. The lower
object-store compression and encryption wrappers may be discussed as helper
or library-tier surfaces, but publishing-facing text must not present them as
end-to-end mounted filesystem support until the transform authority records no
blocked production raw-store paths.

## Operator Command Classification

The `tidefsctl` command classification authority is
`apps/tidefsctl/src/commands/classification.rs`, marker
`tidefsctl-command-classification-v1`; privileged admission is recorded in
`apps/tidefsctl/src/commands/authz.rs`. Publishing-facing docs must preserve
the distinction between `public-operator`, `userspace-harness`,
`operator-diagnostic`, `prototype`, `development-diagnostic`, and
`removed-or-unsupported` command surfaces, including their routing, admission,
help visibility, and summary text. In particular, `cluster placement exercise`,
`cluster heal exercise`, and `cluster pool create` are not final distributed
operator UAPI.

The claims gate checks the exact registry/admission table below against
`COMMAND_SURFACES` and `command_admission`:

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

## Unreleased Authority Boundary

TideFS has not had a public release. Publishing-facing docs must not describe
old internal TideFS paths as legacy product compatibility, migration, downgrade,
or fallback promises unless a tracked GitHub issue names the released external
boundary or operator-owned data set being preserved. Current design wording
should choose current authority, retire the stale pre-release path, or mark the
material as historical input.

## Scanned surfaces

`tidefs-xtask check-claims-gate` scans the top-level README,
`apps/README.md`, `crates/README.md`,
`docs/workspace-package-classification.md`, current policy docs, preview
handoff docs that remain in the tree, the review register, and the whole-repo
review. It also verifies that the source rule table in
`xtask/tidefs-xtask/src/claims.rs` and this policy document remain present.

The top-level app and crate indexes are checked publishing surfaces. They may
summarize maturity only with explicit limitation framing: app summaries must
remain inventory text rather than production-readiness claims, and crate
package counts, area tables, and capability summaries must defer to the
checked workspace package classification rather than acting as separate
package authority or release proof.


`docs/OPERATOR_UAPI_AUTHORITY.md` is not in the direct claims-gate scanned
set (issue #658). It is a design-decision artifact that defines operator
UAPI authority boundaries; it is not a publishing-facing capability
statement. The command classification/admission table it defines as source
of truth is already consumed by this policy document and by
`docs/PREVIEW_UAPI_ABI_BOUNDARY_OW202.md`, both of which remain scanned.
The authority document records blocked operator-boundary topics for UAPI/ABI
stability, kernel residency, distributed command scope, and runtime-fed policy
authority that the claims gate enforces.

## Work-State Boundary

GitHub issue and pull request state is the active work-state authority for
foreground Codex development. The legacy Forgejo claim-helper commands are
retired and fail closed with explicit unsupported messages; they are not an
active local diagnostics surface. Stale Forgejo ownership assumptions must not
block `check-claims-gate` from scanning publishing claims in a valid
GitHub/Codex worktree.
