# One peer-backed block read across a voter leader stop

A 4 KiB `ReaderQueue::read` needs two frames from a cold source. The first
frame completes, the leader VM stops, and the second frame comes from the same
source under grants checked against the surviving majority. The sink verifies
the whole block against a provisioned digest. A repeat read uses only its cache.

## What the five guests check

- Guests 1–3 each run one voter with a private store. Guest 4 owns the writer
  and a separate source reader. Guest 5 owns the sink reader. Neither data
  guest has voter keys; the sink receives no copy of the input block.
- The writer commits a random block and returns its grant. Both readers acquire
  read grants and obtain the verified map, without asking for payloads. Each
  endpoint independently looks up the read pair. On a frame miss, the source
  gets exactly that frame from a voter under its own grant and sends it over
  software RDMA (RXE). The sink checks it against its own map.
- After both endpoints complete frame 0, guest 4 identifies the leader by a
  fresh pair lookup. The private switch reaps that VM before acknowledging
  the stop. Each endpoint makes a fresh lookup for frame 1. The source starts
  with the stopped slot and obtains a complete answer from a survivor. No one
  retries an uncertain RDMA post or copies a block from the test channel.
- A queued writer recalls both readers. The sink cannot publish a previously
  staged cache hit: the destination remains unchanged. It cannot rediscover
  the recalled pair either. The writer still waits after the sink's committed
  return, and again after the source drains locally. It writes only after the
  source's return commits. The sink's serial milestone merely schedules the
  ticket check; it cannot change the reservation table.

The host checks five boot IDs, both endpoint test results, and bidirectional
traffic on the surviving voter links. On four fresh runs, it observed UDP
port 4791 traffic in both directions between guests 4 and 5 before and after
the stop. Packet counts establish the route, not the contents or authority of
a frame. The endpoints check the selector, pinned TLS peer identity, canonical
frame, and completion; the sink checks the final block digest.

## Run the fixture

Use the kernel, private virtio network and local scratch filesystem described
in the [four-guest quorum procedure](four-guest-quorum.md). Build the Linux
`socket_quorum` test binary with `--features native-peer-tests`. Provision into
a new private directory on the trusted host:

```sh
export TIDEFS_TEST_PROVISION_DIR=$(mktemp -d)
cargo test --locked -p tidefs-pool-log --features native-peer-tests \
  --test socket_quorum -- --ignored --exact process_trio::four_guest::rxe::provision
```

Put only `guestN.bundle` in guest N. Configure `192.0.2.N/24`, bring loopback
up, and set `TIDEFS_TEST_GUEST_BUNDLE` to the local path. Use `guest1.gz`
through `guest5.gz`. Voters run `process_trio::four_guest::voter`. Install the
Linux RXE and userspace verbs components on guests 4 and 5 as in the
[two-guest procedure](two-guest-rxe.md); provision their reciprocal, nonzero
GIDs rather than accepting a GID from a peer. Their exact test names are:

```text
process_trio::four_guest::rxe::transfer::source::serve
process_trio::four_guest::rxe::transfer::sink::read
```

Both endpoints need bidirectional serial consoles. Use the same boot ID and
`S9-QUORUM-EXIT` markers as the four-guest fixture. Run `private_link.py --rxe
BOOT KERNEL IMAGE_DIR NEW_LOG_DIR`. Guests 4 and 5 use port 19302 for peer
setup and 19301 for fixture sequencing. Only the peer connection authenticates
frame setup; only the holder services can issue or return a grant.

This is one physical host, a userspace block queue, and two separate completed
frame transfers. It is not a ublk kernel read in this run, a physical NIC test,
failover during outstanding DMA, or recovery after a peer or all voters die.
