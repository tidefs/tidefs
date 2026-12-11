# Canonical filesystem seed

## Experimental shared RAM for clustered directory handles

On an isolated Linux guest with a fresh private tmpfs at `/run`, run the
cluster-enabled experimental CLI with:

```sh
sudo unshare --mount --net --propagation private sh -c '
  mount -t tmpfs -o mode=0755 tmpfs /run
  python3 validation/clustered-filesystem/voter.py "$1" "$2" \
    --mounted --shared-directories --directory-host-ram
' sh CLI NEW_WORK_DIR
```

The test gives ordinary FUSE and clustered FUSE one shared host RAM
slot. While ordinary FUSE holds it, clustered FUSE refuses new directory
opens with `ENOMEM` but still serves exact direct file reads. In the
reverse order, ordinary FUSE serves exact reads without retention. The
test then verifies stable open directory listings across rename, refusal
under a minority, and exact recovery after all three voters restart.
Closing the last directory handle returns the RAM cell without unmounting
or returning the writer grant. The mount can reacquire it later.

This test exercises host-slot contention. To check the 128 KiB capture
limit, replace `--shared-directories --directory-host-ram` with
`--directory-capacity configured`. For the control, use
`--directory-capacity no-policy` with the same CLI and a new work directory.

| Linux `7.0.0-44-generic` artifact | SHA-256 |
| --- | --- |
| Experimental CLI | `24c7265ad4d828ca96dfb89adfd3652379f202e6b38fff5387daee995cc51023` |
| Shared host-slot log | `e51547fa7da279a1b611552011b210b684ed9b3d85210cd3e15ad20fa51638e0` |
| No-policy regression log | `47289afe2aa2cf5f2cb12f2e193c1cf4c58d4bc33e85e1eb789ad35e0b97c585` |

In two runs with the policy, the test held 32 distinct directory
snapshots and got `ENOMEM` on the 33rd, below the 64-handle limit. An
extra handle shared the first snapshot. Closing only one of its handles
did not free space; closing both admitted the refused snapshot without
unmounting. Existing name and inode pairs and direct file reads stayed
exact. The no-policy control admitted all 40 snapshots in both runs.
Both arms refused reads during a minority, recovered after all three
voters restarted, and handed off to a successor that read exact data.

| Capture limit log (both run orders) | SHA-256 |
| --- | --- |
| Configured | `3d2b24bd37ec6557d55eec4f83bcfddce9a43fc2a3133f3d1161de4ff0d1cb49` |
| No policy | `fbf3ddb27f6b793a0fa1a0fd020ebbc02940e3fe251f269db69ae3b26848d824` |

These tests do not measure process RSS, cluster-wide residency, or
performance against OpenZFS. The runtime remains experimental.

### Compare warm directory open and enumeration

Run the timing fixture as root on an isolated Linux guest with `/dev/fuse`,
OpenZFS, and a C compiler. It creates and destroys its own file-backed
three-way OpenZFS mirror. Pass the experimental CLI and a new work
directory on scratch storage:

```sh
sudo env TIDEFS_TEST_ISOLATED_ZFS=1 \
  sh validation/clustered-filesystem/directory-timing.sh CLI NEW_WORK_DIR
```

The same consumer holds one directory handle open, warms the directory
eight times, then times 96 open, `getdents64`, and close operations in
sequence. Each operation checks all names and their inode numbers except
the mount-root `..` inode. The clustered arms run three authenticated
voters and keep their per-request quorum checks. The local mirror is a
reference for the same operation, not a quorum-equivalent filesystem.

All nine runs passed on Linux `7.0.0-44-generic` with ZFS tools `2.2.2`
and module `2.4.1`. The clustered arms also passed minority refusal,
all-voter restart, and authenticated handback after timing.

