# Verify FUSE range allocation and hole punching

On a disposable Linux host with FUSE and an installed `tidefsctl`, run:

```sh
python3 validation/fuse-zero-range-growth/run.py "$CLI" "$SCRATCH"
```

The fixture uses a 64 MiB pool. It tests `FALLOC_FL_ZERO_RANGE` with and
without `FALLOC_FL_KEEP_SIZE`, both across EOF and entirely past it.
Unfunded requests must return `ENOSPC` and preserve size, allocation, data,
and an earlier sibling write. Funded requests must charge the full range
without double charging a retry; only the requests without `KEEP_SIZE`
may extend EOF. After clean export and reopen, the fixture verifies the
contents, block counts, and sparse gap. It tests a real FUSE mount, not
physical power loss.

Use `--preallocated-half` for the `generic/086` operation geometry. The
fixture writes half a block, preallocates 128 KiB, writes the first half of a
later block, and cleanly reopens before writing that block's second half. It
runs in Strict and Writeback and checks the complete file live and after a
read-only reopen. It does not drop host caches or qualify the upstream row.

Use `--direct-truncate-eof` for the EOF-zeroing case from `generic/130`.
The fixture writes 64 KiB with `O_DIRECT`, truncates the file to one byte,
and writes a new 64 KiB at offset 64 KiB with the same descriptor.
Both direct and buffered reads must see the retained byte, the zero-filled
hole, the new extent, and exact EOF. It tests Strict and Writeback live
and after clean read-only reopen; it does not run the full upstream row.

Use `--signed-timestamp-boundary` to check the minimum signed 64-bit
nanosecond and neighboring values before and after a clean read-only reopen.
The values exercise negative seconds whose nanosecond remainder brings the
whole timestamp into range. Do not compare this test against a filesystem
with a narrower timestamp range.

Use `--negative-timestamps` to check the pre-epoch timestamp boundary in
`generic/258` on ordinary local Linux FUSE. The fixture sets exact negative
atime and mtime values on a file and directory. It checks those values,
positive ctime, and the original file bytes before and after a clean
read-only reopen. Both mounts use `noatime` so reading the file does not
replace the explicit atime. This does not run the full upstream row.

Use `--readonly-mounted-devices` for the device-node portion of `generic/306`.
The fixture creates character devices 1:3 and 1:5, reopens the filesystem
read-only with `dev`, and verifies read-write opens, positioned I/O, `O_TRUNC`,
and `O_APPEND`. The same mount must reject ordinary file creation. External
symlink and bind-mount cases from the upstream row are outside this fixture.

Use `--mounted-character-device` for the `generic/184` operation. The
fixture creates character device 1:3 on a writable local Linux FUSE mount
with `dev`, writes through it, and checks EOF on read. Type, mode, and device
number must survive clean reopen. A matched `nodev` reopen must preserve the
metadata node but refuse to open it.

Use `--regular-file-readiness` on local Linux FUSE to compare `poll()` and
`select()` for read-only, write-only, and read-write descriptors. Regular
files must report normal read and write readiness without priority or band
readiness. Actual reads and writes must still reject the wrong access mode.
The fixture runs in Strict and Writeback and repeats the read-only case after
clean reopen.

Use `--advisory-lock-families` on local Linux FUSE to verify independence
of BSD `flock` and POSIX record locks. A second process can acquire the
other kind but not a conflicting lock of the same kind. Closing a duplicate
descriptor releases the holder's record locks, while `flock` stays held
until final close. The fixture runs in Strict and Writeback.

Use `--allocate-eio` to inject a member read error during ordinary allocation
past an existing short tail. This arm also requires a C compiler and dynamic
linker support for `LD_PRELOAD`. After the syscall returns `EIO`, export and
reopen to verify there is no leaked reservation. A funded retry and a
`KEEP_SIZE` allocation check the exact block charges after another reopen.

