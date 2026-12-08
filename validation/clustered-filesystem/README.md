# Canonical filesystem seed

Run in an authorized Linux test guest with `/dev/fuse`, the cluster-enabled
CLI, and permission to mount and unmount. Give the fixture a new output
directory on an admitted local filesystem:

```sh
sudo unshare --mount --propagation private \
    python3 validation/clustered-filesystem/seed.py CLI NEW_WORK_DIR
```

The fixture creates two independent member files and seeds the same flat
namespace through real FUSE mounts. One member has an extra write history.
The offline reports must agree despite different physical roots. The fixture
then changes file bytes and a name, and checks that each change affects the
logical root. Inspection must refuse a mounted writer's member, a missing
filesystem, and a corrupt payload, without reporting a digest or changing
an offline member.

`cluster filesystem-seed POOL_ID/FILESYSTEM_ID --canonical-member MEMBER_ID
--devices PATH` reports a logical identity, not a local descriptor digest.
The inspected member must be append-only, have intact retained roots, and
contain exactly one dataset and no snapshots. The command does not enroll a
voter, write a member, or permit a clustered mount.

## Offline voter enrollment

Run `enrollment.py` with the same arguments and privileges as `seed.py`.
It enrolls two independently initialized canonical members, then checks
that cold verification requires the original journal and that ordinary
FUSE refuses the bound member without changing it.

`cluster filesystem-enroll POOL_ID/FILESYSTEM_ID --canonical-member MEMBER_ID
--devices PATH --root SEED --slot SLOT --state-dir JOURNAL --create` binds the
seed to a new journal. The journal's parent must be an absolute owner-only
directory. Omit `--create` to verify the exact pair; verification does not
repair or rewrite it. This command does not start consensus or permit a
mounted writer. A failed enrollment can leave an orphan journal; do not
replace an existing journal to recover an enrolled member.

## Enrolled voters

Run `voter.py` with the same arguments as `seed.py`, in both a private mount
and private network namespace. The script starts three installed voter
processes with separate certificates, members, and journals. It stops them,
opens all three original pairs, and confirms a fresh majority. This test
exercises process restart, not a VM or physical power cut.

For an enrolled filesystem, invoke `cluster voter` with
`--filesystem-member PATH --filesystem-member-id ID` instead of a volume.
Use `--bootstrap-filesystem` on pristine slot 1 only. Resume all other
starts without that option. This initial service only commits membership
and election entries; it does not serve holders or mount filesystems.
