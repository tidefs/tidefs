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