Use `--allocation-times` to check that mode-zero allocation and `KEEP_SIZE`
advance mtime and ctime without changing atime. The fixture checks a refused
zero-length request, then verifies exact timestamps, bytes, size, and block
counts after `fsync` and clean reopen.

Use `--punch` to verify that `PUNCH_HOLE | KEEP_SIZE` releases unwritten
reservations within the requested range, even past EOF or on an empty
file. The fixture checks unchanged EOF, exact bytes and block counts,
a repeated punch, and clean reopen.

Use `--punch-eio` to fail a member read during a punch that crosses EOF.
It uses the same interposer as `--allocate-eio`. The failed syscall must
leave the bytes and reservations intact both immediately and after clean
reopen. The retry must release the requested blocks and survive another
reopen. These checks do not cover interrupted sync or power loss.

Use `--shrink` to check a file with a `KEEP_SIZE` reservation past EOF.
A member read error must preserve the original bytes and allocation.
The successful retry must release the entire allocated suffix. After
reopen, growing the file again must read zeros beyond the retained prefix
without restoring the old reservation. This arm uses the same interposer.

Use `--truncate-into-hole` to check the clean-remount observation from
`generic/098`. The fixture syncs a 128 KiB prefix, writes 32 KiB at offset
256 KiB, and truncates to 160 KiB. It runs both with and without syncing
the distant write first, in Strict and Writeback. After clean export,
read-only import must return the original inode, the exact prefix, and
32 KiB of zeros through EOF. This does not run the upstream scratch harness.

Use `--same-size` to check descriptor and path truncation to the current
EOF, including `O_TRUNC` on an empty preallocated file. A prior overwrite
must survive; a separate growth must leave beyond-EOF reservations in
place. After `fdatasync`, the fixture kills its FUSE owner and checks the
exact bytes and blocks after reopen. This is process loss, not power loss.

Use `--same-size-times` to check that same-size `truncate`, `ftruncate`,
and empty `O_TRUNC` update mtime and ctime without changing atime. The
fixture checks files with and without reservations and verifies exact
metadata and bytes after `fsync` and clean reopen.

Use `--resize-times` for truncate growth and shrink, including nonempty
`O_TRUNC` and resize after a buffered overwrite. It checks the same timestamps
alongside EOF, bytes, and allocation through clean reopen. The `--shrink`
fault check also confirms that an injected read error preserves mtime and ctime.

Use `--chmod-times` to verify that setting the existing mode through a path or
descriptor advances only ctime on files and directories. The test checks exact
mode, timestamps, and file bytes after clean reopen.
`--chown-times` checks the same invariants when setting the existing UID, GID,
or both, and checks that an omitted ID is unchanged.
`--equal-timestamp-updates` checks path and descriptor calls with writeback on
and off. Setting the existing atime or mtime advances only ctime; omitting both
timestamps changes nothing.

Use `--current-append-flag` to check positioned writes after setting, clearing,
and setting `O_APPEND` again on one descriptor. The test checks exact placement
with writeback on and off, and verifies the bytes after clean reopen.
`--current-direct-flag` uses an aligned buffer to check that setting `O_DIRECT`
rejects misaligned offsets and clearing it allows the same offset. It also
checks an aligned direct write and exact bytes after clean reopen.
`--current-direct-read-flag` checks aligned and unaligned reads after toggling
`O_DIRECT` on one descriptor, including a read-only import. It verifies the
exact returned bytes and checks that a refused read leaves its buffer intact.

Use `--hole-copy-eio` to copy a hole across the destination's EOF. The
interposer refuses the zeroed replacement, and the fixture checks that the
destination keeps its original size, bytes, and reservations. A successful
retry must extend the file, release only the copied allocation, and survive
clean reopen. This check does not interrupt root publication.

Use `--partial-copy-append` to toggle destination `O_APPEND` on an open
descriptor. It checks refusal without mutation when append is set, exact
positioned bytes when it is cleared, and both cases after unlink and pathname
reuse. It runs with writeback on and off and checks named files after reopen.

