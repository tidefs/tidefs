# Mounted close errors from a raw member write, barrier, or readback

Run as root on a disposable Linux QA guest with FUSE, a C compiler and a
fresh scratch parent. Use an installed, dynamically linked `tidefsctl`:

```sh
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch write
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch barrier
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch tail
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch complete-cut
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch torn-cut
```

Each trial mounts the ordinary defaults on a fresh sparse raw file. The
preload targets only the backing member and the append containing the test
file's distinctive bytes. The buffered write must succeed in all cases:

- `write` (the default) refuses one `pwrite64`. Close returns `EIO`. The dirty bytes must still
  be readable, and the next independent file must close successfully.
  An independent process must conflict with the original POSIX record lock
  before that close and acquire it after the close while a duplicate
  descriptor stays open. The client then syncs both files and their
  directory and kills the mount owner. A fresh mount checks all three
  names, sizes, and contents twice.
- `barrier` lets the entire target append succeed, then refuses the next
  `fsync` or `fdatasync` of that member. Close returns `EIO`. The affected file read, file and
  directory sync, and independent create must refuse before reopen. The
  client kills the owner. A fresh mount checks the earlier acknowledged
  guard twice and confirms the refused create is absent. It does not
  require the unsynchronized target entry to survive or disappear.
- `tail` lets the write and member barrier succeed, then changes one byte
  of the raw append terminator before the batch readback. The fixture
  confirms that the readback saw the changed byte. Close reports `EIO` and
  the same operations fail before reopen. Both fresh writable passes
  recover the acknowledged guard.

- `complete-cut` and `torn-cut` first sync an empty target and its parent
  directory. The interposer persists either the entire append including
  its tail, or exactly its first 4,096 bytes. It then kills the owner
  before the write returns to TideFS. The client must not see a successful
  close. A read-only reopen checks the empty file and its guard twice.
  A fresh writable owner replaces the file, syncs file and directory,
  and dies without export. A final read-only mount checks the exact new
  data and unchanged guard twice.

The fixture checks exactly one injection per trial. The cut cases force
specific byte images and lose the owner; they do not model physical
power loss or establish recovery at every split point. The scratch
directory keeps logs; a successful trial removes its member image.

Two repetitions of the `write`, `barrier`, `complete-cut`, and `torn-cut`
cases passed on Linux `7.0.0-44-generic` with ext4 on the guest's dedicated
SSD-backed disk. The complete write
was 5,762 bytes. Both cut modes returned `ECONNABORTED` to the caller.

| Item | Pin |
| --- | --- |
| Stock TideFS revision | `tidefs/tidefs@1fdea4732` |
| Stock CLI SHA-256 | `f79d9b8cfa93e6e482c26264e0f32a036006777c006165559952dbceb074a1e5` |
| Mounted SSD log SHA-256 | `6565d8775c88c42091aa91f2a2e615893102ced9159eb6c9d416fa7228099b5b` |


## An ordinary close blocks the mount dispatcher

A test on the stock Linux build held `fdatasync` at the ordinary dirty
file's `FLUSH`. The probe required a successful append containing the
exact target marker on the expected member descriptor. It did not
replace a successful sync with a synthetic one. A preopened direct read
and a preopened buffered write targeted two different files on the same
mount. During the hold, both callers waited in `__fuse_simple_request`.
The owner did not receive their `READ` and `WRITE` messages from
`/dev/fuse` until release. A second Pool on another member completed its
write, close, file sync and directory sync during the hold.

| Ending | Observed twice |
| --- | --- |
| Release the barrier | Close and both same-mount requests completed. After explicit sync and owner kill, read-only reopens matched both new files, the guard, and the peer Pool's acknowledged file. |
| Kill the owner before entering libc's `fdatasync` | Target close did not acknowledge. The guard stayed exact, the target and other file stayed empty, and the peer Pool recovered its acknowledged bytes. |

Both Pools used ordinary FUSE with fresh preallocated 512 MiB file
members on disposable ext4. Each read-only recovery check verified the
exact names and bytes twice. This is a process-cut control. The two
stock owners had separate dispatchers, not host-wide pools. The control
establishes where the same-mount wait starts; it does not qualify a
worker route, measure a speedup, or establish power-loss durability.
The [private buffered-close trial](../source-tree-slice/README.md)
used a different allocation path and cannot replace this stock control.

| Input | Revision or SHA-256 |
| --- | --- |
| Stock source | `c65ae90da07d5e7b2bf4b72d3afb20d439870025` |
| CLI | `41822eee300057f7cba16e151816550de5fcc058a588c537d3afa9398e8255fd` |
| Guest kernel | `7.0.0-44-generic` |
| Linux probe | `f1aa44361854562e5e81706770629ec720d3ffa0d131ca2eb48eaf069040b14b` |
| First release/cut pair | `37d44e523080a6e04c94587314f1146db96336de683b6e9f6ac541e52045758e` |
| Second release/cut pair | `9f302f51a96a84313274ede4aae252a929e546bf00f733fdaec47c8a67d523cf` |

