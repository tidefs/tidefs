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

Run `canonical::canonical_block_crosses_native_rdma` from the Linux
`socket_quorum` test binary with the `native-peer-tests` feature, in a
private software RXE environment. Set `TIDEFS_TEST_LOCAL_RC_GID` to the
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

Use the [installed canonical runner](../../../validation/clustered-ublk-cut/README.md#read-the-recovered-volume-through-rxe)
with `--source-connect-cut --blocks 2` and `--rxe-root`. It tests two cold
`EIO` completions with unchanged destinations, an exact warm read, and a
fresh RXE fill after restoring the route, all on the original direct Linux
descriptor. The source and its voter remain live. An established stream
failure or an uncertain receive is not a recoverable cache miss.

### Resume teardown of a stopped peer reader

Pair `process_trio::two_guest::transfer::unsent_frame_source` on A with
`remote_reader::resumed_frame_sink` on B. In this separate component test, A
receives READY and holds the prepared SEND without submitting it. The direct read fails without copying bytes.
After kernel teardown, `serve_peer_read_device` returns a `StoppedPeerReader`.
The owner lets two `finish_until` deadlines expire before polling the discard.
Even if the completion is already queued, neither expired wait confirms
external consumers or releases the device pin. The writer requests recall;
the reader still reports `Draining`. The owner resumes the same discard, then
confirms consumers separately. Only the committed return permits the writer.

This handle does not reopen the block device, retry I/O, or survive process
exit. Dropping it unfinished is not a fence. The one-shot `run_peer_read_device`
remains available to callers that accept stranding a pin on teardown failure.
