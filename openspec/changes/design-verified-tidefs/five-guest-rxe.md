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

A process in guest 5 opens its parent’s fresh, read-only ublk device with
`O_DIRECT`. It submits a single 4 KiB read at block 5. The source in guest 4
loads frame 5 under its own grant and waits for its SEND completion. The
private switch then stops and reaps the voter that authorized that frame.
Only after the stop does the source accept the request for frame 6 and obtain
a pair and payload from a surviving voter. The read returns all 4,096 bytes
and matches the provisioned digest. A repeat read and a hole require no further
frame transfers. Block zero is a hole so a kernel probe cannot warm the two
target frames before the consumer starts.

The consumer closes the descriptor but keeps the block in memory. After the
writer queues, the source returns its grant and the sink's recall observer
tears down the device. The consumer can still hash its saved bytes. The sink
has no return permit, and the quorum still reports the same waiting writer
ticket. The owner confirms consumer exit before committing the sink return;
only then does the writer obtain its grant and commit a different root. This
checks one supervised consumer, not revocation of copies outside that owner.

Use the `provision` bundles and `--rxe` switch above. In guest 4, run
`process_trio::four_guest::rxe::transfer::block::source` from `socket_quorum`.
For guest 5, build the adapter test binary:

```sh
cargo test --locked -p tidefs-block-volume-adapter-daemon --features native-reader-tests \
  --test delegated_ublk --no-run
```

Use a disposable guest with `/dev/ublk-control` and **no existing ublk
exports**. Load `ublk_drv`, set `TIDEFS_TEST_ISOLATED_UBLK=1`, and run
`delegated_ublk --ignored --exact remote_reader::five_guest::sink --nocapture`.
The sink starts its own consumer. Use the same private RXE addresses, GIDs,
serial consoles, and voter commands as the queue test; no consumer callback
supplies data or fakes the voter stop.

## Stop the granting voter before device creation

Use the same direct-read setup, but run `remote_reader::five_guest::attach_after_stop`
in guest 5 and pass `--rxe-attach` to `private_link.py`. The sink acquires its
read grant and waits. The host stops and reaps the granting voter before the
sink starts the adapter with an empty cache and that same voter as its hint.
No device exists at the stop, and the switch rejects pre-stop RDMA traffic.

With only a single map lookup, attachment timed out before the consumer could
open a device. With roster fallback, the sink obtains the complete map from a
survivor, attaches the device, and verifies the 4 KiB direct read, repeat and
hole. Both frame transfers occur after the stop. This is a bounded pass, not
a promise that an election finishes in time. If no voter can answer a cold
lookup, the adapter returns an error before creating the device.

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

Use the same `provision_loss` bundles and `--rxe-loss` switch. In guest 4,
run `process_trio::four_guest::rxe::transfer::loss::block_source`. In guest 5,
use the `native-reader-tests` adapter binary and ublk setup described above;
run `remote_reader::five_guest::source_loss::sink`. Guest 5 holds separate
writer and reader credentials, but not the source's reader key.

The child first reads a hole through its read-only `O_DIRECT` descriptor. It
then reads an allocated 4 KiB block. The source asks the host to stop it only
after the sink has posted the corresponding receive; it never submits a SEND.
The child must report `EIO` without changing any destination byte, and the
verified cache must still lack the requested frame. The adapter deletes the
device before a writer requests recall. The sink cannot return its own grant
until the owner confirms the consumer has exited. Even after that return
commits, the writer must see the **same waiting ticket**: local teardown
cannot return the dead source's grant.

These profiles use software RDMA on one physical host. Source loss tests
one pending receive with no matching send, not a physical NIC reset, host
power loss, or a peer dying during hardware DMA. The successful-completion
race and untrusted or ambiguous completion cases are scripted checks, not
physical-device evidence.
