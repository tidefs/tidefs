# Returning a virtiofs FORGET buffer without a FUSE reply

`ForgetBinding` reads one 48-byte `FUSE_FORGET` from a fixed shared-memory
queue. It debits the [attachment's lookup ledger](../virtiofs-lookup-credits/README.md),
writes the descriptor head and length zero to the used ring, then publishes
the new index. It does not write into the request or send a FUSE reply. If
the debit or a store fails, the binding cannot retry the request.

Run `./proofs/virtiofs-forget/check.py` to check the Rocq model, the two Rust
admission expressions and the Rust completion sequence. The model proves that
publication requires successful application and a successful used-entry store,
that the sequence contains no FUSE reply, and that no step repeats within an
attempt. The check compares the emitted Rust with the files compiled by the
ring. It does not verify address translation, byte decoding, memory ordering,
or lookup accounting.

Run `cargo test --locked -p tidefs-guest-ring --lib` for shared-mapping tests.
They compare all guest bytes for 128 message shapes, including used-index wrap,
and check the fence after a failed debit. The block-ring tests exercise the
same ticket and cursor code with a different completion sequence.

The caller must supply a live, authorized session and a fixed mapping that
excludes other queues' metadata. Only a single direct, readable descriptor and
an unextended FORGET are supported here. The [ordinary lookup path](../virtiofs-lookup-reply/README.md) supplies credits
for one read-only profile. Batched forgets, independent hiprio scheduling,
other file requests and a Linux guest mount are separate work.
The ARM64 Linux tests use a shared-memory test frontend, not the Linux virtiofs
driver.

A single `FORGET` may return several lookup references **to the same inode**.
This is not `BATCH_FORGET`, whose records can name different inodes. The
mounted pin-pressure test repeats pathname lookups before closing and
unlinking each file. It checks continued creation and inode identity without
requiring Linux to group or schedule its forgets in a particular way.
