# Reuse a fresh selector seal for root-directory sync

The trial reuses the final selector seal for a dirty directory sync on
an eligible root filesystem. It takes the existing scoped check only
when the namespace commit has an empty local intent log or an untouched
volatile create prefix, no separate log obligation, and no selected raw
intent head. Mixed or previously flushed prefixes retain the ordinary
barrier. Reuse still requires a fresh selection, the exact quiet Store
frontier after the commit tail, and a successful selector reread.

Ordinary regular-file creation on the tested singleton forced its own
root commit. A later directory `fsync()` did not select another root, so
those calls did not exercise this trial. The qualifying workload used
`mkdir()` followed by `fsync()` on the open root directory.

## Recovery and sync counts

Seven Linux FUSE cases passed with the candidate and unchanged parent.
A cut before the first selector write recovered the prior namespace.
A cut before the second recovered the new directory. A read error at
the final selector recheck returned `EIO` on the original directory sync
and its retry; read-only reopen recovered the selected namespace and both
previously synced files. The clean and nested-directory controls also
recovered the exact expected state. These tests cut the owner process,
not the guest or physical media. The nested control does not inject a
mixed or flushed intent prefix; Rocq checks that exclusion in the model.

A separate single-client trace counted 32 member `fsync()` calls on the
parent and zero on the candidate across 32 `mkdir` and directory-sync
pairs. Neither trace observed a member `fdatasync()` in its timed window.
These are intercepted syscall counts, not physical flush counts. The
selector writes, durability protocol, and reopen rules remain unchanged.

## Matched timing

Each row uses three interleaved runs on the same disposable ext4 backing.
Each run created 32 empty directories and synced the root after each
create. All 18 untraced runs checked names, modes, and guard bytes twice
after read-only reopen. TideFS lost its owner after the last reply;
OpenZFS used clean export before read-only import. Guest CPU steal ranged
from 23.6% to 41.4%. The timed trials favor the candidate on throughput,
but the runs spread widely, and the traced pair ran slower. OpenZFS
remains ahead. Leave the runtime experimental pending stable matched
results and mounted controls for excluded intent prefixes.

| Clients | TideFS parent ops/s / p95 ms | TideFS trial ops/s / p95 ms | OpenZFS ops/s / p95 ms |
| ---: | ---: | ---: | ---: |
| 1 | 23.10 / 77.01 | 45.80 / 70.61 | 77.21 / 23.70 |
| 4 | 27.59 / 307.71 | 40.89 / 132.10 | 355.69 / 18.85 |

## Reproduction pins

Run `validation/directory-final-seal/directory.py CLI tidefs|zfs 1|4`
from the fixture revision as root in a private mount namespace, with
`TMPDIR` on the mounted disposable scratch filesystem and a private
`/run/tidefs` tmpfs. To count singleton member syncs, add `--trace` to
each TideFS build separately from timing. Use
`validation/selector-activation/dir.py CLI MODE` for the process cuts.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged control | `3a7b0430ccd7ae1766f4e2aef8ab7990c53182b5` |
| Trial and model | `11293b53c4ab20dca51179c8a25502092b64a94b` |
| Fixture | `152820cc51218b0d697f4dc8c142fae0520b28ff` |
| Mounted cuts | `732d01cde6d6005a97fd00d548d9e06272ef99a1d31cc9139698dbb86dc36087` |
| Timing and separate sync counts | `0b223c3ae6ea26f86fcc40346937b051526f601971594db115c297ed2211e0fa` |
| Cut and timing manifests | `818c59860af8b93ff78429f338444d3c078f7d80c629da8f86458f841a15784f` / `fc5344c01209821886825955e01e2414a0d83f9a1ea4f26b126838f063cfa1d4` |
| Rocq compile and kernel check | `727b0000891577c9c20304dad10ece279015031d72e91b647e98975d599e974b` |
| Guest software | Linux `7.0.0-44-generic`; OpenZFS userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |
