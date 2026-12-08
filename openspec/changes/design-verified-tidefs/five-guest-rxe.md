# One peer-backed block read across a voter leader stop

A 4 KiB `ReaderQueue::read` needs two frames from a cold source. The first
frame completes, the leader VM stops, and the second frame comes from the same
source under grants checked against the surviving majority. The sink verifies
the whole block against a provisioned digest even when its cache retains only
one frame.

## Which owner starts a peer read?

There is no `tidefsctl` command to start this pair. In `block attach`,
`--cluster` asks a lease authority for ownership of a pool on the supplied
media. `--canonical-member --read-only` opens a local canonical volume
without taking over its writer. These are separate attach paths; neither
starts a frame source or grants another node read access.

The fixture's three voters serve a 32 KiB inline volume. Each data guest
has its own enrolled holder identity, private incarnation directory, read
grant and verified frame map. The harness supplies the voter roster and
fabric routes. The source owner accepts a sink connection pinned to its
certificate; `FrameSource::start_send` checks the current reader pair again,
even for a cache hit. The sink owner drives the device and confirms consumer
teardown. Only the voters commit returns; a local completion is not a return.

To serve a named operator volume this way, its owner would need to bind the
actual volume and committed root to the reservation authority, provision the
two enrolled endpoints, and supervise their recalls and outstanding I/O.
A pool lease, matching volume IDs or a reachable fabric address cannot stand
in for that binding. The fixture does not establish a fence for a lost owner.

## What the five guests check

- Guests 1–3 each run one voter with a private store. Guest 4 owns the writer
  and a separate source reader. Guest 5 owns the sink reader. Neither data
  guest has voter keys; the sink receives no copy of the input block.
- The writer commits a random block and returns its grant. Both readers acquire
  read grants and obtain the verified map, without asking for payloads. Each
  endpoint independently looks up the read pair. On a frame miss, the source
  gets exactly that frame from a voter under its own grant and sends it over
  software RDMA (RXE). The sink checks it against its own map.
- After both endpoints complete frame 0, guest 4 identifies the leader from the
  lookup that authorized that frame. The private switch reaps that VM before acknowledging
  the stop. Each endpoint makes a fresh lookup for frame 1. The source starts
  with the stopped slot and obtains a complete answer from a survivor. No one
  retries an uncertain RDMA post or copies a block from the test channel.
- With one frame slot each, source and sink evict frame 0 on arrival of frame
  1. The sink repeats the read: it copies the resident tail first and fetches
  only frame 0. After growing to two slots it fetches frame 1 once, then
  verifies another whole block without calling the fetcher.
- The sink holds that cached read, shrinks to one slot, checks that only frame
  0 is missing, and fetches it for a second private read. A queued writer
  recalls both readers before either read publishes. Neither changes the
  destination's sentinel bytes. The sink cannot rediscover
  the recalled pair either. The writer still waits after the sink's committed
  return, and again after the source drains locally. It writes only after the
  source's return commits. The sink's serial milestone merely schedules the
  ticket check; it cannot change the reservation table.
- Before either local reader polls for that recall, the sink sends a request
  using its previously valid pair. Guest 4 authenticates the request before
  queuing the writer. Frame 0 is still resident. With the writer waiting, the
  source receives a checked negative from a surviving voter and refuses the
  request before setup replies or verbs posts. The test distinguishes that
  negative from EOF or timeout. The sink needs no receive drain. In the comparison
  run that reused the earlier pair, the source recorded a matched send and the
  sink accepted frame 0. No run granted the writer early.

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

Use the same five-guest roster and credentials. Replace the guest 4 and 5 test
names with `process_trio::four_guest::rxe::transfer::flight::source` and
`process_trio::four_guest::rxe::transfer::flight::sink`. Pass `--rxe-flight`
instead of `--rxe` to `private_link.py`.

1. The source loads frame 0 under its read grant. The sink posts one receive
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
posts the receive and polls it once. After the source sees the readiness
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
