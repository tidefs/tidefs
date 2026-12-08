# Validate canonical peer reads over Linux software RXE

Use a private Ethernet link and distinct Linux kernels for the source and
sink. Load `ib_uverbs` and `rdma_rxe` with the matching kernel modules on both
endpoints. Bring up the interfaces and IPv6 link-local addresses, then run
`rdma link add rxe0 type rxe netdev eth0` on each side. Verify the port is
active and read its GID from `/sys/class/infiniband/rxe0/ports/1/gids/0` on
its trusted console. Before starting either endpoint, make sure the IPv6
link-local addresses are usable (`ip -6 addr show dev eth0` must not report
`tentative` or `dadfailed` for those addresses). For the [five-guest component fixture](five-guest-rxe.md),
set `TIDEFS_TEST_LOCAL_RC_GID` to each endpoint's GID and
`TIDEFS_TEST_REMOTE_RC_GID` to the other endpoint's GID.

### Read through a Linux block device

Use the [installed canonical runner](../../../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
with RXE. Separate Linux kernels serve the source and direct reader, and
both read grants return through quorum. Use `--fragment-recall` to test a
successor waiting for a retained Linux opener before handoff.

### Read with no free sink endpoints

Run `canonical::canonical_block_crosses_native_rdma` from the Linux
`socket_quorum` test binary built with
`--features delegated-frame-source,delegated-frame-sink`, in a private
software RXE environment. Set `TIDEFS_TEST_LOCAL_RC_GID` to the
local port's configured GID. The test fills all 16 process-local endpoint
slots with idle queue pairs. The canonical sink refuses a cold hole
before opening any peer connection, and still returns exact warm bytes.
After freeing one pair (one slot per endpoint), the same sink fetches and
verifies both zero fragments from its peer. This checks software slot
pressure, not Linux device completion or physical RNIC memory exhaustion.
The installed [source-connect cut](../../../validation/clustered-ublk-cut/README.md)
separately checks direct `EIO` with an unchanged buffer for a pre-post
refusal and recovery on the same descriptor.

### Return the source while the sink is still reading

Use the [installed canonical runner](../../../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
with `--source-return --blocks 2` and `--rxe-root`. Once the source returns
through quorum, two cold misses return `EIO` without posting a receive or
changing the destination. A warm block and a warm hole still read exactly on
the original descriptor. A new writer takes over only after the sink drains
and returns its own grant.

### Lose a peer reply after the source accepts a demand

Use the [installed canonical runner](../../../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
with `--source-reply-cut --blocks 2` and `--rxe-root`. A warm direct read
first verifies the RXE path. The switch then withholds the reply to one
established, authenticated cold demand. The sink cannot post a receive
without that reply. The cold read reports `EIO` without changing the buffer;
the holder logs the transport failure, removes the device, and returns its
grant. A queued writer waits for the source grant to return, verifies the
old data, and writes a new block. This does not test a fault after posting.

### Withhold READY after the sink posts its receive

Use the [installed canonical runner](../../../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
with `--sink-ready-cut --blocks 2` and `--rxe-root`. After an exact warmup,
the sink posts a receive for a cold block. The switch drops its encrypted
READY, so the source never submits a SEND. The direct read returns `EIO`
without changing the buffer. The sink must log the matching flushed
completion before returning its grant; only after the source also returns
can the next writer proceed. This is software RXE coverage, not a late SEND
racing a flush or physical NIC qualification.

### Lose the majority while the reader stays attached

Use the [installed canonical runner](../../../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
with `--minority-read --blocks 2` and `--rxe-root`. Two voter kernels stop
while the source stays live. Warm and cold direct reads return `EIO` without
changing the destination or dialing the source. After voter restart the same
open descriptor verifies the warm block and hole without a peer fill, then
verifies the previously cold block over RXE. A queued writer waits for the
separate source and sink returns before taking over.

### Recall during a direct block read

Use the [installed canonical runner](../../../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
with `--fragment-recall --blocks 2` and `--rxe-root`. After an exact warm
block and hole, the switch holds the second pair lookup of a cold direct
read, and the next writer queues. The sink must observe quorum recall
before the switch restores the route. Linux then returns `EIO` without
changing the destination or making a second frame demand. A retained Linux
opener keeps the sink from returning and the writer from attaching. After
closing it, both grants return, and the writer verifies the old data and
writes a new block. This does not cancel an in-flight RDMA post.

### Refuse a source load

The ignored `canonical::canonical_block_crosses_native_rdma` case checks
that a loader returning success without bytes, or returning a well-formed
frame that does not match the witness, is refused before either endpoint
posts work. The sink keeps its sentinel and the frame stays cold. A later
canonical transfer on the same sink verifies exact data. In the same
case, quorum rejects a stale authenticated demand before local recall
polls. The installed and five-guest tests separately exercise independent
kernels and live recall.

### A refused connection is not a posted receive

Use the [installed canonical runner](../../../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
with `--source-connect-cut --blocks 2` and `--rxe-root`. It tests two cold
`EIO` completions with unchanged destinations, an exact warm read, and a
fresh RXE fill after restoring the route, all on the original direct Linux
descriptor. The source and its voter remain live. An established stream
failure or an uncertain receive is not a recoverable cache miss.

### Resume teardown of a stopped peer reader

In an isolated Linux test kernel with no existing ublk exports and local
software RXE, set `TIDEFS_TEST_ISOLATED_UBLK=1` and
`TIDEFS_TEST_LOCAL_RC_GID` to the port's GID. Run
`cluster::receive_drain::expired_discard_does_not_return_the_reader` from
the `delegated_ublk` test binary built with `native-reader-tests`.

The source accepts authenticated READY and holds its prepared SEND without
submitting it. The canonical device returns `EIO` without changing the
direct-read buffer. After Linux teardown, two expired `StoppedPeerReader`
waits leave the same discard pending and do not confirm consumers. The
writer remains queued after the source returns. Once a later wait observes
the discard, the reader still must confirm consumers and commit its return
before the writer gets a grant.

The stopped handle does not reopen the device, retry I/O, or survive process
exit. Dropping it unfinished is not a fence. This component test runs on one
kernel; the installed RXE tests cover separate kernels.