Use `--partial-copy-atime` on strict-atime Linux FUSE to verify source atime
for partial data and hole copies with and without `O_NOATIME` at open.
The fixture also checks that EOF copies leave atime unchanged and verifies
exact atime after `fsync` and clean reopen.

Use `--relatime-noatime-lifecycle` to check unread `O_NOATIME` opens and
closes with writeback on and off. It verifies exact timestamps after clean
reopen and checks that ordinary reads still advance atime.

Use `--relatime-noatime-read` to toggle `O_NOATIME` on one descriptor and
check exact bytes and timestamps on reads after page eviction. It verifies
the final timestamp after clean reopen with writeback on and off.

Use `--unlinked-hole-copy` to copy a hole through an open source descriptor
after unlinking the source and giving its name to a different file. Check
the retained source bytes, the replacement file, and the destination's
exact bytes and block count after clean reopen.

Use `--unlinked-dest-hole-copy` for an unlinked destination. The open
destination must retain the expected sparse allocation, and the file that
reuses its name must remain unchanged after clean reopen.

## Whole-file copy source atime

Run `--whole-copy-atime` on ordinary Linux FUSE, in a private mount
namespace with a private `/run/tidefs`. The test uses Strict and Writeback
(with the kernel writeback cache enabled), both mounted with `strictatime`.
It copies a dense file and a sparse file to empty destinations to exercise
the whole-file clone. Offset and hole-only copies serve as controls.

Each ordinary source descriptor must advance atime; each source opened
with `O_NOATIME` must preserve it. Neither case may change the source's
mtime or ctime. After syncing the files and directory, the test kills the
owner, opens the Pool read-only, and checks exact source timestamps, inode
identities, and file bytes. The success marker is `FUSE-WHOLE-COPY-ATIME-PASS`.
The test does not cover `F_SETFL` changes after open, native mounts, or power loss.

## Symlink hard links

From the repository root, run with root mount permissions and provide a
scratch directory on ext4. The test creates disposable file-backed Pools.

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o size=8m tmpfs /run
  mkdir /run/tidefs
  exec python3 -B validation/fuse-zero-range-growth/symlink_hard_link.py "$@"
