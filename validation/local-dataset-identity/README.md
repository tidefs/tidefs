# Local named dataset identity

Run `python3 -I validation/local-dataset-identity/run.py /path/to/installed/tidefsctl`
on a disposable Linux guest with `/dev/fuse`, a private `/run/tidefs`, and
`TMPDIR` on a filesystem that admits TideFS file-backed members.

The fixture creates a named filesystem and volume offline and renames both
through a live FUSE owner. It checks that an open file survives refused
forced destruction and that synced contents survive rename. Destroy reports
the stored identity of each retired dataset. Recreating the original names
under the live owner and again after cold reopen must yield distinct IDs.
This does not cover snapshot or clone IDs, clustered creation, or power loss.

## Explicit placement before the catalog change

The installed `1fcd0f3c5` CLI rejected all eight explicit requests with
exit status 1, JSON `ok: false` and `unsupported object property key:
layout.placement`. Both member hashes matched before and after each
refusal. All four creations with the property omitted succeeded. A new
owner listed each full name exactly once with the ID returned by create.

This separate check used Linux `7.0.0-44-generic` and a private
`/run/tidefs`. To repeat it:

1. Create a Pool with `--no-mount --file-devices --redundancy replicated=2`
   on two fresh 128 MiB regular files. Use `--sync local --json` on each
   dataset create, plus `--no-mount` for filesystems or `--size 8M` for
   volumes.
2. With the Pool offline, pass both paths to `--devices`. For each kind
   try `--property layout.placement=single`, then `--property
   layout.placement=replicated=2`, then omit the property. Keep the same
   name for these three requests. Compare SHA-256 of both entire files
   around each refusal. Record the successful ID.
3. Import in the foreground. Wait for the FUSE mount and `pool status`.
   Repeat with two new names and no device arguments. Export, wait for the
   owner to exit and import again. Match name and ID in the corresponding
   `filesystem list` or `volume list` JSON. Export again.