| Round (execution order) | Configured ops/s / p95 ms | No policy ops/s / p95 ms | Local OpenZFS ops/s / p95 ms |
| --- | ---: | ---: | ---: |
| 1: configured, no policy, ZFS | 212.254 / 6.354 | 221.903 / 5.850 | 40,878.983 / 0.035720 |
| 2: no policy, ZFS, configured | 218.439 / 6.160 | 222.384 / 5.985 | 38,452.634 / 0.039878 |
| 3: ZFS, configured, no policy | 205.565 / 6.249 | 200.158 / 6.562 | 42,430.564 / 0.035205 |
| Median | 212.254 / 6.249 | 221.903 / 5.985 | 40,878.983 / 0.035720 |

The configured arm was slower in two rounds and faster in one. This
does not isolate a policy cost or qualify clustered FUSE for release.
The anchor keeps the RAM cell live; these timings do not measure the
first cell reservation, pressure, or the last handle's release. The ZFS
batches lasted about 2–3 ms, too short to establish host steal time.
No xfstests rows or writes were timed.

| Timing artifact | SHA-256 |
| --- | --- |
| Nine-run log | `a228eb6dfa9044ac4694c3630522c9b3911d22eea3567a83782f341895f6d07e` |
| C consumer binary | `dd76b126e5d73af0e23f80707f4ce86a2a16dd0af701999e0940bad7fd745b6f` |

### Attribute confirmation and reply time

Build the experimental trace-enabled CLI and run this fixture as root
on an isolated Linux guest. It uses the same warm consumer with the RAM
policy enabled and runs the same binary with tracing off and on:

```sh
sudo sh validation/clustered-filesystem/directory-trace.sh CLI NEW_WORK_DIR
```

The holder stops each confirmation clock before local reply work and
writes the bounded trace after unmount. The parser selects the 96 timed
handles, excluding the anchor, warmups, and subsequent recovery checks.

In both Linux `7.0.0-44-generic` trace runs, every timed handle fetched
one page at offset zero and asked for another at offset 16 to establish
end-of-directory. Both requests waited for fresh confirmation, as did
the directory open.

| Traced handler part | Run 1 median / p95 (ms) | Run 2 median / p95 (ms) |
| --- | ---: | ---: |
| Open confirmation | 1.659 / 1.817 | 1.564 / 1.715 |
| First page confirmation | 1.612 / 3.944 | 1.538 / 3.676 |
| End-of-directory confirmation | 1.594 / 1.719 | 1.471 / 1.637 |
| Sum of confirmations per handle | 4.883 / 7.326 | 4.607 / 6.999 |
| Sum of local work and replies per handle | 0.078 / 0.115 | 0.074 / 0.101 |

Confirmation accounted for 98.4% of traced handler time in both runs.
It includes the holder's full observation call; the trace does not
separate transport, voter work, or response verification. It also does
not account for time outside those handlers. End-to-end p95 was
9.512/9.523 ms with tracing off/on in the first pair and 9.129/9.178 ms
in the second. Both pairs passed exact enumeration, minority refusal,
all-voter restart, and authenticated writer handback.

| Trace artifact | SHA-256 |
| --- | --- |
| Experimental trace CLI | `7e26738acb394d0e1e5a9bf9e6a1471ea791fabe250a8f6182f54331216cc0b3` |
| First pair log | `9b557580a79c82e68c1f87586a80fde04fd0ba9e7bccd32a633f35ab0edf6019` |
| Second pair log | `f2e72404860f05c59dbf58005a032a94d61a01ef0ae7125ee2befff32da5e082` |

## Run the seed fixture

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
The inspected member must be append-only or reclaimable, have intact retained roots, and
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
starts without that option. With dedicated holder listeners and an enrolled
writer, `cluster filesystem-mount` serves the canonical FUSE profile for
lookup, directory listing, reads and rename to a vacant name. It does not open a local member.

Pass `--interrupt-waiter` to stop a queued FUSE successor with
`SIGTERM`. It must confirm withdrawal before the existing mount is
unmounted. A third, separately enrolled holder must then mount and
read the unchanged file. To shut down an already mounted writer, use
`umount`; the handoff signal handling only covers the queued wait.

