# Compare the detached allocation trial with OpenZFS on SSD-backed media

Stock TideFS took 10.880 s through the final application `fsync`, versus
0.711 s on OpenZFS and 13.176 s on the hosted detached trial. Hosting cut
flushes relative to the inline trial but did not beat stock TideFS. An
earlier hosted run returned `EBUSY` from a file `fsync`. Keep the trial off
`master`.

## Results

The main run alternated four arms across three rounds. Each clean reopen
verified 2,994 paths, including 2,483 files and 63,987,953 file bytes, on
both verification passes. The two separate TideFS owner cuts also passed
both verification passes. The checker killed the exact mount owner after
all 2,483 file and 512 directory sync calls succeeded. OpenZFS used a clean
export and import; this is not a matched crash or power-loss result.

| Arm | Tar extraction (s) | Tar through explicit sync (s) | First byte pass (s) | Guest-device flushes through sync |
| --- | ---: | ---: | ---: | ---: |
| OpenZFS | 0.568 | 0.711 | 1.062 | 5 |
| Default TideFS | 9.445 | 10.880 | 3.390 | 2,514 |
| Inline detached trial | 12.206 | 13.835 | 4.591 | 5,108 |
| Hosted detached trial | 11.352 | 13.176 | 4.369 | 2,689 |

These are medians over three runs. Timing excludes pool creation, export,
and import. The I/O counts come from the guest block device and do not
count physical SSD commands. Per-round timing through explicit sync was
13.228/10.880/10.344 s for stock TideFS, 0.786/0.711/0.659 s for OpenZFS,
17.701/13.835/13.476 s for inline, and 13.176/13.941/11.589 s for hosted.
Guest CPU steal through sync ranged from 0.09% to 2.12%.

In the earlier run, the first four arms passed. Tar finished in the next
hosted arm, but `fsync` on `crates/tidefs-vfs-engine/src/xattr_bridge.rs`
returned `EBUSY`. The runner stopped without claiming recovery for that
arm. In the complete run, no arm retried a failed sync. The candidate's
optional hosted `fsync` path can return `EBUSY` on contention before it
posts a transfer. The failed run did not trace which branch supplied the
error. A mounted follow-up held the real owner lock at each of the two
speculative acquisitions. The original build returned `EBUSY` at both;
the fixed build used ordinary sync and recovered the acknowledged bytes
after owner loss. After a transfer started, a timeout still returned
`EIO` and import refused while the old worker had custody
(tidefs/tidefs@6f7999c0). These controlled tests do not identify which
branch failed in the original archive run.

## Reproduce the comparison

Use a disposable Linux guest with a dedicated ext4 scratch mount and no
active OpenZFS pools. The run used kernel `7.0.0-44-generic`, a 12 GiB
virtual SCSI disk with QEMU `cache=none`, and a Proxmox ZFS volume on SSD
backing. The two filesystems used the same storage stack, not direct
bare-metal members. Each arm created a fresh preallocated 2 GiB member
file. OpenZFS used `ashift=12`, 128 KiB records, BLAKE3, and
`sync=standard`, with atime, compression and dedup off. TideFS used a
128 KiB content chunk setting and noatime. The hosted arm used the
uninstrumented host append service with two workers.

Recreate the archive and oracle with Python 3.11 or later:

```sh
git archive --format=tar 256781007 apps crates > "$INPUT/tree.tar"
python3 scripts/tidefs-source-tree-check.py manifest "$INPUT/tree.tar" "$INPUT/tree.json"
```

Mount the owned scratch medium at a path already visible in the guest's
initial mount namespace so the OpenZFS file-vdev reopen can find it. Then
enter a private mount namespace and provide a new empty `/run/tidefs` on
a private tmpfs. Point `SCRATCH` at the ext4 mount and keep the verified
inputs and the three binaries outside it. Run the [comparison runner](compare.py)
as root inside that private namespace:

```sh
python3 validation/source-tree-slice/compare.py "$SCRATCH" \
  "$INPUT/tree.tar" "$INPUT/tree.json" "$STOCK" "$CANDIDATE" "$WRITER" --owner-cuts
```

