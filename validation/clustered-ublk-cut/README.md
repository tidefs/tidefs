# Clustered ublk: all-voter machine cut

This gate consumes the installed `tidefsctl` with the `full` feature. Three
separate Linux VMs each own one canonical Pool member and a journal. A fourth
VM attaches the volume through real Linux ublk. It writes and flushes 1,024
distinct 4 KiB blocks offset above 8 MiB, checks the bytes, and must exit with
a committed grant return before the runner kills the three voter VMs. The
first voter restarts alone: an enrolled holder exchanges packets with it but
must time out without creating a Linux device or a managed socket. After all
three voters reopen their original disks without `--create`, a fresh VM and
holder verify every block, an untouched final block, and bounds refusal.

The runner prepares an exported, 64 MiB seed with `pool create`, `volume
create` and `cluster volume-seed` from the same CLI that starts the voters
and holders. It does not simulate voters or the carrier. QEMU gets private raw images with
`cache=none`; the only network is a private socket switch with no host or
external interface. This is a whole-VM cut after acknowledged writes and
clean grant return. It is not a cut during a particular disk write, a
physical power cut, or a test of forced takeover after loss of the holder.
The timings are diagnostics, not the matched OpenZFS comparison.

From the repository on a Linux build and validation guest:

```sh
python3 validation/clustered-ublk-cut/run.py \
    /path/to/installed/bin/tidefsctl \
    /path/to/vmlinuz /path/to/static/busybox /path/to/ublk.ko /path/to/new-output
```

Supply an x86-64 kernel
with built-in virtio PCI, block and network, and ext4. Pass either the
matching, uncompressed ublk module or `builtin` for a kernel that builds
ublk in, such as `linuxKernelStable`. The guest requires a ublk control
character device before it starts a holder. It configures only the single
virtio network device; kernel-created virtual links are left untouched.
RXE modes use a separate guest userspace tree and either matching modules
or built-in RXE. The runner needs Python 3.11+, QEMU with KVM access, GNU
cpio and gzip, OpenSSL,
mkfs.ext4, and a C compiler with static
libc. Use `--accel tcg` only when hardware acceleration is unavailable.
The output directory must not exist; keep several GiB free on the test host.
The default 1,536 MiB member size is independent of the exported 64 MiB
volume. `--blocks 8 --member-mib 192` is a smoke test, not the gate.
Before a run with `--seed-install-interrupt`, `--member-rebuild`, or
`--rebuild-promoted-member`, check that `strace -V` succeeds in the
same `PATH` that launches the runner. The runner stages that tracer
and its shared libraries in the guest. Without it, the scenario stops
before any guest boots and provides no recovery evidence.

Keep the CLI checksum, timings and console logs with the package provenance.
A passing console ends with `PASS: 1024 exact blocks after all three voter
machines restarted`. Do not count a Cargo-built CLI as installed-package
evidence; pass the actual package output without stripping or modifying it.

