# Leader loss with a live reader on a fourth guest

A majority can replace a stopped leader without releasing its outstanding read
grant. This check puts each voter on a separate Linux kernel and both holders
on a fourth guest. It uses the pool's TLS voter transport and holder services,
not the in-process Raft test network.

## What the client checks

1. Write a random 4 KiB block, obtain a committed receipt, and return the
   write grant. Under a new read grant, stage a read of that block without
   copying it to the caller. Queue the next writer and observe `Draining`.
2. Stop the VM that issued the waiting ticket. After the host confirms the
   stop, contact only the two survivors. The new leader must report the same
   ticket. Publishing the old read must fail and leave its destination intact.
3. Drain the reader. Even with a local return permit, retrying the writer must
   still produce `Waiting`. Deliver the permit, acquire the writer grant,
   read the original block through the new leader, and commit a new write.
4. Stop the other surviving voter, leaving the new leader reachable. A fresh
   authority-backed read must fail without modifying its buffer. A new write
   must not receive a commit receipt. A missing receipt is an unknown outcome,
   not a promise that the log contains no pending entry.

The host acknowledges a stop only after it has reaped that VM runner by
`SIGKILL` and disconnected its private Ethernet port. It counts TCP packets by
port and direction, including replies, without recording payloads. It checks
bidirectional traffic between the surviving voters after the first stop and
between the client and the sole voter after the second. The Rust client checks
the authenticated results; the counters do not establish commit or leadership.

## Run with disposable guests

Build `socket_quorum` for your guest architecture (`cargo test --locked -p
tidefs-pool-log --test socket_quorum --no-run`). Generate credentials on a
trusted provisioning machine. Keep this directory and the guest images private:

```sh
export TIDEFS_TEST_PROVISION_DIR=$(mktemp -d)
cargo test --locked -p tidefs-pool-log --test socket_quorum -- \
  --ignored --exact process_trio::four_guest::provision
```

Give each guest **only** its own `guestN.bundle`. On a private Ethernet link,
assign `192.0.2.N/24` to guest N and bring up loopback. Voters 1–3 listen on
TCP 19201 (Raft) and 19202 (holder RPC). Each has its own service and voter
keys, the public roster, and its own empty writable filesystem. Guest 4 has
only holder keys and public service pins. It has no voter handle or access to
any voter filesystem. The first voter bootstraps the static three-voter group.

On each guest set `TIDEFS_TEST_GUEST_BUNDLE` to the local file. Run the tests
in the foreground with a writable current directory and `TMPDIR` on a local
filesystem supporting locks, atomic rename, and fsync. No RDMA or ublk device
is needed. The `socket_quorum` test binary takes these arguments:

```sh
# Each voter guest (the private bundle selects the slot)
socket_quorum --ignored --exact process_trio::four_guest::voter --nocapture
# Holder guest, with an independent bidirectional serial console
socket_quorum --ignored --exact process_trio::four_guest::client::takeover --nocapture
```

The test-only serial lines `S9-STOP-VOTER N` and `STOPPED N` synchronize the
fault; they are not cluster RPCs. The [private-link runner](../../../crates/tidefs-pool-log/tests/four_guest/private_link.py)
starts and stops only its own four VM processes. Its companion `boot.m` targets
Apple Silicon and the Virtualization framework. Compile it with `clang -fobjc-arc
-framework Foundation -framework Virtualization` and sign the local executable
with the `com.apple.security.virtualization` entitlement. Supply a compatible
Linux kernel and four initrds named `guest1.gz` through `guest4.gz`. Each initrd
must configure its private address, print `S9-BOOT-ID=$(cat /proc/sys/kernel/random/boot_id)`
with `echo`, and run the matching test on the serial console. On exit, print
`S9-QUORUM-EXIT=$?` and power off. Pass the boot executable, kernel, image
directory and a **new** log directory to `private_link.py` in that order.

## Stop a voter between Linux block writes

