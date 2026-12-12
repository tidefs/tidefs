# Reserve a raw member tail for dataset intent logs

The Store prototype excludes a fixed tail interval from ordinary append
and replay. The full member capacity still locates the backup Pool label.
The prototype does not format Pools, allocate dataset logs, or change
`fsync`. It stays off `master`.

## Boundary and compatibility

The experimental v3 raw Store header binds the Pool and member IDs, the
start of the reservation, and the end immediately before the backup label.
It checksums those fields together. The Store rejects unaligned bounds,
a reservation too small for two sectors, a reservation that leaves too
little ordinary data space, and an image whose size no longer matches
its header. A bound Store takes its ordinary-data limit from this header.
It passes the same limit to raw span recovery, record reads, and append
admission. Merely labelling a range as reserved would not do this: those
paths used the member size independently of the discovery label.

The existing v2 decoder rejects this header version. Kernel-native
ordinary admission still uses that decoder. The prototype also refuses
v3 in the unbound Store opener and the legacy bootstrap path. No operator
command creates or upgrades a member to v3.

## Linux evidence

A disposable file-backed member accepted an ordinary record ending one
record header before the reservation. The terminating header fit exactly.
Increasing the payload by one byte returned `NoSpace`. A read-only reopen
read the exact ordinary record and left the full reserved interval
byte-identical. Additional tests refused damaged header fields, invalid
geometry, and an image resized after the reservation was written. All
79 tests in the raw block-device Store group passed, including existing
v2 replay and checkpoint tests. A small Rocq model checks interval
separation, dependence on fixed capacity, and refusal by the old version
predicate. It does not prove that every consumer uses the boundary.

### Pool CLI and checkpoint relocation

On a disposable 128 MiB member, the fixture created and synced a file
through the older CLI, exported the pool, and reserved a blank 2 MiB tail.
It changed the Store header and filled the reservation with a sentinel.
Both discovery labels retained the old format. The older CLI refused both
read-only and writable imports at the Store version check, without
changing the member's SHA-256. The experimental CLI read the exact
predecessor, synced a replacement, and reopened the replacement
byte-exact. Read-only import and export left the full image unchanged.
The writable run left the entire reserved region intact.

A separate Store test retired records around a live record and ran
raw checkpoint relocation with staging near the ordinary-data limit. The new
checkpoint selected the relocated record and let an append reuse its old
range. In the fault arm, corruption of the staged copy prevented
selection and read-only reopen recovered the predecessor. Both arms
left a 12 MiB reserved tail byte-identical. All 43 related checkpoint
regression tests passed.

### Feature-label gate

The next prototype restricts admission through Pool import to the
mounted filesystem on a singleton. The opened member must have two valid
labels bearing the incompatible feature bit. Their geometry and member
identity must agree with the v3 Store header. The Store rechecks these
conditions before following raw replay ranges. Ordinary label activation
can advance state or transaction counters on one copy; those counters
are not geometry authority.

The Linux CLI refused six incomplete images for both read-only and
writable import: a v3 header alone, both feature labels with a v2 header,
a backup feature label with a v2 header, a v3 header with only the primary
or only the backup feature label, and a v3 header with a corrupt backup
label. Every refusal left the whole image unchanged. The older CLI
refused the complete layout on the unsupported feature bit. The
experimental CLI accepted the complete layout and recovered the exact
synced update without changing the reserved bytes. The run also passed
80 raw Store tests and 135 Pool importer tests. The Rocq model checks the
admission predicate; it does not model persistence order or tearing.

### Export and maintenance

The generic `Pool::export` path now uses the labels on the retained
member. It preserves the physical capacity, the reservation bit, and
both copies' layout instead of deriving them from the ordinary Store
limit. On the disposable image, a read-only reopen after that export
recovered the exact synced file and the reserved bytes stayed intact.

The mounted CLI refused member offline, online, remove, and replace
without changing the member image or writing to the replacement
candidate. After export, both offline destroy modes refused without
changing the image. The run passed 29 export tests, three reserved
geometry tests, and all 135 Pool importer tests. The experiment also
disables discard through the Pool for this layout; this run did not
exercise hardware discard.

### Dataset extent bindings