## Park the close while a shared WRITE worker crosses its barrier

A private build moved the member transfer and its `fdatasync` out of the
ordinary FUSE `FLUSH` callback for a funded, plain small file on a
file-backed singleton. The worker wrote the leaf, manifest, and their
receipts in one reserved prefix. The Pool owner kept the close reply and
verified the prefix before installing it in the live index. The test did
not move the barrier past `close` or introduce a new on-disk format.

| Input | Value |
| --- | --- |
| Candidate | `experiment/ordinary-fuse-host-close` at `01d16b3d97ad5c54e2c186fc4ab81ec5444cc13e` |
| CLI SHA-256 | `d3dc73b54e8303136db3d898c53166d55cd3853bb8c61f3f592d317954708a86` |
| WRITE service SHA-256 | `b4ff2c593677daacca2bf6df4e4ff1ec2ff28823ad84b9f0d42e86e256869323` |
| Guest | Linux `7.0.0-44-generic`, Rust `1.88.0`, private mount namespace |
| Pool | Fresh authenticated 512 MiB file-backed singleton per row on disposable ext4 |
| Gate | `fdatasync` in the worker, after transfer, on the exact member inode |

Three fresh repetitions each tested release, an injected member `EIO`,
and owner loss before the worker entered the real barrier. An unrelated
4 KiB direct read returned exact bytes on the same mount during every
hold. The unrelated write reached the dispatcher but returned `EIO`
without accepting its bytes. The append reservation still excludes that
write from the Pool; this is not successor write progress.

| Boundary | Mounted result and fresh read-only recovery |
| --- | --- |
| Release the barrier | Close returned success. The test synced the file and directory, then cut the owner. It recovered the exact 4 KiB target and 4 KiB guard. |
| Return `EIO` at the barrier | Close returned `EIO`. A later sync was fenced. Reopen recovered the empty target and the exact guard. |
| Cut the owner while close was pending | Close did not succeed. The harness killed the worker before reopen. Reopen recovered the empty target and the exact guard. |

All rows verified the complete name set, the empty unrelated file, and
exact bytes in two passes after reopen. These are process cuts with a
known test gate, not physical power-loss tests. No matched OpenZFS or
archive speedup follows. Keep the candidate off `master`: it still does
close preparation and post-barrier verification on the owner, and it
rejects a disjoint write during the hold. Test successor admission and
handoff without a second publisher before widening the route.

## Queue one disjoint write behind the parked close

The next private build keeps one ordinary 4 KiB positioned `WRITE` and
its FUSE reply in the mount session while the close waits. The owner
runs the normal write admission path after the close succeeds and the
session revalidates the open handle. The queued bytes do not affect the
inode, its size, or the Pool append stream while the barrier is held.
A second qualifying request gets `EAGAIN`.

| Input | Value |
| --- | --- |
| Candidate | `experiment/ordinary-fuse-host-close` at `e7de0f789692da7c55aee7e91f5614876e1f38c7` |
| CLI SHA-256 | `6330771bfc424b397a8ca60be2af3693bed387e91b06a8498ffaad1cc9d59211` |
| WRITE service SHA-256 | `c9162fac81ac5c9ba0376ef0d2f75410c3419bd20ae4284f8177af539cabea5f` |
| Guest and media | Same Linux guest and disposable file-backed singleton as above |
| Gate | First `fdatasync` on the exact member in the WRITE service |

Three fresh repetitions of each row kept the queued file at size zero
and read the exact guard bytes while both calls waited. None admitted
another request to the occupied slot. After reopen, the harness checked
all four names and exact bytes twice.

| Boundary | Application result and recovery |
| --- | --- |
| Release the barrier | Close and queued write succeeded. After syncing both files and the directory, an owner cut recovered both 4 KiB payloads and the guard. |
| Member `EIO` | Close and queued write returned `EIO`. The mount fenced later sync. Reopen recovered the guard and empty target and successor files. |
| Owner cut | Both pending calls failed. Reopen after stopping the worker recovered the guard and empty target and successor files. |
| Five-second deadline | Both calls returned `EIO` with the worker still held. After releasing the gate, later sync failed and reopen recovered the guard and both empty files. |
| Interrupt the queued `pwrite` | A non-restarting signal interrupted the call. The close succeeded after the gate opened. After sync and an owner cut, reopen recovered the target and guard; the queued file stayed empty. |

