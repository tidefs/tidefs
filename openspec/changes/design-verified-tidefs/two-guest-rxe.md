# Reader transfer and recall over a private guest link

This opt-in experiment checks whether a reader on a different Linux kernel
can fill its cache from another reader and then withhold publication on recall.
It uses the same voter RPC, holder gates, TLS queue setup and two-sided verbs
as the [single-guest checks](delegation.md#filling-the-inline-cache-from-another-reader).
There is no shared application cache or filesystem between guests.

| Role | Address | Holds |
|---|---|---|
| A: source | `192.0.2.1/24` | Three voter processes, writer and source reader. Only their private keys, the enrolled sink leaf and a random 4 KiB input block. |
| B: sink | `192.0.2.2/24` | One read-only holder, its private key, the public voter pins, trust root and expected digest of the first frame's payload. No source bytes or source keys. |

### Run the check

Use a private working directory on a trusted provisioning machine. Generate
new credentials for this experiment, not production credentials:

```sh
export TIDEFS_TEST_PROVISION_DIR=$(mktemp -d)
cargo test --locked -p tidefs-pool-log --features native-peer-tests \
  --test socket_quorum -- --ignored --exact process_trio::two_guest::provision
```

Copy only `source.bundle` to A and only `sink.bundle` to B before boot. Keep
the files private. Use separate writable filesystems for the holder markers
and voter stores. Enable loopback and connect the two addressed Ethernet
interfaces to each other on an isolated link; do not expose the listeners on a
public network. Enable IPv6 link-local addresses. On each Linux guest load
`ib_uverbs` and `rdma_rxe`, and run `rdma link add rxe0 type rxe netdev eth0`.
Both ports must be active. This check uses the first verbs adapter, port 1,
GID index 0. Read both GIDs through trusted guest consoles, not from an
unverified peer message.

On each guest set `TIDEFS_TEST_GUEST_BUNDLE` to its local bundle path,
`TIDEFS_TEST_LOCAL_RC_GID` to its GID and `TIDEFS_TEST_REMOTE_RC_GID` to the
other guest's GID. Set `role=source` on A and `role=sink` on B. Run the tests
concurrently. Either guest can start first within the connection deadline.

```sh
cargo test --locked -p tidefs-pool-log --features native-peer-tests \
  --test socket_quorum -- --ignored --exact --nocapture \
  "process_trio::two_guest::transfer::$role"
```

Alternatively, cross-build `socket_quorum` for the guest with the same feature
and run its test binary with the arguments after `--`. Each role must report
**one passed test**. A's Raft transport is loopback-only; B reaches the voter
client services at TCP ports 19001–19003 and the peer queue setup at TCP port
19101 on A. The fixture uses `localhost` as the certificate name and checks
the exact pinned leaf; the actual socket endpoints are the private addresses.

### What passed

On three fresh ARM64 Linux guest pairs with different kernel boot IDs, the
writer committed the random block. B obtained its own grant and fetched only
the complete map from a voter. It received frame 0 over RXE, matched the
preprovisioned digest, and served the same bytes from cache. For frame 1 the
source reaped its send and a writer queued. B observed `Draining` before
polling its receive, and the recalled bytes left its destination unchanged.
After B returned, the queued writer committed a new write. In two runs, link
counters saw 32 UDP datagrams to port 4791 from A and two in the reverse
direction, as well as TCP in both directions. These are counts from this
fixture, not protocol constants or a bandwidth measurement.

The guests used separate RXE devices over virtio Ethernet on one physical
host, with no NAT, bridge to a real LAN or shared volume. This exercises the
cross-kernel reader path, not physical RNIC DMA, device fencing, independent
power failure, automatic peer selection, or a mounted volume read.

### Read through a Linux block device

The block variant starts a fresh, read-only ublk export on B. Provision the
same way, but give B `block-sink.bundle` **instead of** `sink.bundle`: its
two expected digests cover two complete 4 KiB logical blocks. Use a disposable guest
with `/dev/ublk-control`, io_uring, devtmpfs, sysfs and **no existing ublk
exports**. Keep the same trusted GIDs, private addresses and role-specific
`TIDEFS_TEST_GUEST_BUNDLE`. Run these two tests concurrently:

```sh
# A: three voters, source reader and queued writer
cargo test --locked -p tidefs-pool-log --features native-peer-tests \
  --test socket_quorum -- --ignored --exact --nocapture \
  process_trio::two_guest::transfer::block_source

# B: isolated RXE/ublk guest only
TIDEFS_TEST_ISOLATED_UBLK=1 cargo test --locked \
  -p tidefs-block-volume-adapter-daemon --features native-reader-tests \
  --test delegated_ublk -- --ignored --exact --nocapture remote_reader::block_sink
```

The authority stores two different blocks at logical block numbers 1 and 5. A
separate consumer on B opens the read-only device and reads blocks 5, 1, 5
and a hole with `O_DIRECT`. On six fresh guest pairs, the first frame request
was ordinal 1 during Linux's block-zero probe: a 4 KiB read also touches the
next 4,032-byte frame. A then served ordinals 5, 6 and 2. B verified both
block digests. The repeated read and the hole needed no additional transfers.
The source records these ordinals **after** matching send completions; it is
not told which block the consumer is reading. TCP port 19102 schedules fixture
events; those messages cannot issue or release a grant.

When a writer queued on A, the sink remained `Draining` after device deletion
until the owner confirmed consumer quiescence. It then returned the read grant
and A committed a write. The caller provisions the source scope, identity,
fabric and listener. The block adapter obtains the current pair on each miss.

In three fresh guest pairs the same block test began with **both reader
caches empty**. Each reader first obtained just the complete map. A loads the
four requested frames from a voter under its own grant and sends them over
RXE. B still fetches no payload from a voter. This is a cold *reader cache*
check, not a physical disk cache or storage power-cycle test.

### Read with no free sink endpoints

Run `process_trio::two_guest::transfer::block_source` on A and
`remote_reader::full_sink_slots` on B. After the consumer verifies block 5,
B occupies all 16 local endpoint slots with idle queue pairs. A cold read of
block 1 returns `EIO` and leaves all 4,096 destination bytes unchanged. The
same descriptor still reads block 5 and a hole. B frees one slot, keeping the
other 15 occupied; a new direct read of block 1 fetches its missing frame
and verifies the block digest. This exercises the software slot limit, not
physical RNIC memory exhaustion.

### Return the source while the sink is still reading

With the same bundles and feature flags, run
`process_trio::two_guest::transfer::retired_source` on A and
`remote_reader::retired_source_sink` on B. The source keeps its listener
open after its voluntary return commits. No writer has queued yet. Block 1 still needs a
frame from A; block 5 is already verified in B’s cache. When B reads block 1,
the voter confirms that no pair exists. Linux returns `EIO` without changing
any of the 4,096 destination bytes. On the **same open descriptor**, B then
reads and verifies block 5 and a sparse block. A accepts no new data
connection. The writer subsequently waits for B’s return before writing. This checks an orderly
source return, not source death, timeout fencing, or an RDMA hardware fault.

### Disconnect a peer after it accepts a demand

Run `process_trio::two_guest::transfer::disconnected_peer_source` on A and
`remote_reader::disconnected_peer_sink` on B with the same setup. B first
verifies block 5 over RXE. For the next cold read, A accepts the authenticated
selector and route header, then closes the stream without replying. B returns
`EIO` without changing the 4,096-byte buffer and deletes the device. A sees no
second demand. Unlike loss of the voter majority, this peer failure stops the
device before a writer requests recall. The writer still waits for consumer
confirmation and the sink's committed return. The failed transfer never
posted a receive; this check does not exercise completion after a post.

### Withhold the SEND after the sink posts its receive

Run `process_trio::two_guest::transfer::unsent_frame_source` on A and
`remote_reader::unsent_frame_sink` on B with the same setup. After a successful
block read, A accepts the next cold demand and prepares the requested frame.
Preparation finishes only after B acknowledges the posted receive over the same
authenticated connection. A keeps the prepared SEND and its queue pair alive
but never submits it. Neither guest requests a writer recall during the read.

B's direct read returns `EIO` without changing its 4,096-byte buffer. The
normal Linux peer reader stops and drains its receive before asking the owner
to confirm teardown. While the grant is still open, B checks that the exact
frame A prepared is absent from its cache. A writer can acquire and commit
only after the consumer confirms teardown and both grants return. This tests
a posted receive with **no SEND** over software RXE; it does not test a late
SEND racing the flush, a failed completion queue, or physical hardware.

### Lose the majority while the reader stays attached

Run `process_trio::two_guest::transfer::minority_source` on A and
`remote_reader::minority_sink` on B with the same block-device setup. After
B has verified block 5, A pauses two of its three voter processes and confirms
both stops. The frame source remains live. Twice, B reads block 1, which
still needs frame 2. Each read returns `EIO` and leaves all 4,096 destination
bytes unchanged. Between failures the same `O_DIRECT` descriptor serves block
5 and a sparse block. A accepts no frame request during the cut.

A resumes the voters and checks that a majority answers for its open grant.
B then reads block 1 over the same descriptor, this time receiving the missing
frame over RXE. A writer can take over after both readers return. This tests
loss of a majority of voter processes, not loss of two physical machines.

### Recall during a direct block read

Use the block-device setup above, replacing `block_source` with `mid_read_source`
and `remote_reader::block_sink` with `remote_reader::mid_read_sink`. Both readers
retain one frame each. The consumer verifies block 5 and a hole, then requests
block 1. Its first frame (ordinal 1) arrives over RXE. Before the fetch callback
returns, the fixture asks the writer to queue and waits for the sink's recall
observer to close the gate. The control signal schedules the writer; it cannot
close the gate or acknowledge a return.

In four fresh guest pairs the sink made no second fetch for frame 2. Linux
returned `EIO` for the direct read and left all 4,096 sentinel bytes unchanged.
The sink still reported `Draining` after device deletion. The owner confirmed
consumer exit before returning the grant, and the writer then committed. This
case separates two successive fetches; it does not cancel RDMA already posted,
test a mounted filesystem, or qualify physical NIC fencing.

### Refuse a source load

For the refusal case, use `source.bundle` and `sink.bundle` with the
`socket_quorum` binary in both guests. Follow the first procedure but run
`process_trio::two_guest::transfer::cold_source` and
`process_trio::two_guest::transfer::cold_sink`. The first source loader
returns success without installing anything. On the second request the source
stages an actual voter response, a writer queues, and the source observes
`Draining` before publishing. Both requests leave the sink cache empty. The
private link carried TCP control traffic and zero UDP packets to port 4791 in
each of three fresh guest pairs for this refusal case. Both holders can return because no receive or send was
posted; the writer then commits. This does not test mounted filesystems,
physical NICs or independent voter failure domains.

### A refused connection is not a posted receive

Run `process_trio::two_guest::transfer::refused_dial_source` on A and
`remote_reader::refused_dial_sink` on B with the block setup above. A closes
only its frame listener; its reader grant and voter services stay live. B
keeps two frames, so probing the disk cannot leave both target blocks warm.
Two cold direct reads fail with `EIO` and leave the sentinel unchanged. The
same open device can still read its verified block and a hole. When A listens
again, a new request fetches the cold block over RXE. Recall and committed
return still govern the writer handoff.

This applies only to `ConnectionRefused` from the connect call. A TLS failure,
a broken established stream or an uncertain receive is not a recoverable cache
miss. The device does not retry the failed read or fetch payload over TCP.

### Resume teardown of a stopped peer reader

Pair `process_trio::two_guest::transfer::unsent_frame_source` on A with
`remote_reader::resumed_frame_sink` on B. As above, A observes the posted
receive but never submits a send. The direct read fails without copying bytes.
After kernel teardown, `serve_peer_read_device` returns a `StoppedPeerReader`.
The owner lets two `finish_until` deadlines expire before polling the discard.
Even if the completion is already queued, neither expired wait confirms
external consumers or releases the device pin. The writer requests recall;
the reader still reports `Draining`. The owner resumes the same discard, then
confirms consumers separately. Only the committed return permits the writer.

This handle does not reopen the block device, retry I/O, or survive process
exit. Dropping it unfinished is not a fence. The one-shot `run_peer_read_device`
remains available to callers that accept stranding a pin on teardown failure.