Keep the same three voter images, holder bundle and private-link runner. In
**guest 4 only**, enable io_uring and ublk, provide `/dev/ublk-control`, and
start with no ublk exports. Instead of the socket-only client, run:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 delegated_ublk --ignored --exact four_guest_writer::takeover --nocapture
```

Build `delegated_ublk` with `--features delegated-volume` for the guest
architecture. The test checks the service PID, device geometry and writable
flag before using the device. A child opens it with `O_DIRECT`, writes block
1, and observes a completed kernel flush. Guest 4 then asks the host to stop
the voter that granted the writer. After the host acknowledges the stop, the
child writes block 2 **once on the same descriptor**, flushes, and reads back
both patterns and the adjacent hole. Blocks 1 and 2 share a canonical frame.

The device owner requests return on a survivor. The other holder still gets
`Busy` after the device disappears and before the owner confirms the consumer
is gone. After the committed return, a read grant with its own certificate
and an empty cache verifies both blocks and the hole. Stopping a second voter
prevents a fresh cache from reading block 1; the open reader can still publish
its previously verified block 2. Both holders run in guest 4; the three voters
run on separate kernels. This is a cut **between** writes, not loss of an
in-flight write reply or a physical-media flush test.

To leave the writer's return unacknowledged, run
`four_guest_writer::follower_return_receipt` instead. In this variant, the first
device operation after the granting voter stops is a read. Guest 4 first
waits for a survivor to answer a read-only recall poll for the open writer.
This establishes a serving majority without passing the survivor's slot to
the device. On the original `O_DIRECT` descriptor, the child reads back block
1 and checks that block 2 still contains zeros **before** writing block 2.
The test does not require reads to succeed during an election.

After device deletion and consumer confirmation, the writer sends its exact return but does not read the
reply. The separately authenticated reader acquires its grant and verifies the
blocks. The fixture then stops the voter that accepted the return. The writer
gets its **first** release acknowledgement from the only remaining voter by
replaying the same permit. A second replay gives the same index, after the
writer's recall and before the reader grant. That voter cannot start a new
reader return or satisfy a cold read. The sender retains the permit in memory;
this profile does not restart the holder or recover an evicted receipt.

## Live partition and catch-up

To keep all four kernels running, use the same credentials and voter images.
In guest 4, run `process_trio::four_guest::client::partition::rotate` instead
of `client::takeover`. Pass `--partition` before the boot executable on the
`private_link.py` command line. The runner changes the forwarding rules before
it acknowledges each serial request. If two voters elect before the third listener
starts, the runner keeps forwarding traffic and defers the first cut until all
three listeners are ready. It drops all Ethernet frames between the
isolated voter and its peers in both directions. The holder guest keeps its
connection paths to all three voters.

1. Isolate the leader. It can still replay a receipt it already applied, but
   the client receives no decision for a new write. The writer keeps the
   unresolved operation pinned. The other two voters commit the exact retry. A read-only receipt query to the
   isolated voter still misses. The writer resolves its pin only from a matching
   receipt on the majority side. The client can read the changed block there. A read of the previous root
   through the isolated voter fails without modifying its destination.
2. With a reader open, withdraw a writer attempt before submitting it. The
   isolated voter cannot confirm withdrawal; the majority retires the attempt
   without recalling the reader. Queue the next attempt, then isolate the
   second leader and reconnect the first voter. Across that cut, withdraw the
   waiting attempt by sequence. Its replacement still waits for the reader:
   neither cancellation nor local drain releases the reservation. After the
   committed return, the writer activates. Withdrawing that issued attempt
   returns its serial, not a cancellation. The writer reads the changed block
   and commits another write. Replaying the earlier write still returns the
   same committed index, root, status and byte count.
3. Ask the second isolated voter for the latest write receipt. It returns
   an authenticated miss. Restore all links, then query **only that voter**
   until it returns the exact receipt. Neither query sends write data. The client never inspects a log or tells Raft which
   candidate to elect.

This test passed in four fresh four-VM runs. It establishes one observable
write decision for the identical request, not the number of copies of an
uncommitted log entry. The packet counts verify the topology, not replication
or commit. [`QuorumCut.v`](../../../proofs/cluster-delegation/QuorumCut.v)
proves that the previously isolated slot is necessary for a fresh majority
after rotation, assuming distinct authenticated replies from the current
round. The proof does not establish that an election will finish.

Three additional four-VM runs checked `Client::writer_wait` across the second election. Before
rotation, the writer queries the leader for its waiting ticket. The successor
reports the same reader (holder, incarnation, grant serial and recall flag) at
an applied index no earlier than the first report. After the writer withdraws
that ticket and queues a replacement, the majority returns `None` for the old
ticket and still names that reader for the new one. The isolated former leader
can replay a write receipt it applied before rotation, but both wait queries
there return errors. An error is not an authoritative `None` or an empty list
of blockers. No VM stops or loses its client link in this test.

## Cold restart of all three voters

The `--restart` profile tests what the stored log can recover without a live
peer. The holder guest keeps its reader and writer gates; it does not restart.
Each voter has its own 64 MiB disk image on a virtio block device. Before the
stop, a read is staged, its grant is under recall, and the next writer has a
waiting ticket.

1. The host kills and reaps all three voter VMs. The holder cannot connect to
   any voter. No voter retains guest RAM or a listening socket.
2. The host reboots just the former leader on its own image. It reopens its
   log, without bootstrapping. The holder can recover the exact pre-stop write
   receipt through service incarnation 2. A request to the same address using
   incarnation 1 fails, as does a fresh writer-queue request to incarnation 2.
3. The other voters reopen their images. A majority reports the same ticket.
   The staged read cannot publish after recall. The writer still waits after
   the reader drains locally; only the committed return permits a new grant.
   It reads the original random block, commits a new write, and recovers that
   write's exact receipt directly from each voter.

The writer also inspects its ticket before shutdown and after reopening. The
lone voter can replay the old write but returns an error for `writer_wait`.
Once a quorum is back, the writer inspects the original ticket **before**
retrying the queue or refreshing the recall. Its report still names the same
reader, incarnation and grant, with recall requested. Local drain leaves that
row in place. After the committed return, the report is present with no
blockers; after writer activation, the ticket is absent. Neither an error nor
an absent ticket is evidence of an empty blocker list.

Use the provisioning and private-link procedure above. Build guest 4 to run
`process_trio::four_guest::client::restart::all_disks`. Include `virtio_blk`
and ext4 in the voter initrds. For each slot N, supply both `guestN.gz` (runs
`process_trio::four_guest::voter`) and `guestN-reopen.gz` (runs
`process_trio::four_guest::reopened_voter`). Give the two images the same
slot credentials. Run each test from the root of the mounted test disk.

The host creates three exclusive mode-0600 raw images in the new output
directory. It verifies the device/inode pair before reattachment and never
accepts a user-supplied block device. Only the first-boot initrd may create
ext4: first check that `/dev/vda` has 131072 512-byte sectors and starts with
the exact ASCII marker `TideFS/new-disk/1/N` for its slot. The reopen initrd
**only mounts** `/dev/vda`; a missing filesystem or `store/image` is an error,
not permission to format or initialize. The holder still uses private
RAM-backed ext4 storage. New voter transport incarnations are preconfigured;
there is no automatic enrollment or discovery claim.

Four fresh runs of the final client checked seven distinct kernel boots per
run. A transport error during a positive read does not count as success: the
client checks that its output is unchanged and retries the same grant, root,
offset and length against the reopened services. Refusal checks do not retry.
The [crash-replay model](../../../proofs/cluster-delegation/CrashReplay.v)
assumes a preserved committed prefix; it does not prove that the underlying
filesystem or drive survives physical power loss.

## Cold restart of a reader

A rebooted reader can deliver a saved return, but a reboot cannot drain a
pinned read or recover a permit that existed only in RAM. These three profiles
use five VMs. The three voters and the writer
stay live while the host kills and reaps the reader. A fresh reader kernel
mounts the same ext4 disk and refuses to start the burned holder incarnation.
It reads its saved permit **before** connecting to the writer. It gets no
grant number or return bytes from the writer, host or a pre-crash process.

Each run first commits a return for one read grant, then stages a read under a
second grant. The writer queues behind the second grant. The run differs only
in when the reader stops:

| Reader cut | What the writer observes |
| --- | --- |
| `--holder-saved`: the recalled read refuses publication without changing the destination, drains, and the reader checkpoints the second grant's return. | The writer keeps the same ticket while the reader is off and after it boots. Only delivery of the second return lets the writer acquire, commit random bytes and read them back. |
| `--holder-drained`: the staged read refuses publication without changing the destination. The reader obtains the second grant's return permit but neither saves nor sends it. | The replacement twice receives only the first grant's release index. The writer keeps the same waiting ticket for the second grant. |
| `--holder-pinned`: the staged read still has a pin; the disk contains only the first grant's return. | The replacement twice receives the original release index for the first grant. The writer still has its waiting ticket for the second. |

To reproduce, provision a fresh roster using
`process_trio::four_guest::holder_disk::provision` instead of `four_guest::provision`.
Give each guest only its own bundle. Build the first three images as ordinary
voters. In `guest4.gz`, run `holder_disk::writer`; in `guest5.gz`, run
`holder_disk::reader`; in `guest5-reopen.gz`, run `holder_disk::reopened`.
Prefix each test name with `process_trio::four_guest::`. Guests 4 and 5 also
use TCP 19308 on their private link to schedule checks. This connection
cannot release a grant. Give only guest 5 a persistent block device, with the
same first-boot marker, size check and mount-only reopen procedure as the
voter disk test, using slot 5. Run `private_link.py` once per profile with a
new output directory for each run.

The pinned and saved profiles each passed four initial runs. The drained-only
profile passed two fresh runs, with pinned and saved controls. Each run
checked six distinct kernel boots. The
[return-replay model](../../../proofs/cluster-delegation/RecallWorker.v)
proves that a receipt or release for another grant cannot remove the current
reader or activate the writer. The host killed the reader VM either before
checkpointing or after a completed save. The test does not cover a power cut
during a disk flush, physical host loss, or DMA fencing. No RDMA device
participates.

## Scope

Both surviving voters served as replacement leader in the VM-stop runs. The
partition runs additionally cover catch-up of still-running voters, not restart
of a failed voter. The guests used separate RAM-backed ext4 filesystems on one
physical machine. The cold-restart profile tests voter disk images across VM
death on that same host, not a host power cut or independent disk failures.
Only the reader-restart profiles reboot a holder. None gives a failover time
bound or combines a holder restart with RDMA. The [five-guest peer read](five-guest-rxe.md)
stops a voter leader between two completed software RDMA frame transfers. The delegation models describe grant
retention and return; they do not prove Raft or the hypervisor.
