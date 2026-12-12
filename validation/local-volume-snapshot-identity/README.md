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

Run both [catalog rename](../../docs/design/bounded-metadata-publication.md#a-dataset-move-has-different-costs)
cases in the isolated guest above. Each invocation creates a fresh member.
A broken build may publish a catalog that another reader refuses to open.

```sh
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --rename-boundary mounted
python3 -I -u validation/local-volume-snapshot-identity/run.py "$CLI" --rename-boundary offline
```

Keep the volume names short. Set `tag` to 247 ASCII `s` bytes. The catalog
checks the final component **including** `@` and the tag, not the Pool name.

| Volume | Bytes in `volume@tag` | Required result |
| --- | ---: | --- |
| `source` | 254 | Create and read the snapshot. |
| `renamed` | 255 | Rename succeeds and preserves the snapshot. |
| `renamed2` | 256 | Refuse before publishing any change. |

The [runner](run.py) saves an empty snapshot and a long-tag snapshot after
a synced write. It overwrites the live volume again before renaming it.
The 256-byte rename must fail with the catalog's invalid-name diagnostic.
A busy volume, missing owner, parser error or failed export does not count.
The 255-byte rename must succeed. Both operations must preserve the volume
and snapshot IDs and the live bytes. Only the successful rename may change
the paths and `snapshot.source`.

`mounted` checks each result immediately and after reimport. `offline`
exports before each rename, uses `--devices` and imports again to check
the result. Both cases finish by rolling back to the long-tag snapshot and
reading the saved bytes and adjacent hole through a fresh ublk attachment.

The [CLI](../../apps/tidefsctl/src/commands/dataset.rs) validates the two
volume operands. [Snapshot parsing](../../apps/tidefsctl/src/commands/snapshot.rs)
checks the source and tag separately. Neither can check all affected catalog
rows. In [DatasetCatalog::rename](../../crates/tidefs-dataset-catalog/src/lib.rs),
validate each derived destination in the existing collision pass, before
deleting anything. At that boundary also compare the complete catalog
encoding before and after refusal. A whole-member hash across export and
import is not a substitute for that comparison.