The Pool owner publishes intent extent bindings through the existing
canonical root. Each binding names a dataset ID, its catalog creation
transaction, the admitted member ID, and a range relative to the
reservation. The version 4 root carries the extent table; the native
wire decoder still refuses that version. A bound filesystem cannot be
destroyed until the owner can retire its log safely.

On disposable Linux media, the mounted CLI created the test filesystems.
A private fixture selected two adjacent extents through the Pool runtime
and recovered both bindings on cold reopen. Overlap, misalignment,
capacity overflow, a stale dataset birth, and removal of a bound dataset
all failed without changing the image. Renaming a bound filesystem kept
its binding. The CLI then created a new filesystem under the old name;
a second cold reopen found its new identity and no inherited extent.
The reserved bytes remained unchanged. The Pool runtime suite passed
111 tests; the harness ran its binding fixture separately.

### Bounded extent transfers

The Pool runtime checks the selected dataset birth and checks the requested
range against its extent. The Store separately checks the retained member
and the raw arena. This transfer path is limited to file-backed members.
It does not hand the caller a file descriptor or reopen the member by path.

On disposable Linux media, two writes on either side of the extent boundary
changed only their intended sectors. Replacing the path during the test
left the replacement file untouched. Both sectors reopened with the exact
bytes, and crossing the boundary or supplying a stale birth caused no
write. Read-only reopen refused writes.

The fixture injected a short positioned write and a failed data sync. In
both cases, the Pool refused a second transfer and a canonical publication
until reopen. The reopened Pool selected its exact prior root. The test
also observed the failed operation's bytes in the arena, so an error does
not imply that the member was unchanged. All 111 Pool runtime regression
tests passed.

### Append-only record selection

The Pool owner writes, syncs, and reads back one opaque record before it
updates the next of two head sectors. The head names the sequence and
checksum of the selected prefix. Checksums bind both records and heads to
the Pool, member, dataset birth, and extent. The owner does not reuse any
selected record or change the canonical Pool root during append.

On disposable Linux media, a record written without its successor head
did not advance the selected prefix. Recovery refused a torn nonblank
head, a damaged selected record, and a valid head copied from the second
dataset. The first log filled at 254 records and refused the next append
without changing the image. The second log still advanced. A cold reopen
verified both prefixes under the same Pool root. The Pool runtime suite
passed 111 tests; the harness ran the head fixture separately.

This policy refuses an ambiguous head instead of falling back and risking
loss of a selected record. The test models persisted byte states. It does
not cut power or prove recovery from erased heads. The harness explicitly
clears the two head sectors before use; no CLI formats or enables this
layout. The prototype does not replay filesystem operations, retire
records, or change `fsync`.

### Verified prefix delivery

The revised pilot returns an owned snapshot only after checking both heads
and every record they select. It checks the full request against a caller
budget, with a 4 MiB ceiling. Each record carries the exact selected
filesystem root reference from append time. Recovery must still check
that reference and the operation's dependencies before applying it.

On disposable Linux media, the reader returned both records and their
exact root references. A budget one byte too small refused the snapshot.
Corrupting the second record after open refused delivery of the entire
prefix; the previously verified snapshot stayed unchanged. The reader
also refused two erased heads. The fixture writes two slot-specific
sealed genesis heads to represent an empty log. There is still no
production initialization or semantic replay path. All 111 Pool runtime
regression tests passed.

### Replay one rename with its coverage marker

A private recovery fixture applies one regular-file rename within the
dataset root directory. It requires an absent destination, the exact
selected filesystem base, and the recorded inode identities and versions.
The existing filesystem mutation applies the rename and recorded timestamps.
The canonical Pool publisher selects the replacement filesystem root and
the covered sequence and checksum together.

On disposable Linux media, a mounted read after staging saw the original
name and data. A deliberately stale source version was refused without
writes. After explicit replay, a cold reopen skipped the covered record
without writing. A mounted read saw only the new name, with the original
inode and exact file bytes. All 111 Pool runtime tests and 86 filesystem
rename regression tests passed.

The fixture calls replay before mounting; ordinary mount does not replay
this log. No foreground request writes the log or acknowledges a rename
through it. This trial did not interrupt the canonical publication or cut
power. Initialization, rollback protection, and retirement remain open.