Pass `--mount-refused` to test grant return when Linux rejects FUSE
setup. The fixture replaces `/dev/fuse` with `/dev/null` in the first
holder's private mount namespace only. The command must report the
setup error, then let a distinct enrolled holder mount with the real
FUSE device and read the unchanged file.

Pass `--mounted` to `voter.py` to run actual FUSE rename with an open file
descriptor, minority refusal, cold readback and committed grant return.
A directory kept open across rename retains its captured name order and
cookies; a fresh open sees the new name. Both opens require quorum on every
page, including after a voter restart. Add
`--reply-cut retry` to withhold the encrypted rename reply, then use `fsync`
on a retained descriptor to retry the exact pending request. It must not
append or republish the already committed rename. For rename, this sync
uses the retained directory descriptor and must fail if only one voter
remains. `--reply-cut abandon`
unmounts without resolving it, restarts all three voters, and checks that
the replacement is still refused. The error names the old holder,
incarnation, grant, access mode, recall flag and the applied index. The test
checks that the only new entry was the refused attempt and that no member
changed. The report is available only for the caller's own recorded `Busy`
write attempt and only after a fresh leader read barrier. `unknown` is not
an empty list or a fence receipt; a stale attempt never names a holder.
Use a new empty work directory for each run. These controls are only for the
isolated test namespace, not service configuration.

Add `--observe-stream` to count holder-to-voter TLS connections across 64
verified reads on one file descriptor. The relay closes the warm stream
and the next read must reconnect and return the same bytes. An idle
stream must also rotate; the workload then proceeds through the existing
minority, cold restart, and handback checks. The relay never terminates TLS. The framed observation protocol
uses `tidefs-filesystem-observe/2`. Deploy the holder and all voters from
the same package; the older EOF-delimited observation protocol is not
negotiated. The on-disk format and mutation protocol are unchanged.

Add `--overwrite` to replace bytes in an existing file without extending it.
The workload checks an identical-byte write, an out-of-range write refusal,
and unchanged file identity. It can also drop the encrypted write reply
with `--reply-cut retry` or `--reply-cut abandon`. Use `--resize` to test extending `pwrite` with zero fill, `truncate`, atomic
`O_TRUNC`, and `ftruncate` across reply loss and voter restart. After a lost
size-changing reply, `fsync` resolves the selected edit but the attachment
refuses further mutation because Linux still has the old inode size; a clean
remount obtains the committed size. The flat file profile caps size at 4,032
bytes. Append and file creation remain outside this mounted profile.

Use `--mounted --measure-overwrite 96` for a diagnostic comparison of
serial six-byte overwrites followed by `fsync`. It excludes eight warmup
pairs, reports pairs per second and p95, and verifies guarded bytes and
inode identity before restarting all voters. A different holder must see
the exact result after recovery. This is not a matched OpenZFS gate.

## Clustered virtiofs

Run this fixture as root in a disposable Linux guest with `/dev/fuse`,
QEMU for AArch64, a static AArch64 cross compiler, and an ARM64 kernel
with virtiofs built in or available as a matching module. Use a fresh
output directory on supported local storage. Use the same `tidefsctl`
binary for provisioning, all voters, the guest worker, and the host
FUSE successor:

```sh
unshare --mount --propagation private --net \
  python3 validation/clustered-filesystem/voter.py \
  "$TIDEFSCTL" "$OUTPUT" --virtiofs \
  --guest-kernel "$ARM64_IMAGE" --guest-busybox "$ARM64_BUSYBOX" \
  --guest-module "$ARM64_VIRTIOFS_KO"
```

Omit `--guest-module` if the kernel has virtiofs built in. The fixture
passes a connected QEMU control socket and a sealed memory object over a
private `SOCK_SEQPACKET` `TFS1` handoff to `cluster filesystem-guest`.
The worker has no voter-disk path. The Linux probe keeps its file open
through overwrite, resize, rename, and temporary loss of two voter
processes. It requires `EIO` on read, uncached lookup, and sync without a
majority. After recovery, it checks exact bytes, unmounts and stops the
VM. A second authenticated holder then verifies the committed name and
bytes through host FUSE. This is not a voter-machine or power-loss test.

