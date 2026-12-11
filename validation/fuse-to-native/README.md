# Canonical FUSE and native Linux VFS handoff

Start with the installed `tidefsctl`, its native VFS module and the kernel
that module was built for. In a disposable Linux KVM host, run:

```sh
python3 validation/fuse-to-native/run.py \
    "$cli" "$kernel" "$busybox" "$vfs" "$new_scratch" \
    --accel kvm --neighbor-ublk builtin --descriptor-cut backup
```

Run again with a fresh scratch directory and `--descriptor-cut primary`.
The host needs static BusyBox, Python 3, QEMU, `mkfs.ext4`, `debugfs`, `cpio`,
`gzip`, and a C compiler with static libc. Replace `builtin` with the
matching ublk module path if ublk is a module.

The fixture zero-initializes one append-only ext4 file with the installed
CLI, creates the test inode and its hard link through FUSE, and verifies
an indexed ublk volume on the same member. A Unix socket serves only the
scratch disk. After native mount and seed sync it withholds the first
(backup) or second (primary) descriptor write and leaves the request
unanswered until the host kills QEMU. The disk endpoint honors flush and
FUA on preceding requests. The installed native module is not instrumented.

The host compares the before and after member images: exactly five new
frames, with either no new descriptor or the exact successor in the backup
slot. The cold FUSE mount is read-only and requires the expected digest.
It checks bytes, inode and hard links, then the host compares the whole
member again to verify that cold readback did not repair or mutate it.
The test does not model a partial sector write or physical power loss.
`--native-overwrite` without `--descriptor-cut` is a separate cut after
acknowledged `fsync`; without either flag the fixture checks read-only
handoff and corruption refusal.

Add `--handback` to test returning to writable native service after either
cut. Direct native write admission must refuse the interrupted state.
Descriptor repair alone is not a takeover: it does not reclaim the
abandoned suffix, and it refuses the interrupted rotation when both slots
contain different valid copies. The fixture takes over through writable
FUSE using the cold-verified digest, checks the selected bytes, unmounts
FUSE, and gets the new digest with `pool status`. It mounts native writable
again, fsyncs a different overwrite, and cuts the VM again. Cold FUSE
verifies the second write; raw comparisons check that takeover and the
second write did not overwrite old or staged frames.

Use `--native-truncate` instead of `--descriptor-cut` to check shrink,
zero extension, `O_TRUNC`, and a later same-size overwrite through open
hard links. The fixture also checks oversize and unsupported-attribute
refusal. It cuts after the final `fsync` and verifies exact bytes, lengths,
and inode identity through read-only FUSE.

Use `--native-rename` to check vacant and occupied destinations, no-replace,
exchange, and same-inode no-op. The fixture holds both inodes across
replacement, checks a displaced inode both with and without a surviving
link, and then cuts the VM after sync. Read-only FUSE checks the exact
post-rename namespace and bytes on the same member.

Combine `--native-rename` with `--descriptor-cut backup` or `primary` to
interrupt a replacement while both source and destination descriptors are
open. The guest waits before calling `rename`; the host arms the cut and
kills QEMU with the descriptor write still unanswered. In both runs exactly
five new frames reach the member. Cutting before the backup preserves the
old source and destination; cutting before the primary selects the backup
and recovers the moved source without its old name. Read-only FUSE must
open the exact digest, verify the complete namespace, bytes, inode identities
and link counts, and leave the entire member unchanged. The rename rows do
not support `--handback` or `--native-takeover`, or simulate electrical power
loss.

Use `--native-append` to race two vectored writes through hard links and
check each open description's offset, `RWF_APPEND`, and short writes at the
caller and file limits and after a user-buffer fault. After the VM cut,
read-only FUSE must recover the exact pre-cut append order and bytes.

Use `--native-create` to check private regular-file birth and writable
reopen, exclusive collision refusal, and the bounded directory limit.
The fixture replaces names while keeping displaced inodes open, then cuts
the VM and checks the new names, inode identities, and bytes through FUSE.

Use `--native-links` to check shared inode identity and writes across aliases,
last unlink with open descriptors, and cold recovery of only the remaining
namespace. The fixture also distinguishes linking a still-live inode by an
open descriptor from trying to revive an inode that has no names left.

Use `--native-extend` to test positioned writes across and beyond EOF,
zero-filled gaps, and short writes at the task and one-frame size limits.
After a VM cut, the fixture reads the complete acknowledged image through
both aliases on read-only FUSE.

Use `--native-takeover` with `--descriptor-cut backup` or
`--descriptor-cut primary` to recover without a writable FUSE mount.
The native mount rejects the wrong digest and holds the member lock through
recovery and the next write. The verifier checks the exact descriptor pairs,
unchanged retained and staged frames, and the final bytes after a second VM
cut. `--handback` still tests recovery through writable FUSE separately.

Add `--cut-recovery` to interrupt native takeover before its primary
write reaches the backing disk. Starting from a cut before the original
backup, this leaves a durable allocator reservation and its backup. Starting
from a cut before the original primary, it leaves the exact original backup
and no new frames. In both cases FUSE reopens the exact digest read-only
before a native retry writes, syncs and survives another VM cut.

Use `--native-syncfs-fence` to check the bounded native writer's mount-wide
sync result. The fixture requires a clean file `fsync` and `syncfs` first.
It then changes one byte of a selected data frame on its disposable virtual
disk, below the mounted writer. The read, file `fsync`, and `syncfs` must all
return `EIO`. The fixture restores that byte and opens the original root
digest through a fresh read-only FUSE mount to check bytes and hard-link
identity. This tests fence reporting, not media repair or power loss.