The queue bounds request custody. It does not prepare the new data on a
shared worker, acknowledge it before the barrier, or increase append
parallelism. These trials do not qualify general buffered writes,
large or same-inode writes, process takeover during provider custody,
clean export, physical power loss, or matched performance. Keep the
runtime on the experiment branch.

## Prepare the successor on the shared WRITE service

A worker computed the sparse classification and extent checksum from the
queued write's immutable bytes. The preparation request carried no member
or import descriptor. The owner still ran ordinary write admission after
the earlier close settled. At the successor's own close, the owner reused
the checksum only for an exact match to the live buffered image.

| Input | Value |
| --- | --- |
| Candidate | `experiment/ordinary-fuse-host-close` at `675e27682cade271f0c402bb253b1fcf01c4ab6e` |
| CLI SHA-256 | `b8a563017b4b8d1e6db1cdd3913feb8517c03f9f82306671fbf30bde7f57dff1` |
| WRITE service SHA-256 | `b1c5acc600ce951a935d6a389b3a711c895e9326cd866fb7b0ebed1cbfacfc9b` |
| Guest and media | Same Linux guest and disposable file-backed singletons as above |

| Test | Result in three fresh repetitions |
| --- | --- |
| Two WRITE workers, one mount | Preparation finished during the barrier hold. The successor stayed invisible. Its later close used the prepared checksum. |
| Overwrite before the successor's close | The owner rejected the old preparation and recovered the replacement bytes. |
| Inject `EIO` or cut the owner after preparation | Neither pending call succeeded. Reopen recovered the old image. |
| One WRITE worker, one mount | Preparation did not finish during the barrier hold. The write and subsequent sync still succeeded after release. |
| Two independent Pool owners, one service | With one worker, the second Pool's close waited for the first Pool's barrier. With two workers, the second Pool closed and synced before releasing that barrier. Both Pools recovered exact bytes after file and directory sync and owner cuts. |
| Scrub after read-only reopen | `pool scrub --json` checked six clean blocks, with no findings, after both the reused-checksum and replaced-image cases. |

The trial covers one ordinary plain 4 KiB successor. It still copies data
through a Unix socket and compares the bytes on the owner. It trusts the
root-local compute provider to report the correct checksum. The read-only
scrub result covers mounted file content and does not prove that the owner
would reject an incorrect provider-supplied extent checksum. This trial
has no measured archive or OpenZFS speedup. Keep it off `master`.

### Serial archive and incorrect checksum controls

Moving the barrier to the WRITE service did not remove the wait from
serial extraction. Three alternating pairs used the same `675e27682`
CLI, fresh 2 GiB file members on the same disposable ext4 mount, and the
2,483-file [SSD archive](../source-tree-slice/ssd-archive-comparison.md).
Both modes kept the close error boundary and synced files and directories
before an owner cut. Every reopen verified 2,994 paths and all 63,987,953
file bytes twice. The service recorded 2,411 response write syscalls per
hosted extraction, confirming the hosted arm did not just fall back.

| Pair order | Native extract + sync | Hosted extract + sync | Native / hosted guest flushes |
| --- | ---: | ---: | ---: |
| Native first | 12.033 s | 11.788 s | 2,507 / 2,507 |
| Hosted first | 10.697 s | 11.479 s | 2,507 / 2,508 |
| Native first | 10.367 s | 11.245 s | 2,508 / 2,508 |

The hosted median was 7.3% slower. The first pair went the other way and
had 1.98% steal in the native arm. The flush count did not improve. This
is a same-revision TideFS control, not an OpenZFS comparison or a measure
of preparation cost in isolation.

A separate fault test replaced only the returned extent checksum. The
owner bound the result to the correct bytes, but accepted the wrong
checksum. In each of three fresh Pools, read-only reopen recovered exact
file data, and mounted content scrub reported six clean blocks. A
read-only extent-map inspection recovered the substituted checksum. The
content checks and the persisted extent checksum are separate in this
path. Passing content scrub does not validate the latter.

| Evidence | SHA-256 |
| --- | --- |
| Archive and sync log | `5a4900332a3d55ea0380e84e5a9b008e4da51bcb72d1846425a0efad11013047` |
| Wrong-checksum run 1 | `946af7c0adcad2c519de3a9c587516af0e9f6159bbb8f8e0a9b2752e7981346b` |
| Wrong-checksum run 2 | `f8f623e8316180f218b5d809d0110f4bd21c362b3fd23f9828d5b04954652bcb` |
| Wrong-checksum run 3 | `69754e47e52af8b25ea2b7771f800f456ad0d3198fcf0dbae0f340ad674da7e4` |

Keep this runtime off `master`. Retain the mounted carrier and capacity
evidence. Do not extend unchecked checksum reuse or expect an executor
handoff to make serial close faster.