| Item | Revision or SHA-256 |
| --- | --- |
| Archive source | `tidefs/tidefs@256781007` |
| Archive | `27b85eae962e79052812e5203a0b781f49d8e2855882455170b074d422ef26dd` |
| Oracle | `13d145f6258d5aa036fbfd83f12630f5aa037ca8d5c9581a489101f231cd1375` |
| Default TideFS source | `tidefs/tidefs@f1de6e1c8` |
| Default TideFS CLI | `d2234eed638c613d06c8822719aa4e33dcd1ab10cd3eccda2d684f382c09b0b9` |
| Detached trial source | `tidefs/tidefs@5df1f6bd7` |
| Detached trial CLI | `7e671ea70d719fc85431cec0b2e7faf93ba12b958c49e83d60e511434915e2c4` |
| Detached writer | `62cc4c314f13de201aed27dc91ef4e95b5f85fd1a2eae85794dc3d364e32212c` |
| OpenZFS userspace / kernel | `2.2.2-0ubuntu9.5` / `2.4.1-1ubuntu5.1` |
| Complete comparison runner | `5a8b93a550a627b28fc04edb63010b2ed19bbef5365323a066d7a2ce42166f20` |
| First run with hosted sync refusal | `f2a1753bf35644a6686074d33d5f2198a1df6d222bb26c32a71001979564706a` |
| Complete matrix and owner cuts | `dabbb0f3c03466e9a32caee057bcec60c1fd85d3eaa38f328d32182680d08d5b` |

## Attribute the stock close barrier

A separate owner-cut run on stock `tidefs/tidefs@1fdea4732` used the same
archive and SSD-backed guest. The release executable includes the
bounded shared-checkpoint change in `tidefs/tidefs@8c39c6c74`. GNU tar
extracted the archive in 10.297 s. Both passes after the owner kill
matched all paths, attributes and bytes. Use this trace for attribution,
not for comparing extraction speed with another build.

| Application phase | FUSE callback | Member sync calls | Time inside member sync (s) |
| --- | --- | ---: | ---: |
| Extract | `FLUSH`, sparse content and manifest batch | 2,495 | 3.699 |
| Extract | `WRITE`, other paths | 14 | 0.023 |
| Explicit file and directory sync | `FSYNC`, canonical publication and dependencies | 5 | 0.010 |

The release stack identifies `publish_sparse_patch_batch` calling the
Pool prepublication path. That path writes a content batch, syncs it,
and verifies readback before materializing the file for close. Matched
FUSE request and reply windows locate the calls inside `FLUSH`. The
trace joins each timed member sync to one enclosing callback. Guest
block counters separately recorded 2,514 flushes through explicit sync;
that count does not identify individual physical SSD commands.

Optimize the file-seal path before the final checkpoint. Sharing a seal
among already concurrent closes cannot remove the serial wait when tar
issues the next request only after the current close. A replacement
must preserve write-error reporting and file visibility, and distinguish
close from an explicit durability promise. The test does not authorize
removing the barrier or acknowledging an unverified write.

To reproduce, build the existing interposer and rerun the comparison
with `--trace "$TRACE_SO" --trace-dir "$TRACE_DIR"`. Pass an empty trace
directory outside scratch. Trace mode runs stock TideFS only, including
the explicit sync and owner cut. Capture stdout in a log and run:

```sh
python3 validation/source-tree-slice/attribute-sync.py "$TRACE_DIR" "$STOCK" "$RUN_LOG"
```

| Item | SHA-256 |
| --- | --- |
| Stock CLI | `f79d9b8cfa93e6e482c26264e0f32a036006777c006165559952dbceb074a1e5` |
| Trace and exact recovery log | `fbc0edea7d48f2a6b095e1eedde7f4d6675d343d4712f3fa13cb6c4cd03c3e60` |
| Joined attribution rows | `4c55621e504423a6623f1f31f948a1b87931d4c48a0f6ee74795cdf9cd77707d` |

