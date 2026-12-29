# Read around a damaged file shard on a complete raw 2+1 Pool

Run as root in a disposable Linux guest with FUSE and loop devices. Use a
private mount namespace and `/run/tidefs`. The CLI must include local erasure
coding (`tidefs-local-object-store/distributed-repair` in a Cargo build).

```sh
export TIDEFS_CLI=/path/to/tidefsctl
export TIDEFS_EC_RUNNER="$PWD/validation/mounted-ec-body-read/run.py"
export TIDEFS_SCRATCH=/path/to/scratch
sudo --preserve-env=TIDEFS_CLI,TIDEFS_EC_RUNNER,TIDEFS_SCRATCH \
  unshare --mount --propagation private bash -euc '
    mkdir -p /run/tidefs
    mount -t tmpfs -o size=32m,nosuid,nodev tmpfs /run/tidefs
    for profile in strict writeback; do
      python3 -I -B -u "$TIDEFS_EC_RUNNER" "$TIDEFS_CLI" "$TIDEFS_SCRATCH" "$profile"
    done
  '
```

The fixture syncs one 128 KiB file and its directory and exports the Pool.
It opens a fresh read-only FUSE mount on all three 64 MiB loop members. It
then changes a byte in the selected shard body on one member. Direct reads
must return the full file exactly, while live scrub must still report damage
without writing. With two damaged bodies, or one damaged body accompanied by
a malformed integrity trailer or a damaged placement receipt, every direct
read must return `EIO` without changing the caller buffer. Restoring those bytes
must restore the original complete member digests and leave the file readable
after another cold open. Read and scrub operations must not change any member.

Add `--control` with the previous CLI to require `EIO` for one damaged body.
Damage is introduced after the read-only owner starts. This is not a test of
starting with damaged media, omitting a member, repairing a shard, or cutting
physical power.

## VM104 comparison

Linux `7.0.0-44-generic`, OpenZFS `2.4.1-1` with kernel module
`2.4.1-1ubuntu5.1`. The two TideFS builds used the same low-memory Cargo
profile. The recovery tests above passed in both Strict and Writeback.

The separate healthy [EC comparison](../performance/hosted-ec/compare.py)
ran three alternating sets with four clients and fresh file-backed members.
All nine arms reopened and returned the exact 2 MiB on both passes. Medians
across runs, in MiB/s:

| Role | Write + fsync | First read | Warm read |
| --- | ---: | ---: | ---: |
| TideFS control | 10.81 | 172.08 | 1,985.01 |
| TideFS candidate | 10.64 | 171.26 | 2,190.38 |
| OpenZFS RAIDZ1 | 260.49 | 937.75 | 1,547.58 |

This small buffered comparison does not establish a speedup or release
performance. TideFS still misses the write and first-read targets.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `7e72fb2daa7334c52ff165dfd729f2238081bc47190547102da45cd6b006dcb8` |
| Candidate CLI | `b7d685f3be096e7b9a140113c9067f8e65e584a995bb61f58f3ff41865c34d67` |
| Strict control | `7b58285458ae372f2a83c19b5f06c1444907696bcb5e168fef1355abcd0ce427` |
| Strict candidate | `7af7cd304090d3987152408030a56947e3ad845a717e30644c5f4943a40d8d2d` |
| Writeback control | `46c8af50eb855959835970cf42700c01e73f853205d4c3a0f71d851ca1cebe98` |
| Writeback candidate | `c8ec0f2c12e65e81e7bf1e2e820747d247e9646b57cfe3fb6bb58e6e9b855f4f` |
| Healthy comparison log | `c7186435ccc3397478a3bc1be96de3d8537d8426ffca9da05301e920b1b21f88` |

## Damage already present at import

Add `--cold` to damage the body **before** the new read-only owner starts.
With all three raw members present and intact metadata and receipts, import
must mount the selected filesystem, read the exact file, and report damage
without repair in live scrub. Add `--control` with the previous CLI to
require refusal before mounting. Both builds must refuse a writable import
with one damaged body, and a read-only import with two damaged bodies or a
damaged body plus a corrupt trailer, receipt, or content manifest. The test
hashes all three members across these operations and reopens after restoring
the original bytes. Missing-member admission and physical power loss are
not tested here.

VM104 passed both profiles. In nine healthy 2 MiB buffered comparisons
using the same alternating workload as above, median export plus read-only
reopen was 120.39 ms on the control, 120.58 ms on the candidate, and 104.05 ms
on OpenZFS RAIDZ1. This includes export and mount polling, not just validation.
First reads measured 166.91, 171.33, and 752.32 MiB/s respectively; durable
writes measured 10.34, 8.84, and 251.57 MiB/s. This does not qualify performance.