Run again in a fresh output directory with `--virtiofs-lost-reply` in
place of `--virtiofs`. In this run the relay withholds the edit reply
without terminating TLS. The guest must report `EIO`; the test stops
QEMU and restarts the voters. It verifies one committed edit, no return,
and refusal of the successor's mount with the exact old reservation.
This case does not exercise recovering that unresolved attachment.

Run `--virtiofs-retry` in a fresh private network namespace to keep the
old guest alive and resolve the lost edit. After the write returns
`EIO`, the guest calls `fsync` on the same descriptor and reads the
changed byte. The fixture checks that retry changes no log index or
member bytes. After clean teardown, a distinct FUSE holder must read
exactly the same data.

Run with `--virtiofs-recall` to test transfer while the first VM remains
alive. The successor requests recall with `cluster filesystem-mount
--handoff-timeout 15`. It may mount only after the old grant returns.
The fixture keeps the successor mounted as the old guest attempts another
write, stops the old VM, and checks that no journal index or member
bytes changed during the stale attempt. The original guest can block
instead of receiving an I/O error after backend disconnection. Its
supervisor must stop or reset it before reusing that mount.

## Dedicated Linux block members

`cluster filesystem-seed`, `cluster filesystem-enroll`, and `cluster voter`
can open a dedicated Linux block device containing an existing canonical
canonical member. Pass the device node itself, not a symlink. Both labels
must match the device capacity, and the logical sector size must divide
4 KiB. Seed and offline verification also take an exclusive local block
claim. This claim excludes other kernel claimants on that host; it is not a
controller fence, and the deployment must exclude all other access to the
storage.

To provision a device, report the logical root of the offline regular-file
seed, then install it on a dedicated, all-zero block device with exactly the
same capacity:

```sh
tidefsctl cluster filesystem-seed "$pool/$fs" \
    --canonical-member "$member" --devices "$seed"
tidefsctl cluster filesystem-install-seed "$pool/$fs" \
    --canonical-member "$member" --devices "$seed" --root "$root" \
    --target-device "$device"
```

Set `root` to the verified digest returned by the first command. The installer
preserves the source member identity, so use the source only offline and never
attach both copies as voters. The installer syncs and compares the transferred
payload before writing the two labels, and verifies the installed member. It
does not create a journal or admit the device to a roster; use
`filesystem-enroll` for that step. If installation is interrupted, the device
may be nonblank and unusable. Inspect it offline; a nonblank target is never
silently overwritten.

## Separate Linux VM recovery

Run `machine.py` in private mount and network namespaces on a Linux test
host with `/dev/fuse`, KVM, static BusyBox, QEMU, GNU cpio and gzip, OpenSSL,
e2fsprogs, and a C compiler with static libc. The kernel needs built-in
virtio PCI, block and network, ext4, devtmpfs, and FUSE. No guest has a
network connection outside the test switch. Supply a fresh output directory
for each run. Add `--raw-members` to install and enroll through private
4 KiB-sector loop mappings, then boot each voter with a separate 4 KiB-sector virtio
block member. The journal stays on the ext4 state disk. This variant needs
`losetup` and permission to allocate test loop devices and a block alias.
It checks wrong-capacity and competing-claim refusal before boot and verifies
the final raw member against its original journal after the cut. Add
`--seed-install-cut` (requires `strace`) to kill the installer during payload
writes and check that the resulting device cannot be selected as a seed.

Use `--raw-members --member-mib 512 --measure-raw-frontier --expect-bounded`
to require less than 1 MiB of member reads before service and in the first
mounted edit. Use `--expect-foreign-window-refusal` to check that enrollment
verification rejects an intact seal from another voter, without changing
media. These checks do not bound Raft journal replay or certify device loss.

New enrollments publish a lifecycle leaf that requires two append-window
sectors. Cold recovery starts beyond the greatest intact enrolled limit; it
never scans or reuses the abandoned reservation. Normal writes reserve up to
32 frames at a time, syncing and verifying each copy before using the credit.
Cold takeover can burn unused credit. Re-enroll from a verified unbound seed
for this validation; the older, unbounded enrollment format cannot start a
voter on this package. This profile does not reclaim the append arena.

