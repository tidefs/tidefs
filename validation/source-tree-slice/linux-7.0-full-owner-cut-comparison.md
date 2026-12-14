# Full Linux 7.0 source archive after an owner and guest cut

The default local TideFS FUSE mount from `tidefs/tidefs@b119c3df` and
OpenZFS 2.2.2 (`2.2.2-0ubuntu9.5`) both recovered the full archive after
all file and directory `fsync` calls returned. TideFS took 702.51 s through
that boundary, compared with 23.76 s for OpenZFS. TideFS passed the
correctness check and missed both the 600 s workload limit and OpenZFS parity.
These are single-arm observations, not medians or estimates of a regression.

| Phase | TideFS (s) | OpenZFS (s) |
| --- | ---: | ---: |
| Extract | 592.64 | 19.26 |
| Explicit file sync | 106.26 | 4.21 |
| Explicit directory sync | 3.61 | 0.28 |
| Extract through final sync | 702.51 | 23.76 |
| Fresh writable import to readiness | 73.69 | 3.43 |
| First list / `lstat` / read | 31.09 / 25.06 / 123.76 | 19.47 / 7.36 / 89.56 |
| Second list / `lstat` / read | 23.86 / 20.63 / 114.18 | 12.48 / 3.11 / 85.64 |

Both arms used the same archive, GNU tar 1.35, Linux `6.8.0-147-generic`,
and a fresh 12 GiB raw backing image with the same partition layout. The
QEMU guests used two vCPUs, 2 GiB of RAM, `cache=none`, and `aio=threads`.
TideFS used the default buffered FUSE profile with atime updates disabled.
OpenZFS used `sync=standard` with compression and atime updates disabled.
Neither arm added a pre-close sync to tar. Matching the application sync
boundary does not match the two filesystems' ordinary-close error semantics.

The checker synced all 92,939 regular files and 6,109 directories, including
the root. After the last directory sync, it killed the TideFS owner using its
PID file descriptor, observed exit 137, and killed the write guest without
exporting the pool. It also killed the OpenZFS write guest after the final
sync. A separate writable import ran each readback twice and exported cleanly.
Each pass matched all 99,132 paths, types, modes, sizes, 85 symlink targets,
and 1,568,394,719 file bytes. A separate check found no archive modification
time mismatches before the cut or on either pass. The first read followed
listing and metadata checks; there was no intervening cache purge. The cut
tests process and guest loss, not physical power loss.

| Input or result | SHA-256 |
| --- | --- |
| Full Linux 7.0 archive | `71767481d9ccac15ba209c5f082e2d4b1c144f99019acd2a5569f2599b86b349` |
| Archive metadata and byte oracle | `332a942df83ad3d06fb28b005112f57a89e06e495520374c9fd8237add6bd1f8` |
| Exact byte readback digest, both backends and passes | `3d987b282b9356d41b8540a935a1f813d86f8ae2ea0b6a9766f0460bf8bd4523` |
| Installed TideFS CLI | `1ce2f1a185d4bf24e2d2fba846d02d44b68d9b9c6b8837b90cdcbf888d4edc4a` |
| TideFS full run log | `89baab294912d6c2be235110a79df22f1c5b5273dd232bf6cdd65dde24241b14` |
| OpenZFS full run log | `f7e2b12a11f5e9cf2206cfb6dbc9c83f49dfc7080c80de9f9565b312930c9085` |

## Qualify the inode check on an archive prefix

