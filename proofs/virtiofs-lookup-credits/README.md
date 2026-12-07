# Per-attachment lookup credits

`LookupSession` accounts for one reference per granted lookup. A single
`FUSE_FORGET` can release several references, but only for its node and
attachment. Releasing the last reference frees a ledger slot; it does not
remove the inode. The caller chooses the maximum number of distinct nodes.

The synchronous hiprio binding owns the ledger until it stops. A clean stop
and successful callback return preserve the remaining counts. A rejected
layout never acquires the ledger. An abandoned binding, an error in the
callback, or an unwind after acquisition closes the session; reset does too.
A forget that exceeds the held count cannot publish a used entry. A failed
queue cannot issue new credits or reopen its ledger.

Run `./proofs/virtiofs-lookup-credits/check.py`. Rocq checks exact grant and
debit, atomic refusal, isolation between nodes and attachments, the slot bound,
and terminal reset. The checker compares the two emitted numeric decisions
with the expressions compiled into `lookup.rs`. Rust's map representation,
queue ownership, and callback exit handling are not covered by that comparison.

Run `cargo test --locked -p tidefs-guest-ring --lib` for those boundaries.
The shared-mapping tests exercise partial and full debit, the same node on two
attachments, clean rebind, malformed or excessive forgets, and session loss.
The [read-only lookup path](../virtiofs-lookup-reply/README.md) publishes positive
lookup replies using this ledger. Export generation fencing, authorized mappings,
independent hiprio scheduling, and a mounted guest remain separate concerns.
