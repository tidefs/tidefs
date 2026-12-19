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

## Refuse invalid automatic creates before editing the parent

On Linux, use a disposable mount namespace with a private tmpfs at `/run`:

```sh
python3 validation/local-dataset-identity/check-automatic-create.py "$tidefsctl" "$scratch"
```

The fixture sends create requests directly to its local FUSE owner so the
CLI parser cannot mask the owner check. Invalid placement and a mismatched
name must leave the catalog, mount table, and parent paths unchanged. It
checks bare and `root/child` paths and verifies that a nonempty directory
still refuses a valid request without hiding its contents. Valid retries
return their exact IDs and mountpoints; read-only reimport must report the
same catalog and mountpoints. A detached create remains detached.

The owner uses the engine's create validation before preparing the path.
It releases the Pool writer before entering FUSE, syncs the required
parent directories, and still checks the catalog when publishing the
new entry. A later storage or mount failure can still leave prepared
paths; the preflight is not a transaction spanning FUSE and the catalog.

## Bound the wait for live property replies

On Linux, use a disposable mount namespace with a private tmpfs at `/run`:

```sh
python3 validation/local-dataset-identity/check-property-deadline.py "$tidefsctl" "$scratch"
```

The fixture temporarily stops its own FUSE owner. Live `get` and `list-props`
requests must time out before the owner resumes, identify the selected Pool,
and print no property values. It covers both text and JSON, including an
explicit-member Pool read. After resume, the same requests must return the
original properties. `pool set` must still wait for its receipt, then the
new value must read back normally. The deadline starts once connected; it
does not cancel owner work or govern offline inspection.

## Refuse equivalent paths to an occupied mountpoint

On Linux, use a disposable mount namespace with a private tmpfs at `/run`:

```sh
python3 validation/local-dataset-identity/check-mountpoint-spelling.py "$tidefsctl" "$scratch"
```

The fixture mounts an empty tmpfs at a path containing a space. The plain
path, a trailing slash, and an extra leading slash must all report that the
path is already mounted and leave the same tmpfs mount ID in place. The
fixture temporarily substitutes `/dev/null` for `/dev/fuse` inside its
namespace. A command that reaches FUSE startup fails differently. A
symlink still refuses as not a plain directory. Once vacant, the same
trailing-slash path mounts the expected dataset at the canonical path.

This is a preflight check, not an atomic reservation against unrelated
changes to the mount namespace.

## Refuse live dataset rename on a read-only Pool

On Linux, use a disposable mount namespace with a private tmpfs at `/run`:

```sh
python3 validation/local-dataset-identity/check-read-only-rename.py "$tidefsctl" "$scratch"
```

The fixture tries to rename a detached filesystem and a volume through the
mounted owner. Both explicit read-only import and the root filesystem's
`access.readonly` policy must report a read-only Pool before attempting
catalog publication. Missing and wrong-kind source diagnostics still take
precedence. Failed requests leave the catalog and the member image unchanged.
After writable import, both renames succeed with the same IDs. A fresh
read-only import verifies the new names and the original filesystem bytes.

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

**Create and edit pass on Linux.** At `d3e781a39` each width accepted ten
unsupported creates. At `b54acf643` the creates refused but four edits per
width still published. With the shared property publisher, the command
exited zero. All 20 creates and eight edits refused with unchanged hashes,
generation and capacity. All four omission controls succeeded. The first
flush after each refusal succeeded and the writes survived reopen.

When placement ships, replace the blanket refusal for supported inputs
with the bound policy and payload checks above.

## Edit placement after an ordinary create

The same command creates two more filesystems and two 1 MiB volumes on
each Pool with local sync and no placement. For each kind it tries to set
`layout.placement` to `single` on one dataset and `replicated=2` on the
other. It calls `LocalFileSystem::replace_dataset_properties` directly,
without `tidefsctl` or any caller cleanup.