```sh
python3 validation/clustered-filesystem/machine.py \
    /path/to/installed/bin/tidefsctl /path/to/vmlinuz /path/to/busybox /path/to/output
```

The default kills the leader VM after `rename` and `fsync` succeed. Add
`--overwrite` for `pwrite` or `--resize` for an extending `ftruncate`.
Add `--reply-cut` to withhold
the authenticated reply and kill that voter
before FUSE sees it. The original consumer must see `EIO` and recover with
`fsync` through the surviving pair: on the directory for rename, or the open
file for overwrite and resize. Both runs verify
readback after restarting all voters on their original disks, committed grant
return, and replacement writer readback. The offline check uses copies of
the disks to verify each member/journal pair contains exactly one committed
mutation. These are VM cuts on a shared physical host, not physical power cuts.

Use `--raw-members --overwrite --minority` to stop two voters after an
acknowledged overwrite and sync. The original file and directory
handles must refuse I/O (`EIO` on read, write, and both syncs). Stop the
last voter, then boot all three on their original media without restarting
the holder. The retained file handle and a fresh open must see the exact
bytes and inode. After grant return and replacement readback, verify each
cold member and journal contains only the acknowledged edit.

Use `--raw-members --replay-cut` for a second crash during recovery. The
first cut stops one follower before the catalog-changing backup descriptor
write. Its original journal already contains the committed edit, while the
other two voters acknowledge the mounted edit and sync. The second cut
restarts that follower on its original disks and stops it during cold
replay, after the new backup has synced and read back but before the
primary is written. The VM-only preload shim checks the device and catalog
placement so it does not stop at an allocator-only takeover. The runner
compares the committed edit across both cuts and checks the exact backup
sector survives and is mirrored on the final restart. It also checks the
surviving and cold quorums, clean grant return, fresh mounted readback and
each member's apply cursor. This option runs separately from `--reply-cut`
and `--measure-raw-frontier`. Add `--abandoned-frame` to plant a nonzero
frame within the original voter’s reservation after the first cut. The
second cut checks that replay placed the new catalog beyond that reservation
and did not overwrite the abandoned frame.

Add `--repair-full-window` to run the replay cuts on 2.25 MiB raw members.
The second cut must leave the entire append reservation sealed. Cold
startup completes the selected root copy in place, without appending a
frame or allocating another generation. The fixture compares the complete
image and allows only the exact root sector to change. This does not
reclaim space for subsequent edits.

Run `voter.py --mounted --exhaust-overwrite` for the low-capacity FUSE
case. Linux overwrite and truncate must return `ENOSPC` without changing
any member bytes. Existing file descriptors, sync, cold readback and grant
return must still work. Add `--exhaust-reply-cut` to drop the protected
reply for the first refused write and resolve the exact result through
`fsync`. The admission check uses the leader's verified append budget;
it does not yet verify follower capacity before an edit is committed.

`voter.py --mounted --reclaim-follower` uses a smaller reclaimable member
for voter 2. A fixed-size overwrite workload fills that voter's append
area, advances while it is stopped, and then checks catch-up with the same
member and journal. The test stops the large leader and checks that the
remaining pair can read the last fsynced bytes and continue writing. This
case does not migrate an append-only member or admit an oversized live set.

Add `--reuse-cut` to `machine.py --raw-members --replay-cut --overwrite`
to test slot reuse on a compact reclaimable member. Seven fsynced writes
leave too little append space for the eighth, which stages six frames below the
previous frontier. The fixture kills the follower VM before the backup
root write and verifies its prior graph from a read-only block device. It
kills that VM again before the replayed primary write, then checks that
cold recovery changes only the missing root sector. All eight committed
records must match across voters. The original FUSE descriptor and the
replacement holder verify the final synced bytes. These are VM cuts,
not physical media power-loss tests.
