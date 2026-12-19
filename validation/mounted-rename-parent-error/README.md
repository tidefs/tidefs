# Preserve parent read failures during FUSE rename

On ordinary Linux FUSE, a parent attribute read that fails with `EIO` must
not turn into `ENOENT` or submit a rename. A genuinely absent source still
returns `ENOENT`.

Build `tidefsctl` on Linux. For the two fault arms, apply both patches to
separate disposable source trees for the old and fixed builds. The FUSE
callback arms the fault inside the rename request, so a kernel permission
check cannot consume it first. The local engine then injects `EIO` once on
the armed inode read without a file handle. The third arm uses the fixed
binary without either patch.

Run `run.py` as root with Python 3.11 or later, `/dev/fuse`, `fusermount3`,
and an initially empty `/run/tidefs` private to each row. Use absolute
paths for the CLI and scratch on disposable test storage:

```sh
for profile in strict writeback; do
  sudo unshare --mount --propagation private sh -eu -c '
    mkdir -m 700 -p /run/tidefs
    mount -t tmpfs -o size=32m,nosuid,nodev tmpfs /run/tidefs
    exec timeout -k 5s 75s python3 -I -B "$@"
  ' -- "$PWD/validation/mounted-rename-parent-error/run.py" \
     "$cli" "$scratch" "$profile" "$mode"
done
```

Use `old` with the instrumented baseline, `fixed` with the instrumented
candidate, and `clean` with the unmodified candidate. Each row makes a new
sparse 128 MiB regular-file member. The fault arms check the source parent,
the distinct destination parent, and a shared parent with a dirfd-relative
rename. They check that each fault is consumed and neither name, inode nor
payload changes. All rows then move a different file successfully and kill
the owner. A fresh read-only import checks names, inode numbers and exact
bytes, including an independent guard. Read-only export must leave the
member unchanged.

The fault is at the engine reply, not the physical device. This tests the
Linux syscall reply and owner-loss recovery, not physical power loss or
native and clustered mounts. The parent gate in
[`Rename.v`](../../proofs/local-namespace/Rename.v) checks the modeled error
propagation and admission rule, not Rust or I/O.

On VM104 (Linux `7.0.0-44-generic`), all six rows completed. The old
binary returned `ENOENT` for all three injections in both profiles; the
fixed binary returned `EIO` for all six injections. A missing source
returned `ENOENT` throughout. All rows recovered the exact expected
names, inode numbers and bytes. The release build and adapter-scoped
Clippy completed; Clippy reported warnings outside the changed checks.

| Artifact | SHA-256 |
| --- | --- |
| Matched VM104 run | `4b3a6bc0f72dbe956e9a533481ddc90bffd0ce89912299740d130996ddc4c613` |
| Baseline with faults | `69aebd0950568193063ca4a8e43b884b6ac5a277dcaf9bb28bdacdcf0c7c8011` |
| Candidate with faults | `95b496ccfab6c468094316ca489fc5521363dc097251396073d4b3d5edd249fd` |
| Candidate without fault hooks | `2149c3863eb4cafe20669ad801beded1a245ea7c1e62205095646dccd378f401` |