' sh TIDEFSCTL SCRATCH
```

The fixture calls `linkat` without following the source symlink. An alias
shares the symlink inode and link count; it does not change the referent.
It checks a dangling target with raw non-UTF-8 bytes as well as an existing
referent. After unlinking the original name and syncing both directories,
it kills the FUSE owner and checks the surviving inode, link count, and
target on reimport. A final unlink survives clean read-only reopen. Use
`--reference` to require the old `EOPNOTSUPP` on TideFS while ext4 succeeds.

## Unlinked symlink targets on held descriptors

Use the same private mount command and ext4 scratch directory as for
[symlink hard links](#symlink-hard-links), but run `held_symlink.py`.
The fixture opens both names with `O_PATH | O_NOFOLLOW` without reading
the target. After the last unlink, `readlinkat(fd, "", …)` returns the
exact target bytes, including a non-UTF-8 byte in the longer target. Both
pathnames return `ENOENT`. The test recreates the first name with a new
inode and different target, closes one old descriptor, and reads the old
target through the other. Only the replacement survives clean read-only
reopen. The fixture runs against ext4 and local TideFS in strict and
kernel writeback modes. Use `--stock` to require `ENOENT` on the held
TideFS descriptors while ext4 succeeds.

## Final regular-file attributes after an unlinked writer closes

Use the same private mount command and ext4 scratch directory as for
[symlink hard links](#symlink-hard-links), but run `orphan_close_attr.py`.
The fixture keeps an `O_PATH` descriptor while a writer unlinks the
file, appends data, changes its mode, syncs, and closes. After the
writeback attribute TTL expires, the held descriptor must report the
final size, mode, and modification time with zero links, even after
pathname reuse. Use `--stock` to require the old mode in both profiles
and the old size and modification time in strict mode.

## Regular-file attributes after unlink

Use the same private mount command and ext4 scratch directory as for
[symlink hard links](#symlink-hard-links), but run `held_regular.py`.
The fixture covers regular files made with `CREATE`, `MKNOD`, and a
hard-link alias. It closes the writable descriptor before unlink and
checks that each `O_PATH` descriptor reports the original identity and
size with zero links, even after the writeback attribute TTL expires
and the name is reused. Use `--stock` to require `ESTALE` on stock
writeback while strict mode and ext4 retain the old attributes.

## FIFO and Unix-socket attributes after unlink

Use the same private mount command and ext4 scratch directory as for
[symlink hard links](#symlink-hard-links), but run `held_ipc.py`.
The fixture opens `O_PATH` descriptors to a FIFO and a pathname Unix
socket, with and without hard-link aliases. After the last unlink and
expiration of the writeback attribute TTL, every held descriptor must
report the original inode, type, mode, and ownership with zero links.
Recreating the original name must not change the held descriptor's
identity. Use `--stock` to require `ESTALE` on stock writeback while
strict mode and ext4 retain the old attributes.

## Directory attributes after rmdir

Use the same private mount command and ext4 scratch directory as for
[symlink hard links](#symlink-hard-links), but run `held_rmdir.py`.
The fixture opens an `O_PATH` descriptor immediately after `mkdir`,
removes the empty directory, and waits past the writeback attribute TTL.
The held descriptor must still report the original inode and mode with zero
links, even after recreating the pathname. The old pathname itself must
return `ENOENT` before recreation. Use `--stock` to require `ESTALE` on
stock writeback while strict mode and ext4 retain the old attributes.

## Access checks after unlink and rmdir

Run `held_existence.py` with the same private mount command and ext4
scratch directory. It holds only `O_PATH` descriptors and runs
`faccessat2(AT_EMPTY_PATH)` as an unprivileged user. After removing the
file or directory, the original descriptor still passes `F_OK`. The
kernel's `W_OK` decision follows the original mode or named-user ACL,
including after the pathname is reused with different permissions. Use
`--stock` to require `ENOENT` on the detached TideFS descriptors.

## Access checks after the last ordinary close

Run `last_close_acl.py` with the same private mount command and ext4
scratch directory. It adds or removes the access ACL on an unlinked file
or directory while two ordinary handles are open. After the last handle
closes, the held `O_PATH` descriptor must report the final mode and use
the final ACL, even after the name is reused. Use `--stock` to check the
old behavior: only the regular file with a removed ACL keeps working;
the other three cases return `ENOENT`.

## Filesystem statistics after unlink

Use the same private mount command and ext4 scratch directory as for
[symlink hard links](#symlink-hard-links), but run `held_statfs.py`.
The fixture keeps `O_PATH | O_NOFOLLOW` descriptors to a regular file and
symlink, unlinks both, and recreates the names. It checks that `fstatvfs`
reports the containing mount's geometry before and after unlink, while
looking up the old pathname before recreation returns `ENOENT`. The
quota-limited named mount must report its own limit, not the Pool root's
capacity. Use `--stock` to require `ESTALE` on the detached TideFS
mount descriptors while ext4 continues reporting filesystem statistics.

## FIFO and Unix socket hard links

Use the same ext4 scratch directory and private `/run` as above, replacing
`symlink_hard_link.py` with `ipc_hard_link.py`. The fixture sends bytes
through both names of a FIFO and connects to a bound Unix socket after
removing the original name. It syncs the directories and kills the owner,
then verifies the surviving types, inode identities, permissions, and link
counts. A closed socket has no listener after reimport. A final unlink of
each alias survives read-only reopen. Use `--reference` to require both
old TideFS refusals while the same IPC transfers succeed on ext4.