The full run above did not compare user ID, group ID, or link count. The
[separate inode checker](README.md#check-more-inode-fields-on-the-full-linux-archive)
now compares these fields and modification time outside the timed phases.
A local check detected a wrong directory link count, an extra hard link to a
regular file, and a symlink whose owner and group differed from its target.

The default local TideFS mount from `tidefs/tidefs@02e9626a` and OpenZFS
2.2.2 (`2.2.2-0ubuntu9.5`) passed the new check on the same 8,192-file Linux
7.0 prefix. Linux, the fresh raw image, guest resources, and storage options
matched the full run above. Each backend verified the inode fields for all
8,597 paths after extraction. After the last of 8,192 file and 405 directory
syncs, TideFS lost its owner (exit 137), then both write guests were killed
without export. Each fresh writable mount passed two name, metadata, link,
and byte checks, including all 31,239,519 file bytes and the single symlink
target. The check added no syncs and did not run inside any timed phase.

| Input or result | SHA-256 |
| --- | --- |
| Linux 7.0 archive prefix | `50cdfc72ff92e1e0beb9ae9902c5e1739897e3004358158df0ef2ba945d82149` |
| Prefix inode stat oracle | `c452ed2a99db702658b2c73fff6ed6e8290dd864c092b4246911fc2b92e4d8fd` |
| Full inode stat oracle (generated, not run on a mount) | `d81892e9727c7b562e77df4b442bdc2738ca246af38e7529be69a7e325155cd6` |
| Installed TideFS CLI | `cc222183e412bf4d24f5b48365b7afad3f68daba9415e8eb7e0358d7750aa3d3` |
| TideFS prefix log | `b6cc5950a3acc289fad91360526bb2e11d906f8db6331a05b08791424f695c8d` |
| OpenZFS prefix log | `1bdffc1547f5d38a449ec1c945c5cd387493955db232d4634c94e320eebaa75e` |

This qualifies the checker on the prefix. It does not extend the earlier
full-run stat result or establish performance parity.

## Full inode check at the 600-second extraction cutoff

On December 14, 2026, the [archive runner](README.md#repeat-the-full-archive-owner-and-guest-cut)
completed both arms using default TideFS FUSE at `tidefs/tidefs@90c29775`
and OpenZFS 2.2.2 (`2.2.2-0ubuntu9.5`). Both matched the full archive
before the last sync and on both passes after the actual TideFS owner
kill and both guest cuts. TideFS met the extraction cutoff but took
25.7 times as long through the final sync. This is one matched pair.

| Phase | TideFS (s) | OpenZFS (s) |
| --- | ---: | ---: |
| Extract | 590.69 | 21.82 |
| Explicit file sync | 109.14 | 5.26 |
| Explicit directory sync | 4.28 | 0.31 |
| Extract through final sync | 704.12 | 27.39 |
| First list / `lstat` / read | 25.50 / 20.16 / 115.29 | 27.14 / 7.02 / 105.71 |
| Second list / `lstat` / read | 23.68 / 20.13 / 121.98 | 14.06 / 3.33 / 101.86 |

Every read pass matched all 99,132 paths, types, modes, sizes, 85 symlink
targets, and 1,568,394,719 file bytes. The separate inode checker found
zero mtime, uid, gid, or link-count mismatches before sync or on either
reopened pass. The runner cut at 92,939 file and 6,109 directory syncs,
including the mount root. It observed TideFS owner exit 137, then reaped
the TideFS and OpenZFS write guests 36.7 and 33.2 ms after their respective
serial cut markers. Both reopened writable and exported after verification.
The cut does not simulate physical power loss.

The Linux version, image layout, QEMU cache policy, and OpenZFS
`sync=standard` settings matched the earlier full run. Each backend
received a fresh 12 GiB raw backing image on the same host. The extra
inode checks were outside the timed phases. OpenZFS still has different
ordinary-close semantics. The runner's zero exit reports archive and
crash correctness, not a comparison of the elapsed times.

| Exact input or result | SHA-256 |
| --- | --- |
| Installed TideFS CLI | `8389023e6c7b06873d56ccf5d4461cf565d214857dc8bb9e8128a1687732c486` |
| Full inode stat oracle | `d81892e9727c7b562e77df4b442bdc2738ca246af38e7529be69a7e325155cd6` |
| Full matched run log | `1862db505658836a900be9e16d6658dbdeafc59c5011606c2854b723cfac724f` |

## Repeat on the shipped manifest change

The December 14 repeat used default TideFS FUSE built from the exact
shipped `tidefs/tidefs@7d4224525`, which includes the
[manifest key-range change](manifest-delta.md). Both filesystems recovered
all 99,132 paths, 85 symlink targets, and 1,568,394,719 file bytes after
the cut, on both fresh-mount passes. Types, modes, and sizes matched.
The inode checker found no mtime, UID, GID, or link-count mismatches at
any of its three checks. This passes correctness, not performance.

| Phase | TideFS (s) | OpenZFS (s) |
| --- | ---: | ---: |
| Extract | 515.40 | 66.41 |
| Explicit file sync | 86.81 | 4.75 |
| Explicit directory sync | 3.86 | 0.31 |
| Extract through final sync | 606.08 | 71.47 |
| Fresh import to mount ready | 71.53 | 3.39 |
| First list / `lstat` / read | 23.65 / 20.59 / 114.93 | 28.42 / 7.13 / 103.15 |
| Second list / `lstat` / read | 22.95 / 18.95 / 135.30 | 15.55 / 3.63 / 100.22 |

Both arms used fresh 12 GiB singleton images with the same guest, carrier,
and cache policy as the preceding run. The runner cut at the same
acknowledged 92,939 file and 6,109 directory syncs, observed the exact
TideFS owner exit 137, and reaped the write guests 32.6 ms (TideFS)
and 24.8 ms (OpenZFS) after their serial markers. Both reopened writable
and exported cleanly. The guest cuts do not simulate physical power loss.

TideFS took 8.48 times as long through the final sync. The 600-second
cutoff applies to extraction alone, not extraction plus sync. OpenZFS
extraction took about three times longer than in the preceding pair, and
TideFS still issued 94,281 backing-device flushes during extraction. The
runs do not isolate an extraction speedup from the manifest change.

| Exact input or result | SHA-256 |
| --- | --- |
| Installed TideFS CLI | `19d13032cf3ba4037cb1be09812800017c324212ca2ab4849cbd5815e693e715` |
| Full run guest initramfs | `4c192c4f4404bbd6e259c0b3c8e7d5f99164d8689c9030026f4d0e1a235e0048` |
| Full matched run log | `f4c13e2111e6547281318618f5e50313fb00103f2949e522b6e87474d4a35ddb` |

## Measure member waits inside close

On the first 8,192 regular files from this archive, all 8,192 ordinary
TideFS `FLUSH` requests from `tar` waited for a member sync. The 8,206 sync
calls occupied 27.510 s of the 38.616 s spent inside the completed close
callbacks. The other 11.107 s include work and scheduling, not just CPU.
The median, p95 and p99 member sync times were 2.507, 6.703 and 20.175 ms.

| Pinned 8,192-file prefix | TideFS with trace (s) | OpenZFS (s) |
| --- | ---: | ---: |
| Extract | 72.917696 | 1.123729 |
| Explicit file sync | 7.975872 | 0.681590 |
| Explicit directory sync | 0.185476 | 0.018360 |
| Through final sync | 81.079044 | 1.823679 |

During TideFS's explicit file sync phase, one `FSYNC` callback made eight
member sync calls totaling 0.021735 s. `FSYNCDIR` and the read-only closes
after syncing had no member sync calls. This only rules out those recorded
calls as the main cost of the explicit sync phase; it does not identify
where the rest of that time went.

The diagnostic used the same installed TideFS binary and raw 12 GiB
carrier geometry as the preceding full comparison. A guest-side preload
recorded the FUSE request and reply boundaries and successful `fsync`
and `fdatasync` calls for the exact raw member. The parser joined requests
and replies by FUSE unique ID and joined intervening member calls by the
same worker and callback interval. It found no missing replies or unjoined
member calls in the measured windows. The measurement excludes time before
daemon request delivery, includes preemption inside the sync calls, and
does not measure physical device flush latency.

Both filesystems passed two exact writable-reopen checks for 8,597 paths,
31,239,519 file bytes and one symlink. The TideFS checker sent `SIGKILL`
to the exact owner immediately after acknowledged file and directory
syncs. Trace transfer began after owner exit 137 and before the guest-cut
marker, so guest cut timing is not matched. OpenZFS used `sync=standard`;
this comparison applies at the final explicit sync, not across identical
ordinary-close guarantees.

### Separate positioned I/O from the close barrier

A follow-up 8,192-file diagnostic also recorded libc positioned calls on
TideFS's exact raw member. The parser joined them to completed callbacks
on the same thread. Both fresh writable verification guests passed both
exact readbacks after final sync and the guest cut. The checker killed the
exact TideFS owner at the acknowledged boundary, before exporting the trace and
cutting the guest. The verifier checked the same 8,597 paths, inode-stat
fields, symlink target, and 31,239,519 file bytes. The paired times through
final sync were 48.161306 s for TideFS and 1.728816 s for OpenZFS. The
preload was active only for the TideFS write owner.

| Inside 8,192 TideFS `FLUSH` callbacks during extraction | Calls | Union (s) |
| --- | ---: | ---: |
| `pread64` | 32,801 | 0.150063 |
| `pwrite64` | 8,208 | 2.798635 |
| `fsync` and `fdatasync` | 8,206 | 16.654562 |
| All measured member calls | 49,215 | 19.603259 |
| Whole callbacks | 8,192 | 23.648639 |

An additional 17,218 positioned reads, seven positioned writes, and 11
sync calls in the extraction window did not join the selected callbacks.
They are not charged to close. The intervals include time preempted in
libc calls but do not measure physical device time, other workers' work,
or client, kernel, and scheduler costs outside the callback. Timing changed
across traced runs; compare shares only within this run. Even eliminating
all measured close-time positioned reads would save at most 0.15 s of
these callback intervals. Do not trade away the pre-barrier stop check or
post-barrier verification to reduce that count. The barrier remains the
largest measured member wait inside `FLUSH`.

| Diagnostic result | SHA-256 |
| --- | --- |
| 64-file smoke log | `81447d57dd75e8fe8b02ea98e2e9c06b0f81ae0966435ffe28f71364e3852a54` |
| 8,192-file paired log | `cd8bf604bd4a3a44afbe84ed8ae40e399749e0cca84cf5590aece29c09380c6f` |
| TideFS write trace | `258c1fa167c90fba1808ff35736881b8288616f588da5378e528da7924762009` |

### Full archive controls and trace failures

In the two uninstrumented full runs above, guest whole-carrier flushes
during extraction were 94,281 in both TideFS runs and 90 and 92 in the
paired OpenZFS runs. The aggregate completed flush times from the guest
block counter were 118.278 and 107.718 s for TideFS and 1.184 and 1.620 s
for OpenZFS. These counters do not establish nonoverlapping application
wait or time on physical media.

Keep both full trace failures in the record. The unfiltered run extracted
in 581.218424 s, but the 2 GiB guest ran out of memory and killed the
owner during explicit file sync. A filtered recorder passed the 64-file
cut and exact reopen checks, but the full TideFS repeat reached the
600-second extraction cutoff. Neither instrumented full run provides a
TideFS cut/reopen result or a joined full-archive close budget. The two
OpenZFS arms completed with exact readback in both passes and took
24.739849 and 24.296272 s through final sync, respectively. Neither
failure changes the separate uninstrumented TideFS correctness results.

| Diagnostic input or result | SHA-256 |
| --- | --- |
| Raw archive prefix, 8,192 files | `36d44d48c7bfe6ef2100f1b829beb3442e7aafccdcd10c47f81798dbb2ffffd6` |
| Prefix trace events | `b9aa8ab95b768c69ccd7f9eea06dbf55abe38ea24c5a36ac88e7cc782ab416ac` |
| Prefix run log | `c9193bdaa4324d12010eb921d4f318424121ec82c01b669e185c6efdeaaba970` |
| Full unfiltered run log | `4dcf700afe8ea2b9cfedc79c38dd44a650647ad9c1e8be7596fbb089c8e83c51` |
| Full filtered run log | `4221a3ae211429d5878b8770ccd0b7765e1181d4b77691a893dd7e2d860525e1` |

## Measure the two writable read passes

The 8,192-file prefix passed the exact owner cut and two writable readbacks
on both filesystems with the same installed TideFS binary. Both passes
checked 8,597 paths, all inode-stat fields, one symlink and 31,239,519
file bytes. Two matched runs observed the read path without changing
extraction, explicit syncs, cache policy or the owner cut.

The first run sampled guest block counters and the TideFS live owner's
cache counters outside the timed phases. TideFS's data cache missed 8,200
requests and filled 8,187 entries on each byte pass. The second pass had
no payload hits and evicted 8,187 entries containing 29,882,149 bytes.
Mounted host admission was `not_configured`; the daemon cache still
retained 1,686,329 charged bytes after each pass. The same 64-file check
had 64 first-pass fills and 64 second-pass hits. The second traversal on
the larger prefix is therefore not a daemon cache-hit workload.

Neither TideFS byte pass completed a read on the guest carrier, on either
run. OpenZFS completed 8,200 reads during the first byte pass and zero
during the second, on both runs. These are whole guest-device counters.
Zero completed reads during a pass does not mean that import never read
these bytes or that no CPU work was spent on them.

| Readback phase (s) | TideFS, counters | OpenZFS, counters | TideFS, callback trace | OpenZFS, paired control |
| --- | ---: | ---: | ---: | ---: |
| First list | 2.901127 | 13.057337 | 1.811935 | 1.507983 |
| First `lstat` | 1.375162 | 1.039818 | 1.267116 | 0.581408 |
| First byte pass | 9.794652 | 38.997667 | 7.800476 | 6.807494 |
| Second list | 2.246556 | 1.268023 | 1.600691 | 1.217245 |
| Second `lstat` | 1.224930 | 0.271326 | 1.206122 | 0.305135 |
| Second byte pass | 8.460489 | 1.676027 | 7.351047 | 1.244804 |

The second run also timed TideFS callbacks from delivery to just before
the reply write. It joined both ends by FUSE request ID, including replies
from other workers. It did not trace the write boot or OpenZFS. The union
of callback windows covered 1.503305 s of the first byte pass and
1.477829 s of the second. The latter comprised 8,200 `READ` requests
(0.913501 s), 8,192 `OPEN` (0.140768 s), 8,192 `FLUSH` (0.150840 s),
8,192 `RELEASE` (0.077798 s), plus lookups, attributes and ioctl requests.
Every file open and read repeated. The trace does not separate client
work, kernel delivery and reply, and scheduling outside those windows.
The large cold OpenZFS timing spread also rules out reading the timing
difference between the two runs as the cost of the tracer. These are
prefix diagnostics, not acceptance measurements or a full-archive claim.

| Diagnostic result | SHA-256 |
| --- | --- |
| Counters-only run log | `b24ef9f36b2cad097da9ff10c978ab0695f96759c3ec606117fcb3427881d75a` |
| Callback trace run log | `77f2a8e7da4831117cfff80cedc53a73f993fa46010f2794602c0605d0ab8e33` |
| TideFS readback trace events | `22658faa7d3c55bdd2b107d4464ea8da4abcb838e52fdecdfae7d7ce12ab2588` |

### Repeat with counters on the full tree

The full Linux 7.0 archive passed again on `7d4224525789`. Both writable
reopens matched all 99,132 paths and inode-stat fields, including 85 link
targets, and all 1,568,394,719 file bytes on each pass. The TideFS checker
killed the exact owner immediately after acknowledged file and directory
syncs and observed exit 137 before the write guest was killed. Both fresh
verification guests completed and exported. This is an owner-loss test,
not a physical power-loss test.

This repeat sampled the live owner's cache and guest block counters at
mount readiness and on either side of each byte pass. It did not trace
individual FUSE requests or alter the write or cut path. Unlike the prefix,
**both full-tree passes read the carrier** on both filesystems. TideFS
recorded no payload-cache hits in either pass. The second pass filled and
evicted 91,997 entries and 928,903,032 payload bytes, with 1,041,658 charged
bytes retained at the start and end. The direct-manifest cache recorded no
hits, misses, or fills in either pass. A warm traversal does not imply
that either filesystem serves this archive from memory alone.

| Phase or counter | TideFS | OpenZFS |
| --- | ---: | ---: |
| Extract (s) | 560.643811 | 24.245881 |
| File sync (s) | 94.814816 | 4.283749 |
| Directory sync (s) | 3.358860 | 0.268970 |
| Through final sync (s) | 658.817487 | 28.798600 |
| Fresh import to ready (s) | 70.50 | 3.42 |
| First list / `lstat` (s) | 24.104596 / 20.062212 | 26.841749 / 8.465206 |
| First byte pass (s) | 109.917311 | 352.319537 |
| Second list / `lstat` (s) | 23.811259 / 19.881660 | 19.028979 / 3.583792 |
| Second byte pass (s) | 115.749860 | 102.764095 |
| Carrier reads, first / second byte pass | 29,642 / 28,493 | 97,164 / 96,662 |
| 512-byte sectors read, first / second | 3,849,296 / 3,537,232 | 3,253,725 / 3,251,841 |
| Aggregate guest read time, first / second (s) | 14.550 / 17.269 | 194.679 / 47.870 |

These are completed I/Os and aggregate times reported by the whole
virtual carrier. They do not measure nonoverlapping application waits
or physical-media time. The OpenZFS cold byte pass took 103.15 s in the
earlier full pair on the same TideFS revision and 352.32 s here. This
spread prevents a read-performance acceptance claim. Time through the
last acknowledgement is still 22.9 times the paired OpenZFS time, and
TideFS again recorded 94,281 guest-carrier flushes during extraction
(OpenZFS: 90). Neither cache diagnosis nor the noisy cold result qualifies
performance parity. The 600-second limit applies to extraction alone.

| Diagnostic input or result | SHA-256 |
| --- | --- |
| Paired run log | `47c568efe8bf1e465e21b4e2d3060d2d2f14d2258f8a98864a2147dbf2a62a8d` |
| Paired probe/write/verify initramfs | `55c8da33067d664c3aa038b2898474ffc84f24deb8ea3194bc847eab491575cc` |

### Place the client and owner on guest CPUs

Three comparisons used the same 8,192-file prefix and the exact installed
`7d4224525789` binary. The verifier and every live FUSE owner task used
one or two guest CPUs after writable import reached readiness. Every arm
used a fresh write boot, the stock final sync and cut, and a fresh verify
boot. The client stayed on the same guest CPU within each comparison;
OpenZFS used the pinned client and had no userspace owner to pin. Nothing
pinned the hypervisor threads or altered the mount, write, or sync path.

All nine arms checked 8,597 paths, the inode-stat oracle, the symlink
target, and 31,239,519 file bytes on each of two passes. All TideFS arms
killed the exact owner after acknowledged file and directory syncs and
observed exit 137 before the guest cut. Each verification guest exported
cleanly. No TideFS byte pass completed a guest-carrier read. OpenZFS
completed 8,200 reads on each first byte pass and zero on each second.

| Guest CPU / arm order | TideFS single CPU, first / second (s) | TideFS separate CPUs, first / second (s) | OpenZFS, first / second (s) |
| --- | ---: | ---: | ---: |
| 0 / ZFS, same, split | 4.056532 / 3.355861 | 7.454687 / 7.226892 | 7.094378 / 1.265682 |
| 1 / split, ZFS, same | 3.344610 / 3.442498 | 7.053835 / 7.172143 | 7.315689 / 1.172219 |
| 0 / same, split, ZFS | 3.367818 / 3.824384 | 7.024188 / 6.733849 | 6.764828 / 1.331278 |
| Median | 3.367818 / 3.442498 | 7.053835 / 7.172143 | 7.094378 / 1.265682 |

Across warm passes, client CPU time was 1.63–1.89 s on the same CPU
and 3.51–3.77 s on separate CPUs. Summed owner task runtime was
1.73–1.94 s and 3.54–3.74 s, respectively. All seven owner tasks appeared
in both snapshots in each arm. Summed owner run-queue wait increased
from 0.07–0.11 s on separate CPUs to 0.80–0.90 s on one CPU. Task times
can overlap and the snapshot windows include small costs around the timed
call. Neither their sum nor their difference partitions elapsed time.
The comparison does not isolate cache-line migration, scheduler wakeups,
clock accounting, client kernel work, or other per-request costs. It
supports investigating serial request traffic, not a production pinning
change or a full-archive performance claim.

| Diagnostic result | SHA-256 |
| --- | --- |
| 64-file three-arm smoke log | `22e540706bd66147352e14c7c1e6c8789d0830ec8f836551d27428db8174cbc2` |
| 8,192-file nine-arm comparison log | `c1e716879e9a2765a3375fab993f9261ec039525b23fcdf74d3aacc3d049d87e` |
