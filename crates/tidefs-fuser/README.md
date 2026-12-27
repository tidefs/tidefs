# TideFS vendored fuser crate

This directory is vendored third-party code. TideFS carries it as the `fuser`
package used by the in-tree FUSE adapter, validation harnesses, and demo smoke
paths.

## Provenance

The crate descends from upstream `fuser`, a Rust FUSE userspace protocol
library that itself continued the older `fuse-rs` crate lineage. TideFS keeps a
patched in-tree copy so local FUSE protocol and adapter changes can be reviewed
with the rest of the workspace.

The package manifest intentionally keeps the upstream package name, version
metadata, and license expression because this directory is not TideFS-owned
product code.

## License Boundary

The package license is MIT; see `LICENSE.md` in this directory. Some files under
`examples/` preserve GPLv2 file-local notices inherited from upstream/libfuse
example material. `docs/LICENSING.md` is the TideFS authority for those
third-party license exceptions.

Do not rewrite vendored notices to the TideFS workspace license. New TideFS
source outside this vendored package remains governed by the repository license
policy.

## Local Role

TideFS uses this package as an in-tree FUSE protocol/library dependency. This
README is only a provenance and boundary note; it is not a TideFS installation
guide, an upstream project authority, or evidence of FUSE, POSIX, production,
release, or successor/comparator readiness.

Mounted FUSE behavior and product-facing capability wording remain separately
gated by TideFS issues, pull requests, repository docs, validation workflows,
and claim checks.

## Validation Boundary

Changes in this directory should preserve the vendored provenance and license
boundary above. Documentation that describes TideFS capabilities must pass the
repo authority and claims checks selected by the owning issue or pull request
before it is treated as TideFS product authority.


### Local native ingress patch (MIT)

The Linux session has an opt-in `Filesystem::defer_mutations` hook. A busy
publisher can hold complete native requests before filesystem callbacks;
independent adapter-sequenced ingress still uses the original serial dispatch.
`src/session.rs`, `src/channel.rs`, `src/request.rs` and `src/lib.rs` carry
this local change under the package's existing MIT terms. It adds no thread,
transport or guest protocol. No upstream endorsement is implied.

A Linux native `READ` on an existing nonzero file handle can pass a deferred
regular-file `FSYNC` on both receive and replay when every older frame has a
known, different inode and does not name the read's handle. This can keep a
disjoint read moving while an earlier `OPEN` or `SETATTR` waits. A ready head
still has replay priority, and the read needs its usual adapter slot. No edit
gains a bypass; the native frame and receiver limits still apply.

Directory and filesystem-wide barriers, unknown scopes, and requests such as
rename and copy-range retain their order on this path. Rename parents do not
identify a moved or overwritten inode. A same-inode operation or a release
of the same handle also blocks the read. Dispatch does not guarantee that an
adapter can service every cold read while publication is active: a read that
requires guarded fallback still follows the adapter's own admission rules.
