# One CLI for filesystem and volume datasets

This is the target command layout, not a statement of current support. The
[Product Contract](../../README.md#product-contract) continues to define the
objects and product boundaries. A dataset is the common way to name a
filesystem or volume in a Pool's catalog, not a third kind of storage object.

## The operator workflow

```text
tidefsctl dataset list
tidefsctl dataset list --pool tank --type volume
tidefsctl dataset create tank/home
tidefsctl dataset create tank/vm/disk --type volume --size 21474836480
tidefsctl dataset get tank/home access.readonly
tidefsctl dataset rename tank/vm/disk tank/vm/archive
tidefsctl dataset defrag tank/home
tidefsctl dataset defrag ./large-file
tidefsctl dataset defrag --recursive /mnt/home/cache
```

- The name printed by `dataset list` is the name to paste into the next
  command: `tank` for the root filesystem and `tank/home` or `tank/vm/disk`
  for descendants. `rename` takes two qualified names in the same Pool;
  it does not move data across Pools. Snapshot selectors are not dataset names.
- `create` defaults to a filesystem. `--type volume` requires `--size`;
  filesystem creation rejects volume-only options. `list --type` filters
  without changing the meaning of the catalog name. Existing-object commands
  derive the type from the selected catalog entry, not from its spelling.
- Keep Pool ownership and member operations under `pool` and `device`.
  Keep snapshot/clone operations under `snapshot`, and OS block attachment
  under `block`. Catalog unification does not change mount defaults, block
  admission, property semantics, or the mount/export lifecycle.

## Preserve operations, not parallel menus

| Existing command | Unified command | Behavior to preserve |
| --- | --- | --- |
| `dataset list`, `filesystem list`, `volume list` | `dataset list [--type filesystem\|volume]` | Cross-Pool inventory, `--pool`, offline `--devices`, JSON and mounted-only fields. |
| `filesystem create`, `volume create` | `dataset create <name>` | Type, capacity, initial properties, sync guarantee, JSON and exact canonical-member/pinned-root/pack admission where currently available. |
| `volume resize` | `dataset resize <name> --size <bytes>` | Volume only; preserve live/offline routing, canonical checks and JSON. |
| `filesystem rename`, `volume rename` | `dataset rename <old-name> <new-name>` | Same Pool, stable identity, existing offline devices, root and collision refusals. |
| `filesystem destroy`, `volume destroy` | `dataset destroy <name>` | Existing safety checks, `--force`, `--devices`, JSON and currently admitted offline behavior. |
| `filesystem get`, `volume get` | `dataset get <name> <property>` | Effective value/source, inherited properties, `--devices` and JSON. |
| `filesystem set`, `volume set` | `dataset set <name> <key=value>` | Typed assignments, property clearing, mounted-property protections, `--devices` and JSON. |
| `filesystem list-props`, `volume list-props` | `dataset list-props <name>` | Effective values/sources, family filter and offline devices. |
| `filesystem seal-key`, `volume seal-key` | `dataset seal-key <name>` | Existing key handling and local-only admission; no passphrase in diagnostics. |
| `filesystem set-strategy` | `dataset set-strategy <name>` | Filesystem-only feature listing/toggles and compatibility class, with unchanged read/mutation admission. |
| `filesystem upgrade` | `dataset upgrade <name>` | Filesystem-only feature upgrade, including prerequisite checks and offline devices. |
| `defrag <path> [--recursive]` | `dataset defrag <target> [--recursive]` | Keep individual paths and directory scope, and add exact named-filesystem targeting. |

Resolve the exact catalog entry and use its type within the authority that
performs the operation: the selected live owner or the exclusively opened
offline Pool. Don't add a separate `list`/probe followed by a mutation that
could target a replacement entry or a second Pool with the same name. Keep
explicit device and canonical-root arguments authoritative. Migrate the active
in-tree scripts, tests, and operator examples with the CLI changes; keep old
spellings only where a current consumer requires them, not as a second public
menu or a permanent second implementation.

## Defrag target rule

Absolute paths, `.`, `..`, and paths beginning with `./` or `../` are local
paths. Other arguments are dataset names. Thus `tank/home` always selects
the dataset and `./tank/home` always selects a file or directory under the
working directory, regardless of which currently exists. A miss or refusal
on one form never falls back to the other. The CLI should show the rule in
help and suggest `./` when the operator likely meant a relative path.

A dataset name selects one mounted writable filesystem, including its whole
directory tree. The bare root name doesn't include other datasets in the same
Pool. The live owner verifies the exact Pool and mounted dataset identity;
unmounted filesystems, volumes, snapshots, read-only mounts and ambiguous
Pool names get distinct refusals. A local path uses the open mounted object:
a file targets that file, and `--recursive` descends a directory within its
filesystem. Don't walk symlink entries or unrelated mounts. Count extent-map
work actually performed and distinguish it from physical block relocation.

## Validate at the command boundary

- Compare the public help and dispatch against the operation table, including
  typed flags, local-only authorization, and feature-selected commands.
- Exercise list/create/rename/property/destroy for both types through real
  disposable Pool media; check unsupported combinations and existing offline
  and canonical restrictions. Use the existing block and mounted journeys
  where they already prove behavior instead of creating parallel suites.
- Defrag a mounted dataset and a path, including a nested file, while
  preserving bytes and sparse holes. Test a name/path collision, a wrong or
  unavailable owner, an unmounted/volume name and a read-only mount. A success
  with no mergeable extents is not proof that any extent was changed.