### Process death around rename root selection

On a disposable Linux file-backed Pool, the fixture stopped the replay
process after staging filesystem metadata but before calling the canonical
publisher. A fresh mount showed the old name, inode, and data. A fresh
owner could then replay the outstanding record and advance the Pool root
once.

Stopping the process after the publisher returned left the new name and
its coverage selected. The fresh owner skipped the record without changing
the image. An injected error after the root write also fenced the current
owner. In that run, a fresh owner found the new root and skipped the
covered record. Every mounted check preserved the source inode and payload.

Restoring the valid empty heads behind the selected root's coverage made
explicit replay refuse without writing. The Pool runtime regression suite
passed 111 tests. The model checks replay eligibility given a selected root
and a verified head. The test stops one process; the host and its page
cache stay up. It does not interrupt the selector write or cut power.

### Error during the first selector write

On the disposable Linux Pool, the fixture returned `EIO` after writing
24 of 80 bytes to the first ordinary receipt selector. The other selector
was unchanged. A fresh mount showed the old name and content. A fresh
owner could then replay the still-uncovered record once.

Writing all 80 bytes before returning `EIO` instead left the successor
root and its coverage visible to a fresh owner. The fresh owner skipped
the covered record without writing. Both failures blocked retry on the
original owner. The mounted checks preserved the inode and exact file
bytes, and all 111 Pool runtime regression tests passed.

The fixture checks the bytes read back from the file-backed member after
each injected error. The host and its page cache stay up. A complete
transfer followed by `EIO` is not proof of persistence through power loss.
The ordinary publisher, import, and rename acknowledgment are unchanged.

### Mount admission for an active reserved log

The selected Pool root distinguishes an inactive extent reservation from
an active log, even when the log is empty. Fresh local FUSE startup checks
coverage before activating writable labels and again under the opened
owner. Live child attachment checks coverage before opening that dataset's
filesystem engine. Neither path attempts replay.

On disposable Linux media, both read-only and writable imports admitted
the test's empty active log and the covered successor. They refused an
uncovered record, an erased head, and valid heads behind the selected
coverage. Refusals left the member image unchanged. A live Pool also
refused both attachment modes for a child with pending replay while its
primary filesystem remained readable. All 111 Pool runtime regression
tests passed.

Activation is fixture-only. The trial does not qualify whole-root
rollback, power loss, log retirement, or synchronous acknowledgment.

### Interrupted log activation

The fixture checks both head slots and the first record slot before
writing. It accepts zero-filled heads or an exact prefix of each head's
expected empty encoding with a zero-filled suffix. It synchronizes and
reads back both heads before selecting activation in the Pool root.
Append and replay reject an inactive reservation even when it contains
both complete empty heads.

A short head write and a torn first selector write both blocked retry
on the original owner. After reopen, the reservation remained inactive
and the new owner could finish activation. In a separate test, a sync
error left activation selected. The new owner then refused to initialize
the log again, including after a head was erased. A foreign second head
or an occupied first record slot also blocked initialization without
changing the member image. The test does not qualify whole-root
rollback, power loss, or log reuse. All 111 Pool runtime regression tests
passed.

### Older root selectors over a newer log

The control restored only the three ordinary receipt selector rows from
before activation. Those rows still named a root with the extent bound.
The newer reserved-log heads and record stayed in place. The previous
CLI mounted the old name with the original inode and payload.

The candidate checks three sectors for a bound inactive extent: both
heads must match zero or a prefix of their expected empty encoding, and
the first record slot must be zero. The same three-sector check protects
initialization. Read-only and writable imports refused the rolled-back
selectors without writing. Restoring the successor selectors reproduced
the original image digest and the mounted rename. Read-only import
still admitted an empty reservation and interrupted empty-head staging.
All 111 Pool runtime regression tests passed.

A root from before the binding has no extent to check. Rolling back
both the root and the log can also erase the evidence. Neither case is
covered by this trial. The publisher and ordinary acknowledgment path
are unchanged.

