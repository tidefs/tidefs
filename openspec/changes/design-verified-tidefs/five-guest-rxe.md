# Peer-backed canonical block reads and outstanding receives

The installed [clustered ublk procedure](../../../validation/clustered-ublk-cut/README.md)
provisions the canonical volume, voter roster, holder identities and fabric
routes. A cold read obtains a witness from quorum and gets payload only from
its configured peer over RDMA. The source stages bytes from its local voter
member. Local completion is not a committed return and does not fence a lost
owner.

Build `socket_quorum` with `--features delegated-frame-source,delegated-frame-sink`.
In a private Linux kernel with local software RXE, set
`TIDEFS_TEST_LOCAL_RC_GID` to the port's GID and run the ignored test
`canonical::canonical_block_crosses_native_rdma`. It verifies exact reads, SEND completion
on the same flight after an expired wait, and an authenticated stale-pair
request refused before the receive post while both local gates are still open.
The staged warm read cannot publish after recall. The queued writer waits for
both committed returns. The installed tests below cover independent kernels.

## Stop the leader during a Linux direct read

Use the [installed clustered volume runner](../../../validation/clustered-ublk-cut/README.md)
with RXE and `--leader-cut --fragment-leader-cut`. On the canonical volume,
one 4 KiB `O_DIRECT` read must return exact bytes even when the elected
voter stops after the first fragment and before the second pair lookup
reaches it. The runner checks two peer demands, RXE after the stop, and
both read grants returning through the surviving quorum.

The installed `--fragment-recall` case separately checks that a successor
cannot write until a retained Linux opener drains and both grants return.
The canonical `closing_one_device_cannot_return_the_other` component test
covers a different lifetime: a supervised consumer holds an exact copy
after device deletion, and the writer remains queued until consumer exit
allows the last attachment to drain and the holder commits its return.
Neither test revokes copies outside that owner.

## Stop the granting voter before device creation

Use `--leader-cut --attach-leader-cut` with the installed runner. It stops
the granting voter at the reader's first source-pair check, after grant
receipt but before device creation. No RXE has occurred at the stop. The
same CLI process must route the check through a survivor, attach the device,
verify exact direct reads over RXE, and return its grant through quorum.
This bounded case does not promise that every election finishes in time.

## Stop the leader with a receive outstanding

Use the kernel and private network in the [four-guest quorum procedure](four-guest-quorum.md).
Build `socket_quorum` with `--features native-peer-tests` and run the ignored
`process_trio::four_guest::rxe::provision` test with `TIDEFS_TEST_PROVISION_DIR`
set to a fresh private directory. Give each guest only its own bundle, use
`192.0.2.N/24` and the local loopback, and point `TIDEFS_TEST_GUEST_BUNDLE` to
that guest's bundle. Give guests 1–3 separate writable copies of the provisioned
`seed` file as `./member` in their working directories. They run
`process_trio::four_guest::rxe::voter`, not the inline quorum fixture voter.
Install
RXE on guests 4 and 5 and provision their reciprocal GIDs as in the
[two-guest procedure](two-guest-rxe.md). Run
`process_trio::four_guest::rxe::transfer::flight::source` and
`process_trio::four_guest::rxe::transfer::flight::sink` on guests 4 and 5, with
bidirectional serial consoles and the quorum fixture's boot and exit markers.
Run `private_link.py --rxe-flight BOOT KERNEL IMAGE_DIR NEW_LOG_DIR` with
`guest1.gz` through `guest5.gz`. This test uses canonical Pool members, grant
witnesses and RXE, but not the installed Linux block carrier. When embedding a
Cargo-built test binary in an initramfs, omit debug sections or give the guest
sufficient memory to unpack the image.

1. The source prepares the head fragment of committed block 2049 against its
   own witness. The sink posts one receive
   and polls it: pending. The source has the matching encrypted frame and the
   sink's authenticated ready message, but has not posted its send. The host
   stops the voter that answered the source's fresh pair lookup.
2. The replacement majority queues a writer. The sink observes recall and
   still sees a pending receive. It cannot return the grant. The switch checks
   that it has forwarded no RDMA data before this point. The source has not
   yet observed **its own** recall, so its local gate admits one send.
3. The sender lets its wait budget expire without polling. Its recall reports
   `Draining`. A second wait on the same SEND observes the local completion and
   permits the source to return its grant. The writer still
   waits. The sink matches the receive completion and verifies the frame, but
   the closed grant prevents the cache insert and the copy. The output buffer
   stays unchanged. The writer still waits after the sink obtains its local
   return permit. Only the sink's committed return allows the writer grant.
4. The writer returns without changing the root. The sink acquires a new
   reader grant and checks the same cache, without a payload fetch: the exact
   frame is still missing. A timeout, provider error or malformed frame would
   not satisfy the test.

### Recall the source before it submits the prepared send

Run the same `flight::source` and `flight::sink` guest images with
`private_link.py --rxe-no-send`. The switch selects the order; only a poll of
an authenticated voter closes the source grant. With the sink receive posted
and both grants recalled, the source attempts its prepared SEND. The local
gate refuses it before the provider post. The source can then return its own
grant, but the writer still has the same waiting ticket.

The sink sees the receive still pending after the source return. It requests a
flush and remains pinned until it consumes the matching flushed work completion
from its own queue. No bytes reach the application or cache. Only the sink's
committed return admits the writer. Three fresh runs saw no RoCEv2 packets
between the guests. The late-send profile above, using the same images, saw
traffic in both directions. Neither test establishes physical NIC behavior.

## Stop the source before its send

The sink can return its own grant after a definite local flush. It cannot
return the dead source's grant. Four fresh five-guest runs checked this with
all three voters live. No RDMA data packet crossed the guest link.

Use a new private provisioning directory and the `provision_loss` test in
place of `provision`. Guest 4 gets only the source identity; guest 5 gets the
writer and sink identities. Do not mix the two bundle formats. Use the same
network and RXE setup, running these endpoint tests:

```text
process_trio::four_guest::rxe::transfer::loss::source
process_trio::four_guest::rxe::transfer::loss::sink
```

Run `private_link.py --rxe-loss BOOT KERNEL IMAGE_DIR NEW_LOG_DIR`. The sink
posts a receive for the witnessed hole adjacent to committed block 2049 and
polls it once. After the source sees the readiness
acknowledgment, the host kills and reaps the source VM before it can submit
the send. After recall, the pending receive exceeds its read deadline. The
sink gets a timeout and a discard observer for its dedicated queue pair.
Even after a second wait with no remaining time, it has no return permit.
It resumes the same observer and matches the flushed receive. The read buffer
is unchanged. Only now can the sink obtain the permit and commit its return. The writer then asks
the quorum again and gets the same waiting ticket. Nothing in this sequence
fences the dead holder or grants its authority to a replacement.

### Read the block device while the source stops

Use `--rxe-cut --rxe-source-kill --withdraw` with the
[installed canonical ublk runner](../../../validation/clustered-ublk-cut/README.md).
The reader checks a hole on its `O_DIRECT` descriptor and issues a cold read.
The host withholds the first RoCEv2 packet and kills the source kernel. The
read must return `EIO` without changing the destination. The sink retires its
device and commits its own return. A distinct writer is refused, and another
can queue and withdraw without acquiring a device: sink teardown cannot
release the dead source's grant.

These profiles use software RDMA on one physical host. The tests withhold delivery of
a pending receive, not a physical NIC reset, host
power loss, or a peer dying during hardware DMA. The successful-completion
race and untrusted or ambiguous completion cases are scripted checks, not
physical-device evidence.
