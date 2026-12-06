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
expected digest covers the entire 4 KiB logical block. Use a disposable guest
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

On three fresh guest pairs, a separate consumer on B checked that its device
was read-only and issued aligned `O_DIRECT` reads. The first 4 KiB block
required two RXE frames. Its digest matched; repeating the read and reading a
fully sparse block required no additional frame transfers. The consumer
exited before the harness requested a writer on A. Even after kernel device
deletion, the sink still reported `Draining` until the owner confirmed
consumer quiescence. It then returned the read grant and A committed a write.
The test does not mount a filesystem or use physical NICs. The caller still
configures the peer and supplies the source-side frame schedule.