Require an unsupported placement error. After refusal both the owner's
catalog and the committed snapshot must match the original bytes.
Member hashes, Pool generation and
reported capacity must also match. [Flush `held` immediately](#flush-before-any-other-publication).
Then stage another page. After the last edit the check publishes
`access.readonly=on` on `fs-omitted` and flushes the last page.
On reopen require that property and every pending write, no refused placement,
and the original IDs, typed roots and full metadata receipts for all eight
edited datasets.

**Before the fix:** with `db9c9c185` product code the combined check exited 1.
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

### Build without changing the lockfile

On Linux with Cargo 1.88.0, use a read-only checkout, cached dependencies
and a fresh external target directory. Build both consumers:

```sh
cargo build --frozen -p tidefs-local-filesystem --example placement_refusal
cargo build --frozen -p tidefsctl --bin tidefsctl --features block-volume
```

At `b6a5217e1` both builds exited 101. The [dependency check](../../crates/tidefs-local-filesystem/build.rs)
ran `cargo tree` without the outer build's lock constraint. On writable
sources it could reorder `rustix` before `rustls` in `Cargo.lock` for
`tidefs-delegation-rpc`. On a read-only mount the write failed.

With `cargo tree --locked` both builds passed with the original lockfile.
The compiled guard still refused a stale lockfile and, with the lockfile
updated in a disposable copy, a dependency on `tidefs-block-volume-adapter-core`.
The example itself exited 1 after verifying reopen on both widths. That
exit reports the [owner failures](#check-placement-at-the-owner), not a
build error.

## Flush before any other publication

The example now flushes the original `held` handle after **each** create
and edit, with no discard or intervening publication. Require the volume
root to advance, then dirty the next page. On reopen compare all 1 MiB:
4 KiB of `0x5a`, pages 1 through 16 each filled with its page number,
then zeros. On Linux with `ab1d0ca9d` product code, both widths passed the
data checks but the example exited 1. It still counted ten unexpected
creates and four unexpected edits per width. These were successful
publications, not tests of the missing refusal path.

**Why the order matters.** A separate library caller on the same build
compared five cases twice per width. Start each with fresh 64 MiB members,
the same 1 MiB `held` volume and an empty synced `/other`. For file cases
write 4 KiB of `0x35` to `/other` without syncing. Hold the first volume
page dirty. Start with no pending catalog transaction. All cases returned
`CatalogError::NotFound` for `absent` at Pool generation 3.

| Operation on `absent` | Before the first volume flush | Result on both widths |
| --- | --- | --- |
| `dataset_catalog().get_properties` | Nothing | Success |
| Same lookup, file case | `fsync_file("/other")` | Success |
| `dataset_catalog_mut()?.set_properties` | Discard the candidate | Success |
| Same setter | Nothing | Blocked twice. Discard, then success. |
| Same setter, file case | Nothing | Blocked twice. Sync `/other`, then success. |

Use `held`'s properties with `access.readonly=on` as the replacement
for the missing row. Compare both catalog encodings, generation, capacity,
member hashes and the reopen fence after the error and after each blocked
flush. All stayed unchanged. The error was `CorruptRoot("pending metadata
must publish before volume flush")`. The original handle still read the
dirty page. After the indicated recovery and successful flush, all 20
reopens returned the original catalog and exact file and volume contents.

This exercises the explicit staging API **without** its usual cleanup.
It does not show a live CLI failure or damaged media. To check the
diagnostic separately, simulate early unsupported errors on all reserved
inputs. This passed. Taking the mutable borrow and failing the missing-row
setter just before the last simulated edit refusal made the diagnostic
fail on the immediate flush. See the [owner rule](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#refuse-before-borrowing-a-mutable-catalog).

## Change read-only status on a row with placement text

**Before the fix on `17cea3238`.** Setting `access.readonly=on` changed
placement text that the command never mentioned. Both the offline and live
CLI dropped a bare `layout.placement` line and reduced conflicting values
to the last one. This happened on filesystems and volumes, on both Pool
widths. The original rows came from library creates, not CLI creates.

| Original `layout.placement` lines | After CLI `set` and reopen, excluding `access.readonly=on` | Direct catalog edit on fresh media | Placement left after that edit |
| --- | --- | --- | --- |
| Absent | Absent | Set read-only | Absent |
| `=single` | `=single` | Clear local override | Absent |
| `=replicated=2` | `=replicated=2` | Set `single` | `=single` |
| `=replicated=2` then `=single` | `=single` | Set read-only | `=single` |
| Key without `=` | Absent | Set read-only | Absent |
| Key followed by `=` | Empty value | Clear local override | Absent |

To repeat on Linux, use the same source revision for the library and CLI.
This run used Rust 1.88.0 dev builds with `tidefsctl/block-volume`, not an
installed release. The [lockfile reorder](#build-without-changing-the-lockfile)
also occurred here.

1. Use a fresh Pool for each route and width. Give each Pool two 128 MiB
   file members. Use `pool create --no-mount --file-devices` with
   `--redundancy single` or `--redundancy replicated=2`. Use the same test
   root key throughout. Create an 8 MiB control volume, then one filesystem
   and one 8 MiB volume per row through the [owner methods](../../crates/tidefs-local-filesystem/examples/placement_refusal.rs).
   Use `next_named_dataset_id`, default create flags, local sync and the
   original newline-terminated fields. Close and reopen.
2. Read `properties` from the [catalog rows](../../crates/tidefs-dataset-catalog/src/catalog_wire.rs)
   of the selected catalog's `encode()` result. Compare with the input
   bytes, then compare again after the edit and reopen. `get_properties`
   alone already hid the bare line and the first conflicting value **before**
   the edit. Record IDs, typed roots and complete root receipts too.
3. **Offline:** run `filesystem set POOL/NAME access.readonly=on` and
   `volume set POOL/NAME access.readonly=on` with `--devices` and both
   paths. **Live:** import in the foreground with a FUSE mount, issue the
   same commands without device arguments and export. Leave all child
   datasets detached. All 48 commands exited zero. Each Pool advanced
   from generation 14 to 26. Of 40 edits on rows containing placement,
   16 lost a line. The eight omission controls retained only the new field.
4. **Direct:** hold a 4 KiB write of `0x5a` at offset zero on the control
   volume. Apply the table's edits with `remove_local_override` or
   `set_local`, then `set_properties` and `persist_dataset_catalog` per
   row. All 24 edits published, including eight clears and four replacements.
   Staging left the committed catalog, generation and member hashes unchanged.
   Each publication selected the candidate, advanced one generation and
   changed both member hashes. Flushing the held write advanced each Pool
   to generation 27. Its bytes matched after reopen.

Across all six Pools the 72 edited datasets kept their IDs, typed roots
and root receipts. This tests catalog publication, not a change to actual
payload protection. Require [refusal on the original row](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#keep-generic-property-edits-out-of-placement)
for all 60 edits involving unbound placement. Keep the 12 clean controls.

**Retest with the shared publisher.** Use the old library only to seed
and inspect the rows. The current create path refuses these inputs. Use
the new CLI for all edits. On Linux, across both widths, the live FUSE
owner and offline CLI refused all 40 edits to rows containing placement.
Both member hashes stayed unchanged at each refusal. All eight clean
controls published. Repeating each control changed neither member. Each
Pool advanced from generation 14 to 16. After export and reopen all IDs,
typed roots, receipts and refused rows matched their original values.

Also pass the single argument `compression.algorithm=off` followed by a
literal newline and `layout.placement=single` **in the same argument**
on each clean control. All eight calls refused with unchanged members.
The catalog test `property_edit_checks_original_and_replacement_before_publication`
covers clears and whole-row replacement. The 24 direct calls against the
older media above are historical, not part of this CLI retest.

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

### Which payload does the receipt protect?

**A valid receipt can still describe the previous page.** On `17cfae158`
the one-copy Pool placed the first `fsone` page on member 1 (receipt
generation 4,137) and its replacement on member 0 (12,317). After export,
both keys still had readable payloads and matching receipts. Only the new
page came back through FUSE. Counting the union of targets would report
two members for a file with one copy of each version.

Repeat the [two-Pool comparison](#where-mounted-writes-landed-after-owner-creation)
with two writes to offset zero. Use the same library setup, not the CLI,
to supply the unsupported property. This run used Linux `7.0.0-44-generic`,
libfuse 3.17.4 and a Rust 1.88 dev build of `tidefsctl` with `block-volume`
and the [lockfile reorder](#build-without-changing-the-lockfile).

1. Name the filesystems `fsomit`, `fsone`, `fstwo` and the volumes
   `volomit`, `volone`, `voltwo`. Use 4,096 bytes of SHAKE256 over `old:`
   or `new:` followed by the dataset name. Check that neither version
   occurs on either image before writing. Sync the volume and then the
   file for each pair. Detach, unmount and export.
2. With the owner stopped, find each version on each member at most once.
   Step back 44 bytes for file chunks and zero for volume pages. Check
   `VLOSREC1`, byte 15 zero and the exact payload length in the preceding
   96-byte header. Take bytes `[56,88)` as the key. Require different
   keys for all versions and identical key and payload across replicas.
3. Reopen through the library. For each key compare the [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
   `placement_receipt_for_key` result for Data with the key, whole payload
   length, BLAKE3 digest and member indices. Require the exact receipt and
   payload again from `get_with_current_receipt` for one copy, or
   `read_current_mirror_copies` for two. Compare dataset IDs, local values
   and typed root widths with the create results. Close the owner.
4. Import afresh, read the whole file and 8 MiB volume including its zero
   tail, then export. Repeat for `new:` without truncating the file. Check
   the old keys again at step 3. Record any retirement separately.

| Pool | Keys after first write | Old keys still readable after overwrite | New keys readable | Targets per key, both versions |
| --- | ---: | ---: | ---: | ---: |
| `single` | 6 | 6 | 6 | 1 |
| `replicated=2` | 6 | 6 | 6 | 2 |

All 12 datasets returned the expected bytes after each import. Both
conflicting settings still followed the Pool. The checks above start
from distinct test bytes, not a walk from the selected root. They neither
require old objects to survive nor establish why they remained readable.
For acceptance, [start at the selected reference](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#report-what-scrub-actually-checked)
and test equal bytes under different keys too.

## Clone admission under a parent with placement text

On Linux `7.0.0-44-generic`, build `tidefsctl` at `905054798` with
`tidefsctl/block-volume` (Rust 1.88 dev build). Use two fresh 128 MiB
files per Pool. Repeat each route with `single` and `replicated=2`.
Use the [library setup](#edit-placement-after-an-ordinary-create) from
the same revision. The CLI did **not** set the unsupported properties.

Create an 8 MiB local-sync volume `src` and three filesystem parents
`clean`, `one` and `two`. Flush `A` across the first 4 KiB, take `src@base`,
reopen the volume handle and flush `B` over that page. Keep `clean`
unchanged. Set `layout.placement=single` on `one` and `replicated=2` on
`two` through the catalog, publishing each edit. Close and reopen. The
Pool generation advanced from 8 to 10. The five IDs and typed roots did
not change.

**Direct owner.** Before the edits call `check_volume_clone_creation` for
`copy` under each parent. After reopen take fresh admissions for `fresh`
under each. Use `create_admitted_volume_clone` for both. All six clones
per Pool published and reopened, including four under parents with text.
This forces a change between library calls. It does not show that a
competing writer can enter the offline CLI's import claim.

**CLI.** Run `snapshot clone create POOL/PARENT/copy POOL/src@base`
for all three parents. Use explicit `--devices` offline or import with
foreground FUSE and omit the devices. All four runs reached generation
13. All 12 clones read `A`, not the source's later `B`, and retained the
expected snapshot lineage. Attach each through ublk. Write and sync the
first 4,096 bytes of SHAKE256 over `measure:PARENT/copy` at offset 4,096.
Detach, export, import and read all 8 MiB of the source and each clone.
All bytes matched. Each page was absent from both images before writing
and appeared on one member with `single` or both with `replicated=2`.
The offsets stayed unchanged through the final export at generation 16.

The clone rows contained no local placement value, and the generic
inheritance query returned none. Typed root receipts named the Pool width.
The byte search did not verify selected payload receipts or loss tolerance.
The required refusal and typed cutover are specified in
[Bind a clone to the destination parent's placement decision](../../docs/POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#bind-a-clone-to-the-destination-parents-placement-decision).

**Retest with the common parent check.** Use the old library only to seed
and inspect the five objects above. With the new CLI, repeat both widths
and both live and offline routes. Under `one`, `two`, then `clean`, run:

```sh
tidefsctl snapshot clone create "$pool/$parent/clone" "$pool/src@base"
tidefsctl filesystem create "$pool/$parent/file" --no-mount
tidefsctl volume create "$pool/$parent/vol" --size 8MiB
```

Append `--devices` and both paths offline. On Linux all 24 calls under
`one` and `two` exited 1 naming unsupported `layout.placement`. SHA-256
of each member matched before and after each refusal. All 12 calls under
`clean` succeeded. Each Pool advanced from generation 10 to 13.

Through ublk, check the entire 8 MiB clone before and after syncing the
second page as above, this time using `measure:clean/clone`. Export and
reimport. At generation 14 all four runs returned the exact clone and
source bytes, including `A` versus `B` on the first page. The five original
IDs, typed roots and root receipts still matched. The Pool runtime test
`creation_parent_rechecks_original_bytes_even_with_the_same_identity`
also exercises a retained admission, immediate flush and reopen. These
checks establish refusal, not dataset-specific mirroring.

## Space after destroy

On a disposable Linux host with FUSE and an installed `tidefsctl`, run:

```sh
python3 validation/local-dataset-identity/destroy-reuse.py "$CLI" "$SCRATCH"
```

The test uses two 128 MiB regular-file Pools. It syncs the same 16 MiB payload
in a named filesystem, then either keeps it or destroys it and recreates its
name. Both arms sync a witness in the new filesystem. After export and cold
reopen, the test fills the root filesystem to `ENOSPC` and counts only files
that completed `fsync`. The destroy arm must accept at least 8 MiB more than
the keep arm, with the control file and the new filesystem's witness intact.
`statvfs` values are diagnostic. The current carrier fails the capacity check.

Use `--owner-loss` to kill both import owners with `SIGKILL` after their new
witnesses are synced and unmounted. The test detaches the dead FUSE mounts
and reimports without exporting or repairing the Pools. Use `--idle-seconds`
to give both arms the same wait before the fill (default: 3). The test
retries only the explicit owner-busy refusal before filesystem unmount
starts, and reports any retries. It does not inject a selector or power cut.

To measure the foreground cost during this window, add `--foreground-syncs
120 --idle-seconds 30`. Instead of waiting idle, each arm creates and syncs
120 distinct 4 KiB files on the root filesystem, paced at four per second.
The script records each create/write/fsync/close duration in `foreground.json`
and verifies all foreground files again after the refill. Use
`--destroy-first` to reverse the arm order. The capacity gate still applies
only to the subsequent refill, not to the paced writes.

The unmodified `c0d611e012` CLI on Linux `6.8.0-147-generic` synced
87 MiB in every arm in two `--owner-loss --idle-seconds 30
--foreground-syncs 120` pairs, one in each order. All 120 foreground
syncs completed in each arm, and the control, replacement, and foreground
files matched after refill.

| First arm | Keep / destroy refill (MiB) | Keep / destroy p95 (ms) |
| --- | ---: | ---: |
| Keep | 87 / 87 | 406.467 / 367.758 |
| Destroy | 87 / 87 | 490.725 / 576.529 |

The stock path still misses the 8 MiB gate. The large timing variation
does not establish a latency baseline for the opt-in worker below.

After the singleton unlink consolidation landed, `0287bbf9e6` still
synced 98 MiB in every keep and destroy arm on Linux. Both pairs used
`--owner-loss --idle-seconds 10`, one with `--destroy-first`. The control
and same-name successor were exact after the fill. The test did not pace
foreground writes and does not update the earlier latency comparison.
CLI SHA-256: `0d3fc21a293fb647836bc56aa59d543e49799f352420b1aad9e14b98daea4d30`.

### Bounded discovery outside the owner lock

The private LZ4 regression (`92c3f23b18`, `55bb73145f`) wrote three
direct compressed chunks with their matching encoded checksums and receipt
generations in a signed inline descriptor. The previous worker selected
none. After the change, the mounted-owner test retired the two unchanged
pairs after writable reopen and kept the byte-identical newer receipt.
A second reopen verified both retirements and kept the retired root,
descriptor and unrelated control. The plain-chunk and stale-descriptor
tests also passed. This did not measure mounted refill or establish
ownership of writes outside the signed descriptor.

The private inline-size trial (`7c5d50d589`, `ea240b69d4`) used a 257-chunk
file on a 128 MiB regular member. The original worker selected no plan;
the candidate retired the 256 unchanged pairs, preserving the
byte-identical replacement receipt, retired root, descriptor and control
after cold reopen. All four focused worker tests passed. The larger
fixture's plan turn took 205 ms. This is one file-backed timing, not
mounted foreground p95 or evidence of reusable bytes. Paged manifests
remain outside the trial.

At private revisions `97e83ea5e4` and `7c04787607`, a file-backed Pool Runtime
test confirmed that a successor cannot replace a partial plan before its
drain is selected. One reopen resumed the old cursor after exact deletion;
the next saw a drained partial plan and kept discovery pending. Replaying
the same plan or using a different retired-root digest did not append.
After losing the next selection's completion acknowledgement, the live
owner stopped mutating. Cold reopen found the new plan at offset zero
with its subject still intact, drained it, and preserved the retired root
and sibling receipt on a final reopen. The test supplies both batches
directly. It does not show scheduler progress, bound scan retries, or
measure physical reuse.

The private worker at `b4a6e318f5` rediscovered work after each selected
partial plan drained. On the same 257-chunk fixture, both modes retired the
256 unchanged pairs, retained the newer receipt, and preserved the retired
root, descriptor and control after cold reopen. A separate batched run
reopened after two entries drained, resumed the selected plan, and reached
the same result. Early reuse was disabled in both modes.

| Run order | Single / batched plan publications | Longest plan turn (ms) | Total plan time (ms) |
| --- | ---: | ---: | ---: |
| Single first | 1 / 8 | 149.210 / 158.300 | 149.210 / 286.646 |
| Batched first | 1 / 8 | 19.288 / 147.708 | 19.288 / 331.344 |

Both modes made 18 cursor publications per run; only batching added plan
publications. The measured check count rose from 267 to 1,247 and worker
turns from 213 to 415 in each pair. A check can skip an absent pair without
reading it; the counts are not member I/O totals. This comparison drove
the worker on regular files, without foreground load or a refill phase.
It does not qualify batching for the mounted gate.

The private paged worker (`7a59e4a326`, `6073fe4ea7`) used a file-backed
singleton with 6,100 directories and three direct data chunks. The worker
authenticated all five pages in separate detached turns and selected one
three-subject plan. Cold reopen found both slots of each subject absent
and preserved the retired root, descriptor, final page and control file.
A changed final-page body passed directly to the transcript checker was
rejected before any subject was nominated. In a separate run, a real
byte-identical page receipt renewal after detached discovery made plan
selection refuse without moving the append frontier; all three subjects
remained present. Five focused tests and the separate renewal run passed.

At private revision `5b2eacf239`, a disposable fixture instead contained a
wrong final page on disk. A retaining inventory left the wrong page and
its valid receipt as the only indexed pair. After cold reopen, the real
worker read that page and rejected the signed transcript, without selecting
a plan or changing the append frontier, inventory epoch, or Pool-root
generation. The wrong page, all three candidate pairs, the retired root
and the control remained intact. The fresh, unmodified control still
retired exactly the three chunks. Neither run mounted FUSE or measured
refill.

The private queued-unlink trial at `54af8a4c5a` used the ordinary named
filesystem write, sync, and unlink paths. The selected queue nominated the
adjacent signed predecessor; the final manifest no longer named its three
chunks. With the trial disabled, both original pairs and a byte-identical
reissue stayed present. With it enabled, three cold runs retired the two
unchanged pairs and preserved the newer receipt even though it was the
only indexed version. Each run refused its first capture after ordinary
maintenance changed a witness, then selected a fresh two-subject plan.
Final reopen preserved the selected index, both roots, the historical
descriptor, and the control. This is a bounded test of one predecessor,
not evidence of queue completion or of reusable space.

At private revision `a9a9d07f9e`, renewing a selected queue page with
identical bytes after discovery refused plan selection without advancing
the append frontier beyond the fixture rewrite. Cold reopen preserved the
queue index, the renewed page and receipt, all three chunk pairs, and the
control. A separate run dropped the owner without writable teardown after
the first selected retirement step. Cold reopen resumed at offset one,
retired only the second exact pair, and preserved the newer same-byte
receipt. Neither cut released the retained queue or envelopes.

The private exact-edge trial at `72102f1102` selected the displaced root's
identity with the unlink's successor and paged queue. Pool Runtime refused
either wrong endpoint and refused an edge on a queue-only update, without
advancing the append frontier. The selected index and successor matched on
reopen. The cold filesystem worker read one predecessor per capture,
retired two exact pairs, and preserved the sole newer same-byte receipt.
Stale queue-page refusal and cold cursor replay also passed with this
index format. This trial did not measure mounted refill or qualify older
writer compatibility.

At private revision `ca0f30e665`, an injected prepublication failure during
the named filesystem's unlink checkpoint preserved the old root and
byte-exact queue on read-only reopen. An injected error acknowledging the
written root fenced further writes. In that run, read-only reopen found
the successor and its matching queue edge. The removed file's descriptor
was still named by the old manifest in the first case and was queued, not
named by the successor manifest, in the second. Its exact receipt and the
sibling file survived both cuts. These are publication fault tests, not
physical power-loss tests.

At private revision `dbda26f11a`, one ordinary file creation and sync after
unlink selected a new predecessor edge. All three original payload and
receipt pairs and their extent decrement rows survived. After destroy and
cold reopen, the worker authenticated the new edge's source but nominated
zero subjects. Final reopen preserved all three exact pairs and rows. The
immediate-destroy control still retired two original pairs and preserved
the byte-identical newer receipt. A single edge is not sufficient coverage
for queued debt that survives later checkpoints.

At private revision `1e85ff043f`, that later checkpoint carried three
exact chunk certificates unchanged in the selected queue index. After
destroy and cold reopen, the worker retired the two unchanged pairs
without reading a historical root. It preserved the third pair, which
had been reissued with identical bytes and a newer receipt. Seven
retirement tests and nine queue persistence tests passed with the trial
disabled. The trial does not qualify the new index format for older
writers or measure mounted refill.

At private revision `a12112acc8`, two queue-only publications removed and
then re-added the same extent decrement without changing the filesystem
root. The re-added row did not recover its old certificate. After destroy
and cold reopen, the worker retired only the continuously certified,
unchanged pair. The re-added row and its exact pair survived, as did the
byte-identical newer receipt. In a separate run, renewing a selected
queue page after discovery prevented plan selection; cold reopen
preserved all three pairs.

At private revision `08ff9fc380`, focused tests rejected a certificate
from another dataset and a correctly stamped certificate with the wrong
chunk key. Queue discovery excluded keys still named by the signed root,
non-unit decrements, positive rows, and metadata rows. In a separate
on-disk test, rewriting the selected index with identical bytes and a
new receipt after discovery prevented plan selection. Cold reopen
preserved the selected index, its newer receipt, and all three chunk
pairs. The page-rewrite refusal and delayed-destroy control still passed.

At private revision `cc2a9641ce`, both queue-maintenance entry points
rejected reuse of the exact prior index after a queue-only publication
removed one certificate. Neither rejection advanced the append frontier
or changed the selected index. Normal re-add without the old certificate
still succeeded. Cold destroy retired only the continuously certified,
unchanged pair and preserved the two others. This tests maintenance,
not certificate issuance by a semantic checkpoint writer.

The private `013bc3513e` build priced ordinary named-filesystem unlink
and sync on Linux. For each file size, six pairs started from synced,
byte-identical copies of a 128 MiB member, with the arm order alternating.
Each pair began at the same append credit and next record. Neither arm
changed the inventory epoch. Read-only reopen verified the selected root,
queue index and pages, and sibling file.

| Certified chunks | Selected index bytes, off / on | Append credit spent, off / on | Raw records added in either arm | Median paired sync change |
| ---: | ---: | ---: | ---: | ---: |
| 3 | 620 / 946 | 8,494 / 8,820 bytes | 41 | +4.47 ms |
| 96 | 3,068 / 13,438 | 67,990 / 78,360 bytes | 189 | +7.67 ms |

All pairs paid exactly the added index bytes. Each issuance read one
descriptor, with read charges of 1,382 and 5,102 bytes, respectively. The
issuance code took 64–140 µs for three chunks and 391–444 µs for 96.
Paired sync changes ranged from −38.24 to +221.68 ms and from −38.25 to
+109.50 ms, respectively. The small test prices the write footprint; it
does not establish latency neutrality or measure mounted refill.

The private `717a0886cb` pressure test started each arm from a synced copy
of the same filled 128 MiB member, with about 9.77 MiB of raw append credit
on open. Ordinary unlink sync removed both raw slots for all 96 chunk
pairs in both arms, before destroy. The enabled arm issued 96 certificates
during unlink, but no certificates remained selected after the unrelated
sync. The detached worker had nothing to retire. Both arm orders synced
and verified 3.75 MiB of refill after reopen, for zero gain. The enabled
arm started refill with 10,370 fewer bytes of append credit. This Linux
library fixture did not mount FUSE or measure concurrent foreground latency.

At private revision `1321e0519e`, the same pressure member was tested
without unlinking the named filesystem's file. All 96 pairs survived
destroy and cold reopen. The active worker retired all 96 in six steps;
the paused control verified the candidates but preserved all 96. The
completed reuse offer returned zero and left append credit unchanged.
In both arm orders the active worker synced 3.8125 MiB of refill versus
3.6875 MiB in the control, a gain of 128 KiB for 12 MiB of retired payload.
Final reopen verified the pairs, retained root and queue index, refill,
and sibling file. This library test did not mount FUSE or measure
concurrent foreground latency.

The private `c748b8369b` diagnostic reproduced the same refill results.
In both orders the completed offer passed admission and reached window
planning. The candidate window was 14,082,048 bytes with no relocation,
below the current 14,229,906-byte window. The planner refused to shrink
it and did not select a new inventory. Retiring the exact pairs did not
make an equivalent amount of append space available on this member.

The private `78888d5a74` CLI ran the same owner-loss fixture on Linux
`6.8.0-147-generic`, with a fresh 128 MiB regular-file member in each arm.
The root control, the new dataset's witness, and all paced files matched
after refill. The keep arm also verified the old payload after reopen.

| Window | First arm | Keep / destroy refill (MiB) | Keep / destroy foreground p95 (ms) |
| --- | --- | ---: | ---: |
| 30 s, 120 paced syncs | Keep | 87 / 87 | 108.398 / 137.156 |
| 30 s, 120 paced syncs | Destroy | 87 / 87 | 177.184 / 146.591 |
| 30 s idle | Keep | 98 / 98 | — |
| 110 s idle | Destroy | 98 / 109 | — |

The 30-second trials missed the 8 MiB gate; the 110-second trial is a
positive reuse control, not a pass at the target. The two paced p95
differences went in opposite directions and do not establish latency
equivalence. The mount reported that read-cache retention was unavailable
in the private runtime directory. There was no selection or power cut.
CLI SHA-256: `040df81966c0f850bc40e66afebc7272f0ef9fd7cbfbdc5f76a62ebf2c780655`.

The follow-up `d1530d16d9` quotes up to eight consecutive chunk rows and
1 MiB of framed reads per turn. It used the same fixture, kernel, and
private runtime directory. The control, successor and paced files again
matched after refill.

| Window | First arm | Keep / destroy refill (MiB) | Keep / destroy foreground p95 (ms) |
| --- | --- | ---: | ---: |
| 30 s, 120 paced syncs | Keep | 87 / 101 | 174.782 / 162.401 |
| 30 s, 120 paced syncs | Destroy | 87 / 87 | 148.584 / 245.453 |
| 30 s idle | Keep | 98 / 109 | — |

Batching moved the idle reuse result into the 30-second window, but the
paced capacity gate still failed in one order. The p95 differences do not
establish a repeatable regression or equivalence. The worker remains
private. CLI SHA-256: `3dab305d4c4420265b4cd068d36a6108e5f24e97880384545303907452234622`.

The private timing build `94d1ce598c` logged discovery, handoff and
checkpoint events. The fixture at `de91699e0b` timestamped the pacing
window and each successful refill sync on the same host clock. Both
paced owner-loss pairs passed capacity in this diagnostic run:

| First arm | Keep / destroy refill (MiB) | Keep / destroy p95 (ms) | Plan selected | Chunks retired before refill |
| --- | ---: | ---: | ---: | ---: |
| Destroy | 87 / 103 | 145.750 / 152.560 | 18.489 s | 128 / 128 |
| Keep | 87 / 97 | 200.961 / 192.243 | 23.451 s | 80 / 128 |

Times are relative to the start of the paced window. Discovery took 22
read turns per destroy arm, but read and verification time summed to only
168 and 135 ms respectively. The eight successful cursor batches in the
first pair took 483 ms in total, excluding waits between turns. Each
successful cursor batch reduced immediate append credit by 30,622 bytes.
The first observed maintenance checkpoint was during refill, at 50.980
and 52.850 s, before each destroy arm synced its 88th MiB. This orders the
events; it does not isolate which checkpoint made the space reusable.
The control, successor and paced files stayed exact. The extra logging
and the earlier failing paced pair rule out using this run as release
qualification.
CLI SHA-256: `60dec91d1c8a22e1fa30bd54b59d43c9b01177481c326aa70d3ca6db117c5cd7`.

The private `e53806fd1d` worker offered a retaining checkpoint after the
last cursor batch. It used the same timed fixture and Linux guest:

| Window | First arm | Keep / destroy refill (MiB) | Keep / destroy p95 (ms) | Chunks retired before refill |
| --- | --- | ---: | ---: | ---: |
| 30 s, 120 paced syncs | Destroy | 87 / 87 | 125.655 / 162.994 | 32 / 128 |
| 30 s, 120 paced syncs | Keep | 87 / 87 | 135.800 / 179.758 | 16 / 128 |
| 30 s idle | Keep | 98 / 112 | — | 128 / 128 |

At idle, the checkpoint took 30.5 ms at 19.8 s into the window and raised
append credit from 112,064,986 to 129,163,699 bytes before refill. A second
ACTIVE import of a copy of that member read the control, the 112th synced
MiB, and the same-named successor's witness exactly. During that check
the worker did not repeat the cursor or the reuse offer. Neither paced
arm finished retirement or reached the offer before `ENOSPC`, so its
higher p95 cannot be attributed to the checkpoint. The paced gate remains
unmet. CLI SHA-256: `3d6c39ebf9078c32dec68df9a0815f685d0afa2a7538ea670c1a4b7d21aedde0`.

The private continuation build at `1139d8bba6` gave ordinary reclaim a
turn between successful retirement batches without backing off for an
empty yield. Both paced pairs completed all 128 chunks before refill:

| First arm | Keep / destroy refill (MiB) | Keep / destroy p95 (ms) | Reuse checkpoint time (ms) |
| --- | ---: | ---: | ---: |
| Destroy | 87 / 106 | 131.428 / 190.764 | 583.586 |
| Keep | 87 / 106 | 132.864 / 156.442 | 405.638 |

The reuse checkpoint raised append credit by about 16 MiB in each destroy
arm, and the control, successor and paced files stayed exact. The capacity
gate passed in both orders, but p95 was higher in both. The traces show
both the cursor batches and the retaining checkpoint holding the owner;
this comparison does not isolate their separate latency effects. Do not
enable the continuation on this evidence.
CLI SHA-256: `4cc30327ce5d841a2b3cfc48f190d29ba66ece64666712efc01c31adab83b4a9`.

The private `5bcb291337` build withheld the early reuse offer in both
arms, leaving the retirement continuation and ordinary pressure handling
unchanged. No early offer occurred in either pair. The control, successor,
and paced files stayed exact.

| First arm | Keep / destroy refill (MiB) | Keep / destroy p95 (ms) | Chunks retired before refill |
| --- | ---: | ---: | ---: |
| Destroy | 87 / 97 | 133.674 / 187.696 | 32 / 128 |
| Keep | 87 / 103 | 140.934 / 213.606 | 128 / 128 |

Both pairs still cleared the capacity threshold. The first observed
maintenance checkpoints were during refill, after the foreground samples
had been taken. The destroy-first plan was not selected until 29.396 s
into the pacing window; the keep-first plan was selected at 9.479 s.
Only two cursor batches fit before refill in the first pair and eight
fit in the second. The early checkpoint is not necessary for either the
capacity gain or the observed p95 increase. This does not isolate the
cost of discovery from that of the cursor batches.
CLI SHA-256: `5c339b020b658a898ae34950f0ff1b73d410c0cc3e7e18dcd9bc0ada2dd196b8`.

The private capture-only control at `2d7256425f` used the same paced
fixture. It verified all 128 candidates once per destroy arm, then
stopped before writing a plan. Neither arm selected a retirement cursor
or made an early reuse offer. The control, successor and paced files
stayed exact.

| First arm | Keep / destroy refill (MiB) | Keep / destroy p95 (ms) | Capture completed |
| --- | ---: | ---: | ---: |
| Destroy | 87 / 87 | 208.792 / 154.408 | 22.433 s |
| Keep | 87 / 87 | 211.208 / 139.278 | 18.863 s |

Read and verification time summed to 149 and 226 ms respectively across
22 detached turns. Capture alone did not reproduce the p95 increase or
the refill gain. Keep p95 also varied between runs, so these independent
pairs do not quantify the latency added by any one retirement write or
barrier.
CLI SHA-256: `e2bcff95bab2c46777328fee1be4b0395719979ec7298367e9027dbd9a5fb15c`.

The private `cdbb8420d0` build timed the retirement phases with the early
reuse offer disabled. The destroy-first arm never selected a plan; it
tied keep at 87 MiB and its foreground p95 was 184.955 ms versus
118.358 ms for keep. In the reverse order, destroy synced 103 MiB versus
87 MiB and had p95 of 191.956 ms versus 144.003 ms.

In the keep-first pair, plan selection took 12.8 ms. Six 16-chunk batches
selected before refill. They spent 87.1 ms verifying pairs and assembling
the handoff, 175.2 ms across 18 handoff sync calls, and 94.4 ms publishing
the six successor cursors. The timings are sums across batches, not one
continuous pause. One commit sync alone took 85.0 ms; the median for that
phase was 4.7 ms. Two more batches finished during refill. Both pairs
preserved the control, successor and paced files.

These observations put a cost on the durability boundaries. They do not
assign the foreground p95 difference to those boundaries: p95 also rose
in the arm that did not publish a plan or cursor.
CLI SHA-256: `e50cc5bec0f8888f575984ddc58857e61feac08cd96181b97e9950cd743248f1`.

The private split-pair test at `d14db1c25a` wrote and verified a real raw
retirement record for one slot, without a Prepared or Committed handoff.
It reopened with the payload missing, the receipt missing, or the payload
missing and its surviving receipt reissued with identical bytes. In all
three cases the strict read refused the incomplete pair, and exact
retirement refused without advancing the member frontier. The surviving
slot and unrelated sibling remained exact. This models durable split
prefixes; it is not a torn-write test.

At `79778f124a`, the same three split fixtures selected a retaining
inventory without nominating either slot for deletion. After another
cold open, the missing slot had neither birth history nor its prior
retirement witness. The surviving slot retained its exact sequence and
bytes, and the canonical root and unrelated sibling retained their exact
payloads and receipts. Strict retirement still refused without advancing
the member frontier. First-reopen retirement evidence is therefore not
a durable retry witness across inventory selection.

At `cbeedcb2fd`, a separate fault failed Runtime completion after the
cursor selector I/O. The old owner reported an uncertain outcome and
could not append again. Cold reopen found the advanced cursor, the
subject absent, and the retired root and sibling exact. The existing
delete-before-selection test verified the opposite boundary: reopen
found the old cursor and advanced it once. Neither test removes any
handoff barrier.

At private revision `afc5a8ab70`, the existing inventory planner and
selector omitted 16 exact 128 KiB pairs together on a file-backed 16 MiB
singleton. The 402-byte inventory raised reported append credit from
13,601,770 to 15,700,403 bytes without advancing the record frontier.
With the staged successor intact and no successor appends, the test
recreated three selector states on the same image. Both old copies or a
torn first copy reopened with all 16 exact pairs. One valid newer copy
reopened with both slots absent for every pair. The canonical and sibling
pairs remained exact. A second test refused a byte-identical receipt
reissue without moving the frontier or selectors.

These are Pool-level recovery checks. They use a stand-in canonical body,
not a selected filesystem plan, and recreate the selector bytes rather
than injecting a live write fault. They do not measure near-full admission
or foreground latency, and they did not change the mounted worker.

At private revision `0a635b8a7b`, a real selected filesystem plan refused
the inventory with a tiny pair alone, and again with a requested protected
balance larger than the available successor window. Both refusals left the
member byte-for-byte unchanged. With a previously retired 2 MiB trailing
scratch pair, the 1,328-byte inventory selected while pricing the successor
cursor and protecting 4,813 bytes of append credit. Cold reopen found the
old cursor and both subject slots absent. The ordinary resume path advanced
the cursor once without selecting another inventory. A second cold open
did not append; the retired root, sibling receipt and retained filesystem
with its 4 KiB grant remained exact. The scratch space makes this a recovery
test, not evidence of refill gain attributable to destroy.

At private revision `765de48eb2`, both paths advanced the same 16 rows
from offset 96 on SHA-256-matched copies of a 128 MiB mounted destroy
fixture after refill pressure. From 561,264 bytes of append credit, the
handoff left 530,642 bytes and the 200,087-byte inventory left 1,743,509
bytes, including the cursor publication. Cold inspection found the
retired root intact and both slots absent for every advanced row. The
original image's hash was unchanged.

Reversing the order reproduced the byte counts. Inventory plus cursor
took 74 ms and 747 ms, versus 628 ms and 602 ms for handoff plus cursor,
respectively. This is one saved layout, with no held grants and no
foreground writer during the replay. It shows fit and increased append
credit for that layout, not a repeatable timing advantage or a mounted
refill result.

The opt-in mounted build at `99795463ea` tried to leave one inventory
attempt per imported plan, gated by existing file-retirement pressure.
With early reuse disabled and 120 paced foreground syncs, it made no
inventory attempt in either order. Destroy-first completed 21 discovery
read turns but selected no plan; both arms refilled 87 MiB. Keep-first
selected at 15.470 s and finished all 128 subjects through ordinary
handoff by 23.473 s. Its first maintenance checkpoint was at 51.367 s,
during refill. Keep and destroy refilled 87 and 103 MiB, respectively.
Keep/destroy foreground p95 was 161.029/141.503 ms in the first pair and
182.001/147.890 ms in the reverse. All arms preserved their control,
successor and paced files. These are scheduling observations, not results
for whole-pair inventory selection; the next comparison needs the same
pending prefix at pressure in both modes.

The matched mounted replay started both paths from SHA-256-identical
copies of the saved 128 MiB image, with cursor 96/128 and 561,264 bytes of
append credit. It used the same `99795463ea` CLI, disabled early reuse in
both modes, paced twelve 4 KiB file syncs, then refilled with 64 KiB files
until `ENOSPC`. All twelve syncs succeeded in each run. Cold read-only
mounts verified the existing control and refill witness and every new
synced file without changing the copies. All writable mounts preserved
the same-name successor witness. The source image's hash was unchanged.

| Run order | Handoff / inventory refill (MiB) | Handoff / inventory paced p95 (ms) | Handoff / inventory first cursor step (ms) |
| --- | ---: | ---: | ---: |
| Inventory first | 3.375 / 2.500 | 1,739 / 926 | 820 / 922 |
| Handoff first | 2.750 / 3.000 | 988 / 915 | 1,042 / 1,419 |

The first inventory step advanced 16 entries and left 1,743,509 bytes of
credit in both runs; the first handoff step left 530,642 bytes. Each mode
completed the final 16 entries in only one order, and ordinary maintenance
continued in all four runs. For twelve samples the reported p95 is the
maximum. This stress replay tests one nearly exhausted layout, not the
120-sync product gate. The repeatable immediate credit gain did not produce
a repeatable refill gain or a shorter first cursor step. Do not replace the
ordinary handoff with this inventory path.

A follow-up at private revision `6076eeeb67` ran the ordinary handoff in
both arms, varying only whether the copied member was fsynced before
import. All runs started at offset 96 with 561,264 bytes of append credit.

| Run order | Fresh / pre-synced first retirement sync (ms) | Fresh / pre-synced first cursor step (ms) | Fresh / pre-synced paced p95 (ms) | Fresh / pre-synced refill (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Fresh first | 786 / 3 | 958 / 46 | 1,001 / 1,080 | 5.125 / 3.375 |
| Pre-synced first | 996 / 5 | 1,044 / 49 | 1,148 / 935 | 3.313 / 2.813 |

The setup fsync took 1.63 and 1.09 seconds. The first cursor step completed
before mount detection in all four runs. The first foreground file was the
slowest of twelve in every run; its measured interval did not overlap any
timed retirement or maintenance checkpoint. Pre-syncing the copy removes
a fixture-dependent cost from the first retirement measurement, but does
not remove the foreground tail or improve refill. Cold read-only checks
and the same-name successor witness passed in every run. Use pre-synced
copies in subsequent matched replays; this is not the 120-sync gate.

On pre-synced copies of the same image, the existing capture-only control
left the selected destroy cursor pending while ordinary maintenance kept
running. Handoff finished the last 32 subjects in both orders; neither
paused run selected a cursor step. The first file was still the slowest of
twelve in all four runs. Timing its individual operations put most of the
delay in `fsync`, including with retirement paused.

| Run order | Handoff / paused first `fsync` (ms) | Handoff / paused paced p95 (ms) | Handoff / paused refill (MiB) |
| --- | ---: | ---: | ---: |
| Handoff first | 898 / 848 | 980 / 884 | 2.813 / 2.625 |
| Paused first | 822 / 807 | 839 / 905 | 3.250 / 1.875 |

All twelve foreground files synced in each run, the same-name successor
stayed exact, and cold read-only reopen verified the control and the newly
synced files without changing the copies. This identifies the foreground
operation, not the cause inside `fsync`. Neither the small refill gains nor
the mixed latency results qualify the 120-sync product gate.

### Buffered payload custody through FUSE

The private `7a24613977` CLI ran on Linux `6.8.0-147-generic` with the
ordinary 128 MiB member, `--owner-loss`, and 120 root file syncs paced over
30 seconds. Both arms seeded the same 16 MiB victim with metadata custody
on. In a separate import, a 4 KiB `pwrite` straddled the first two 128 KiB
chunks and `fsync` selected the new bytes. The paired control used the same
binary and worker but left payload tagging off. That switch was used only
in the import that performed the overwrite, not during destroy or refill.

A read-only reopen before destroy checked the selected descriptor and both
changed chunk receipts against the exact dataset, inode, and data version.
All three carried the same write-attempt owner when enabled and none was
owned in the control. Neither arm had pending custody or a selected raw
intent. The keep arm, replacement, root control, and all 120 foreground
files matched after refill in every pair.

| Payload custody | First arm | Keep / destroy refill (MiB) | Keep / destroy foreground p95 (ms) |
| --- | --- | ---: | ---: |
| Off | Keep | 87 / 103 | 176.680 / 151.919 |
| On | Keep | 87 / 103 | 139.882 / 290.304 |
| On | Destroy | 87 / 102 | 280.446 / 340.471 |
| Off | Destroy | 87 / 103 | 284.055 / 284.197 |

Both configurations cleared the 8 MiB refill gate in both orders. Payload
tagging did not increase refill capacity in this workload, which left no
unselected payload at destroy. The higher destroy-arm p95 in both tagged
pairs leaves the latency gate open: the samples measure the later root
workload, not the cost of tagging in the named write. The run did not time
the first retry at pressure. This does not qualify production reclaim.

### Abandoned buffered payload after a mounted cut

Private commit `854e83b02e` added a Linux-only process cut to the existing
owned-metadata feature. A named FUSE overwrite changed 4 KiB across two
128 KiB chunks. The process exited after its data batch was durable and
before root selection. A read-only reopen verified the old root and the
old 256 KiB payload, with no selected raw intent. It also captured the exact
descriptor and two chunk keys, receipt generations, and payload hashes.

With payload custody enabled, those three receipts carried one exact dataset
and write-attempt owner and remained pending before destroy. After destroying
the victim and waiting for the ordinary detached worker, all three records
and pending rows were gone. Without payload custody, the same three records
remained after destroy with their original generations and payload hashes.
In both cases the root control and same-named replacement were exact after a
second reopen. Rocq rechecked
`OfflineFilesystemDestroy.durable_payload_keeps_exact_owner_across_selection`.

The private follow-up `44c3bb8f2a` added a `--refill` mode with distinct
64 KiB files, small enough to measure the effect of retiring two chunks.
After the 20-second worker window and a cold probe, each of four runs
synced exactly 581 files (38,076,416 bytes) before `ENOSPC`. The two pairs
reversed the custody-on and custody-off order. Every synced file matched
after another reopen, as did the root control and replacement after refill.

No raw inventory checkpoint was selected at the post-retirement probe
or after refill. At `ENOSPC`, the cold probe read zero raw append credit
in every run. Only the tagged records disappeared; the untagged births
remained exact. This fixture shows no increase in writable capacity from
logical retirement alone.

A trace-only build at private commit `b5692312d0` found no quote during
the idle window before refill. During refill, pressure made the Store
eligible and both the idle worker and ordinary file sync reached the
planner. All 355 tagged and 356 untagged Store quotes offered a window
shorter than the unused predecessor tail. A turn can try more than one
quote. No quote copied live records in these runs.

| Payload custody | First quote: tail floor / proposed window (bytes) | Last quote: tail floor / proposed window (bytes) |
| --- | ---: | ---: |
| On | 66,603,046 / 66,027,520 | 3,964,585 / 1,966,080 |
| Off | 66,585,673 / 66,011,136 | 3,953,641 / 1,957,888 |

Both traced runs still synced 581 files, preserved all witnesses, and
installed no inventory. The observed refusal was the append-window floor,
not a lack of worker turns. This does not show that a different layout can
preserve the current tail. The trace is not a latency measurement. The
private cut and probes are test carriers, not production behavior.

The probe at private commit `a893adca24` counted covered and pending
receipts on read-only reopen. Both arms started with nine covered receipts.
After the cut, the tagged arm had three pending receipts and the untagged
arm had none. After the same 20-second worker window, both had eight
covered receipts and no pending receipts, with the old root and reclaim
index still selected as detached custody. The tagged births were gone and
the untagged births, root control, and replacement remained exact. This
run did not refill the member.

Read-only inspection at private commit `e9beea96b3` classified the eight
exact receipts in both saved images. Five belong to the selected detached
transaction: its superblock and manifest, one signed directory record, and
two signed inode records. The other three are an older superblock, manifest,
and inode, each named by a selected filesystem-metadata decrement row and
absent from the selected transaction. Both image hashes stayed unchanged.
The queue identifies candidates, not authority to delete them. The selected
envelope still has to support verification until the Pool can safely replace
or drop detached custody.

The private follow-up (`f6fd1ece40`, regression `800dba93af`) retired the
older inline manifest in both mounted arms. Read-only reopen found seven
covered receipts, including the selected manifest and both remaining queued
metadata receipts. The selected detached root, queue, root control, and
replacement were unchanged. The focused regression rejected wrong-owner and
truncated manifests; disabling this new admission left only the old manifest
unretired among its six queue witnesses. No refill was measured, and the
worker still does not select completion.

The probe at private commit `cff531f654` followed each queued receipt's
attempted-root key on all four saved images. The typed root key and signature
verified, and the old superblock matched the digest in that root. In the two
images with the old manifest, its signed inode row matched the old inode's
exact bytes. The two images after manifest retirement could no longer make
that check, even though the old root and inode were still present. All four
member hashes stayed unchanged. Retiring a historical envelope before the
records that depend on it loses evidence the worker needs after reopen.

The private worker now retains the historical manifest (`352c0e3250`).
The Linux regression (`10913c71eb`) stops the worker after a durable queue
retirement but before the scan completes. Cold reopen still verifies the
exact historical manifest and inode, and the resumed pass retires other
supported queue records without changing the replacement. Restoring the
manifest-first rule fails on the missing historical manifest. This is a
file-backed worker regression, not another mounted or refill measurement.

The file-backed fixture at `c6de7271eb` also verified the old inode's exact
receipt after the mid-scan reopen using a pinned reader, with the Pool owner
available for other work. It reads at most four records (inode, typed root,
superblock, and inline manifest), capped at 8, 4, 16, and 64 KiB respectively.
Wrong-dataset, non-older, over-budget, and wrong-subject checks returned no
candidate; the append position stayed unchanged. This test does not hand
the verified receipt back to the worker for deletion.

The private follow-up (`9e0d4510d3`, regression `b55096fcc9`) rechecks the
exact queue-page receipt and all four records before handing off the inode.
Rewriting the queue page with identical bytes and a new receipt caused no
append at handoff. Disabling the exact-page check retired the inode on that
same stale evidence. The first mounted run retired the inode but left three
tagged writes pending after 20 seconds. Prioritizing pending writes and
skipping historical checks for non-inodes (`2a90de8825`) kept the original
worker cadence: both arms reopened with seven covered receipts and no
pending receipts. The old inode was gone; its manifest and superblock still
authenticated, and the same-named replacement stayed exact. No refill was
measured.

Read-only inspection at `d9816a0dae` accounted for four signed historical
rows in each of four saved Linux images. Before inode retirement, five
covered receipts named the historical attempt: its four signed rows and
the manifest itself. After retirement, the queued inode had neither a
current receipt nor raw slots or a remaining handoff. Two other historical
rows (an inode and a directory record) were still authenticated by the
selected transaction. The old superblock and manifest remained queued.
The probe found no unexplained covered receipt in these fixtures and all
four member hashes stayed unchanged. A remaining receipt from an older
attempt is not necessarily a dependent of the old manifest. This comparison
does not establish that signed rows exhaust the attempt's births in general.

### Earlier reclaim worker trials

The opt-in owned-metadata trial at `41f1000a67` ran this workload on Linux
`6.8.0-147-generic`, with `--owner-loss`. Each arm completed the paced writes
in 30.02–30.05 seconds. All three loaded pairs synced 87 MiB in the keep arm
and 103 MiB in the destroy arm during refill. The same binary without paced
writes synced 98 and 109 MiB, respectively, after 30 seconds idle. The
control, replacement, and all foreground files stayed exact.

| Loaded pair | First arm | Keep median / p95 (ms) | Destroy median / p95 (ms) |
| --- | --- | ---: | ---: |
| 1 | Keep | 23.446 / 34.903 | 23.358 / 36.429 |
| 2 | Destroy | 27.912 / 41.584 | 42.331 / 70.497 |
| 3 | Keep | 24.386 / 37.325 | 23.664 / 32.898 |

This confirms the refill gain after a paced workload, not a latency bound:
the reverse-order pair had a materially worse p95 in the destroy arm. The
fixture neither attributes that delay to one reclaim operation nor proves
that every recovered byte was reclaimed before refill began. It is not an
OpenZFS comparison and does not qualify production reclaim.

A follow-up trial moved signed and queued candidate payload and receipt
checks outside the Pool owner. It checked the exact births again before
handoff on a later scheduler turn. Focused tests rejected stale evidence
for a replacement with identical bytes and verified both durable cuts.
The mounted comparison used the same Linux guest and paced owner-loss
fixture; each arm completed all foreground syncs and verified its files.

| Worker | First arm | Keep / destroy refill (MiB) | Keep / destroy p95 (ms) |
| --- | --- | ---: | ---: |
| Baseline | Keep | 87 / 103 | 53.840 / 47.962 |
| Off-owner trial | Keep | 87 / 101 | 48.362 / 52.645 |
| Off-owner trial | Destroy | 87 / 87 | 59.651 / 66.758 |
| Baseline | Destroy | 87 / 103 | 55.650 / 58.317 |

Do not adopt this trial. One run failed the 8 MiB refill gate and neither
comparison showed lower destroy-arm p95. The test did not attribute the
lost refill to a particular worker phase. The baseline uses the
`41f1000a67` trial build; the off-owner build used the same trial rebased
at `fa899b0782` plus the candidate-check changes. Those bases also differ
in clustered mount code and vectored reads, so this is not a single-change
latency attribution.

A second comparison varied only when the off-owner trial tries to hand
its checked batch back. The candidate tries to reacquire the owner
without waiting. If it succeeds and the capture is still current, it
hands off the same batch immediately. Otherwise it leaves the batch for
the next guarded turn. The receipt and deletion checks are unchanged.

| Handoff | First arm | Keep / destroy refill (MiB) | Keep / destroy p95 (ms) |
| --- | --- | ---: | ---: |
| Later turn | Destroy | 87 / 101 | 30.910 / 36.035 |
| Same turn when possible | Destroy | 87 / 90 | 34.495 / 34.212 |
| Same turn when possible | Keep | 87 / 90 | 30.598 / 32.846 |
| Later turn | Keep | 87 / 87 | 38.812 / 67.656 |

Every arm completed the paced writes and verified the files. One same-turn
arm retried the explicit owner-busy unmount once. Both same-turn runs
missed the 8 MiB gate. Removing the mandatory extra turn was not enough;
these runs did not measure how often reacquisition succeeded or which
phase limited refill. Keep the existing worker rather than adopting
either off-owner trial.

A diagnostic build of the original worker at `fa899b0782` distinguished
verified deletion from allocation reuse. It logged completed handoffs,
failed funding checks, and raw inventory installations without changing
eligibility, batch sizes, or scheduling. The fixture marked the transition
to refill in the same clock as the worker trace.

| Pair | Payload bytes retired before refill | First inventory install after refill started | Raw retirement records dropped at that install | Keep / destroy refill (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Loaded, keep first | 7,998,076 | 17.683 s | 279 | 87 / 101 |
| Loaded, destroy first | 16,787,455 | 15.674 s | 387 | 87 / 103 |
| Idle | 16,787,455 | 9.961 s | 387 | 98 / 109 |

Before refill, the destroy arms had verified 61, 129, and 129 object
handoffs, respectively. The first loaded arm verified 32 more handoffs
during refill. None logged a funding refusal. The first inventory install
in each destroy arm increased contiguous append credit, but neither a
handoff nor the number of records dropped measures writable file bytes.
The keep arms logged no inventory installation. All three pairs passed
the refill gate and preserved their witnesses. The trace did not record
polls that could not acquire the owner, or why an earlier inventory
installation did not run. It does not explain the earlier off-owner
failures or qualify a change to admission.

A follow-up trace separated checkpoint eligibility from planning. In both
pairs every sampled pre-refill check with retired births had settled
Store authority, no read pin, and an unspent ordinary attempt. The append
tail still exceeded half the member's data capacity (66,830,336 bytes),
so the pressure predicate was false. It first became true during refill.

| Pair | First eligible check into refill | Plans declined before first install | First install into refill | Keep / destroy refill (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Idle | 2.296 s | 44 | 7.378 s | 98 / 109 |
| Loaded, destroy first | 2.173 s | 50 | 12.277 s | 87 / 91 |

The loaded pair missed the 8 MiB gate; all foreground syncs completed
and all witnesses stayed exact. The trace did not identify which rule
made those plans return no candidate. It establishes a second delay
after the trigger, distinct from waiting for the worker or the pressure
threshold. Lowering the threshold alone would not explain or resolve
those declines.

A repeat on the same worker traced the Store quotes themselves. All 86
idle and 100 loaded quotes declined before the first install failed the
append-window floor: the successor was shorter than the predecessor's
unused append tail. The first quote could stage the descriptor, but the
resulting window was too short. These are Store quotes, not Pool attempts;
a Pool attempt can try both the original and fallback projection.

| Pair | First quote: tail floor / proposed window (bytes) | First accepted quote: tail floor / proposed window (bytes) | Relocated record bytes in accepted quote | First install into refill |
| --- | ---: | ---: | ---: | ---: |
| Idle | 66,324,457 / 66,224,128 | 16,314,097 / 17,403,904 | 226,560 | 6.431 s |
| Loaded, destroy first | 66,565,787 / 66,347,008 | 6,180,802 / 9,015,296 | 958,964 | 12.020 s |

The idle keep/destroy refill was 98/109 MiB. The loaded pair again
refilled 87/91 MiB and missed the 8 MiB gate; all witnesses were exact.
Keep the floor intact. This trace isolates the refusal in this fixture;
it does not establish that an earlier layout can preserve the append
window or that changing the trigger would help.

A separate comparison tested the opt-in worker that also retires
superseded directory pages and extent-map records from the selected
queue. Both binaries used the same tree and build flags except for the
detached worker source (`6be76ccc70` versus `5fe9e7d7d4`). The same
Linux FUSE owner-loss fixture ran 120 paced foreground syncs in each arm.
The turnover variant additionally created eight long-named entries in the
victim. On each of four passes, it synced a distinct 32 KiB temporary
file, unlinked it, renamed one long-named entry and synced the directory.
The keep arm checked the final names and victim payload again after refill.
Both workload comparisons reversed the build order and the arm order.

| Fixture | First arm | Earlier worker keep / destroy refill (MiB) | Queue change keep / destroy refill (MiB) | Earlier worker keep / destroy p95 (ms) | Queue change keep / destroy p95 (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| Standard | Keep | 87 / 103 | 87 / 92 | 41.264 / 40.246 | 37.638 / 38.581 |
| Standard | Destroy | 87 / 92 | 87 / 91 | 30.868 / 33.042 | 33.336 / 33.946 |
| Turnover | Destroy | 87 / 89 | 87 / 102 | 33.126 / 33.432 | 34.297 / 38.543 |
| Turnover | Keep | 87 / 100 | 87 / 102 | 32.593 / 32.568 | 32.545 / 35.396 |

All paced writes completed and all witnesses stayed exact. The queue
change passed the 8 MiB gate in both turnover runs, with higher observed
destroy-arm p95 in both. It missed the gate in both standard runs. The
earlier worker passed once per fixture. Each order ran once per build;
fresh Pools and different scheduling leave room for variation. This does
not isolate the cause of the refill difference or qualify an enablement.
