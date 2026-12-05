## Why

Design a fresh TideFS whose observable filesystem and block behavior can be specified once and verified across different implementations. The old tree is an experiment: use its edge cases and traces as questions, not as the specification or a migration requirement.

## What Changes

- Begin with the [requirements audit](requirements.md). Its recommendations await the project owner's approval; neither a local commit nor OpenSpec validation constitutes approval.
- Make the Linux application surface the first design milestone. Model FUSE and native VFS/kernel-module paths separately. Include host ublk for local block consumers, virtiofs for guest files and vhost-user-blk for guest blocks when the backend runs in userspace.
- Design software and FPGA realizations, including the relation between their meanings, failure assumptions, performance comparisons and release gates. Do not write executable models, implementations, tests, proofs or HDL in this change.

## Capabilities

### New Capabilities

- `verified-storage-design`: acceptance conditions for a design, not a declaration of storage support.

### Modified Capabilities

None. This proposal does not change the existing product contract. Reconcile any eventual change to that contract in its owning README before publication.

## Impact

Only repository-local OpenSpec documents. No changes to the old implementation, ABI, dependencies, release, or remotes. Keep this proposal separate from accepted specifications until review. Start with the [design and requirement-by-requirement review](design.md). The [task list](tasks.md) distinguishes completed drafting from pending owner approval.
