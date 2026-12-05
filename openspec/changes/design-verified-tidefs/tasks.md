## 1. Requirements review

- [x] 1.1 Identify operator instructions, design-note inputs and the legacy product boundary.
- [x] 1.2 Audit coverage across those sources and reconcile conflicting requirements with recommended dispositions.
- [x] 1.3 Obtain the project owner's final approval of [requirements revision 2](requirements.md), including the integrated-product finish line. Record amendments and repeat review if scope changes.

## 2. First design milestone: observable Linux filesystem semantics

- [x] 2.1 Derive the operation and feature inventory from an identified POSIX edition, Linux VFS, FUSE UAPI and guest interfaces. Classify unsupported and kernel-only behavior as well as requests sent to storage.
- [x] 2.2 Define state, allowed observations, failure histories, carrier-specific translations and an independent conformance oracle design. Cover native VFS/kmod, host FUSE and distinct virtiofs guest assumptions. Cross-reference the separate block contract.
- [x] 2.3 Audit completeness against the source inventories and use old TideFS cases to challenge model adequacy. No runtime-support or proof claims.

## 3. Complete the downstream design, not the implementation

- [x] 3.1 Specify storage, recovery, block exports including vhost-user-blk, distribution, security and operator lifecycle.
- [x] 3.2 Design software and FPGA realizations, composition, mixed deployment, trusted boundaries and release gates.
- [x] 3.3 Define target-relative performance contracts, two comparable algorithms and experiment designs; review all requirements against their design sections, failure cases and future evidence.
- [x] 3.4 Deliver the reviewed design (`f4622e1b`; owner directed implementation on December 5). No remote publication before readiness and operator authorization.