| Cold fixture artifact | SHA-256 |
| --- | --- |
| Candidate CLI | `7733d13484503d137b4aaa1bb5664333cd3cf3cbccf43a759c5b4f654c7777a2` |
| Strict control | `b5fd409e3c2b7fc4b5b82ee93f6e714501e796882745f2e5dd250b7617b597c5` |
| Strict candidate | `416baf720a15dfe4faff4bd85114967c14c1ed03c641d9210375851bb3bc9aa4` |
| Writeback control | `5c653c47d324dbdae574c0d47fc30ae5a69284f13e634b33049af6ae856ff962` |
| Writeback candidate | `9dc1c4e4bc14ac8d5371f75e95530087b816d0c42dc154be4f2860ed6a15dad3` |
| Healthy comparison log | `1aa6c836efac2fe8ef1de3f4680946054d7f79f2689eebc2ccc47234d8222d0b` |

## Refuse a partial clean export

In the same disposable guest, build the failure shim in scratch:

```sh
cc -std=c17 -Wall -Wextra -Werror -fPIC -shared -o "$TIDEFS_SCRATCH/seal.so" \
  validation/mounted-ec-body-read/fail-seal.c -ldl
```

Run the command above with `--fail-export "$TIDEFS_SCRATCH/seal.so"`.
The foreground owner must report failure and leave all six Pool label
copies unchanged. The first member must have the seal. The shim rejects
only the exact second member's seal write. Neither that member nor the
third may have a seal. This case checks the failed handoff, not whether
all devices honor a successful flush after power loss.

## Clean mounted export with one member absent

Use `--member-loss` in the same private namespace. The runner explicitly
omits each loop member from the cold import command, one at a time: each of
the file's two data-shard members and its parity member. It checks every
4 KiB direct read of the 128 KiB file, rejects a write, and requires scrub
to report incomplete protection without repair. The read-only path leaves
all three full-media digests unchanged. Two omissions, writable admission,
rebuild, and an additional bad survivor body, receipt, witness, or selector
must refuse. Restoring the original full roster restores an exact cold
mount and a clean scrub. With `--control`, all three omissions must refuse.

Add `--older-writer /path/to/previous/tidefsctl` on the candidate run. This
writes and syncs a successor through a complete older mounted owner that
does not know how to clear the witness. The witness bytes remain present;
the next subset import must refuse and the complete roster must read the
successor. This does not model physically disconnecting a member, a later
writer bypassing the receipt allocator, or loss of writes reported durable.

VM104 (Linux `7.0.0-44-generic`) passed Strict and Writeback for both builds,
including the candidate's existing complete-roster hot and cold faults.
The healthy comparison alternated the same 16 x 128 KiB writes plus file
and directory syncs across four clients, using fresh aligned members,
followed by export, read-only reopen, and exact 2 MiB cold and warm passes.
OpenZFS used RAIDZ1, BLAKE3, no compression, standard sync and flushes enabled.
These are medians of three runs per build on the same VM; the export time
includes mount polling, and the first read is not a cache-disabled test.

| Role | Export + reopen (ms) | Write + fsync (MiB/s) | Write p95 (ms) | First read (MiB/s) | First read p95 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS control | 120.77 | 10.53 | 48.48 | 178.96 | 3.48 |
| TideFS candidate | 121.69 | 10.58 | 47.44 | 163.32 | 3.51 |
| OpenZFS 2.4.1 RAIDZ1 | 108.61 | 247.32 | 2.07 | 848.94 | 1.03 |

Candidate export + reopen was 122.34, 121.03, and 121.69 ms. One run
also showed a broad warm-read/write slowdown; the first-read median was
8.7% lower than the control. This comparison does not establish a speedup,
clear the first-read regression signal, or qualify release performance.

| Member-loss fixture artifact | SHA-256 |
| --- | --- |
| Previous CLI | `7733d13484503d137b4aaa1bb5664333cd3cf3cbccf43a759c5b4f654c7777a2` |
| Candidate CLI | `d738b1b9e8fa58b1361f7dc2117ae2fdf7480524014620df5fafd79984335e10` |
| Runner | `c6ae1334c06b1700fbacce1585a7ffd152aa5a8b5851472e87cfb9a71c92fb19` |
| Strict and Writeback sweep | `c9379d7aedad2d1c327bc016f1cb7f4289eea5179aa681a1cd8e8ef37622b2b5` |
| Healthy comparison log | `bb229a635340784a0b3225b36e0fc8f7bc700158aa258fe85db44a21448c9b8b` |