## A synchronous positioned write did not remove the flush

A member-only test replayed the write lengths from the 2,471 extraction
closes that issued exactly one complete member write followed by one
member sync. Each arm wrote 66,834,824 bytes, starting at an unaligned
offset in a fresh preallocated file. We ran six alternating-order pairs
on the same ext4 scratch device with write-back caching and guest FUA
support. Each arm reopened the file and verified all bytes and both
boundary guards after advising the kernel to drop cached pages.

| Backing range | Sync method | Median time | Median guest flushes |
| --- | --- | ---: | ---: |
| Unwritten preallocation | `pwrite` then `fdatasync` | 3.521 s | 2,473.5 |
| Unwritten preallocation | `pwritev2(RWF_DSYNC)` | 3.521 s | 2,471 |
| Initialized extents | `pwrite` then `fdatasync` | 1.733 s | 2,471 |
| Initialized extents | `pwritev2(RWF_DSYNC)` | 1.714 s | 2,471 |

Across pairs, the median time change with `RWF_DSYNC` was +0.35% on
unwritten extents and +0.05% on initialized extents. The one-call path
saved no material time or flushes. Initializing the range reduced
in-window time and sectors written with either API. The timing excludes
initialization, so it does not show a win for pre-zeroing members. The
test covers a plain backing file. It does not exercise TideFS selection,
physical power loss, or a native block member.

Derive the lengths from the existing trace before running the probe on
dedicated scratch storage:

```sh
python3 validation/source-tree-slice/attribute-sync.py "$TRACE_DIR" "$STOCK" "$RUN_LOG" \
    --seal-lengths "$LENGTHS"
python3 validation/source-tree-slice/positioned-seal.py "$SCRATCH" "$LENGTHS"
```

| Item | SHA-256 |
| --- | --- |
| Extracted close write lengths | `b07824761748fbd4f12fa9f2b93db70d1c5560609d0c2793d745085e8d46f6a8` |
| Paired positioned-write run | `470b4d3488cd66434c5d1bfac65e6b716fae1790e561890b322d84db35eddb25` |

## A direct-I/O loop member retained the close flushes

Three alternating pairs ran the same stock TideFS release, archive,
mount policy, and 2 GiB preallocated ext4 backing on the dedicated
SSD-backed guest. One arm opened the file as a TideFS member. The other
created a fresh loop mapping of its file, verified that direct I/O was
enabled on the mapping, and opened it as a block member. Both arms killed
their own mount process after file and directory `fsync`. All six
read-only reopens verified names, attributes, and all 2,483 files twice.

| Pair | Regular file through sync (s) | Direct-I/O loop through sync (s) | Regular file / loop guest flushes |
| --- | ---: | ---: | ---: |
| 1 | 10.507 | 11.380 | 2,514 / 2,514 |
| 2 | 10.479 | 11.411 | 2,514 / 2,514 |
| 3 | 10.535 | 11.322 | 2,516 / 2,514 |

The loop arms wrote about 4% fewer sectors during the measured window,
but took longer in every pair. The block interface kept the same flush
count on this backing. Both arms used ext4 on the same virtual disk;
this test does not isolate native block hardware or prove physical
power-loss durability. A separate setup attempt stopped on a device
lock before the first loop Pool was created. That attempt is excluded
from the table. The runner now waits for device discovery and retries
only a create refusal that occurs before any member write.

In the same disposable environment used for the main matrix, add
`--loop-pairs --owner-cuts` to `compare.py`. The runner creates and
releases its own loop mappings. It does not initialize an existing block
device supplied by the caller.

| Item | Pin |
| --- | --- |
| Stock TideFS revision | `tidefs/tidefs@1fdea4732` |
| Mounted three-pair log SHA-256 | `9feec344a161863966b3529e64b1aa2367fc1d4f9e266da1616afa5ba85fb2e3` |
| Earlier setup refusal log SHA-256 | `46e50008d9ac8e0533a34c0c6bc48712fd7dd8b2e38e1f3dcd1c86792fede996` |