| Item | Revision or SHA-256 |
| --- | --- |
| Base revision | `0321be620371e7d402d06aaa4be95b918ff1908e` |
| Tested source | `e033c914ad444e0e87c05643a3d559152b418b69` |
| Private branch with Rocq model | `85f2a6f5db643ac5a6ba6ce1f6538b884d285c8e` |
| Linux Store test log | `0ccaa483b51bbe557f3e4e4f417edc51285c960c2246082d5297ba3eab7cbe2f` |
| Rocq log | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |
| Mounted import fixture | `9ecc788b4fa4132c16cf68527de60bf0bfc802a9` |
| Older Linux CLI | `943a97ebec423e592c42a63d2d3185422dd7a5ee2596e2565b04924273f9e7b1` |
| Experimental Linux CLI | `02a72650ffab15c9e31eec479a629ea109c18eac5e13b5a1d85539471fc6af1d` |
| Mounted import log | `7d302ff1bee32254732cca369448840b7eb377f32efde1508bbcce47598ce01f` |
| Reserved checkpoint fixture | `2489a040a142c832a56327f03249817b74f28c2a` |
| Checkpoint and regression log | `dab659c96c8e2cbf2b4fdbc576941fc52aeb0fda180a3d40df88f53bf8abe329` |
| Activation gate and fixture tip | `c55d6f2569f608a9827b4586ac74a82ad79df8d2` |
| Activation Linux CLI | `342e6d5e924c10e1c2fbd324f5dbef0cc47d4a863e6315f835194cb576261a6f` |
| Activation mount matrix | `45a3d814bfed8683a9a99513fda3ecb8983c44b4e618f21ac70c7cc96cb23aa6` |
| Raw Store regression log (first CLI run used the wrong diagnostic expectation) | `1475110961b5a7c30fdb744fe7667d494db70715efb873a786554611fdde51de` |
| Pool importer regression log | `d70fbc995a311aa33b3c04d4deb64d0078cbb5b2e45472ae0087192d767a593d` |
| Activation Rocq log | `f0532d0e8a885018e887fe9f2fc1415078fabe8f12825919a931ee3c625a3996` |
| Export and maintenance fixture tip | `a49e56bc99e471d8e53ce93b8cb9e9875034920c` |
| Export and maintenance Linux CLI | `d2df5967788fb87e90942cc34715b33ee0179312f3f07a97e732fa3d5f5b37e3` |
| Export, maintenance and regression log | `a3f891665973d4b892a9d64464e47e0333c3354c0922f4c716dc94090905ad43` |
| Dataset binding and fixture tip | `1d1727081b3537b32784e74b86e9c7c10343f159` |
| Dataset binding Linux CLI | `cb0968e553d369c87c84f7d92774cfd8461616258c7d293527856f079805961d` |
| Dataset binding mount and regression log | `92e884c74f97d20b84d3b291c01e6046f99f3875ebfed3466a5d651e53576844` |
| Dataset binding Rocq log | `99a6704258822ca71cbc86001bd22c279bfa19b98dd2513510b2a59528c8e97f` |
| Extent transfer and fixture tip | `41d4932c651b7a0c5c6e0d408d0b393a01a9917d` |
| Extent transfer Linux CLI | `b9c50f2e9b9e88bf338d08507927744cf163690e80fc1eea7bf5733eadafc4f4` |
| Extent transfer and failure log | `4172d38546386f695d0ee371528e7d2da1b4e04588830be2401eaa8bc02746d0` |
| Extent transfer Rocq log | `7c97b18da34e49eb514d1cad5901f51c328894ece2ffd401a7bec2d34c3040ac` |
| Append-only head and fixture tip | `9d0f0a707dae1dac1c7717b5d00ebb313c129f4d` |
| Append-only head Linux CLI | `7ae86429f1f66238aa83127cc1c635cfe634fdac5396e19db27a19f4222abc4f` |
| Append-only head cut and regression log | `334fc2ba5d1ed3b2ebb4471864b373090e3012dce12f34dbf8288660604e395b` |
| Append-only head Rocq log | `f990327820c7e0de2c2185fa0c21ec662d961c689506a2b21b1afe9a2f285d04` |
| Verified prefix and fixture tip | `5434d03449f4f9b2d100b0cb02f727f4e7ae1eb5` |
| Verified prefix Linux CLI | `659c09b95334be13210c993d75d196a2eace3cf62c02cb6e2c9d11fe6fc17809` |
| Verified prefix and regression log | `5832b2e5390c0282d6480cf62122ffd53e341f3c57ef1370c5a46a3fa8ea927d` |
| Verified prefix Rocq log | `003974cb4fe114d51c7d2eed462e080514b2036c2028e95effd020fa8e9fb5fb` |
| Reserved rename replay trial tip | `24e6b449e800de338e6773e497758a261d7c3780` |
| Reserved rename replay Linux CLI | `8af6f83f5739d55c584e2083305b10acb5a3a091d76d94e29f1f65b0391f47f4` |
| Reserved rename replay Linux fixture and Pool regression log | `51183a58ce35d8704fb4e1e4f3431b1326293bb9c1a2857db9aba0015332fa89` |
| Filesystem rename regression log | `280c5d12ba47b0b01c5b14fa2f94ec03b5aaa9180490e47b73d2bc1a791496c0` |
| Reserved rename publication Rocq log | `6695e20479979a73446b2bb74461292f076eb2f242f31e8607cb1851b9a86d98` |
| Rename process-death fixture and model tip | `17a684f88d3862e01f1dd29c1e639aa196507d3d` |
| Rename process-death fixture executable | `ba24a624655e5c8dc7b865384cc03ff8660daa622cf84a9b7f598284172965fe` |
| Rename process-death and Pool regression log | `ef664f23c33972c0778daa8a38b6c0fd227376ae20e87489caa801b04f2d54ba` |
| Rename cut Rocq log | `5d19d4940500af699e1087049f1a2617cd2f884efec0c7871e7860af25389e1b` |
| First selector write fault fixture tip | `b357540e03864059b25f1bc88cef417767999f45` |
| First selector write fault fixture executable | `11a8f99bcecdc850dcb29bb4040406b197824114150221c1d7fdac11f69c484f` |
| First selector write fault interposer | `0dd1a19734f6c44f7d66935cc11f5bfa34d1f7d03f087c994956b8ef862b0e8a` |
| First selector write fault and Pool regression log | `5e29d0353b906bd86f1b4122a96b2497ab9f78da29c24c0702199b1309b2fa3a` |
| Reserved log mount admission trial tip | `2071021e6fa842477b885718f139bba91afd68b9` |
| Reserved log mount admission Linux CLI | `c5724b7bf4688a9a6467defde41c211c6caf7827d202ff7038a5a5decb821de0` |
| Admission mount and regression log | `aa708c71c3c3ecd73e47d755115dbad402b45036fa879c82cdfe73f310a51986` |
| Admission Rocq log | `50a42f93a901ca30c1167e2e22f36739f962dc64ac817384ead7c2ae5cc11f2f` |
| Reserved log activation trial tip | `262ac5bea2775941c339d25435972ac2206f7f9b` |
| Reserved log activation Linux CLI | `37ea0fe69f2360f4604d9483020209ef51b79bd3be586a11d13c5bc3dcc96029` |
| Activation and Pool regression log | `e9472715253fbf748673da73888a9871fe1136c001033a240710a5181a973f51` |
| Activation Rocq log | `81f586bfbd3f35f05ac2932a6cd4ef157b02ce0c30264f58f2f74067791cf9bf` |
| Selector rollback control fixture | `409eee56a30233e87792d34a4c14b64c8104b754` |
| Selector rollback control Linux CLI | `37ea0fe69f2360f4604d9483020209ef51b79bd3be586a11d13c5bc3dcc96029` |
| Selector rollback control log | `056941228f4eb3628b9fd6cfa37fed7141a3a2793b9c8c028651e8ef9af5bbcb` |
| Selector rollback refusal trial tip | `f7128ae1f5cf8c0d9eee8ce489117551dbd16b6c` |
| Selector rollback refusal Linux CLI | `b3f2674ccee0b9e1ccf49fb26f7d2b818f0d44c4ad2c53c7ab8dd4d0a0b00350` |
| Selector rollback refusal and Pool regression log | `f3d635e349c823b012951d91bef589244a645b83713d589c55094fd7a3c1c32e` |
| Selector rollback admission Rocq log | `81f586bfbd3f35f05ac2932a6cd4ef157b02ce0c30264f58f2f74067791cf9bf` |