The [disconnected-build repeat](../offline-transfer/README.md#clustered-ublk-recovery-ce796359)
passed this 1,024-block gate and the separate minority writer fence with
the packaged Linux 7.3.8 kernel. Neither arm exercised RXE rejoin.

To check the fixed geometry of an enrolled volume, add `--geometry-local
--blocks 2 --member-mib 192` without RXE or another scenario. The unbound
control grows and shrinks, and the runner verifies each size after reopen.
After a real writer syncs and returns its grant, the runner stops all three
voters and attempts both resizes on the first offline member. Require the
quorum-specific refusal and unchanged bytes outside the Pool import and
export labels. All three original voters must reopen. A fresh Linux ublk
writer then checks the original 64 MiB size, reads the exact old data,
syncs another block, and returns its grant. This is a fixed-geometry
refusal check, not an online or coordinated quorum resize.

The same run creates and lists a snapshot on the unbound control. After
both resize attempts have released the offline import owner, it runs
`snapshot create` on the enrolled member. Require the quorum refusal, no
selected snapshot, and exact member bytes outside the labels. The final
voter reopen and Linux ublk write also follow this refusal. This does not
exercise a coordinated quorum snapshot. The enrolled seed also keeps a
snapshot from before enrollment. After the writer returns its grant, a
local `snapshot rollback` must refuse to replace the enrolled root,
preserve the snapshot inventory and non-label bytes, and let the original
voters reopen. The unbound control grows and then restores the captured
32 MiB geometry, retaining its snapshot. This does not exercise a
coordinated quorum restore.

Run the same command with `--seed-install-interrupt --blocks 1 --member-mib
192` to check interrupted provisioning on one disposable Linux voter. The
runner kills the installed installer at the payload sync, then checks that
seed discovery and a normal retry on the nonblank disk fail. It reboots
with the same disk, checks that the wrong report and a modified payload
are refused without changing the target, restores the exact bytes, and
resumes. The test checks the two label writes, compares the full member
with the original seed, then reopens it through the CLI. This is a
process cut followed by a reboot, not a physical power cut.

Use `--seed-install-interrupt backup --blocks 1 --member-mib 192` to also
cut after the backup label's sync and before the primary write. The next
boot verifies the exact backup and blank primary. Resume refuses a changed
backup or payload, then writes only the primary once both regions match
their expected state. The test compares the full member with the seed.

Use `--seed-install-interrupt receipt --blocks 1 --member-mib 192` to kill
the installer after the primary label sync but before it prints the report.
After reboot, the retry must return the same report without writing the
member. This also checks refusal when the payload, either label, or the
required write order does not match the seed.

Use `--seed-install-interrupt stdout-full --blocks 1 --member-mib 192` to
send the completed report to `/dev/full`. The command must report the
installed target on stderr and exit 1. After reboot, retry with `--resume`
and the same source, report, and target. The test checks that this retry
returns the original report without any disk write and reopens the exact seed.

### Unused reader return with a full stderr pipe

Run with `--rxe-root RXE_TREE --idle-reader-return --idle-reader-pipe-full
--blocks 2 --member-mib 192`. With no source grant, the reader must refuse
before allocating a ublk device. Leave its stderr pipe full, blocking and
unread. The reader must exit with status 1, save the drained checkpoint, and
return its grant. Check the return with `volume-status`: the next writer
must read both original blocks, sync a third, and verify all three.

### Bypass invalid host RAM policy with a full stderr pipe

Run with `--rxe-root RXE_TREE --invalid-ram-pipe check --blocks 2
--member-mib 192`. The reader sees an invalid `/run/tidefs/cache-ram/limit`
and starts with a full, blocking stderr pipe that the fixture never drains.
The runner checks two exact direct read sweeps on the same ublk device.
Both must fetch over RXE: invalid policy disables retention, not serving.
The reader must drain and return its exact grant while leaving the source
grant unchanged. After the source returns, a distinct writer verifies both
blocks, syncs a third and reads all three. No cache or grant rule changes.

Use `--invalid-ram-pipe control` with `tidefs/tidefs@aa8ba9068`.
The control blocked in the kernel pipe write with a quorum-confirmed grant,
no ublk disk and no peer payload. On Linux `7.0.0-44-generic`, the candidate
completed both sweeps (64/4 RXE datagrams each) and the writer handoff.
A separate candidate retry reached the disk but received RXE EIO on its
first sweep; it is not counted as a pass. These are cache-admission and
grant-return checks, not transport availability or performance results.

| Artifact | SHA-256 |
| --- | --- |
| Unfixed CLI | `2dc366136c196d91568218e333e0b2ca0b92ead4074659503799f28257f5771b` |
| Fixed CLI | `13c1eb3be647e6bd44642095838d48cf9b900963f2dd983b451ec22aef1104d7` |
| Control log | `b4828289669b05d3da7749e4a4dd5693e46bbf99fbe2f66245959d683df2bd32` |
| Candidate log | `c225549811c49385efb8b2dbf42058631c55fcb4b6d04f4355da628efaf60cfd` |
| Cache and diagnostic tests | `5bd2cf63c39265d1c41723d255afc690664bab0b370e046c05655684b5da74a5` |
| Rocq node RAM audit | `3fe43fc2d3f227e7b64c4911cbdd4476f23eeb9cd8f133e44bf593c6f3f67359` |
| Rocq cluster delegation audit | `962fa5a220521cd37300b64112e4ec0bd1047256ad7164142a54e49df9190717` |

### Frame source with a full stderr pipe

Run with `--rxe-root RXE_TREE --source-pipe-full --blocks 2 --member-mib 192`.
The frame-source voter reopens after all three voter kernels stop. Its
stderr pipe is full from startup through shutdown and is never drained.
The runner checks that the pipe stays full and blocking. It uses
`cluster volume-status --operator` to verify the source grant before
the read and an empty reservation set after both grants return. The
first direct ublk read must return exact bytes over RXE without a retry.
This covers Linux pipes, not stalled non-pipe sinks or physical RDMA.

### Frame source pair check after TLS

Run with `--rxe-root RXE_TREE --source-pair-cut --blocks 2 --member-mib 192`.
After the reader verifies a warm block over RXE, the switch withholds the
source's pair requests to the other voters and its Raft traffic. The other
voters keep quorum. The reader completes TLS with the sealed sink pin and
sends its selector and route. The source must then report `read pair not
confirmed before SEND`. The cold direct read returns Linux `EIO` without
READY or additional RXE traffic. The reader returns its grant, and the
source returns its grant after the switch restores traffic. This fault tests
a failed live lookup, not the cause of the intermittent signed restart failure.

### Occupied optional frame port during voter reopen

Run with `--rxe-root RXE_TREE --source-port-busy --blocks 2 --member-mib 192`.
After all three voter kernels stop, one voter alone cannot grant a writer.
The second voter first refuses separate conflicts on its consensus and
holder-service ports. With only its configured frame port occupied, the
same voter must reopen without starting a source. The two voters must serve
exact ublk reads, a synced write and grant return while the third stays down.

### Missing frame-source state with a committed grant

Run with `--rxe-root RXE_TREE --source-state-missing --blocks 2 --member-mib 192`.
The runner confirms a live source grant, cuts the voter kernels, and moves
the source state directory out of the way without deleting it. Preflight
must reject the missing directory, and reopen must reject a symlink in
its place. With the path absent, the same voter journal must rejoin quorum
without recreating source state or starting a frame listener. A new writer
must fail without opening a device, and quorum must report the original
source grant unchanged.

### Client-only certificate in the frame-source route

Run with `--rxe-root RXE_TREE --source-client-only --blocks 2 --member-mib 192`.
The source row has a client-only leaf signed by the deployment CA.
`volume-voter --check` and reopen with that route must refuse before binding
listeners or reserving a source grant. Without the route, the voter must
reopen and a fresh ublk writer must read the two exact blocks, sync a third,
read all three, and return its grant.

### Wrong source name in the reader route

Run with `--rxe-root RXE_TREE --reader-source-name --blocks 2 --member-mib 192`.
With a live source grant, the runner changes only the reader route's
`source_name`. The reader must refuse without contacting voters or the
source, opening a device, or creating holder state. The same guest and
holder then retry with the correct name, read both exact blocks through
Linux ublk and software RXE, and return the reader grant.

Run with `--holder-expiry --blocks 2 --member-mib 192` to check recovery
with an expired, unused holder certificate. The runner writes and verifies
two blocks through ublk, then kills all three voters. It advances only the
nested guest clocks and reopens the same disks, journals, and deployment.
The expired credential must fail without opening a device. A valid holder
must then read both original blocks, sync a third, verify all three, and
return its grant. This does not test expiration of a live grant or credential
renewal.

Run with `--operator-expiry --blocks 2 --member-mib 112` to test an operator
certificate reissued against the original key by the original CA. After the
initial writer returns its grant, the operator commits a maintenance hold.
Reopen the original journals after a whole-kernel cut with the old operator
leaf expired. The old leaf, a reissue for another key, and a reissue with a
different role must fail. A current reissue cannot confirm an exact resume
with one voter. With quorum restored, the reissued operator must observe the
same hold and confirm reservation status, refuse a different hold ID, and
resume the exact hold. Finally, a new writer reads both acknowledged blocks,
syncs and verifies a third, and confirms grant return through the original
roster.

Run `--consensus-expiry` and `--service-expiry` separately, each with
`--blocks 2 --member-mib 192`, to expire one endpoint on slot 3 after the
initial write. Slots 1 and 2 must reopen the original journals, and slot 3
must refuse to start. After cutting one healthy voter, a holder must report
unknown status and refuse acquisition. Restoring the original pair must
allow the exact successor read, write, and return.

Run `--credential-preflight --blocks 2 --member-mib 192` to check the
installed offline command. The first boot checks the current bundle. At a
later guest time, the same bundle must list slot 3's consensus certificate
as expired when checking slot 1, but refuse preflight when checking slot 3
itself. The runner does not start a voter.

For these expiry checks and the replacement retry, the runner reads the
issued leaves' end dates with
OpenSSL. Each affected guest sets and verifies its own Linux wall clock
before running TideFS, strictly after the target expiry and before the
first other expiry. `CUT-EXPIRY-CLOCK` records the observed epoch and the
two bounds. The host clock, certificates and sealed deployment do not
change between boots.

Run `--live-consensus-expiry --blocks 2 --member-mib 192` to check reused
Raft connections. The runner isolates one current voter, writes through
the remaining pair, and advances the running guests' clocks past the
other voter's consensus expiry. Without restarting the voters, the holder
must see unknown status and no device. Reconnecting the two current
voters must restore exact read, write, and return through Linux ublk.

Run `--live-consensus-leader-expiry --blocks 2 --member-mib 192` to expire
slot 1's consensus certificate after it leads the initial write. Its
holder-service certificate remains current. With all three voter kernels
still running and connected, a fresh holder must confirm a different
leader, verify both committed blocks, sync and verify a third, and return
its grant. The live expiry tests record the observed guest clocks against
the issued certificates' expiry window.

Run `--consensus-reissue --blocks 2 --member-mib 112` to reopen two
original journals with reissued consensus leaves after the originals
expire. Local preflight refuses the original expired leaf and reissues for
the wrong key, name, role and CA. One voter cannot confirm status or attach
an ublk writer. With the third voter offline, two renewed voters must restore
quorum, read both committed blocks, sync and read a third, and return the
writer grant. Add `--block-replace` to renew all original voters after the
initial learner admission. The paused replacement must still refuse without
its candidate service probe and complete only with the exact successor quorum.

Run `--service-reissue --blocks 2 --member-mib 112` to restart an original
holder service after its certificate expires. The fixture tests preflight
with the expired leaf and reissues for the wrong key, name, role and CA. It
keeps the third voter offline and blocks holder traffic to the surviving
follower, so the successor must use the renewed service to read old blocks,
sync new data and return its grant. Before the follower joins, the lone
renewed voter must refuse both attach and confirmed status. Add `--rxe-root`
to test the source and reader pairing through that same renewed service,
exact cold software RXE reads, and independent returns before the successor.

The [signed `tidefs/tidefs@91ba456da` receiver](../offline-transfer/README.md#signed-receiver-after-restoring-the-frame-peer-sources)
independently repeated both arms with the packaged Linux 7.3.8 kernel and
built-in ublk. The renewed service alone could not confirm status or attach
a writer. After quorum returned, the writer verified the two committed
blocks, synced and read back a third, and returned its grant. With
software RXE, the fresh reader also verified exact cold bytes and both
reader grants returned before the successor wrote. This repeats the
holder-service renewal result; it does not cover the separate
[first cold read during Raft rejoin](#held-recall-and-split-rejoin-on-91ba456da).

| Arm | Run log SHA-256 |
| --- | --- |
| Writer through renewed service | `c88dbd8e96ea4a36cc1739a5cf9b44448b74f6378b0a8d07b24671778abe7e77` |
| Fresh RXE reader and successor writer | `94777393384136314004de0b3ea666ddad285f5bcd017a340e905195fe096dd7` |

Run `--live-service-expiry --blocks 2 --member-mib 192` to expire the
running leader's holder-service certificate while its consensus certificate
is still current. The voter must stop, and the two peers must elect a leader
that confirms status and serves exact Linux ublk I/O without a reboot.

Run `--client-service-expiry --blocks 2 --member-mib 192` to advance only
a fresh holder's clock beyond slot 1's service certificate expiry. Slot 1
stays reachable on the service port while slots 2 and 3 form the Raft
majority. The holder must reject the expired TLS route, read both committed
blocks through the healthy majority, sync and verify a third, and return
its grant. No voter restarts.

### Signed receiver with live credential expiry

The CLI installed from `tidefs/tidefs@9ea4042b3b78a26ec1f618e04b3577c7200bf7ff`
passed all three live expiry runs on packaged Linux `7.3.8` with built-in
ublk. In the reused-connection case, an expired consensus credential did
not count toward a quorum. The holder could not confirm status or attach a
block device until the two current voters could communicate. In the other
two runs, slot 1 led the original write, then crossed only its holder-service
or consensus expiry. The two unchanged peers elected without a voter reboot.
In every run a successor verified both acknowledged blocks, synced and read
back a third, and returned its grant. All 13 observed guest clocks were
strictly inside their respective certificate windows.

The [same signed receiver](../offline-transfer/README.md#same-build-local-gates-and-live-block-credential-expiry)
also passed the three local gates. Rocq checked expiry, listener shutdown,
and no automatic restart on a subsequent clock change in `VoterReply.v`.
The runtime checks cover three disposable voters over the ordinary TCP path,
not RXE, certificate renewal, or physical host loss.

| Evidence | SHA-256 |
| --- | --- |
| Live expiry run | `8e1751ef962043e8c816eeebe91ed072380eea627a9c4a9bf7dc2d8cc2af6778` |
| Reused consensus connection | `f9d262e4af7577bcb469bb23d0121be0d42a62dae5733380e016ddd644e1faf8` |
| Leader holder-service expiry | `db4803c3f8da1d2691699a0df698216b4fe47c49e382db12601b128066438aef` |
| Leader consensus expiry | `eaca7456ff689bfc1804e227a1fe021d0098557cb851286aca3a52f40fd14654` |
| Rocq recheck | `ef5a4bf76a39a0c0ade2dfe7644f8cf22c76114d22048e8ad56620aa898712a5` |

### Signed block route checks on 76cb3a726

The [signed default install of `76cb3a726`](../offline-transfer/README.md#local-recovery-on-signed-76cb3a726)
passed two independent clustered block checks with built-in ublk on
packaged Linux `7.3.8`:

- **Expired service route.** Only the fresh client's clock advanced.
  The expired service remained reachable from the new holder, but the
  two current voters formed the majority. The new holder skipped the
  expired TLS route, read both acknowledged blocks, synced and verified
  a third and returned its grant. No voter restarted in this check.
- **Wrong promoted consensus route.** The harness cut all participants
  while final membership was pending, restarted the joint configuration
  and then restarted the committed configuration. The stale majority
  refused. The promoted voter rejected the same leaf and journal on the
  wrong consensus port before opening either listener. After restoring
  the recorded port, the successor quorum resumed the exact hold. A
  fresh holder verified both prior blocks, synced and verified a third
  and returned its grant.

Rocq closed the block TLS route decision and promoted learner reopen
properties. This runtime evidence covers the ordinary TCP path, not
RXE rejoin or sustained performance.

| Evidence | SHA-256 |
| --- | --- |
| Client-only service expiry | `1161761c96e7046bc5d94156166e32f14df98a494975055d1e5e1efa77fbe77d` |
| Promoted consensus route | `a58459751237d8053ef8a57437b7c3cf00f6c660138628f6f109cde7973f1229` |
| Rocq recheck | `4d7a60d9d9bb29e92745ca0c22144afa522791dd3b566d9a15740a14010e694b` |

## Prepare the initial voter media

Generate a distinct private key on each host for every role it runs. The
signer does not need any of those keys. On an offline signer, with an
existing owner-only parent directory:

```sh
tidefsctl cluster volume-credentials init-ca /root/block-pki/ca --name tank-block
```

On voter 1, with an existing owner-only directory:

```sh
tidefsctl cluster volume-credentials request /root/block-keys/consensus
tidefsctl cluster volume-credentials request /root/block-keys/service
```

Transfer only the two `request.der` files to the signer, using distinct
filenames. Verify who supplied each request and approve its exact role and
name before issuing. For example, on the signer:

```sh
tidefsctl cluster volume-credentials issue /root/block-pki/v1 --ca /root/block-pki/ca \
  --request /root/block-pki/v1.request.der --role consensus --name v1.example.net
tidefsctl cluster volume-credentials issue /root/block-pki/s1 --ca /root/block-pki/ca \
  --request /root/block-pki/s1.request.der --role service --name s1.example.net
```

Repeat for voters 2 and 3. Use `--role holder` with no `--name` for ordinary
holders, or `--role frame-source --name <source name>` for a holder serving
RDMA frames. Distribute `ca.der` and each `leaf.der` as public inputs; use
the corresponding `private.key` only on its original host. Never distribute
`ca.key`. Bundle output names are never overwritten. After an interruption,
keep a complete named bundle; if no bundle was named, retry. An abandoned
`.volume-credentials-*` directory can contain a private key. Remove it only
after confirming no credential command is still using it.

If stderr reports that a credential bundle was published but its path could
not be printed, keep the bundle with its owner and verify it before use. Do
not generate another identity to replace it. The published bundle does not
enroll a voter or holder. Run `--credential-stdout-full --blocks 2` to
exercise this failure and start the cluster with the exact bundles already
published.

Set certificate lifetimes for the intended deployment. Issuing another leaf
is not a renewal or replacement procedure for an enrolled voter: restarting
with a new consensus certificate is refused by the fixed roster.

For a **new cluster**, create the Pool on dedicated blank media. These
commands write to the selected device; do not use a device containing data
you need. Run them with no other owner of the media:

```sh
tidefsctl pool create tank --no-mount --devices /dev/SEED
tidefsctl volume create tank/test --size 67108864 --devices /dev/SEED
tidefsctl cluster volume-seed tank/test --devices /dev/SEED > seed-report.json
```

The last command takes the complete exported member roster and prints JSON
containing `pool_id`, `dataset_id`, `root`, and `volume_bytes`. It checks the
committed volume and its reachable data read-only. Keep the report with the
cluster configuration. For an initial single-member Pool, run the installer
locally on each Linux voter with the offline seed and its trusted report:

```sh
tidefsctl cluster volume-install-seed tank/test --source /dev/SEED \
  --seed-report seed-report.json --target-device /dev/VOTER_DISK
```

Use the actual device nodes, not symlinks. For a new install, use an
entirely zero, dedicated whole disk of the same size. Keep the source
offline and under your custody. You can also supply an operator-owned
offline regular image. The installer holds an exclusive kernel claim and
verifies the payload before writing either Pool label. It does not enroll
the voter.

If installation is interrupted or the report is lost, rerun the same
command with `--resume` before enrollment. It verifies the synced payload
and both label regions against the source. It reports an exact already
installed seed without writing, or publishes missing labels in order if
the primary region is blank and the backup is blank or exact. Resume does
not repair missing payload or torn labels. If it refuses, do not clear or
enroll that disk; use a blank target. Seed discovery alone does not establish
that both labels were written.

Generate one public deployment bundle from the trusted report and issued
certificates. Use the actual addresses and exact certificate SANs of your
three voters. Supply the certificate for each holder you intend to enroll:

```sh
umask 077
mkdir /etc/tidefs/provision
tidefsctl cluster volume-create-deployment /etc/tidefs/provision/tank \
  --volume test --seed-report seed-report.json --ca ca.der \
  --voter 1 192.0.2.1:19201 v1.example.net v1.der 192.0.2.1:19202 s1.example.net s1.der \
  --voter 2 192.0.2.2:19201 v2.example.net v2.der 192.0.2.2:19202 s2.example.net s2.der \
  --voter 3 192.0.2.3:19201 v3.example.net v3.der 192.0.2.3:19202 s3.example.net s3.der \
  --writer 11111111111111111111111111111111 writer.der
```

Run the directory setup and generator as the same operator. The generator
copies only public certificates, validates the completed bundle, and refuses
to replace an existing directory. Repeat `--writer ID CERT` or `--reader ID
CERT` for additional holders. All initial incarnations are `1`. Distribute
that entire public directory under operator custody, and use its
`deployment.toml` on all voters and writers. Keep the corresponding private
keys on their owning hosts. This command does not enroll or replace any
running voter. On each host,
check its slot and keys before working with devices:

```sh
tidefsctl cluster volume-voter --deployment deployment.toml --slot 1 \
  --private-key /etc/tidefs/private/v1.key \
  --holder-service-key /etc/tidefs/private/s1.key --check
```

This checks the static configuration and local credentials, not the device,
journal, or quorum. To start that slot, replace `--check` with `--create`,
`--state-dir /var/lib/tidefs/private/voter`, and `--devices` followed by the
explicit local member paths. The journal's parent must already exist and be
accessible only to its owner. Writers and readers use `POOL_ID/DATASET_ID`
and the same original `root` (named `genesis` in holder JSON) and
`volume_bytes`.

Run `--deployment-stdout-full --blocks 2 --member-mib 192` to send the
initial deployment path to `/dev/full`. The generator must report the
published path on stderr and refuse an exact retry without changing the
bundle. The test uses that same bundle to enroll the three voters and run
exact ublk writes, readback and grant return.

`cluster volume-seed` only inspects the exported seed. `cluster volume-voter
--create` durably publishes a journal for its slot, then binds that exact
journal to its local copy. Slot 1 initializes Raft; the other two join that
fixed genesis. If setup is interrupted before the journal has any Raft
state, re-run the same `--create` invocation with the same media and state
path. If it reports that the journal already contains Raft state, restart
without `--create` using the original journal, media, and seed report.

Keep the original slot order, consensus and holder-service certificates and
incarnations, and holder certificates, incarnations, and roles. The same
roster is sealed in each block voter journal and used by peer transport and
holder admission. Reopen refuses a changed roster before starting Raft.
Fresh voters with conflicting rosters cannot count each other's messages,
even if they pin some of the same peers. Holder row order does not matter.
Addresses and certificate names are routes to the sealed pins, not identity
changes. Changing a pin, incarnation, or role is not a supported replacement
procedure. Run `--roster-drift --blocks 2` with the Linux runner to test
these refusals and exact readback after restoring the roster.

A bound copy with a missing or different journal cannot serve or create a
replacement journal. Stop and recover the original pair; do not restore an
earlier journal or copy the bound media from another slot. A stage directory
named `.volume-journal-*` is not a voter journal and must never be renamed
into service. The earlier development format that sealed only consensus
identities is not accepted. This workflow starts from a verified **unbound**
seed. Do not erase the journal or re-enroll used media to make it open.
Ordinary unbound Pool roots keep their existing format.

## Check committed reservations

Run the check with the enrolled operator credential. It does not start a
holder, allocate a device, or require access to a voter journal. You can
also use an enrolled writer: replace `--operator` with `--holder "$WRITER_ID"`
and use that writer's key on its own host.

```sh
tidefsctl cluster volume-status --deployment /etc/tidefs/deployment.toml \
  --operator --private-key /private/operator/private.key --json
```

Exit `0` reports `confirmed`, with the answering voter slot, applied
index, and every committed grant, including grants under recall. An empty
list means no grant at that applied index, not permission to attach.
Exit `2` reports `unknown` with no grant list: check voter reachability,
the deployment identities, and majority health. Exit `1` reports invalid
local inputs or a local setup error. Status is not proof that a holder's
device is live, stopped, or fenced. Never use it to release a grant.

If a direct `block attach-writer`, `block attach-reader`, or
`block cluster-guest` attempt reports `grant unconfirmed`, it did not
attach a local device. The attempt may have reached a majority before
its reply was lost. Check reachability and confirmed reservation status
before attempting another attachment. A committed `writer grant busy`
refusal is a different result: leave the old owner's grant in place
until that holder drains and returns it. Neither message fences the
old holder or authorizes another writer.

## Hold block acquisition for planned maintenance

When you create the deployment, issue a separate client credential with
`cluster volume-credentials issue --role operator` and pass its public leaf as
`--operator /absolute/path/to/leaf.der` to `cluster volume-create-deployment`.
Keep its private key on the operator host, not on the voters or attachment
hosts. A deployment created without an operator can still serve the volume,
but it cannot use this command. Editing the deployment does not add authority
to an existing journal.

Use the same public deployment and private operator key for all three calls:

```sh
tidefsctl cluster volume-maintenance --deployment "$deployment" --private-key "$operator_key" status
tidefsctl cluster volume-maintenance --deployment "$deployment" --private-key "$operator_key" enter --revision "$revision"
tidefsctl cluster volume-maintenance --deployment "$deployment" --private-key "$operator_key" resume --hold "$hold"
```

Take `revision` from the confirmed status (`0` before the first hold). Enter
refuses if any grant or writer ticket remains. Stop and drain the holder, and
wait for its committed return; withdraw any queued writer before retrying.
After entry, record the returned `hold` index. A voter restart does not reopen
acquisition. Resume names that exact hold, not the revision from before entry.

Exit `0` confirms status or a committed transition. Exit `1` reports a local
error. If stdout rejected a confirmed response, stderr identifies the
confirmed status, hold, or resume revision. Check fresh maintenance status
before proceeding; an output failure does not undo a committed transition.
Exit `2` means unconfirmed: restore quorum and retry the exact operand or
inspect status. Exit `3` means the transition was refused. Do not treat an
unconfirmed reply as permission to work on the cluster. A held volume is not
a storage fence: it does not stop hosts, release grants, or change membership.

Run `--maintenance-hold --maintenance-stdout-full --blocks 2 --member-mib 192`
to reject the first committed enter and resume responses, and a confirmed
status response, with `/dev/full`. The hold must survive a voter restart and
block a writer. Exact retries must report the original hold and resume
revision, and the old enter request must not reopen the hold.

## Catch up a nonvoting replacement candidate

Use the original deployment with an enrolled operator. On the candidate
machine, generate a fresh `volume-credentials request`; issue its public
request with `--role consensus --name "$learner_name"` on the offline signer.
Keep the private key on the candidate. Install the original verified seed on
its blank member disk with `volume-install-seed`.

On the operator machine, name the exact candidate using its public leaf and
consensus address. Install the updated TideFS package on all three original
voters before admitting it. Do not edit the deployment's voter slots.

```sh
tidefsctl cluster volume-learner --deployment "$deployment" admit \
  --address "$learner_address" --name "$learner_name" \
  --certificate "$learner_certificate" --private-key "$operator_key"
```

On the candidate, use the same public identity and the new local key:

```sh
tidefsctl cluster volume-learner --deployment "$deployment" serve \
  --address "$learner_address" --name "$learner_name" \
  --certificate "$learner_certificate" --private-key "$learner_key" \
  --state-dir /private/learner/journal --devices /dev/CANDIDATE --create
```

On restart, omit `--create` and use the original journal, member and key.
The candidate serves no holder traffic, cannot vote, and does not change the
original voter quorum. The first committed admission fixes slot 4; an exact
retry returns its index. A different identity or route is refused (`3`). If
the outcome is unconfirmed (`2`), restore the original majority and retry the
same candidate. Exit `1` reports a local error. If stdout rejected a
confirmed admission receipt, stderr names the committed index. Restore
stdout and retry the exact candidate; do not choose another identity.

Catch-up can run while the volume is open. To confirm catch-up, first drain
any grants, withdraw any waiting ticket, and enter a maintenance hold. Then
run on the operator machine:

```sh
tidefsctl cluster volume-learner --deployment "$deployment" confirm \
  --hold "$hold" --private-key "$operator_key"
```

Exit `0` reports the matching admission, hold, applied term/index and volume
root. Exit `2` means unconfirmed: check the exact hold, candidate listener and
original majority, then retry. If stdout rejects a confirmed report, exit
`1` identifies the observed frontier on stderr. Restore stdout and confirm
the exact hold again before preparing replacement. The report is an
observation, not a promotion permit or fence. `admit`, `serve`, and `confirm`
do not replace a voter. Resume with `volume-maintenance resume --hold "$hold"`
if no other work needs the hold.

Run `--block-learner --learner-stdout-full --blocks 2 --member-mib 192` to
reject both responses with `/dev/full`. The same candidate must recover the
same admission after voter restart. Readiness must still require the exact
hold, and the learner must not offer voting or holder service.

## Replace one original block voter

Before starting the candidate for a planned replacement, create a second
credential on that machine. Issue it with `volume-credentials issue --role
service --name "$service_name"`. Keep its key separate from the consensus
key. Add the following arguments to `volume-learner serve` (including on
restart, without `--create`):

```sh
--service-address "$service_address" --service-name "$service_name" \
--service-certificate "$service_certificate" --service-private-key "$service_key"
```

This listener proves the new service key to the original voters. It does
not answer holder requests before the successor configuration commits. On
the operator machine, enter an empty maintenance hold and confirm catch-up
as above. Save the exact values from that confirmation. With all original
voters and the candidate reachable, run:

```sh
tidefsctl cluster volume-learner --deployment "$deployment" replace \
  --address "$learner_address" --name "$learner_name" \
  --certificate "$learner_certificate" --retire-slot "$retire_slot" \
  --service-address "$service_address" --service-name "$service_name" \
  --service-certificate "$service_certificate" --private-key "$operator_key" \
  --hold "$hold" --admission "$admission" --term "$term" \
  --applied "$applied" --root "$root"
```

Exit `0` confirms a committed replacement, not current reachability. If
stdout rejects a committed receipt, the command exits `1` and reports the
exact intent and hold on stderr. Do not select another replacement or
resume on the strength of the receipt. If the request exits `2` or the
receipt could not be delivered, check `volume-maintenance status`:

| Confirmed status | Action |
| --- | --- |
| `replacement=none` | No intent was applied at the reported position. Retry the saved request. If it returns exit `3` for an expired observation, confirm a new frontier under the same hold before retrying. |
| `replacement=prepared` | Keep the hold in place and retry the exact saved operands. The original voting set still applies. |
| `replacement=joint` | Restore a majority of **each** set and retry the exact saved operands. Neither set alone can complete the operation. |
| `replacement=committed` | The successor voting set applies. Verify the exact intent and hold before resuming. |
| Unconfirmed (exit `2`) | Restore connectivity and check again. Do not select another slot or resume around the unknown result. |

Once the journal records the intent, only that replacement can advance it.
The hold stays closed through both configurations.

Run `--block-replace --replace-stdout-full --blocks 2 --member-mib 192`
to reject the first final receipt with `/dev/full`. The status before retry
must show the committed intent under the same hold. An exact retry must
return the same intent. A conflicting replacement and the stale old quorum
must still be refused.

After confirmation, while an original holder-service endpoint is reachable,
save the route on the Linux operator host. Use an absolute deployment path
in an owner-only directory:

```sh
tidefsctl cluster volume-learner --deployment "$deployment" save-route \
  --private-key "$operator_key"
```

The command reads the final route from a pinned original voter and writes
`"$deployment.successor"` without overwriting an existing file. It refuses
if no original voter reports a final route. Copy this public file through
the same trusted channel as the original deployment and certificates. Place
it beside each client's deployment file with the same `.successor` suffix.
The file must belong to the account running `tidefsctl` and must not be
writable by group or others. It is not signed for offline verification;
do not accept it from an untrusted source or build it from proposed operands.
Do not edit the sealed deployment to add slot 4.

If stdout rejects the receipt, the command exits `1` and names the saved
file on stderr. Keep the file. Restore stdout and rerun `save-route` while
an original holder-service endpoint is reachable. The retry verifies the
exact route without replacing it. The receipt is not a live quorum check.

Stop the retired daemon. Use `volume-maintenance status` to verify the
hold through the successor quorum, then `resume --hold "$hold"`. Without
the saved file, clients can still discover the route from an original
service. With it, they can authenticate slot 4 directly and confirm that it
reports the same committed replacement. Fresh status, hold changes and grants
still need live quorum; a saved route does not forward requests from a
follower to the leader. Do not transplant the retired journal, member or
keys. This supports one replacement of an original slot, not arbitrary roster
edits, lost-quorum recovery, or physical fencing. It does not change FUSE.

`--block-replace --blocks 2` parks the final membership append, cuts all
participant kernels, and restarts the joint configuration. After committing
and restarting again, it first requires the stale original pair to refuse
fresh status and resume. It then restores connectivity in both directions
between the promoted voter and one surviving original voter. That pair must
resume the exact hold and serve verified writes through ublk.

Add `--saved-successor-route` to save and distribute the public route,
then block the original holder-service ports to the operator and fresh
writer. The promoted leader must confirm the held status and exact resume
using the saved route and serve exact Linux ublk reads, writes and grant
return. After cutting Raft connectivity, fresh status must be unconfirmed.
The same test sends the first save receipt to `/dev/full`. The command must
exit `1` and name the saved route without claiming live quorum. An exact
retry must succeed without replacing the file. It must refuse different bytes and
a symlink to the exact file, leaving each unchanged.

Use `--live-block-promotion` instead to cut the original leader after final
commit, leaving the promoted process running with one surviving voter. Slot
4 must confirm the same intent and hold, resume it, and serve exact ublk
reads, a synced write and grant return without restarting.

Run `--block-replace --lagging-replacement --blocks 2 --member-mib 192`
to keep slot 4 isolated while the original voters finish replacement. The
test restarts all voters, requires the stale old pair to refuse, and then
connects only slot 4 and one surviving original. The pair must confirm the
exact hold, resume it, and serve verified reads, a synced write and grant
return through ublk. Slot 4 can answer a Raft vote request before applying
its stored joint entry; it cannot start an election or serve holders before
it applies the final replacement.

Run `--block-replace --lagging-original --blocks 2 --member-mib 192`
for the reverse cut. Keep original slot 1 isolated while the other voters
finish replacement, then restart all voters. After the stale pair refuses,
allow only slots 1 and 4 to talk, and allow only slot 4 to initiate Raft.
The promoted voter must lead and complete the same exact hold, I/O and
return checks.

Add `--check-promoted-service --member-mib 192` to restart the promoted
voter first without its holder-service arguments, then with a different
service address. Neither attempt may start a listener. Restart the same
journal with the committed service; the successor majority must resume
the hold and serve exact Linux ublk I/O.

Use `--check-promoted-consensus` instead to restart with the same leaf and
journal but the wrong consensus port. The candidate must refuse to serve.
Restoring the recorded port must recover the same successor quorum and
exact Linux ublk I/O.

Add `--replacement-reader` and `--rxe-root` to test the read path after
that write. With only the promoted voter and one original voter online,
a separate Linux ublk guest reads exact bytes, first over RXE and then
from RAM. The warm read still contacts a voter. The reader drains its
cache and returns its grant before the source returns.

## Rebuild a stopped voter's member disk

Keep the original exported seed, its verification report, and each slot's
`journal ID` from voter startup. Record the ID separately from the member
disk. If only the member disk fails, stop that voter and disconnect the old
disk before installing the original seed on an unused replacement with
`cluster volume-install-seed`.

Use the same deployment, slot, original private keys, and surviving journal
directory as before. Keep the original DER certificates in the deployment,
even if they have expired. `JOURNAL_ID` is the recorded 64-digit hexadecimal ID for that slot.

```sh
tidefsctl cluster volume-voter --deployment /etc/tidefs/deployment.toml \
  --slot 2 --state-dir /private/slot2/voter --devices /dev/REPLACEMENT \
  --private-key /private/slot2/consensus.key \
  --holder-service-key /private/slot2/service.key \
  --rebuild-member "$JOURNAL_ID"
```

This replays through the local committed index and exits without opening
listeners or starting Raft. If interrupted, rerun with the same journal and
replacement disk; do not reinstall the seed over the partial rebuild. If the
command reports a completed replay but cannot print the receipt, the same
exact retry confirms the local committed index. After success, start the
voter without `--rebuild-member` or `--create`. If the
original consensus or holder-service leaf has expired, use the corresponding
[same-key renewal procedure](../../docs/CLUSTERED_BLOCK_OPERATIONS.md#recover-after-a-voter-credential-expires).
Do not supply renewed leaves to `--rebuild-member`. Check `cluster volume-status`
with an enrolled holder. The rebuild receipt is not
quorum status and does not change grants.

Use only the original surviving journal. Its ID identifies the enrollment,
not the freshness of a copy. Do not use this procedure to restore a journal
backup, recover lost credentials, or replace a voter identity. The Linux
qualification scenario is `--member-rebuild --blocks 2`. Add
`--rebuild-after-expiry` to expire both leaf types before the rebuild,
then restore a majority with renewed leaves.

For slot 4, use the `journal ID` reported by `volume-learner serve` and the
original candidate consensus certificate (even if expired), matching key,
and surviving journal:

```sh
tidefsctl cluster volume-learner --deployment /etc/tidefs/deployment.toml serve \
  --address 192.0.2.6:19201 --name voter4.example \
  --certificate /etc/tidefs/voter4.der --private-key /private/slot4/consensus.key \
  --state-dir /private/slot4/journal --devices /dev/REPLACEMENT \
  --rebuild-member "$JOURNAL_ID"
```

Do not pass `--create` or holder-service options for the offline rebuild.
When you restart the promoted voter normally, supply its committed
holder-service configuration again. Offline replay cannot promote a learner,
change the roster, or establish that a quorum is available. The Linux scenario
`--block-replace --rebuild-promoted-member --blocks 2` exercises this after
promotion. Add `--rebuild-stdout-full` to either rebuild scenario to lose the
receipt on `/dev/full`. The check requires the same local index on retry and
unchanged disk and journal bytes. To exercise rebuild after slot 4’s original
consensus leaf expires, add `--rebuild-after-expiry` to the promoted consensus renewal
scenario below. After replay, require renewed slot 4 to lead the surviving
pair and serve through its unchanged saved route.

Run `--block-replace --saved-successor-route --promoted-consensus-reissue
--blocks 2 --member-mib 112` to renew slot 4's consensus leaf after expiry.
The candidate and an original voter refuse renewal configuration before
final replacement. After final, the fixture checks wrong identity, route,
role, CA and original digest. A renewed slot 4 cannot confirm status or attach
a writer alone or with an original voter that lacks the original slot 4 DER.
With that exact DER on the surviving original, both nodes must lead in turn,
forcing both TLS directions. The renewed leader resumes the exact hold, reads
old ublk data, syncs and verifies a new block, and commits grant return.

Run `--block-replace --saved-successor-route --promoted-service-reissue
--blocks 2 --member-mib 112` to renew slot 4's holder service. The fixture
first refuses the reissue before final replacement. It then advances the
restarted guests past the original service expiry and checks wrong key,
name, role, CA and original-leaf substitution. The same promoted journal
reopens with the renewed leaf. Alone, slot 4 cannot confirm status or attach
a writer. With one original voting peer, but no reachable original service,
slot 4 must resume the exact hold, serve exact old and new ublk data through
the unchanged saved route, and commit the writer return.

`--block-replace --replacement-expiry --blocks 2 --member-mib 192` cuts
all participants after replacement is committed, then reopens only the
two surviving original voters with the guest clocks advanced past the
promoted service certificate's expiry. The still-running operator guest
sets and checks its clock against the same certificate window. The
promoted service refuses to start. The exact saved request must return the old receipt; a changed
request must not. Live maintenance status must still confirm the hold
before resume. A new writer then verifies the old data, syncs and verifies
another block, and returns its grant through the surviving quorum.

## Request recall of a live block grant

Use the exact grant serial from `volume-status` and the selected holder's
own private key. `volume-recall` does not start a second holder.

```sh
tidefsctl cluster volume-recall --deployment /etc/tidefs/deployment.toml \
  --holder "$HOLDER_ID" --private-key /private/holder/private.key \
  --grant "$GRANT_SERIAL"
```

Exit `0` reports the index of the committed recall, not a drain, return,
or fence. Close users of the old device and let the existing holder drain,
retire its device and return the grant. A pinned device or incomplete
peer transfer can still block the next writer. Exit `2` means quorum did
not confirm recall: check `volume-status`, connectivity, and the original
holder. Exit `1` reports a local error. If it says recall was marked but
stdout rejected the receipt, check `volume-status` and let the existing
holder drain. The output failure does not undo the mark or fence the old
holder. This command cannot recall another holder with a different key
or force-release any grant.

Run `--planned-recall --planned-recall-stdout-full --blocks 2 --member-mib 192`
to reject the first committed recall receipt with `/dev/full`. The CLI must
name the marked grant and index on stderr. Quorum must still show that grant
as charged, and the successor must wait until the old holder retires and
returns it.

## Recover an abandoned writer ticket

See the [operator procedure](../../docs/CLUSTERED_BLOCK_OPERATIONS.md#cancel-an-abandoned-writer-ticket).
Run with `--cancel-writer-ticket --blocks 2 --member-mib 112`. The old writer
keeps a Linux opener while the second writer logs its ticket without
attaching. The harness kills that guest kernel without running cleanup and
lets the old writer drain and return. With no grant left, the abandoned ticket
still blocks maintenance. A different enrolled writer, the wrong key, a
minority, and the wrong ticket cannot clear it. The re-booted writer no
longer has the log or its ticket ID. Only its confirmed status reports the
pending number; another writer sees `null`, the operator view omits it, and
a minority reports `unknown`. The original writer cancels and repeats the
exact ticket without resetting its activation marker or attaching a device.
A third writer reads both old blocks, syncs and reads back a third, and
commits its grant return.

Add `--cancel-ticket-stdout-full` to send the first confirmed cancellation
receipt to `/dev/full`. The command must exit `1` and identify the cancelled
ticket on stderr. A fresh quorum must already report no grant or pending
ticket before the exact retries, which must not reopen the device.

Add `--cancel-after-expiry` to restart the voters and the stopped writer
past the original writer leaf’s expiry, with the original voter journals
and sealed deployment. The original leaf, wrong key, wrong role, and
wrong CA are refused. Status and exact cancellation succeed with the
current same-key holder leaf and a live majority.

## Retire a drained holder

After the holder has returned its grant and withdrawn any queued writer
request, use its original private key to permanently end its admission:

```sh
tidefsctl cluster volume-retire-holder --deployment /etc/tidefs/deployment.toml \
  --holder "$HOLDER_ID" --private-key /private/holder/private.key
```

Exit `0` reports the first committed retirement index. Retrying with the
same identity returns that index. Exit `3` means a grant or queue ticket
still blocks retirement; it was not released. Exit `2` means unconfirmed;
restore quorum and retry the same identity. Exit `1` reports a local error.
If the error says stdout rejected a confirmed retirement receipt, restore stdout and use the same enrolled
identity to retrieve the index. The exit does not undo retirement. This
command cannot replace the holder, free a grant, or fence a device.

Run `--holder-retirement --blocks 2 --member-mib 192` to check retirement
across a voter restart. Add `--retire-stdout-full` to send the first receipt
to `/dev/full`. The CLI must name the committed retirement on stderr, and
the exact retry must return the same index after all voters restart.

## Recover a drained block grant return

If the holder drained locally but the return could not be confirmed, run
this on the original holder with its original private state and key. Use the
exact grant serial from the failed return. Do not copy or reset holder state.

```sh
tidefsctl cluster volume-recover-return --deployment /etc/tidefs/deployment.toml \
  --holder "$HOLDER_ID" --private-key /private/holder/private.key \
  --state-dir /private/holder/state --grant "$GRANT_SERIAL"
```

Exit `0` reports the committed index of that exact return. Exit `2` means
the return is unconfirmed: keep the holder's checkpoint and retry when the
voters are reachable. Exit `1` reports invalid local inputs or a missing or
invalid checkpoint; a stopped process or a missing device is not a substitute.
The command first retries the saved return. If the grant is still outstanding
and quorum supplies a newer recall for that same grant, recovery saves the
new round before sending it. It does not activate the holder, reopen the
device, or return any other grant.

Run `--return-renewal --blocks 2` to withhold the original return before it
reaches a voter, cut the drained holder and elected voter, then replay on the
holder's original state disk. First withhold both the return and the recall
refresh: the checkpoint must be byte-identical. Then allow the fresh
majority's recall refresh but keep the return blocked. The checkpoint must
advance to the newer recall for the same scope and grant, and the grant
must still be charged. Once the return is allowed, two submissions must
report the same committed index without changing the renewed checkpoint.
A distinct holder then reads and extends the same volume.
`--return-recovery --blocks 2` separately checks a committed return whose
acknowledgement was lost. Add `--return-stdout-full` to send the first
confirmed recovery receipt to `/dev/full`. The command must exit with
status 1 and name the committed index on stderr. Quorum must already show
the grant absent, and two retries must report the same index without
changing the checkpoint or reopening the old device.

`--return-reissue --blocks 2` withholds the drained return before a voter
sees it, cuts the holder and voter kernels, and restarts after the writer's
certificate expires. It checks refusal with the expired leaf, wrong key,
wrong role or invalid checkpoint. Before the return is submitted, quorum
status shows the exact recalling grant and a distinct writer is refused.
One voter cannot confirm the return. After electing a leader on the other
two voter disks, the same-key reissue refreshes the old recall and replays
the return. The same committed index is reported twice without reopening
a device. A distinct writer verifies and extends the exact prior data. See the [operator procedure](../../docs/CLUSTERED_BLOCK_OPERATIONS.md#recover-a-saved-holder-return-after-certificate-expiry).

`--source-return-reissue --blocks 2 --rxe-root <rxe-root>` checks the
colocated frame source. A reader verifies exact cold blocks over RXE.
The switch then withholds the source's release handshake after the source
has stopped accepting demands and written its checkpoint. The runner
cuts the source and leader kernels and replays the saved checkpoint with
a client-only source reissue at a clock past the original expiry. The
still-attached sink blocks a writer until the sink returns its own grant.
This does not qualify live credential rotation or physical RDMA.

`--reader-return-reissue --blocks 2 --rxe-root <rxe-root>` checks the same
recovery path for a Linux ublk reader. After two exact cold direct reads
with bidirectional RXE traffic, it stops the reader, withholds the return
after the saved drain, and cuts the reader and elected voter. The original
state disk boots after the old leaf expires. Wrong key, wrong role, and
missing, damaged, or wrong-serial checkpoints refuse. Two valid calls
report the same committed reader return. The remaining source grant is
unchanged and still blocks a competing writer. After the source returns
separately, a distinct writer verifies both old blocks, syncs and reads a
third, and returns its grant. This is software RXE, not physical RDMA or
live credential rotation.

Run `--source-route-expiry source` or `--source-route-expiry sink` with
`--blocks 2 --rxe-root <rxe-root>` to check voter restart with an expired
optional route. A current source must first acquire and cleanly return a
real read grant. After restart at the checked expiry time, one voter
cannot confirm status or attach a writer. The source's voter reopens its
original journal and forms a majority with that same voter without
binding the frame port or starting a source. Static preflight and new
enrollment still refuse the route. A distinct writer verifies the two
original blocks, syncs and verifies a third, and returns its grant.
This does not check live credential rotation or a source with an
unconfirmed return.

## Attach the initial writer

On the writer host, use the same public deployment used by the voters and
select an enrolled writer. The deployment supplies the Pool and volume IDs,
holder incarnation, and all three authenticated service routes. Keep the
private key and persistent state on the writer host. Use a fresh socket
path in an owner-only directory.

```sh
tidefsctl block attach-writer --deployment /etc/tidefs/deployment.toml \
  --holder "$WRITER_ID" --private-key /private/writer/private.key \
  --state-dir /private/writer/state --socket /private/writer/block.sock
```

Wait for the CLI to report the serving Linux block device and managed
endpoint. Use the reported `/dev/ublkbN`, not a guessed device number, and
check its capacity against `volume_bytes` before opening it. Flush writes
through the Linux block device. For a clean stop, close all consumers and
send `SIGTERM` to the attach process. Confirm `writer grant returned at
committed index` in the CLI log; process exit alone does not establish a
return. Use the handoff command below to ask quorum to recall a live holder.

### Refuse an incompatible writer before acquisition

Run the installed Linux runner with `--blocks 2 --writer-host-refusal`
without `--rxe-root`. It writes two blocks and returns the first writer's
grant, then masks `/dev/ublk-control` with a regular file in a separate
writer guest. Immediate attachment and `--handoff-timeout` must both
refuse without leaving a socket, device, activation marker, grant, or
writer ticket. A third writer verifies the first two blocks, syncs and
reads back one new block, then returns its grant. This covers host refusal
before attachment, not failures after device allocation.

### Recover an unused writer after killing its launcher

On a disposable Linux host with ublk, run the focused process-cut fixture
as root in private mount and network namespaces. It starts three canonical
voters with separate loop-backed members and journals in one kernel. The
writer uses the installed CLI, the managed socket, and a real Linux disk.
Use a new absolute work directory for each invocation.

```sh
unshare -mn --propagation private python3 validation/clustered-ublk-cut/unused-writer.py \
    /path/to/installed/tidefsctl /var/tmp/unused-direct
```

Run again with `--queued` to withhold the handoff offer, or with `--spent`
to kill after the local no-admission record is invalidated but before any
new disk appears. With `--control` and a build without this fix, the same
lost-offer cut leaves the grant reserved across voter restart with no
saved return. These are process cuts, not machine power cuts.

The recovery test kills the launcher before it receives a committed offer.
It checks live exclusion, minority refusal, an incorrect grant serial, a
changed authentication tag, and a committed release whose receipt cannot be
written to stdout. Both recovery modes report the same release on retry
without selecting another command. The successor reads the old block through
Linux `O_DIRECT`, writes and syncs a new block, checks both, and hands back.

On the original holder node, use its original private state and enrolled
holder identity with `cluster volume-recover-return --unused-ublk --grant N`.
Get `N` from the exact committed reservation reported by `cluster
volume-status`; a pending ticket or a missing grant is not evidence for
recovery. When the record was invalidated before admission, the option
refuses even if no device appeared. Do not copy or roll back holder state;
launcher death does not prove that the kernel and any openers drained.

### Return an unused writer grant after preflight

Run the installed Linux runner with `--blocks 2 --member-mib 96
--late-writer-host-refusal` without `--rxe-root`. The switch briefly holds
the second writer's acquisition reply. The writer guest confirms the
committed grant through `cluster volume-status`, masks its own
`/dev/ublk-control`, then receives the original reply. The CLI must report
the host refusal, remove the socket without exposing a device, and return
the exact grant through quorum. A third writer verifies both original
blocks, syncs a third, reads all three back, and returns its grant.

Add `--late-writer-pipe-full` to run the same check with the second
writer's stderr pipe full, blocking and unread. The writer must exit with
status 1 without a device or socket and leave the drained checkpoint.
`volume-status` must confirm the grant is gone before the third writer
attaches. The stderr message is not a return receipt.

This covers failure before Linux attempts device allocation. To check a
live writer is not released while Linux still has an opener, use
`--writer-handoff --blocks 2 --member-mib 192` separately.

#### Independent signed late-refusal and live-opener checks

On the [disconnected install of `tidefs/tidefs@dc0544005`](../offline-transfer/README.md#offline-verified-dc0544005),
quorum confirmed writer grant serial 2 at applied index 7 before the guest
received the original reply. The writer then refused before Linux device
allocation. It exposed no socket or device, returned that exact grant,
and left no grant or ticket at confirmed applied index 9. A distinct writer
read both original blocks, synced a third, read all three exactly, and
returned its grant.

In the separate live-opener control, the successor obtained a ticket but
could not attach or write while the old writer retained its original open
block descriptor. After the old holder drained and returned its grant, the
successor performed the same exact read, synced write, and readback, then
returned. Both tests used separate voter and holder kernels on one physical
host with packaged Linux 7.3.8 and TCP. They do not test RXE routing or a
refusal after Linux device allocation begins.

Rocq and `rocqchk` checked `DeviceDrain`: unused writer return requires pin
discharge; a managed writer with a pin cannot return, and an attempted
writer requires quiescence. The quorum queries and Linux holder checks
establish what the actual test observed; the model does not prove them.

| Test | Log SHA-256 |
| --- | --- |
| Refusal after committed grant | `9d3973138a40c73b3633380abcca303fe6bee9669bf9a2f7d06047331a2e1f8f` |
| Live-opener handoff | `d8f96310bfe335b34d71e270a63e9bf838dca698038d4abc81f958cb2f24fff7` |
| Rocq check | `aa54f9af7ade50c349b8e1f76ce1c274ab7f755ba473f40c482a1e75a56fc1fe` |

### Independent signed TCP writer and recovery checks

The [disconnected install of `tidefs/tidefs@b484b22e4`](../offline-transfer/README.md#offline-verified-b484b22e4)
used packaged Linux 7.3.8 with separate voter and holder kernels on one
physical host. With an incompatible `/dev/ublk-control`, immediate and
queued attachment refused before activation. Quorum reported no grant
or ticket. A distinct writer read both original blocks, synced a third,
read all three exactly, and returned its grant.

In the separate writer election test, the original ublk descriptor
read and flushed after the surviving pair elected a leader. After all
three voter kernels were cut and restarted, a distinct reader verified
both blocks and returned. A second cold TCP control also recovered both
blocks after restarting all three voters. Rocq and `rocqchk` checked the
pre-acquisition refusal rule in `DeviceDrain`. These runs do not test
late refusal after acquisition, routing over RXE, or physical site loss.

| Test | Log SHA-256 |
| --- | --- |
| Invalid writer host | `712ee5c5526e50038992d589a79d907fc703f824d63ce8a37e7f600fbf851123` |
| Writer across leader loss | `0e5f42cc1cab810ca8cb7c0e6a60aba545f568561fbe346c9e6feaf5dca0721e` |
| Three-voter cold TCP control | `535253695e4b4a400c59f0b412fe12ded1ab11369dd0342b72dd07b1a34625a3` |

## Read the recovered volume through RXE

### Lose the voter during the source's block witness lookup

Use the full-restart runner with `--rxe-root RXE_TREE --blocks 2
--member-mib 192 --switch-trace NEW_FILE --source-witness-leader-cut`.
The switch intercepts the source's first block-witness TLS connection
after its read-pair check and cuts that voter kernel before any RXE packets.
The runner requires exact bytes on the first reader pass, RXE traffic
in both directions, and committed return of the reader and source grants.
The application does not retry the read.

On Linux `7.0.0-44-generic`, the previous CLI returned `EIO` at sector
16392 even though the surviving voters elected a leader. The fix obtains
the same block witness through a fresh pinned round on a surviving voter,
within the original demand deadline and before posting a SEND. The
installed candidate read both blocks exactly and returned both grants.
This does not explain the intermittent signed TLS EOF or qualify RXE after
source Raft rejoin or on physical RDMA hardware.

A separate `--minority-read` control refused reads with one voter and sent
no peer payload during the refusal. In one candidate run, the first warm
read after quorum recovery still returned `EIO` without opening a new
frame connection. The older build and a fresh candidate run recovered on
the same descriptor and completed writer handoff. The intermittent warm
refusal remains open; it did not reach the source witness lookup.

### Interrupt the first warm block witness after quorum recovery

Pass `--rxe-root RXE_TREE --minority-read --warm-witness-route-cut
--blocks 2 --member-mib 192 --switch-trace NEW_FILE` to the full-restart
runner. After the same live Linux descriptor refuses reads with one voter,
the runner restores both peers and waits for voter 2 to confirm a majority.
It then withholds only the first reader block-witness TLS stream to voter 2.
Raft, other TLS streams, and RXE remain connected.

On Linux `7.0.0-44-generic` the diagnostic baseline returned `EIO` at
sector 16392 after the cut. The installed fix got a fresh witness within
the original deadline and returned the warm block and hole exactly on the
first read, without a new peer frame or application retry. The next cold
read used RXE, the reader and source returned their grants, and a distinct
writer synced and read back its update. The focused `CanonicalBlockWitness`
model checks that the second pass needs one exact authenticated reply and
cannot follow a checked rejection.

One run on each build failed separately during initial cache seeding, before
minority or the witness cut, with a frame-source TLS EOF before SEND. A
separate instrumented run traced that symptom to the RXE route error below.
The uncontrolled warm failure remains unexplained. Neither test qualifies
signed rejoin or physical RDMA.

### Restore the first cold read's RXE route

Pass `--rxe-root RXE_TREE --minority-read --first-rx-route-cut --blocks 2
--member-mib 192 --switch-trace NEW_FILE` to the full-restart runner. The
reader guest withholds its IPv6 route to the source GID and restores it
after the kernel's RDMA resolver returns `ENETUNREACH`. The IPv4 control
stream and Raft remain connected. This uses Linux tracefs, RDMA kretprobes,
and IPv6 policy routing in the guest (`7.0.0-44-generic` in the test).

The diagnostic baseline returned `EIO` at sector 16392 even though the
route was restored. The installed fix repeated setup only while the same
queue pair was confirmed in INIT. The original first read returned exact
bytes over RXE without retrying the device read or a posted receive or SEND.
The runner then checked minority refusal, recovery of warm and cold reads
on the same descriptor, and a distinct writer after both grants returned.
`PeerFrame.v` checks the idle-state and deadline conditions for retry and the
existing rule that SEND needs matching READY after a posted receive.

This does not explain why the route was briefly unreachable on an uncut
boot or qualify signed rejoin, physical RDMA, or a permanent route outage.

#### Observe route setup without cutting traffic

Add `--rxe-route-trace` to a plain or minority RXE restart with
`--switch-trace`. You can also use it with the forced route cut above. The source and reader guest consoles each record
`resolve_rdma`, `modify_qp`, and `query_qp` with result codes. `modify_qp`
logs the requested state; `query_qp` logs the reported state when `rc=0`.
State 1 is INIT, 2 is RTR (ready to receive), and 3 is RTS (ready to send).
Guest timestamps order events within a guest, not across the two guests.
Use the switch trace to compare the frame control stream and RXE traffic.

The probes require an x86-64 kernel with tracefs kretprobes and the named
verbs and RDMA resolver functions. Probe registration failures fail the
run; use both consoles even on a failed read. The observer doesn't change
routes, retry the read, or record payload bytes. In the forced route cut,
it runs in a separate tracefs instance from the route-restore trigger.

On stock Linux `7.0.0-44-generic`, the forced cut recorded resolver and
RTR errors of `-101` (`ENETUNREACH`), a successful query showing INIT,
then successful RTR and RTS on the retry. The ordinary two-block control
recorded successful setup on both guests without an INIT recheck. Both
runs verified exact data and grant return.

An independent uncut 128-block attempt on the signed QA build
`tidefs/tidefs@d11fa335c` did not reach the restarted read. The recovered
source activated RXE, then failed to mount tracefs at `/sys/kernel/tracing`.
The packaged Linux 7.3.8 kernel's symbol map has the RDMA resolver but no
tracefs initialization or kretprobe registration. The captured source
console SHA-256 is `7b4bc20f256baed035145ab909434082492791d2ad6c6091719463bc8a17245c`.
This was a fixture refusal, not a second `ENETUNREACH` observation.
Keep this stock-kernel trace as a control. To attribute the signed failure,
observe the userspace verbs return and any INIT recheck on the packaged
kernel, or label a tracing-enabled kernel as a different diagnostic build.
Neither substitutes for an uninstrumented signed recovery run.

### Independent signed block-witness recovery checks

The disconnected signed install of `tidefs/tidefs@3c40c2e7` passed both
witness cuts using packaged Linux 7.3.8 guests and built-in RXE on one
physical host. The switch trace attributed both cuts to the intended
first witness stream.

- **Source witness:** After all three voter kernels restarted, the switch
  cut voter 1 during the source witness lookup, before any RXE packets.
  Voter 3 confirmed a fresh majority. The first direct reader verified
  both blocks, the switch observed bidirectional RoCEv2, and the source
  returned its grant at committed index 13.
- **Warm reader witness:** The original direct descriptor refused warm
  and cold reads in minority. After voter 2 confirmed a majority, the
  switch withheld the first warm witness stream. The same descriptor
  read the warm block and hole exactly without another frame, then read
  the cold block through RXE. The source returned at committed index 11,
  the reader drained, and a distinct writer synced and read back a third
  block.

The cuts did not reproduce or resolve the intermittent frame-source TLS
EOF before SEND, uncontrolled warm refusal, or source Raft rejoin failure.
These are single-host guest tests, not physical RDMA acceptance.

| Test | Log SHA-256 | Switch trace SHA-256 |
| --- | --- | --- |
| Source witness cut | `2b93f823ee99862eaaa74e4f596a3d0b6543ab640eb6ff6b187e4481e943f83a` | `745440b769870254f9f7dd25d2b2201b8b02da18dfcddc992505b7fe60697642` |
| Warm reader witness cut | `d30b9dcfe62c8d96dc6e7780e479b523e30475c75db058be6ec46170e665400f` | `5561333d67deb36243a6822c31f961f0430a1cb8ca02331b34cc62bff8757e17` |

#### Signed repeat on the shipped overwrite revision

The [disconnected install](../offline-transfer/README.md#offline-verified-333038d3e)
from `tidefs/tidefs@333038d3e8d5162ffca43102ba0fdc1f38df0b32` passed
both cuts on the packaged Linux 7.3.8 guests. After all voters restarted,
the source arm cut voter 1 before RXE and voter 3 reached a fresh majority.
The original direct read returned both exact blocks in 6.831 seconds;
RoCEv2 packets crossed between guest kernels and the source returned its
grant at committed index 13.

The warm arm refused warm and cold reads in minority, then recovered on
the same descriptor after the intended witness stream was withheld.
The source returned its grant at index 12, the original reader drained,
and a new writer synced and read back a third exact block. Neither arm
qualifies uncontrolled TLS EOF, source Raft rejoin, promoted consensus
renewal, or physical RDMA.

| Test | Log SHA-256 | Switch trace SHA-256 |
| --- | --- | --- |
| Source witness cut | `455f843aaf2f12cb99827f6abeb45a3e9ba7dca4d8c5d24937995bc80c6bb9b0` | `6af7cadad583c6885b8df5de8daba94f15e76d2a346bf594b9a7c74b914a7e57` |
| Warm reader witness cut | `9e9fc53d9c1a5080c42eb23d2cdbfff10c1c745d0766f232a465641843ab2c39` | `ab2991bb4077d4586df50913b17f952583e309f784792db4da0962b3915876e4` |

#### Signed witness cuts on OpenRaft 0.9.26

The [disconnected receiver](../offline-transfer/README.md#offline-verified-1e71b0b4)
from `tidefs/tidefs@1e71b0b4` passed both targeted witness cuts on packaged
Linux 7.3.8 on December 14, 2026 UTC. After all three voter guests were
restarted, the source cut killed voter 1 during witness lookup before
RXE. A fresh majority served the two exact blocks over RXE, and the
source returned the grant. The warm arm withheld the witness stream;
the original descriptor refused warm and cold reads in minority, then
returned exact bytes after recovery. The source returned the grant, the
reader drained, and a successor synced and reread a third block.

This revision predates native pre-vote. It does not qualify source Raft
rejoin, the unexplained TLS EOF, or physical RDMA.

| Test | Log SHA-256 | Switch trace SHA-256 |
| --- | --- | --- |
| Source witness cut | `90ee9b0630244a32e7ff726bdda8bb76ba6379a21628a075916c59574b9267c7` | `96d7c2f53cb34313047feb061bd95754f68105b902e60aa6028efa5a40628f30` |
| Warm reader witness cut | `913e24c8ae874459e291ffa852eac793e7613091312fc14403e0203749db21fa` | `dbd862ce171a79829601329401d58574e62102f808a886d1df08317c577ee1ff` |

For transport diagnosis, pass `--switch-trace NEW_FILE` to record TCP
metadata on the voter, holder, and RDMA frame control ports. The trace lists
host monotonic nanoseconds, source and destination slot and port, TCP sequence and
acknowledgment numbers, flags (hex), payload length, and the switch send
result (`forwarded` or an errno). It records no payload and omits deliberate
fault cuts. `forwarded` means the switch socket accepted the frame, not
that the guest consumed it.

Add `--rxe-root /path/to/private-rxe-guest-tree` to use the read-only CLI
instead of a second writer grant for recovery readback. The guest tree must
contain `bin/rdma`, `bin/ibv_devinfo`, their runtime libraries and RXE provider
under `lib`, `lib64` or `usr`, and `etc/libibverbs.d`. By default, the tree
must also contain matching uncompressed `ib_core.ko`, `udp_tunnel.ko`,
`ip6_udp_tunnel.ko`, `ib_uverbs.ko`, and `rdma_rxe.ko` at its root. With a
kernel that builds RXE in, such as `linuxKernelStable`, add
`--rxe-driver builtin` and omit those modules. Use `builtin` for the ublk
argument too if that same kernel builds ublk in. Both RXE modes require
successful link creation, a nonzero GID, and an active userspace port.
Keep the provider at its original absolute path
within the guest tree, for example `usr/lib/x86_64-linux-gnu/libibverbs/`
on Ubuntu. The runner also copies the default Nix CLI's matching RXE
provider and configuration at their Nix store paths; the host tools'
provider does not substitute for them. The build host supplies iproute2 `ip`.
The fixture enables IPv6 link-local and installs the known neighbor entry at
both ends of its private link; the source and sink pin those trusted GIDs.

The fixture enrolls two separate read-only leaves on all three voters. Voter
2 starts `cluster volume-voter --frame-source-config /source.json` when it reopens
its original disk. The source stages from that voter's applied Pool. The
reader VM starts `block attach-reader` with the same deployment bundle as the
voters and writer. Its managed socket owns the only consumer descriptor.
The runner requires exact data, bidirectional RoCEv2 traffic, device and
socket retirement, and separate committed sink and source returns. Without
`--handoff`, it sends `SIGTERM` to the source voter after the sink exits.

```sh
tidefsctl block attach-reader --deployment /etc/tidefs/volume/deployment.toml \
  --holder "$reader_id" --private-key /etc/tidefs/private/reader.key \
  --state-dir /var/lib/tidefs/reader --socket /var/lib/tidefs/reader/block.sock \
  --rdma-route /etc/tidefs/private/reader-route.json
```

The owner-only route JSON has `source` (the read-only source holder ID),
`source_address`, `source_name`, `source_gid`, and `local_gid`. The reader
and source must be distinct read-only holders in the deployment. The
optional `cache_frames` caps retained payloads at 0–32 canonical frames
(default 32); a 4 KiB block uses two. Zero disables payload retention, not
verification. The limit excludes in-flight buffers and applies per attachment.
The source's owner-only JSON takes `source` and `sink` (distinct read-only
holder IDs from the voter's own deployment), `private_key` (the source's
owner-only PKCS#8 DER key), `state_dir` (the source's existing absolute
owner-only holder state directory), `local_gid`, `sink_gid`, and `listen`.
It does not repeat the voter roster, root, or certificates. Add
`--frame-source-config /path/to/route.json` to `volume-voter --check` to
validate the route and source key without opening a device, journal, or socket.
The fixture's `run.py` emits both routes. Keep local keys and state private and
durable. Do not delete activation markers to retry or infer a return from process exit.
Control uses mutually authenticated TLS. Cold payloads require a working
verbs route; there is no TCP payload fallback. The clustered path uses the
first verbs adapter, port 1. Set `local_gid` to the exact GID on that port;
its table index need not be zero. A missing GID refuses cold I/O rather
than using the default address. RXE is not physical RNIC DMA
qualification. An eight-block run is a smoke test, not a package or performance
acceptance result.

With `--rxe-root --blocks 2`, add `--rxe-mapped-gid` to check exact recovery
using non-default IPv4-mapped GIDs in both directions. Use
`--rxe-mapped-gid=missing` to check that an absent sink GID returns `EIO`
without changing the buffer, opening a frame connection, or sending payload.

With `--warm-minority-read --blocks 3`, add `--reader-cache-frames 2` to
check that the last block hits, the first block requires a peer read, and
the last block then requires a refill. Use `--reader-cache-frames 0` to
check that all three probes use the peer. Both modes require voter contact
on the same ublk device and refuse the final block in minority.

With `--reader-cache-frames 2`, add `--reader-host-ram free` to check the
same hit/refill pattern using a real host reservation. Use
`--reader-host-ram full` to keep that attachment's configuration but hold
the only host slot exclusively. The reader must report bypass and fetch
all three probes over RXE. Both still require fresh voter contact and
refuse in minority. See [host policy](../mounted-ram-admission/README.md).

### Measure scan pressure on the default peer cache

Run the fixture from `tidefs/tidefs@e80512111` on
`experiment/default-peer-scan-pressure` with a fresh output directory for
each arm. Use the unchanged FIFO binary from `tidefs/tidefs@f55ba6505`
and the CLOCK binary from `tidefs/tidefs@d6f386678`.

```text
--rxe-root <rxe-root> --blocks 36 --member-mib 192 --warm-minority-read
--reader-host-ram free --default-peer-scan
```

Leave the default 32-frame limit in place. Prime 16 blocks. Read block 1
between groups of four scan reads over blocks 17–36. Then make block 36
the recurring block and scan blocks 2–21. Time the 50 direct 4 KiB reads
in the two sequences, excluding priming, warmup, and minority refusal.
Check exact bytes and voter responses for each probe. Both builds made
80 peer frame connections for the scans. FIFO made six more for the
recurring blocks; CLOCK made none. Both refused the final warm block in
minority without peer payload. This measures a single reader's mixed
workload, not isolation between datasets or clients.

| Trial on Linux `7.0.0-44-generic` | p95 (ms) | Reads/s | Log SHA-256 |
| --- | ---: | ---: | --- |
| 1 — FIFO | 178.807 | 8.225 | `758f87b486cad65a0d5f7103b9139c395c374bf57f9a01c1d789a43196e53987` |
| 2 — CLOCK | 179.731 | 8.624 | `013f6379535bb954e49a9ca6b0795855297b2cd44d4fd1c0aa4a42b873ddb862` |
| 3 — CLOCK | 185.575 | 8.335 | `e8ac2e7fc0417a7393f8670ca4d71b913dcf238e72c5f28c8697616ae24d1efc` |
| 4 — FIFO | 180.015 | 8.356 | `691df38057bc63cdb188b14f9982ea42785d469134a801a3deb4edd733d5475b` |
| 5 — FIFO | 173.461 | 8.929 | `7f066f39544c59a3dcbf210b76e3a423b22a7c5408a7269d5712aa042d5ab2b6` |
| 6 — CLOCK | 171.555 | 9.019 | `0755a80b05eeafaca8d2f6b45150e34016456848c8f87e82834ce00b0424a3d0` |

The throughput change is smaller than the control's run-to-run variation.
This nested software RDMA test does not qualify performance against Ceph.
The CLOCK implementation and its [focused checks](../../proofs/cluster-delegation/)
are at `tidefs/tidefs@df91933ee`; the runtime remains experimental.

### Check host admission before cluster RAM

Use the locked full build and runner from
`tidefs/tidefs@cee07609d` (`experiment/current-ordered-ram-host-first`).
Use the [RXE setup](#read-the-recovered-volume-through-rxe) and run each
arm with `--blocks 3 --member-mib 192 --cluster-ram MODE`, replacing
`MODE` with `legacy`, `capped`, or `host-full`. Run each arm with fresh
guest state. All three use separate reader kernels and the same exact
direct ublk reads on Linux `7.0.0-44-generic`.

| Mode | First reader's repeat RXE datagrams | Second reader's repeat RXE datagrams | Log SHA-256 |
| --- | ---: | ---: | --- |
| `legacy`: no cluster budget | 0/0 | 0/0 | `3a29e6a628c358aa783ce2620f13486798e1edf619efbf35e5644098d7827610` |
| `capped`: one 128 KiB cluster credit, both hosts free | 0/0 | 32/2 | `cdbc159fb6bc6d3bb8cd01bf4d2da19afb8f15cfd3d4d7e1e44e9224dde27cea` |
| `host-full`: same credit, first host slot occupied | 32/2 | 0/0 | `cef008bf66a9682d13d3f99f4376502646ee961c30ef3922e535d7c90e479d51` |

Both capped arms kept the same device and socket and the same cache
behavior through a leader kernel cut. Once the cached reader drained
and committed its exact return, a fresh reader used the released credit.
The already-attached reader still bypassed. All reads checked exact
bytes and observed voter responses. The exercised CLI SHA-256 was
`26798ad7edc77180ec3702a27fabb86658d97775fcd55b5944f66cbc88d38fb8`.

The journal test checks replay of a charged grant and refusal to reopen
with an absent or different cap. An explicit cap uses `TIDERA03`;
unconfigured journals keep `TIDERA01`. There is no live conversion or
resize. The reservation and journal suites passed, as did the Rocq
assumption audit
(`2496bf5ecc1846dc5a29430174f863ab7976921238e62ecca0bbc86ccb2723e8`).
These checks cover managed block readers, not filesystem readers, the
kernel page cache, or competitive performance. The runtime remains
experimental.

### Compare capped peer RAM with kernel RBD

Use the two runners at `tidefs/tidefs@87bcf2d3d`
(`experiment/ordered-ram-kernel-rbd-runtime`). On the same host, start fresh
guests and disks for each run in this order: RBD/TideFS, TideFS/RBD,
RBD/TideFS. Both arms use Linux `7.0.0-44-generic`, four guests during
measurement with two vCPUs and 1,152 MiB each, 2 GiB raw backing images,
and the same direct 4 KiB QD1 consumer. Ceph `19.2.3-0ubuntu0.24.04.3`
uses kernel RBD, three clean replicas, CephX, and secure Messenger v2.
The TideFS arm uses software RXE and one ordered 128 KiB allowance;
the fixture limits the reader to two frames to force alternating misses.

```sh
python3 validation/ceph-rbd-reference/nested.py \
  "$kernel" /usr/bin/busybox validation/clustered-ublk-cut/consumer.c \
  "$new_rbd_scratch" --release 7.0.0-44-generic --modules-root "$modules_root"
python3 validation/clustered-ublk-cut/run.py \
  "$cli" "$kernel" /usr/bin/busybox "$ublk_module" "$new_tidefs_scratch" \
  --member-mib 2048 --rxe-root "$rxe_root" --blocks 3 --warm-minority-read \
  --reader-host-ram free --reader-cache-frames 2 --peer-cache-slots 1 --read-timing
```

Each run measured three batches of 32 exact reads per pattern, with
one conditioning read per sample. The table gives the median batch p95
and reads/s including conditioning for each fresh run. The matching
alternating pattern does not force a Ceph OSD cache miss.

| Carrier and run | Repeated p95 (ms) / reads/s | Alternating p95 (ms) / reads/s | Log SHA-256 |
| --- | ---: | ---: | --- |
| RBD 1 | 1.706 / 350.300 | 2.115 / 297.421 | `4dde71ec9caa05ad6e27b121efb569a8cec2eda3f5839a1c5974c0ceb2715670` |
| TideFS 1 | 9.279 / 66.534 | 198.408 / 3.161 | `307e7e13f97323724df0b204471c4832826d1ab0c36a9611223513b8914634e1` |
| TideFS 2 | 10.145 / 67.460 | 190.497 / 3.262 | `b5daaad73ff2fd13beffeb07294ca9dba5667d21b66af16e01e7c8a4993852ab` |
| RBD 2 | 2.120 / 284.529 | 2.034 / 291.203 | `534a6cb30dc40b4cc5f4205ab9ea032e60c8fea98dc0e1c3707d9ac2345218bd` |
| RBD 3 | 2.091 / 279.766 | 2.136 / 284.595 | `0e8a6937ca65d3f16c2951a6fc230c69df3e055abdd471ed584ed216fb5deeaf` |
| TideFS 3 | 9.575 / 66.816 | 196.786 / 3.084 | `46d979e436aaf1db198f7970c35e876a38aea602b21894a80334d00267fe7fae` |

Across run medians, TideFS repeated-read p95 was 4.58× the RBD p95
at 23.5% of its read rate. Alternating-read p95 was 93.0× the RBD p95
at 1.09% of its read rate. RBD repeated-read p95 spread was 19.8% of
its median, above the 5% noise allowance. Reader CPU steal was 0–4.55%
on RBD and 0.91–3.03% on TideFS. RBD reported no switch drops. TideFS
saw voter replies in every batch, with 0/0 RXE datagrams on repeated
reads and 2,048/128 on alternating reads. All three TideFS runs refused
the final warm read in minority without peer payload.

This compares the delivered read paths under the same workload, not
equivalent durability, fencing, or physical networking. It does not
qualify the cap. The TideFS CLI from `tidefs/tidefs@3c2ee569d` had SHA-256
`9fa7175ab9df192291d604f3a301e4e8bf8c3f64fb42a1f338d156492167c5a2`.

### Refuse initial host RAM policy while a reader retains data

Run with `--rxe-root <rxe-root> --blocks 2 --member-mib 192
--warm-minority-read --reader-host-ram initialize-guard`. The managed
reader starts without a host policy. After a cold and warm sweep,
initialization must refuse without creating a policy file. The same ublk
device then serves an exact direct read with fresh voter traffic but no
peer payload. The command can publish the complete roster after the
reader drains and returns its grant. This is a node policy, not a
quorum-enforced cache limit.

### Measure how Linux splits a warm 128 KiB read

Run with `--rxe-root <rxe-root> --blocks 2 --member-mib 192
--warm-minority-read --read-window-order wide-first`. Run again with
`split-first` to reverse the order. The aligned window contains two
populated blocks and 30 holes. Both reads use `O_DIRECT` on the same
live ublk device and check every byte. The runner reports Linux read
completions and sectors, voter packets, and elapsed time. It checks that
neither warm read sends peer payload. A separate 4 KiB read still has to
return `EIO` with one voter.

On Linux `7.0.0-44-generic` with the CLI from `tidefs/tidefs@31b2c7713`,
all three boots reported a 4 KiB queue limit and 32 completions for each
128 KiB window, regardless of syscall count. Voter packet counts are not
witness counts. The elapsed times (wide/split: 306/313, 223/237, and
245/254 ms) varied too much to qualify a speedup. An exploratory wide
minority read did not return within the runner's 30-second deadline;
only the single-block minority refusal is established here.

### Try a bounded witness per Linux request

Use the CLI and runner from `tidefs/tidefs@d722102f5`
(`experiment/clustered-range-witness`). With the same options as the
128 KiB probe above, pass `--read-window-queue range --read-window-late-miss`
for the experimental run. Omit those two options for the 4 KiB control.
Both use the same binary. Use a fresh output directory for each run. The
experiment uses one fresh voter check per request up to 32 KiB. Cache
misses still check the pair before each receive. The sink shares one
deadline through voter lookup, transport setup, and receive polling.
It does not reuse witness authority across requests.

These six runs used Linux `7.0.0-44-generic`, real ublk, software RXE,
and three enrolled voters. Both arms checked the same 128 KiB of exact
bytes and sent no warm peer payload. A single aligned read completed
four requests in range mode and 32 in the control. Thirty-two separate
4 KiB syscalls completed 32 requests in both modes. Packet counts include
transport traffic and are not counts of protocol calls.

| Run (in execution order) | Wide / split (ms) | Wide voter packets, out/in | Log SHA-256 |
| --- | ---: | ---: | --- |
| 1 — 4 KiB | 211.052 / 229.465 | 274 / 245 | `27807dab4e81cc62d2f8a6cf32cfaf6f6e1bd90b56e6524bd90e418578376928` |
| 1 — 32 KiB | 30.926 / 233.685 | 40 / 35 | `2b9bf6fd16cf4f3cb5b34e156783adb867d7b5bb6f7041c8f2f71f9d07e4e288` |
| 2 — 32 KiB | 28.942 / 202.621 | 37 / 36 | `2b02da2247f598234ba1814feda773257c63e0bc716bcb485e085f7bb8fefbed` |
| 2 — 4 KiB | 240.199 / 238.177 | 270 / 251 | `62c7da0c6ca2cf484d52496c5d8962115cc86dafe59e2bfbae14da56945e4b02` |
| 3 — 4 KiB | 406.246 / 723.527 | 284 / 261 | `052fcd15360974171501b0c580c3ad823ee56132bff95f5c3ae2355b1a7833ac` |
| 3 — 32 KiB | 32.468 / 261.681 | 42 / 36 | `ed90716e5a8e3a7d95c3c18b8a0a4eeb8ad5849a55080899b54d92d91269477a` |

In each range run, the harness let the first fragment arrive, then cut
only the next sink pair lookup. The cold 32 KiB read returned `EIO`
without writing to the application buffer. After restoring the route,
the same disk fetched all four material fragments and returned exact
bytes. With only one voter, a warm 32 KiB read also returned `EIO`
without changing the buffer or sending peer payload. The cache tests
independently reject a late bad fragment and recall after preparation;
the `CanonicalBlockWitness` model checks the bound and complete publish.

The optimized CLI built from `tidefs/tidefs@09b85b058` had SHA-256
`8b17e7bb5941e6ab40526ed9a2b36d8c80c5efafb830c5f42526cb5ed5da4d03`.
The timings vary by more than the acceptance allowance, and these are
not latency distributions or a kernel RBD comparison. The range can
hold the voter's Pool owner longer than the detached 4 KiB read. Measure
sibling p95 before promotion. This does not qualify 128 KiB minority
refusal, physical RDMA, or a new node or cluster limit.

### Compare warm 128 KiB reads with kernel RBD

The 32 KiB range reduced ublk request count, but its warm 128 KiB read
still took 13.2× the kernel RBD p95 and delivered 7.2% of its throughput
in this comparison. The runtime remains experimental.

Use the two runners at `tidefs/tidefs@50a08cd81`
(`experiment/clustered-range-rbd`). Use an empty scratch directory per arm.
The TideFS CLI from `tidefs/tidefs@09b85b058` had SHA-256
`8b17e7bb5941e6ab40526ed9a2b36d8c80c5efafb830c5f42526cb5ed5da4d03`.

```sh
python3 validation/ceph-rbd-reference/nested.py \
  "$kernel" /usr/bin/busybox validation/clustered-ublk-cut/consumer.c \
  "$new_rbd_scratch" --release 7.0.0-44-generic --modules-root "$modules_root" --wide
python3 validation/clustered-ublk-cut/run.py \
  "$cli" "$kernel" /usr/bin/busybox "$ublk_module" "$new_tidefs_scratch" \
  --member-mib 2048 --rxe-root "$rxe_root" --blocks 2 --warm-minority-read \
  --read-window-order wide-first --read-window-queue range --read-window-timing
```

Both carriers used Linux `7.0.0-44-generic`, four guests during timing
(two vCPUs and 1,152 MiB each), 2 GiB raw backing disks, and a 64 MiB block
export on one host. The same QD1 `O_DIRECT` consumer verified two seeded
blocks and 30 holes at the same aligned offset, with one 128 KiB syscall
per sample. Both arms primed the exact range before timing. Kernel RBD
used Ceph `19.2.3`, three clean BlueStore replicas, CephX, and secure
Messenger v2. TideFS used software RXE and fresh voter checks. This
matches the offered read workload, not durability, fencing, backend
cache occupancy, or physical networking.

Each run measured three batches of 64 reads. The table gives the median
batch p95 and throughput for each run. Each batch p95 is the 61st sorted
syscall time. Batch throughput includes byte verification but excludes
attachment and priming. `WIDE-SAMPLES` retains each syscall duration.

| Arm (execution order) | p95 (ms) | MiB/s | Log SHA-256 |
| --- | ---: | ---: | --- |
| 1 — RBD | 2.398 | 59.905 | `ff6e86bc9c33c45887bc1bfca5916b8be7a3a49ce2f3e6104f5094acfa1bb137` |
| 1 — TideFS | 37.227 | 3.820 | `1fb75be5a42e78ad40b112827efbdab7b0d6c7df038a2c921215114650595852` |
| 2 — TideFS | 36.412 | 3.953 | `600e33b1762cd0f7e6ebd51af23b1809560dea54ac54812e88d56bb5a8e0fcc8` |
| 2 — RBD | 11.937 | 24.127 | `a7ac65f90a13b1b8366903de1275815df56ff6c1b00c97352927da8891d578d8` |
| 3 — RBD | 2.761 | 54.743 | `a84cabd09cbd5a89d3e0b9feb8c1211a10a56559f05844fe6ba1033a96a7bc9e` |
| 3 — TideFS | 34.060 | 4.199 | `cf3b15f68131be9411c6b369aca4b07c79fe20c47cc9d6efa88a8466588782b0` |

RBD completed 64 kernel requests per batch and reported network traffic
with no switch drops. TideFS completed 256 requests with voter traffic
but no RXE payload, and all three TideFS runs refused a later warm
32 KiB request in minority. Run spread (max minus min divided by median)
was 8.7% in p95 and 9.6% in throughput on TideFS, and 345.5% and 65.4%
on RBD. All exceed the 5% allowance. No run was discarded. Even the
slowest RBD run beat the fastest TideFS run on both metrics. This does
not isolate the cost of the voter check, Pool read, or TLS setup, and it
does not qualify sibling latency or a larger cache policy.

### Attribute warm range witness cost

Connection setup and the fresh voter check accounted for much more of the
sampled warm read time than the checked Pool read or cache preparation.
Use the experimental CLI and runner from `tidefs/tidefs@11b4d0cf2`
(`experiment/clustered-range-phase`). Repeat the 128 KiB TideFS runs
above with `--read-window-phases` for the diagnostic arm and without it
for the control. Use the same binary for both. Its SHA-256 was
`78adf551e84081981b78abb83eeb52212176329d6f180c766d81e2683fece604`.

Each profiled run took 768 successful range samples at the reader and
768 at the serving voter. Each process emits one bounded summary. Durations
use local monotonic clocks; the diagnostic adds no wire field. Every sampled
reader lookup succeeded on its first route, and the voter reported no quorum
rechecks. All six runs checked exact warm bytes with voter traffic and no
peer payload. The later warm 32 KiB read still returned `EIO` in minority.

| Phase sample | Median per range across the three runs (ms, range) | Share of summed reader witness lookup time (range) |
| --- | ---: | ---: |
| Reader: complete witness lookup | 6.56–7.88 | 100% |
| Reader: connect, authenticate TLS, and check peer identity | 2.81–3.25 | 42.3–43.4% |
| Reader: exchange after connection setup | 3.68–4.46 | 55.9–57.0% |
| Voter: fresh check, including read-check lock | 1.80–2.15 | 27.7–28.4% |
| Voter: checked Pool read while holding the applied lock | 0.105–0.134 | 1.7–2.1% |
| Reader: prepare cached fragments and holes after lookup | 0.059–0.070 | 1.0–1.2% |

Voter phases overlap the reader exchange; do not add their percentages
to the exchange percentage. Cache preparation follows the lookup and uses
its time only as a denominator. The exchange also includes transport and
scheduling that the voter timings don't isolate. These are QD1 runs, not
measurements of sibling wait under load.

| Arm (execution order) | Application p95 (ms) | MiB/s | Log SHA-256 |
| --- | ---: | ---: | --- |
| 1 — control | 32.041 | 4.449 | `9f92b0640417f0ee8a5c78747d32f0451aef0e027ff04a3f1ac14d05fb4500fe` |
| 1 — phases | 31.428 | 4.420 | `710be92f4b1fbfdef370a7c94d815f526138424065f36d139d72634f623ebc3b` |
| 2 — phases | 40.249 | 3.563 | `efb20c8de792c9967125c94a731a19b00f85fd530a58aba15ce5393785dce054` |
| 2 — control | 33.742 | 4.172 | `bad76ad2773e39d850a45315d09adde71d33f9ecd08155825e4aee06be3cb732` |
| 3 — control | 35.401 | 3.975 | `6d863a518bb808d0d548a43b6a4e49cf040d11f24b6c2a06d2d975476ba87d23` |
| 3 — phases | 68.061 | 3.282 | `035525268d2335612dd47349837db608f53d3133fe7a536ef41d3c649c9b8c29` |

The profiled median run was 19% higher in p95 and 15% lower in throughput
than the control. Both arms exceeded the 5% noise allowance, so this does
not isolate instrumentation cost. The phase proportions were consistent
enough to select a transport experiment. Reusing an authenticated stream
would not by itself remove the fresh check: each Linux request still needs
an independent quorum result, an exact witness, and the local publish gate.

### Reuse a range witness connection

The experimental reader opened eight TLS connections per batch of 256
warm device requests instead of 256. It still refused a new request on an
open connection after the test cut voter traffic. Use the runtime and
runner at `tidefs/tidefs@1ed31d31a` (`experiment/clustered-range-stream`).
The CLI SHA-256 was
`5fcfaca2b1d783c47aad3a055e1b870616b0104fd8f5b3a9a749b55880c56b43`.
Repeat the 128 KiB TideFS benchmark above. For the stream arm, replace
`--read-window-queue range` with `--read-window-queue stream --range-stream-cut`.

The stream uses a separate ALPN for original reader and voter certificates.
It carries up to 32 ordered calls with a 175 ms server header idle deadline
and the existing three-second ingress lifetime. At most four streams
per voter hold an ingress slot after negotiation. An idle stream holds no
witness worker or quorum-check credit. Each new call still checks fresh
quorum, the serving slot, the exact grant and Pool root, and the local
publish gate. The source and single-block RPC are unchanged. Reissued or
promoted service identities and concurrent ingress load are not qualified.

All timed runs checked exact warm bytes and saw voter traffic without peer
payload. The table gives the median of the three 64-read batches per run.

| Arm (execution order) | Application p95 (ms) | MiB/s | Log SHA-256 |
| --- | ---: | ---: | --- |
| 1 — control | 60.644 | 2.654 | `73a7bb261dac249880ed5258e3f9090af4539c8b935320073f588bb4f94604aa` |
| 1 — stream | 29.325 | 5.472 | `4fa276b951134423455d438580410182abc9478471334c3a41f82286eb7c022e` |
| 2 — stream | 24.150 | 6.868 | `386796ce99eedc0e5261f2f5d9c6125eeaf111b678c534e282ce7ec853285876` |
| 2 — control, rerun | 37.509 | 3.858 | `842c2fec7616765a62398f534e97d00c25654c46fc40b48f3b6df8dad0b07769` |
| 3 — control | 34.169 | 4.238 | `cbb4acb483a5fb484fa8ba890ca50e50b6488a1ee3d5c8c9d083742fc0274dce` |
| 3 — stream | 22.682 | 7.051 | `d1fa379641817282ddcb578283eaf507eb70b1be7df4ba0da34fd57e9b3fd719` |

The first run-2 control failed to prime its data blocks and produced no
timing (`c4d582c334a57d91536e88fe44678f7be312a3ec77cfe3f80b56c85ecb8975b8`).
After timing, each stream run sent a new request over the existing TLS
flow while the switch withheld consensus traffic. All three returned
`EIO` with the application buffer untouched and no RXE payload. Restoring
traffic produced an exact read on the original device after five, five,
and one separate reads refused with `EIO`. The first exploratory run
also refused its immediate post-restore read. After cutting to a sole
voter, all three returned `EIO` with the buffer untouched and no payload;
only one recorded bidirectional traffic to the surviving voter in that
window. This does not establish immediate post-restore success.

The stream median run reduced p95 from 37.51 to 24.15 ms and raised
throughput from 3.86 to 6.87 MiB/s. Run spread exceeded 5% on both arms.
This comparison does not establish RBD parity or sibling latency. Keep
the runtime experimental.

### Measure a warm sibling during range reuse

Connection reuse did not qualify for sibling latency isolation. Use the
runtime from `tidefs/tidefs@1ed31d31a` (binary SHA-256 above) and runner from
`tidefs/tidefs@5a334b8d4` (`experiment/clustered-stream-sibling`). Use fresh
output directories for both arms:

```text
--rxe-root <rxe-root> --blocks 2 --member-mib 2048 --stream-sibling <control|stream>
```

The fixture gives two independently enrolled readers of the same volume
separate ublk devices in one two-vCPU Linux guest. Each reader primes its
pages from a different RXE source. Both use a 32 KiB queue cap. Only the
load generator switches from a fresh connection per request to reuse;
the measured reader always uses the one-call path. Each run alternates
three solo and three overlap batches of 64 exact 128 KiB direct reads.
During each overlap batch the load generator continuously reads 32 KiB at
queue depth one. Pair 2 starts with overlap (`--stream-sibling-reverse`).
The test verifies device identity, exact bytes and voter traffic, with no
warm RXE payload. It tests workload interference on a shared host and
voter roster, not cross-dataset cache isolation.

| Arm (execution order) | Solo p95 (ms) | overlap p95 (ms) | overlap MiB/s | Log SHA-256 |
| --- | ---: | ---: | ---: | --- |
| 1 — control | 35.621 | 41.998 | 3.538 | `f10ab2fc1474e14711d2a5d3df9ceecfe0bc1dbca10032815e0e3bd9cb147eb0` |
| 1 — stream | 66.299 | 741.303 | 0.390 | `093c9a8163f887ea1514bbea076c918bdc3d7569c8b6b4853f315931da05c920` |
| 2 — stream | 44.109 | 59.149 | 2.526 | `4053128e711272dda7b807837a01971db9445d4efd79bb039d7cfc0256df104a` |
| 2 — control | 40.606 | 50.780 | 2.967 | `c4846382f18c069ee614199dd0e87cabd302332e25a9306136663263a9fa7147` |
| 3 — control | 49.557 | 66.227 | 2.490 | `962af774884a29247f35b1dca0496b667b1cbadfdeea7c94c1429655582f8a16` |
| 3 — stream | 33.055 | 45.710 | 3.214 | `cf7f2250ff8599f4433c3c9b04d4e8f9290f9d9554ca0c2bf81a096cdcc54a08` |

Each entry is the median of three batches. The median run put sibling p95
under overlap at 50.78 ms with one-shot calls and 59.15 ms with reuse.
Throughput was 2.97 and 2.53 MiB/s, respectively. Both arms exceeded the
5% noise allowance. The stream arm opened 14 new connections per overlap
batch in pairs 2 and 3, compared with 16–66 in pair 1. The affected stream
run also had slower solo reads, with no competing stream traffic. These
runs neither isolate the shared-listener cost nor hold the offered load
rate fixed. Match the offered issue rate before measuring that cost.

After timing, both readers ran verified 32 KiB reads while a writer queued.
When recall caused `EIO`, both application buffers stayed untouched and
there was no peer payload. A retained Linux opener held the first reader's
return while the fixture checked the successor hadn't served. Releasing it
let both readers drain and return, and both sources logged committed
returns. In every run, the successor verified the original bytes, wrote
and flushed a new block, read it back, and returned its own grant. The
observed queue-to-verified time, including the fixture and writer work,
was 1.06–2.90 seconds; this is not a recall latency bound. No runtime was
promoted.

### Pace the competing range reader

Matching the offered rate did not qualify connection reuse for sibling
latency isolation. Use the same CLI from `tidefs/tidefs@1ed31d31a` (binary
SHA-256 above) and runner `tidefs/tidefs@aeba7965c`
(`experiment/clustered-stream-paced`). Add `--stream-sibling-period-ms 25`
to both arms of the preceding test. Pair 2 starts with overlap.

The fixture schedules one 32 KiB direct read every 25 ms on the guest's
monotonic clock. The load reader has one request in flight at most. It
skips a slot if dispatch would be five or more milliseconds late and
never queues missed work. The probe still times 64 exact 128 KiB direct
reads per batch. Within that exact interval, `SIBLING-PACE` counts offered
slots, calls issued, and calls completed. It separately records a request
carried in from before the interval. Require at least 95% completion
coverage per window before comparing latency at equivalent delivered
load. Preserve misses in the record rather than replacing them with
better runs. The post-timing recall workload remains unpaced.

| Arm (execution order) | Solo p95 (ms) | Overlap p95 (ms) | Overlap MiB/s | Offered / issued / completed | Log SHA-256 |
| --- | ---: | ---: | ---: | --- | --- |
| 1 — control | 46.998 | 60.620 | 2.655 | 375 / 372 / 370 | `60cb3a5daa25b22e755d0d934541f729f2046a159063e55cebc533963ecd1549` |
| 1 — stream | 282.348 | 71.491 | 2.484 | 1217 / 423 / 422 | `5a3e05a0d719e675bc03c27aa88502175fbba27f32ec7e599bc1cc2e7fff3fbf` |
| 2 — stream | 52.726 | 54.186 | 2.726 | 348 / 348 / 348 | `f2e7e370c42a5b889c712675a5d9045ceee94ed698d1a5b0de7ffdfca246aac9` |
| 2 — control | 38.644 | 43.264 | 3.553 | 268 / 267 / 266 | `a66b09e93433a296adba6bae637b579186cbb4a2daaeabd1a1bcc757264915d6` |
| 3 — control | 39.809 | 38.931 | 3.815 | 250 / 250 / 249 | `093eeb6ea0fec67b9168d3c23d634605dc08d246c5e6b68a533a35c72c1eef7a` |
| 3 — stream | 40.095 | 48.527 | 3.220 | 316 / 315 / 315 | `3036d2bcfaa21878891b73f8b9e91a64c8442726d76513cbeb1709dbe0ffb7f5` |

Timings are medians of the three batches per run. Counts sum the three
overlap windows. Seventeen of 18 overlap windows met the coverage check
and delivered 38.94–39.87 competing reads per second. The first stream
run's second batch completed only 184 of 977 slots (185 issued), with
1,079.38 ms sibling p95. That stream run also had slow solo reads when the
load generator was stopped. The overall median overlap p95 was 43.26 ms
for control and 54.19 ms with reuse; throughput was 3.55 and 2.73 MiB/s.
Both arms exceeded the 5% noise allowance. The data do not establish
whether the stalls came from the guest, voter, or RPC transport. The
writer handoff and all four read grant returns passed in every run; warm
reads and recall sent no peer payload. No runtime was promoted.

### Observe the warm sibling stall

A slow solo window showed that concurrent stream traffic is not required
for the stall. Use the same CLI from `tidefs/tidefs@1ed31d31a` and runner
`tidefs/tidefs@700b220c6` (`experiment/clustered-stream-stalls`). Add
`--stream-sibling-diagnostics` to both arms of the paced test above.

A sleeping thread samples wake lateness on the guest's monotonic clock
every 10 ms. The private switch independently times one-shot read flows
from TCP SYN to TLS ClientHello, then from ClientHello to the first
observed FIN or RST. It samples the whole commanded batch, including any
load warmup. During control overlap, both readers use the same one-shot
protocol, so the switch counts both. Switch timings include both ends
and switch scheduling. They do not measure a voter handler in isolation,
prove successful authorization, or align packets to individual reads.

| Arm (execution order) | Solo read p95 (ms) | Overlap read p95 (ms) | Overlap MiB/s | Maximum wake lateness (ms) | Log SHA-256 |
| --- | ---: | ---: | ---: | ---: | --- |
| 1 — control | 50.244 | 48.926 | 3.126 | 8.089 | `9613ee47e018f23021b12e6249fef2618edfc44ab1b528cb164c1787c4d83d67` |
| 1 — stream | 45.108 | 47.393 | 2.965 | 24.150 | `31f78213c98b6cba77be7108e3d6ed3bf8ce20991be5ca2f9ca7b208a3fdf74f` |
| 2 — stream | 44.386 | 469.746 | 0.843 | 364.261 | `a762cbd3d0c6cfecca69230e719a108b5acba790e1b2332f2e7bc4bb90bc9e71` |
| 2 — control | 39.981 | 44.663 | 3.526 | 2.442 | `9ac6bd8a90623e905862d460abfbfcd96e86e7ff234f3317c49fef80e970351b` |
| 3 — control | 38.581 | 44.638 | 3.300 | 3.113 | `fa58e385cabd909da227b6ec4b3d98a0d0bd3fcdd5aa65c6d45b6d5f0364ef74` |
| 3 — stream | 45.128 | 45.706 | 3.454 | 3.903 | `316f8e361d2459f2c9164f9bc4e2d481fb2555c1324f83bc2f6636ef8cc0c3c0` |

Read timings are medians of three batches per kind in each run. Pair 2's
stream run missed the paced load coverage check in all three overlap
windows. Its slowest overlap window completed 180 of 543 scheduled load
reads, with 709 ms sibling p95 and 236 ms maximum guest wake lateness.
The final solo window had a 575 ms sibling p95, 364 ms maximum wake
lateness, and 273 of 1,494 wake slots without a sample. Its 256 one-shot
flows had SYN-to-ClientHello and ClientHello-to-close p95 of 36.75 and
47.26 ms, respectively. In the two earlier solo windows in the same run,
read p95 was 43–44 ms, wake lateness stayed below 5 ms, and the two flow
phases had p95 at most 2.24 and 4.14 ms.

All six runs completed exact reads and passed recall and writer handoff.
The simultaneous delays show that timing the cache route alone cannot
attribute the tail. These observations do not distinguish vCPU runnable
wait from an in-guest stall or show that the voter caused the delay. The
instrumented runs are not a performance qualification. No production
runtime or admission changed.

### Repeat the experimental cluster RAM timing

Use the runtime from `tidefs/tidefs@3c2ee569d` and runner from
`tidefs/tidefs@ece2362c6` (`experiment/peer-ram-current-carrier`). With
separate output directories, run `run.py` twice with these options:

```text
--rxe-root <rxe-root> --blocks 3 --member-mib 192 --warm-minority-read
--reader-host-ram free --reader-cache-frames 2 --read-timing --peer-cache-slots <1|0>
```

The host slot is free in both runs. The cluster setting allows one 128 KiB
charge or disables retention. The consumer verifies one conditioning read
and one measured 4 KiB direct read per sample. For repeated reads it
conditions on the same block; for alternating reads it conditions on the
other block. The `CUT-TIMING` lines report p50, p95, reader CPU steal, reads/s
excluding conditioning, and reads/s including conditioning. The runner
requires voter responses in each batch and rejects the final read in minority
without sending peer payload.

| Cluster slots | Pattern | Batch p95 in run order (ms) | Including conditioning (measured reads/s) | RXE datagrams per batch, forward/reverse |
| ---: | --- | --- | --- | --- |
| 1 | Repeated | 9.067, 8.315, 7.935 | 70.052, 73.815, 78.916 | 0/0 |
| 1 | Alternating | 185.570, 183.959, 182.310 | 3.426, 3.524, 3.526 | 2,048/128 |
| 0 | Repeated | 182.461, 183.874, 191.990 | 3.489, 3.460, 3.376 | 2,048/128 |
| 0 | Alternating | 186.991, 182.366, 185.504 | 3.398, 3.371, 3.447 | 2,048/128 |

These are paired batches within two attachments, not independent cluster
trials. Reader CPU steal ranged from 0.7% to 2.4%. This nested Linux
`7.0.0-44-generic` run used software RXE and did not compare against Ceph.

| Artifact | SHA-256 |
| --- | --- |
| CLI, `tidefs/tidefs@3c2ee569d` | `9fa7175ab9df192291d604f3a301e4e8bf8c3f64fb42a1f338d156492167c5a2` |
| One-slot timing log | `3bb927eea54bc6533a2f176c07802ffe168bade4b803d0885e74a7d52f60caa1` |
| Zero-slot timing log | `c7110329bb64b81c73e3d7781186b3d4b79727dbd73914933ae0149c5e26aebd` |
| Delegation Rocq audit | `d2bb181ebbbaefc05353899d8bd6fbfd2565015f4332d257b227cbb12853ddba` |

Use `--reader-host-ram bind-slot` with the same options to bind a different
file over the only slot in the reader guest. The reader must bypass
retention, read exact bytes through direct ublk and RXE, and refuse in
minority.

Use `--reader-host-ram fuse-bound-policy` with the same options to keep a
local FUSE owner and replace the entire policy with a bind mount. The
clustered reader must bypass retention, read exact bytes through direct ublk
and RXE, and return `EIO` through ublk in minority without peer payload. The
original FUSE owner must keep its slot and release it on export; the reader
must not acquire the replacement slot. The test stops the reader in minority
without treating process exit as a committed grant return.

Use `--reader-host-ram fuse-bound-runtime` to cover `/run/tidefs` instead of
the policy directory. The live FUSE mount must still return exact bytes
while its status socket is hidden. The original slot and the clustered
reader must behave as in the policy-directory test.

Run with `--same-dataset-peer-ram --blocks 3 --rxe-root "$rxe"` instead
to check the per-dataset host limit. Two read-only ublk devices for the
same Pool and dataset use the same host policy and separate source
grants. The first retains one block; the second keeps fetching over RXE,
even after the first returns. A separately enrolled successor takes
the released allowance after a voter change. The runner checks exact
direct reads, voter responses, RXE traffic, and committed grant returns.

Add `--peer-ram-timing` to measure one first read and two batches of
16 repeat reads per attachment. Both devices read the same 4 KiB block
using `O_DIRECT` at queue depth one. The second pair reverses the order.
The runner reports each sample, the sum of read times, and the time from
the owner's stop command to its confirmed grant return. Return time also
includes control and teardown; it is not a cache eviction measurement.

Two Linux `7.0.0-44-generic` runs with the optimized Cargo build
`tidefs/tidefs@3c1d6297c` returned exact data in all timed reads. The
reserved reader used no RXE payload on repeats; every bypass batch used
RXE. Both still received voter responses. The 33 read times summed to
1.86 and 3.88 seconds for the reserved reader and 33.18 and 31.98 seconds
for the bypassed reader. The reserved reader's return took 1.91 and
2.18 seconds. Both runs passed cache-slot reuse after a voter change and
later writer progress. Different source routes and variable timing make
this a diagnostic, not a cache-on/off comparison or Ceph qualification.

### Check the dataset lock across count-file replacement

Add `--peer-ram-replace-limit` to `--same-dataset-peer-ram`. After the first
reader fills its cache, the fixture atomically replaces `limit` with an
equivalent file and verifies that `slot-0` is unchanged. The contender
must continue fetching exact bytes without retaining them. A fresh reader
gets the allowance after the owner returns its grant. This is a node-local
check; it does not exercise live slot-roster changes.

### Change the host RAM slot count after drain

Run `--same-dataset-peer-ram --peer-ram-change-count --blocks 3` with
`--rxe-root`. The reader guest initializes its host policy with the CLI.
A warm reader must block a count change and retain its cache. After it drains and returns, change the count to zero and back to
one without replacing the slot inode. The bypassed contender remains
attached and uncached. A successor reserves the restored slot and reads
from RAM after its cold fetch. The final writer still needs committed
returns from the surviving readers and sources.

### Check the host peer RAM slot ceiling

Run the RXE fixture with `--blocks 2 --warm-minority-read
--reader-cache-frames 2 --reader-host-ram peer-last`. The fixture holds
the first 319 cells with an open-file-description range lock. The managed
reader must take the final cell and return exact bytes through Linux ublk.
Use `--reader-host-ram peer-full` to hold all 320 cells. The reader must
bypass retention and still return exact bytes. Both cases stop before the
minority cut so the fixture can check cell release and committed reader
and source returns.

On Linux `7.0.0-44-generic`, the warm 4 KiB read sent no RoCEv2 payload
datagrams with the last cell reserved. With all cells held, it sent
32 forward and two reverse datagrams. Both reads contacted voters. The
fixture substitutes kernel locks for other peer reservations; it does
not run 320 readers or measure cluster-wide cache usage.

### Reuse local peer RAM after reader process loss

Add `--peer-ram-process-loss` to `--same-dataset-peer-ram` instead of
`--peer-ram-timing`. The fixture captures the warm reader's quorum grant,
kills its process with `SIGKILL`, and checks that no return checkpoint
exists. After a voter restart, a separately enrolled reader must get the
same node allowance. The already bypassed reader must continue fetching
exact bytes without keeping a cache.

On Linux `7.0.0-44-generic` with software RXE and the optimized build from
`tidefs/tidefs@ec6a51a26`, the successor used 32/2 RoCEv2 packets cold and
0/0 warm. After both surviving readers and all sources returned, quorum
reported only the killed reader's exact grant, and a writer could not
attach. The clean-return control let the writer attach, sync, and read
back all three blocks. This tests process loss and node-local cache
accounting, not a cluster-wide budget or a fence for the lost grant.

| Artifact | SHA-256 |
| --- | --- |
| CLI with guest library runpath | `7d42761c290e8ec960ccaa12215420f8a4098f56104140f1de00bde0840ce373` |
| Process-loss log | `d95570bdaad202f5bfe221d753a102ef6408d1427d63537f3d7bf7f2d3bff284` |
| Clean-return control log | `4b3fa99814989f0060c5fe2bc7cd901acf644cbd823b99eaed47d72694132e90` |

### Replay peer RAM grants after all voters restart

Add `--peer-ram-all-voters` to the same-dataset case. Run once with
`--peer-ram-process-loss` and once without it, using a fresh output
directory each time. The fixture returns the other reader and both
sources, checks the exact grant set, and cuts all three voter kernels.
It reopens two original journals and checks the grant set again before
starting the third voter as the new source. No source grant can mask
the killed reader's grant in those two observations.

On Linux `7.0.0-44-generic` with software RXE, the abrupt arm replayed the
original reader's exact grant, and the clean arm replayed an empty set.
In both passing runs, the successor reserved local RAM and verified all
three blocks. It used 32 forward and two reverse RXE datagrams cold,
and none warm. Once the successor and its source returned, the abrupt
arm's old grant still blocked a writer. The clean arm's writer attached,
synced, read back all three blocks, and returned its grant.

The first clean run also replayed an empty grant set, but the successor
received `EIO` on its first direct read. The diagnostic rerun passed
without changing the runtime or the test's acceptance criteria. The
cause of that failure remains unconfirmed. This checks node-local RAM
reuse and grant replay, not a cluster-wide RAM limit or a safe fence for
a lost holder.

| Artifact | SHA-256 |
| --- | --- |
| CLI with guest library runpath | `7d42761c290e8ec960ccaa12215420f8a4098f56104140f1de00bde0840ce373` |
| Abrupt loss | `032792dd82cf035738cd1c5152409d8da387bbde1c1dcf067c8e5e66505e55e2` |
| Clean return | `03c78ad3b3e6785baaedf59e049e8bdaa7cd0e3bf2fb390a0a0e298760285731` |
| First clean return, failed cold read | `f398561a9b114b9fd2c7c008d9c885c5d043c90715e5b7acc11dedebf74fd75a` |

Add `--cache-return-check` to `--handoff` to require cache teardown before
the managed reader returns its grant. With `--failed-drain`, the same check
requires no grant return and requires the queued writer to withdraw while
a Linux opener prevents clean teardown.

### Release node RAM while the recalled disk is still open

Run with `--rxe-root "$rxe" --blocks 3 --failed-drain --cache-return-check
--reader-host-ram free --reader-cache-frames 2 --recall-cache released`.
The probe takes the host's exclusive cache slot after authenticated recall
while the reader process and a Linux block descriptor are still live. The
reader must not return its grant, and the queued writer must withdraw.
Use `--recall-cache held` on `tidefs/tidefs@5d6883078` to reproduce the old
behavior. Both arms passed their respective checks on Linux
`7.0.0-44-generic` with software RXE. Separate runs verified a warm hit
without peer payload, refusal in minority, and exact successor I/O after
clean grant return. Free RAM is not evidence that the disk or a receive has
drained.

### Refuse an incompatible reader host

With `--rxe-root` and `--blocks 2`, add `--reader-host-refusal`. The
disposable reader guest bind-mounts a regular file over `/dev/ublk-control`
and checks that `block attach-reader` refuses before contacting a voter,
binding its socket, creating a block device, or reserving host RAM. The
guest restores the control path and checks that its RAM slot is free. A
distinct writer reads the two existing blocks, writes and flushes a third,
and reads back all three exactly.

On Linux `7.0.0-44-generic`, the compatible-host regressions still acquired
and returned an unused reader grant when the source was absent. The live
reader reserved RAM, served a warm hit without RoCEv2 payload traffic,
and refused that read after quorum loss. This test does not qualify
recovery from a host failure after device startup.

| Artifact | SHA-256 |
| --- | --- |
| Guest CLI | `6baab4e3dbc8b5c01e7699171f03b574dc892c18f0cad30240bcc35f595620c5` |
| Incompatible host | `8036cd71c18f9cc19a33a412d2b92b4f6378244de2389169b2b8538be225383f` |
| Compatible host with absent source | `64497d556676f9da0a2ab0b09358751ed9fef4325d7aea041c92318dfb5d9c99` |
| Live reader and minority refusal | `1997136d91e830e75d925e6ac9c1a94f4c92b97dc3ac869451aaecbd9131ed43` |

### Return an unused reader grant

With `--rxe-root` and `--blocks 2`, use `--late-reader-host-refusal` to
mask the real ublk control path after the reader acquires its grant but
before it can finish checking its source. The reader reserves host RAM,
refuses the device before allocation, then frees the reservation and
commits its grant return. The runner compares quorum-confirmed grant
lists before and after the refusal: only the unused reader disappears.
It checks that no device or socket remains and no peer payload moved.
After the source returns separately, a distinct writer verifies both
existing blocks and syncs and reads back a third. The same test on the
previous build leaves the exact reader grant committed.

With `--rxe-root` and `--blocks 2`, use `--idle-reader-return` to leave
the source grant absent after restarting the voter quorum. The reader
must receive a quorum refusal without attempting host RAM admission,
exposing a device, or sending RXE payload. It must still drain before
committing its grant return. The same guest checks that the host slot is
free. A distinct writer then
verifies both existing blocks, writes and flushes one more, and verifies
all three. This tests a missing source grant, not a TLS failure or a
cluster-wide cache quota.

Use `--reader-start-stop` in place of `--idle-reader-return` to stop the
reader while its first source-pair check is pending. The switch restores
the check only after the reader records `SIGTERM`. The reader must return
its unused grant without requesting host RAM, starting ublk, or serving
its socket. After the source returns its own grant, the same writer check
verifies that both grants are gone.

With `--rxe-root`, add `--rxe-cut` to drop only peer RoCEv2 datagrams once
the sink is live, just before an uncached read. The fixture still allows
Raft and TLS control traffic. It requires a bounded refusal with no payload,
a committed sink return after the device and socket are gone, and an explicit
busy decision for a distinct enrolled writer while the source retains its
unsettled SEND. It does not interpret a provider error as completion or
qualify recovery from the retained grant.

Add `--rxe-source-kill` to kill the source kernel after its first blocked
RoCEv2 packet, while the two other voters retain quorum. The reader must get
`EIO` on the original `O_DIRECT` descriptor with an unchanged destination,
then retire its disk and return its own grant. A distinct writer must get an
explicit busy decision. With `--withdraw`, another writer must queue and
withdraw without attaching. This tests the fence, not how to recover a dead
source's retained grant or qualify a physical RNIC.

With `--rxe-root` and `--blocks 2`, add `--source-connect-cut` to refuse only
connections to the frame endpoint, leaving the voter services reachable. On
one `O_DIRECT` descriptor, the runner checks two cold reads return `EIO`
without changing the destination, then reads the warm block. After restoring
the route it verifies the cold block and a hole over RXE on the same
descriptor. This is a pre-receive refusal, not recovery of a posted receive.

Use `--rxe-root`, `--blocks 2`, `--switch-trace`, and
`--hold-source-recall independent` to hold one idle source recall poll while
an attached reader issues one cold `O_DIRECT` read. The private switch holds
only the source's recall TLS ClientHello, including retransmissions. It
leaves pair lookup, voter traffic, and RXE reachable. The reader must
complete with exact bytes over RXE before the switch releases the poll.
Both grants must return at committed indexes. Use `--hold-source-recall
serial` with a pre-fix binary: its single demand must wait for release and
then complete without reattaching. This checks ordering under a fault, not
steady-state throughput or a new quorum after voter replacement.

With `--rxe-root` and `--blocks 2`, use `--source-return` to stop the
source cleanly while the sink is still attached and the other two voters
retain quorum. On the original `O_DIRECT` descriptor, two cold reads must
return `EIO` without changing the destination, while a warm data block and
a warm hole must still read exactly. A new writer then queues, waits for
the sink to drain and return its grant, and verifies the old data before
writing and verifying a new block. This checks an orderly source return,
not recovery of a lost source or an unsettled SEND.

Add `--zero-blocks local` on a build that can produce zeros from a fresh
block witness, or `--zero-blocks peer` on the control build. The runner
checks eight distinct cold zero blocks and counts peer traffic and
connections. After the source returns its grant, a fresh zero block
must succeed on the candidate and return `EIO` on the control. Both
builds must refuse cold nonzero data. The separate `--minority-read`
scenario checks that the reader refuses zero data without quorum.

### Signed held-recall and rejoin on 887aa49cd

On the [signed `887aa49cd` install](../offline-transfer/README.md#local-recovery-and-administration-on-signed-887aa49cd),
the packaged Linux `7.3.8` kernel used built-in ublk and RXE. This revision
includes the independent source recall worker (`e170fd1ab`) and its
actual-carrier test (`a80309819`). Neither the held-recall test nor the two
rejoin trials completed:

| Test | Result |
| --- | --- |
| One held source recall, no Raft cut | The switch recorded the held recall. The first cold `O_DIRECT` read at block 2050 returned `EIO` before the poll was released. The source reported TLS EOF before SEND. No exact read or grant return followed in this test. |
| Source Raft split through the warm read, trial 1 | The initial guard read at block 2049 returned `EIO` before the minority cut. The source reported TLS EOF before SEND. This trial did not reach rejoin. |
| Same rejoin sequence, trial 2 | The device refused minority reads and returned the exact warm guard after majority recovery on the same descriptor. After the source rejoined, the first cold read at block 2050 returned `EIO`. The test did not reach grant handoff. |

TLS EOF does not identify which endpoint first failed or whether the
held-recall and rejoin failures share a cause. The checked `FrameDemand`
and `ReleaseReceipt` models specify demand independence and guarded
return; they do not prove execution through TLS, RXE, or ublk. Keep both
first-read gates open. A retry or a warm-cache hit is not a pass.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `0b5937ab9a583a1dfe7647787682ebd1d4ca0c18b502075da64ae00b8e10` |
| Packaged kernel | `9ed1256dc154bdec51d9f72f67e0a58ac463c1002cfe88697d7b4503f7cfafed` |
| Held-recall run | `90bd5ab1dbd4df309fe71aa024286afb57e685c4a559e7f598c5f4e7bb450270` |
| Held-recall switch trace | `8f0d19a619938114c8525ca90abccd1a7a6f9f4d51895ff6e0f9d5fc4f0c6e4a` |
| Held-recall reader console | `d91e7c7398186c02a8efc570f0cfdcd2ac342e04b6901c7df8bbd79ab3889cb2` |
| Held-recall source console | `daa17bb637f7e8676f14c78e37d1c3796ec06d241a41ec8666b2cd391f715731` |
| First rejoin trial | `37e0939302198d624d6c98e75f0a3f381f9c0dc64cef38d9697a75247b43c16d` |
| Second rejoin trial | `8fad1d89c79bbbc073e312911e85db763297be7a0a9f24167a532b30185ee0ac` |

### Held recall and split rejoin on 91ba456da

The [signed `tidefs/tidefs@91ba456da` receiver](../offline-transfer/README.md#signed-receiver-after-restoring-the-frame-peer-sources)
ran the same installed CLI and packaged Linux 7.3.8 kernel with built-in
ublk and software RXE on December 13, 2026 UTC.

| Arm | Observed result |
| --- | --- |
| Held source recall, no Raft cut | The first cold `O_DIRECT` read returned exact bytes before the held recall was released. The switch counted 32 source-to-reader and 2 reader-to-source RXE packets. Both grants returned. |
| Restore source Raft after the warm read, trial 1 | The same descriptor refused the minority read and recovered the exact warm data and hole. The first cold read after rejoin failed; the source reported TLS EOF while establishing the read pair. No exact-read or handback marker followed. |
| Same rejoin sequence, trial 2 | The same descriptor refused the minority read, recovered the exact warm and then cold data over RXE, and returned its grant. The next writer synced and read back its update. |

Both rejoin trials observed the source Raft cut through the warm read.
Neither dropped a source Raft packet during the cold window after lifting
the cut. In the failing window the switch saw one reader-to-source TCP
connection on port 19203. The source sent 714 bytes in two payload
segments, acknowledged 592 reader bytes, then sent FIN without another
payload. In the passing window two such connections both carried further
server payload after the corresponding reader bytes. The switch logs TCP
lengths and flags, not TLS contents or the chosen voter's authorization.
The result distinguishes this run from a source reset before any server
payload; it does not identify which read-pair check failed. The rejoin
gate remains open. Do not retry the first cold read to hide the failure.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `379c5cd932e0fcfeb0d2325e95232cd3965eac03f5d2746185f48b785a2b111c` |
| Held-recall run | `c4cfec20ed81ba19a8fe109a83006143e84c89372abb6796ba50f65200a073d0` |
| Rejoin trial 1 log | `bfd3c7c9922609187b98f3a80273fcac9d9c38fa62310103c4454b19c89b8744` |
| Rejoin trial 1 switch trace | `604ec148279f37856cf43ca8e15f68141b63fed9b9cfae3e38873e0bcbc5f62b` |
| Rejoin trial 2 log | `64278a2ada3980520f4d0facfe33205638fe366aff83dd30dd203dfd93a34a83` |
| Rejoin trial 2 switch trace | `91f61f2618937af08c4b0a5a03f26bbcfb4be53b51a72b4c98fe2d141869818a` |

### Held recall and split rejoin on 48691e80d

The independently signed receiver for `tidefs/tidefs@48691e80d` passed
installation against a clean receiver, including all 28 closure paths and
the local recovery gates. These operator cases used the installed CLI and
packaged Linux 7.3.8 with built-in ublk and RXE on December 13, 2026 UTC.

| Arm | Observed result |
| --- | --- |
| Held source recall, no Raft cut | The first cold direct read verified exact bytes before recall release (0.170 s from hold to release). The switch counted 32 source-to-reader and 2 reader-to-source RXE packets. Both grants returned. |
| Restore source Raft after warm recovery, trial 1 | The initial warm guard read failed **before** the minority cut. The source reported TLS EOF before sending the frame. The trial did not reach rejoin. |
| Same sequence, trial 2 | The original descriptor refused the minority read, then recovered the exact warm data. The first cold read failed after the source Raft cut was lifted. The switch dropped no source Raft packet during that cold window. The source reported TLS EOF while establishing the read pair. No exact cold read or handback followed. |

Do not treat the first trial as rejoin evidence or retry the first cold
read to make the second trial pass. Neither failure identifies why the
connection closed. Session nine owns the source authority and route check.

| Artifact | SHA-256 |
| --- | --- |
| Signed install and local recovery log | `faef7d32e43d31770ff2b327e6ca1cd50e1ef92274848b989b8dfca2be5650b8` |
| Held-recall run | `ee054ed05fff555a8e1fbe4ac9adc7be2a5174997c6619660d719aa330350fd0` |
| Trial 1 log | `783f7ff480b9cf266d68570649749846dd417bab117c32a537b806c6d5230b9a` |
| Trial 1 switch trace | `fb28cf87879887045633136287866be5b178516905f5ead1d12054ad2b44df96` |
| Trial 2 log | `9dd0fc5ee8cea3d946f25e71c7fd508d21c597593996599a40e10d3f60c168b6` |
| Trial 2 switch trace | `3a1fd72a6756b283563af8116f75ae7921d5da66e3c9fcfbdc5d85267c447cd1` |

### Cold reads failed after rejoin and full restart on a00ba7722

On signed `tidefs/tidefs@a00ba7722`, the held-recall control passed:
the reader verified its first cold read before recall release (0.149 s
from hold to release), the switch counted RXE packets in both directions
(32/2), and both grants returned.

Both split-rejoin runs refused in minority, then got the exact warm data
on the original descriptor. Both failed the first cold read at block
2050 with `EIO`. The source's Raft route was open and the relay dropped
no source Raft packet during either cold-read window. Both readers
reported a reset. Neither run recovered exact cold bytes or returned the
grant through that descriptor.

The full-restart arm verified 1,024 blocks before the voters stopped.
After all three restarted and a fresh reader attached, a cold read
returned `EIO`. The source reported TLS EOF before it sent the frame.
This was a separate run without the deliberate split-rejoin cut. A
closed connection does not identify which authority or transport check
stopped it. Keep the two recovery cases open under the session-nine
source-route investigation and do not retry away the first failure.

| Evidence | SHA-256 |
| --- | --- |
| `block-held.log` | `b8e4247744366033672030a702c3c9f6673c455e193f3b1f8700b7c29f0d14d3` |
| `block-warm-1.log` | `3e6d3a46120e64b93bebca76ee46c3d448ed76000f8529ac62c9c84c99279fcc` |
| `block-warm-1.tsv` | `6dc51bd2241bec97e8ce38fabce47ad929c98bc382f1c1ff3cff82949f7fd73e` |
| `block-warm-2.log` | `7f60b327171b4e4b684d2e6e495df8345c5608bde3e25ed64ed781a391165d23` |
| `block-warm-2.tsv` | `9b2c441ca23d265d7e11b3de17dc1126901c53fc992b603e2a8e6e509185a9d7` |
| `block-full-restart.log` | `2ec52939fbd116adc36e4695b4e82751fe83ce629ba63a042ac2f88eff632c51` |

#### Signed full restart stopped at block 2125

On December 14, 2026, the signed `tidefs/tidefs@e4aee9d04b64670854ed91da71b07526f344a9a8`
package ran the three checks below on its Linux 7.3.8 kernel with software
RXE. Each check used fresh media. The uncut restart used the default
1,024-block workload. The other two used `--blocks 2 --member-mib 192`.

| Check | Result |
| --- | --- |
| Full restart, no link cut | The writer synced and read back 1,024 exact blocks. A lone voter refused attachment. After all three voters restarted, the successor returned `EIO` at block 2,125 (sector 17,000). The managed endpoint reported a broken pipe and the delegated reader a connection reset. |
| `--source-witness-leader-cut` | The cut stopped voter 1 during the source's witness lookup for block 2,049, before RXE SEND. The source reported an unconfirmed witness with TLS EOF, and the successor returned `EIO` on that read. |
| `--minority-read --warm-witness-route-cut` | The same descriptor refused warm and cold reads in minority, then recovered both exact blocks, drained, and handed back the grant. The next writer synced a third block and read all three exactly. |

The uncut restart did not verify the full readback or confirm either grant
return. The saved TCP switch trace shows 154 forwarded connections from the
reader to the frame source. The source sent TCP payload on the first 153.
On the last connection it acknowledged the 233-byte client payload after
the handshake, then sent a reset about 2.75 seconds later without sending
TCP payload. The trace locates the interruption before a source TLS
reply on that connection; it does not identify the failed check or count
RoCEv2 packets. The deliberate witness cut happened after TLS and is a
separate case. Neither failure proves the stored bytes changed.

| Artifact | SHA-256 |
| --- | --- |
| Signed manifest | `ead03ac345c3d65234b336de661ef49872a8f9cd63b3d9c89958c605e5bce363` |
| Installed CLI | `2100ee877a57cb9faddc415cad6da262f6e73a598f3ab0b7b5a096f02470f231` |
| Uncut restart | `23fc66bd93a62cda26611f1008d2796b08d6a42c3787fe175d2a9568e9d2ac96` |
| Uncut successor console | `9fc4812905c1d8bbf9029f4216773ceeae6eb4ffe22f3d0cb6e339810bc47611` |
| Uncut switch trace | `9aa863f7161d833d5c3d836234a4ce2a36f72b4c66a3e24b524d320efed23d95` |
| Source-witness cut | `2e0ff918d4d0a1715ab56d79ba5110ded065315b746ee1551001667bf93469f1` |
| Source-witness switch trace | `95122894bb678391725bca07bea68eedbde2a4729c349ae61cd5f6e7fcec79ed` |
| Same-descriptor minority and handoff | `31ae0fbb38fca527d3448d0dbfcfa97e9c46c89ea4b7002627d4190e52632ccf` |

#### Signed restart and handoff on the landed mirror fix

On December 14, 2026, the QA-signed
`tidefs/tidefs@fab4ade97db054b4dc4ee6a7220e72e8adb54069` package passed
three fresh-media runs on packaged Linux 7.3.8 with software RXE:

| Check | Result |
| --- | --- |
| Full restart, no link cut | The writer synced and read back 1,024 blocks. A lone voter refused attachment. After all three voter VMs restarted, a fresh reader read all 1,024 blocks exactly on its first pass. The reader and the frame source returned their grants at committed indices 1033 and 1035. The switch counted 32,784 source-to-reader and 2,064 reader-to-source RoCEv2 packets. |
| `--source-witness-leader-cut` | The cut stopped voter 1 during source witness lookup, before SEND. The first cold read verified both blocks and the reader and source returned their grants. |
| `--minority-read --warm-witness-route-cut` | The same open ublk device refused warm and cold reads in minority, recovered both exact blocks, drained and handed back the grant. The next writer synced a third block and reread all three. |

These runs used the same installed bytes as the
[local mirror recovery](../power-cut/README.md#repeat-on-the-exact-landed-package)
and [clustered FUSE checks](../clustered-filesystem/README.md#signed-repeat-on-the-landed-mirror-fix).
The uncut RXE pass does not explain the earlier pre-TLS reset or
qualify independent physical failure domains or sustained throughput.

| Evidence | SHA-256 |
| --- | --- |
| Signed manifest | `d5b71a9ef08c2b2461f54c1e9e385a0526a1e5916db4362c378e76d1dd8a2ed1` |
| Combined run | `2ebd7d564f9552ee1473d4256e9118492d8fb8a4a3d32da01406b639ac60e516` |
| Uncut restart | `5552b131dc1d8899609df1a15ee7a3730eb3fadda1284579e23dbf60bb7e47b6` |
| Source-witness cut | `4f088cf2d65205b5a5f10a09f99361ecabbd15e7aa7a08fac11ef76d0eb8e198` |
| Same-descriptor minority and handoff | `671540af6cac767d1508491e0303977271f1dd1517d11123a74bfedb846a4ffa` |

#### TCP and RXE controls on the same signed installation

On the same signed `tidefs/tidefs@fab4ade97` installation, the full and
128-block TCP controls recovered every block after restarting all
three voter VMs. The 128-block RXE control synced and verified those
blocks before restart, but the first cold read failed with `EIO` at
block 2,122 (sector 16,976). No source link cut was armed in these three
runs. Each control used fresh 1,536 MiB members.

The reader opened 147 TCP frame-control connections to the source on
port 19203. The source returned TCP payload on the first 146. On the
last, it acknowledged the 233-byte ClientHello, then reset the
connection 2.59 seconds later without sending TLS payload. This is the
same observable boundary as the earlier uncut failure. It does not
identify the failed quorum check or establish an RDMA transfer error:
the trace covers TCP control, and the TCP and RXE runners do not start
the cold source in the same order. The 1,024-block RXE pass on these
bytes therefore does not close the intermittent first-read failure.

| Evidence | SHA-256 |
| --- | --- |
| Combined run | `2085c4695211893469545c0ece669a896e302cc7b871364fb47bcec19d3bbfce` |
| Full TCP restart | `4228364f087c7c4be2322af665880debead4b83acf4e2c92787dba39302cdf09` |
| 128-block TCP restart | `bed0710f116732a3d7ad089e5118e8d1149f5f76c3ff57070c1aacd8f83c983e` |
| 128-block RXE restart | `c8aa48a9fe1cc6726444fa4152ed3ef08aa4afa2de2beeb747ecca8bd180e1a0` |
| RXE reader console | `7a1dd723c92dbc81032058d97878cced64f81aa8bcfb13c45f26a19658ce1794` |
| RXE TCP trace | `5c1e663a73b812b89ed415729452fbb86e611e01de616daef25b1b4c6b56d136` |

#### Signed pair refusal and uncut restart after TLS moved first

The disconnected receiver installed QA-signed `tidefs/tidefs@8cf126e28`
and passed eight bundle refusals and the local carrier gates on packaged
Linux 7.3.8. The clustered arms used that same CLI and kernel on one host.
The deliberate source pair cut completed pinned TLS, refused before SEND
with no RXE traffic, returned `EIO` on the mounted read, and returned both
grants. This tests where refusal occurs, not uncut availability.

| Uncut restart, fresh 1,536 MiB members | First cold ublk read |
| --- | --- |
| RXE, 128 blocks, first run | `EIO` at block 2,049 (sector 16,392); reader logged `ENETUNREACH` |
| RXE, 128 blocks, second run | 128 exact blocks and both grants returned |
| RXE, 1,024 blocks | 1,024 exact blocks in 127.322 s and both grants returned |
| TCP, 1,024 blocks | 1,024 exact blocks in 7.556 s and the reader grant returned |

In the failed arm the source sent TLS data and a later setup response;
reader and source exchanged FINs on the only cold frame-control stream.
This differs from the older ClientHello-only resets. The source reported
EOF before SEND. The result is consistent with the previously traced
[pre-READY route failure](#restore-the-first-cold-reads-rxe-route), but
this trace cannot attribute `ENETUNREACH` to a specific provider call or
show whether the idle-queue retry ran. The same signed CLI includes that
retry. Two successful RXE runs do not close this release blocker. The TCP
and RXE timings are run evidence, not equivalent-media throughput or
physical RDMA qualification.

Rocq checked `PairLookup` and `RecurringRetirement` on the frozen source.
The pair model checks send admission with authenticated pins and a live
pair; it does not prove route resolution or restart liveness.

| Evidence | SHA-256 |
| --- | --- |
| Offline manifest | `6011cd1f1172e7c278b442a20feb607ee1195d00ca81f9288756620738036308` |
| Installed CLI | `f7cc07225478f7ef846383135f95983867daadf2e13f8c6029df3a1abc05bae5` |
| Rocq checks | `b9f2b8f2083f964cc83b36658213ef8ed637e5282a29373ce55a29401379019d` |
| Deliberate pair cut | `5b074f349a2d1ee82a399c3cd8dd3b08b18df5320429378eb1214c5e1e764773` |
| Uncut failed RXE | `2c1e315c2f16b9bd3ccf2b9f103038518ba185620ae26a9350c92d5a1250b235` |
| Failure TCP trace | `37a1cb8d35af9f50b271e942efd6f6be4719b00c3ad451f45a85f202bb4f9012` |
| Failure reader console | `87802653563a9691477ccf0c039bbe2f023e839afd70fd65616971d8838e7710` |
| Failure source console | `80091c81f98527ef47a4786ff47fd198a4dd76a1fbe5c8a9857fc6524c8e62ba` |
| Uncut second 128-block RXE | `8079e40285b82dfc31b81a4f08b6090ec2e894fcf9bd0adc15f83c7d1de969af` |
| Uncut full RXE | `0e5773a9ed8f558a9b2637e755a91847f2429dda5a0756096dedf9cc20d2bc24` |
| Uncut full TCP | `76228fc23806e0bc01cac61dc87f2020aec6718efc2a35922d91298648270bf9` |

#### Signed TCP recovery on 590993a58

The [signed `tidefs/tidefs@590993a58` receiver](../offline-transfer/README.md#offline-verified-590993a58)
passed the 1,024-block TCP arm. Three 1,536 MiB voters on separate Linux
7.3.8 guests installed the seed and formed a quorum. An ordinary ublk
writer synced all 1,024 blocks and read them back. The harness killed
all three voter guests; a fresh ublk reader recovered exact data from
the restarted quorum. All guests ran on one QA host. This tests guest
loss, not physical failure domains or network performance.

In the separate 128-block TCP arm with the same member size, only two
voters reported a completed seed install before the unchanged 90-second
quorum timeout. No holder ran. This is a startup failure, not a TCP
payload result.

| Artifact | SHA-256 |
| --- | --- |
| Full TCP recovery console | `720f327efd855cc8aeef183a46b77a6108d5b0d0bf636c290891b7fa61e2a9a3` |
| Full TCP switch trace | `5f16b6451a152f84f90172f27217e6159467d3bab96d2f310d43ba672165faee` |
| Short TCP startup failure | `416e7e6ef567d9b4a4e25af7521fa6574d435e2a529279b2c08fb716a013fa68` |

The 128-block RXE arm passed the live write and read, and refused the
lone-voter reader after all voters were cut. The restarted quorum did
not pass cold readback: the fresh reader reported `ECONNRESET` and Linux
reported a ublk read I/O error at sector 16816. The short TCP arm stopped
before quorum, so it did not provide a matched cold read. The full TCP
pass does not explain the RXE failure or establish a cause for the reset.

| Artifact | SHA-256 |
| --- | --- |
| RXE run log | `343243a9171b47147634a15edf03f80d489c3b2fa35aa7bc9f5ac6db5287a5cc` |
| RXE cold reader console | `d9f7be5accdc5e9067e9ba5f4f4bcba9b740e41844f04e31cba7971de8ec4f25` |
| RXE switch trace | `ff67f2f0773d8c9345d021f6bfcb2642a6fdcaa16a363ac0a2a9268475061af2` |

#### Signed route controls stopped before quorum on 3c99cf487

On December 14, 2026, the signed `tidefs/tidefs@3c99cf487` CLI and
packaged Linux 7.3.8 ran three independent controls on fresh 1,536 MiB
members: TCP with 1,024 blocks, TCP with 128, and RXE with 128. All
three reached the 90-second deadline for forming the initial quorum.
Every voter reported `CUT-BOOT`; none reported a completed seed install
or a seed error. The fixture installs and verifies the seed before it
starts the voter. These attempts did not exercise either block route
and do not reproduce the earlier `ENETUNREACH`.

Route-control log SHA-256:
`4221e0852e4742aafa7f506f5f8376f623408ba098b8488087fdc0769d0eecb5`.

An isolated voter on the same CLI and kernel installed a 192 MiB seed
in 0.69 s and a 1,536 MiB seed in 5.88 s, measured from the guest's
install call and return markers. Both arms refused a wrong trusted
report and an existing target. A new CLI invocation reopened each
installed target and verified the same report. The member sizes alone
do not reproduce the earlier timeout; concurrent provisioning and
quorum formation were not exercised in this control.

Single-voter log SHA-256:
`4b16ca464876a054669e1c2096407c78466000d1f9e0c50f7182418b5abd343f`.


#### Installed Linux comparison after a complete voter restart

The runner from `tidefs/tidefs@65cd10345` used the installed Nix CLI from
`7d1dac312` on Linux `7.0.0-44-generic` with the guest RXE modules. Run the
[standard full-restart command](#clustered-ublk-all-voter-machine-cut)
with `--rxe-root <rxe-root> --blocks 1024 --member-mib 1024 --switch-trace
<new-file>`, without a source link cut.

The writer verified all 1,024 blocks and returned at committed index 1028
before the cut. Voter 1 alone refused attachment. After all three voters
reopened their original journals, a new Linux ublk reader verified all
1,024 blocks without retrying a failed read. The switch counted 32,768
source-to-reader and 2,048 reader-to-source software RoCEv2 packets. The
reader returned at committed index 1032 and the source at 1034.

This comparison did not reproduce the signed failure on Linux 7.3.8.
It does not identify which authority check failed there or clear either
signed recovery case.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `5d572e27f34122c078d33b9504d8d5296a65876b4561dce51d1a1af18d42f6d7` |
| Full restart log | `9394af52e84bb7da420edf1fbc15c1e78924795f6d4d04df1411cabcfbfb7a1c` |
| Console receipts | `13333d864aa56e58ccc4ecfc759f6f96634fc72ef0fce4aebc6455a0290d54c7` |
| Switch trace | `d98dda3e9ade05a5abf8412f5be6887e45c39053b92e0ca383533911afdab9c5` |

#### Complete voter restart with native pre-vote

On December 14, 2026, the [pre-vote CLI package](#native-pre-vote-at-source-rejoin)
passed three full restarts on Linux `7.0.0-44-generic`. Use the standard
full-restart command above with `--rxe-root` and a fresh `--switch-trace`.
Two runs used `--blocks 2 --member-mib 192`; the larger run used
`--blocks 1024 --member-mib 640`. None injected a source link cut.

In the larger run, the writer synced, verified all 1,024 blocks, and
returned at index 1028. After the whole-kernel cut, a lone voter refused
attachment. After all three journals reopened, the fresh reader verified
all 1,024 blocks on its first pass and returned at index 1033. The frame
source returned at index 1035. The switch counted 32,768 source-to-reader
and 2,048 reader-to-source software RoCEv2 packets. Neither small run
needed a retry, and both returned the reader and source grants.

The stock kernel did not reproduce the signed-package TLS EOF. The signed
`7.3.8` repeat remains open; this comparison does not locate the earlier
refusal or qualify physical RDMA.

| Artifact | SHA-256 |
| --- | --- |
| 1,024-block restart log | `f34b7ff06d2836d7880410b188b17bcc09be64c9a6454e448e4e21eb787e000b` |
| Three runs' consoles and switch traces | `ef256b3daa074ae3c5ee99633f563c2cdb00f961921ec01ab165cc3921e2da0a` |

#### Distinguish a source witness failure from a pair failure

A local diagnostic Nix build from `tidefs/tidefs@dda8c7482` logged the
source's pair lookup before TLS, its pair lookup before SEND, and its
block-witness failure separately. It did not change admission or retry
behavior. With no cut, the same full-restart command verified all 1,024
blocks on the first pass, counted 32,768/2,048 cross-kernel RoCEv2 packets,
and confirmed the reader and source returns at indexes 1032 and 1034.

In a separate two-block restart, the private switch withheld only the first
source-to-voter block-witness TLS request from source slot 2 to voter 1. It
left Raft, the reader's requests, and the source's pair lookups alone.
The source reached the witness check for block 2049 and reported a timeout.
The first read failed at ublk sector 16392 with `EIO`; the switch had not
forwarded any RoCEv2 packets. The runner stopped at that failure. It did not
retry the read or verify a grant return in the cut arm.

This verifies a way to distinguish the failing checks, not the cause of the
signed TLS EOF. Repeat the uncut signed restart on the packaged kernel with
those checks separately recorded, including the voter used for the witness.

| Artifact | SHA-256 |
| --- | --- |
| Diagnostic installed CLI | `f278ff366ae3ed763cfd3c2a9487e9b5f6347377632a066bf376ab0539844bb3` |
| Uncut run | `4f1a85f8a5d319771446b3f41b7d733ed6ad776bac31f0a08cd2d49d6091c9d8` |
| Uncut switch trace | `e5c486a8a9d2072d88ac0cc3be597f3b3c43844e120bd44e5cff4258748ad3dd` |
| Cut run | `340749b12b478ee7522f9f7374d6587afc8c6db8d5be3c4990861a90a89cd762` |
| Cut switch trace | `6179f87b034e6c2c1fdb787da92b25f2b9658ee08cfce9d503712622237c1b86` |

### Promoted consensus renewal stopped before quorum on a00ba7722

On December 13, 2026 UTC, an independently signed `tidefs/tidefs@a00ba7722`
receiver on packaged Linux 7.3.8 ran the two-block, 112 MiB promoted consensus
renewal scenario above. The expired leaf and the wrong key, name, role, CA,
address and original DER were refused. Neither the renewed voter alone nor
the pair without the original slot 4 DER confirmed authority. With the
correct DER supplied, both voters started on their saved journals, but the
original voter did not confirm a majority within the fixture's 60-second
window after the renewed follower booted. The run did not reach resumed
ublk I/O or grant return. The timeout does not identify a TLS rejection
or prove a data change. This is separate from the cold-read failures above.

The earlier installed run recorded in the backlog passed both TLS directions.
The exact combined `VolumeEnrollment.v` compiled and passed `rocqchk` for the
final membership and original digest checks. That model does not establish
that this Linux election and authenticated connection make progress.

| Evidence | SHA-256 |
| --- | --- |
| Corrected signed renewal run | `4259f2d515707ffae0435baa9f5ee073197119973670dbffcf2044af9b3848c1` |
| Combined Rocq check | `61b9d0f7c28090ac799018c2a995ad282fadca14a9bafd3bf441d18c09f3990e` |

#### Installed Linux comparison: election after renewal

On December 13, 2026 UTC, a separate Nix-installed CLI (`5d572e27f34122c078d33b9504d8d5296a65876b4561dce51d1a1af18d42f6d7`,
Linux `7.0.0-44-generic`) passed the unchanged 29-boot fixture. Each voter
confirmed a fresh majority in turn. The successor read both old ublk blocks,
synced and read back a third, and returned its grant at index 22.

A diagnostic run on the same CLI first elected a leader using both originals,
then booted renewed slot 4 and stopped the other original. With slot 4's
outbound Raft connections still cut, the operator could not confirm status.
The two journals shared committed index 15, but their final votes were
uncommitted, in terms 77 and 150. A separate diagnostic left both directions
open after renewal and slot 4 confirmed a fresh majority. That run stopped
at quorum, before mounted I/O. Cutting outbound connections does not stop
local campaigns.

A separate instrumented build from `dd29efbd5` completed the 30-boot
diagnostic on the same Linux kernel. The renewed voter authenticated and
answered the original's term-96 append with `HigherVote` in terms 134 and
135. It rejected the next two ballots, granted the term-137 ballot, and
accepted the original's append. The original reported the exact hold at
index 17 with retired slot 3 and the other original stopped. After the
leadership switch, the original granted renewed slot 4's term-146 ballot
and accepted its append. Slot 4 resumed hold 8 at revision 19; the new
writer read both old ublk blocks, synced and read back a third, and returned
its grant at index 23. Minority status and writer admission still failed.

This trace distinguishes an authenticated higher-term rejection from a TLS
rejection on the local run. The signed timeout still needs a repeat on the
packaged kernel with authenticated vote and append outcomes recorded.

| Evidence | SHA-256 |
| --- | --- |
| Unchanged fixture and mounted I/O | `647d0f48fa748f2c489b1c98d05e83328fe6c19fba00d40623b9bbbdb9137a70` |
| Original-led diagnostic with dial cut | `eceb8ad376949ec33da136487cfd2a2387ee29c4444f560a1b534bda20f48b43` |
| Unrestricted quorum diagnostic | `737955f4d05afbb5dd825eb60b9c9f766e20442c98e6b1d20d2d0a4ec6938765` |
| Grant receipts, journal boundaries and switch-trace hashes | `33ca27fce1082de9939883e3ad23bf3a1378f25d8155c8f37f11b5e20b9aae2a` |
| Instrumented CLI | `c6f2ca38b07e3144d8b238c27922b96bf296e7a7ad07834aa032c9bd306388a2` |
| Instrumented 30-boot run | `7243630c62f5469b314b2875f3e5de51e9adbc564565e0bed4e368beaa25c65e` |
| Authenticated outcomes and exact maintenance and writer receipts | `0c18a9e4d6ef50bb9790d849342e54d486e4bbc091474848cf7c62e70b05d62d` |

#### Promoted consensus renewal with native pre-vote

On December 14, 2026 UTC, the [pre-vote CLI package](#native-pre-vote-at-source-rejoin)
passed the same 29-boot fixture on Linux `7.0.0-44-generic`. Run the
standard ublk command with `--block-replace --saved-successor-route
--promoted-consensus-reissue --blocks 2 --member-mib 112`.

The original voter and renewed slot 4 each confirmed a fresh majority
while leading the surviving pair. The fixture still refused the wrong
or missing original certificate and refused authority without quorum.
Through the unchanged saved route, the successor verified both old blocks,
synced and read back a third, and returned its writer grant at index 21.
The signed Linux `7.3.8` timeout remains open. This stock-kernel run does
not explain that earlier failure.

| Artifact | SHA-256 |
| --- | --- |
| Renewal run | `f6c51564ffb332075dfcee77ac5f8023d213f5eef4f03232156a36fe5912303b` |
| Consoles and switch trace | `f0a857ec15aa82841908b814c80908044877c2d38914476cadf9043a1efe193b` |

### Signed promoted service renewal and full restart

On December 13, 2026 UTC, the independently signed receiver for
`tidefs/tidefs@48691e80d` ran these separate checks on packaged Linux 7.3.8.

- **Promoted service renewal:** the unchanged original slot 4 journal and
  saved route served ublk after the original service leaf expired. The fixture
  refused pre-final replacement, an expired leaf and reissues with wrong key,
  name, role, CA or original leaf. Slot 4 alone refused status and attach.
  With a voting peer but no original holder service reachable, it resumed the
  exact hold, verified both old blocks, synced and verified a third, and
  committed its return. This is not promoted consensus renewal.
- **Complete voter restart:** all three voter guests were killed and
  reopened their original journals. A newly booted reader verified all
  1,024 committed blocks through ublk. The switch counted 32,768 source-to-
  reader and 2,048 reader-to-source software RXE packets; the source returned
  its grant. This is not a throughput or physical-network comparison.

The [same installed build failed the split-rejoin cases](#held-recall-and-split-rejoin-on-48691e80d).
Neither success replaces the first-read rejoin gate. Rocq checked exact
route admission and minority refusal in `VolumeEnrollment.v`. The proofs
do not establish certificate expiry, guest restart, or ublk I/O; those
observations came from the fixture.

| Artifact | SHA-256 |
| --- | --- |
| Promoted service renewal log | `c79e1431240aabf70c5d8da39e75c12271cf1c38e21eb88bfbf56b0673c4fadd` |
| Full restart log | `dfd2b2612a14989f6f66574c481378391a68aed7c672cd194fc4e8eaea512e5b` |
| Combined Rocq check log | `d00567d7d9c1d2f05404f395a60e87d90c20ff28ec94085bbbe4e60d98b89545` |

### Check a mixed block with a zero head

Run with `--blocks 2 --source-return --zero-blocks local --mixed-zero-head
local`. The writer flushes a 4 KiB block with a 4,032-byte zero head and a
64-byte patterned tail. The reader checks every byte cold, then checks the
same block on the original descriptor after the source returns its grant.
An unrelated cold nonzero block must still fail. Use `--mixed-zero-head
peer` with the pre-change control, which fetches both fragments.

On Linux `7.0.0-44-generic`, the control used two peer connections and
32/2 RoCEv2 packets (source to reader / reader to source). The narrowed
build used one connection and 16/1 packets. With `--blocks 2
--minority-read --mixed-zero-head local`, it refused the warmed mixed
block with `EIO` without changing the caller's buffer, recovered the
exact bytes on the same descriptor, and drained before writer handoff.
An earlier build that changed the all-zero path failed the hole read
after voter restart in two trials and was not integrated. These tests
do not establish a general latency or throughput improvement.

### Check a mixed block with a zero tail

With `--source-return --zero-blocks local`, add `--mixed-zero-tail local`
for the candidate or `--mixed-zero-tail peer` for a control that already
synthesizes all-zero blocks. The writer syncs a 4 KiB block containing a
4,032-byte patterned head and a 64-byte zero tail. The reader verifies
every byte cold and again on the same descriptor after the source returns
its grant. Cold nonzero data without a resident copy must still fail.

On Linux `7.0.0-44-generic` with software RXE, the
`tidefs/tidefs@b09f0a852` control opened two peer connections and forwarded
32/2 RoCEv2 packets (source to reader / reader to source) for the cold
mixed read. The candidate built from `tidefs/tidefs@ec6a51a26` opened one
connection and forwarded 16/1 packets. The separate `--minority-read`
test refused reads without quorum, then recovered on the same device.
These are request counts from a bounded carrier regression, not a
throughput or latency qualification.

| Artifact | SHA-256 |
| --- | --- |
| Candidate CLI with guest library runpath | `7d42761c290e8ec960ccaa12215420f8a4098f56104140f1de00bde0840ce373` |
| Control mixed-tail log | `133c41c7ab45ca824dfa6510839bb4ac8403326832ed0286029fbd302287cb6c` |
| Candidate mixed-tail log | `a83fa27f20a17da8e4ad731a48eff7c2c8f7dac8b3925ffff5bdd05fd6e79f05` |
| Candidate minority log | `4b9697bbbe2ebf30f4da5e4771b65217ff6e9fc77dbc61ff2ccfa37e2b1b6481` |

## Request an orderly writer handoff

```sh
tidefsctl block attach-writer --deployment /etc/tidefs/deployment.toml \
  --holder "$NEXT_WRITER_ID" --private-key /private/next-writer/private.key \
  --state-dir /private/next-writer/state --socket /private/next-writer/block.sock \
  --handoff-timeout 60
```

Use a fresh enrolled writer activation. Without `--handoff-timeout`, attach
never asks anyone to give up a grant. With it, quorum queues the new writer
and recalls conflicting grants. A ticket is not a grant. Only after each
reader or writer has stopped serving, drained its work and committed its
own return can the queued writer attach. This is not a force-fencing option.

The timeout covers waiting for the grant (1–600 seconds). On timeout or
SIGINT/SIGTERM while waiting, allow up to 12 additional seconds for quorum
cleanup. If issuance won the race, the CLI tries to return the unused grant;
if it cannot confirm the outcome it reports that and leaves the activation
marker intact. Withdrawal does not reverse recalls already committed. Do
not reuse an activation or assume a partitioned holder has returned.

Run with `--writer-handoff --blocks 2 --member-mib 192` to recall a live
writer. The original holder writes and verifies both blocks and holds a
Linux block descriptor open. After it observes recall, the runner checks
that the successor has a queue ticket but no Linux device. Closing the
descriptor lets the original holder retire its device and commit its return.
The successor verifies the original bytes, writes and flushes one new
block, verifies all three, and retires its own device and grant.

Add `--live-writer-pipe-full` to fill the original writer's stderr after
the two blocks are synced. Leave the pipe full, blocking and unread until
the writer exits. The successor must still queue without a device while
the old opener is held. After closing that opener, check device removal,
the drained checkpoint, and quorum status for the old grant. A missing
stderr message is not a return receipt.

Run the VM gate with `--rxe-root … --handoff` to check writer-initiated recall
without signaling the source or sink. A fresh seventh VM verifies prior
bytes, writes and flushes only one new block, then verifies both the old
range and the new block before returning its grant. For the refusal case, use
`--rxe-root … --rxe-cut --withdraw`: the immediate writer is refused, then
a separate writer queues for four seconds and confirms withdrawal while the
source still retains its grant. No writer device may serve during that wait.

With `--rxe-root`, add `--leader-cut` to kill the elected voter while the
RXE source and ublk reader stay alive. After a surviving voter confirms a
fresh majority, the same open Linux `O_DIRECT` descriptor must fetch a
previously unread block over RXE and reread it without further RXE payload.
The descriptor also verifies an end-of-volume hole, which the canonical
reader may fetch as authenticated zero fragments. The reader then verifies
all written blocks. Both read grants must return on the surviving quorum.

Add `--fragment-leader-cut` to stop the elected voter after the first cold
fragment transfers and before the second pair lookup reaches that voter.
The original `O_DIRECT` read must return exact bytes, without reissuing
that read or refetching the first fragment. The second fragment must cross
RXE after the new election; both grants must still return.

Use `--attach-leader-cut` with `--leader-cut` instead to stop the granting
voter at the first source-pair check, before Linux device creation and any
RXE traffic. The same CLI process must attach through a surviving voter,
verify direct reads over RXE, and return its grant through quorum.

With `--rxe-root`, add `--failed-drain` to hold a real block descriptor
outside the managed reader. A distinct writer queues and triggers recall.
The source must return through quorum, but the reader must refuse drain
when Linux `TRY_STOP_DEV` times out on the retained opener. The writer must
withdraw without serving a socket or device. The guest closes the test
opener only after that refusal; the test does not recover the reader grant.

With `--rxe-root`, add `--source-reply-cut --blocks 2` to withhold the route
reply to an authenticated cold demand after an exact warmup over RXE. The
Linux read must return `EIO` without changing the buffer or receiving any
new RXE traffic. The sink removes the device and returns its grant, then a
queued writer waits for the source to return before verifying and writing data.

Use `--fragment-recall --blocks 2` with RXE to queue a writer after the
first fragment of a cold direct read. The switch holds the next pair
lookup until the sink observes recall. The reader must return `EIO`
without changing the buffer or requesting a second frame. The writer
can attach only after an external opener closes and both grants return.

Use `--sink-ready-cut --blocks 2` instead to lose the sink's READY after it
posts a receive. The source must not SEND. The runner requires `EIO`, an
unchanged direct-read buffer, no new RXE packets, and a matching flush before
the sink returns its grant. It then verifies the same writer handoff.

Add `--sink-ready-pipe-full` to fill the sink's stderr after warmup and
before the cold read. Leave it full and unread through teardown. The sink
must still return only its own grant and leave no disk or socket. Check the
return with quorum status, not the discard message, which can be dropped.

With `--rxe-root`, use `--minority-read --blocks 2` to stop both non-source
voters while a reader holds an open `O_DIRECT` descriptor. In minority, two
cold reads and one warm read must return `EIO` without changing the
buffer or opening a peer connection. After the other voters restart, the
reader verifies the warm block and hole without new payload traffic, then
recovers the cold block over RXE on the same descriptor. A queued writer
verifies the old data and writes a new block after both reader grants return.

For the first cold read during Raft rejoin, add `--mixed-zero-head local`,
`--source-raft-split until-warm`, and `--switch-trace NEW_FILE` to the
`--minority-read --blocks 2` run. The switch leaves holder RPC and the
frame source reachable while it cuts voter-to-voter Raft traffic to the
source. The other two voters must recover a fresh majority. After the
warm data and hole read, the switch restores the source's Raft link and
immediately requests the cold block on the same descriptor. The first
attempt must return exact bytes over RXE. The runner does not retry it.

For the matched control, use `--source-raft-split until-cold` and a fresh
trace path. The source remains cut from Raft through the first cold read;
the trace must show dropped Raft packets in that interval. Both runs still
require genuine minority refusal with an unchanged buffer and no peer fetch,
then exact grant return and writer handoff after recovery. Keep the two
results separate. A passing `until-cold` run does not pass the rejoin gate.
The switch trace shows packets, not which authenticated decision was made.

The `until-cold` control passed on the December 12, 2026 disconnected
install of `tidefs/tidefs@5432ceb514a8921deb1b9426ba5e9362bda10a02` with the
packaged Linux 7.3.8 kernel and no RXE or ublk modules in the guest tree.
The cold window counted two additional dropped Raft packets, and the same
ublk descriptor read exact bytes over RXE. The sink drained before return,
the source returned its grant, and the next writer synced and read back a
new block. This verifies the built-in harness path, not rejoin acceptance.
Run log SHA-256: `0ba7718071ad955203efc976f807d5caa400cff598b5634191c626c7022421f1`.
Switch trace SHA-256: `287d95c37fc050aa4b91f1f71af59790bfc9d06a57cfad97ef600d932cd412d1`.

The matched `until-warm` run on the same installed CLI and kernel also
passed. After the warm block and hole, the switch restored the source's
Raft link and forwarded source Raft traffic during the first cold read.
Voter 2 reported a fresh majority before the read completed. The first
attempt returned exact bytes over RXE, with no retry. The sink drained
before return, the source returned its grant, and the next writer synced
and verified a new block. This is one passing rejoin run, not closure of
the earlier intermittent `EIO` or evidence of equivalent performance.
Run log SHA-256: `70280bd035749b8cb3c5c695a8ecb47d5f957dc56a9a056a4df56ac49bb5b5ba`.
Switch trace SHA-256: `b8ce339c8b3108fcb541318cf8db59ae6fdbe87507e3dad4418c4cd1e9b20a16`.

Three more `until-warm` runs on that exact install used fresh guest
images and the same runner, kernel, CLI, and RXE kit. One passed. Of the
two failures, one returned `EIO` at block 2049 while seeding the warm
cache, before cutting Raft; the source reported a TLS EOF before SEND.
The other correctly refused minority reads and recovered the warm bytes
and hole, then returned `EIO` on the first cold read at block 2050
(sector 16400) after restoring the source's Raft link. Neither failed
run reached grant handoff. Of four `until-warm` attempts, three reached
the rejoin boundary and only two of those passed. The same setup's passing
`until-cold` control does not explain either failure.

| Repeat | Run log SHA-256 | Switch trace SHA-256 |
| --- | --- | --- |
| Warm-cache seed `EIO` | `3df4f4341e3596fcc4c221201c14b850209bbc831c99a03ae1d89634100c7d87` | `75010ac650db72daad2b0ae67e9a521c32d50216f0c376f50b8f4fa059dce2d5` |
| Cold rejoin `EIO` | `1aebade609ea60a6d115c1e70eed25efa1f8e841f31c76af18aa38fa447bcfe0` | `9e7039199cc425ec570f9ff4d558921b00fd79da8812d679b4a178329c282e98` |
| Exact rejoin and handoff | `3749bd499bc2ce70314c4f14a1812cad791006a44229d4aa736544fa3ec504e7` | `b30fa4c39c077a12a08c338bfad2c72d6d48935af010492bbb300404fec5bfda` |

The December 13 disconnected install of `tidefs/tidefs@ad988ec5` contains
both holder and operator restart changes. Native mounted FUSE and block
recovery passed, as did direct minority write refusal. In the matched
RXE arms, the same open device refused minority reads and recovered the
warm data. With the cut held through the first cold read, the switch
recorded five more dropped Raft packets, the read was exact, and the next
writer returned after syncing and verifying a new block. Restoring Raft
after the warm read instead ended in `EIO` at sector 16400 on the cold
read. The frame source reported a TLS EOF before it established the pair.
There was no retry or grant handoff in that arm.

The expiry arms of this run are invalid as expiry evidence. The holder
probe timed out; the operator entered a hold. A separate boot of the
same 7.3.8 kernel showed that Linux used December 13, 2026 despite the
RTC request for December 15, 2026. A second boot set the time in Linux
and read back the requested epoch. This calls for verified guest-clock
setup, not a change to the credential policy.

| Artifact | SHA-256 |
| --- | --- |
| Signed offline transfer manifest | `18d80d7375ed61667d3bc8d57024b9a4ca16fa34b83208cf39a72da5395296ee` |
| Entire clustered run log | `812e3b1af308e5f664439705425b032e33d15fd00a3fb6b5c16e0285d583c4c6` |
| Held-cut run / switch trace | `d8f23fe7abf228f300e08d780fa68219b460057449dc1e0058455ca513ff75d3` / `08b1ece6e3752fc9f973a918f46cb8ea1f712a3e96fd4a652bba1007432b3476` |
| Rejoin run / switch trace | `1603f17fb5ea5c8a37549bcb271ca48aaa4a0a8c36804d5c4ad41bb4c2aeb1bc` / `109f79f6a7dd5289a023dac5418de9e07ba4712877300af8458a4ea542ca0a23` |
| Two-boot Linux clock probe | `3d6135b39775142560821ac5e308cfadd89471cea8b7d8b1b862ac4b35d8f647` |

<a id="signed-rxe-rejoin-on-76cb3a726"></a>

**Signed `76cb3a726`: rejoin failed; the held-cut control passed.**
The [same installed CLI that passed the TCP route checks](#signed-block-route-checks-on-76cb3a726)
ran both arms with built-in ublk and RXE on Linux `7.3.8`. Both arms
refused the direct minority reads and recovered the warm data and hole
on the original descriptor without fetching payload.

Restoring the source's Raft link after the warm read forwarded 36 source
Raft packets in the cold window. The first cold read returned `EIO` at
sector 16400. The source reported TLS EOF before it established the
read pair. There was no retry or grant handoff. The log does not
separate the pair and pinned witness lookups.

Holding the cut through the cold read dropped 13 source Raft packets
in that window. The same descriptor read exact bytes over RXE. Both
grants drained or returned before handoff; the next writer verified the
prior blocks, synced and verified a third, and returned its grant.
This control does not clear the first cold rejoin gate.

| Arm | Run log SHA-256 | Switch trace SHA-256 |
| --- | --- | --- |
| Restore after warm read | `248ebe798185dad5f81ecae8aa35701276ef427a3bef9ffb584b746e29aea1af` | `9eda7e4cda179a20ed78eb9db557d0cff28342fe2408d9b2a23676fde447575e` |
| Hold through cold read | `384eec7d9e14c7c03c0d39ebb161a78e416b071ac3ec6616ed0c00403cd12360` | `045d632582e7b8c2244d314ef9a673a17bf8cc2a57faca4f2cdd03c8e5bf8f24` |

The [startup model](../../proofs/host-device/ClusteredGateUblkStartup.v)
was checked with Coq 8.18 before implementation. Its nine theorems have
no added axiom. It assumes the runner's observations of the Linux link,
GID, port, and module status. The actual traffic and readback are separate
runtime evidence.

Use `--warm-minority-read --blocks 8` with `--rxe-root` to read the same
blocks twice over one managed ublk attachment. The cold pass must exchange
RoCEv2 traffic; the warm pass must return exact bytes without any new
RoCEv2 datagrams while still contacting the voters. The runner then cuts
both non-source voters and requests the last block again. It requires a
refusal without payload or a committed return. The workload is limited to
16 blocks because each cached block occupies two of the holder's 32 frame
slots. The reported sweep times diagnose this path; they are not a matched
OpenZFS or RNIC hardware benchmark.

To check a one-frame cache, use `--warm-minority-read --blocks 3
--reader-cache-frames 1 --reader-host-ram free` with `--rxe-root`. Three
direct reads of the last block must each return exact bytes, fetch one
fragment from the source, and receive a voter response. After the same
voter cut, the read must fail without sending peer payload. These checks
cover traffic and authority, not latency or a cluster-wide budget.

To check a two-frame refill, run with `--blocks 2 --source-return
--zero-blocks local --mixed-zero-tail local --reader-cache-frames 2
--reader-host-ram free --pair-refill preserve` and `--rxe-root`. A
mixed-block read displaces one fragment of a previously cached block.
The first reread fetches the missing fragment; the second reread returns
exact bytes without opening a peer connection. Both reads still get a
voter response. The test then checks cold refusal after source return,
an exact warm read, and a successor write. Use `--pair-refill fifo-control`
with the old binary to require one peer fetch on each of the two rereads.

### Native pre-vote at source rejoin

On December 14, 2026, the CLI-only Nix package from the pre-vote port passed
both `--source-raft-split` cases on Linux `7.0.0-44-generic`. Use the command
above with `--minority-read --mixed-zero-head local --blocks 2 --member-mib
192 --rxe-root "$RXE_ROOT" --source-raft-split until-warm --switch-trace
"$TRACE"`. Use fresh output and trace paths for `until-cold`. Do not add a
retry to the cold read.

Both runs refused warm and cold reads in true minority without moving peer
payload. In `until-warm`, the first cold read after reconnect returned exact
bytes over RXE on the same ublk descriptor. In `until-cold`, the first cold
read was also exact, with Raft packets still dropped during that read. Both
runs confirmed grant returns and a new writer's exact read, synced write and
readback. `--block-replace --blocks 2 --member-mib 192` separately kept the
old-only quorum from completing joint replacement after a whole-kernel cut.
The successor majority read the old blocks and synced a new block.

The same CLI passed mounted FUSE `--mounted --overwrite --sync-minority`.
A separate filesystem run stopped all OpenRaft 0.9.26 voters before reopening
all three original journals with the candidate; the new voters elected and
passed the mounted check. This does not test a rolling or reverse upgrade,
the separate unexplained TLS EOF, the signed package kernel, or physical RDMA.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `bb999bd061d0ad9659cf9610be4cafa9992a2c8bd15203f17430bddc2865c7b2` |
| ublk and FUSE run | `efdd44be4e38df909e2e72b53b421e39da778ccd3dcb27aeef00bf24b1fc54b6` |
| Filesystem cold package switch | `94a0083080f5dc96ffdeabe324eea8a763d8d7334cec1a1ef6cbb3e1a407ec5a` |

### Signed source rejoin on the packaged pre-vote kernel

On December 14, 2026 UTC, the [offline receiver](../offline-transfer/README.md#offline-verified-0fbbd8279)
at `tidefs/tidefs@0fbbd8279a31294c41c88012c610487ecd07dd03` passed
both `--source-raft-split` cases on packaged Linux `7.3.8` with built-in
RXE and ublk. The same referenced two-block command used 192 MiB members.
Warm and cold reads refused in a true minority. After quorum returned,
the first cold read on the original descriptor retrieved the exact bytes
without a retry. The switch dropped 40 source Raft packets before that
read in `until-warm`, and 24 before plus 18 during it in `until-cold`.

Both runs returned the source grant at committed index 13. A successor
writer read both original blocks, synced a third, read all three back,
and returned its grant. This covers the two source-link cuts, not an
uncontrolled transport failure, all-voter restart, promoted consensus
renewal, or physical RDMA.

| Artifact | SHA-256 |
| --- | --- |
| Source rejoined before cold read | `9ea9ed0e852fe5ebd54f090e9f579cde2f34ae418abaeab49034319e9df56665` |
| Rejoin switch trace | `916f7ece933b70c50fd0ac4f9298ef0067f40fb6afcee37e22ff3dcb22bde84f` |
| Source link held through cold read | `008a5d63a0fff5158c9609a6f329a2968857f589fe30fc214a9bef60446aa9ac` |
| Held-cut switch trace | `f5ba989996fed1b6a42a820e427e3955845b63eef8f81aed4842229e0d5b8430` |

### Ordinary warm recovery with native pre-vote

On December 14, 2026 UTC, three fresh runs of the pre-vote CLI above
passed on Linux `7.0.0-44-generic`. Use the same command with a fresh
output directory and switch trace each time, omitting `--source-raft-split`.
Do not inject a witness-stream cut or retry the first warm read.

All three original ublk descriptors refused reads in minority, then
returned exact warm data and holes without a new frame-source connection
or peer payload. The following cold read used RXE. Both grants returned,
and a different writer synced and read back a third block. These runs did
not reproduce the earlier intermittent warm `EIO`; they do not identify
a cause or replace a signed-kernel repeat.

Consoles and switch traces SHA-256:
`6d6bed9d1ad6a716307d1fd2fa46177c0c63157a26eb1b0d4278259ce08e36ed`.

### Check the 128 KiB peer-cache cell

With `--rxe-root`, use `--blocks 32 --warm-minority-read --reader-host-ram
free --peer-resident-bytes bounded`. Each test block has one nonzero
4,032-byte fragment and a zero tail. The direct Linux sweep must fetch 32
fragments. The newest block stays warm, rereading the oldest fetches its
single nonzero fragment, and the newest stays warm again. Every probe
requires fresh voter traffic; a final direct read must return `EIO` with
one voter left, without fetching payload. Use `--peer-resident-bytes
payload-control` with the old binary to reproduce the warm oldest block.
This tests retention and authority, not latency or process RSS.

### Cut and restore voter routes

Add `--reader-control-cut` to the warm case to drop only the reader's TCP
routes to the voters before the final kernel cut. The read must return
EIO without payload, leaving the same managed socket, process, and Linux
block device in place. Restoring those routes must allow an exact read of
the same block through that attachment with no new RoCEv2 traffic.

Use `--read-probe-cut` instead of `--reader-control-cut` to drop TCP
response data on the first flow from each follower to the elected voter
during one warm block read. Other voter flows and the holder and RDMA
routes stay connected. The switch
checks that it dropped data from both peers and that one authenticated
holder read succeeded without switching leaders, reopening the attachment
or sending any new RoCEv2 packets. The row still requires refusal after the
subsequent voter kernel cuts. This tests recovery from a missed confirmation,
not the cause of an unexplained I/O failure on an uncut link.
Add `--read-probe-streams 2` to withhold two response streams per follower
instead of one. Use the same flag with `--successor-read-probe-cut` for a
direct writer read. Neither case permits a second holder request to stand
in for recovery within the original request.

Use `--fragment-control-cut --blocks 8 --member-mib 192` with `--rxe-root`
to interrupt the sink's next voter pair lookup after the first fragment of
a cold read. The read must return EIO without payload and leave the same
attachment in place. Restoring the pair routes must let a new read fetch
both fragments and return the exact block. The test then verifies the
range and requires both readers to return their grants.

Use `--issue-cut --blocks 8 --member-mib 192` with `--rxe-root` to lose the
leader's reply to a queued writer. The test holds a real reader opener until
the writer queues, then closes it and waits for both reader grants to return.
The private switch lets the writer's authenticated request reach the leader
but drops the reply on that connection. The test interrupts the waiting
writer and requires a committed return of the previously issued serial, no
serving socket or Linux device. A distinct writer runs the same single-block
write and full range check as in orderly handoff. No production binary hooks
or voter failures are used to cut the reply. This does not test loss of an
acknowledged write.

Add `--successor-read-probe-cut` to withhold one voter confirmation on a
selected direct read after the unused writer grant returns. With eight
blocks the successor reads three guards, then probes block 2055 on the
same Linux descriptor. The read must return the exact old block through
the elected voter without switching holder routes or using RDMA. The
successor then verifies the whole old range, writes and flushes one new
block, checks the expanded range, and returns its grant. This injects a
missed confirmation; it does not explain an unexpected EIO on a healthy link.

In the comparison on Linux 7.0.0-44-generic, the installed `8170da11`
CLI completed block 2055 with one holder RPC despite both first follower
response streams being dropped. A private build from the same revision
with only the second quorum check removed returned `EIO` at block 2055.
The elected voter logged insufficient quorum for that read; the two
other voters rejected the holder's subsequent requests as followers.
The comparison isolates this failure mode without attributing the earlier
untraced error to it.

#### Repeat lost issuance after native pre-vote

On December 14, 2026 UTC, two `--issue-cut --blocks 8 --member-mib 192`
runs with RXE and fresh switch traces passed on Linux `7.0.0-44-generic`
with the [native pre-vote CLI](#native-pre-vote-at-source-rejoin). In both,
the old queued writer returned its issued grant without exposing a device.
A different ublk writer read the eight old blocks without a retry, synced
a ninth and read back all nine.

A third run added `--successor-read-probe-cut`. The switch suppressed a
response stream from each follower on block 2055. The elected voter still
served the exact block through one holder RPC without RXE traffic or a
prior successor write. The writer then synced the ninth block and read
back all nine. This control does not explain the earlier intermittent
writer `EIO`, which did not recur in the two runs without the probe cut.

Consoles and switch traces SHA-256:
`b25c1e273bf6f9c91538e9539a696697c095d65b70471f0a66e5f239a7932e35`.

Use `--return-cut --blocks 8 --member-mib 192` to lose the first return
reply from each voter after the original writer drains. The switch leaves
the recall and later receipt connections untouched. The holder must retire
the device and get the committed return receipt before the runner cuts any
voter kernel. A fresh holder then verifies the original bytes. This tests
return of a drained grant, not recovery of a dead holder's local state.

Use `--write-cut --blocks 2 --member-mib 192` to lose the second 4 KiB
write reply. The private switch lets both authenticated requests reach the
leader and suppresses only the second response stream. Both writes and the
flush must succeed, with two data submissions total and a separate receipt
lookup. After all voters restart, both the guard block and the block whose
reply was lost must match. Add `--rxe-root` to verify those bytes over RDMA.

With `--write-cut`, add `--write-leader-cut` to kill the leader kernel
when the switch sees the first withheld reply payload. The same ublk
writer must recover the committed receipt from the two survivors, without
a third write submission, then flush, read back and return. The runner
kills the remaining voter kernels, checks that a lone voter cannot grant
an attachment, and verifies both exact blocks after reopening all three
members and their journals. Without `--rxe-root` this final check uses a
fresh writer that only reads and then returns its grant; it is not a
read-only or TCP fallback. With `--rxe-root`, the final check still uses
the existing read-only RXE path. The fault cuts the reply, not the write
in progress. See [the installed runs](#installed-ublk-write-reply-loss-without-rxe).

Use `--writer-leader-cut --blocks 2 --member-mib 192` to kill the elected
voter after a direct write and flush. After a surviving voter confirms a
fresh majority, the same open Linux `O_DIRECT` descriptor checks the flushed
block and its adjacent hole, then checks them again with four concurrent
readers. One new write and flush must succeed on that descriptor, with no
retry of a failed syscall. The writer returns its grant, and a fresh reader
verifies both blocks after all three voter kernels restart. With `--rxe-root`,
that fresh reader uses RXE. This tests live writer routing **after** election,
not reads submitted while no leader is available.

Use `--minority-write --blocks 1 --member-mib 192` to isolate two voters
after the live Linux writer flushes and verifies a guard block. A direct read
of that block must return `EIO` without changing the destination. The runner
matches the voter-side quorum refusal to the holder-side read error by slot,
round, and byte offset. Only the reachable voter can receive the following
write attempts. The writer's direct 4 KiB `pwrite` must return `EIO` without
a subsequent guest flush. The faulted writer must retire the local device
and socket without returning its grant. The terminal `attach-writer` error
must report why the backend refused the final shutdown flush.
After all three voter kernels restart with connectivity restored, the new
majority must refuse a distinct writer as busy without creating a device.
This verifies the fence; it does not recover the faulted writer or prove
the outcome of an interrupted media append.

Add `--volume-status-stdout-full` to send the live writer's confirmed text
and JSON reservation reports and the minority's `unknown` JSON report to
`/dev/full`. Each output failure must exit with status `1` and describe
which report could not be written. With working stdout, minority returns
status `2` and `unknown` without a grant list. The restarted quorum must
still refuse a competing writer.

Use `--write-route-cut --blocks 2 --member-mib 192` with `--rxe-root` to
withhold the first write TLS handshake at each voter after the guard write.
Receipt and recall routes stay connected. The test requires the same writer
attachment to finish the second write, verify both blocks, and return its
grant. A new reader verifies both blocks over RXE after the voter restart.
Use `--write-cut` separately to test loss of an acknowledgment after submission.

For an unexpected writer read error, set `TIDEFS_TRACE_WRITER_READ=1` on the
foreground writer and all voters before attaching. Collect both sets of logs.
The trace records failed phases, including quorum, applied grant or root,
member read, transport, and local publication. It does not change routing,
retry a failed read, or include block contents. A full stderr pipe can drop
trace lines; their absence does not prove a read succeeded.

Run `--minority-write --minority-writer-trace-pipe --blocks 1 --member-mib 192`
to fill the writer's stderr after a synced guard write. The direct read must
return `EIO` without changing the buffer. After restoring quorum, the same
writer must read the guard block and return its grant with stderr still full.
This variant does not issue a write in minority.

## Cut the writer while it still holds the grant

Run with `--writer-machine-cut --blocks 2 --member-mib 192` and no RXE
fixture. The installed writer flushes two blocks, reads them directly from
Linux ublk, and keeps a block device descriptor open. The host verifies
that quorum reports the writer's grant and kills the VM before any return.

An enrolled replacement must receive a committed busy refusal. Neither a
failed connection nor the absence of a local block device is enough to pass.
The fixture then cuts all three voters, reopens the same disks, and boots
a second enrolled replacement with fresh local state. Both probes must confirm the same pool, dataset,
holder, incarnation and grant serial, with no successor device or socket.
This verifies refusal without fence evidence. It does not import an external
fence, recover the dead writer's attachment, or verify post-cut data through
an admitted successor.

## Recover after the original ublk node reboots

Add `--writer-reboot-recovery` to `--writer-machine-cut --blocks 2
--member-mib 192`. After the direct readback, the fixture kills the
launcher but retains the disk opener. The reboot-only command refuses
in the original kernel. Cutting the writer VM does not release the grant:
a different enrolled writer still gets a committed `Busy` reply.

On VM 104, Linux `7.0.0-44-generic` in KVM guests, the original writer
booted again on its unchanged ext4 state disk. Wrong serial, damaged arm,
and a lone voter refused, and no return checkpoint or device was created.
All three voters reopened their original members and journals. Ordinary
recovery still found no saved drain. Reboot recovery committed grant 1's
return at index 8; with stdout pointed at `/dev/full`, the first report
failed, and two retries confirmed the same index without opening a device.
A different managed writer read both exact original 4 KiB blocks, synced
one new block, read all three byte-exact and returned at index 12. The
controller checked ten distinct kernel boots and one successor write RPC.

The direct and queued lost-offer cases and the spent-arm refusal also
passed with the same CLI on the Linux host. `RebootedUblk.v` checks the
abstract exact local evidence, recall, and prefix-preservation rule. It
assumes the original private state remains on one node and that the old
kernel cannot resume; it does not prove Linux, Rust, or physical media.

| Artifact | SHA-256 or tested tree |
| --- | --- |
| Optimized CLI | `fdbd7ff274a2c3ff02aa8a31dcbee72f5e24cf93f79f095b50d78f3a991f965d` |
| VM build tree | `03e58cc23c800bc96977c13f50dd58b63248d166` |
| Runtime diff | `e56a364aa7811aa9982bd8e506a7baa0f4fc2a0292331646572fe6c33ff12edb` |
| KVM controller log | `32edba4a32f00e4673aee6fc6d330bfc13acc1bb20140cc744effb73a7968015` |
| Rebooted holder console | `3349bbd03dafc417a9a81cd3f9872f99d37c169c7b63b2aee985eb62be348f6b` |
| Prior unused-grant regression log | `1480f7ddc9da9f8a3b133020b94ad42ee211cee0a0f0bb06a425f5cf86329dd4` |

### Recover with an expired original writer certificate

Add `--writer-reboot-reissue` to the same run. The controller advances only
the restarted guests into the interval after the original writer leaf
expires and before the other certificates expire. Recovery refuses the
expired leaf and wrong-key and wrong-role reissues. A current client-only
leaf from the original request fails with one voter and leaves no saved
return. The command still refuses a wrong serial and a damaged local arm.

After quorum returned, the ordinary command refused without a saved drain.
The reboot mode returned grant 1 at index 8. The first report failed on
`/dev/full`; two reboot-mode retries and one ordinary checkpoint replay
reported that same index. No recovery command opened a block device. A
distinct writer read both old blocks, synced a third, and verified all three
before returning. The unexpired reboot row and the original direct, queued,
and spent-arm regressions passed on the same CLI. These were guest kernel
cuts, not physical power loss. The expiry row is for an admitted writer;
pre-admission regressions use an unexpired leaf.

`ReleaseReceipt.v` checks the predicates for recall and checkpointing.
The voter authenticates and recalls the exact expired writer; it does not
attest that the original Linux node rebooted. Local custody remains a
prerequisite for the managed command to save the drain.

| Artifact | SHA-256 or tested tree |
| --- | --- |
| Optimized CLI | `ec4b5bfc3f8bb77cd8c302cf13af37fc4e9fed672ac7eadc60b70657cdc3df94` |
| VM build tree | `6515566853ca7a0b7f28b0ead754c102db12edc3` |
| Runtime diff | `a597c88cb57f2ac81966071366c741d35012a6473b1c14afa7afcb6976732ffa` |
| Expired holder console | `c2d37a2744fedbefc9000ab62c0e5a8cb21825fb53a3704dd0723eb9909ce90d` |
| Unexpired controls | `044b00bf57953a509574194be1478121d0a66f656b2728d86ec14acc56aff187` |

## Check Linux zeroout and discard admission

Run `--linux-zeroout --blocks 2 --member-mib 192` without `--rxe-root` or
other scenarios. The deployed writer uses Linux ublk to write and verify
three nonzero, adjacent 4 KiB blocks. The kernel advertises zeroout but no
discard. `BLKDISCARD` must return `EOPNOTSUPP` and preserve all three
blocks. `BLKZEROOUT` must complete a native Linux write-zeroes request
and change only the middle block. The test uses the guest kernel's
`block_rq_complete` tracepoint to distinguish that request from an ordinary
write of zero-filled data.

The controller cuts all three voter VMs after readback and before the
writer drains or issues another flush. It reopens the original voter
media and journals. The old writer checks the exact three blocks and
returns its grant; a different enrolled writer opens the volume and
checks all three again. The fixture checks Linux ioctl and committed data
behavior. It does not test physical power loss or storage reclamation.

## Qualify one package across the matrix

On the pinned source revision, build `nix build -L .#packages.x86_64-linux.default`.
Use the resulting `result/bin/tidefsctl` on the Linux validation host, with
its runtime dependencies available. Keep the revision and the executable
checksum fixed. Pass the same CLI, kernel, BusyBox, ublk module and
`--rxe-root` to every run, using a fresh output directory for each row.

| Case | Additional flags |
| --- | --- |
| Full restart | None (1,024 blocks and 1,536 MiB members) |
| First reader acquisition reply lost on every original voter | `--blocks 2 --member-mib 192 --reader-acquire-cut` |
| Elected voter loss with a live reader | `--blocks 8 --member-mib 192 --leader-cut` |
| Elected voter loss between direct writes | `--blocks 2 --member-mib 192 --writer-leader-cut` |
| Direct read refusal and recovery across minority | `--blocks 2 --member-mib 192 --minority-read` |
| Direct write in minority | `--blocks 1 --member-mib 192 --minority-write` |
| Linux zeroout and discard refusal across voter restart | `--blocks 2 --member-mib 192 --linux-zeroout` (omit `--rxe-root`) |
| Warm read and control-route recovery | `--blocks 8 --member-mib 192 --warm-minority-read --reader-control-cut` |
| Warm read and fresh voter recheck | `--blocks 8 --member-mib 192 --warm-minority-read --read-probe-cut` |
| RXE partition and queued withdrawal | `--blocks 8 --member-mib 192 --rxe-cut --withdraw` |
| Recall of both RXE readers | `--blocks 8 --member-mib 192 --handoff` |
| Live writer recalled with a retained opener | `--blocks 2 --member-mib 192 --writer-handoff` |
| Writer VM cut with a held grant, then all voters reopened | `--blocks 2 --member-mib 192 --writer-machine-cut` |
| Retained Linux opener | `--blocks 8 --member-mib 192 --failed-drain` |
| Lost issuance reply | `--blocks 8 --member-mib 192 --issue-cut` |
| Lost drained return replies | `--blocks 8 --member-mib 192 --return-cut` |
| Complete interrupted write route pass | `--blocks 2 --member-mib 192 --write-route-cut` |
| Lost write reply | `--blocks 2 --member-mib 192 --write-cut` |
| Leader kernel cut before write reply delivery | `--blocks 2 --member-mib 192 --write-cut --write-leader-cut` |

Run the cases serially. Keep each exit status and console, including any
failure before the scheduled cut. A passing rerun does not explain an
earlier healthy failure. Neither this matrix nor the software RXE transport
qualifies the matched OpenZFS gate or physical RNICs.

## Compare durable writes against an OpenZFS zvol

Use a disposable Linux `7.0.0-44-generic` VM with CPUs 0–5 available,
an ext4 scratch directory with at least 6 GiB free, and no existing ublk
devices or imported ZFS pools. Install Bash, a C compiler, Python 3,
OpenSSL, util-linux and OpenZFS (including `zvol_id`). The recorded baseline
used OpenZFS userspace 2.2.2 and kernel module 2.4.1. Do not run this test
concurrently with the fault matrix or another load in the VM.

Pass the same installed CLI, its SHA-256, and the full source commit used
for the fault matrix. Choose a new, short output path below the ext4
scratch directory. On the disposable VM, run:

```sh
sudo install -d /run/tidefs/import
sudo validation/clustered-ublk-cut/matched-zvol.sh \
  "$INSTALLED_CLI" "$CLI_SHA256" "$SOURCE_REV" /var/tmp/tidefs-zvol-check
```

The runner alternates three 64 MiB zvols with three fresh canonical TideFS
ublk volumes. Both use three 768 MiB ext4-backed member files on the same
host. TideFS uses three authenticated loopback voters; OpenZFS uses a
local three-way mirror, not a distributed reference. Each trial writes
1,024 distinct, shuffled 4 KiB blocks at queue depth one with `O_DIRECT`
and `O_DSYNC`, times the final `fdatasync`, then verifies all 1,024 blocks.
Keep the six `stats` files, the reported medians and the output logs.
Compare median throughput and median p95 against the repository's
[performance gate](../../docs/TEST_SIGNAL_POLICY.md#performance-acceptance).
The runner retains private test state on failure; do not publish keys or
member files.

## Compare quorum reads against an OpenZFS zvol

Run this comparison before extending the quorum reader to another carrier.
Use the same quiet Linux KVM host, kernel and guest limits for both arms.
Use a fresh output directory for each run. Prepare the RXE tree for the
recovery fixture as above. For OpenZFS, provide a minimal guest root with
static BusyBox (`/bin/sh`), `/bin/modprobe`, matching ZFS modules and indexes
under `/lib/modules`, and `/sbin/zpool` and `/sbin/zfs` with their runtime
libraries. No ZFS installation or Pool import on the host is needed.

```sh
cc -std=c11 -O2 -Wall -Wextra -Werror -pthread -static \
  validation/clustered-ublk-cut/consumer.c -o "$scratch/consumer"

python3 validation/clustered-ublk-cut/run.py "$cli" "$kernel" \
  "$busybox" "$ublk_module" "$scratch/tide1" --rxe-root "$rxe_root" \
  --member-mib 192 --blocks 32 --measure-read

bash validation/clustered-ublk-cut/matched-read-zvol.sh "$kernel" \
  "$zfs_root" "$scratch/consumer" 32 "$scratch/zfs1"
```

Alternate the order across three pairs. Each arm uses the same direct 4 KiB
reads at queue depth one and verifies every byte before reporting a sample:
32 consecutive populated blocks on the first guest open, then 64 reads cycling
over eight blocks after one warm-up pass. `CUT-READ-TIME` reports phase, sample
count, elapsed nanoseconds including verification, and nearest-rank p95 syscall
nanoseconds. Compare median throughput and median p95 separately for each phase
against the [performance gate](../../docs/TEST_SIGNAL_POLICY.md#performance-acceptance).

TideFS retains its three voters, separate frame source, and software RoCEv2
transport. OpenZFS uses a local three-way mirror on separate virtio-blk member
images, not a distributed quorum. Neither arm times provisioning or boot. This
compares guest-visible costs; it does not isolate a protocol component or
measure an FPGA. Keep the timing and return logs private if they contain
deployment state; do not share test keys or member images.

## Verify the disposable device tier after a RAM miss

Use `experiment/clustered-peer-disk` at `tidefs/tidefs@d82c6e308` with
`--rxe-root PATH --blocks 2 --member-mib 192 --warm-minority-read`.
Run `--peer-disk control`, `--peer-disk disk`, and `--peer-disk disk-only`
in fresh output directories. All three use a separate virtio-blk ext4
image on the reader VM. Only the two device-tier arms enable the optional
anonymous 64 KiB cache file. The disk-only arm disables RAM retention.
The tested Linux kernel was `7.0.0-44-generic`; the optimized CLI SHA-256
was `3bc3cdfc1642bf516c2736be121584afe480047de4848db1917982185473ed97`.

The fixture checks every byte with direct Linux ublk reads on the same
disk sequence. It counts sectors read from the separate cache device,
RXE frame demands, and fresh voter responses. The RAM hit reads zero
cache sectors and sends no peer demand. When alternating two blocks
exceeds the two-frame RAM limit, the control sends two peer demands per
read; a device hit reads 16 sectors and sends none. Zeroing both cached
frames forces the two original peer demands. After another RAM eviction,
the refilled device copy again serves exact bytes with no peer demand.
Cutting the two non-source voters then returns Linux `EIO` without
changing the destination buffer, including in the disk-only arm.

| Arm | Summary log SHA-256 |
| --- | --- |
| RAM and peer control | `80de80e6d1d1e1d2fb8b5b9ce54d32e5aa0e05e184a21d317c4b9f0854b7dc95` |
| RAM, device and peer | `97e99e1ff0b16fae456c9721177b82b468323a93e3ade1e81510e722554bab46` |
| Device and peer without RAM retention | `9333e998a14cff8e8d6e379e4bc06b94a69579ea593fed396de2f2ec30b1ca3f` |

The cluster-delegation Rocq audit passed, including the requirement for
an exact witness before any cache route. This experiment bounds one
attachment's cache file. It does not qualify aggregate device or cluster
limits, physical NVMe, cache reuse after reattach, or performance against
kernel RBD. The runtime has not been merged.

## Verify project and group quotas for the device tier

Use `experiment/clustered-peer-disk-quota` at `tidefs/tidefs@8b0c14f93`
with the same two-block warm-minority setup as the previous experiment.
For modular quota support, pass `--tier-quota-modules PATH` containing
matching uncompressed `quota_tree.ko` and `quota_v2.ko`. The fixture
formats a separate virtio-blk device with ext4 project and group quotas.
The tested Linux kernel was `7.0.0-44-generic`; the optimized CLI SHA-256
was `a6b2f3ee6b466bc382351a2c63cb5a663d6ad59c6e33c07457473f9c48b83938`.

| `--peer-disk` arm | Result | Summary log SHA-256 |
| --- | --- | --- |
| `isolated` | A neighboring project is full. The reader reserves its 64 KiB; the two projects end at 72 KiB each under the shared 144 KiB hard group limit. | `58edc15b70810c16532e7b909902014fcf87d68e137f692fa99d070d0a579668` |
| `group-full` | The other project fills the shared 80 KiB group. Ext4 refuses the reader's allocation despite project headroom. | `4ca8016ea4f71a476a40e300217db3a5a3ac87977f012cd9c066066a5f471733` |
| `project-full` | Ext4 refuses the allocation when the reader's project is full even though the group has room. | `4cc40fc0e4d4e9443eed3597e1eb8eb08775d461205f30adf0b8414b339983b4` |
| `wrong-owner` | A marker for another Pool bypasses disk without changing either charge. | `4e485b527244c90c45a0d19de46b9e1f8a322281093066f6fa276b35a2be683b` |
| `disk` | RAM hits perform no device I/O; verified disk hits skip RXE, and corrupted disk frames fall back to RXE. | `a3617b888f39322d291a2467658379168787961a52bea9233a0a4794c29c431e` |

Refused allocations leave quota usage unchanged; the reader still serves
exact bytes through the original peer route. Every arm requires fresh
voter responses and checks Linux `EIO` without publishing bytes after
quorum loss. The neighboring project's pressure comes from a fixture
file, not a second clustered attachment. The live-pack Rocq audit and
the local `quota-owner` and `layered` ublk regressions also passed.
This test does not qualify live quota reconfiguration, physical NVMe,
limits across filesystems or nodes, or performance against kernel RBD.

## Share node disk pages with a local pack

Use `experiment/shared-node-disk` at `tidefs/tidefs@9121f4768` with the
same two-block warm-minority setup and quota modules as the previous
experiment. Both consumers run on the reader VM. The local canonical
ublk volume retains a verified 12 KiB pack on one ext4 device. The
clustered ublk reader uses an anonymous 64 KiB extent on another. Both
reserve pages from the same `/run/tidefs/cache-pack-pages` inode and each
still has to satisfy its own filesystem's project and group quotas.
The tested Linux kernel was `7.0.0-44-generic`; the optimized CLI SHA-256
was `cefe75fc12276e1238dc708aa05146328087aba6ed6387e0cf17133fd9a5a044`.

| `--peer-disk` arm | Result | Summary log SHA-256 |
| --- | --- | --- |
| `node-full` | At 16 pages, the local pack's three-page range prevents a 16-page reservation. The reader incurs no disk charge and serves exact data over RXE. | `58c6e850ecaf917a12c5b2cd094532691db47c3ecc5adffcd8469d21a8784e98` |
| `node-room` | At 32 pages, locks cover pages 0–2 and 3–18. Draining the local pack leaves the peer's range held and still prevents a policy resize. | `f62e09ca4d011df94d101c63ba1fc167831d6434142212599f4c2349de131caa` |
| `node-drain` | The peer extent closes, disk charges return to baseline, the last page range disappears, and the policy can be resized. The source and reader both return their grants through quorum. | `553fd4aa1fa459927398dadc4cec58770549926d35ae2f198d37f8f3c4ee7897` |
| `node-absent` | With no node policy, the reader bypasses disk and serves exact bytes over RXE. | `2e39af336097147ed030609f37287ca457df3db1446d0847962a1e9a1c578330` |
| `group-full` | Disk quota still refuses allocation with node pages available. | `a91470dc5536755e7b005b6dfa9668e298e88c88ebc4d0737978a4d32906153e` |

The minority arms still return Linux `EIO` without publishing bytes. The
Rocq audit checked that the sum of the two owners' disjoint ranges cannot
exceed the policy. This is a node limit on logical pages held by
participating owners sharing one `/run`, not an aggregate accounting of
all physical disk blocks or a cluster-wide limit. Physical NVMe and
competitive performance remain unqualified.

## Measure device hits after RAM misses

Use `experiment/peer-disk-timing` at `tidefs/tidefs@19d66347e`. With the
same CLI, kernel and two-block setup as the shared node trial, alternate
`--peer-disk control` and `--peer-disk disk` in fresh output directories
in the order control/disk, disk/control, control/disk. Use
`--peer-disk-timing repeat-first` for pairs one and three and
`--peer-disk-timing alternate-first` for pair two.

Each run verifies 192 timed 4 KiB `O_DIRECT` reads at queue depth one:
three batches of 32 repeated reads and three batches of 32 alternating
reads. Both schedules start after an exact read of the second block and
end on that same block. Each p95 is the 31st of 32 syscall latencies.
The table takes medians across batches within a run, then across runs.
Batch throughput includes the byte checks but not the report itself.

| Read schedule | Control p95 | Device tier p95 | Control reads/s | Device tier reads/s |
| --- | ---: | ---: | ---: | ---: |
| Repeated: RAM hit in both arms | 10.010 ms | 8.192 ms | 131.340 | 151.021 |
| Alternating: RAM miss in both arms | 93.404 ms | 10.636 ms | 11.718 | 121.848 |

Every repeated batch used no cache-device sectors and sent no peer
demands. Every alternating control batch sent 64 demands; every device
batch read 512 sectors and sent none. Fresh voter replies remained visible
in all batches. All six readers later refused without publishing bytes
when only one voter remained.

Run-to-run spread, measured as the range divided by the median, exceeded
5% for all four pairs of latency and rate metrics. Guest steal ranged
from 0 to 3.704%. The alternating improvement appeared in every pair,
but the trial does not qualify repeated-read latency parity. It measures
a small primed working set on virtio-blk, not physical NVMe, cold-fill
payback, or performance against kernel RBD. The fixture changed; the
runtime did not.

| Run | Summary log SHA-256 |
| --- | --- |
| 1: control | `fe258374e9d88310fe3840316729a7709076b3384063d59e90c9de4c478e42d4` |
| 2: device | `1ba12183497f891b4f28284d434e9f4c7ea0427dc617455678e93c6ad14c0a4d` |
| 3: device | `36d1b84c82099772a044041c55f879e7eb0c42d8bc0321253ea43c639cf85878` |
| 4: control | `b6079be052ddf5bbb1d865754eb7a27d72da607fb07bfe84e853886ed362b1e9` |
| 5: control | `48b07d47715a6d2e7fdba037235ddd85d420ba9db43fd70df5f3e3494f9b9c0e` |
| 6: device | `949fe1703773a302172032ecd4cca08edc332cbc4122eb5f3636bf96a76c716c` |

## Order disk credit with the read grant

Use `experiment/clustered-disk-credit` at `tidefs/tidefs@9c2a751d9`.
Run `--cluster-disk-credit return` and `--cluster-disk-credit loss` with
`--rxe-root`, `--blocks 3`, and the matching quota modules. The deployment
configures `--peer-disk-slots 1` and `--peer-cache-slots 0` for one canonical
volume. Each disk allowance covers one 64 KiB disposable extent. The reader
host's page policy and ext4 project and group quotas have room for two extents.

The first reader allocates an extent and serves a verified direct read with
16 cache-device sectors and no RXE payload. A concurrent reader allocates
nothing: its repeated reads are exact over RXE, with no cache-device sectors.
The already admitted contender stays on RXE even after the first reader exits.

| First reader exit | Quorum grants after voter restart | Next reader's repeated direct read | Writer after surviving readers return |
| --- | --- | --- | --- |
| Exact committed return | None | 16 cache-device sectors, no RXE payload | Writes and reads exact bytes |
| SIGKILL, no return | Original grant 4 | No cache-device sectors; RXE carries exact bytes | Refused by the original grant |

Both exits return local disk usage to the original baseline. The loss of the
anonymous extent is not proof of a committed return. Both runs cut all three
voter kernels, reopen a majority on the original journals, and check the
quorum-reported grant set before admitting the next reader. The actors are
separate grant holders on one reader node; the trial does not cover readers
on separate nodes, voter membership replacement, live budget changes,
clustered filesystem caches, physical NVMe, or competitive performance.

The full cluster-delegation Rocq audit passed. The focused Rust tests checked
independent RAM and disk decisions, retry and replay of the exact acquisition
intent, and authenticated journal binding. The installed CLI came from
`tidefs/tidefs@88dcf2df1`; the carrier fixture ran at `tidefs/tidefs@7eedc9c27`.

| Artifact | SHA-256 |
| --- | --- |
| Optimized Linux CLI | `9e74ad26c6b393e148b4747a519d75c0a16c0a68651e2de49cd49376ecfcdcc2` |
| Clean-return summary | `a0da309a4b5152843ffaa1e00c0a9c3f1685749cf9d5786c4112bbe131bb2b05` |
| SIGKILL summary | `e5e38852abb99bede4c445955943587bec2ad5eb033bccaf6ddedba5c7c67125` |
| Rocq audit | `b0682dd8dfe272169841a8b25b499d1bb5953556b98f47c9380f1e911ac222e9` |
| Focused Linux tests | `11ff7e43f45a0cbaf650a383040968083694804168a622ef3473ddc3366825d4` |

## Share ordered disk credit across reader nodes

Use `experiment/off-node-disk-credit` at `tidefs/tidefs@9da0f92ab` with the
same CLI as the preceding replay trial. Run `--off-node-disk-credit 1` and
`--off-node-disk-credit 2` with `--rxe-root`, `--blocks 3`, and the matching
quota modules. The deployment disables RAM retention and gives the same
authenticated dataset one or two 64 KiB disk allowances. Each reader has
its own Linux kernel, virtio-blk device, ext4 project and group quotas,
and 32-page node policy. Each guest can independently hold an extent.

| Cluster allowances | First reader's repeated 4 KiB read | Concurrent reader's repeated 4 KiB read |
| --- | --- | --- |
| One | 16 device sectors, no RXE payload | No device sectors, exact bytes over RXE |
| Two | 16 device sectors, no RXE payload | 16 device sectors, no RXE payload |

With one allowance, the contender stayed at its disk quota baseline and
held no node page range. With two, each guest held 16 pages in its own
policy. Cutting the independent voter kernel did not change either live
reader's route. All successful probes returned exact data and received a
fresh voter response. The existing denied reader did not change routes
when the first reader returned. A fresh grant on the second node could
then allocate, fill over RXE, and hit disk; all surviving reader and source
grants returned through quorum. Reader cleanup restored both quotas and
released the page range before poweroff.

This test uses independent guest kernels on one QA host. It does not
exercise voter membership replacement, physical NVMe, or competitive
performance. No runtime or formal model changed.

| Cluster allowances | Summary log SHA-256 |
| --- | --- |
| One | `de8aef4cd6c885ccb38993b9199c7cc7f67edcfacdecd71f50d4315609787d10` |
| Two | `02921e890358a9099a0e4ed779614dea30eb7a254bef531bb4aa29c941a62f26` |

## Remove a live clustered NVMe cache

Use `experiment/cluster-nvme-loss` at `tidefs/tidefs@79daa8b0c`. Run
`--off-node-disk-credit 1 --nvme-loss-modules DIRECTORY` with
`--rxe-root`, `--blocks 3`, `--member-mib 192`, and matching quota modules.
The Linux `7.0.0-44-generic` guest needs the extracted `hkdf.ko`,
`nvme-auth.ko`, `nvme-keyring.ko`, `nvme-core.ko`, and `nvme.ko` in
`DIRECTORY`. Omit `--nvme-loss-modules` for the virtio-blk control.

The previous disk-credit CLI bypassed the guest's PCIe NVMe namespace
because the kernel exposes its driver on the device that owns the
controller, not on the controller itself. The candidate checks the
controller transport, backing bus, and driver. It does not change the
node reservation, ext4 quota, or ordered cluster allowance.

The owner first read exact bytes over RXE, then read the same block from
NVMe (16 device sectors, no RXE payload). After Linux removed the
controller, the same ublk attachment served three verified reads over
RXE. It rejected both previously populated disk frames and retained its
node page range until return. A second reader with space on its own
node received no disk allowance, including after a voter kernel cut.
That reader stayed on RXE. After both readers returned, a fresh grant
filled a disk extent over RXE and then hit disk. The virtio-blk control
also passed, and the Rocq audit checked that loss of cache media does
not alter the ordered credit model.

The removed controller was emulated. This test does not qualify
physical NVMe, NVMe over Fabrics, or competitive performance. The
admission correction remains on the experimental branch.

| Artifact | SHA-256 |
| --- | --- |
| Candidate CLI | `ece7362a258f2fcec268197d046f215a868be12d307aad69b91c29adb2af6dae` |
| NVMe removal summary | `5a2bffad645c58c190382c4bc71a4ae3497e3ca7c4746a9ae5fc91e7406fe31d` |
| Virtio-blk control summary | `d3da8ab5923707585fb88df4dce29cf16db11018edd097dc26e8e98772a8aa7f` |
| Rocq audit | `b0682dd8dfe272169841a8b25b499d1bb5953556b98f47c9380f1e911ac222e9` |

## Isolate dataset disk credits on one node

Use `experiment/distinct-dataset-disk` at `tidefs/tidefs@ba202cd19` and
reuse the CLI from the disk-credit replay trial. Run both
`--distinct-disk-pages 32` and `--distinct-disk-pages 16` with
`--rxe-root`, `--blocks 3`, `--member-mib 192`, and matching quota modules.

Two separately seeded pools with distinct dataset IDs each have three
voters, one ordered 64 KiB disk allowance, and no RAM retention. The two
read-only ublk devices coexist on one Linux `7.0.0-44-generic` guest.
They share one ext4 device and node page policy. Each dataset has its own
hard 72 KiB project limit; the shared group limit is 144 KiB. Payloads
differ between datasets at the same offsets.

| Node budget | A after the B scan | B after its scan | Simultaneous project usage |
| --- | --- | --- | --- |
| 32 pages | Disk | Disk | 72 KiB + 72 KiB |
| 16 pages | Disk | RXE | 72 KiB + 8 KiB |

Both initial 4 KiB reads used RXE: 32 forward and two reverse datagrams,
with no reads on the cache device. Each warm disk probe read 16 device
sectors without sending RXE payload. At 16 pages, B was denied by the
node page allocator, not by its cluster allowance or project quota.
Every measured read received a voter response and verified exact bytes.
After B returned, A still hit disk. Both returns released the live page
ranges and restored project usage to 8 KiB each and group usage to
16 KiB. Both source grants also returned through quorum.

This test exercises scan-induced cache pressure and the node limit, not
concurrent throughput, physical NVMe, or competitive performance. No
runtime or formal model changed.

| Node budget | Summary log SHA-256 |
| --- | --- |
| 32 pages | `d2a05085e43442a7a3ee2052bafbeb2cb397523220d7947d7290e9058a72c358` |
| 16 pages | `a35f6b54c254a279cd638c871743d487720be98d6b20a1ae18339bea09d1dab5` |

## Preserve disk admission through voter replacement

Use `experiment/disk-credit-replacement` at `tidefs/tidefs@28977a267`
with the same CLI as the preceding disk-credit trials. Run
`--block-replace --replacement-reader --replacement-disk-credit` with
`--rxe-root`, `--blocks 2`, and matching quota modules. The deployment has
one 64 KiB disk allowance and no RAM retention.

The original reader fills its disk extent over RXE. After the source
returns its grant, quorum reports only the cached reader's grant.
Maintenance entry refuses with no hold or replacement recorded. The same
reader then returns exact bytes from disk (16 sectors, no RXE payload)
before closing its extent, releasing its page range, and returning its
grant. Quorum confirms an empty grant set before learner admission.

The replacement fixture interrupts the joint transition before final
append, restarts the voters and learner, and finishes the exact request.
The old majority cannot confirm authority. With only one original and the
promoted voter running, a fresh reader fills over RXE and then hits disk
(16 sectors, no RXE payload) under fresh voter authorization. The reader
and source return their grants through the successor quorum.

This validates the existing drain fence and fresh disk admission after a
membership change. It does not carry a live grant across replacement,
test physical NVMe, or qualify performance. The fixture changed; the
runtime and formal model did not.

| Run | Summary log SHA-256 |
| --- | --- |
| Sole cached reader blocks maintenance | `2511785473c513d2c98d6689675eb4a696028def9d754a4cea102eacde4906e3` |
| Earlier run with a live source as well | `a2a7aa1a2ffcd83d1af751aee357f87110e7a924343979eb3b692f7adad2c056` |

### Reserve node disk before ordering cluster credit

Compare full CLIs from `tidefs/tidefs@79daa8b0c` and
`experiment/cluster-disk-local-preflight` at `tidefs/tidefs@ab4894b39`.
Use the experiment's runner with `--off-node-disk-credit 1
--off-node-preflight zero-pages --blocks 3 --member-mib 192`, the matching
Linux `7.0.0-44-generic` kernel and quota modules, and `--rxe-root`. Both
readers use separate Linux kernels and ext4 disks; RAM retention is off.

The candidate reserves an empty anonymous extent against the local page
budget and filesystem quotas before asking the voters for disk credit.
A cluster refusal drops the local extent before publishing the reader.
An admitted reader binds the extent to the exact holder scope; cache hits
still require a fresh authorized read witness. This does not reclaim an
already granted allowance if its disk fails after admission.

Start the zero-page reader first. Both builds serve exact reads on that
device using RXE (32 forward and 2 reverse datagrams per probe), with no
local disk usage above baseline. The older build still takes the single
cluster allowance, so the healthy reader cannot cache. The candidate
admits the healthy reader while the zero-page reader remains live. Its
first exact read uses RXE; the repeat reads 16 disk sectors with no RXE
payload. Both readers release their local reservations and return their
grants. An additional candidate run with both nodes eligible reproduced
cluster contention, voter loss, and a fresh reader's disk admission after
the previous holder returned.

The Rocq admission lemmas passed. This is a cache admission and isolation
result, not a latency or throughput qualification.

| Artifact | SHA-256 |
| --- | --- |
| Previous CLI | `ece7362a258f2fcec268197d046f215a868be12d307aad69b91c29adb2af6dae` |
| Candidate CLI | `127f34bd305c9f5e403a70928dd3eea14d40edbe0eb20f4d15c80e2c9ff7158c` |
| Shared runner | `261e97254720dd9599b40b75d665236830b16281b348510c81df437062b3c84d` |
| Guest script | `1deebc5880c8acbe19a479dc8547e144aee48cb1d2fe9ab17ab897c198e31be6` |
| Previous zero-page run | `6709cf62c9cefa15f6042edbf3b9c5b29f14569c5f46ff6a7d37a62304085271` |
| Candidate zero-page run | `ead74754a123fb74ea293cb777e6f3102f41b8d6ba2b6edcc471ffbe29e9b6bf` |
| Candidate contention and voter-loss run | `dcac26131d974c8f4f0c3846b1520ca85953521d8f7aa50912226b5c7351eb05` |

### Release local pages after live cache removal

Compare full CLIs from `tidefs/tidefs@ab4894b39` and
`experiment/cluster-disk-local-drain` at `tidefs/tidefs@10d5d6a25`. Use
the experiment's runner with `--off-node-disk-credit 1 --blocks 3
--member-mib 192 --nvme-loss-modules "$nvme_modules" --nvme-local-drain reuse`,
the matching Linux `7.0.0-44-generic` kernel and quota modules, and `--rxe-root`.
The owner uses a guest PCIe NVMe controller; the off-node contender uses
virtio-blk. Both use ext4 with quotas and no RAM retention.

The first exact read fills the disk cache over RXE. The repeat reads 16
disk sectors with no RXE payload. The fixture removes the guest cache
controller, then reads again on the same ublk device. Both builds serve
exact bytes using RXE (32 forward and 2 reverse datagrams). In the old
build, the node reservation still covers pages 0 through 15. In the
candidate, the first disk `EIO` closes the disposable extent. An
independent process takes and releases the same OFD lock range while the
original reader is still live. The fixture checks the original device's
`diskseq` and fresh voter traffic on subsequent reads.

The off-node reader cannot use the sole cluster allowance while the
original grant is live, including after a voter stops. After the reader
returns the grant, a fresh attachment can fill and hit its own disk
cache. A healthy-disk control run also passed. The Rocq checks cover
local release, unchanged ordered credit, and the publication gate.

This test exercises terminal read `EIO` on an emulated controller. It does
not qualify physical NVMe, write-side device errors, early return of
cluster credit, or performance.

| Artifact | SHA-256 |
| --- | --- |
| Previous CLI | `127f34bd305c9f5e403a70928dd3eea14d40edbe0eb20f4d15c80e2c9ff7158c` |
| Candidate CLI | `b9d3f8e9a85806c607272a1b989978cb478124b829596fa977c8bced58d02949` |
| Shared runner | `83279634b3cc19b9f7e4e7f90d65674e8941f7aec6a9412a23ab6f7e04d2c606` |
| Guest script | `ce72763222018911a7fd96635b941eb346bcdcc05be586782165b9a62dc46fb2` |
| Guest consumer source | `27fd6afb1ce18d7499b4d236a537e95ad112f82ccb7308293c63f64b36e44d24` |
| Previous removal run | `61b9673b10868565642209e5a35845e5db5175799d2f14398590e887431b94cf` |
| Candidate removal run | `1a2a782adf9b872d40f20e70622bc78830c92bada44b7ad829331f957ac9e1a7` |
| Candidate healthy control | `6de27cd1d5cfb5ecdcd287861644433ebc108f2dc397d0c4ee34aca0868c7f50` |

### Retain two conflicting blocks in one disk extent

Compare full CLIs from `tidefs/tidefs@10d5d6a25` and
`experiment/cluster-disk-two-way` at `tidefs/tidefs@1acfe8f89`. Use the
experiment's runner on Linux `7.0.0-44-generic` with `--blocks 9
--member-mib 192 --off-node-disk-credit 1 --disk-stride direct` for the
previous CLI and `--disk-stride two-way` for the candidate. Use `--rxe-root`
and the matching quota modules. The reader uses a virtio-blk ext4 tier
with quotas and no RAM retention.

The fixture alternates exact 4 KiB reads of two seeded blocks eight blocks
apart. Their canonical fragment ordinals differ by 16, so direct mapping
uses the same two slots for both blocks. The candidate uses eight sets
with two ways per set and evicts the least recently used way. Ordinal tags
only select which sector to read: a hit still verifies the complete sector
against the exact reference from a fresh read witness.

Both builds held the same 64 KiB extent, with node pages 0 through 15
reserved and the same ext4 quota charges. The direct-mapped build needed
RXE payload for all ten block reads, including 18 rejected frame reads
caused by conflicts. The candidate filled four frames over RXE on the
first two reads. The remaining eight reads used 16 sectors each, with no
RXE payload. Both returned exact bytes and returned their grants. The
healthy-disk control still denied a contender while the allowance was
held and admitted a fresh contender after return, across a voter loss.

The Rocq bounds and authentication checks passed. This is a fixed-stride
routing result, not a latency or throughput qualification. The runtime
remains experimental.

| Artifact | SHA-256 |
| --- | --- |
| Direct-mapped CLI | `b9d3f8e9a85806c607272a1b989978cb478124b829596fa977c8bced58d02949` |
| Candidate CLI | `d77320ee5e690ba1debb86f60e77e27e81c7107ae3647aaba5c23acdc5340be7` |
| Shared runner | `ba0c13b4a091c4edd25e2118b8e0374a36fa3d791a66f24ae8f43e0b298b2a96` |
| Guest script | `d4c0f3ad411b4770dd34ac9b74d6099acca22f29558d87d14ecbed104b413e8f` |
| Direct-mapped stride log | `eaf9085041d05b1d9a721c345ae2fa67e941dbd9bd9fd6a7a30509b3c679293a` |
| Two-way stride log | `d4c42175c627e11e21f7ce2a6407a77726e6ce4ba1c4c76965e7fe03ccbdeb91` |
| Candidate healthy control | `9abb0877be3108eba785845256a312f2f6eb6363fb72b34e7356b1ad64c512cd` |

### Surrender disk credit without detaching the reader

The prototype at `tidefs/tidefs@0790a0d81` orders a one-way disk surrender
for the enrolled reader and exact grant serial. The local sink closes
its failed extent before proposing surrender and cannot reopen it on that
grant. A lost reply leaves the same surrender pending; while the row
exists, replay returns the original committed index. A repeated acquire
cannot reissue the old disk-bearing offer. Surrender does not return the
read grant, release RAM, or authorize a read.

Use the experiment runner with Linux `7.0.0-44-generic`, matched ublk,
RXE, ext4 quota and NVMe modules, and `--blocks 3 --member-mib 192
--off-node-disk-credit 1 --nvme-local-drain reuse --nvme-loss-modules DIR
--tier-quota-modules DIR --rxe-root DIR`. Run `--live-disk-surrender held`
with the CLI from `tidefs/tidefs@10d5d6a25` and `--live-disk-surrender reuse`
with the prototype. Use separate work directories. The two reader kernels
use independent backing files; both arms disable peer RAM retention.

Both runs first denied a contender while the original reader held the
only 64 KiB cluster credit. Both removed the original reader's disposable
PCIe NVMe controller, recovered its node pages, and cut an independently
running voter. The original reader kept the same ublk disk identity and
returned exact bytes over RXE. After election, the prototype reported
committed surrender at index 15. A newly enrolled reader identity on the
second node then took the same allowance while the original stayed live:
a cold exact read used RXE, and repeated exact reads used 16 cache-device
sectors with no RXE payload. The control denied disk credit to the new
reader, which continued to return exact bytes over RXE. Each read still
required fresh voter traffic; both runs completed committed grant returns.

The delegation tests replayed the surrender across a higher term, checked
that RAM and the read grant remained active, and refused an old disk offer
and incorrect holder identities. The Rocq audit passed. The carrier run
covers a voter election, not a lost surrender reply, member replacement,
or a physical NVMe failure. No performance qualification; keep the runtime
on the experiment branch.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `b9d3f8e9a85806c607272a1b989978cb478124b829596fa977c8bced58d02949` |
| Candidate CLI | `22c77e5e15c7061fd0dbf80e7bbc8987b49798df57073dcc72e2e7437f147b4e` |
| Guest script | `cd089dcbe823104bd6ba96862340622f76b0b2d30e6177b69f15634f47335350` |
| Runner | `69a1024b8e653f9c0225e413532b228e798011b9bd45f5808898128d8159aac3` |
| Control transcript | `8f10db11560ded2152e21d783920af245cc7102725595942a95285ca51ca378a` |
| Candidate transcript | `5cdc937613829ea2489664cd266cbf5c86d59691e8279d9b8e40a1655f0592f6` |
| Delegation tests | `8b68d7abe621e9cbb4b218909f11c6ba8f463221ff72d53d4bf2a06b33169b12` |
| Rocq audit | `b0682dd8dfe272169841a8b25b499d1bb5953556b98f47c9380f1e911ac222e9` |

### Recover a lost disk surrender reply

Use `tidefs/tidefs@bb1152d99` and the [disk surrender fixture](#surrender-disk-credit-without-detaching-the-reader).
Build the full CLI with the additional `tidefs-pool-log/fixture-disk-surrender-reply`
feature. Use `--live-disk-surrender lost` to suppress the first response
after the voter applies the surrender, before it sends the reply. Run
`--live-disk-surrender reuse` as a no-fault control with the same binary.
The hook is absent from ordinary builds and does not change the decision.

1. The original Linux ublk reader lost its disposable PCIe NVMe cache
   controller, closed its extent, and read exact bytes over RXE. Voter 1
   applied surrender for grant 4 at index 13 but sent no reply. The same
   reader still reported no receipt. The runner cut voter 1; voter 2 then
   confirmed a fresh majority.
2. A reader on a second kernel filled and hit the only 64 KiB cache extent
   before the original reader retried. Its warm read consumed 16 cache
   sectors and no RXE payload. The original reader still had no receipt.
3. A subsequent read on the original ublk device drove the retry. Voter 2
   replayed the same grant and index without a new surrender. A third
   reader with local quota and free pages was denied disk credit and read
   exact bytes over RXE while the second continued hitting disk. The
   original device identity stayed unchanged, and all three readers and
   their sources returned their grants.

The no-fault control and cluster-delegation Rocq audit also passed. This
covers committed reply loss and election in the Linux carrier, not voter
replacement, mixed-version deployment, physical NVMe, or performance.

| Artifact | SHA-256 |
| --- | --- |
| Fixture CLI | `72de821b9d22a6866aff9ea8d9d132ae35f95d987529d42b64da53f2c102d5df` |
| Reply-loss transcript | `33b7803487e5d2ee481c76596b9bf95acfc6d6987e9ef062f9f45000bed7220a` |
| No-fault transcript | `677afaca3b1a8e06957d851ef4133f1f6419ddda5ea605569f3b88fd7461a403` |
| Guest script | `5406f7413e466ac346b83e9209e5c5a8d2eff84868014d27ffab356d3e4c0d06` |
| Runner | `4db39057d2a23239804929d3fb3c5bd79eafe920372b640f93d6efde94444831` |
| Rocq audit | `b0682dd8dfe272169841a8b25b499d1bb5953556b98f47c9380f1e911ac222e9` |

### Disk surrender enrollment compatibility

Use `experiment/disk-surrender-fence` at `tidefs/tidefs@014576b6a`
and the [disk surrender fixture](#surrender-disk-credit-without-detaching-the-reader).
Pass `--legacy-surrender-cli` with the full pre-surrender CLI from
`tidefs/tidefs@10d5d6a25`. The new deployment has to opt in at enrollment
with `--disk-surrender` and a positive disk slot limit. Without that option,
the voter domain and `TIDERA01` journal format are unchanged. The enabled
form binds the option to the authenticated voter domain and uses `TIDERA02`.
Neither form can reopen the other's journal.

- **Legacy enrollment (`--live-disk-surrender held`):** After NVMe loss,
  the original ublk reader stayed attached and served exact bytes over
  RXE while keeping its cluster credit. An actual older voter reopened
  the same journal alongside newer voters, supplied exact peer bytes to
  another reader, and returned its grant. The contender could not take
  the still-charged credit.
- **Opted-in enrollment (`--live-disk-surrender reuse`):** A new leader
  committed surrender at index 15. The older binary refused the new
  deployment schema. With only the option removed from the deployment,
  both binaries refused to reopen the enabled journal. Each refused boot
  preserved the image, entries, and member bytes. A new voter with the
  original deployment reopened the journal and supplied the contender's
  cold read. The contender then hit the only 64 KiB disk extent, with
  16 disk sectors and no RXE payload on each warm read. Both readers
  served exact bytes and returned their grants.

The Linux journal tests and cluster-delegation Rocq audit passed. These
runs cover legacy interoperability and local startup fencing. They do
not test an incompatible voter already running with an independent
legacy journal, conversion of an existing enrollment, member replacement,
or performance.

| Artifact | SHA-256 |
| --- | --- |
| Candidate full CLI | `9e5368dd1ad9313bd4516b21ddd5055685444df6efd4542c9ac11489df4b86d5` |
| Pre-surrender full CLI | `b9d3f8e9a85806c607272a1b989978cb478124b829596fa977c8bced58d02949` |
| Mixed legacy enrollment transcript | `8e036026bb46805623550cf3fa4ebc0e7d146405e9510cc5def264876a842b6f` |
| Enabled enrollment transcript | `417132900d62f8439bf252dece39f7e030cc26c5e72b7c2ecbcbfd13aa51f275` |
| Linux journal test log | `ea28dccca04d98914385ab76efbc08285052a3074bfb1d16b8218c352eb72755` |
| Rocq audit | `6a48773a992dddc5f8ca02828030106c65cdb2e53d1cb48bb8899a379549a5af` |

### Installed ublk write reply loss without RXE

VM102 installed the [`15d55f849` QA bundle](../offline-transfer/README.md#installed-fuse-writeback-remount-and-rename-on-15d55f849)
in an empty disconnected store and verified all 42 closure paths. Both
rows used its CLI and Linux `7.3.8` with built-in ublk, and ran with
`--blocks 2 --member-mib 192 --accel kvm --write-cut`. The second row
added `--write-leader-cut`. The only fixture code change removed the
RXE prerequisite for that flag; the old fixture refused this combination
before any guest booted, and the updated fixture still refuses
`--write-leader-cut` without `--write-cut`.

| Fault | Withheld write reply payload packets | Write submissions | Receipt queries | Result |
| --- | ---: | ---: | ---: | --- |
| Reply lost, leader retained | 8 | 2 | 1 | Pass |
| Reply withheld, leader kernel cut | 1 | 2 | 1, to a surviving voter | Pass |

Each row observed nine distinct Linux boots and the same journal IDs on
restart. The original writer flushed and read both blocks before returning
its grant. A lone voter did not admit another writer, and the fresh ublk
writer read both exact blocks and returned after quorum was restored. The
caller did not issue another write to settle the missing reply. This is
same-host evidence, not independent-node fencing, physical power loss,
or a qualification of the RXE read route.

| VM102 artifact | SHA-256 |
| --- | --- |
| Fixture `run.py` used for both rows | `1d0fbd9e16c1dc9ad22f865ef1196484ce1806cae4081e9234ea82e23f858732` |
| Installed evidence (43 entries) | `c64a49fb022c02c01d17d4451ae11ffff24d55c14b1cdae356ba9775708250a1` |
