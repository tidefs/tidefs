# Local volume snapshot identity

Run `python3 -I -u validation/local-volume-snapshot-identity/run.py /path/to/installed/bin/tidefsctl`
as root in an isolated Linux guest with ublk, FUSE, and disposable ext4
scratch space (`TMPDIR`). Use a private `/run/tidefs` for live owner records.
The fixture creates a sparse file-backed Pool. It never uses an existing
block device as a Pool member.

The fixture takes three snapshots at the same name, destroying each before
the next cut. It checks each GUID and source generation through `snapshot get`.
It also renames the source, exports and reimports the Pool, then verifies that
the retained snapshot still has the same GUID and restores the synced bytes
through ublk. The three cuts must have distinct GUIDs.

To reproduce the old behavior, run with `--expect-name-reuse` against the
old package. The test then requires all three GUIDs to match. This fixture
does not qualify filesystem snapshot identity, clustered checkpoints, or
physical power-loss recovery.

## Refuse an overlong snapshot name on source rename

Acceptance case for the [catalog rename fix](../../docs/design/bounded-metadata-publication.md#a-dataset-move-has-different-costs).
The current runner does not exercise this boundary. Use the same isolated
guest and fresh members. A broken build may publish a catalog that another
reader refuses to open.

Keep the volume names short. Set `tag` to 247 ASCII `s` bytes. The catalog
checks the final component **including** `@` and the tag, not the Pool name.

| Volume | Bytes in `volume@tag` | Required result |
| --- | ---: | --- |
| `source` | 254 | Create and read the snapshot. |
| `renamed` | 255 | Rename succeeds and preserves the snapshot. |
| `renamed2` | 256 | Refuse before publishing any change. |

Run the same sequence on two fresh Pools. In the first, perform both
renames through the mounted owner. In the second, export cleanly before
each rename, append `--devices "$member"` to each `volume rename` command,
and import again before inspecting the result. `snapshot get` needs
a live owner. Use the fixture's `ctl`, `imported`, `attach` and `describe`
helpers when adding this to [run.py](run.py).

1. Create `source@saved` on the empty volume. Write and sync `modified`
   through ublk, detach, then create `source@<tag>`. Save both
   `snapshot get … all --json` reports. Require distinct snapshot GUIDs,
   the original volume GUID and an increasing source generation.
   Write and sync `original` to the live volume and detach again. The two
   snapshots and the live volume now have different bytes at offset zero.
2. Run `tidefsctl volume rename "$pool/source" "$pool/renamed2"`.
   Require a name error and nonzero exit. Busy, missing owner, parser usage
   or export failure does not count. Check that `source` still names the
   original volume, neither snapshot moved, and no destination appeared.
   Repeat after a clean export and fresh import. A successful rename is a
   failure even if subsequent lookup or import rejects the malformed name.
3. Run `tidefsctl volume rename "$pool/source" "$pool/renamed"`.
   Repeat both reports immediately and after cold import. Only
   `snapshot.source` should change. Require the old names absent. Check the
   live bytes, detach, roll back to the long-tag snapshot, then reattach and
   verify `modified` and the adjacent hole as in the existing test.

The [CLI](../../apps/tidefsctl/src/commands/dataset.rs) validates the two
volume operands. [Snapshot parsing](../../apps/tidefsctl/src/commands/snapshot.rs)
checks the source and tag separately. Neither can check all affected catalog
rows. In [DatasetCatalog::rename](../../crates/tidefs-dataset-catalog/src/lib.rs),
validate each derived destination in the existing collision pass, before
deleting anything. At that boundary also compare the complete catalog
encoding before and after refusal. A whole-member hash across export and
import is not a substitute for that comparison.
