# Sync a held directory after replacement rename

On a disposable Linux FUSE guest, run this test as root with Python 3,
`unshare`, and ext4-backed private scratch space for one sparse 256 MiB
test member at a time:

```sh
sudo validation/mounted-held-directory-sync/run.sh /path/to/tidefsctl /path/to/scratch
```

The test holds a descriptor on each directory, then renames `source` over
`destination`. The displaced descriptor retains its original inode with
zero links, and `fsync` on that descriptor succeeds. Plain `rmdir` still
returns `ENOENT` on sync of a destroyed inode; this test does not extend
that inode's lifetime. An ext4 control confirms that Linux can sync a
displaced directory without using its former name.

The test explicitly syncs one patterned file, then creates a second file
without syncing or closing it. It syncs the moved directory using the
original descriptor, then kills the verified TideFS owner immediately
without syncing its parent. A fresh ordinary read-write import checks
all names, inode numbers, types, modes, sizes and bytes twice. This tests
owner loss, not physical power loss. The focused Rust test separately
checks that syncing the clean displaced inode does not publish pending
changes in its replacement.

To reproduce the earlier failure, pass `reference` as the third argument
with `tidefs/tidefs@400a117c`. That arm requires `ENOENT` on the retained
displaced descriptor, then checks the same recovery of the moved inode.