The [CLI parser](../../apps/tidefsctl/src/parser.rs) rejects the unknown
key before [create](../../apps/tidefsctl/src/commands/dataset.rs) chooses
a route. The refusals do not exercise owner-side validation or prove
physical placement. At [cutover](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#create-and-inspect-the-same-dataset-online-and-offline),
check supported requests on three members against actual receipts. Also
send an impossible request directly to the owner. It must leave the
catalog and members unchanged even without the CLI check.

CLI SHA-256 `191e883f17b2087786e1e5d0e55e4dcebbad111b67c674b057e9abce1760fdad`.
Run log SHA-256 `fa3f6bfd7e4666c138d0e4c50b7a13a410490b3bf1324caa17b883353e48947f`.

## Check placement at the owner

On Linux, set `CARGO_TARGET_DIR` outside the checkout and use a `TMPDIR`
that allows two 64 MiB file-backed members. From the repository root run:

```sh
cargo run --locked -p tidefs-local-filesystem --example placement_refusal
```

The [check](../../crates/tidefs-local-filesystem/examples/placement_refusal.rs)
calls the public filesystem and volume create methods directly. It runs the
[six inputs](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#reject-a-placement-string-without-a-binding)
on a singleton and a mirror while a separate volume has a pending 4 KiB write.
It uses temporary files, not a mounted filesystem or a live block device.

Before the policy cutover, require all four omitted-property creates to
succeed. Each of the other 20 calls must return `Unsupported` naming
`layout.placement`, without changing member hashes, Pool generation or
reported capacity. Refused names and IDs must stay absent. The check flushes
the pending write, closes the owner, reopens and verifies that write and
each published name, ID, typed root and root receipt. It also checks
[edits after creation](#edit-placement-after-an-ordinary-create). Success
requires exit status zero, `unexpected creates=0` and `unexpected edits=0`
for both widths.

**Open failure:** with `d3e781a39` product code, the check exited 1 twice.
Each width accepted ten unsupported requests. Reopen checks passed in both
runs. A separate test of the checker accepted a simulated early refusal
and rejected both an unrelated error and a placement error returned after
a successful create. Those simulations do not establish owner behavior.
When placement ships, replace the blanket refusal for supported inputs
with the bound policy and payload checks above.

## Edit placement after an ordinary create

The same command creates two more filesystems and two 1 MiB volumes on
each Pool with local sync and no placement. For each kind it tries to set
`layout.placement` to `single` on one dataset and `replicated=2` on the
other. It uses `DatasetCatalog::set_properties` and, if staging succeeds,
`LocalFileSystem::persist_dataset_catalog`. Neither call uses `tidefsctl`.

Require an unsupported placement error. Staging must not change the
committed catalog. After refusal both the owner's catalog and the committed
snapshot must match the original bytes. Member hashes, Pool generation and
reported capacity must also match. Without discarding any candidate, the
check publishes `access.readonly=on` on `fs-omitted` and flushes `held`.
On reopen require that property and the pending write, no refused placement,
and the original IDs, typed roots and full metadata receipts for all eight
edited datasets.

**Open failure:** with `db9c9c185` product code the combined check exited 1.
Both widths reported ten unexpected creates and four unexpected edits.
All eight edits survived reopen. The unrelated property and write also
survived. In a separate test of the diagnostic, simulated clean refusals
passed. It rejected an unrelated error, a refusal leaving the candidate
dirty and a refusal after publication. Accepting edits alone failed even
when every unsupported create was refused.

**Why compare both catalogs?** A separate caller on `7d833d48e` reproduced
the eight edits twice on fresh media. After staging, the owner's
`get_properties` immediately returned the new string, but the Pool
generation and member hashes had not changed. Discarding the candidate
with `PoolRuntime::discard_metadata_candidate` restored absence without
changing capacity, generation or member hashes. Repeating the edit and
calling `fs.persist_dataset_catalog()` advanced the generation by one and
changed every member hash.

After flushing `held`, closing and reopening, `get_properties` returned
all eight strings. `get_properties_with_inheritance` omitted the key in
all eight cases. Every ID, typed root and receipt matched its pre-edit
value. The pending write reopened exactly on both Pools. This measures
metadata publication, not the placement of a later payload.

**Build condition.** With Rust 1.88.0 and an external target directory,
the frozen build ran the [dependency check](../../crates/tidefs-local-filesystem/build.rs)
on writable sources. Its nested `cargo tree` reordered `rustix` before
`rustls` in `Cargo.lock` for `tidefs-delegation-rpc`. With the original
lockfile and read-only sources the edit diagnostic failed to build at that
step (exit 101). Keep this separate from the owner failures (exit 1).
Require the dependency check to run without updating the lockfile.

## Where mounted writes landed after owner creation

On the Linux install of `67ef41f22`, FUSE and ublk followed the Pool width after
import, even when the catalog held the opposite placement string. These
datasets came from the public library methods, **not** from a successful
CLI request for placement. The [CLI refusal check](#explicit-placement-before-the-catalog-change)
tests a different boundary.

| Pool setting on two 128 MiB members | Stored `layout.placement` | Members containing the file page | Members containing the volume page |
| --- | --- | ---: | ---: |
| `single` | absent | 1 | 1 |
| `single` | `single` | 1 | 1 |
| `single` | `replicated=2` | 1 | 1 |
| `replicated=2` | absent | 2 | 2 |
| `replicated=2` | `single` | 2 | 2 |
| `replicated=2` | `replicated=2` | 2 | 2 |

To reproduce the comparison on that revision:

1. Use the default installed `tidefsctl` to create two fresh Pools with
   `--no-mount --file-devices`, one per setting. Give each two regular
   files. Use the same test root authentication key throughout.
2. With no live owner, use the [library calls](../../crates/tidefs-local-filesystem/examples/placement_refusal.rs)
   from the same source revision. Open the labelled members with their
   Pool name and width. For each row create a named filesystem and an
   8 MiB volume with `next_named_dataset_id`, default create flags and
   local sync. Pass an empty blob or the indicated `key=value` line with
   a trailing newline. Close, reopen, record IDs, decoded local properties
   and typed root receipt widths, then close again.
3. Import with the installed CLI. For each pair mount the filesystem and
   attach the volume together. Write different 4 KiB pages at offset zero
   to a new file and the volume. Sync volume then file. Detach and unmount.
   Export, import and read the pairs in reverse order. Check the entire
   file and volume, including the zero tail. Export again.
4. Compare both images before writing and after each export. This run used
   the first 4,096 bytes of SHAKE256 over `measure:` followed by the name
   (`fs` or `vol` followed by `omit`, `one` or `two`). No page occurred
   before writing. Each match stayed at the same offset through readback.
   All 18 matches fell inside framed records. File bytes started 44 bytes
   into a 4,140-byte payload. Volume bytes filled a 4,096-byte payload.
5. Reopen through the library and compare the IDs, properties and typed
   root receipt widths with step 2.

All 12 datasets reopened with the expected contents. The IDs and local
values were unchanged and the typed root receipts still named the Pool
width. The scan counts exact bytes on fresh images, not selected payload
receipts or independent recovery routes. It cannot certify protection
after a member loss or distinguish stale copies after an overwrite.
