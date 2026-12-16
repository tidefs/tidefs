# Canonical filesystem seed

Run in an authorized Linux test guest with `/dev/fuse`, the cluster-enabled
CLI, and permission to mount and unmount. Give the fixture a new output
directory on an admitted local filesystem:

```sh
sudo unshare --mount --propagation private \
    python3 validation/clustered-filesystem/seed.py CLI NEW_WORK_DIR
```

The fixture creates two independent member files and seeds the same flat
namespace through real FUSE mounts. One member has an extra write history.
The offline reports must agree despite different physical roots. The fixture
then changes file bytes and a name, and checks that each change affects the
logical root. Inspection must refuse a mounted writer's member, a missing
filesystem, and a corrupt payload, without reporting a digest or changing
an offline member.

`cluster filesystem-seed POOL_ID/FILESYSTEM_ID --canonical-member MEMBER_ID
--devices PATH` reports a logical identity, not a local descriptor digest.
The inspected member must be append-only or reclaimable, have intact retained roots, and
contain exactly one dataset and no snapshots. The command does not enroll a
voter, write a member, or permit a clustered mount.

## Offline voter enrollment

Run `enrollment.py` with the same arguments and privileges as `seed.py`.
It enrolls two independently initialized canonical members, then checks
that cold verification requires the original journal and that ordinary
FUSE refuses the bound member without changing it.

`cluster filesystem-enroll POOL_ID/FILESYSTEM_ID --canonical-member MEMBER_ID
--devices PATH --root SEED --slot SLOT --state-dir JOURNAL --create` binds the
seed to a new journal. The journal's parent must be an absolute owner-only
directory. Omit `--create` to verify the exact pair; verification does not
repair or rewrite it. This command does not start consensus or permit a
mounted writer. A failed enrollment can leave an orphan journal; do not
replace an existing journal to recover an enrolled member.

## Enrolled voters

Run `voter.py` with the same arguments as `seed.py`, in both a private mount
and private network namespace. The script starts three installed voter
processes with separate certificates, members, and journals. It stops them,
opens all three original pairs, and confirms a fresh majority. This test
exercises process restart, not a VM or physical power cut.

For an enrolled filesystem, invoke `cluster voter` with
`--filesystem-member PATH --filesystem-member-id ID` instead of a volume.
Start slots 2 and 3 first. Use `--bootstrap-filesystem` on pristine slot 1
only. It needs both peers to record all three journal identities and append
limits. If either is unavailable, bootstrap fails before initialization.
Resume without that option. A majority suffices after genesis. Use fresh
disposable enrollments for this test: filesystem journals without these
limits cannot reopen, and there is no migration or mixed-version support.

With dedicated holder listeners and an enrolled
writer, `cluster filesystem-mount` serves the canonical FUSE profile for
lookup, directory listing, reads and rename to a vacant name. It does not open a local member.

Run `voter.py CLI NEW_WORK_DIR --mounted --statfs-refusal` to check
clustered capacity queries. The baseline `statvfs` call succeeded with
zero total, free, and available blocks. With the explicit refusal, the
mount returns `EOPNOTSUPP` for pathname and descriptor queries with a
majority. The retained descriptor returns the same error with one voter
and after quorum returns. A fresh holder read the exact bytes, and both
grants returned. The journals recorded no edits, and the member bytes
stayed unchanged.
The focused run kept the initial quorum through mount. Separate stock
trials stalled before mount or failed a retained-file read after voter
restart; this change does not address those failures.

A local canonical FUSE mount reported the same capacity on both builds:
1,536 blocks of 4,096 bytes, with 1,528 blocks free and available.

| Trial log | SHA-256 |
| --- | --- |
| Baseline zero-capacity success | `b97ae1950e7cb2177d9c5776aab61f888872b4f22277350605781b60449ad77a` |
| Focused clustered refusal and grant return | `cfe87358f2fe1f3d4d23898455a6e2e9287111895164cab53daede14157c6225` |

If the initial election stops after persisting membership, reopen the
original enrolled pairs without `--bootstrap-filesystem`. In a failed
trial on one Linux VM, all three journals had the same membership and
term-4 entry, but no commit by term 8. Reopening copies of those journals
and members committed term 9 within 2.015 seconds. The old entries and
member bytes matched. This shows recovery on those inputs, not why the
initial election stalled or how long a restart can take.

#### Distinguish election from readiness

Stopped journals from the OpenRaft `0.10.2` startup checks showed two
different results. In the publication-lag control, all three voters
persisted a vote for voter 1 in term 3 but no entry committed. In the
directory-capture control, both cold survivors committed term 4 at index
2, but the fixture did not see a fresh-majority report. The saved journals
do not show whether applying that entry or confirming the majority stalled.

A local trace recorded election, commit, apply, and the readiness barrier
without changing election settings. Two fresh starts and their cold
restarts passed. Copies of the three publication-lag journals and members
also reopened without bootstrap. All three committed term 4 at index 2,
and the fixture confirmed readiness in 2.433 seconds. The copied
members and prior journal entries stayed unchanged, as did the saved
originals. The trace did not reproduce either stall. No product or
fixture defaults changed.

| Artifact | SHA-256 |
| --- | --- |
| CLI with local startup trace | `f8bdbbc3d226ccea206a2d870727d74b33ed4785fdb6d3f4e413fd83bfe2717f` |
| Fresh startup controls (identical output) | `e551229ac9941990d6d5baf85ac9719dfce2ce81068964aafe23c84d6c9f69bb` |
| Reopen of the stalled startup journals | `5cdb67fcbf528ce08148d329865899c2d09837f71ba3973e4d4b3889ba0db851` |

#### Reopen a cold pair that elected but did not commit

Two capacity-test runs stalled before any FUSE mount. Both cold
followers had a committed vote for voter 2 in term 2 and stored the
term-2 blank entry at index 2. Both still recorded term 1, index 1 as
the commit position when stopped. Neither reported a fresh majority.
The pair had elected and stored the new entry, but had not recorded it
as committed. This differs from a commit followed by a readiness stall.

Exact copies of each pair's enrolled members and journals reopened
without voter 1 or bootstrap. Both pairs committed term 3 at index 3
and reported a fresh majority using the same CLI as the failed runs.
The startup-trace CLI also passed on separate copies. All reopens
preserved the prior journal entries and member bytes. The saved inputs
did not reproduce the stall, and the original cause remains open.

| Trial log | SHA-256 |
| --- | --- |
| First stopped pair, same CLI | `4499e4293551e8984021196f5c5e3141063f44a009e03c0f43cd9e8afaf4aa30` |
| Second stopped pair, same CLI | `99c11bf2ad13401c6ae33b4696ccbe38b322c0e5a5bbd022459e9e9477070ccf` |

#### Trace append responses before a cold-pair commit

Four control starts and eight traced starts all confirmed a fresh
majority in the startup-only fixture. In the slow traced run, voter 2 led voters
2 and 3. Its first append to voter 3 timed out before voter 3 logged
the response. A later append response matched the term-2 blank at
index 2, about 1.216 seconds after the first attempt began. By 6.723
seconds after launching the pair, both journals recorded the commit.
The seven other traced runs elected voter 3 and observed the pair's
commit in 1.629 to 2.821 seconds.

The pair committed after the retry. The trace does not show why the
first response was late or what stopped progress in the two earlier
failures. The trace stayed in QA, and no election settings changed.

| Slow traced run | SHA-256 |
| --- | --- |
| Fixture and durable journal observations | `bab0fd58d382e8e0702da696702c27a62f37e77679bf5cdfdb220899dbfc1562` |
| Voter 2 append trace | `3be2505f06acb549e21355402c3065c0d9ef5709833ab15a43001feb83769802` |
| Voter 3 append trace | `2ce22fd9ca2e2ed51d838d03bd8e5206de197f31848438c5db285f1ecdf3db61` |

### Voter restart with unavailable stderr

Run `voter.py --mounted --overwrite --voter-stderr full-pipe` or use
`dev-full`. After an acknowledged overwrite and minority refusal,
restart all three voters without draining their shared stderr pipe or
while sending stderr to `/dev/full`. Keep the mount; it must read the
acknowledged bytes and return the grant. A second writer must mount and
read the same result. For the pipe, check that its contents and blocking
mode are unchanged. The test does not use a log line as readiness proof.

At `tidefs/tidefs@27e8c6e4b`, all three restarted processes waited in
the full pipe write, and the mounted read did not recover. `/dev/full`
caused a voter to exit with status 101. With the
[diagnostic change](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#keep-voters-serving-when-stderr-fails),
both cases passed on the same Linux VM. Normal stderr still reports
listeners and quorum. The change does not cover stalled non-pipe sinks.

### Refuse a missing or incorrect FUSE device

Run `--mounted --fuse-device-preflight` in a private Linux namespace.
Put the CLI and work directory under paths root can traverse without
discretionary-access override capabilities, such as a root-owned
temporary directory. The fixture hides `/dev/fuse` from a direct writer.
With a compatible holder mounted, it tests queued requests with a regular
file, `/dev/null`, and a mode-`000` FUSE node. For the last case, the
fixture drops the capabilities that bypass the node's mode. Each attempt
must fail before changing holder state, the journals, or member bytes.
The original holder and a compatible successor must read the same bytes
and return their grants.

Before the fix, the direct writer acquired and returned a grant before
reporting the missing device. The incompatible queued writer recorded
a ticket and withdrawal, and the original mount then returned `EIO` on
a read. The CLI now checks the device before either request and rechecks
its identity before attachment. The device must be a character device
with the Linux FUSE number `10:229`, and it must open read/write. Before
these checks, `/dev/null` and a permission-denied FUSE node still caused
a queue and withdrawal. A successful open does not prove that the mount
will succeed or that the device will stay available during handoff.

### Refuse an unverifiable mount target

Run `--mounted --mount-identity-preflight` in a private Linux namespace.
The fixture makes the mount identity query fail with `EOPNOTSUPP` for
the holder, without blocking ordinary metadata calls. The old CLI
created holder state, acquired grant 1, and returned it at index 6.
With preflight, both direct and queued mounts fail before changing
holder state, voter journals, or member bytes. The same holder incarnation
then mounts without the restriction, reads the exact bytes, and returns
its grant. The post-quorum identity check still rejects a bind cover.

<a id="lost-direct-grant"></a>
**Recover after losing every acquisition reply.** Run `voter.py` with
`--recover-lost-grant` to drop the direct acquisition replies while still
allowing the independent reservation view and return. The original process
exits without mounting after its exact grant returns through quorum. A
second writer mounts, reads the seeded bytes, and returns. If the original
process reports an unconfirmed return and has saved a drain checkpoint, use
`filesystem-recover-return`. Do not delete the holder state or treat an
unknown result as a release.

**Stop during direct acquisition.** Run `voter.py` with
`--stop-during-acquire return` to send `SIGTERM` after acquisition commits
but before the holder receives its grant reply. The old CLI kept waiting.
The new CLI skipped `mount(2)` and returned grant 1 at index 6 without
receiving the grant reply. A successor read the exact seeded bytes and
returned. With `--stop-during-acquire unconfirmed`, stop all voters before
sending the signal. The holder reports that a reservation may remain.
The restarted voters still show the original grant and refuse a different
writer. Neither case changed the member bytes.

**Lose both acquisition and status replies.** Run `voter.py` with `--lost-grant`
on a disposable enrollment. The relay drops the replies to the first
writer's acquisition attempts. That writer must exit without mounting
and warn that a reservation may remain. A second writer must confirm
the first writer's reservation and refuse to mount. The test checks
that the member bytes did not change. It leaves the grant outstanding.

On Linux with three voters in one VM, the old client reported that no
majority granted the writer. Both before and after the diagnostic fix,
the second writer found grant 1 at applied index 4. A timeout alone
cannot tell you whether the voters issued a grant.

With OpenRaft `0.10.2`, a separate run stopped all three voters after
the first writer exited without mounting. Only voters 2 and 3
restarted. They committed a new term without the original leader,
refused the second writer, and reported the original write grant at
applied index 4. The stopped journals preserved the original acquisition
at index 2 and contained no recall, release, or filesystem edit. The
restarted pair added only the refused writer attempt to the command
history. All member bytes stayed unchanged. An earlier run stopped at
the first election and did not reach acquisition.

| Cold two-voter control | SHA-256 |
| --- | --- |
| Original grant preserved and replacement refused | `6eaad896da238bc8ce864c5c69601a8a2999b03149e5f48cfd61f346b2c9f1b8` |

Pass `--interrupt-waiter` to stop a queued FUSE successor with
`SIGTERM`. It must confirm withdrawal before the existing mount is
unmounted. A third, separately enrolled holder must then mount and
read the unchanged file. For an attached writer, see [native clustered
FUSE shutdown and recovery](../../docs/CLUSTERED_FILESYSTEM_OPERATIONS.md).

<a id="withdraw-without-a-ticket"></a>
**Withdraw without a ticket number.** Pass `--lost-ticket` to withhold
two replies while the first writer stays mounted. The relay holds the
leader’s ticket reply until the second writer’s two-second handoff
expires. It then drops the leader’s first withdrawal confirmation.
The waiter must confirm withdrawal by attempt number without learning
the ticket number or mounting. Before the first writer unmounts, all
three journals must agree on one queue entry and one withdrawal for
that attempt. A third writer must then mount and read the same bytes.

At `tidefs/tidefs@d6cde45e7`, the voters recorded the withdrawal but
the waiter reported it as unconfirmed. With the withdrawal retry from
`tidefs/tidefs@0007e3b05`, the check passed three times with a stable
leader and three voter processes on one Linux VM.

<a id="interrupt-after-activation"></a>
**Interrupt after activation.** Pass `--issue-cut signal` or
`--issue-cut timeout` to stop a queued writer after the voters issue
its grant but before it receives the offer. The relay pauses the next
poll until the first writer unmounts and returns its grant. It then
forwards the poll but withholds the reply. The test sends `SIGTERM`
or lets the two-second handoff expire.

The waiter must withdraw the same attempt, learn the issued grant number
and return that grant without mounting. The three journals must agree
on the original ticket, activation, recall and release. A third writer
must mount, read the unchanged file and return its own grant. Both
cases passed twice on a single Linux VM with a stable leader.

#### Fail the last signal check after receiving an offer

If the final signal check fails after the waiter receives a grant, the
waiter does not mount. It attempts to return the unused grant and reports
the committed release index only if it confirms the return.

A QA shim failed that read after grant 2 committed at index 7. The
baseline left the grant outstanding. With quorum, the fixed CLI returned
it at index 9 and a third writer read the unchanged file. With only one
voter, the CLI reported the return as unconfirmed. The cold pair still
refused a third writer on the original grant. When the signal check
succeeded, the second writer mounted normally and returned its grant.
None of these runs edited a member.

A separate run with an undrained stderr pipe timed out waiting for the
second holder to exit after activation. It did not confirm a return.
The focused signal check tests do not explain that timeout.

#### Replace the mount directory while a writer waits

Run `--mounted --replace-waiter-mountpoint`. After the second writer's
ticket commits, the fixture replaces its empty mount directory before
the first writer returns. The old CLI mounted on the replacement. The
new CLI compares the directory at the path with the original directory
it held open. If they differ, it refuses attachment and returns the
unused grant. The test checks the exact release in all three journals,
then verifies a third writer reads the original bytes and returns.

Run `--mounted --mount-election replaced` to replace the directory after
grant acquisition, just before the quorum-view check. The old CLI mounted
on the replacement. The new CLI checks the pinned directory's identity
after the quorum wait, refuses the replacement, and returns the unused
grant. On Linux 6.8.0-147, all three voters recorded the release at index 6.
Neither directory nor the members changed, and a successor read the exact
file and returned its own grant.

Run `--mounted --mount-election nonempty` to add a local file at the
same setup gate without replacing the directory. The old CLI mounted
over the file. The fixed CLI checks for entries after the quorum wait,
refuses attachment, and returns the unused grant at index 6. The test
verified the local file remained visible and unchanged, and a successor
read the exact clustered file and returned its own grant. In the first
fixed run the refusal and return passed, but the successor hit `EIO`
during setup and returned its unused grant. The repeat passed end to end.

Four more Linux 6.8.0-147 trials with
`TIDEFS_TRACE_FILESYSTEM_OBSERVATION=1` returned the unused grant at index
6 and passed successor readback and grant return. No voter logged an
observation refusal. The earlier successor setup failure did not recur.
The four run logs were identical (SHA-256
`981081ae911f0000ea9d72792ea7b6bfbd0325db6129d520d2c5e018a6d36c9c`).

The final check does not make the subsequent path-based mount atomic.
Keep the mount path stable during attachment.

#### Check descriptor-targeted attachment after the final check

In private mount namespaces on Linux `6.8.0-147-generic` and
`7.4.0-070400rc6-generic`, a tmpfs probe opened an empty directory before
changing it. It then compared a pathname `mount`, a `mount` through
`/proc/self/fd`, and `move_mount` from a detached tmpfs to the open
directory descriptor. The probe checked the new mount's parent and
location in `/proc/self/mountinfo`.

| Change before attachment | Pathname `mount` | Both descriptor methods |
| --- | --- | --- |
| None | Attached at the original path | Attached at the original path |
| Rename directory and replace its old name | Attached to the replacement | Attached to the renamed directory |
| Mount a tmpfs cover | Attached on top of the cover | Attached on top of the cover |
| Add a file to the directory | Attached over the file | Attached over the file |
| Remove the directory | `ENOENT` | `ENOENT` |

Both kernels produced the same results. Closing the target descriptor
before ordinary unmount let the probe remove the new mount. The cover
and local files were still present after removing it. A descriptor
keeps the identity across rename, but neither tested method enforces
the empty, uncovered target checked by the caller. This probe did not
run a FUSE session or exercise grant return.

| Artifact | SHA-256 |
| --- | --- |
| Probe | `3f11323734cbbd3e895a1c7fb42d3bf7f24874d68761c709a12065d9d6cb2a9a` |
| Results, identical on both kernels | `d4088475e1137b654cf04a17475f19db8b9d0893c600e101d693c02032b08590` |

<a id="withdraw-during-election"></a>
**Withdraw during election.** Stop the leader just before sending
`SIGTERM` to the queued writer. Run each case in a fresh work directory:

- `--interrupt-waiter --waiter-election leader`: The first writer still
  holds its grant. Both survivors must record one withdrawal for the
  original ticket in a newer term before the first writer unmounts.
- `--issue-cut signal --waiter-election leader`: The first writer has
  returned its grant. Both survivors must agree on the second writer’s
  activation, then on one recall and release in the new term.
- `--issue-cut signal --waiter-election minority`: Stop a second voter.
  The waiter must report unconfirmed cleanup. Restart the two voters
  other than the old leader. They must still refuse a third writer and
  identify the unused grant as the blocker.

At `tidefs/tidefs@d6cde45e7` both leader-loss cases failed. The waiter
tried the roster once, before the next leader could reply. With retries,
both cases passed twice and a third writer mounted and read the original
bytes each time. In the issued case the process exited 1.52 and 1.62
seconds after the signal. Both minority runs reached the shared 12-second
cleanup deadline. These runs used three voter processes on one Linux VM.

<a id="queued-writer-with-failed-stderr"></a>
**Queued writer with failed stderr.** Pass `--waiter-log-full` to send
the second writer’s diagnostics to `/dev/full`. The fixture checks the
committed queue entry on all three voters before unmounting the first
writer. The second writer must mount, read the original bytes and return
its grant. Add `--interrupt-waiter` to stop it instead. It must exit with
status 1 and all three journals must record withdrawal of its attempt
before the first writer unmounts. In both runs a third writer must mount
and read the same file.

To test a blocked write, pass `--waiter-pipe` with one of these values:

- `full`: Leave the read end connected but do not drain the pipe. Check
  normal handoff. Add `--interrupt-waiter` to check `SIGTERM` instead.
- `timeout`: Keep the first writer mounted through the second writer’s
  two-second timeout. Require withdrawal despite the full pipe.
- `ready`: Leave room in the pipe. Add `--interrupt-waiter` to verify
  that the reader gets both the ticket and the withdrawal message.

In each case the test checks that the inherited pipe stays in blocking
mode. The CLI may drop a diagnostic rather than wait for a pipe reader.
Check the command status and the replacement mount, not stderr alone.

Run `--mounted --mount-election majority` to stop the leader after the
holder acquires its grant but before it checks the current view and
attaches to FUSE. The fixture watches the kernel mount table without
issuing a lookup. It checks the original bytes, grant return, a second
holder's readback, and an empty edit history. With `minority`, the mount
must not attach. Restore quorum after the view check has timed out to
verify that the holder can return the unused grant.

On OpenRaft `0.9.26`, both baseline holders returned `EIO` without
attaching. With the
[bounded view check](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#check-the-selected-view-before-mounting),
all four trials that reached the cut attached in 1.831–2.577 seconds.
Three passed readback and grant return. In the fourth, the first file
read after attachment returned `EIO`. Another run did not reach the
cut because its initial election stalled. The minority and kernel
refusal checks passed. These runs do not establish a timing bound or
explain the separate read failure.

With OpenRaft `0.10.2`, both majority trials passed readback and grant
return after attaching in 1.818 and 1.859 seconds. The minority,
kernel-refusal, and gated rename controls also passed.

After the setup diagnostic change, the minority run reported a failed
pre-mount quorum view check and named voter 1 as the first route that
refused a connection. It separately confirmed return of the unused grant
at index 7. The fixture verified the recall and release on all three voters
and the successor read the exact bytes. The majority run attached without
the failure diagnostic. The first failed route is a clue, not a diagnosis
of why quorum confirmation failed.

#### Restore observation routes late during setup

On Linux 6.8.0-147, a disposable fixture held the writer after grant
acquisition. It closed the serving voter's holder listener and dropped
observation connections on the two other routes. The voters stayed up.
When the relay reopened 0.661 seconds after the setup gate was released,
the first holder mounted, read the exact bytes, and returned its grant.

In the late run, the relay counted eight refused follower observations
before it reopened at about 2.67 seconds. The holder refused attachment
and returned the unused grant at index 6. A successor read the same bytes
and returned its grant; the voter term matched before and after the cut.
The last scheduled recheck starts at 2.5 seconds, so the 3-second budget
does not guarantee another check when routes recover in that gap.

One early control attached but failed its first read; another late run
timed out with seven follower observations, not the four complete sweeps
seen in the late run above. Neither qualifies as a passing control. These
runs isolate a setup failure without reproducing the earlier spontaneous
successor error.

A matched repeat reopened the routes at 2.694 seconds with the old CLI
and at 2.671 seconds with the native setup recheck. Both runs saw eight
closed follower connections before the routes reopened. The old CLI
refused setup; the new CLI attached by 2.843 seconds and read the exact
file. With the routes held closed for 3.25 seconds, the new CLI still
refused attachment. All three voters recorded grant 1's release at index
6 in each run, and the successors read the exact bytes and returned their
grants. There was no voter term change. Only native setup gained a recheck;
this comparison does not establish a failover time bound.

In a separate minority run before the diagnostic change, the fixture
waited for cleanup to finish before restarting any voters. The mount
never attached. The command reported setup `EIO` and unconfirmed grant return:
preparing the exact recall timed out. Only the two followers restarted.
They committed a new term without the original leader, refused the next
writer, and named the original write grant at applied index 4. The
journals recorded the original acquisition and the refused attempt,
with no recall, release, or filesystem edit. Member bytes stayed
unchanged. This verifies refusal while the reservation remains, not
recovery of the unused grant.

| Trial log | SHA-256 |
| --- | --- |
| Minority through cleanup, then cold followers | `f6b4b53e319d87f6d6464679f6c8289866c55347d833da1eec6095ae133989a6` |

Run `--mounted --mount-refused` in a private mount namespace to check
grant return after Linux refuses attachment. The fixture removes the
first holder's empty target immediately before libfuse calls `mount(2)`
and checks that the syscall returns `ENOENT`. All three journals must
record one acquisition, one recall, and one release for the unused grant.
A distinct holder must then mount, read the unchanged file, and return
its grant. The old `/dev/null` fixture passed without reaching the mount
syscall: device preflight rejected it before grant acquisition.

### Refuse a bind cover of the original directory

Run `--mounted --mount-election bind-cover` in a private Linux mount and
network namespace. The fixture bind-mounts the empty directory onto itself
after the holder obtains its grant. The device and inode stay the same,
but the mount ID changes. On Linux `6.8.0-147-generic`, the old carrier
attached over the cover. The fixed carrier refused attachment and returned
unused grant 1 at index 6. The cover remained in place while a successor
read the exact bytes and returned its own grant. All three journals agreed,
with no filesystem edits or member changes.

The check requires `statx` to report the mount ID. Keep the path stable:
this comparison does not make the later mount syscall atomic or change
teardown.

### Verify mount target metadata without libfuse

The pure Linux carrier reads the target's mode without opening the target.
It rejects special files before opening `/dev/fuse`. On Linux
`6.8.0-147-generic`, the socket test failed with the old open-based code and
passed with the metadata lookup. Real directory and regular-file mounts
also passed, and the original file was unchanged after unmount.

A test-only CLI build with `fuser`'s `libfuse` feature disabled passed
`--mounted --mount-refused`, `--mounted --unprivileged-holder UID`, and
`--mounted --stop-before-init`. The standard libfuse3 build passed the
mount-refusal and unprivileged controls. These tests do not close the
race between the last target check and attachment or change teardown.

Pass `--mounted` to `voter.py` to run actual FUSE rename with an open file
descriptor, minority refusal, cold readback and committed grant return.
A directory kept open across rename retains its captured name order and
cookies; a fresh open sees the new name. Both opens require quorum on every
page, including after a voter restart. Add
`--reply-cut retry` to withhold the encrypted rename reply, then use `fsync`
on a retained descriptor to retry the exact pending request. It must not
append or republish the already committed rename. For rename, this sync
uses the retained directory descriptor and must fail if only one voter
remains.

<a id="check-for-a-duplicate-after-a-lost-reply"></a>
**Check for a duplicate after a lost reply.** A new leader can commit a
blank entry without changing the filesystem. The test compares normal
Raft commands by term, index and payload on all three voters. It checks
for extra commands beyond the commit boundary too. Before comparing
member bytes across a retry, it waits for both root copies on each voter
to record the expected edit count and index.

In the [failed control](#deliver-a-success-after-the-voter-closes),
all three journals ended in a blank entry at 7. The revised check
accepted the two writes at 5 and 6. Changing the expected term, index,
payload or command count failed the check, as did a simulated
uncommitted command. This does not excuse a failed `fsync`.

Use `--mounted --reply-cut syncfs` to recover the same lost reply through
the mount-wide barrier. Run as root on a kernel that offers `FUSE_HAS_SYNCFS`
(tested on Linux `7.4.0-070400rc6-generic`). The first read on the retained
descriptor must return the expected bytes before any file or directory
`fsync`. With only one voter, `syncfs` must return `EIO`. Without forwarding,
Linux can return zero while the edit is still pending. This test then fails
at the read. Use explicit file or directory `fsync` on such mounts.

<a id="reuse-a-name-with-both-files-open"></a>
**Reuse a name with both files open.** Run `--mounted --rename-preflight`.
The fixture checks the component length in bytes, including a two-byte
character. A missing 255-byte name must return `ENOENT` with a majority
and `EIO` with one voter. A 256-byte name must return `ENAMETOOLONG`
on lookup and as either operand of a rename.

The fixture checks that renaming `source` to its hard link `alias` does
nothing and that replacing a different open file, `occupied`, fails.
It also requires `EOPNOTSUPP` for `RENAME_NOREPLACE` to a vacant name
and `RENAME_EXCHANGE` between existing names. Neither request changes
a name, writes a member, or records an edit. The fixture then uses plain
rename to move `source` to `destination` and `occupied` to `source`.

With [the compact preflight](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#check-two-rename-names-without-sending-a-directory),
the first move sends no directory rows. On one Linux VM, count both
directions of the observation connection at the loopback relay during
`rename`, after a `stat` warms the stream. Discard samples that open a
new observation connection. With three names, two samples per build
each measured 1,648 bytes sent and 1,285 received before the change, and
1,666 sent and 1,239 received after it. These counts include the other
observation frames during `rename`, not edit traffic. The check saves
28 bytes overall here; no latency or throughput change was measured.

A write through the original descriptor must change `destination` and
`alias`, not the new `source`. After all three voters restart, the same
open file description must still read those bytes and truncate the right
inode. The fixture checks the inode numbers, link counts, sizes, and
contents again on a second mount. All three journals must agree on two
renames, one overwrite, and one resize, in that order.

The test passed with `--reply-cut retry` on Linux `6.8.0-147-generic` and
with `--reply-cut syncfs` on `7.4.0-070400rc6-generic`. On the latter,
the kernel trace showed `FUSE_SYNCFS` succeeding with a majority and
returning `EIO` with one voter. On the former, `syncfs` returned success
but the retained read failed before name reuse, even in the plain rename
control. Use directory `fsync` there.

<a id="unmount-with-an-unresolved-edit"></a>
**Unmount with an unresolved edit.** If the mount is still running,
restore quorum and use file or directory `fsync` before unmounting.
Closing the last descriptor does not resolve a lost reply. The edit
may already have committed.

Run `--mounted --reply-cut abandon` for rename. Add `--overwrite`,
`--resize` or `--truncate-open` to test each file operation. In all four
cases the mount command exited with status 1. Its final error named
the pending operation (`O_TRUNC` is a resize) and said the writer grant
was not returned. With `--reply-cut retry` instead, sync resolved the edit
and the holder returned the grant without reporting a pending operation.

After an unresolved unmount the test restarts all three voters and
checks that they still refuse a replacement writer. The replacement's
error names the old holder, incarnation, grant, access mode, recall flag
and the applied index. The test
checks that the only new entry was the refused attempt and that no member
changed. The report is available only for the caller's own recorded `Busy`
write attempt and only after a fresh leader read barrier. `unknown` is not
an empty list or a fence receipt; a stale attempt never names a holder.
Use a new empty work directory for each run. These controls are only for the
isolated test namespace, not service configuration.

<a id="unresolved-resize-with-two-cold-followers"></a>
**Unresolved resize with two cold followers.** With OpenRaft `0.10.2`,
all three voters applied the resize at index 7, but the holder did not
receive the reply. After unmount, the mount command exited with status 1
and reported that the resize outcome was unresolved and the grant was
not returned.

Only voters 2 and 3 restarted. They committed a new term without voter 1
and refused the successor's mount. The refusal named the original holder,
incarnation 1, and write grant 1, with no recall requested. The cold pair
preserved the command history and added only the refused acquire at
index 9. There was no release, and all three members matched their
post-resize bytes. This check covers fencing, not how to resolve the
retained grant.

| Artifact | SHA-256 |
| --- | --- |
| Cold two-voter run | `193d71ce9357c89c56ec91b4e5c7338cd9bab62cf03f769ca42a0518a4dda305` |
| Original holder log | `4ebbfc5e376df78eedc7be3ac2c657cb88987e6f51ec17595e784dfbd52ab809` |

<a id="partial-observation-replies"></a>
**Partial observation replies.** Add `--observe-stream` to count TLS
connections across 64 verified reads on one descriptor. The holder must
reconnect after a disconnect or idle expiry. The relay then cuts replies
on connections already open when each call starts:

- After 256 encrypted bytes of a read reply, `pread` must reconnect once
  and return exactly 321 bytes starting at offset 17.
- After 32 encrypted bytes of a lookup reply, `stat` must reconnect once
  and return `ENOENT` for the missing name.
- After another partial read reply, the relay refuses a reconnect to
  each voter. The read must return `EIO`, not a short count or EOF. The
  next read on that descriptor must return the full range.

With only one voter, the retained descriptor and lookups of both existing
and missing names must return `EIO`. Six runs with three voter processes
on one Linux VM passed these checks, cold recovery and grant return.
The runs covered rename, overwrite, resize and `--observe-window`.

<a id="delayed-observation-reply"></a>
**Read after a delayed observation reply.** Add `--delay-read-reply` to
a mounted overwrite run. The relay waits for the voter to close its
idle observation stream, forwards the complete 498 encrypted reply
bytes, and withholds EOF. The first 321-byte range must be exact. The
next read on the same descriptor must use a fresh connection and return
127 exact bytes without changing the leader.

With the CLI from `tidefs/tidefs@83dbbf933`, the next read reused the
retired connection and returned `EIO` after 3.095 seconds. With the
reuse window measured from frame send, it opened a fresh connection and
returned in 0.041 seconds. Minority refusal, cold readback and grant
return passed. The existing `--observe-stream` control used two new TLS
connections for 64 reads, recovered each partial-reply case, and the
delayed-edit control still opened a fresh edit connection.

The relay never terminates TLS. The framed observation protocol uses
`tidefs-filesystem-observe/2`. Deploy the holder and all voters from
the same package; the older EOF-delimited observation protocol is not
negotiated. The on-disk format and mutation protocol are unchanged.

Add `--overwrite` to replace bytes in an existing file without extending it.
The workload checks an identical-byte write, an out-of-range write refusal,
and unchanged file identity. It can also drop the encrypted write reply
with `--reply-cut retry` or `--reply-cut abandon`. Use `--resize` to test extending `pwrite` with zero fill, `truncate`, atomic
`O_TRUNC`, and `ftruncate` across reply loss and voter restart. If `fsync`
confirms a size change whose reply was lost, the attachment refuses further
mutation because Linux can still have the old inode size. A clean remount
obtains the committed size. The flat file profile caps size at 4,032
bytes. The holder does not provide an atomic append operation. File
creation remains outside this mounted profile.

Run `--mounted --overwrite --check-append-refusal` to verify the
`O_APPEND` boundary. The mount returns `EOPNOTSUPP` both when opening
with `O_APPEND` (including with `O_TRUNC`) and when writing after adding
`O_APPEND` to an open descriptor. Clearing the flag and calling `fsync`
leaves the original bytes, members, and journals unchanged. Ordinary
overwrites on the same descriptor survive a cold restart, and both
writers return their grants.

`RWF_APPEND` on an ordinary Linux descriptor is different from
`O_APPEND`. In one matched run on Linux `6.8.0-147-generic`, a write
with `RWF_APPEND` and caller offset zero reached FUSE at EOF. The inode,
handle, offset, length, and flags matched a plain positional write at
EOF. The holder accepted both as writes at the supplied offset. Both
writes and the intervening resize survived voter restart. This does not
qualify atomic append under concurrent writes. The size fence after an
unresolved resize still blocks writes regardless of how Linux chose
their offsets.

| Matched per-write append artifacts | SHA-256 |
| --- | --- |
| Mounted run | `c9d6672f4f37a3a5ac12138850a418884b1f73e8050e2128d704df405825c642` |
| Two FUSE write headers | `c1baab6553197bad60e68a6c116679e9f82734eedf8ac934a758c4880231380a` |

Run `--mounted --resize` without a reply cut to check the payload
boundary. The fixture writes through the last allowed byte and verifies
the original prefix, zero-filled gap, and new tail. A two-byte write
starting at the last allowed byte returns `EFBIG`. It leaves the file,
member bytes, and journals unchanged, including the uncommitted tail.
The full resize and cold handback passed. In a separate attempt, the
boundary check passed but a subsequent truncate returned `EIO` despite
being committed on all three voters. The holder retained its grant.

Check the first holder’s standard error after unmount. If a size change
still blocks writes, `filesystem-mount` reports it after attempting to
return the grant. The size warning is separate from the first write error.

- `--mounted --resize --reply-cut retry`: `fsync` resolves the resize,
  but the kernel may still have the old size. The holder reports that
  writes needed a remount. Wait for successful grant return before
  mounting again.
- `--mounted --resize --reply-cut abandon`: The size change remains
  unresolved. The holder reports that it did not return the grant and
  exits with an error. The next writer must remain blocked.
- `--mounted --exhaust-overwrite --exhaust-reply-cut`: The voters confirm
  that the attempted growth failed for lack of space. The holder reports
  the first write error without a stale-size warning.

<a id="unsent-write"></a>
**Distinguish a failed connection from a lost reply.** Run `voter.py`
with `--mounted --overwrite --cut-edit-connect`. The relay closes each
of the three edit connections before contacting a voter. It lets the
inode check through. An extending `pwrite` must return `EIO`. After the
relay restores the routes, `fsync` must leave the file and all three
journals unchanged. A different write on the same descriptor must work.

Add `--reply-cut retry` to test the opposite case on the same mount.
The voters commit the second successful edit, but the relay drops the
reply. Block every edit connection again during `fsync`. Both sync and
the next read must return `EIO`. Restore the routes and retry sync.
Check the bytes, commands, apply positions and member images to rule
out a second publication.

Run `--mounted --resize --cut-edit-connect` to check the send boundary
with `ftruncate`. The inode check succeeds, but all three edit connections
fail. The call returns `EIO` and `fsync` leaves the original length, bytes,
and journals unchanged. A later resize on the same descriptor commits
once and survives a cold restart. Both writers return their grants.
Only after unmount does the first holder report `SETATTR` with no pending
request and a connection failure.

On Linux `6.8.0-147-generic` with three voters in one VM, the CLI from
`tidefs/tidefs@8e9a2d3dc` appended `UNSENT` during the first sync. With
the queue fix, the file stayed unchanged. The later committed overwrite
remained pending through 12 failed connections. Another sync recovered
it without a second publication. Minority refusal, cold readback and
grant return passed.

In a separate capacity run, the first write failed at the inode check
with `UnexpectedEof` on the first route. The mount submitted no edit.
The baseline and the fixed build both reached `ENOSPC` on write eight
in the next comparison. This does not explain the earlier `EIO`.

### Independent signed check of the edit send boundary

The December 13, 2026 UTC [signed `tidefs/tidefs@a4613cc7c` receiver](../offline-transfer/README.md#signed-receiver-with-clustered-fuse-send-boundary-handling)
provided the CLI for three voters and a Linux `6.8.0-147-generic` FUSE
mount in one VM. With `--cut-edit-connect`, the failed extending write
never reached a voter. A later sync preserved the original file and
commands, and an overwrite on the same descriptor succeeded. Minority
refusal, exact cold readback, and grant return also passed.

The `--reply-cut retry` arm stopped at the journal comparison for the
first, unsent write, before the planned lost reply. Voter 1 still showed
committed index 2 while voters 2 and 3 showed index 5. No retained journal
contained a filesystem write command. Establish a common command baseline
before arming the cut and repeat both arms. This result neither identifies
an accidental replay nor qualifies the lost-reply case.

The corrected fixture waits for the same exact committed and uncommitted
command sequence on all three voters before arming the cut. It still
compares both sequences after the failed write and after sync. Both
arms then passed with the same signed CLI. In the combined arm, sync
and the next read refused while all edit connections failed. After
12 refused connections, the next sync recovered the committed overwrite
without publishing it twice. Both arms passed cold readback and grant
return.

The `FilesystemMount` theorems check when an interrupted edit can create
a pending request and that it cannot replace an older one. The Linux run
checks the actual caller and retained journals separately.

| Artifact | SHA-256 |
| --- | --- |
| Unsent-write arm | `04a7473a9cd80691fffa2511f415d1e9ddc20fddfe71e3c73188ae2c60ed7a73` |
| Lost-reply arm, stopped before the reply cut | `09628200d970a9f4d6805d03cb211d96289e4c0451ee888b23af4addb4f2bf95` |
| Combined Rocq check | `cf9fa3b039dce77bfb4d33e6fae8b34af4c739f3249c531892b5de5a6606ece7` |
| Corrected fixture, unsent-write arm | `04a7473a9cd80691fffa2511f415d1e9ddc20fddfe71e3c73188ae2c60ed7a73` |
| Corrected fixture, lost-reply arm | `12d2951e7418b1ed17bbc7255d535673f61767ee79761fa92e2e504196278baa` |

<a id="write-timeout-after-truncation"></a>
**Write timeout after truncation.** In one `--resize` run the first
write after `O_TRUNC` returned `EIO` before the planned reply cut. All
three journals contained the same four committed edits. Both root copies
on each member agreed, with the fourth edit at index 7. The holder
reported a voter timeout. This does not identify what delayed the reply.

Run `--mounted --resize --reply-cut refill` to hold the encrypted reply
to that write past the holder's deadline. The test writes bytes distinct
from the seed through the truncating open and calls `fsync` on the
descriptor opened before truncation. On Linux `6.8.0-147-generic`, sync
recovered the bytes without another journal entry or member publication.
The size fence still refused a write issued with `RWF_APPEND`, just as
it refused an ordinary write. Linux could have missed the new file
size. After all voters restarted and the holder returned its
grant, a second holder verified the inode, length and contents.

#### Fail a local write reply after commit

A QA shim replaced one successful FUSE `WRITE` reply with `EIO` for
the caller and reported `ENOENT` to the holder. This tests the holder's
reply-error path after the voters commit. It does not simulate a real
kernel interruption or a lost voter reply.

After the extending write, a retained descriptor read the exact committed
bytes, but `fsync` did not clear the write block. A subsequent write and
truncate returned `EIO` without changing the journals or members. The
same-size write control did not block the next write on the same mount.
In both runs the first holder returned its grant, a fresh holder reopened
the exact bytes after voter restart, and a new write and grant return
succeeded. The stopped journals matched across all three voters.

| Trial log | SHA-256 |
| --- | --- |
| Extending write | `db3d986583657da1db1c836628a0bde7af205e9bfb49851c7a0e5612c1aaa1a2` |
| Same-size write | `6472fec93aa4ea8c3dd1989c812b367b10e0851473558b4aa8870e0eae156d1e` |

#### Abort the FUSE connection after a write commits

On Linux `6.8.0-147-generic`, the test held the successful FUSE `WRITE`
reply until all three voters applied an extending write. The test then
aborted only its own connection through `fusectl`. The waiting `pwrite`
returned `ECONNABORTED`, and Linux rejected the unchanged reply with
`ENOENT`. The holder exited with status `1` for the connection error,
but its drained grant returned at index 7.

The original descriptor returned `ENOTCONN` before and after the
successor mounted. After all voters restarted, the successor read the
exact committed length and bytes and returned its grant at index 11.
All three journals contained only the original edit at index 5. The
test did not replace the reply or inject a holder-side error code.

Trial log SHA-256: `f4a6f6e9c20b276455d918b09acb9cc1a3fe9e92794c22e37e1df43a0372ea96`.

After a mount error, the CLI includes the grant serial and committed
release index if it confirms the return. The exit status still reports
the mount error. In the repeated abort, it reported grant 1 returned at
index 7. With only one voter available for handback, it reported the
return as unconfirmed instead. A cold majority then refused a second
writer on the original grant. Ordinary unmount still exited successfully.

#### Return a grant after an abort with full stderr

Run `--mounted --overwrite --abort-full-stderr` in a private Linux mount
namespace with `fusectl` mounted. The fixture syncs an extending write,
then aborts only its own FUSE connection. The holder must exit with status
1 and return its grant before the fixture drains stderr. A cold successor
must read the exact bytes and return without adding another edit.

Before the fix, the holder blocked writing its exit diagnostic to stderr
and did not start recall. Draining the pipe let the same process return
its grant. The request loop now makes a best-effort diagnostic write: a
full Linux stderr pipe can lose the line without delaying teardown.
This does not explain the earlier queued-mount timeout. Four matched
queued trials with full stderr completed without that timeout.

<a id="lose-the-truncating-open-reply"></a>
**Lose the truncating open reply.** If `open` with `O_TRUNC` returns
`EIO`, the voters may already have truncated the file. Keep the original
holder and mount running. If you have no open descriptor, open the mount
root with `O_RDONLY | O_DIRECTORY` and call `fsync` on that descriptor.
Only sync retries the pending edit. If sync fails, restore quorum and
retry sync. After success, close the descriptor and reopen to check the
result. A successful sync does not tell you whether the edit succeeded.
If Linux missed a size change, remount before writing again.

While the edit is pending, the mount exposes only its fixed root
attributes and a sync-only directory handle. Neither proves quorum.
The handle counts toward the 64-directory limit and never lists names,
even after recovery. Reopen for listing.

Use `--mounted --truncate-open` with one of these reply cuts:

- `--reply-cut reopen`: Close all descriptors before the failed open.
  The old CLI at `tidefs/tidefs@8d1184f83` failed to open the root. The
  new mount admitted 64 sync handles and refused the next with `EMFILE`.
  After restarting one voter, `fsync` returned `EIO`. The same handle
  succeeded after the other two voters restarted. The three journals
  agreed on one resize, and the next holder found the same empty inode.
  This passed on Linux 6.8 and 7.4-rc6 with three voter processes.
- `--reply-cut retry`: Sync a directory opened before the failure. A
  one-byte read on the retained file descriptor must return EOF.
- `--reply-cut abandon`: Unmount without resolving the edit. The next
  writer must remain blocked after restart.
- `--reply-cut syncfs`: Use a retained descriptor on a kernel that
  forwards mount-wide sync to FUSE.

To compare the two possible outcomes, run `--mounted --truncate-open`
with `--exhaust-overwrite --exhaust-reply-cut` instead of `--reply-cut
reopen`. At capacity the voters refuse the resize to zero. The caller
still sees `EIO` on open and success on directory `fsync` after quorum
returns. Reopen **without** `O_TRUNC` to inspect the file. The refused
open preserved the original length and bytes. The next write received
`ENOSPC`, and all three journals agreed after restart. With
`--small-follower`, the smaller voter replayed the same decisions after
missing the entire workload. The [signed disconnected install](../offline-transfer/README.md#recover-a-lost-truncating-open-without-a-retained-descriptor)
passed the committed case and both refusal cases on one exact CLI.

### Recover a pending edit without directory RAM

Use the runner from `experiment/cluster-directory-sync-ram` at
`tidefs/tidefs@8f4b648a3`. Run `--mounted --truncate-open --reply-cut reopen`
with `--directory-ram-pressure control` on `tidefs/tidefs@d746ecda7` and
`--directory-ram-pressure bounded` on the experiment. Give each run private
mount and network namespaces and a fresh tmpfs at `/run`.

On Linux `6.8.0-147-generic`, the runner occupied the only host RAM slot.
The stock mount still captured a listing. The candidate refused a new
listing with `ENOMEM` but read exact file bytes. After the truncating open
lost its reply, the candidate still admitted 64 sync-only handles. Those
handles kept no listing or RAM cell. With one voter online, `fsync`
returned `EIO`. Once quorum returned, the same handle recovered the exact
committed decision without a second edit. The next holder found the same
empty inode after cold restart and committed grant return.

Once the test released the slot, a normal directory handle reserved one
128 KiB dataset cell and released it on last close. The no-policy run
also preserved old and fresh listings across rename and restart, refused
minority reads, and committed handback. The focused adapter test and full
cluster-delegation Rocq audit passed. The experiment bounds retained
listings on one node; it does not qualify performance, total memory, or
cluster-wide accounting.

The limit is now in the Linux clustered mount. For the landed behavior,
run `--directory-ram-pressure bounded` as above, then run `--mounted
--shared-directories` in another private namespace without a host policy.
The current-base replay passed both runs and the full Rocq audit.

| Current-base artifact | SHA-256 |
| --- | --- |
| Full CLI | `894b0f9626ade331f27fdc23a9833335b2f3c95d08d8ff0b8b70442b1d2fcc5b` |
| Full-slot recovery console | `c3a9f75bb89c4d6c38f2833bfe19cd1383f23d8f5a2cf9a671a4544916297556` |
| No-policy console | `47289afe2aa2cf5f2cb12f2e193c1cf4c58d4bc33e85e1eb789ad35e0b97c585` |
| Rocq audit | `60aacf52e51a343b4e36b152340af7442dbe969d99ac48cd54b04e7718359fb6` |

| Original experimental artifact | SHA-256 |
| --- | --- |
| Control CLI | `f2a7213a3dfd73a53f1032661321c8cf53a68932dd5379072a357d6379fafb97` |
| Candidate CLI | `aa3dbcf290fd98b605a900f0237ed288f4685181737ad32fbf1b919c2ff7adfc` |
| Fixture | `2fbc9b17ae403da4acd09a3b1a1bede457b0be9fcdddbb520e5f36412486e3c3` |
| Control console | `0ddd2a04b51cb16992db830218641edd044e587b693b87546a1a8fc4b1accf53` |
| Candidate console | `fe6106fd2a9308b7cafe1dcff520ecc8f78dd6d12dc4570e02418b0d329b5b65` |
| No-policy console | `47289afe2aa2cf5f2cb12f2e193c1cf4c58d4bc33e85e1eb789ad35e0b97c585` |

### Clustered syncfs on the signed packaged kernel

The [signed `887aa49cd` install](../offline-transfer/README.md#local-recovery-and-administration-on-signed-887aa49cd)
passed `--mounted --reply-cut syncfs` for both rename and overwrite on its
packaged Linux `7.3.8` kernel. The three voter processes and the mounted
holder ran in one isolated KVM guest on disposable ext4-backed members.

Each test withheld an already committed edit reply. `syncfs` restored the
original descriptor before another operation could resolve it. The apply
cursors and member digests did not change during the retry. Later, with
only one voter reachable, `syncfs` returned `EIO`. The test then verified
exact data after restarting the voters and handed the grant back to a
replacement holder. This is a process and quorum recovery test, not a
physical power-loss or throughput result.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `0b5937ab9a583a1dfe7647787682ebd1d4ca0c18b502075da64ae00b8e10` |
| Installed kernel | `9ed1256dc154bdec51d9f72f67e0a58ac463c1002cfe88697d7b4503f7cfafed` |
| Guest file manifest | `9ca0ce75aa50fff85a897995d3cd318bdb2599e88db02a9e165eac42eede4e54` |
| Overwrite console | `620367b2e202d71340ef40217a25a4e58bcab0ac6b73a93f97e0668d51c67103` |
| Rename console | `440707f2c0b9d421e7e46a2f5068eb26212e8ff589d56a7755ab034b82871268` |

#### Signed clustered repeat on 333038d3e

The [signed `tidefs/tidefs@333038d3e` receiver](../offline-transfer/README.md#offline-verified-333038d3e)
passed both overwrite and rename again on the packaged Linux `7.3.8`
kernel. With the committed reply withheld, `syncfs` resolved the pending
edit on the retained descriptor without advancing the apply cursors or
changing member digests. Both arms refused `syncfs` with `EIO` in a
minority, verified exact cold bytes after all voters restarted, and
returned the grant. The rename arm also verified directory capture.
These three voters shared one isolated KVM guest; the tests do not
qualify independent failure domains or sustained throughput.

| Artifact | SHA-256 |
| --- | --- |
| Combined carrier log | `70cdd9bb57f1cbdb32308061d8b858846c06a5c1201d5b31c81a07e9dcf40d1b` |
| Overwrite and rename result | `76ddc0dce307d1072ace399db1cb537e36b86dfd7dd947de840acd9615dd0e85` |

#### Signed `syncfs` repeat after voter pre-vote

On December 14, 2026 UTC, the [offline receiver](../offline-transfer/README.md#offline-verified-0fbbd8279)
at `tidefs/tidefs@0fbbd8279a31294c41c88012c610487ecd07dd03` passed
both lost-reply arms on packaged Linux `7.3.8`. After a committed overwrite
or rename lost its reply, `syncfs` resolved the pending edit on the
same descriptor. It did not advance an apply cursor or rewrite any of
the three members. Both arms returned `EIO` for `syncfs` in a minority,
read exact cold bytes after all voters restarted, and returned the grant.
The rename arm also checked directory capture. These were three voter
processes inside one isolated KVM guest, not independent machine failures
or a performance comparison.

| Artifact | SHA-256 |
| --- | --- |
| Combined run | `e4002dd3808d3827dc2170b15f95c25fa281775b0dd14857e1f971e88e24496c` |
| Overwrite console | `dc4933fb71ab344d1749642841a80df3b4b995e277146e27fceccdbd379a61c2` |
| Rename console | `69f25719c928a7d2e46e1a8c5c30c5d37e3ed1b38f9159443a1fad6939255539` |

#### Signed mixed-carrier candidate repeat

The signed `e4aee9d04b64670854ed91da71b07526f344a9a8` candidate repeated
both lost-reply `syncfs` arms on packaged Linux `7.3.8`. `syncfs` resolved
the overwrite and the rename on their original descriptors without
republishing either edit. Both arms refused `syncfs` with `EIO` in a
minority, recovered the exact cold bytes after all three voters
restarted, and returned the grant. All three voters ran in one isolated
KVM guest. This is not a physical-failure or timed result. The separate
[clustered ublk full restart](../clustered-ublk-cut/README.md#signed-full-restart-stopped-at-block-2125)
on these same installed bytes failed.

| Artifact | SHA-256 |
| --- | --- |
| Signed bundle manifest | `ead03ac345c3d65234b336de661ef49872a8f9cd63b3d9c89958c605e5bce363` |
| Installed CLI | `2100ee877a57cb9faddc415cad6da262f6e73a598f3ab0b7b5a096f02470f231` |
| Combined run | `e8436ab66af7b593dae1d74508a020ca2915b19ef442aa8873703c118683a756` |
| Overwrite console | `620367b2e202d71340ef40217a25a4e58bcab0ac6b73a93f97e0668d51c67103` |
| Rename console | `69f25719c928a7d2e46e1a8c5c30c5d37e3ed1b38f9159443a1fad6939255539` |

#### Signed repeat on the landed mirror fix

The QA-signed `tidefs/tidefs@fab4ade97db054b4dc4ee6a7220e72e8adb54069`
package passed both lost-reply `syncfs` arms on packaged Linux 7.3.8. The
original descriptors resolved the overwrite and rename without another
publication. In a minority, `syncfs` refused with `EIO`. After all three
voters restarted, the file bytes and renamed entry were exact and the
grant was returned. All three voters ran in one isolated KVM guest.
This does not qualify separate failure domains or sustained performance.
It used the same installed bytes as the [local mirror recovery](../power-cut/README.md#repeat-on-the-exact-landed-package).

| Evidence | SHA-256 |
| --- | --- |
| Signed manifest | `d5b71a9ef08c2b2461f54c1e9e385a0526a1e5916db4362c378e76d1dd8a2ed1` |
| Installed CLI | `61e54e31fcf7c52a9c402c365bd71de499af6a2b0071cf32188543d52855ed8f` |
| Both arms | `3ac8d803ba335b0de474119700834904cc662be54856d8ee93a18da125104ca3` |
| Overwrite console | `dc4933fb71ab344d1749642841a80df3b4b995e277146e27fceccdbd379a61c2` |
| Rename console | `69f25719c928a7d2e46e1a8c5c30c5d37e3ed1b38f9159443a1fad6939255539` |

The signed `tidefs/tidefs@8cf126e28` CLI also passed both arms on Linux
7.3.8 after the clustered block frame admission change (combined run
SHA-256 `7a96d0d0c82e35bcc6519a52d6dffdf3dc4bb174faef80118952e708dc044e7b`). The same
[offline installation](../clustered-ublk-cut/README.md#signed-pair-refusal-and-uncut-restart-after-tls-moved-first)
had a separate intermittent clustered block RXE failure.

### Pause both followers before an overwrite

Run `--mounted --overwrite --stall-edit-followers`. After the inode
check, the relay holds the first edit before forwarding it to the
leader. The test stops both followers, releases the request and waits
400 ms. The leader must not log an edit, even an uncommitted one, and
the write must not finish. After both followers resume, the original
call must succeed without another edit connection or a leader change.
A second overwrite changes the bytes. Check minority refusal, exactly
two edits on all three journals after restart and both grant returns.

On Linux `6.8.0-147-generic`, the two-round voter closed the leader
connection. The write returned `EIO` and no voter logged the edit.
With [bounded rechecks](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#check-a-filesystem-edit-during-a-brief-follower-stall),
three trials passed, twice with voter 3 leading and once with voter 2.
The separate lost-reply check recovered through `fsync` without another
edit. Two `--mounted --measure-overwrite 96` runs, with zero and 13
siblings, each left the same 104 writes on all voters including warmup.
A new holder verified the bytes after restart. These runs do not explain
all earlier write failures or establish a throughput guarantee.

### Sync during follower publication

Run `--mounted --overwrite --hold-follower-apply` with a C compiler.
After the first member `fsync` succeeds on each follower, the [test
shim](cut-journal.c) holds the thread inside publication. It leaves
both processes running. All three journals must contain the same
committed overwrite and the leader must have applied it. Sync the open
file, change the bytes and sync again before releasing either follower.

Keep both followers on the first edit. With [one batch of lag](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#replicate-the-next-overwrite-during-follower-publication),
write 17 can still commit against 16 prior commits. Write 18 must reach
all three journals but stay uncommitted. Release both followers, check
that write 18 finishes in the original term and compare both root copies
on every voter. A lone voter must refuse sync. After restart, check the
same 18 edits, file contents and committed grant return.

On Linux `6.8.0-147-generic`, `tidefs/tidefs@348fe7b8a` returned `EIO`
at the first sync with voter 3 leading and again with voter 2 leading.
With the [fixed-roster heartbeat check](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#sync-while-filesystem-followers-publish-an-edit),
five runs with voter 3 leading completed that sync in 3–25 ms. All
three voters ran on one VM. Separate 96-pair runs with zero and 13
siblings passed on both builds. Throughput fell in one comparison and
rose in the other. These runs don't establish a speedup.

At `tidefs/tidefs@c201cd987`, the next `pwrite` failed twice with `EIO`
while the first sync passed. With the new data reply check, the second
write and sync took 46–212 ms in three runs of the 18-write test with
voters 2 and 3 leading. In each run the last write waited until release
and the journals agreed after restart. Separate 96-pair runs with zero
and 13 siblings passed before and after the change. These single-VM
runs isolate the stall, not the cause of every intermittent `EIO`.

#### Signed repeat with the combined CLI

On signed `tidefs/tidefs@a00ba7722`, the mounted FUSE repeat accepted
and synced the second overwrite in 20 ms while both followers still
held the first member publication. All three journals recorded 17
commits and the pending write. Write 18 waited until release, then
finished in the same term. A lone voter refused sync. A new holder
verified the cold bytes and the committed grant return.

Separate lost-reply runs on the same installed CLI confirmed the
first sync after losing the leader in 1.759 s, and confirmed both
edits on the original descriptor after a minority `EIO` without
republishing either edit. Both runs verified exact cold bytes and
committed grant return. The signed install and local recovery gates
also passed. These single-VM tests used Linux `6.8.0-147-generic`
for FUSE and do not qualify clustered ublk or sustained performance.

| Evidence | SHA-256 |
| --- | --- |
| Installed TideFS CLI | `fbe6f23e87abbdd87f986e2640d6313413c98b477c69b9e10523f760fc016fe2` |
| Fresh signed receiver and local gates | `8c26b8c5529e150cb914f86ca970cb6386c773e487c4cdd9afd8cfa4d1c8351c` |
| Follower publication held | `2819bccde1a67858e0a007982e024b3265d1dcc420f8600284900b0c3194df20` |
| Election after lost reply | `c2b29d32cf4817ea52fb0154b58c2226d39fbb0ae51a73507345dc7b870c92b1` |
| Minority refusal and recovery | `106c5d5e9880053c44df06b45604def97ff9c0d51ad001c0a3a1d43dab9d4887` |

#### Publication lag with pre-vote

With OpenRaft `0.10.2` on Linux `6.8.0-147-generic`, voter 1 confirmed
`fsync` in 56 ms and completed a second overwrite and sync in 389 ms
while both followers were still held on the first edit. Write 18 reached
all three journals but remained uncommitted behind the first 17. It
finished in the same term once the followers resumed publication.

A lone voter refused sync. Cold readback on the retained descriptor and
the replacement mount returned the expected bytes, and both holders
returned their grants. All three stopped journals contained the same
18 overwrites, ending at edit index 20.

The stock run stopped at the initial election before mounting. The
passing run used a local fixture copy that waited for both enrollment
listeners and kept the first quorum through mount. The mounted gate
and assertions were unchanged. This check does not measure sustained
overload or establish a latency bound.

| Artifact | SHA-256 |
| --- | --- |
| CLI with the directory observation report | `18f53f3da585f87782b236e1d89e0edc29fd1227c1daa9b925bdf3ed61b6527a` |
| Stock run stopped before mounting | `40ff588b1bfaae7b6de625ebe94de742e76db2226a36ed2eec7283cd52834401` |
| Passing publication lag run | `1fafec9e0739901f3e7384dc56c3a0e20e060867faeab41cd5588eed68f67fbf` |

### Deliver a success after the voter closes

Run `--mounted --overwrite --delay-edit-reply`. The relay buffers the
leader's first protected overwrite reply until the voter closes its
idle connection. It forwards the entire reply. The next overwrite must
open a fresh connection to the same leader without sending more bytes
on the retired one. After restart all three journals must agree on two
edits. A lost reply is a separate case: use `--reply-cut retry` instead.

On Linux `6.8.0-147-generic`, the old client sometimes opened a fresh
connection if the next write started late enough. In the failing run
it sent on the retired connection, opened no replacement to the leader
and returned `EIO`. All three voters retained only the first overwrite.
With the [reuse window measured from send](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#reuse-an-edit-connection-after-a-successful-reply),
both trials used fresh connections and passed cold readback and grant
return. This tests a delayed success, not arbitrary peer loss.

The separate lost-reply control passed on the third run. In one earlier
run the commit index advanced to 7, tripping the fixed-index check,
but all three journals held only edits 5 and 6 and all three mirrored
cursors read `(2, 6)`. In another, the voters failed to elect a leader
after restart. Of three attempts at 96 measured pairs with the new
build, one failed during setup, one returned `EIO` after 20 applied
edits and one passed. The old build also failed a measured write.
These runs cannot establish a throughput change or explain the other
write failures.

### Cost of durable overwrites

Use `--mounted --measure-overwrite 96` for a diagnostic comparison of
serial six-byte overwrites followed by `fsync`. It excludes eight warmup
pairs, reports pairs per second and p95, and verifies guarded bytes and
inode identity before restarting all voters. A different holder must see
the exact result and all sibling contents after recovery.

Use `--mounted --measure-overwrite 24 --trace-overwrite` to count member
reads instead of timing the calls. Add `--read-siblings 13` to fill the
directory. The [member tracer](../performance/hosted-singleton/trace.c)
needs a C compiler and counts `pread64` calls across all three voters
during the measured pairs, not physical disk reads or later catch-up.

The voter [computes both digests in one scan](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#plan-a-byte-edit-from-the-verified-files)
at admission and repeats the scan at apply. These are totals for 24 pairs:

| Siblings | `tidefs/tidefs@4854cc634` | Shared digest prefix |
| ---: | ---: | ---: |
| 0 | 6,774 calls, 30,105,600 bytes | 6,006 calls, 26,959,872 bytes |
| 13 | 14,886 calls, 63,332,352 bytes | 11,622 calls, 49,963,008 bytes |

Three pairs of untraced debug runs used 13 siblings and 96 measured
overwrites each. The middle pair ran the changed build first. Throughput
rose in each pair, from 8.9–17.2 to 15.5–19.4 pairs/s. The p95 for a
write and sync rose from 93.6 to 137.8 ms in the middle pair and fell in
the other two. All voters ran on one Linux VM. These results don't
establish lower tail latency or performance against CephFS.

#### Publication checks

Each voter [checks the old and new roots separately](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#verify-each-side-of-publication-separately).
Each check now reads selected payloads once. The same 24-pair trace
on one Linux VM measured these totals across three voters:

| Siblings | `tidefs/tidefs@147f319fe` | One pass per check |
| ---: | ---: | ---: |
| 0 | 6,006 calls, 26,959,872 bytes | 5,412 calls, 24,518,656 bytes |
| 13 | 11,622 calls, 49,963,008 bytes | 9,174 calls, 39,936,000 bytes |

With 13 siblings, three pairs of untraced debug runs reached 21.2–23.5
pairs/s before the change and 23.7–23.9 after it. Each run measured 96
pairs. The middle comparison ran the changed build first. The p95 fell
in one comparison and rose by less than 1 ms in the other two.

The member test `publication_readback_rejects_damage_to_the_predecessor`
damages an old payload after both copies of the new root reach storage.
Readback must fail and fence the owner. After the test restores that
byte, reopening at the committed position must return the new contents.

## Clustered virtiofs

For the independent-voter minority and handback history, boot three KVM
voter VMs from the installed x86-64 kernel. Use a disposable Linux host
with `/dev/kvm`, `/dev/net/tun`, `/dev/fuse`, loop devices, and fresh local
scratch mounted with device access for the fixture's loop aliases. Run
from a fresh private mount and network namespace:

```sh
unshare --mount --propagation private --net \
  python3 validation/clustered-filesystem/virtiofs-nodes.py \
  "$TIDEFSCTL" "$VOTER_KERNEL" "$BUSYBOX" \
  "$ARM64_IMAGE" "$ARM64_BUSYBOX" "$ARM64_VIRTIOFS_KO" "$OUTPUT"
```

The ARM64 guest holds its inode across a synced write, resize and rename.
Two voter VM cuts leave a minority; the guest must reject read, uncached
lookup and sync. After quorum restores, the same guest verifies the bytes
and returns its grant. All three original voter disks then cold-reopen
before a new host FUSE holder verifies the name and bytes. The fixture
checks the exact committed edit sequence and each raw member's applied
position. The VMs share a physical host; this is not physical loss.

Use `--retry` with a fresh output directory to withhold the reply to a
committed guest edit and kill its voter VM. The write reports `EIO` and
`fsync` on the same descriptor resolves the edit from the surviving
majority. The fixture checks the surviving members before and after the
retry for a duplicate publication. All three original journals and raw
members then cold-reopen with one copy of the exact edit, and a fresh
FUSE holder verifies the resulting bytes.

The `voter.py` histories below use separate voter processes.

Run this fixture as root in a disposable Linux guest with `/dev/fuse`,
QEMU for AArch64, a static AArch64 cross compiler, and an ARM64 kernel
with virtiofs built in or available as a matching module. Use a fresh
output directory on supported local storage. Use the same `tidefsctl`
binary for provisioning, all voters, the guest worker, and the host
FUSE successor:

```sh
unshare --mount --propagation private --net \
  python3 validation/clustered-filesystem/voter.py \
  "$TIDEFSCTL" "$OUTPUT" --virtiofs \
  --guest-kernel "$ARM64_IMAGE" --guest-busybox "$ARM64_BUSYBOX" \
  --guest-module "$ARM64_VIRTIOFS_KO"
```

Omit `--guest-module` if the kernel has virtiofs built in. The fixture
passes a connected QEMU control socket and a sealed memory object over a
private `SOCK_SEQPACKET` `TFS1` handoff to `cluster filesystem-guest`.
The worker has no voter-disk path. The Linux probe keeps its file open
through overwrite, resize, rename, and temporary loss of two voter
processes. It requires `EIO` on read, uncached lookup, and sync without a
majority. After recovery, it checks exact bytes, unmounts and stops the
VM. A second authenticated holder then verifies the committed name and
bytes through host FUSE. This is not a voter-machine or power-loss test.

Run again in a fresh output directory with `--virtiofs-lost-reply` in
place of `--virtiofs`. In this run the relay withholds the edit reply
without terminating TLS. The guest must report `EIO`; the test stops
QEMU and restarts the voters. It verifies one committed edit, no return,
and refusal of the successor's mount with the exact old reservation.
This case does not exercise recovering that unresolved attachment.

Run `--virtiofs-retry` in a fresh private network namespace to keep the
old guest alive and resolve the lost edit. After the write returns
`EIO`, the guest calls `fsync` on the same descriptor and reads the
changed byte. The fixture checks that retry changes no log index or
member bytes. After clean teardown, a distinct FUSE holder must read
exactly the same data.

Run with `--virtiofs-recall` to test transfer while the first VM remains
alive. The successor requests recall with `cluster filesystem-mount
--handoff-timeout 15`. It may mount only after the old grant returns.
The fixture keeps the successor mounted as the old guest attempts another
write, stops the old VM, and checks that no journal index or member
bytes changed during the stale attempt. The original guest can block
instead of receiving an I/O error after backend disconnection. Its
supervisor must stop or reset it before reusing that mount.

#### x86 guest boot check

On an x86-64 Linux host with usable KVM, add `--guest-x86-kvm` to the
handback command above. Supply an x86-64 kernel, static BusyBox, and its
matching virtiofs module if needed. The fixture selects
`cluster filesystem-guest --linux-x86-64` explicitly. This mode accepts
`O_LARGEFILE` on regular files and `O_LARGEFILE` and `O_DIRECTORY` on the
root directory. Strict and ARM64 flag handling are unchanged.

A standalone boot of `6.8.0-155-generic` reached init. With quiet boot,
the virtiofs guest also mounted, but the strict worker rejected the
first regular-file open with `EOPNOTSUPP`. With x86-64 flags selected,
the guest committed one overwrite, one resize, and one rename at
indexes 5–7. Read, lookup, and sync refused with one voter. The same
descriptor recovered when quorum returned. The guest returned grant 1
at index 9, and a host FUSE writer read the exact resulting file and
returned grant 2 at index 12. All three stopped journals agreed.

Earlier boots with `6.8.0-147-generic` did not reach attachment. Verbose
serial boot with `6.8.0-155-generic` also hit the setup deadline before
admission. The passing run used nested KVM and three voter processes in
one host VM; it does not qualify separate failure domains or power loss.

#### Lose a committed write reply on x86-64

With the same x86-64 kernel and guest tools, run `--virtiofs-lost-reply`
and `--virtiofs-retry` separately, each with `--guest-x86-kvm` and a fresh
work directory. Both runs committed the overwrite at index 8 before
the guest received `EIO`.

- **Stop the guest.** After all voters restarted, the host FUSE successor
  still found grant 1 outstanding and could not mount. The journals held
  one copy of the overwrite and no grant release.
- **Retry on the same descriptor.** Guest `fsync` confirmed the original
  overwrite without another journal command or a change to member bytes.
  The guest returned grant 1 at index 10. The host FUSE successor read
  the exact resulting file and returned grant 2 at index 13.

All three stopped journals agreed in both runs. These are lost-reply and
process-restart tests, not power-loss tests.

#### Recall a live x86-64 guest

Run `--virtiofs-recall` with `--guest-x86-kvm` in a fresh work directory.
The host FUSE writer queued at index 8. The guest worker returned grant 1
at index 9 while its VM was still running. The voters activated the
host writer at index 10. The old guest then attempted a write, but it
did not complete before the fixture stopped the VM. The attempt changed
neither the journals nor member bytes. The host writer read the exact
file and returned grant 2 at index 12. All three stopped journals
agreed, with only the original overwrite, resize, and rename.

## Dedicated Linux block members

`cluster filesystem-seed`, `cluster filesystem-enroll`, and `cluster voter`
can open a dedicated Linux block device containing an existing canonical
canonical member. Pass the device node itself, not a symlink. Both labels
must match the device capacity, and the logical sector size must divide
4 KiB. Seed and offline verification also take an exclusive local block
claim. This claim excludes other kernel claimants on that host; it is not a
controller fence, and the deployment must exclude all other access to the
storage.

To provision a device, report the logical root of the offline regular-file
seed, then install it on a dedicated, all-zero block device with exactly the
same capacity:

```sh
tidefsctl cluster filesystem-seed "$pool/$fs" \
    --canonical-member "$member" --devices "$seed"
tidefsctl cluster filesystem-install-seed "$pool/$fs" \
    --canonical-member "$member" --devices "$seed" --root "$root" \
    --target-device "$device"
```

Set `root` to the verified digest returned by the first command. The installer
preserves the source member identity, so use the source only offline and never
attach both copies as voters. The installer syncs and compares the transferred
payload before writing the two labels, and verifies the installed member. It
does not create a journal or admit the device to a roster; use
`filesystem-enroll` for that step. If installation is interrupted, the device
may be nonblank and unusable. Inspect it offline; a nonblank target is never
silently overwritten.

If the installer reports a completed install but cannot print its receipt,
run `filesystem-seed` on the installed device and compare its root with the
original. Do not reinstall it. If `filesystem-enroll --create` reports a
completed enrollment but cannot print its receipt, keep the same device and
journal and verify them with the same operands without `--create`. Neither
receipt confirms quorum or starts a voter.

## Inspect clustered filesystem reservations

Use the [reservation status procedure](../../docs/CLUSTERED_FILESYSTEM_OPERATIONS.md#inspect-clustered-filesystem-reservations).

## Recover a drained filesystem writer return

Use the [checkpoint recovery procedure](../../docs/CLUSTERED_FILESYSTEM_OPERATIONS.md#recover-a-drained-filesystem-writer-return).

The debug CLI previously panicked because the command was missing from
the local-only registry. With the registration, the command refused a
saved resize case with no drain checkpoint, both with no voters and with
a cold majority. A second writer remained blocked on the original grant.
The journals retained the committed resize without a recall, release, or
extra edit. Member bytes and the original holder state stayed unchanged.

Run the mounted fixture with `--mounted --overwrite --return-cut release
--stop-holder --check-recovered-return` to check recovery after a committed
release loses its reply. The fixture kills the original holder before it
receives the reply. With no voters running, recovery exits `2` and keeps
the checkpoint. After the two followers restart, the fixture first directs
stdout to `/dev/full`. Recovery exits `1` and reports the confirmed holder,
grant, and release index on stderr, along with the output error. Both retries
with working stdout report the same release index. The checkpoint, committed
journal commands, and uncommitted command tails stay unchanged. The successor
reads the exact synced bytes and returns its own grant.

Both Linux `6.8.0-147-generic` runs confirmed the original release at index 8.
Their log SHA-256 digests were
`76d5885469ef7c7e2c3f27b51aeef44966b8e4328b2274627897b9b3c0f0a9a4` and
`5c4ab04e99bdc7a76541ee99c393fceb1042131ad1d1a08e39b42d2484a64688`.

## Separate Linux VM recovery

Run `machine.py` in private mount and network namespaces on a Linux test
host with `/dev/fuse`, KVM, static BusyBox, QEMU, GNU cpio and gzip, OpenSSL,
e2fsprogs, and a C compiler with static libc. The kernel needs built-in
virtio PCI, block and network, ext4, devtmpfs, and FUSE. No guest has a
network connection outside the test switch. Supply a fresh output directory
for each run. Add `--raw-members` to install and enroll through private
4 KiB-sector loop mappings, then boot each voter with a separate 4 KiB-sector virtio
block member. The journal stays on the ext4 state disk. This variant needs
`losetup` and permission to allocate test loop devices and a block alias.
It checks wrong-capacity and competing-claim refusal before boot and verifies
the final raw member against its original journal after the cut. Add
`--seed-install-cut` (requires `strace`) to kill the installer during payload
writes and check that the resulting device cannot be selected as a seed.
Add `--provision-stdout-full` with `--raw-members` to lose both provisioning
receipts on the first voter, verify the existing member and journal, and
boot the clustered FUSE workload with them.
Add `--passive-status` to verify the exact live grant without holder state,
then leave one voter and check that status reports unknown. After handback,
check the confirmed empty view. The same inspecting identity then mounts,
reads the expected bytes, and returns its grant. The test also checks that
incorrect identity and a full stdout do not produce a usable report.

Add `--holder-return-cut` to withhold the first return TLS connection,
kill the unmounted holder, and show that a distinct holder still cannot
mount. Then kill the elected voter. The original holder boots with its
unchanged private state, saves the new recall round and confirms the same
exact receipt twice. The successor mounts and verifies the committed edit.

Use `--raw-members --member-mib 512 --measure-raw-frontier --expect-bounded`
to require less than 1 MiB of member reads before service and in the first
mounted edit. Use `--expect-foreign-window-refusal` to check that enrollment
verification rejects an intact seal from another voter, without changing
media. These checks do not bound Raft journal replay or certify device loss.

New enrollments publish a lifecycle leaf that requires two append-window
sectors. Normal writes reserve up to 32 frames at a time, syncing and
verifying each copy before using the credit. After a stop between edits,
an append-only voter can keep unused credit if both seals agree, both root
copies are intact and the selected cursor covers every successful edit in
the local committed journal. Otherwise, recovery skips to the greatest
intact limit. The voter never scans the reservation for reusable frames.
Re-enroll from a verified unbound seed
for this validation; the older, unbounded enrollment format cannot start a
voter on this package. This profile does not reclaim the append arena.

```sh
python3 validation/clustered-filesystem/machine.py \
    /path/to/installed/bin/tidefsctl /path/to/vmlinuz /path/to/busybox /path/to/output
```

### Clustered native VFS rename and stop

Pass `--native-holder /path/to/installed/tidefs_posix_vfs.ko` with the
matching kernel and CLI. The first client mounts as `tidefs` (no FUSE or
lower block mount); the successor uses FUSE. Run each scenario with its own
output directory:

| Additional option | Required result |
| --- | --- |
| None | After the acknowledged rename and sync, cut the leader and then the whole quorum. Verify the retained descriptor, cold bytes and acknowledged return to a FUSE successor. |
| `--minority` | Warm both names before cutting two voters. Refuse stat on either name, held-file read and stat, and both syncs. Restore quorum and verify the original descriptor and clean return. |
| `--native-owner-loss` | Kill the controller with the protected rename reply held in the test switch. Deliver it only after the cut and refuse stale observations and a second writer. |
| `--directory-cursor --minority` | Read 24-byte dot records, test a destination spanning two Linux pages, and preserve the pre-rename cursor across a real minority refusal and a cold restart. Only a new open sees the renamed entry. |
| `--native-recall drain` or `--native-recall retain` | Stop directory observations after detach. Closing the old description within the drain window allows handback; holding it past the deadline leaves the old grant held. |
| `--native-recall fault` | Hold the real `getdents64` destination fault using a separate private FUSE file. Begin recall only after its read request arrives; release it only after TideFS detaches. Check the original bytes and cursor, then close and verify clean FUSE handback. |
| `--native-staged-stop` | Stop the real controller at the exit of a successful rename staging ioctl. Stop its kernel endpoint, then require `ESHUTDOWN` when publishing that same ticket. Cut the controller and verify the old mount and a replacement both refuse service. |

Every row verifies exactly one rename on all three reopened members. The
staged test uses a parent tracer and a duplicate of the child's
control descriptor inside the VM; it does not change the production binary
or expose an operator fault flag. The fault row uses the kernel's ordinary
copy-on-write path; it requires neither userfaultfd nor a product test
hook. The native directory ABI is `getdents64` in the matching packaged
kernel; legacy actors still refuse. These rows do not qualify independent
platform fencing, timing or full clustered POSIX.

### FUSE rename, overwrite and resize

The default kills the leader VM after `rename` and `fsync` succeed. Add
`--overwrite` for `pwrite` or `--resize` for an extending `ftruncate`.
Add `--reply-cut` to withhold
the authenticated reply and kill that voter
before FUSE sees it. The original consumer must see `EIO` and recover with
`fsync` through the surviving pair: on the directory for rename, or the open
file for overwrite and resize. Both runs verify
readback after restarting all voters on their original disks, committed grant
return, and replacement writer readback. The offline check uses copies of
the disks to verify each member/journal pair contains exactly one committed
mutation. These are VM cuts on a shared physical host, not physical power cuts.

Use `--raw-members --overwrite --minority` to stop two voters after an
acknowledged overwrite and sync. The original file and directory
handles must refuse I/O (`EIO` on read, write, and both syncs). Stop the
last voter, then boot all three on their original media without restarting
the holder. The retained file handle and a fresh open must see the exact
bytes and inode. After grant return and replacement readback, verify each
cold member and journal contains only the acknowledged edit.

#### Retain handles through a full voter restart with pre-vote

With OpenRaft `0.10.2`, `--raw-members --overwrite --minority` passed
on separate Linux `6.8.0-147-generic` guests using QEMU KVM `8.2.2`.
Only voter 1 remained during the refusal check. Read, write, file
sync, and directory sync returned `EIO`. The test then stopped voter 1
and restarted all three voters on their original raw members without
rebooting the FUSE holder. The retained descriptor and a fresh open read
the exact bytes and inode. The original and replacement holders both
confirmed grant return. Every cold member and journal verified exactly
one overwrite, at index 3.

| Artifact | SHA-256 |
| --- | --- |
| CLI from `tidefs/tidefs@c5a796096` | `b8fc4aa8a4f5bc9e26432fa59f08c4cf1339e9ce4e59df6613716c65f311a825` |
| Successful raw minority and restart log | `72b4fdb71b06aad93de446cf77ebdb3b6d04ea8c26de17bdaf7c9890ec392466` |

This source-build trial used VM stops on one physical host. It does not
qualify a signed package, physical power loss, or a time to recover.

#### Reopen an older clustered filesystem after a committed rename

After all OpenRaft `0.9.26` voters and the original holder stopped,
the test copied their three member and journal pairs. The agreed
journal ended at term 3, index 7, with one committed rename and the
original holder's grant return. OpenRaft `0.10.2` reopened all three
pairs without bootstrapping and committed term 4 at index 8. A new
FUSE holder listed only `renamed`, read the exact bytes, and returned
its grant. The previous committed commands and every member's bytes
were unchanged. An old-version control on separate copies also passed;
its quorum resumed in term 3. This tests a cold switch, not a rolling
upgrade or downgrade.

| Artifact | SHA-256 |
| --- | --- |
| Cold cutover and readback log | `6e1999e6846e410d622027012bf586cd8b002126a42e169c0d016cd77aea37b1` |
| Same-version control log | `2b2f131d42d8b35f9dd05dd51219ced49f41b990c75b7b91719432935c309b53` |

#### Interrupt follower replay

Use `--raw-members --replay-cut` for a second crash during recovery. The
first cut stops one follower before the catalog-changing backup descriptor
write. Its original journal already contains the committed edit, while the
other two voters acknowledge the mounted edit and sync. The second cut
restarts that follower on its original disks and stops it during cold
replay, after the new backup has synced and read back but before the
primary is written. The VM-only preload shim checks the device and catalog
placement so it does not stop at an allocator-only takeover. The runner
compares the committed edit across both cuts and checks the exact backup
sector survives and is mirrored on the final restart. It also checks the
surviving and cold quorums, clean grant return, fresh mounted readback and
each member's apply cursor. Run `--measure-raw-frontier` separately.
Add `--abandoned-frame` to plant a nonzero
frame within the original voter’s reservation after the first cut. The
second cut checks that replay placed the new catalog beyond that reservation
and did not overwrite the abandoned frame.

Add `--repair-full-window` to interrupt the same edit twice before the
backup root is written. Both cuts must leave exactly the same committed
edit pending. After the first 32-frame window, give the voter space for
two attempts. Each needs one allocator and five rename frames or six byte
edit frames. Verify the untouched abandoned frames, then cut between root
copies on the last attempt. The entire arena must be sealed. The next boot
must repair only the missing primary sector, without allocating another
generation. The test compares the full image. Add `--repeat-replay-cut`
to give the voter one more attempt and cut it once more before selection.
The extra attempt tests the retry cost beyond the two-cut guarantee.

To interrupt two different edits, run `machine.py` with `--raw-members
--overwrite --replay-cut --repair-full-window --split-replay-cut`. After
five synced overwrites, only two frames remain in the first window. Cut
the sixth overwrite before the backup root is written. Its refill must
leave at most 32 frames at risk, including the two already submitted.
Restart the same voter and check that replay takes seven frames and skips
the abandoned region. Cut the seventh overwrite on that voter at the same
point. Check its journal against the first six edits, then run the exact-fit
replay and root repair checks. Each member starts with 108 frames after
enrollment: 42 for the seven edits and 33 for each of the two interruptions.
Bootstrap withholds exactly the 66 frames needed for the two cuts here.

#### Full-window follower replay with pre-vote

On Linux `6.8.0-147-generic` guests with QEMU KVM `8.2.2` and
OpenRaft `0.10.2`, the raw-member overwrite passed plain replay,
full-window repair, and full-window repair with a lost edit reply.
All three passing runs used `--replay-voter 2`. Each ended with one
committed overwrite at index 3 on all three original members.

In both full-window runs, the extra cut stranded seven frames. The last
attempt filled the arena and stopped after writing the backup, before
writing the primary. Cold recovery changed only the missing root sector.
With the edit reply withheld and voter 1 stopped, the pending read and
sync returned `EIO` in the minority. The holder then synced the original
descriptor and returned its grant through voters 2 and 3, without
voter 1.

An earlier full-window run failed in the mounted consumer before the
fixture saw the overwrite and sync acknowledgment. An earlier lost-reply
run verified the exact committed edit at index 4 and the minority sync
refusal, but the follower stalled before the replay marker. Its last
reported stage was `virtual filesystems ready`. The passing runs do not
explain either failure.

| Artifact | SHA-256 |
| --- | --- |
| CLI from the status diagnostic test | `503699a49925c0698c2d292008707661bcf34dd69e6315223bc96447eacb88b5` |
| Plain replay log | `4928dbf7e5cb7fe60017ce2bf4379f829a558e24797d23b74a5ad19099cad6ba` |
| Full-window repair log | `c0e4003835703fd5b3fb611d45248838acdf038fd0527331b347b17bce9c56e9` |
| Full-window lost-reply log | `f6ccaac115346d844e11729e1b7e4cb6ff5914c1b86e81bc92b75ae2901ebce9` |

#### Interrupt two different overwrites with pre-vote

With OpenRaft `0.10.2`, Linux `6.8.0-147-generic`, and QEMU KVM `8.2.2`,
the split replay check passed without a lost reply. Voter 2 abandoned 32
frames at the sixth overwrite and replayed it in seven. The seventh
overwrite used the remaining arena space. After the cut between root
copies, cold repair changed only the missing root sector. All three
members contained exactly seven committed overwrites through index 9.
The original and replacement holders read the expected bytes and returned
their grants.

In the lost-reply run, the same voter replayed the sixth overwrite, and
the minority refused pending read and sync after the seventh reply was
lost. The follower reached the cut between root copies. After quorum
returned, the holder failed the first `CHECK` before reporting a
successful sync and exact readback. The serial log did not identify
which operation failed. Two runs with added consumer diagnostics timed
out at initial quorum, before the holder started.

The consumer now logs syscall errors and distinguishes them from short
reads, payload mismatches, and inode mismatches. A regular-file control
passed, and separate injected `fsync` and `pread` errors produced the
expected diagnostics without reporting a successful check. These local
checks validate the diagnostics, not clustered recovery.

A trial with the same CLI and cuts passed after the fixture waited for
voter 3's enrollment listener before starting voter 2. A local QEMU
monitor was enabled for timeout diagnostics but was not used. After the
seventh reply was lost, the original descriptor synced through voters
2 and 3. That pair returned the grant without voter 1. Cold recovery
changed only the missing root sector, and all seven committed overwrites
through index 9 survived on all three original members.

Two other staggered trials, with one and two vCPUs per guest, started
voter 2 first. Both stopped before quorum with no serial output from
voter 3. The passing run does not explain those boot stalls or the
earlier first-check failure. The default fixture and its replay checks
are unchanged.

| Artifact | SHA-256 |
| --- | --- |
| CLI from the status diagnostic test | `503699a49925c0698c2d292008707661bcf34dd69e6315223bc96447eacb88b5` |
| Split replay log | `700e20450aae822c93330b38fa96c986065374c5de09484fdd58df6850a48427` |
| Split replay with lost reply, failed first `CHECK` | `fc5328b08a52835f6518a336534eef161671c5e39c3fa031dff44a69b9742db6` |
| Split replay with lost reply, passed after staggered boot | `d6b927f242d661ba76102a901924a85c7d56adeae601d3f9339ce61aa12735bf` |

#### Combined clustered FUSE build

On Linux `6.8.0-147-generic` guests with QEMU `8.2.2`, the raw-member
rename passed with the clustered FUSE changes through
`tidefs/tidefs@27ba6f3d0`. The test stopped voter 1 after `rename` and
`fsync`, checked cold readback and committed grant return, then verified
one committed rename at index 3 on all three original members.

The other cases did not reach a FUSE operation:

| Case | Guest execution | Last observed stage |
| --- | --- | --- |
| Lost warm overwrite reply | KVM, three runs | Two timed out waiting for the initial majority; one timed out waiting for enrollment listeners. |
| Resize | KVM, two runs | One timed out waiting for enrollment listeners; one timed out waiting for the initial majority. |
| Lost warm overwrite reply | TCG | The guest kernel reported an IO-APIC timer panic. A diagnostic repeat with `noapic` timed out before the listeners. |

The KVM serial logs included both silent guests and voters that reached
their listeners without confirming a majority. The runs do not establish
why those guests stopped progressing. These cases remained unqualified
on that build.

| Artifact | SHA-256 |
| --- | --- |
| Tested CLI | `0799ac967fd05ff433551e3822afa70318e71ff6688c88d94a3aa56bb64dfa9c` |
| Successful raw rename log | `af69553968cd89507f6a1c75a85927a6f62622ffaf621c5024c1a8138507b132` |

With the clustered FUSE changes through `tidefs/tidefs@2d04e8b7f`,
including OpenRaft `0.9.26`, all three raw-member cases passed on the
same Linux kernel and QEMU KVM setup:

| Case | Verified history on each of the three original members |
| --- | --- |
| Rename after acknowledgment | One rename at index 3 |
| Resize after acknowledgment | One resize at index 3 |
| Lost warm overwrite reply | Two overwrites, last at index 4. The second durable reply was withheld on the same TCP connection. |

All three runs checked cold readback and committed grant return. The
fixture now reports the last serial stage per guest on timeout, so a
silent console, a guest in init, and a live voter listener are distinct.
The markers do not change boot or election settings, and the passing
runs do not explain the earlier stalls. These are source-build VM tests,
not signed package or physical power-cut qualification.

| Artifact | SHA-256 |
| --- | --- |
| CLI for the three passing cases | `79f6a8462d9dc4b454ba51ee56632bad9731dec3f89f9e1b63f5610b12c5f273` |
| Lost warm overwrite reply log | `897adbbdf8c349b378169787a272d552ccff0e32e9f4e5056acbb9c607624208` |
| Resize log | `70d2b3648014069d845a8b3828cc240c0ec6426c72577f12b4dc4252fedcfe49` |

#### Overwrite reply loss on Linux 6.8.0-155

With the clustered FUSE sources through `tidefs/tidefs@134b26124`, run
`machine.py --raw-members --overwrite --reply-cut` on Linux
`6.8.0-155-generic` guests. The switch withheld the committed overwrite
reply and stopped voter VM 1. The original FUSE descriptor saw `EIO`,
recovered the write through the surviving pair, and read the exact bytes
after all three voters restarted. The original and replacement holders
both returned their grants. Each original raw member and journal
verified exactly one overwrite at index 3.

This verifies the ordinary reply cut, not reuse of an authenticated
TCP connection. In two separate `--warm-reply-cut` runs, the second
reply arrived on a new connection and the warm-stream assertion failed.
Another ordinary run stopped before FUSE started: all three listeners
came up, but no voter reported a fresh majority before the deadline.
These are VM cuts on one physical host, not power-loss tests.

#### Classify startup stalls from the saved VM disks

The saved `6.8.0-155-generic` state disks distinguish three runs that
stalled before mounting FUSE:

| Last reported stage | State recovered from disk |
| --- | --- |
| All three voter listeners ready; no fresh majority | Voters 1 and 2 stored the term 10 blank entry at index 2. Voters 1 and 3 saved different votes in term 11. No voter recorded a committed entry. |
| Bootstrap voter silent; both followers listening | The bootstrap disk had no record of mounting `/state`. All three voter journals had no vote or entry. |
| Fresh majority reported; holder silent | All three voters recorded the commit at term 5, index 3. The holder disk had no record of mounting `/state`. |

The inspection ran ext4 recovery on copies and verified that the
original disks were unchanged. A missing mount record does not identify
where the guest stopped. Capture early guest boot for the silent cases
and trace replication and commit for the all-listeners case. No boot
or election settings changed.

State summary SHA-256:
`c318864e1392d55f540743c343cde177d2347ddc5fe9e1e110a28d24fdf23a6b`.

#### Capture a stall before guest init

A disposable copy of the `6.8.0-155-generic` fixture added a private
QEMU monitor and an early serial console. With the monitor alone, two
silent voters still showed `running` at the enrollment deadline. That
status did not establish that either guest was making progress.

With early serial output, all three voter listeners came up and a voter
confirmed a fresh majority, but the holder timed out before the init
marker. Its console showed the state disk being detected and ended
during the kernel's certificate-loading messages. The last line does
not identify what stalled the guest.

One repeat of each configuration (unchanged, monitor only, and monitor
with early console) passed the ordinary overwrite reply cut and cold
readback. A separate unchanged run timed out during host-side member
enrollment, before QEMU started. The diagnostics exposed the pre-init
boundary but did not make boot reliable. No fixture defaults, deadlines,
or election settings changed.

The early-console timeout log has SHA-256
`7b4d0499d7395e47877470b4eec6fabe8f23ac4a75ac44b4ba12399f21e84fc9`.

#### Trace startup forwarding and reopen the stalled voters

Five startup-only runs began with enrolled disks and empty journals.
All three voters committed index 1 in every run. The switch reported
no send errors for the traced ARP and voter TCP traffic. One successful
run forwarded 106 TCP resets, so resets alone do not identify a stall.
A successful switch send does not prove delivery inside the guest.

Copies of the voter disks from the all-listeners, no-commit run reopened
without bootstrapping. Voters 2 and 3 committed term 12 at index 3, and
voter 2 reported a fresh majority before any holder started. Voter 1
still had no commit at cleanup. The member copies matched the originals,
and the original disks were unchanged. This shows the saved state could
recover, not why the first run stalled. The reopen trace has SHA-256
`834ff62949839e2a077db47f3af019c7eeef9687dfdfbefc40802b9fb7a214c1`.

#### Warm-stream send age

In a diagnostic repeat without the `fsync` between writes, the switch
measured 262 ms from the first edit request to its reply. The client
checks a 100 ms reuse window from the send, so the first reply was
already too late for reuse. The second edit used a new connection.
Two instrumented runs with the intervening `fsync` stalled before
the mount; neither measured the synchronized path. This explains
non-reuse in the diagnostic run, not the earlier VM stalls.

### Lost reply during follower replay

Run `machine.py` with `--raw-members --replay-cut --repair-full-window
--reply-cut --replay-voter 2`. The default edit is rename. Use `--resize`
or `--overwrite` for a file edit. Add `--split-replay-cut` to the overwrite
case to interrupt two different edits and lose the seventh reply. Use a
fresh output directory for each run. Do not combine this case with
`--warm-reply-cut` or `--repeat-replay-cut`.

The switch withholds the final edit reply. Once the chosen follower has
staged the edit but not written its backup root, the runner stops both
that voter and the sender. The original mount must report `EIO` on the
edit, a pending read and a sync with only one voter. Check the same
committed entries on both stopped disks: the sender must have applied
the edit and the follower must still be one edit behind.

Recover the follower with the cuts described above. Check the applied
count and last edit index at each cut. The same file or directory handle
must sync through the repaired pair. Restart just that pair, verify the
held file and return the grant before starting the old leader and a
replacement writer. Compare the repaired member against the image from
between root copies, both after sync and at the end. Only the missing
primary sector may change. Check each final cursor against the full edit
list, not just a valid prefix. A duplicate edit or a committed space
refusal fails the run.

Repeat with `--replay-voter 1` and `--replay-voter 3`. If the chosen voter
leads at startup, the runner stops it and waits for a new majority before
rejoining it and mounting. Check the reported pairs: choosing the replay
voter does not determine which other voter will win the election.

### Measure retained file reads

Run `voter.py CLI NEW_WORK_DIR --mounted --overwrite --measure-read trace`
to count `pread64` calls on the three voters' member files. The test
measures five batches of 64 calls: reads of the same 442-byte file,
`stat` on that file, `stat` on a missing name, fresh directory listings
and `fsync` on the clean file. This uses the [member tracer](../performance/hosted-singleton/trace.c)
and needs a C compiler. It measures requests to the kernel, not physical
disk traffic. Use `--measure-read time` in a fresh directory for 512
calls per batch without the tracer. Both modes check every reply, then exercise
overwrite, minority refusal, cold readback and grant return.

On one Linux VM the build at `tidefs/tidefs@867752e37` issued 1,472
member reads for 6,553,600 bytes. [Selecting the range during verification](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#read-an-inode-from-the-verified-filesystem)
reduced that to 1,024 reads for 4,718,592 bytes. Each application read
saved seven 4 KiB reads. The voter still checks the entire filesystem.

Three pairs of untraced runs used the same debug build settings. The
first and third pairs ran the original build first. The second reversed
the order. The latency ranges overlap, so the trace result doesn't
establish a consistent speedup.

| Build | Reads/s | p50 (ms) | p95 (ms) |
| --- | ---: | ---: | ---: |
| Original | 185.9–324.7 | 2.964–3.833 | 3.176–10.053 |
| Range from verification | 197.0–352.4 | 2.647–3.508 | 3.506–10.521 |

#### Cost of unrelated files

Add `--read-siblings 13` to either read measurement to fill the names
leaf. Each sibling repeats a different byte 4,032 times. The next holder
checks all sibling contents after the overwrite and cold restart.

On one Linux VM, [splitting the retained data checks](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#check-each-retained-payload-once)
reduced the cost of each extra file from two member reads to one. The
table shows member calls and bytes per 442-byte application read, based
on 64 reads of the same file at each directory size.

| Other files | `tidefs/tidefs@cd40b38ac` | Split verification |
| ---: | ---: | ---: |
| 0 | 16 calls, 72 KiB | 15 calls, 68 KiB |
| 6 | 28 calls, 120 KiB | 21 calls, 92 KiB |
| 13 | 42 calls, 176 KiB | 28 calls, 120 KiB |

With 13 siblings, three pairs of untraced debug runs reached 75.5–283.5
reads/s before the change and 79.7–313.9 after it. Each run measured 512
reads. The p95 ranged from 3.705 to 36.750 ms before and 3.363 to
38.135 ms after. These runs don’t establish a latency improvement.

#### Cost of name lookup

The voter [resolves a name during verification](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#look-up-a-name-during-filesystem-verification)
instead of rereading the directory. These counts include all member reads
for one `stat`, not just the FUSE lookup request. The test checks the
inode, size and link count for a hit and requires `ENOENT` for a miss.

| Siblings | Result | `tidefs/tidefs@c7ca67e09` | Lookup during verification |
| ---: | --- | ---: | ---: |
| 0 | Hit | 56 calls, 248 KiB | 49 calls, 220 KiB |
| 0 | Miss | 40 calls, 176 KiB | 34 calls, 152 KiB |
| 13 | Hit | 121 calls, 508 KiB | 101 calls, 428 KiB |
| 13 | Miss | 92 calls, 384 KiB | 73 calls, 308 KiB |

With 13 siblings, three pairs of untraced debug runs reached 88.9–93.9
hits/s before the change and 98.5–98.7 after it. Misses rose from
128.4–136.4/s to 145.0–145.2/s. The middle pair ran the changed build
first. Each retained read still took 28 member reads. All three voters
ran on one Linux VM. These results do not measure scaling across hosts.

#### Listings and clean file sync

Each voter [checks retained data once per observation](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#verify-listings-and-barriers-in-one-pass-per-observation).
The listing test opens the directory each time and checks every name in
order. The clean `fsync` test measures the quorum check without a pending
write. With 13 siblings, each listing still took five times as many
member reads as one sync.

| Siblings | Operation | `tidefs/tidefs@10292c34c` | Single pass |
| ---: | --- | ---: | ---: |
| 0 | Listing | 97 calls, 428 KiB | 75 calls, 340 KiB |
| 0 | Sync | 19 calls, 84 KiB | 15 calls, 68 KiB |
| 13 | Listing | 227 calls, 948 KiB | 140 calls, 600 KiB |
| 13 | Sync | 45 calls, 188 KiB | 28 calls, 120 KiB |

Three pairs of untraced debug runs used 13 siblings and three voter
processes on one Linux VM. The middle pair ran the changed build first.
Median listing times fell from 18.370–23.947 ms to 16.260–17.034 ms.
Median sync times fell from 3.466–3.631 ms to 3.153–3.397 ms. Sync p95
rose from 5.071 ms to 10.909 ms in the middle pair and fell in the
other two. These runs don’t establish lower tail latency.

### Low-capacity FUSE

Run `voter.py --mounted --exhaust-overwrite` for the low-capacity FUSE
case. Once the mount runs out of space, another overwrite and a one-byte
extension must return `ENOSPC` without changing any member bytes. Between
those two refusals, truncate to the current length by descriptor and by
path. Both calls must succeed without advancing the log. Existing file
descriptors, sync, cold readback and grant return must still work.

Use `--mounted --resize` to check that a second `O_TRUNC` on an empty
file adds no resize record. With `--reply-cut retry`, the same-length
request must still fail after a lost resize reply leaves the kernel size
uncertain. Use `--mounted --overwrite --reply-cut retry` to check the
same refusal while an overwrite is pending. A lone voter cannot confirm
the length even when it matches.

Add `--exhaust-reply-cut` to lose the reply to a refused extension. With
three equal members, the test stops the leader and one follower after all
three journals commit the refusal. A lone voter must refuse `fsync`.
Restarting just the follower restores a majority, but reads on the same
descriptor must still fail until a second `fsync` resolves the pending
request. The file size must stay unchanged, and the next write must get
its own `ENOSPC` decision rather than `EIO`.

In two trials on one Linux VM with the [staggered voter timings](#repeat-elections-after-a-split),
voter 3 led in term 2. The extension was operation 8 at log index 11.
Voters 1 and 2 committed operations 9 and 10 in term 3 at indices 13 and
14. After restart all three journals agreed on the request IDs, operands,
roots and log positions. The three refusals left the members unchanged.
The [disconnected-build repeat](../offline-transfer/README.md#clustered-fuse-recovery-ce796359)
also passed two lost growth refusals and four same-descriptor recoveries
after a minority sync refusal.

The [small follower variant](#follower-replay-capacity) instead holds an
election *before* the refusal and keeps that follower offline through
all three decisions.

Admission checks the leader's current space and the replay limits recorded
at bootstrap. For fresh append-only voters those limits exclude the
[two-cut reserve](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#reserve-replay-space-for-clustered-filesystem-edits).
Reopening an earlier journal does not add a reserve. To test against a
prior build lacking one or both checks, pass `--prior-bootstrap-cli PATH`.
The runner checks that mixed startup fails in both directions before any
journal changes, then bootstraps the same members with the current build.

### Follower replay capacity

The `--cold-takeover` controls use the real replay path to consume space
before testing shortfalls beyond the two-cut reserve. Twice, the test stops
voter 2, restores the exact pre-edit root sectors and replays the first
overwrite from the committed journal. It never rewrites the enrollment
limit. These are constructed images, not physical power cuts.

Run `voter.py --mounted --cold-takeover overwrite` to leave six free
frames beyond a stopped follower's sealed append window. The follower has
already applied every edit in its local journal. It must resume inside the
window, catch up on a second overwrite, reopen and serve the synced bytes
with the leader down.

Use `--cold-takeover torn` to invalidate one seal before catch-up. Skipping
the window costs one allocator frame, leaving five for a six-frame edit.
Replay must refuse with `NoSpace` without changing the member. Restoring
the seal can't make the window safe: the unapplied edit is now in the
local journal. With `--cold-takeover rename`, the five-frame rename must
fit after takeover despite the damaged seal. Each run checks readback on
the original descriptor and grant return.

After the completed window reopens, the overwrite test stops the leader
named by the current journals and leaves voter 2 in the surviving pair.
An earlier readiness line does not identify the leader at this cut.
Both overwrite runs and the rename control passed with the combined
build through `tidefs/tidefs@78f7abaa3`. A separate 18-frame control
returned `EIO` on the replacement mount while the voters were campaigning.
Two subsequent trials with each fixture version passed on the same VM.

Use `--cold-takeover suffix-short` and `--cold-takeover suffix-fit` to
check an overwrite, a rename and a refused overwrite. With the follower
offline, the test syncs both edits and requires `ENOSPC` on the next
write. It waits for the follower to catch up, stops it and restores its
earlier root sectors. The committed journal, both seals and all staged
frames stay intact.
This constructs an interrupted replay image, not a physical power cut.
Takeover needs one frame, the overwrite six and the rename five. The
refusal consumes no member frames. With 11 frames beyond the seal,
startup must refuse without changing a byte. With 12, both edits must
replay and the full member must reopen again.

Add `--small-follower` to `--mounted --exhaust-overwrite` to make only
voter 2 an append-only member with 108 frames after enrollment. The two
8 MiB voters elect a leader first. Seven overwrites must sync. The eighth
must return `ENOSPC` and leave every member unchanged. The test stops all
voters and restarts only the small voter and the other large voter. The
pair must read the last acknowledged bytes on the original descriptor and
return the grant. After all voters restart, a new writer must read the same
file.

Add `--exhaust-reply-cut` to that run to check bootstrap with a missing
peer, then stop voter 2 for the entire write workload. The large pair
must reelect after seven edits and still refuse the eighth. The test
drops the first refusal reply, resolves it with `fsync`, and checks that
the returning voter replays every successful edit before leader loss.
Add `--one-short` to give the small voter 107 frames instead. The large
pair must refuse the seventh overwrite, leaving the first six readable.
With `--exhaust-reply-cut`, the election follows the sixth sync instead
of the seventh. Neither the election nor a retry can renew credit.

For `--small-follower --exhaust-reply-cut`, the two large voters must
agree on the current leader before the refusal. The exact refusal must
commit in that term. After voter 2 replays the seven writes and the
refusals, restart it with the other large voter, leaving the refusing
leader down. On the combined build through `tidefs/tidefs@78f7abaa3`,
both trials recovered the existing bytes and returned the grant. One
excluded voter 1; the other excluded voter 3. The online overwrite and
`O_TRUNC` lost-refusal controls also passed. All four checks passed
again with the longer pre-edit retry from `tidefs/tidefs@d55536629`.

Run `voter.py --mounted --reclaim-peak short` with an 18-frame arena
on voter 2. A single empty file keeps the seed graph at seven frames.
With that voter offline, sync a six-frame write and require `ENOSPC` on
a second write without changing any member bytes. The remaining five
frames must pay for a rename. Check both edits after voter 2 returns,
after the leader stops and after a cold mount.

Use `--reclaim-peak fit` instead to give all three voters 19 frames each.
The second overwrite needs three holes and the last three append slots.
Run 96 synced writes, including 70 with voter 2 stopped. Check inode and
bytes across catch-up, leader loss and a cold mount. The
[member test](../../crates/tidefs-local-member/tests/filesystem_voter.rs)
also restores the pre-selection roots of the second write without moving
the seals. Takeover and retry must work with no free append slots.

`voter.py --mounted --reclaim-follower` uses a smaller reclaimable member
for voter 2. A fixed-size overwrite workload fills that voter's append
area, advances while it is stopped, and then checks catch-up with the same
member and journal. The test stops the large leader and checks that the
remaining pair can read the last fsynced bytes and continue writing. This
case does not migrate an append-only member or admit an oversized live set.

The leader cut uses the current committed vote in all three journals,
not the first readiness line. One 19-frame run stopped voter 1 after
voter 3 had taken over. The surviving pair already agreed on term 4,
so the test timed out waiting for another term. With the cut corrected,
two 18-frame runs refused the excess overwrite without changing member
bytes, and two 19-frame runs completed 96 synced writes. A 64-frame
follower also caught up and served through leader loss. These runs used
the combined clustered FUSE build through `tidefs/tidefs@78f7abaa3` on
one Linux VM. They do not change the replay or election rules.

Add `--reuse-cut` to `machine.py --raw-members --replay-cut --overwrite`
to test slot reuse on a compact reclaimable member. Seven fsynced writes
leave too little append space for the eighth, which stages six frames below the
previous frontier. The fixture kills the follower VM before the backup
root write and verifies its prior graph from a read-only block device. It
kills that VM again before the replayed primary write, then checks that
cold recovery changes only the missing root sector. All eight committed
records must match across voters. The original FUSE descriptor and the
replacement holder verify the final synced bytes. These are VM cuts,
not physical media power-loss tests.

#### Compact follower catch-up with pre-vote

With OpenRaft `0.10.2`, the 19-frame case completed 96 fsynced
overwrites, including 70 while voter 2 was stopped. Voter 2 caught up
on the same member, then served with the remaining voter after voter 1
stopped. The retained descriptor and cold successor read the expected
bytes, and both holders returned their grants. All three journals
contained the same 96 overwrite records, through edit index 100.

The first 19-frame run stopped on overwrite 21 with `EIO` and an
unexpected EOF while awaiting the edit reply. The stopped journals
contained the first 20 overwrites on the live pair and no record for
overwrite 21. The holder reported the outcome as unresolved and did
not return the grant. Two early 18-frame runs did not reach the expected
`ENOSPC` check: one failed on `fstat` before any edit, and one stopped
at the election before mounting.

The successful run used a local fixture copy that waited for enrollment
listeners and skipped the preliminary cold-pair check. The mounted
checks and deadlines were unchanged.

A focused 18-frame follow-up kept the initial three-voter election
through mount. With voter 2 stopped, the live pair published the first
overwrite. The second returned `ENOSPC` and left all three member images
unchanged. Voter 2 replayed the accepted write and subsequent rename,
then served the accepted bytes with the remaining voter after voter 1
stopped. The retained descriptor and cold successor read the same bytes,
and both holders returned their grants. All three journals agreed on the
accepted write, capacity refusal, and rename at indices 3, 4, and 5.

These are mounted process tests. They do not qualify independent
raw-member crash recovery or explain the earlier `EIO`.

| Artifact | SHA-256 |
| --- | --- |
| Successful 19-frame run | `4e82634728f5efbc9df49508e6928554cb3121a6cf2b0da4607a7872c6df2a04` |
| 19-frame write failure | `679b54f8958e763539ab6363da26e5fb1507cd9f607f0aef4b70079030f8bcb3` |
| Successful 18-frame run | `b49a20852a159a7c9f90fa7c686f96e2c895501ac9d9b81f30a19fd3e949f511` |

#### Reused-frame replay with pre-vote

Three `--reuse-cut --replay-voter 2` attempts with OpenRaft `0.10.2`
stopped before the FUSE holder started. In the first KVM run, all three
holder listeners started. The saved journals showed votes for voter 2
in term 8, but the committed position remained term 1, index 1. In a
software-emulation control, voter 3 produced no serial output. With
early console logging enabled in the final KVM run, voter 3 printed
kernel initialization messages but did not reach the fixture's init
marker. None of these runs reached the reused-frame cut. They do not
qualify reused-frame replay on this build or identify what stalled boot
or the first election.

| Artifact | SHA-256 |
| --- | --- |
| KVM quorum timeout log | `f59a69a81d2422466079ebe10ee9d0752988bb27513ee4fdc8b6de018bce474e` |
| Software-emulation control log | `a8677d7be6e6e17b7debcea0793df167bc67eb3280b6ebba1ec398936fd8fa54` |
| KVM early-console run log | `16ffe71ea42113e7eb1ce11e32141d6f132c681e7438aa9aaf5911e09d7fef0d` |

The stalled voter 3 image and a voter 3 image from the passing split
replay run both reached their holder listeners under KVM when booted
alone. Each probe reused the original initrd, copied the member and
state disks, and measured host time from QEMU launch. The former
reached its listener in 7.779 seconds and the control in 7.383 seconds.
When booted side by side on disconnected virtual networks, the same
images reached their listeners in 16.783 and 15.587 seconds. The boot
stall did not recur. These controls did not run an election, mount FUSE,
or test replay. The clustered fixture's boot deadline is unchanged.

Two follow-up runs pinned each QEMU guest to its own host CPU set.
Both stopped voter 2 after it staged six reused frames, with the prior
roots still intact and verifiable read-only. Both then stopped voter 2
again after it published the replayed root to the backup slot only.
The original descriptor reported the expected bytes through the
surviving pair in both runs.

In the first pinned run, all three restarted voters reached their
listeners but the cold majority check timed out. The repaired primary
root matched the saved backup. The second run staggered the cold boots
within the same 45-second budget. The original holder completed cold
readback and returned its grant. Comparing the complete member image
against the saved pre-repair image showed that only the missing 4 KiB
primary root sector changed. Read-only verification after each run
confirmed the same eight committed overwrites on all three members.

The replacement holder in the second run timed out before mounting.
The stopped journals all showed the original release at index 13 and
no successor acquisition or queued request.

A separate cold restart used byte-for-byte copies of the three repaired
members and their voter state disks. The voters formed a majority without
bootstrap. The successor used its original certificate and a fresh holder
state disk, read the expected bytes, and returned its grant. All three
journals recorded the same successor acquisition at index 15 and release
at index 17. Read-only verification confirmed all eight edits and both
copies of the repaired root. The test did not change the copied member
images or the original saved media. It did not explain the earlier timeout
or complete the uninterrupted fixture run.

| Artifact | SHA-256 |
| --- | --- |
| Pinned run with cold majority timeout | `5989a673dc8de86619c03f10af95ec5d5cf0f89165fdda5b1c4859ab4a1624a8` |
| Pinned run with staggered cold boot | `3c865d7f86e7cde0546bb1539fd2513c6e5bb7e3c8a76ebf6942c4b4035ab0d9` |
| Staggered run's original holder log | `cef13a99e5906ad6a59e09842c5a7c4bfe88b5a52e770b505469ae78e39f183d` |
| Staggered run's replacement holder log | `b47818a24dfca2ee4387bcc1e0bc8aa17e198ba31fd1bed8832a43e4b2bd7df4` |
| Successor using copied repaired media | `79675da4d4d5f74de211c638241cd79034585de442d108493bfa5c6dfd059464` |

#### Holder diagnostics before a VM cut

The guest now writes holder stdout and stderr to the serial console
instead of saving them in `/mount.log` until an error. Read the host's
holder console log even if the host stops the VM before the guest's
mount timeout. Neither deadline changed.

A matched two-guest test used a stub holder that wrote to both streams
and waited without mounting. The host killed each guest before its mount
timeout. Both messages appeared with the new fixture and neither
appeared with the old one. A separate raw reused-frame replay attempt
stopped at the first voter boot with no serial output, before it could
exercise a real holder. These checks do not qualify a full replay or
explain the earlier timeout.

| Artifact | SHA-256 |
| --- | --- |
| Stub holder console with guest-file logging | `449ebbd46066cb53ac20f32f8f405d99ab75d2744eef1c4048327a87b6180cdd` |
| Stub holder console with serial logging | `617fd6d3e8f5d64b30a6ed7479032c14301d454c03fe673ae7c74a38a9f30ffd` |

### Cost of an offline voter

Compare the same last 24 writes with voter 2 missing 0, 24 or 96 writes.
Use a new work directory for each run. For example:

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --exhaust-overwrite --small-follower --offline-writes 24
```

The small voter starts with 690 free 4 KiB frames. The test spends 624
on 104 six-byte overwrites at offset 7 and checks for 66 left at the
allocator frontier. Each write must sync. After writes 8, 80 and 104,
wait for the live members to apply that exact edit. Stop voter 2 at one
of those boundaries. Even the zero case restarts the voter: it misses
only the two refusals. Write 105 and a truncate must return `ENOSPC`
without changing any member bytes.

Measure Linux `pwrite` and `pwrite` plus `fsync` on writes 81–104,
excluding the waits at the boundaries. The write includes FUSE and
quorum work, not just the space check. Measure catch-up from launching
voter 2 until its committed journal includes both refusals and its
mirrored roots identify overwrite 104 at the expected log index. Poll
every 5 ms. An allocator-only root change can advance the generation
without applying a write. Restart the small voter and the other follower
without the leader. Verify the retained file, sync, return the grant and
check the bytes on a cold mount with a different holder.

The following diagnostic used `tidefsctl` at `a2b1f21e8` (dev build,
`--features full`, debug info off), Linux `6.8.0-147-generic`, 12 virtual
CPUs and 24 GiB RAM. One client and three voters shared one x86-64 VM
with ext4 member files and loopback transport. Both larger members were
8 MiB. Series A stopped at the first failure. Series B ran the full
rotation with the same workload and timeouts. All times are milliseconds.

| Run | Missed writes planned | Pairs/s | Write p95 | Pair p95 | Catch-up |
| --- | ---: | ---: | ---: | ---: | ---: |
| A1 | 0 | 16.417 | 75.337 | 89.613 | 375.353 |
| A2 | 24 | 11.989 | 98.776 | 110.148 | 530.128 |
| A3 | 96 | 5.153 | 254.482 | 311.599 | 5359.398 |
| A4 | 24 | `EIO` | — | — | — |
| B1 | 0 | `EIO` | — | — | — |
| B2 | 24 | 11.684 | 95.029 | 103.443 | 416.062 |
| B3 | 96 | 21.552 | 55.761 | 60.679 | 1620.848 |
| B4 | 24 | 14.525 | 75.194 | 82.116 | 930.220 |
| B5 | 96 | 11.866 | 189.572 | 268.223 | 2129.832 |
| B6 | 0 | 11.949 | 87.469 | 105.928 | 743.043 |
| B7 | 96 | 18.630 | 54.000 | 65.366 | 1359.845 |
| B8 | 0 | 4.849 | 245.898 | 307.129 | 326.013 |
| B9 | 24 | 10.025 | 115.650 | 149.019 | 602.551 |

| Missed | Completed | Median pairs/s | Write p95 | Pair p95 | Catch-up | Relative to 0 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 3/4 | 11.949 | 87.469 | 105.928 | 375.353 | 1.00× |
| 24 | 4/5 | 11.837 | 96.903 | 106.796 | 566.340 | 1.51× |
| 96 | 4/4 | 15.248 | 122.666 | 166.794 | 1875.340 | 5.00× |

The second table takes each metric's median over completed runs only.
The ratio compares catch-up times. All completed runs preserved the
reserve and passed both readbacks. Both `pwrite` failures preceded the
planned stop. In A4 all three journals recorded write 37 at index 41
but their commit boundaries and applied cursors ended at index 40. In
B1 all ended at write 39, index 43. The test stopped without resolving
the uncertain request. These failures and the variation in latency rule
out a performance conclusion. This is not a matched CephFS comparison.

### Resolve a failed overwrite

Test the two journal states seen in the [offline voter runs](#cost-of-an-offline-voter)
without treating an unexpected `EIO` as a successful timing sample. For
example:

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --exhaust-overwrite --small-follower --journal-cut replicated
```

Run once per case with a new directory. `absent` and `replicated` need
`cc` and a dynamically linked CLI. The runner loads `cut-journal.c` only
in the three voter processes for the interrupted mount. It stops a voter
after a real `fsync` on the selected file or directory, before returning
to the caller. Recovery runs without the shim.

| `--journal-cut` | Where `pwrite` fails | Expected result after election and file `fsync` |
| --- | --- | --- |
| `preflight` | Stop the voters after 39 writes, before the next inode check. | No pending request. The old bytes remain readable after election. Sync leaves 39 edits. |
| `absent` | Stop before publishing the journal boundary for write 40. | The mount blocks reads and different writes. Sync submits the exact pending request, completing edit 40. |
| `replicated` | Both followers stop after publishing write 37 but before acknowledging the append. All three commit boundaries still end at write 36. | The new majority selects the existing entry. The mount stays blocked until sync confirms it. No second entry appears. |

The last two cases compare the request identity and full edit payload
before and after recovery. In `absent`, the unpublished `image.next`
identifies the staged request for the test only. The voters recover from
`image`. All cases keep the original descriptor and restore a majority
without the old leader. After the third voter rejoins, check all three
journals and mirrored apply cursors. Continue to 104 writes, require
`ENOSPC` on write 105 and verify grant return and cold readback. These
process cuts test recovery, not the cause of the earlier timing failures.

After reaching the limit, each journal-cut case also tries a write with
all voters stopped. Check that the holder reports only the **first**
write `EIO`, including its step and first failed voter route, after
unmount. A failed inode check means this request did not submit an edit.
A pending outcome describes the moment of failure, even if a later sync
succeeded. The line on standard error does not establish whether the
grant returned. Check the command status and replacement mount separately.
The ordinary capacity control expects no such line for `ENOSPC`.

For an edit, the first failed route includes the phase: `prepare`,
`connect`, `send`, `reply` or `decision check`. Send and reply failures
also say `new stream` or `reused stream`. These labels describe the
client, not the voter's decision. For example, `--resize --reply-cut
refill` withheld a committed reply on a new stream. The mount reported
`TimedOut` while waiting for that reply. The `absent` cut produced
`UnexpectedEof` on a reused stream before the voter published the edit.
Both runs recovered through sync and returned the grant.

A mirrored file cursor does not show whether a returning voter has
learned the election result. A blank Raft entry advances the log index
without changing the file. Before resuming writes, the test checks that
all three voters agree on the committed vote, term and index. It compares
the exact commands, including any uncommitted tail, and checks both root
copies independently. The leader must come from the surviving pair.
A new committed term during the capacity run invalidates the run.

Two earlier mirror waits timed out because an election took the index
expected for the next write. All three voters had mirrored write 38 at
index 43 in `replicated` and write 40 at index 45 in `preflight`. To
reproduce the distinction, stop the leader after recording the prior
index for the first post-recovery write. Let the other two voters elect
a leader and restart the stopped voter. Wait for all three to commit one
blank before issuing the write. The old check reported a missing mirror.
The new check reported the change from term 3 to 4 at index 45. All
three voters had mirrored write 40 in both trials.

Without the extra election, all three cases passed with the bounded
edit check from `tidefs/tidefs@ffab524c2`. Each voter recorded 104 writes
and two refusals. Both root copies identified write 104 at index 108.
This does not explain two separate failures: one `preflight` run left
write 53 on all three voters with only 52 committed, and one `replicated`
run failed at a later `fsync`.

#### Sync failure phase during the replicated-write test

One run with OpenRaft `0.10.2` failed during the warm-up, before the
planned journal cut. The stopped holder reported `FSYNC` at the quorum
barrier, with `UnexpectedEof` on the first failed route. After unmount,
all three journals agreed on 29 overwrites, mirrored through index 31,
and the original grant return at index 33 in term 1. Those are cleanup
observations, not a quorum measurement at the time of failure.

A second run recovered write 37 on the original descriptor and reached
`ENOSPC` on write 105. All three stopped journals agreed on the 104 exact
overwrites, two capacity refusals, and both grant returns. Their last
mirrored edit was at index 107. Cold readback passed. Both runs kept the
initial quorum through mount. The later sync failure did not recur, and
the warm-up failure does not explain it. Retry settings were unchanged.

| Artifact | SHA-256 |
| --- | --- |
| Warm-up failure | `e0b18e4ec2d8c74d8cf8cb2a0018e8a4d0e2b07d08f703d6e0a8aad8b55c0cbd` |
| Holder's quorum barrier report | `31db2d5b6be27b46666b364bf145279c51255cdc05a9059edd9ae0645643eacf` |
| Replicated recovery through capacity | `d27129c5a9923c10f9c50a62b362a123037d9e218af02c17cbfc7da8959e7a69` |

Two no-cut controls kept the initial quorum through mount and captured
loopback TCP metadata during 96 write-and-sync pairs after eight warm-up
pairs. One had no sibling files; the other had 13. Both completed without
a sync error or a packet drop in the capture. Cold readback and both
grant returns passed. All three journals agreed on 104 exact overwrites
through index 106. There was no failing request to correlate with the
trace. These controls do not explain the earlier error or measure
performance.

| No-cut control | SHA-256 |
| --- | --- |
| No siblings | `1b3729bcae22a1a60589ef0fa3a150609330c444bc0ffeae686c6da817a8a6ba` |
| 13 siblings | `4c0929478f0dbac94d5fa9e03812ad5a7790d4f19b9e49dc5c1ce40b908a141f` |

#### Distinguish voter failures during the sync check

Set `TIDEFS_TRACE_FILESYSTEM_OBSERVATION=1` in the voter environment.
In separate private Linux mount and network namespaces, run the mounted
fixture with `--observation-phase quorum` and `--observation-phase
local-view`. The quorum test stops two voters. The local-view test
temporarily damages a sibling payload on the disposable members while
all three voters remain online. Both cases return `EIO` from `fsync`,
but the voter reports `quorum` for the first and `local view` for the
second. The local-view label covers grant, applied root, and member
checks; it does not identify which check failed. Neither run recorded
an edit. Sync on the original descriptor and grant return worked after
recovery.

With the environment variable unset, the local-view test still returned
`EIO` and recovered, without a voter trace. These tests do not establish
the cause of the earlier sustained-run failure.

#### Repeat the replicated-write cut with voter tracing

With `TIDEFS_TRACE_FILESYSTEM_OBSERVATION=1`, three runs of the
replicated-write cut on Linux 6.8 used the diagnostic CLI from
`tidefs/tidefs@63367a6ba3`. Each recovered write 37 on the original
descriptor, completed 104 writes, refused write 105 with `ENOSPC`, and
passed cold readback and grant return. In one run, voter 2 logged an
inode observation failure at the quorum check. The mounted operation
still succeeded. None of the holders reported a sync failure, so this
does not explain the earlier `EIO` after write 61.

| Trial log | SHA-256 |
| --- | --- |
| 1 | `dbc411f9b7735208d443bd3d942aff1cdc6691f09f073870ace5c8c3f032bda4` |
| 2 | `bea716b17dcd9a7c076c75adac5dc83b6d237b8d1cf99b101e51c7453eedbed6` |
| 3 | `2461cb82287ee162e64c4fd7d6c616e30f484536958f3c81b4e22871ab21be73` |

### Attach and stop an unprivileged holder

In a disposable Linux guest with a root-owned, setuid `fusermount3`, run
the fixture in private mount and network namespaces:

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --unprivileged-holder UID
```

Use an existing non-root UID that can execute the CLI and traverse the
parent of `NEW_WORK_DIR`. The harness and voters run as root. The
three holder processes and their file I/O clients run as that UID.

On Linux `6.8.0-147-generic`, the holders mounted through `fusermount3`
without permitted, effective, or ambient capabilities in the holder
process. Each mount retained `rw,noatime,nodev,nosuid,noexec`. The first
holder stopped after ordinary `fusermount3 -u`; the second stopped on
`SIGTERM` without an operator unmount. The third mounted as a successor.
All three read the exact bytes, passed file and directory `fsync`, and
returned their grants at indexes 6, 9, and 12. The voter journals agreed,
and the member bytes stayed unchanged. The privileged `SIGTERM` control
also passed. These tests kept the mountpoints stable.

Trial log SHA-256: `4d0d531722af0c0b431498f280ffbb194659c238257f3321cc652a623bfd25ec`.

### Check that an exec'd child does not inherit the FUSE channel

On Linux `6.8.0-147-generic`, a shell started from a mounted libfuse3 test
process inherited TideFS's duplicate `/dev/fuse` descriptor. The same test
found no `/dev/fuse` descriptor in the child after TideFS switched to
`F_DUPFD_CLOEXEC`. The libfuse3 CLI also passed the real mount-refusal,
unprivileged handback, and stop-before-`FUSE_INIT` tests. The change does
not alter how the carrier selects a mount to detach.

| Trial log | SHA-256 |
| --- | --- |
| Open descriptor inherited by child | `7840984e0c3ee04489736d2a9969434fdf8e094f28435da5cca99fe99e62038d` |
| Fixed libfuse3 unit suite | `51a653ca9a5badab33502dc393f64eb1554ba51cf98eb6a8ab8e601192d8819c` |

### Check close-on-exec when receiving the fusermount channel

On Linux `6.8.0-147-generic`, a Unix socket test checked the received
descriptor before any later mount setup. The old receive path returned
the descriptor without close-on-exec set. With `MSG_CMSG_CLOEXEC`, receipt
preserved the file identity and set the flag before returning. This does
not change the separate socket used to start the helper.

A test-only CLI built without libfuse passed unprivileged handback, real
mount refusal, and shutdown before `FUSE_INIT`. The unprivileged holder
still mounted through `fusermount3` and returned its exact grant after
ordinary unmount or `SIGTERM`. Mountpoint selection on teardown is unchanged.

### Check inheritance of the fusermount startup socket

On Linux `6.8.0-147-generic`, clearing close-on-exec in the parent let an
unrelated exec'd child inherit the helper's startup socket. With the flag
cleared only in the helper's child, the intended process received the same
socket and the unrelated child did not. The pure FUSE unit suite and the
no-libfuse CLI tests for unprivileged handback and kernel mount refusal
passed. This test does not change or qualify mountpoint selection on teardown.

### Preserve non-UTF-8 mount paths on stop

Add `--byte-mount-path` to `--mounted --unprivileged-holder UID`. The
second holder mounts at a pathname ending in byte `0xff`. `SIGTERM`
closes its channel without resolving that pathname for unmount. The
mount remains visible with the same identity and returns `ENOTCONN`
to the mounting user. The fixture verifies grant 2's return and the
successor's exact read, file and directory `fsync`, and grant 3 return
before removing the disconnected mount.

### Check that stopping the writer does not invoke an unmount helper

Add `--refuse-unmount-helper` to `--mounted --unprivileged-holder UID`.
The second holder mounts through real `fusermount3`. A test wrapper
would record and refuse any request to unmount. `SIGTERM` does not
invoke it. The original mount disconnects without detaching, the holder
returns grant 2 at index 9, and the successor returns grant 3 at index
12. The fixture then removes the original mount. The first holder uses
ordinary `fusermount3 -u` while it is still serving as a control.

### Check a mount helper that sends no descriptor

With a pure Linux CLI built without libfuse, add `--silent-mount-helper`
to `--mounted --unprivileged-holder UID`. The first holder invokes a test
helper that exits 42 without sending a descriptor or writing stderr.
On Linux `6.8.0-147-generic`, the old CLI returned the unused grant at
index 6 but printed no cause. The fixed CLI reported the missing device
descriptor and helper exit status, refused attachment, and returned the
same grant at index 6. The next holders used real `fusermount3`, read the
exact bytes, and returned their grants. Voter journals agreed and member
bytes stayed unchanged.

Socket tests also covered a payload without a descriptor, two descriptors,
and truncated ancillary data. Refusal closed all received copies; the
normal unprivileged mount and kernel-refusal controls still passed.
These tests do not qualify teardown after mountpoint replacement.

### Lose the device after helper attachment

Replace `--silent-mount-helper` with `--lose-mount-channel` in the pure
Linux CLI test. The test wrapper invokes real `fusermount3`, receives
and closes the actual `/dev/fuse` descriptor, and exits 42 without sending
it to TideFS. On Linux `6.8.0-147-generic`, `filesystem-mount` returned
grant 1 at index 6, but the original mount ID stayed in the mount table
and a file lookup failed with `ENOTCONN`. Two successors read the exact
bytes, passed file and directory `fsync`, and returned their grants at
indexes 9 and 12. All journals agreed, with no edits or member changes.
The original mount ID stayed attached through both successor handbacks.
The fixture removed that mount at its unchanged path with ordinary `umount`.

Neither the missing-descriptor diagnostic nor the grant return proves
the namespace mount is gone. This is a reproduction, not a cleanup fix.

### Stop an attached mount with SIGTERM

Run `--mounted --signal-stop` to send `SIGTERM` to an idle writer.
The holder stops accepting requests, closes its FUSE channel, and
returns the grant. The fixture checks that the original mount stays
attached and disconnected before removing it with ordinary `umount`.
It checks the exact return in all three journals and reads the unchanged
file through a successor mount.

Run `--mounted --stop-before-init` in a private mount and network
namespace to pause after `mount(2)` succeeds but before the holder reads
`/dev/fuse`. The test checks that the stop descriptor and the FUSE device are both
readable. The holder must stop without reading `FUSE_INIT`, disconnect
the original mount, and return grant 1 at index 6. The fixture removes
the disconnected mount and checks exact bytes and handback through a
successor.

The trial log SHA-256 was
`28ff1005715945562244471bb55547ddccd734285bdb4367f5e292b31d57093c`.

Add `--stop-after-canceled-receive` to pause the holder after the kernel
reports a queued attribute request but before the holder reads it. Kill
the caller and verify that the kernel queue is empty before letting the
holder continue. On Linux 6.8, the baseline stayed blocked in the empty
device read after `SIGTERM`. The fix returned to polling, stopped, and
returned grant 1 at index 6 without recording an edit. A successor read
the unchanged bytes. Ordinary unmount and a held reply to a dispatched
write passed in separate runs.

In a separate work directory, add `--overwrite --reply-cut abandon`.
The fixture withholds the reply to a committed edit. After `SIGTERM`,
the mount stops but returns an error, and the cold voters still refuse
the successor on the outstanding grant. The signal does not resolve a
pending edit or replace the quorum check. Once the holder submits an
edit, it still waits for the result. A native range read can stop without
waiting for its reply.

Run `--mounted --stop-before-write` to hold the inode-check reply after
FUSE receives `WRITE`. The baseline left `pwrite` blocked after `SIGTERM`.
The fixed holder returned `EINTR` and released grant 1 at index 6 while the
reply was still held. The voter journals contained no edit, and a
successor read the unchanged file.

Run `--mounted --stop-before-edit` with `resize`, `truncate-open`, or
`rename` to hold the reply to the read-only check before the edit. The
baseline left each call blocked after `SIGTERM`. The fixed holder returned
`EINTR` and released grant 1 at index 6 while the reply was still held.
The voters recorded no edit. A successor saw the original name and bytes.
The lost-reply controls still recovered a committed rename or truncate
without submitting the edit again.

Run `--mounted --stop-during-edit` to pause a committed overwrite reply
and send `SIGTERM` before delivering it. The signal stays pending while
the reply is held. After delivery, the original `pwrite` succeeds and
the holder returns its grant, even with the file descriptor still open.
All three journals contain exactly one overwrite before the release.
A successor reads the updated file and returns its own grant.

Run `--mounted --stop-during-sync-barrier file` or
`--mounted --stop-during-sync-barrier directory` to hold the final quorum
reply during `fsync`. On Linux 6.8, the baseline stayed blocked after
`SIGTERM`. The fix returned `EINTR` and released grant 1 at index 6 while
the reply was held. No edit was recorded, and the successor read the
unchanged bytes. Use `mount` only on a kernel that forwards `SYNCFS` to
FUSE. The Linux 6.8 test did not receive that request.

<a id="stop-during-mount-wide-sync"></a>
On Linux `7.4.0-070400rc6-generic`, matched runs in disposable KVM
guests received `FUSE_SYNCFS` (opcode 50). With the quorum reply held,
the baseline stayed blocked after `SIGTERM` and returned success only
after the test released the reply. The CLI with the stop fix returned
`EINTR` while the reply was still held. The kernel trace matched the
request and reply on the same connection. All three voters recorded
grant 1's release at index 6 without an edit, and a successor read the
unchanged bytes and returned its own grant.

| Linux 7.4-rc6 artifact | SHA-256 |
| --- | --- |
| Baseline serial log | `aff0e7dcd37df14fcf3dad88fb330197c8f0273139cd0b9d1f3dc092da17bf9c` |
| Fixed serial log | `2c1b6b5798cfd2a4f6700bcccd3d465a800c367e20e1c9a7d12aa3135b9638b1` |

Run `--mounted --stop-during-sync-confirmation` to lose the reply to a
committed rename, then hold its confirmation during directory `fsync`.
The holder waited for confirmation after `SIGTERM`. After the reply
arrived, `fsync` returned `EINTR` and the holder released grant 1 at
index 7. The successor saw the renamed file, and the journals contained
only the original edit.

#### Stop after confirming a lost space refusal

In a private Linux mount and network namespace, run:

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --exhaust-overwrite --exhaust-reply-cut \
    --stop-after-refusal-confirmation
```

The fixture loses the reply to a committed `ENOSPC` refusal for an
extending write. The original descriptor cannot read while the outcome
is pending. During `fsync`, the relay allows exact confirmation of that
refusal but holds the final quorum reply. On Linux `6.8.0-147-generic`,
`fsync` returned `EINTR` on `SIGTERM` before that reply was delivered. The holder
returned grant 1 at index 14, with no stale-size warning. All three
reopened journals retained the refusal at index 12 without another edit
or refusal. A successor read the exact bytes and returned its own grant.
The member bytes did not change after the refusal.

The lost-refusal control without a signal, the pending-rename stop, and
the file sync stop with no pending edit passed on the same build.
The interrupted sync log SHA-256 was
`d2625101a2a34d2f988f90463f44c74a89ec37f612bcaadfd3a07b979d0715bb`.

Run `--mounted --stop-during-read` to hold a range reply after opening
the file, then send `SIGTERM`. The old CLI left the read blocked. The
new CLI returned `EINTR` to the reader, detached the mount, and returned
grant 1 at index 6 while the reply was still held. All three voters
recorded the release, no member bytes changed, and a successor read the
exact file and returned its own grant.

Run `--mounted --stop-during-listing` to hold the quorum reply for
`getdents64` after opening the directory. The old CLI left the listing
blocked after `SIGTERM`. The new CLI returned `EINTR` without publishing
names, detached the mount, and returned grant 1 at index 6 while the
reply was still held. All three voters recorded the release without an
edit. The successor listed `source`, read its exact bytes, and returned
its own grant. Member bytes stayed unchanged.

Run `--mounted --stop-during-opendir` to hold the capture reply after
the kernel sends `OPENDIR`. The old CLI left the open blocked after
`SIGTERM`. The new CLI returned `EINTR` without giving the caller a
directory handle, detached the mount, and returned grant 1 at index 6
while the reply was still held. A successor listed `source`, read its
exact bytes, and returned its own grant. In the lost-truncate recovery
test, a fresh sync-only directory handle still let `fsync` confirm
the original edit without publishing it again.

Run `--mounted --stop-during-metadata` with `lookup`, `inode`, `root`, or
`open` to hold the quorum reply after the corresponding FUSE request
arrives. The old CLI left all four calls blocked after `SIGTERM`. The new
CLI returned `EINTR` before the reply arrived; it did not report a missing
name, return attributes, or open a file. In each run the holder detached
and returned grant 1 at index 6, all three voters recorded the release,
and a successor read the exact bytes. The lost-truncate recovery control
still passed through a fresh sync-only directory handle.

#### Interrupt setup before attachment

In a disposable Linux 6.8.0-147 run, the setup gate held the writer
after grant acquisition and before the quorum-view check. The fixture
sent `SIGINT`, confirmed it was pending, and released the gate. The
older CLI called `mount(2)` and then exited successfully. The current
CLI reported that setup was interrupted and returned the unused grant
without calling `mount(2)`. All three voters recorded the release at
index 6. In both runs a successor read the exact bytes and returned its
own grant. The test did not interrupt a mounted edit or change the
quorum deadline.

Run the mounted fixture with `--stop-during-setup` to withhold a quorum
view reply after acquisition and send `SIGTERM`. The old CLI remained
blocked while the reply was held. The candidate returned without calling
`mount(2)` or receiving that reply. All three voters recorded grant 1's
release at index 6, the member bytes stayed unchanged, and a successor
read the exact file and returned its own grant. In the separate
`--stop-during-edit` control, the candidate still waited for the dispatched
write's reply before returning its grant, and the successor read the exact
updated bytes.

#### Rename the parent of an attached mount before stopping

Run in private Linux mount and network namespaces:

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --replacement-on-stop
```

The fixture mounts a tmpfs with a marker at the writer's old pathname.
`SIGTERM` leaves both mount identities in place and the tmpfs marker
unchanged. Lookup at the moved original fails with `ENOTCONN`. All
three voters record the same return for grant 1 at index 6. A successor
reads the exact bytes and returns its grant using ordinary `umount`.
The fixture removes only the original mount at its new location and
checks the replacement and its marker again.

On Linux `7.0.0-44-generic`, the optimized cluster CLI passed 12 tests
on one VM running three voters. The matrix covered moved replacements,
symlinks, a full stderr pipe, an unresolved overwrite, ordinary unmount
and cold overwrite readback, unprivileged helper and lost channel,
non-UTF-8 paths, and stops before init, during a read and during a
dispatched write. The binary SHA-256 was
`88b864229f8b70624b98d388564c07e9f8eb297cb09ddce6e8489c9ce16b6766`;
the combined log SHA-256 was
`b50c0520956dc323f28085552daab86491fed54aca816e7e9dc907e5ce819dfb`.
Rocq checked `FilesystemMount.native_channel_stop_preserves_namespace`,
`native_channel_stop_preserves_return_gate`, and
`pending_channel_stop_cannot_return`. Linux disconnection on last close
is a trusted boundary that the mounted tests exercise, not a proof of
the kernel. These tests are not physical power-cut or performance results.

Before channel-only stop, in a private Linux mount namespace, renaming the parent directory
preserved the live FUSE mount ID at the new path. After `SIGTERM`,
the holder exited successfully and returned grant 1 at index 6, but
the moved FUSE mount remained in the mount table. When a distinct
tmpfs mount occupied the old path, teardown detached that mount instead.
The fixture removed the leftover FUSE mount before testing the
successor, which read the unchanged file. Grant return did not prove
that the intended Linux mount was detached.

A separate probe detached the intended mount through a descriptor and
left the replacement intact. Holding a FUSE mount descriptor open
throughout service made ordinary `umount` fail with `EBUSY`. A fix must
preserve ordinary unmount and never fall back to detaching a pathname
whose mount identity it cannot verify. No teardown behavior changed.

On Linux 6.8.0-147, saving the mount ID without keeping a descriptor
open preserved ordinary `umount`. At stop time, the saved ID found a
moved FUSE mount and rejected a different mount already at the candidate
path. It did not cover a mount inserted **after** the ID check: with
either an `O_PATH` or an `open_tree` descriptor, lazy unmount through
`/proc/self/fd` removed the covering tmpfs and left FUSE attached. In a
separate tmpfs test, moving the verified mount by descriptor also moved
its cover. Do not use either approach to retire an exact mount on this
profile. The late-cover trace has SHA-256
`ae8ef12834b963e32b3428c5c58992630a5249d0cc3e46d48254ac3d6e875c9f`.

Two tmpfs controls on the same kernel rule out other teardown shortcuts.
With the working directory pinned to the original mount root,
`umount2(".", MNT_DETACH)` removed the cover and left the original in
place. With one-way mount propagation from a staging mount, detaching
the staged original removed its public peer while preserving a cover.
But after an ordinary unmount removed the public peer, the same staged
detach removed the unrelated replacement. The test identified that
replacement by source and device, not by a numeric mount ID that Linux
could reuse. Neither approach is safe for exact retirement. These probes
used tmpfs in a private namespace; they did not exercise grant return.
Log SHA-256: `ecd29ec3808491ccdd7955b63ba207dc88d932e210ee7ade51bf311c88eb20b7`.

A second tmpfs probe placed a propagated placeholder below the original.
On Linux `6.8.0-147-generic`, unmounting the hidden original removed its
public copy after the parent moved and preserved a replacement outside
the propagation tree. But if ordinary public unmount removed the copy
first, unmounting the hidden original detached a later mount placed on
the public placeholder. Both ordinary and lazy hidden unmount had this
result. Adding a private guard over the public placeholder before setup
hid the propagated original behind the guard, so it could not serve the
public pathname. The probe checked the mount reached by an open directory
descriptor, not just the entries listed at the pathname. No FUSE session
or grant ran in this probe.

Matrix SHA-256: `8616fa3eec143af4014f7fc43d773e766e8c9dccac5e5d551af5a67f8b61083d`.

#### Preserve the mount behind a symlink on stop

Run `--mounted --symlink-on-stop` in private Linux mount and network
namespaces. A symlink at the old mountpoint points at an unrelated tmpfs.
The fixture checks the same namespace, grant, and successor behavior as
`--replacement-on-stop`. Add `--symlink-stop-full-stderr` to check that
an unread full pipe stays full and blocking without delaying return.

An earlier pure Linux build followed the symlink; `UMOUNT_NOFOLLOW`
blocked only a final-component symlink. The clustered holder now avoids
pathname-based unmount, including the unprivileged helper fallback.

#### Confirm the saved edit at stop

Use `--mounted --reply-cut stop` with the fixture above. Repeat with
`--overwrite --signal-stop`, then with `--resize`. The fixture drops the
committed edit's reply, checks that the original caller gets `EIO` and
that the mount refuses different operands, restores replies, and stops
the holder without a recovery `fsync`. The holder confirms the original
edit and returns its exact grant. All voters agree on the same edit
history and the member bytes do not change during confirmation. After
all three voters restart, a different holder reads the exact bytes and
returns its own grant.

On VM 104 (Linux `7.0.0-44-generic`), the baseline stopped with the grant
outstanding after the lost overwrite reply. All seven candidate runs
passed, including the persistent-loss case below, explicit `fsync`
recovery, a stop during an in-flight write, and the ordinary mounted
write, minority, restart and handback control. The Rocq model checks
that only the saved request can be retried after channel close and that
return requires its exact quorum decision. It does not prove the Rust
path, Linux channel shutdown, or media persistence.

| Artifact | SHA-256 |
| --- | --- |
| Baseline refusal log | `b5c2db18ad7f77e9bdaa54856ac90c0fee8a866355131419313b7f8be033b181` |
| Candidate CLI | `88ccaa00db9542e34bd76b4ce7acbc4907630ca0eb52185ddc796fe2a19d896a` |
| Linux matrix | `34838b2c20d33566a5aae8ba876c82f9cf9e47f4abe20e4f8cd68fffd71b9083` |

#### Recover a killed Linux FUSE writer

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --overwrite --reply-cut abandon --crash-pending-mount
```

The fixture syncs an overwrite, loses the reply to a second committed
overwrite, and checks that recovery refuses the still-live holder. It
kills the holder with `SIGKILL`, verifies that the attached mount returns
`ENOTCONN`, and unmounts it separately. With the voters stopped, recovery
cannot commit recall or create a checkpoint. After all three voters
restart, recovery rejects the wrong grant, wrong seed, and a damaged
binding. The old command without `--stopped-fuse` still refuses without
a drain checkpoint.

On VM 104 (Linux `7.0.0-44-generic`), the committed edit was at index 6
and the exact release at index 9. Recovery kept the edit history and
member bytes unchanged. A retry returned the same release index; the
successor mounted and read the exact bytes. Existing drained-receipt
replay, normal mount and handback, live repair on signal, and the
unprivileged FUSE helper paths also passed. This is a holder and voter
process-cut test, not a power-loss test. The Rocq model checks that a
late edit cannot modify the root after committed recall; Linux channel
ownership, the state-file lock and sync, TLS, and Raft are separate
implementation boundaries.

| Artifact | SHA-256 |
| --- | --- |
| Candidate CLI | `6be32d401cb699f8b4e56cbae37a92e31291972f7943798caa1962df148c218f` |
| Linux matrix | `550a53ad28ce0317a070214bc0d1e2b943e92f5cd83b2af12cf9b8490ae91a5b` |

#### Recover when the holder never received its grant

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --stop-during-acquire kill
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI OTHER_NEW_WORK_DIR --mounted --issue-cut kill
```

The direct case holds the committed acquisition reply, stops all three
voters, and sends `SIGKILL` before the holder can attach. After restart, a
wrong serial must not create a return checkpoint. The original state must
return the exact grant and replay the same receipt. The queued case holds
the offer after ticket activation and kills the waiter before attachment.
Both cases check the actual voter journals and unchanged members, then
mount a successor and verify the seeded bytes. Neither treats a queued
ticket or an absent status row as a grant.

On VM 104 (Linux `7.0.0-44-generic`), the predecessor failed the direct
case because the stopped holder had no record. The candidate returned that
grant at index 7 and the activated grant at index 9. Seven candidate
matrix runs passed, including no majority, normal handoff, and recovery
of a killed mounted writer with a committed edit. The queued kill and
recovery of an actual predecessor arm passed separately. The Rocq model
checks acquisition ordering, no reattachment from stopped custody, and
the exact writer-row requirement. The process cuts test the real
implementation; they do not prove power-loss behavior.

| Artifact | SHA-256 |
| --- | --- |
| Candidate CLI | `08c21f225d2acf6574e09feaae6ecc917b602b2634b94e25ac3c8a1a87e450e0` |
| Direct baseline refusal | `3c7246c8ba2faf137b61e0f77982d32edc33f0b2724cbdf394b2dfc0b45c0f6a` |
| Candidate matrix | `0e8269d0e59b9e830b31ea16cdb91dbdd34256ca557eba1cc211e0046219f7ee` |
| Queued kill | `0aeffbe34aa4a6a9504ba2a513ac962c6a0597d3bfbd31b5e3b0fdd261adacab` |
| Predecessor record recovery | `aa7b45499dd48cc17290c9dfe064d3fe3df67a581af01634c2290955a682e4dd` |

#### Withdraw a killed FUSE waiter's ticket

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --kill-waiter
```

The first writer stays mounted while a successor queues. The fixture
withholds the committed ticket reply and kills the waiter. The recovery
command must refuse a live process, absent quorum, the wrong root, and a
direct holder's state. After the voters restart, the operator withdraws
the same queue attempt without its ticket number. The fixture drops the
CLI receipt using `/dev/full`; retry reports the same withdrawal without
another committed command. The first writer returns and a third holder
mounts and reads the exact bytes without any member data changing. The
separate `--issue-cut kill` case verifies that an already activated offer
reports its serial and can only be cleared by exact grant return.

On VM 104 (Linux `7.0.0-44-generic`), the predecessor kept the dead
waiter's ticket after the original grant returned; a third writer was
refused. The candidate withheld ticket 5 and withdrew it at index 7
with all three voters restarted. Six candidate runs passed, including
activation before death, live interruption, lost ticket and withdrawal
replies, killed mounted writer recovery, and ordinary mounted handback.
The Rocq model checks exact sequence withdrawal and no offer on recovery.
The VM process cuts exercise locking, authentication, and Raft; they do
not test physical power loss or loss of the holder's private directory.

| Artifact | SHA-256 |
| --- | --- |
| Candidate CLI | `c4f66d8656939477843d7e2a9ff3ead0e3e2e814fa9cd685898d30c074f50f26` |
| Baseline stranded ticket | `bd79385d505a2edbd33fd04c5da73734f84633d4a3b3721bd39bd084abccd86a` |
| Candidate matrix | `5ce0004c43a230e0bf2e7418a02c3ef5a7b24aef6a2fb62c36ec32f96cc1416f` |

#### Stop a moved mount with an unresolved overwrite

In a private Linux mount and network namespace, run:

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --overwrite --reply-cut abandon --signal-stop --move-pending-mount
```

The fixture loses the reply to a committed overwrite, renames the parent
of the live mount, and installs a tmpfs at the old path. It also checks
that the switch withholds a protected edit reply during stop. `SIGTERM` leaves
the tmpfs and its marker intact. The original mount stays attached at the
new path but rejects lookup with `ENOTCONN`. The holder exits with an
unresolved edit and does not return the grant.

After all three voters restart, the successor is refused on the original
grant. The only new journal command is the refused acquisition. All
three voters keep the exact edit history and member bytes. The earlier
Linux `6.8.0-147-generic` carrier preserved this grant fence but detached
the tmpfs at the old path instead.

#### Reuse the pathname during native FUSE cleanup

Before channel-only stop, a test on Linux `6.8.0-147-generic` paused
the holder just before its cleanup poll on `/dev/fuse`. The gate ran the real poll after the test
had finished its mount changes.

| Case | Device poll | What remained attached after the holder exited |
| --- | --- | --- |
| Ordinary `umount`, then mount a replacement tmpfs | `POLLERR` | The replacement, with its marker intact |
| Lazy unmount with an open directory reference, then mount a replacement tmpfs and send `SIGTERM` | No event | Neither mount; cleanup detached the replacement |
| Forced unmount with an open directory reference; `umount` returned `EBUSY` | `POLLERR` | The original FUSE mount |

In each case all three voters recorded the original holder's grant return
at index 6 without an edit. After the fixture removed any remaining test
mount, a successor read the unchanged file and returned its own grant.
The probe distinguishes device connection state, namespace attachment,
and grant return. No shutdown behavior changed.

| Trial log | SHA-256 |
| --- | --- |
| Ordinary | `5c7e48e573544e44e6a4784f403075d3fa34aa0ea3735272c04ced6356e78662` |
| Lazy | `e70dc66c282e5c52df10fb20bed5c2aa6f3abcbe762c98c1400d5c1cb7f1360f` |
| Forced, busy | `1c95edebae89028cc9279a98cb2fdf19f134930caa67068621bf3f4c2440038d` |

### Unmount during a leader election

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --overwrite --return-cut leader
```

The fixture syncs two writes, closes the file, stops the leader and
unmounts immediately. The old holder must exit successfully. With the
leader still down, a second holder must mount, read the synced bytes
and return its own grant. The test compares the exact edits and all
three member files before and after the handoff.

At `tidefs/tidefs@c82224dfb`, the first holder exited with an error after
106 ms. The new majority still reported grant 1 and refused the second
holder. With [bounded return retries](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#return-a-filesystem-grant-during-an-election),
all three trials passed. From leader loss to the first holder's successful
exit took 1.527, 1.980 and 1.527 seconds for leaders 1, 2 and 3
respectively. These were process stops on a single Linux VM.

Use `--return-cut minority` instead to stop a second voter. The holder
reported an unconfirmed return after 24.054 seconds. After one voter
restarted, the majority still named the old grant and refused the next
writer. Use `--reply-cut abandon` separately to test an unresolved edit:
it must prevent even the initial recall request.

Wait for `filesystem-mount` to exit successfully before treating the
return as confirmed. Linux can detach the mount before the voters respond.
A timeout is not proof that the grant is still held or that it was freed.

#### Lose the recall or release reply

In the unmount test above, replace `--return-cut leader` with one of
these options. The relay withholds the encrypted reply. The fixture
stops the leader before the relay closes the connection to the holder.
The stopped leader’s journal must show the intended commit. Both survivors
must agree on the exact commands before a second holder tries to mount.

- `--return-cut recall`: The old leader recorded a recall but no release.
  The surviving pair must renew the recall in a newer term and commit one
  release for that new round.
- `--return-cut release`: The old leader recorded both commands. The
  holder must confirm that release without another recall or release.

The fixture checks the grant, holder, term, configuration, recall index and
writer certificate in the release record. The relay never terminates TLS.
A lost reply alone does not establish which command committed.

With the CLI built from `tidefs/tidefs@c82224dfb`, losing the recall reply
left all three journals with one recall and no release. With the return
fix in `tidefs/tidefs@e6b82cce6`, both cases passed twice on a single Linux
VM. Each successor read the synced bytes while the old leader was down.
The original holder stayed alive to finish the return.

#### Lose the release reply after SIGTERM

On Linux 6.8.0-147, a disposable fixture ran the same release cut but
sent `SIGTERM` instead of calling `umount` after the two synced writes.
In both runs the mount was gone before the relay reported withholding
the release reply. After leader loss, the live holder confirmed the
original release at index 8 without another recall or release.

In the second run, the fixture killed the holder before it received the
reply. `filesystem-recover-return` reported the return as unconfirmed
with all voters down. After the two followers restarted, two recovery
calls confirmed the original release at index 8 without modifying the
saved checkpoint or submitting another release. In both runs a successor
read the exact synced bytes and returned its own grant. The two edit
records and all three member files stayed unchanged.

#### Stop the holder before the return reply

Add `--stop-holder` to `--return-cut recall` or `--return-cut release`.
The fixture kills the holder while the relay withholds the reply, stops
all three voters, and restarts only the two followers. Before a different
writer tries to mount, both followers must agree with the stopped
leader’s committed return history.

- After recall alone, the new mount must fail. Its diagnostic must name
  the old holder and grant with `recall-requested=true`. Only the refused
  attempt may advance the commit index.
- After release, the new holder must mount, read the synced bytes, and
  return its own grant. Neither the old leader nor the original holder
  can help it finish.

Both cases passed twice with the same CLI on a single Linux VM. The two
edits and all three member files stayed unchanged. Killing a process
is not a power cut. The test does not evict receipts or recover a grant
that the original holder never released.

#### Handback with pre-vote

With OpenRaft `0.10.2` and the clustered FUSE source build from
`tidefs/tidefs@c5a796096`, `--return-cut leader --lose-slot-one`
passed. The holder confirmed its return 2.102 seconds after voter 1
stopped. The successor read the synced bytes and returned its own grant
with voter 1 still down. The two edit records and the member bytes did
not change.

In `--return-cut recall --stop-holder --lose-slot-one`, the test held
208 encrypted reply bytes and stopped the holder. Both cold survivors
retained the committed recall at index 6 with no release. They refused
the successor and agreed on the term 3 commit at index 8. The successor
reported that the outstanding reservations were unknown instead of
naming the recalled grant, so the diagnostic assertion failed.

Both survivor journals contained the same committed prefix. Replaying
its reservation entries offline reconstructed the offer at index 3,
the recall at index 6, and the successor's `Busy` attempt at index 8.
The status lookup for that exact writer and attempt returned recalled
grant 1 in the replayed state. This rules out a missing `Busy` record
in the saved prefix. The replay log's SHA-256 is
`cdbfb3e506af5e55166c3af94e81b24cdd6a9360fa7855650d23094010603446`.

The first standalone reopen probes left loopback down in their private
network namespace. Discard those no-quorum results. With loopback up,
the copied survivors committed term 4 at index 9. Three repeats of the
same denied writer attempt named recalled grant 1 at index 9. Neither
the term nor the commit index changed during the requests. This checks
status for a saved `Busy` attempt after election, not the initial live
failure. The repeat log's SHA-256 is
`e754d0d8ebd2361cebd07ae432072da46a87fab560a2744a4cd7e43929625d77`.

The other runs did not reach the return cut. Initial quorum, the
fixture's cold-pair check before mounting, and grant acquisition each
stopped at least one run. One slot-one trial instead elected voter 2.
Waiting for both enrollment listeners before bootstrap, in a disposable
fixture copy, did not make the other reply-cut cases reach the cut.
These runs do not establish why startup stalled. No product or fixture
defaults changed.

| Artifact | SHA-256 |
| --- | --- |
| Tested CLI | `b8fc4aa8a4f5bc9e26432fa59f08c4cf1339e9ce4e59df6613716c65f311a825` |
| Confirmed handback log | `dda0c1b1328f4d4a13d270580e1f639a9c6ac50b07f7bba8394f3513283e194b` |
| Recall-only custody and diagnostic failure log | `1792d1f4a292516cb174438644354af6b69d9c5c7fab5bb124a28d167fb2fb0d` |

#### Identify the recalled grant after a cold restart

With OpenRaft `0.10.2`, the fixture withheld the recall reply and stopped
the holder and all three voters before any release for grant 2 committed.
Only voters 2 and 3 restarted. They committed term 5 and retained the
exact recall from the stopped leader's journal.

Both the first successor attempt and a repeat of that same attempt
returned the verified blocker: write grant 2 with
`recall-requested=true` at applied index 12. The pair added only the
first denied acquisition. It recorded no release and did not change
the member bytes. This run did not reproduce the earlier `unknown`
diagnostic and does not explain that failure.

| Artifact | SHA-256 |
| --- | --- |
| CLI from the status diagnostic test | `503699a49925c0698c2d292008707661bcf34dd69e6315223bc96447eacb88b5` |
| Cold recall and first status log | `59dcddb276e2755663e213086729c7682888bf799693f91430dd7e2980c69a3a` |

#### Refuse grant return with only one voter

With OpenRaft `0.10.2`, the fixture stopped voter 1 and voter 3 before
unmounting the holder. Voter 2 stayed up throughout the return window.
The holder exited with status 1 after 24.067 seconds and reported that
the recall of grant 2 was unconfirmed. No voter recorded a committed
recall or release for that grant.

After voter 3 restarted, the pair committed term 5 and refused a
successor. The verified diagnostic at index 11 named grant 2 and
reported `recall-requested=false`. Both journals retained the exact
prior commands and added only the successor's denied acquisition.
The member bytes did not change. Voter 1 stayed down.

| Artifact | SHA-256 |
| --- | --- |
| CLI from the status diagnostic test | `503699a49925c0698c2d292008707661bcf34dd69e6315223bc96447eacb88b5` |
| Minority unmount log | `1f87c1c5718bc12067d1f71a80cbd9423f054f6a0e6fe1c1f4c97e003adea889` |

#### Recover a lost recall reply after leader loss

With OpenRaft `0.10.2`, a holder opened the renamed file on copies of
the stopped cluster's members and journals. During unmount, a relay
withheld 208 encrypted recall reply bytes. The fixture stopped voter 1
before the holder received that reply. The stopped journal contained
recall 10 in term 4 and no release for grant 2.

The surviving pair committed a new recall at index 12 and one release
at index 13 in term 5. The release named the same grant and writer
certificate and referred to recall 12. The holder confirmed the return
2.198 seconds after unmount began. With voter 1 still down, a third
writer read the exact contents of `renamed` and returned its own grant.
The pair retained the exact earlier commands and member bytes.

| Artifact | SHA-256 |
| --- | --- |
| CLI from the status diagnostic test | `503699a49925c0698c2d292008707661bcf34dd69e6315223bc96447eacb88b5` |
| Successful lost-recall log | `77799b242427ae4296829a04354ae1c40f53785c4ef3d793b41d1ce9724772c5` |

#### Confirm a lost release reply after leader loss

On OpenRaft `0.10.2`, a holder opened the renamed file on copies of the
stopped cluster's members and journals. During unmount, a relay withheld
192 encrypted reply bytes. The fixture stopped voter 1 before the holder
received the reply. Voter 1 had committed the recall at index 10
and release at index 11 in term 4. The holder confirmed the original
release 3.950 seconds after unmount began. The surviving pair agreed on
the exact release, including the grant, recall, and writer certificate,
without appending another release for that grant.

A third writer mounted with voter 1 still down, read the renamed file,
and returned its own grant. Both survivor journals retained the original
commands and added only that writer's acquire, recall, and release. The
member bytes did not change. Two other trials did not reach the cut:
one stopped at grant acquisition, and one at the first election. This
run confirms recovery from a lost reply with the original holder alive.
It does not test killing that holder during release.

| Artifact | SHA-256 |
| --- | --- |
| CLI from the status diagnostic test | `503699a49925c0698c2d292008707661bcf34dd69e6315223bc96447eacb88b5` |
| Successful lost-release log | `f8c70a4526057da79fdeda1fd3d730986ee65c0741a461ae51cb01470ebaf327` |

#### Recover a committed release after the holder dies

With OpenRaft `0.10.2`, the fixture withheld the release reply during
unmount, killed the holder, and stopped all three voters before the
reply reached the holder. Voter 1 had committed recall 10 and release 11
for grant 2 in term 4. Only voters 2 and 3 restarted. They committed a
new term and retained the exact release from voter 1's stopped journal.

A successor mounted with both the original holder and leader absent,
read the exact contents of `renamed`, and returned its own grant. The
cold pair agreed on the original journal prefix and appended only the
successor's acquire, recall, and release. The member bytes did not
change. This checks an already committed release, not recovery of a
grant whose release never committed.

| Artifact | SHA-256 |
| --- | --- |
| CLI from the status diagnostic test | `503699a49925c0698c2d292008707661bcf34dd69e6315223bc96447eacb88b5` |
| Cold handback log | `922e224629fcb6c0c87c2ca16425a4f90aa5fe2da7aebf0cb1eb1cc32f8b0375` |

#### Distinguish a failed reservation status request

After a `Busy` refusal, the CLI reports `status request failed` if the
status call returns an error, and `no verified snapshot` if the call
returns no view. Neither result means the reservation list is empty.
Only a verified snapshot can name a holder or report no outstanding
holder. The CLI still refuses the mount and does not retry the lookup.

A loopback relay on the copied survivor pair forwarded the exact saved
`Busy` reply and closed only the subsequent status connection. The old
CLI reported `outstanding reservations unknown`; the new CLI added
`status request failed` without naming a grant. Without the cut, both
versions reported recalled grant 1. Both cut runs left the journals at
term 4, index 9. This controlled cut does not explain the earlier failure
after holder death.

| Artifact | SHA-256 |
| --- | --- |
| Baseline status cut log | `5d845ad5aeed53d1aa8d0392c1d1da44f2338edbae38f9b66bf3363976f50a80` |
| Patched status cut log | `a431bc7ff9adb9651c9f03b0e20e985605b416b8dd7d9746755aea95ce0ae6ce` |

### Sync during a leader election

```sh
sudo unshare -mn --propagation private python3 validation/clustered-filesystem/voter.py \
    CLI NEW_WORK_DIR --mounted --overwrite --sync-election
```

Stop the leader immediately after it acknowledges the second overwrite.
Call `fsync` once on the same descriptor without waiting for an election.
Require a committed newer term at return and the same two edit records
on both survivors. Check the original inode and bytes, stop a second
voter and require `EIO` on sync. Restart all three voters and check cold
readback, grant return and access by a different holder.

With three voters and a FUSE client on one Linux VM, the CLI at `602468fde`
returned `EIO` in 11, 10 and 10 ms after losing voter 2. With the new
barrier, sync succeeded in 1.987, 1.923 and 1.850 seconds after losing
voter 3. The subsequent minority syncs failed in 13, 8 and 14 ms. Elections
chose the leaders, so the two groups did not lose the same slot. These
process stops test recovery, not a latency guarantee or physical power loss.

<a id="election-sync-on-offline-verified-dc725333"></a>

The same fixture passed all three independent trials with the CLI from
[offline-verified `tidefs/tidefs@dc725333`](../offline-transfer/README.md#offline-verified-dc725333).
The first sync succeeded in 1.771, 1.774, 1.769 seconds after losing voters
3, 2, 3, respectively. Each trial checked the newer committed term and
both exact edit records on each survivor, refused the lone voter, then
reopened all voters and recovered the bytes from the original mount and a
new holder after committed handback. Voters and FUSE ran on one Linux
`6.8.0-147-generic` QA guest; this tests process loss, not three physical
hosts or the packaged kernel. Rocq checked the three `sync_recheck_*`
properties before the runtime repeat. This does not resolve the earlier
sustained overwrite failure or test the clustered block path.

| Artifact | SHA-256 |
| --- | --- |
| Model check log | `2fab86cb105af4aec1d787315d1d0ac920ba7f3bc47e5791156bad1d40286e6a` |
| Trial log with per-arm hashes | `8540cd5e5334fa5ed8b7770b44a425884722a4091f29668760f7572cdf807f06` |


### Sync a pending overwrite during election

Add `--reply-cut retry` to `--mounted --overwrite --sync-election`.
The relay drops the leader's reply to the second overwrite. The write
must return `EIO` and the descriptor must not serve reads. After all
three members apply the overwrite, stop that leader and immediately
call `fsync` on the same descriptor.

Before the fix, the first sync returned `EIO` in 27 ms. The two voters
committed a new term after 1.43 seconds, and a second sync succeeded.
With the fix, the first sync succeeded in 2.109 seconds. The surviving
members stayed byte-for-byte unchanged. All three journals still held
the same two edits after restart. These are individual runs on one
Linux VM, not a latency guarantee.

Replace `--sync-election` with `--sync-minority` to leave only one voter.
The first sync must return `EIO`. Restore a second voter and wait for a
new term. Reads must still fail until a second sync recovers the original
request. Both tests check cold readback and grant return.

The signed default CLI from `tidefs/tidefs@203c9726398109e7f05b2b6946a6f4f5c3c85c12`
passed both variants on the Linux `6.8` FUSE mount. After loss of the leader,
the first `fsync` succeeded in 1.761 s on the original descriptor. After loss
of a leader and follower, the first `fsync` returned `EIO` in 2.507 s. Once
the surviving pair committed a new term, the second `fsync` confirmed both
edits on the original descriptor without republication. Both runs verified
cold readback and committed handback. These are individual process cuts,
not election latency bounds or physical host-loss tests.

| Evidence | SHA-256 |
| --- | --- |
| Election with a majority | `2b2b1ff3b3971ba8f2147b18829c1314e049d5dc3943f6c00736d4c402385ecc` |
| Minority and recovery on the same descriptor | `7e332bd1a666e47c8c13ef8f35275e1926e1f12d290d1fe3f41e6b2054950ad8` |
| Combined Rocq check, including `pending_sync_bounded` | `4ca0706a6209e06015a6c6b8ec1150736826b843dc3eae60d4714294faf7f8ca` |

#### Pending file sync with pre-vote

With OpenRaft `0.10.2`, the first `fsync` after losing voter 3
confirmed the pending overwrite in 1.803 seconds. After losing voter 1
in a separate run, the surviving pair split its vote twice. The first
`fsync` returned `EIO` at 2.539 seconds, before the pair committed a new
term at 2.818 seconds. The second sync recovered the pending overwrite
on the original descriptor. The first call still counts as a failure.

In the minority run, sync and reads refused while the overwrite was
pending. After a second voter returned and the pair committed a new
term, sync confirmed the original overwrite. In all three runs,
recovery left the members that stayed online unchanged. Cold readback and
both grant returns passed. All three stopped journals agreed on the
same two overwrites in each run, with no extra edit.

The focused fixture kept an established quorum through mount. To test a
different pair, it elected voter 3 before mounting and restored voter 1
before the workload. It left the mounted checks and retry budget
unchanged. These process cuts do not establish an election time bound.

| Run | SHA-256 |
| --- | --- |
| First sync after losing voter 3 | `6b62dfb9892e2da09da188cf12415592ecb36a338ae26426fb96daba4470861d` |
| First sync failed after two split votes | `36eb5ae2b6d4ca6274d803a994a0a34e3f206f621e72ed48829d1fcb3a585161` |
| Minority refusal and recovery | `a5e3c6e710bfea6905e4a1a6353a71119a4ff1fbb5da27212ed0f02e6d135968` |

#### Recover a pending rename through directory sync

Run `voter.py CLI NEW_WORK_DIR --mounted --reply-cut retry --sync-minority
--check-sync-report` in the same private namespaces as the other mounted
checks. Omit `--overwrite` so the fixture uses a directory descriptor
and expects `FSYNCDIR` in the report.

After the fixture dropped the committed rename reply, directory `fsync`
returned `EIO` with one voter. The mount still refused file reads and
retained directory listings. The fixture restarted one follower and left
the original leader offline. Once voters 2 and 3 committed a new term,
`fsync` on the same directory descriptor confirmed the rename. The
retained listing still showed the old name, and a fresh listing showed
the new name.

The confirmation did not change member bytes or append another edit.
After all voters restarted, the exact file bytes and both listings
remained available, and both writers returned their grants. The stopped
holder reported `FSYNCDIR` at pending edit confirmation, not at the
quorum barrier. All three stopped journals agreed on the single rename
at index 3 and both releases. This test began the successful sync after
the new term committed; it does not measure election time.

| Trial log | SHA-256 |
| --- | --- |
| Pending rename through directory sync | `ab68722d7725bde531b8b0696d24f7fb2225dcf7e395d327585958dfedaf56b8` |

### Retry a failed file sync

Use `--mounted --overwrite --sync-minority` to stop the leader and one
follower after the mount acknowledges the second overwrite. The first
`fsync` must return `EIO`. Restart only the follower. Once the pair commits
a newer term, check both applied cursors against the last acknowledged
edit. Call `fsync` again on the same descriptor, without another write.
The second call must succeed. Both journals must still contain the same
two edits, including their log positions, with no extra edit beyond the
commit boundary. Neither member's root sectors may change during the call.

With the [staggered voter timings](#repeat-elections-after-a-split) on one
Linux VM, the first sync failed in 9 ms after losing voter 3 and a follower.
The pair recorded a newer commit by 1.360 seconds. With `--lose-slot-one`,
the first sync failed in 12 ms and the pair committed by 2.184 seconds
after a split vote. Both second syncs passed, as did cold readback and
grant return. These are process stops, not physical power cuts.

In `--sync-election`, an `EIO` still fails the test. The test now checks
recovery before reporting the original error. With the CLI from
`tidefs/tidefs@602468fde`, the first sync failed in 12 ms after losing
voter 2. The second sync and handback succeeded, but the test exited
with the original `EIO`.

#### Identify the first failed sync phase

After the mount stops, the CLI reports the first `EIO` from `FSYNC`,
`FSYNCDIR`, or `SYNCFS`. It distinguishes a failed pending edit
confirmation from a failed final quorum check and names the first failed
voter route when available. It does not change the error returned to the
kernel, the retry budget, or the conditions for grant return.

Run `--mounted --overwrite --sync-minority --check-sync-report` to
check the quorum barrier report. Add `--reply-cut retry` to leave a
committed overwrite pending and check the confirmation report instead.
Both Linux runs kept the initial quorum through mount. Each returned
`EIO` with one voter and recovered on the original descriptor. The
later barrier failure did not replace the first confirmation failure.
Neither run advanced an edit cursor or changed root sectors during
recovery. Cold readback and committed grant return passed. These cuts
do not explain the earlier sustained-run failure.

| Artifact | SHA-256 |
| --- | --- |
| CLI with sync phase reporting | `4800e67d0adb8344b91651d4323f5910c6d78c28f7a908c884fc405f09115f88` |
| Quorum barrier failure | `75c92b756a5e52ece5c16e2bb0885b5e270c411b72a22b31dc46f5f6071858af` |
| Pending edit confirmation failure | `3200bf55230c709c9c7a2e5a65d1696e58d1199b7ecf9c13bcf4dcab9557e89d` |

### Read during a leader election

Run `--mounted --overwrite --read-election`. Immediately after the
second acknowledged overwrite, stop the leader and call `pread` on the
original descriptor. The first call must return 321 bytes from offset 3,
including `QUORUM` at offset 7. Check that the pair committed a new term
and kept exactly two edits. If the read returns `EIO`, check recovery on
the same descriptor after the election, but still fail the test.

At `tidefs/tidefs@622ede685` the first read failed in 40 ms. Both
survivors had committed the new term by 1.470 seconds. A second read
succeeded. With the [bounded wait](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#read-an-open-file-after-leader-loss),
the first read succeeded in 1.770, 1.807 and 1.773 seconds. All three
trials refused minority reads and verified the journals after cold
restart, the file contents and grant return. One earlier attempt with
the change stopped before mounting: the voters reached term 8 without
committing the initial log. The read change does not address startup.

These runs used three voter processes on one Linux VM. In one
`--measure-read time` comparison with no siblings, 512 normal reads
ran at 163/s before and 279/s after. A single pair on a shared host
does not establish a speedup or a failover time bound. The
[partial reply](#partial-observation-replies) and lost overwrite reply
(`--reply-cut retry`) controls also passed.

#### Identify the first failed range read

After unmount and the grant-return attempt, the holder reports the first
failed `READ`. If an earlier edit is still pending, the report names that
condition without a voter route. If the range observation fails, the
report includes the error kind and the first failed route when available.
It does not include the filename, offset, or file contents. A read that
recovers on another route does not record an error.

Run `--mounted --overwrite --check-read-report` with `--observe-stream`
to test an interrupted range observation, or with `--reply-cut retry`
to test a read blocked by a pending edit. Both runs recovered exact bytes
on the original descriptor and returned both writer grants. The pending
edit was not published a second time. Neither run printed the report
while mounted.

#### Independent signed first-read repeat

On the [disconnected install of `tidefs/tidefs@b484b22e4`](../offline-transfer/README.md#offline-verified-b484b22e4),
the first `pread` on the original descriptor returned the exact 321 bytes
in all three leader-loss trials: 2.505, 2.504, and 1.756 seconds. In the first
two trials, the surviving pair reached term 4 after a split vote. All three
trials checked minority refusal, exact cold journals and file bytes, and
committed grant return. The partial-observation control recovered the
range and lookup replies, refused the exhausted sweep, and then read
and wrote exactly.

The FUSE tests used three voter processes on one stock Linux
`6.8.0-147-generic` host. Rocq and `rocqchk` checked `FilesystemMount` and
`FilesystemRead` from this revision: the bounded recheck preserves the
exact requested read and still requires fresh authority. The model does
not guarantee election or I/O timing. This is a read after leader loss,
not the first overwrite during repeated split votes.

| Test | Log SHA-256 |
| --- | --- |
| First read, trial 1 | `7e3d3c3502be3556c69484d6770365449a37b4e749cb3f32558de0052c3551cf` |
| First read, trial 2 | `da66ec7c47cd91712311481ebeb0e58c3a8a30ee414db5def12ba2af9df77024` |
| First read, trial 3 | `32ff656fb463c33194b0351eee1dd30f16ef4c31cf454f0224707745fb10b9db` |
| Partial replies and exhausted sweep | `34c80cf9ec4445346fa5d6dd9626bf789028b2cab89cfc0913c27f7c260e016b` |

### Look up a name during a leader election

Run `--mounted --overwrite --lookup-election present` or use `absent`.
Stop the leader immediately before `open(O_PATH)` on a present or missing
name. Check the existing inode and size, or require `ENOENT` for the
missing name. The surviving pair must have committed a new term. A lone
voter must return `EIO` for both names. An `EIO` on the first attempt
fails the test even if the same mount recovers later.

Before the change, the calls failed in 45 ms for the present name and
44 ms for the missing name while the survivors still recorded the old
term. Retrying just the FUSE `LOOKUP` callback did not fix the mounted
path. Linux can request root attributes for its permission check before
it sends the name lookup.

With the [bounded wait for both checks](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#look-up-a-name-after-leader-loss),
the first lookup resolved the present name in 1.842 and 2.917 seconds.
It confirmed the missing name in 1.844 and 2.534 seconds. All four runs
also checked minority refusal, exact edit history, cold readback and
grant return. These are measurements from three voter processes on one
Linux VM, not a failover time bound. Partial replies and lost edit reply
recovery passed in separate runs.

#### Identify the first failed name lookup

After unmount and the grant-return attempt, `filesystem-mount` reports
the first failed `LOOKUP`. It includes the error kind and the first
failed voter route when available, but not the filename. A verified
missing name still returns `ENOENT` without producing a report.

Run `voter.py CLI NEW_WORK_DIR --mounted --lookup-minority` in the same
private namespaces as the other mounted checks. The request gate waits
for `LOOKUP` so that an earlier root `GETATTR` failure cannot satisfy the
test. The fixture checks the refusal, confirms the missing name and
the original bytes after quorum returns, and requires one lookup report
after unmount. The older CLI without this report fails that final check.

In the matched Linux trials, the fixture held a kernel `LOOKUP` before
dispatch, stopped two voters, and resumed the request. The kernel
received `EIO` with and without the report. With the report enabled,
the holder logged the lookup failure only after unmount. After quorum
returned, the same lookup returned `ENOENT`, the original file still
contained the exact bytes, and the holder returned its grant. Neither
trial changed a member or recorded a filesystem edit. These trials do
not explain the earlier intermittent pathname-open failure.

| Trial log | SHA-256 |
| --- | --- |
| Without the lookup report | `bf949830aa9b62ca0fcbd4217445493ca39912abe2475d1b0f13133d95bbe03c` |
| With the lookup report | `d312199dde45502fe0340bac86e1d40f9329da55f93cd12475bf4f0a79091e40` |

In a separate trial, the fixture damaged an unrelated file's payload
on all three disposable members while holding a kernel `LOOKUP` for
a missing name. With all voters running and the recorded votes and
commit positions unchanged, the kernel received `EIO`, not `ENOENT`.
The holder reported `UnexpectedEof` after unmount. After the fixture
restored the original bytes, the same lookup returned `ENOENT` in the
same term, and both files read back exactly. All three journals recorded
the grant return and no filesystem edit. The test verifies lookup
refusal and recovery after restoration, not automatic repair.

| Trial log | SHA-256 |
| --- | --- |
| Damaged sibling and exact restoration | `b3f76d9bf51c52a0ea3e8fd3473c60f6d2aba3bd5fc8688c29d9cf20eec96e11` |

### List a retained directory during a leader election

Run `--mounted --directory-election`. Open the root directory before
renaming `source` to `destination`. Stop the leader, then call
`getdents64` on the retained descriptor. It must list `source` after the
surviving pair commits a new term. Use `getdents64` directly so a root
attribute check cannot wait for the election first. A fresh listing must
show `destination`. On a lone voter, both listings must fail with `EIO`.

Before the change, the direct listing returned `EIO` in 92 ms and the
survivors still recorded the old term. The retained descriptor recovered
after election, but the test still reported the first error.

With the [bounded wait](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#list-a-retained-directory-after-leader-loss),
the first listing succeeded in 2.535, 2.566, and 1.839 seconds on one
Linux VM. All three trials checked minority refusal, exact rename history,
cold readback, and grant return. Separate lost-rename-reply and partial
reply controls passed. Shared captures passed with both builds; each
build also had a trial fail while opening additional handles, before
the retained listing check. These trials do not establish a timing bound.

### Check rename operands during a leader election

Run `--mounted --rename-election majority`. The test holder pauses
after the kernel sends `RENAME` and before the mount checks the two
names. Stop the current leader and release the request. The first
rename must succeed, and the surviving pair must report the original
inode and bytes under the new name. After rejoin and grant return, all
three journals must contain exactly one committed rename and no extra
submission. `--rename-election minority` requires `EIO`, unchanged
names and bytes, and no edit.

With OpenRaft `0.9.26` on both builds, the baseline returned `EIO` in
77 and 109 ms. With the [bounded operand check](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#check-rename-operands-after-leader-loss),
all three first calls succeeded in 1.943–2.102 seconds. A lone voter
still refused. These trials on one Linux VM are not a timing bound.

#### Identify the first failed rename

After unmount and the grant-return attempt, the holder reports the first
failed rename. The report distinguishes a name check that failed before
submission from an edit error and says whether a request was pending
at the time. It includes the first failed voter route when available,
but omits both names. A pending-request report does not establish that
the rename committed.

Run `--mounted --check-rename-report --rename-election minority` to
verify a failed name check with no edit. Use `--mounted
--check-rename-report --reply-cut retry` to lose the reply to a committed
rename. Directory `fsync` recovered that rename without another edit,
and the successor read the same bytes after all voters restarted.

### Open a new directory handle during a leader election

Run `--mounted --opendir-election majority`. The test holder pauses on
the kernel's `OPENDIR` request after the root permission check. Stop
the current leader and release the request. The first open must succeed,
and a listing on that same descriptor must return the expected names
while only the surviving pair is up. With `--opendir-election minority`,
the first open must return `EIO` and a new open must work after quorum
returns. Both cases check grant return and an empty edit history.

Before the change, both majority trials returned `EIO` in 10–15 ms.
With the [bounded wait](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#capture-a-directory-after-leader-loss),
all three first opens succeeded in 1.770–1.785 seconds on one Linux VM.
A lone voter still refused. These trials do not establish a timing
bound or explain the earlier intermittent failure in the 64-handle test.

Retained listing and the 64-handle limit checks passed. In one lost
`O_TRUNC` reply control, directory sync recovered the edit, but the
later cold read returned `EIO`. The journals still agreed on the last
commit at cleanup and recorded newer uncommitted votes. Two baseline
controls and one repeat with the change passed end to end. Another
repeat timed out in the initial election check, before the mount.

#### Open the last directory handle during a leader election

With OpenRaft `0.10.2` on Linux `6.8.0-147-generic`, a local copy of
the `--opendir-election` fixture retained 63 directory captures and
gated the 64th `OPENDIR`. After stopping voter 1, the majority run
split its first vote. The original open succeeded in 2.572 seconds
and returned the expected names through the surviving pair.

With one voter alive, the gated open returned `EIO` after 75 ms.
Reading through an earlier capture also returned `EIO`. The next open
could take the last slot once quorum returned. In both runs all 64
captures then listed the expected names, a 65th open returned `EMFILE`,
and the holder returned its grant without submitting a filesystem edit.

An earlier majority trial stopped before mounting. The passing majority
trial waited for both enrollment listeners before bootstrap. The test
does not establish why startup stalled or explain the earlier intermittent
directory-capture failure. The default fixture is unchanged.

| Artifact | SHA-256 |
| --- | --- |
| CLI from the status diagnostic test | `503699a49925c0698c2d292008707661bcf34dd69e6315223bc96447eacb88b5` |
| Majority run log | `a293a2800d2944058ca06d4a876a98a57dd511079c638e0b69f570e390549f7f` |
| Minority run log | `e8ec618e2996477ccd5d11acb453933af532446334e16d788e5cf8d6426c33b3` |

#### Identify the first failed directory observation

After the clustered FUSE session stops, the CLI can report the first
failed directory observation: the root `GETATTR`, a fresh `OPENDIR`, or
a `READDIR` on a retained handle. The report includes the error kind
and, when available, the first failed voter route. It does not expose
paths or peer error text. It is not evidence that the grant returned.

In three mounted minority trials with OpenRaft `0.10.2`, a different
operation failed first in each run. The fixture then checked that a
second observation failed and restored quorum. The holder reported
only the first failure after unmount, not while mounted. All 64 captures
listed the expected names, and the holder returned its grant without a
filesystem edit. The baseline `OPENDIR` trial also recovered and returned
its grant, but did not identify the failed observation. These controlled
cuts do not explain the earlier intermittent failure.

With `--mounted --shared-directories`, three runs reached the 64-handle
limit and preserved the captures across rename and cold voter restart.
Each stopped holder reported a root `GETATTR` failure from the later,
deliberate minority check. None failed while opening the additional
handles. A fourth run stopped in the preliminary cold-pair election,
before the holder started.

| Artifact | SHA-256 |
| --- | --- |
| CLI with the observation report | `18f53f3da585f87782b236e1d89e0edc29fd1227c1daa9b925bdf3ed61b6527a` |
| Baseline log | `4f382fb010a1ed6b91edc260a3537029b096af786ac6f0d2c377222cc5ab5e2c` |
| First `OPENDIR` failure | `c876e19a3a7315d9562111b93a651e19ed6af2aa3dffa777ce428fc0d57fd9d3` |
| First `READDIR` failure | `a48a232c30590493a60253a0c7ca066404f29f6e9b8fa6ad0f416dea441f7653` |
| First root `GETATTR` failure | `e47f91b5798987b3303971cd2587f8f85a7481ed9b45ee1ce191d69adc395901` |
| Passing 64-handle logs (identical output) | `47289afe2aa2cf5f2cb12f2e193c1cf4c58d4bc33e85e1eb789ad35e0b97c585` |
| 64-handle run stopped before mounting | `d171779684f787b5f6b699d50ede4c33242361e2b72ac13c52716c1d6bc8646d` |

#### Trace directory capture at the kernel boundary

Four `--mounted --shared-directories` runs on Linux 7.4-rc6 passed
rename, cold readback, and grant return. The FUSE trace paired replies
by connection, `INIT` generation, and request number. On the holder
that performed the rename, each run recorded 65 successful `OPENDIR`
replies and one intentional `EMFILE` before rename, with no `GETATTR`
or `READDIR` errors in that interval. The later minority test caused the
first directory failure in the stopped-holder report. The traces
reported no dropped events.

An initial guest boot had a group-writable `/run`. TideFS refused to
retain the first capture and returned `ENOMEM` before the handle-limit
test. The four runs above used a root-owned `/run` with mode `0755`.
Neither result explains the earlier intermittent failure.

| Artifact | SHA-256 |
| --- | --- |
| Serial log with all four trace hashes | `23414ca3c3a91c1c85153982118c35c8f912f481c95ebb0e833766522e26da15` |

### Stat an open file during a leader election

Run `--mounted --resize --stat-election`. Resize the file on the original
descriptor, stop the leader, then call `fstat` immediately. The first call
must report the same inode and the new length, after the surviving pair
commits a new term. A lone voter must return `EIO` rather than report file
attributes. Check the original overwrite and single resize in the journals,
the zero-filled extension after cold restart, and grant return.

Before the change, the first `fstat` returned `EIO` in 16 and 53 ms. Both
survivors still recorded the previous term. The retained descriptors
reported the correct size after election, but the test still reported the
first error.

With the [bounded wait](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#report-file-attributes-after-leader-loss),
all three first calls reported the correct size and inode in 1.776,
1.792, and 1.803 seconds on one Linux VM. Minority refusal, exact edit
history, cold readback and grant return also passed. These measurements
do not establish a failover time bound.

### Open an existing file during a leader election

Run `--mounted --open-election majority`. The test holder pauses after
reading the kernel's `OPEN` request, so the pathname and permission
checks have already finished. Stop the current leader before releasing
the request. Check the first `open()` without `O_TRUNC`, read the exact
bytes from the surviving pair, and verify grant return and an empty edit
history. Use `--open-election minority` to stop a second voter at the
same point. That first open must return `EIO`.

Before the change, three majority trials returned `EIO` in 16–249 ms.
With the [bounded wait](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#open-an-existing-file-after-leader-loss),
all three first opens succeeded in 1.795–2.587 seconds. One followed a
split vote. The minority run still refused, and a new open after quorum
returned read the original bytes. These runs used one Linux VM and do
not establish a failover time bound.

#### Identify the first failed file inode check

After the clustered FUSE session stops, the CLI reports the first `EIO`
from a file inode check. The report distinguishes file `GETATTR` from
ordinary `OPEN` and includes the error kind and the first failed voter
route, when available. It does not expose file names or peer error text.
It is separate from the directory report and does not change `O_TRUNC`,
retries, or the kernel error.

In two mounted minority controls, a gated ordinary open and an `fstat`
on a retained descriptor each failed first. The next failed `fstat` did
not replace the first report. The holder emitted the line only after
unmount. Once quorum returned, the original and reopened descriptors
read the same inode and bytes, and the holder returned its grant
without submitting a filesystem edit. The baseline open control also
recovered and returned the grant, but emitted no inode report.

After rebasing onto directory memory admission, both inode controls
and the existing directory report passed. One earlier run on that build
reported the expected first `OPEN` failure, then stopped on `EIO` when
reopening after quorum returned. The repeat passed. These checks do not
explain that later failure or the earlier intermittent `fstat` error.

| Artifact | SHA-256 |
| --- | --- |
| CLI with inode reporting and directory memory admission | `76b687c3115c43818431ee96a8cafcee0871e86649cb84bbea4eaaf2ff8a8d55` |
| First `OPEN` failure, passing run | `40cbc450b62544e3fab56ee83faf5d8a4e7801d5facd37143d5d335e2324ab5a` |
| First file `GETATTR` failure | `d2f3493f154ebab80c82dd9c5e102cda5b58385df403b3d1a9ef151d06016238` |
| Directory report regression | `75bda3e52dbdc83d3e0965b55fa03d0ed0b5c9bbcbab70a6d3553d6ea58f38d7` |

#### Trace the first reopen after quorum returns

In three mounted controls on the same CLI, a test shim matched FUSE
requests to replies by request ID and recorded only the headers needed
to identify the operation and result. The gated `OPEN` and subsequent
file `GETATTR` returned `EIO` with one voter alive. After all three
journals agreed on the new term, the first reopen succeeded in every
run. The two `GETATTR` requests, `LOOKUP`, and `OPEN` all received
successful replies. The reopen did not advance the commit index. Both
descriptors reported the expected inode and read the expected bytes.
The holder returned its grant without a filesystem edit.

These traces do not explain the earlier `EIO` after quorum returned.
The product and the default fixture are unchanged.

| Artifact | SHA-256 |
| --- | --- |
| First traced reopen run | `46231632b95c72bb9090664926bf029f97b18b5f89b9a56039c97bd1f92f901c` |
| First run's FUSE header trace | `a498eddcdff84977961402879688899d6e0a3dc998db429ebe7f2ed018014624` |

### Resize during a leader election

Run `voter.py` with `--mounted --resize --write-election`. After one
synced overwrite, the test stops the leader and immediately calls
`ftruncate` on the same descriptor to extend the file by 33 bytes. The
first call must succeed after a newer term commits. Check the original
inode, zero-filled extension, one resize in each surviving journal,
minority refusal and the same two edits on all voters after restart.
An independent write after `EIO` checks recovery but cannot pass the test.

At `tidefs/tidefs@8706b013f`, `ftruncate` returned `EIO` in 214 and 90 ms.
The survivors still had the old term and no resize. With the [bounded
inode check](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#resize-an-open-file-after-leader-loss),
the call succeeded in 1.954, 2.634 and 1.898 seconds after stopping voter 3,
and in 2.841 seconds with `--lose-slot-one`. These were separate elections
on one Linux 6.8 VM, not a failover time guarantee. A path lookup can
still fail before the mount receives a resize request.

#### Identify the first failed resize

After unmount and the grant-return attempt, the holder reports the first
resize `EIO` from an inode check or edit request. The report names
`SETATTR` or `OPEN` with `O_TRUNC` and says whether the edit was never
submitted, remained pending, or left no pending request. It includes the
error kind and first failed route when available, but not the filename
or requested length. It is not a receipt for an edit or a grant return.

A gated `SETATTR` returned `EIO` with one voter and submitted no edit.
Only the patched holder reported the failed inode check. In separate
runs, the fixture withheld the reply to a committed resize through
`SETATTR` and through `OPEN` with `O_TRUNC`. Each `fsync` recovered the
exact edit without republishing it. Cold readback and both grant returns
passed. The resize fence and retry rules did not change.

| Trial log | SHA-256 |
| --- | --- |
| Baseline inode check refusal | `9b1e4c35dbed6a786fd822236b8d3b901ba4725c25763d68e9a04d7daada2a66` |
| `SETATTR` refused before submission | `ec2a507339a2b6834d77191844865217e7fde68bb53cece869e9bcb1d7a2ba99` |
| Lost `SETATTR` reply | `bdf4431dbe981ab043ab47f490c5ae3b739104c7b42bb174902cab5283a0d955` |
| Lost `OPEN` with `O_TRUNC` reply | `66eef10ba9978c9b3b4148b6275ce3ce80f096dcbac6eefb49f7406b0a99b815` |

### Overwrite during a leader election

In the [sync election command](#sync-during-a-leader-election), replace
`--sync-election` with `--write-election`.
Stop the leader *before* the second overwrite and issue one `pwrite`
without waiting for the election. Require a newer committed term when
it returns. The stopped voter must have the first
edit only. Both survivors must commit the same two edits, and all three
journals must agree after restart. A single voter must refuse both sync
and write. An `EIO` on the first write fails this test even if a later
call might work.

To isolate the inode check from election timing, use
`--mounted --overwrite --observe-stream` without a reply cut. The relay
closes the next observation connection on each route while all three voters stay
up. It leaves edit connections alone. At `8d19be61f` this returned `EIO`
before submission. With the bounded recheck the write completed, the
retained descriptor read the new bytes and the three cold journals
contained the same two edits.

On one Linux VM the unmodified CLI failed three immediate leader-loss
writes in 15–51 ms. With the recheck, two of three writes completed in
an initial run. Spacing the three rechecks evenly instead recovered only
one of three writes and one of three syncs. In a final run with the
original pauses, writes succeeded in 1.840 and 2.280 seconds. The other
write failed in 1.791 seconds. The two survivors had voted for different
leaders in term 3. All three journals still ended at the first edit in
term 2. All three `--sync-election` controls passed. These are separate
elections, not a guarantee of failover time.

### Recovery after a split vote

If `--write-election` gets `EIO` on the first write after leader loss,
it records both survivors' votes and waits up to 12 seconds for each to
commit in a newer term. This is a diagnostic wait after the failed call.
It does not extend the holder's timeout or repeat the failed write.

Before calling `fsync` after the error, the test checks that no journal
contains a second edit, even beyond its commit boundary. It reads the
original bytes on the same descriptor. An unresolved edit would block
this read. Only then does it write `LIVE` at offset 0 instead of `QUORUM`
at offset 7. After the minority, cold restart and grant return checks,
the holder log must confirm that the inode check failed before submission.
The test re-raises the first `EIO` even if recovery succeeded.

In six trials on one Linux VM with the CLI from `844106611`, four first
writes succeeded. In both failures voter 2 had stopped and voters 1 and
3 had each voted for themselves. Times below start just before `pwrite`.
The last column reports when the test saw both commits, not the exact
time the election finished.

| First write | Committed term at error | Split vote term | Both newer commits observed by |
| --- | ---: | ---: | ---: |
| `EIO` after 2.044 s | 3 | 5 | 3.258 s |
| `EIO` after 1.952 s | 2 | 3 | 2.261 s |

Both mounts recovered without reopening the file. On all three voters
in each failed run, the second edit at index 6 contained `LIVE`. Neither
failed `QUORUM` write appeared in the journals. The root copies matched
on each member and the apply cursor pointed to the second edit.

### Time from leader loss to commit

`--write-election` and `--sync-election` check that all three journals
agree on the leader and committed term before stopping the leader. A
voter's first readiness message can outlive its term. The test samples
the two surviving journal images and waits 5 ms between samples. The
sampler sends no requests to the voters. `voted` reports a candidate.
`elected` reports a committed vote. Check `log term` separately to see
whether the new leader has committed a log entry.

The original 420–719 ms election timeout alone did not predict the
first vote. OpenRaft 0.9.24 adds the 720 ms leader lease
when the last vote was committed. It checks elapsed time since the last
vote update, not since the test killed the process. After a split vote,
the candidate waits for its election timeout without that lease.

In eight trials on one Linux VM with the CLI from `tidefs/tidefs@844106611`,
the first new vote appeared 1.229–1.502 seconds into the call. All six
writes with no observed split succeeded. Both remaining trials showed a split:

- Voters 1 and 2 voted for themselves in term 3. Both recorded a term 4
  commit by 2.040 seconds. The write succeeded at 2.159 seconds.
- Voters 1 and 3 voted for themselves in term 4. The write returned `EIO`
  at 2.074 seconds. The first term 5 vote appeared at 2.201 seconds and
  the first committed vote at 2.265 seconds. Both journals showed a term 5
  commit by 2.434 seconds. A different write on the same descriptor worked.

The sampler can miss short states. These are observation times, not
exact transition times or a failover guarantee. In an earlier set of
eight trials that included sampler startup in the timed call, two writes
failed. One failure came after a committed vote was visible but before
either journal showed a newer log commit.

### Repeat elections after a split

With `--mounted --overwrite`, use `--write-election` or `--sync-election`
to stop the current leader. Normally the test elects a replacement before
mounting, so voter 1 tends to survive the cut. Add `--lose-slot-one` to
skip that preliminary election. The test checks that voter 1 leads at the
cut. Voters 2 and 3 must then recover together.

On one Linux VM we alternated builds from `tidefs/tidefs@7a9d9abbf`
with and without the [new voter timings](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#separate-repeated-filesystem-elections).
Each build passed eight first writes. The original build passed one of
two first syncs. In the failure, voters 1 and 2 each voted for themselves
in terms 3 and 4. Neither journal showed a newer commit before `fsync`
returned `EIO` at 2.565 seconds.

With the new timings both syncs passed. One write followed a split
between voters 1 and 3. Both journals showed a newer commit by 2.004
seconds and the first write succeeded at 2.546 seconds. With voter 1
stopped in four additional trials, both writes and both syncs passed.
All successful runs checked minority refusal, exact edit history, cold
readback and grant return. These elections do not establish a failure
rate or a bound on failover time.

An [independent disconnected-build repeat](../offline-transfer/README.md#offline-verified-985546fd)
passed 12 first-operation trials, including first overwrite and `fsync`
after the loss of each voter. Each also checked minority refusal, exact
edit history, cold readback and grant handback.

#### Independent signed first-overwrite repeat

On the [disconnected install of `tidefs/tidefs@963aab361`](../offline-transfer/README.md#offline-verified-963aab361),
the first overwrite on the original FUSE descriptor succeeded in six
leader-loss trials (1.772 to 2.528 s), covering the loss of each voter.
Two elections had one split vote each. All trials checked exact edit
history, minority refusal, exact cold bytes, and committed grant return.
The three voter processes and mount ran on one stock Linux
`6.8.0-147-generic` host. None of these trials saw repeated splits.

With all observation routes interrupted for up to 3.25 s, the first
overwrite returned `EIO` in 2.504 s after 12 new connections. The fixture
verified the original bytes and checked all journals for even an
uncommitted second edit before issuing another operation. The subsequent
overwrite and `fsync` both succeeded in separate 2.2 s interruption
windows, with exact cold readback and committed return.

`FilesystemMount` passed Rocq and `rocqchk`: overwrite requires a fresh
inode observation, a failed first write keeps its error, and bounded sync
rechecks do not resolve an uncertain edit. These rules do not bound Raft
election duration. Combined run log SHA-256: `8a86047ed40a65f318c12f44f6e5b06ec528a06782bf0fe211a2e73a24fd0e05`.
Rocq log SHA-256: `654a9caf9a3b208b7ca141661c830a4df288900dc6247ea1839d5b5888f04d99`.

### Late observation recovery

Use `--mounted --overwrite --observe-window` to isolate the holder's
rechecks from election timing. The relay closes observation connections
on all three routes until the call returns or the cutoff expires. It
leaves edit connections and voter traffic alone.

With the CLI built from `tidefs/tidefs@6a32b959f`, a 2.2-second cutoff
exhausted all four sweeps. The write returned `EIO` at 1.844 seconds
after opening 12 connections. With the [new schedule](../../openspec/changes/design-verified-tidefs/cluster-protocol.md#sync-after-a-filesystem-leader-disappears),
the same write succeeded at 2.881 seconds. A separate 2.2-second cutoff
during `fsync` also recovered, at 2.567 seconds. Each call opened 10
connections. The three-second deadline covers extra observation work,
not the subsequent edit.

With a 3.25-second cutoff, the write failed later: 2.543 seconds instead
of 1.853. Both versions stopped after 12 new connections. The test checks
that all journals still end at the first edit, even beyond the commit
boundary, and reads the original bytes before any sync. The holder must
report that it failed the inode check without submitting the edit.

In separate tests on the same Linux VM, six of eight first writes and
both first syncs succeeded after leader loss. Two writes succeeded after
one split vote each. The two failures followed repeated splits. The
sampler saw both new log commits at 2.981 and 3.719 seconds, after the
last recheck. Both mounts recovered on the original descriptor. These
independent elections do not establish a change in the failure rate.

#### Signed reproduction of the final overwrite retry gap

Two mounted trials on Linux `6.8.0-147-generic` used the [disconnected
install of `tidefs/tidefs@963aab361`](../offline-transfer/README.md#offline-verified-963aab361).
The test extended `--observe-window` with an outage ending at 2.65
seconds, between the last check at 2.5 seconds and the three-second
extra-work deadline. Both writes returned `EIO` at 2.504 seconds after
12 new observation connections. The relay cut observation only; the
voters stayed healthy and edit traffic was not blocked.

Neither refusal added a journal edit, including uncommitted tails, or
changed bytes on the retained descriptor. A distinct write on that
same descriptor succeeded with the existing 2.2-second cutoff. Both
runs checked `fsync`, minority refusal, exact cold bytes and committed
handback. This reproduces the client-side gap, not repeated Raft votes.
Combined run log SHA-256: `d8ffb00755e11a8dbc0a36b8e71a24004d54ca4de64eaf903de58a27983bd52a`.

#### Signed first overwrite refused after two split terms

On the same signed baseline (`tidefs/tidefs@963aab361`), two mounted
trials stopped the leader process and isolated the surviving Raft
listeners without blocking their holder routes. Both survivors voted
for themselves in two successive terms. The original `pwrite` returned
`EIO` at 2.511 and 2.506 seconds. The Raft routes reopened at 2.789
seconds; both survivors recorded a newer commit by 3.146 and 3.072
seconds, respectively.

Neither refusal changed the committed command history or appended an
uncommitted edit. A distinct write on the retained descriptor recovered;
minority sync still refused. After all three voters restarted, a distinct
holder checked the exact cold bytes and returned its grant. These are
process cuts on one host, not independent power failures. They reproduce
the late first-overwrite failure during an election. They do not establish
an election-time bound or qualify a fix.

| Baseline arm | Split terms | Log SHA-256 |
| --- | --- | --- |
| Stop voter 1 | 2, 3 | `1ac16ddf703acb5fda8c6e0f8256d6ce4fdbf72bcbfc2dc81da34587b1adbce1` |
| Stop voter 3 | 3, 4 | `89b308fa4b1c3d7c6bc611d624a7673b349a501d9393593e49a02abf86fc6462` |

#### Signed candidate overwrite and resize after two split terms

On Linux `6.8.0-147-generic`, a timed variant of the leader-cut fixture
reopened the Raft routes at 2.781–2.782 seconds. Two runs on the signed
baseline `tidefs/tidefs@963aab361` still returned `EIO` before reopening
(2.510 and 2.506 seconds). The fixture checked the command history,
including the uncommitted suffix, before restoring those routes.
Neither baseline refusal submitted an edit.

With the same cuts, the disconnected signed candidate `tidefs/tidefs@63ed57ab2`
completed the first `pwrite` in 4.044 and 4.037 seconds, and the first
`ftruncate` in 4.202 and 4.026 seconds. Both survivors voted for themselves
in the same two successive terms before the routes reopened. The original
call succeeded on the retained descriptor after a new term reached quorum.
Each arm checked sync, minority refusal, exact cold bytes, and committed
grant return after all three voters restarted. The candidate adds one
bounded read-only inode check before an edit is submitted. The Rocq
model checks the bound and the fresh-inode requirement, not election
timing or hardware failure domains.

A separate observation-only cut lasting 4.75 seconds still refused the
write before submission in 4.044 seconds (15 new connections), leaving
the journal and bytes unchanged. The same descriptor then overwrote
successfully with a 3.78-second cut and synced with the existing
2.2-second cut. These are candidate results, not shipped-head or
sustained performance acceptance.

| Evidence | Log SHA-256 |
| --- | --- |
| Matched baseline and candidate election cuts | `1bf2bb4be27f37d36ce9bcdf1fb1db0f6fd90dcd74399608c50e126a8832b98b` |
| Bounded observation cuts | `18d430136aed5fc29bb46de6e7ab32afae052d7910593d03b8e01ba996a07b47` |

The signed candidate `tidefs/tidefs@3c40c2e7` repeated these checks with
retained directory reads, `fstat`, and compact rename included. The two
first writes returned in 4.027 and 4.023 seconds; the first resize
returned in 4.026 seconds. A 4.75-second observation cut still refused
before submission in 4.004 seconds. Twelve mounted arms also covered
present and absent pathname lookup, pending `fsync` without republishing,
and cold bytes and grant return. The two 96-write runs are smoke checks,
not sustained performance evidence. Combined log SHA-256:
`607de0d3ac505f1b6bc12e9f1ce20858590ced663566f6979772e4cd29247faa`.
The implementation landed at `tidefs/tidefs@d55536629`. The candidate
measurements above are separate from the shipped-revision repeat below.

#### Signed repeat on the shipped overwrite revision

The [disconnected install](../offline-transfer/README.md#offline-verified-333038d3e)
from `tidefs/tidefs@333038d3e8d5162ffca43102ba0fdc1f38df0b32` passed all
12 mounted checks on Linux `6.8.0-147-generic`. With the Raft routes cut
until 2.781 seconds, two survivor pairs split their vote for two terms.
The first overwrites returned in 4.052 and 4.029 seconds; the first resize
returned in 4.027 seconds. The command history had no edit from these
calls while the routes were closed. The original descriptors succeeded
without a second call. Each cut verified minority sync refusal, cold
bytes on all three voters, and committed grant return.

An observation-only cut of 4.75 seconds still refused before submission
in 4.004 seconds. A 3.78-second cut let the original overwrite finish in
4.031 seconds; sync retained its previous wait and returned in 2.506
seconds with a 2.2-second cut. The same signed CLI passed retained `fstat`
and directory reads, present and absent pathname lookup, compact rename,
and pending `fsync` without republishing the edit.

Rocq checked the fresh applied-inode rule and retry bound with the
existing quorum observation rules. It does not prove election liveness
or wall time. The three voter processes shared one host; the healthy
96-write arms did not test sustained load or separate failure domains.

| Artifact | SHA-256 |
| --- | --- |
| Mounted checks | `676ebf628a0142af5a921069c16581985ff5e2c761047d0acb20ce4a9de006b2` |
| Rocq and `rocqchk` | `794faf8d517003679d4debeac894e79ee0992d3bc13932d8248fe7a40439939b` |

#### Signed `syncfs` lost-reply repeat on `3c99cf487`

The [exact offline install](../offline-transfer/README.md#offline-verified-3c99cf487)
passed the mounted `syncfs` lost-reply gate for a committed overwrite and
a committed rename on packaged Linux 7.3.8. The original descriptors
recovered without republishing either edit. A minority refused with
`EIO`; after all three voter processes restarted, the fixture verified
exact data and committed grant handback. The rename also passed the
directory capture check.

All three voters ran in one KVM guest. This did not test independent
machine losses, a network partition across hosts, or sustained load.
The installed run log SHA-256 is
`f56a4c741247c9c4f83a059655b82c8594c4e9364a07e736d3eb1053c7c9ba6d`.

<a id="late-observation-on-offline-5466ee2c"></a>

Two independent mounted trials used the [disconnected installed CLI
`tidefs/tidefs@5466ee2c`](../offline-transfer/README.md#offline-verified-5466ee2c)
on a stock Linux FUSE host with three local voters. A 3.25-second outage
refused the write before submission in 2.507 and 2.543 seconds, leaving
all journal positions and the bytes on the open descriptor unchanged.
With a 2.2-second observation outage, both overwrites committed within
2.675 seconds and both syncs returned in 2.506 seconds. The refusal used
12 new connections; each successful retry used 10. Both runs also checked
minority `EIO` and exact bytes from a fresh owner after handback.

A separate trial acknowledged its first write after losing a voter in
1.783 seconds. This is one successful election, not closure of
[repeated split votes](#recovery-after-a-split-vote). Rocq 9.0.1 closed
four `FilesystemMount` properties for bounded re-observation, fresh
inode state and quorum authorization. The model does not prove voter
liveness or these timings. Trial log SHA-256: `569d19191d88564c3f5d0e2e24d8892cb8417fdd7e9d3323fb690e35ffb42e5b`.

#### Signed `syncfs` lost-reply repeat on `590993a58`

The [signed `tidefs/tidefs@590993a58` receiver](../offline-transfer/README.md#offline-verified-590993a58)
passed separate overwrite and rename arms. Both kept the original file
descriptor, retried `syncfs` without republishing the committed edit,
refused minority access with `EIO`, and recovered exact state and
committed handback after restarting all three voter processes in one
Linux 7.3.8 guest. This repeats the process-loss check on the combined
revision. It does not qualify separate failure domains or sustained
performance.

Log SHA-256:
`4f9a014a604d45e07f6b566d79fb5d10085bd59391b8385d068bd3ed79a9ee0e`.

### Delayed observation reply

On the [disconnected install of `tidefs/tidefs@adac07013`](../offline-transfer/README.md#offline-verified-adac07013),
`--mounted --overwrite --delay-read-reply` delivered a complete reply
after the voter had closed its idle connection. The next read on the
same descriptor opened a fresh connection, kept the same leader, and
returned the exact requested bytes in 4 ms in this run. The older
`tidefs/tidefs@83dbbf933` run reused the closed connection and returned
`EIO`. The new reuse budget starts when the holder sends the observation,
not when the reply arrives.

The `--observe-stream` control verified 64 reads with two new TLS
connections. It recovered after idle expiry and partial replies, and
refused an exhausted sweep before the next read recovered. In the
`--delay-edit-reply` control, the voter closed before the relay delivered
199 protected reply bytes, and the next observation used a fresh
connection. All three arms checked minority refusal, exact cold bytes,
and committed grant return on Linux `6.8.0-147-generic`. These runs used
three voter processes on one host. They do not qualify the first write
during a leader election, clustered ublk, or latency under load.

[Rocq and `rocqchk`](../../proofs/cluster-delegation/FilesystemRead.v)
checked the exact revision's observation rules, including discard of
incomplete replies and reuse before the idle cutoff. The rules assume
fresh quorum authority and exact selected-root observations. They do not
prove the timing or the behavior of TLS.

| Artifact | SHA-256 |
| --- | --- |
| Delayed read reply | `e62c6d89c18389aed0c31f8c2607be00f234c2c5a2932db8e2e5b649a810f30b` |
| Observation stream | `34c80cf9ec4445346fa5d6dd9626bf789028b2cab89cfc0913c27f7c260e016b` |
| Delayed edit reply | `32dea39d206c999d7d52f8db5a34a4521c760473a67bec070d4c0876b173764b` |
| Rocq check | `9fd6996fef795157054fc04886e90350053857d36bb4a3f460ed6c0124366bf2` |

### Adjacent payload reads

Run `voter.py` with `--mounted --overwrite --measure-read trace
--read-siblings 13 --measure-payload-pair` from
`experiment/cluster-fs-payload-pair` at `tidefs/tidefs@150cc42f0`.
Compare the full CLI at `tidefs/tidefs@ded61e417` with the experimental
build at `tidefs/tidefs@26cffffd7`. Use fresh output directories for each.
The candidate tries one two-frame read only for adjacent append-only
placements. It verifies both frames in logical inode order before the
usual full-root and retained-data checks; an unreadable pair falls back
to the existing single-frame path.

On Linux `6.8.0-147-generic`, all three voters placed consecutive payloads
11 frames apart. For 64 exact 17-byte FUSE reads, each build issued 1,792
member `pread` calls and read 7,864,320 bytes. These are calls and bytes at
the kernel interface, not physical-media traffic. The trial rejected
pairing for this layout and did not proceed to latency measurement.

Both builds refused an unrelated damaged inode with `EIO` and returned
exact bytes on the same descriptor after restoration. Both passed EOF,
minority refusal, cold readback, and committed handback. The Rocq audit
passed. The mounted fixture exercised the ordinary fallback, not a
successful pair, and this result does not qualify performance.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `1e63a61b6a948c1e5c6ff7b46135e9e3ea5a9ae25aa1b8b6353e3eb474e2fa64` |
| Candidate CLI | `fe72957b1007cae1d390b980b2b4d005e1cf9fbe2928ae661f669f3dcf7c6e0a` |
| Summary log (identical for both builds) | `4d2d55735a587ef869b5acdb34a509669db40f5d37cd0dafdc028e39aae69078` |
| Rocq audit | `a401329a3a99a15cb0691b039c8ead1060423fbfd56dcf1889b6f076ab015045` |

### Exact logical digest receipts

Use `experiment/cluster-fs-root-receipt` at `tidefs/tidefs@38a7b7536`.
Compare the full CLI at `tidefs/tidefs@15def3e1c` against the experiment.
Run `voter.py` with `--mounted --overwrite --read-siblings 13
--measure-digest-receipt --measure-read trace` in fresh output directories
in private network and mount namespaces. Use `--measure-read time` for
three untraced pairs in control/candidate, candidate/control,
control/candidate order.

One volatile receipt records a successful logical digest for the exact
physical root and enrollment. It skips logical rehashing, not media
reads, frame authentication, predecessor checks, or fresh quorum. It
retains no file bytes and does not change write planning or recovery.

On Linux `6.8.0-147-generic`, each traced build issued 1,792 member
`pread` calls for 7,864,320 bytes over 64 exact partial reads. All eight
runs rejected damage to a sibling and to the preceding file version and
recovered on the same descriptor after restoration. Minority refusal,
EOF, cold readback, committed handback, and the Rocq audit passed.

| Build | Median reads/s | Median run p95 | Rate spread | p95 spread |
| --- | ---: | ---: | ---: | ---: |
| Control | 904.6 | 1.311 ms | 3.87% | 18.23% |
| Candidate | 986.7 | 1.248 ms | 15.53% | 23.96% |

Each timing run verified 512 17-byte reads. Spread is the range divided
by the median. This is a TideFS-only diagnostic on one Linux host, not
an OpenZFS or CephFS comparison. The run did not pass the noise gate.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `af0754376b836ce8a3d1b6ba5ff677701d2d58c7f36aaf218438d9ed1854885b` |
| Candidate CLI | `52ce8ec109c8d5408e2ccd7d19b2c672ec923afdc0e045d97f631457a28bd8fb` |
| Trace summary (both builds) | `1c4da04c7d8e8734b3b0f78aeb78d4ab8884cd5dde0c16dc9051e5f0180cd877` |
| Rocq audit | `a401329a3a99a15cb0691b039c8ead1060423fbfd56dcf1889b6f076ab015045` |

### Pair adjacent root metadata

Compare the full CLI at `tidefs/tidefs@4debbc201` with
`experiment/cluster-fs-root-metadata` at `tidefs/tidefs@2e57b939a`.
Run `voter.py` with `--mounted --overwrite --read-siblings 13
--measure-root-metadata --measure-read trace` in fresh output directories
in private network and mount namespaces. Use `--measure-read time` for
three untraced pairs in control/candidate, candidate/control,
control/candidate order.

Enrollment reused the existing catalog. Its new allocator was three
sectors away, while the retained predecessor's allocator still touched
that catalog. The candidate read that adjacent pair together and checked
both frame digests before parsing. It retained no bytes across requests.
A failed pair fell back to the original reads; unrelated frame checks
and quorum were unchanged.

On Linux `6.8.0-147-generic`, 64 exact 17-byte reads used 1,792 member
reads on the control and 1,728 on the candidate: 28 and 27 per request.
Both transferred 7,864,320 bytes. Both refused damaged catalog,
allocator, sibling, and predecessor frames and returned exact bytes on
the same descriptor after restoration. EOF, minority refusal, cold
readback, committed handback, and the Rocq audit passed.

| Build | Median reads/s | Median run p95 | Rate spread | p95 spread |
| --- | ---: | ---: | ---: | ---: |
| Control | 805.5 | 1.330 ms | 1.85% | 13.38% |
| Candidate | 781.1 | 1.616 ms | 1.59% | 16.52% |

Each timing run verified 512 reads. Spread is the range divided by the
median. No trial established a gain; the p95 spread also exceeded the
5% noise gate. This was not an OpenZFS or CephFS comparison.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `1fe6d554109044da4406f38c76709ab7ccc3940ff840e70411c3ab437eb69e60` |
| Candidate CLI | `0b53ab8943c6f5d22913308dd61dc9b79112fd55343b1e9f699509a1203c87e0` |
| Control trace summary | `7408c0a39dd699f0841925384c37a66008c5537295e5eb3f7b744311fb102ce6` |
| Candidate trace summary | `0da1c1227c9446400b9591c6f27529bd7ea6ad61f4d5c5514422319667030623` |
| Rocq audit | `a401329a3a99a15cb0691b039c8ead1060423fbfd56dcf1889b6f076ab015045` |

### Reuse shared catalog metadata within one observation

Compare full CLIs from `tidefs/tidefs@354b2dae5` and
`experiment/cluster-fs-shared-metadata` at `tidefs/tidefs@24f75660c`. Run
the experiment's `voter.py` against both builds in fresh mount and network
namespaces on Linux `6.8.0-147-generic`. Use `--mounted --overwrite
--read-siblings 13 --measure-root-metadata --measure-read trace` for
read counts. Repeat with `--measure-read time` in control/candidate,
candidate/control, control/candidate order.

Enrollment reused the complete catalog placement of the predecessor. The
candidate reuses the already verified catalog and decoded namespace only
within that observation. The walk still registers every edge against the
current root's allocation frontier. It still checks payloads, allocator,
lifecycle, and quorum. A different catalog, non-filesystem catalog, or
catalog with retirement records does not take this path. The next request
starts a fresh walk.

Across 64 exact 17-byte reads, member reads fell from 1,792 to 1,536 and
bytes from 7,864,320 to 6,815,744. Both builds refused damage to the shared
catalog, shared namespace manifest, a sibling, and the predecessor's
payload. They returned exact bytes on the same descriptor after restoration.
EOF, minority refusal, cold readback, and committed handback passed. The
37 member tests and the two Rocq catalog reuse lemmas passed.

| Build | Runs (reads/s; p95 in ms) | Median reads/s | Median run p95 | Rate spread | p95 spread |
| --- | --- | ---: | ---: | ---: | ---: |
| Control | 716.8; 1.664 / 802.0; 1.384 / 806.5; 1.393 | 802.0 | 1.393 ms | 11.18% | 20.10% |
| Candidate | 834.1; 1.330 / 819.9; 1.349 / 787.2; 1.525 | 819.9 | 1.349 ms | 5.72% | 14.46% |

Each timing run verified 512 reads. Spread is the range divided by the
median. Timing noise exceeded 5%; this is not a qualified speedup or a
comparison with OpenZFS or CephFS.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `4379493f7465e262c63cb09dd22f792747bc0480b129d3c697df792658818d70` |
| Candidate CLI | `8d369376302a4acab7b7e04940ffcd669da68aaf9f8cd240443434c51981bacb` |
| Shared fixture | `1758754063d1750a857825fa5310a30e5cc270ae93b797cf4c9df550080650b5` |
| Control trace log | `a09372ad7aeb1f314c2b91111083b04b02120f39f48c4a2ebdb4bab60de8c584` |
| Candidate trace log | `433ce08f68ac0a3cb706a588ffdea6ed3ed26bd0a3a1c23e8b68d5f1b53bd4fb` |

## Kernel CephFS read reference

The fixture at `tidefs/tidefs@e45f59bdd` compares canonical TideFS FUSE with
kernel CephFS on one disposable Linux `6.8.0-147-generic` VM (six vCPUs,
18,416,124 KiB RAM). It runs both on ext4-backed disposable storage and
alternates three fresh clusters per implementation in CephFS/TideFS,
TideFS/CephFS, CephFS/TideFS order. The TideFS CLI is from
`tidefs/tidefs@960684dd9`. Ceph 19.2.3 uses three monitors, one active MDS,
and three BlueStore OSDs on 2 GiB direct-I/O loops. Both CephFS pools use
three replicas with a minimum of two, CephX and secure msgr2. The runner
checks all placement groups are active and clean before and after the run.
TideFS uses three authenticated voters. Neither clusters nor backing
files span physical failure domains.

Use the experiment's `validation/clustered-filesystem/cephfs.sh NEW_WORK_DIR
ABSOLUTE_CEPH_MDS` in private mount and network namespaces on a disposable
root-run QA VM. Use its `voter.py CLI NEW_WORK_DIR --mounted --overwrite
--read-reference` in the same kind of namespaces with a fresh `/run` for
TideFS. Both arms use `read_probe.py`, the same 14 verified files, 128 warmup
and 8,192 measured round-robin 4 KiB direct-read requests (exact short files
and EOF), then 64 warmup and 2,048 measured stat/predictable-miss/list batches.
Startup, shutdown, and recovery are outside timing. CephFS verifies exact
contents after fresh mounts; TideFS additionally checks minority refusal,
cold voter recovery, and committed grant handback.

| Run | Direct reads/s | Direct p95 (ms) | Namespace batches/s | Namespace p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| CephFS 1 | 2,332.10 | 0.518 | 8,483.37 | 0.166 |
| TideFS 1 | 708.35 | 1.808 | 78.22 | 15.597 |
| TideFS 2 | 771.61 | 1.619 | 79.61 | 14.703 |
| CephFS 2 | 1,895.63 | 0.638 | 7,733.29 | 0.180 |
| CephFS 3 | 1,911.48 | 0.644 | 8,962.01 | 0.150 |
| TideFS 3 | 757.98 | 1.722 | 80.26 | 14.393 |
| CephFS median | 1,911.48 | 0.638 | 8,483.37 | 0.166 |
| TideFS median | 757.98 | 1.722 | 79.61 | 14.703 |

Every CephFS run beat every TideFS run on both workloads. The TideFS median
p95 was 2.70× higher for direct reads and 88.50× higher for namespace batches.
Maximum deviations from the median exceed 5% in both direct-read metrics for
both arms and for namespace p95. This is a diagnostic comparison: CephFS
keeps normal kernel metadata caching, while canonical TideFS FUSE confirms
its mounted view with fresh quorum. The contracts differ. This is not an
OpenZFS or xfstests gate, a cache algorithm attribution, or a release pass.

| Artifact | SHA-256 |
| --- | --- |
| TideFS CLI | `634309ca0c3be13dcd169b8b87269b6f6dca18084d2b94a303a855f9a4e9f6e9` |
| CephFS runner | `3c420293d5f86247e7e4929237084b9e80701558b6ae72b8dc105d9f74d1e80f` |
| Shared probes | `6fe3666645414094267c02ad71f8fd50df3b29e453d70265307acbc75f6bbf6a` |
| TideFS runner | `c15bb4f5df60cfb358771b7bd778dca0f04ae48bbad40c5be22db9e75a98b524` |
| CephFS 1 console | `643678ec8014e30b3d4c09584c83594972c3bab6e38e8226678cd568917d13c2` |
| TideFS 1 console | `1f6ee2d7d13fe1f0e69fcff2b206dc79ffbe25413cefa20b17d9e683aebafce0` |
| TideFS 2 console | `3d11724923293a861726712b0a5c98d9c9743c639bc58965e1287da594533d5b` |
| CephFS 2 console | `0ff1e84846f5f5e1a84f422e70a0f297821b33cb85b59d1e22df2c07e98abad1` |
| CephFS 3 console | `45eb66acb49d85bbb3236aaf5a9e3ca94099aab169d669eea4d84c9a9e193cc7` |
| TideFS 3 console | `1d3c86e1ddf83f83c9b31d0932928b17e5a8b14581cc4ac73c406145ff2e80b9` |

### Attribute warm namespace confirmations

Use `experiment/cluster-namespace-phases` at `tidefs/tidefs@cb881341c`.
Run `voter.py CLI NEW_WORK_DIR --mounted --overwrite --read-siblings 13
--namespace-phases time` in private mount and network namespaces with a
fresh `/run`. Use `--namespace-phases trace` to record the holder's
confirmation calls and all three voters' member preads on the same
monotonic clock. The holder keeps a bounded trace in memory and emits it
after the authenticated handback attempt. No name or file data enters
that trace. The fixture checks exact attributes and listings, minority
refusal, cold recovery on the held directory, and successor handback.

Each Linux `6.8.0-147-generic` run measured 128 warm repetitions of each
operation against 14 files. The two traces agreed on every sequence and
read count. The p95 ranges below come from the two runs with tracing off.

| Client operation | Ordered holder confirmations | Member preads per operation | Untraced p95 (ms) |
| --- | --- | ---: | ---: |
| Pathname `stat` | Root attributes, lookup hit, file attributes | 84 | 4.899–7.457 |
| `fstat` on open file | File attributes | 28 | 1.419–1.938 |
| Repeated pathname miss | Root attributes, lookup miss | 56 | 3.555–4.346 |
| Pathname `open` and close | Root attributes, lookup hit, file attributes, open | 112 | 6.598–6.962 |
| Open, list, and close directory | Root attributes, capture, root attributes, first page, end of listing | 140 | 7.003–8.005 |
| List an open directory | Root attributes, first page, end of listing | 84 | 4.827–4.991 |

Confirmation calls accounted for 92.8–93.3% of the summed traced syscall
windows. Voter preads summed to about 5% of the same windows; that time
falls within the observation path, not in addition to it. The trace
does not split confirmation into network, quorum barrier, authentication,
or decode time. Among other costs, tracing itself adds work. The sample
does not qualify performance or change the prior CephFS comparison.

| Artifact | SHA-256 |
| --- | --- |
| Diagnostic CLI | `6711631ce96c499ff1d411d719f4a3804f7d5a565744dd603575eb02564e1706` |
| Runner | `c9078dcca1237cb8b452a1878e47e9e195134a8fe09bceb653b1e1df1f757ea0` |
| Time 1 console | `3733a5caa519c7327290cb6fedb285a4e8ba15d21de477bf6c65f016c7316e35` |
| Trace 1 console | `086cc749099b4b18f3876ccbab5bb81864e631000dc8afae947336724663adfc` |
| Trace 2 console | `46be8510d5ffd2251c0b4872129e51a52db185435173f4ef6b208fe3dd407c06` |
| Time 2 console | `4aa9eb403d57b31ca773ab8a21646533a43692a487f8d0376d9b21c34d56fdca` |

### Reread exact barrier placements

The candidate at `tidefs/tidefs@4c6d987a6` keeps a receipt with at most
64 frame placements and four retained roots per attached voter. Only the
full verifier can fill the receipt. Before reusing it, the voter runs a
fresh root scan, matches the enrollment, retained roots and copy verdicts,
and rereads and authenticates each named frame. If any check fails, the
full walker decides the result from that scan. The receipt contains no
payloads and supplies no quorum or grant authority. It does not change
file lookup, edits, on-disk recovery or the transport.

Use the candidate's `voter.py CLI NEW_WORK_DIR --mounted --overwrite
--read-siblings 13 --measure-read trace --barrier-receipt-probe` in private
Linux mount and network namespaces with a fresh `/run`. Use
`--measure-read time` for timing runs without the trace shim. The control CLI is from
`tidefs/tidefs@3e3a86f3b`. Both ran on Linux `6.8.0-147-generic` in the same
VM. Both rejected a warm listing after deliberate sibling data corruption
on all three voters and again with only one voter. The original directory
handle served exact names after repair and after all voters restarted.
The holder returned its grant, and cold readback and committed handback
passed. The Linux voter suite covered retained-predecessor corruption after
warming the barrier. The cluster-delegation Rocq audit passed.

| Workload, 64 operations per build | Control preads | Candidate preads | Control bytes | Candidate bytes |
| --- | ---: | ---: | ---: | ---: |
| List an open directory | 5,376 | 3,264 | 23,592,960 | 24,379,392 |
| Open, list, and close a directory | 8,960 | 6,144 | 39,321,600 | 40,370,176 |
| Retained file read | 1,792 | 1,792 | 7,864,320 | 7,864,320 |

Grouped reads lowered syscall counts at the cost of reading about 3% more
bytes for listings; these are not physical media I/O counts. Each untraced
run measured 512 repetitions per operation. The three pairs ran in
control/candidate, candidate/control, control/candidate order.

| Workload | Control median ops/s | Candidate median ops/s | Control median p95 (ms) | Candidate median p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| List an open directory | 253.3 | 343.1 | 5.374 | 4.083 |
| Open, list, and close a directory | 156.3 | 167.8 | 7.930 | 7.245 |

Variation exceeded the 5% gate in both arms. One pair also regressed on
pathname stat p95 and sync p95. This diagnostic is not qualification
against OpenZFS or CephFS. No runtime change landed on `master`.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `4b7826b53f8793924410b5f00b9f94a2bbea5de5b88986cef1f12793948b2890` |
| Candidate CLI | `0e00c9c91f63fd887e839886b3582338ca4f0e46e0b4339efaef10151a5f9075` |
| Runner | `42122a16b98300f09d2dc1b4697d83888e03cafe275582bed0730db602125e35` |
| Control trace console | `23c2c2c417cc6044ec9805423297d2b7d9fceb06f51890ae4accf70a799169d0` |
| Candidate trace console | `e9f476d39d710a117b2cbd4ad74b31f062076d26b81e2b5b78fe5e2d21a40686` |
| Linux voter tests | `3df4ead8b84e77231778fcabd8ee233b79ff2a70653511641f57459962dcf69f` |
| Rocq audit | `adec21d477068558822cad049a32fd7233a3032b8faf32107f72c925e761175c` |

### Share the last node RAM cell

Run `voter.py CLI NEW_WORK_DIR --mounted --overwrite --mixed-cell snapshot`
in private Linux mount and network namespaces with a fresh `/run`. Repeat
with `--mixed-cell cluster` and a new work directory. Both runs used Linux
`6.8.0-147-generic`, a real read-only snapshot FUSE mount, and a real
clustered FUSE mount backed by three authenticated voters. The fixture
reserves 319 of the node's 320 128 KiB cells with Linux byte-range locks.
It checks the two carriers' actual payload-cell and dataset locks on the
same policy inode, not just admission logs.

- **Snapshot first:** The snapshot takes the last cell and returns its
  original bytes. The clustered mount refuses a new directory capture
  with `ENOMEM` without changing the snapshot's locks. After snapshot
  unmount, a new capture takes the cell without remounting clustered FUSE.
- **Cluster first:** A retained directory takes the last cell. The snapshot
  bypasses retention and returns exact bytes without changing the
  clustered charge. Closing the directory releases both locks. A fresh
  snapshot export takes the same cell; the clustered mount can take it
  again after snapshot unmount.

In both runs the clustered file returned exact bytes under contention.
After quorum loss the retained directory refused listing with `EIO` and
kept its charge. After all voters restarted, the same descriptor returned
the correct names while retaining that charge. Closing the descriptor
released the cell, and cold readback and committed grant handback passed.
The local RAM and cluster-delegation Rocq checks also passed. This checks
one node's retained cache, not kernel page-cache memory, cross-node limits,
or competitive performance.

The landed snapshot mount charges one 128 KiB cell per Pool and dataset
when the host policy is configured. A full host serves snapshots without
retaining clean data. With no policy, the legacy read cache is unchanged.
The local `--snapshot-ram cell` check used a private `/run` with an empty
`/run/tidefs`: two snapshots on separate Pools took distinct cells while
a whole-Pool contender bypassed. All reads and cold reopen were exact.

| Artifact | SHA-256 |
| --- | --- |
| Full CLI | `666a366e0d897ab808d480d662acb36cfc041fdc7f5f013adea4004e62d3812d` |
| Snapshot-first console | `e124d62be905ad8e743672326234b64ef4c5bd4f70d7db7211335e72c6264114` |
| Cluster-first console | `00b19cbfe17ebba0f1f50ed7a634e0c9427ea08f97c7f03a19dd4187d34b18cf` |
| Local snapshot console | `eff190b92371f8ac9dc88ef60daea926ae5bf30d33ddc5ecc1ecb45e02be5188` |
| Local RAM Rocq check | `3fe43fc2d3f227e7b64c4911cbdd4476f23eeb9cd8f133e44bf593c6f3f67359` |
| Cluster-delegation Rocq audit | `10faddeafe7e9d968675ce5eaf0b01faab2e6fd0e5ad6a0ade14661eae387ef2` |

### Retained holder range under node RAM admission

Compare full CLIs built from `tidefs/tidefs@8e5b30114` (control) and
`experiment/cluster-fuse-range-cell` at `tidefs/tidefs@3bf515bca` (candidate).
Use the candidate branch's `voter.py`. Enter private network and mount
namespaces and mount a fresh tmpfs at `/run` in each run. Use a fresh work
path and pass `--mounted --overwrite --read-siblings 13 --range-cell
control|bounded --measure-read trace|time`, selecting `bounded` only for
the candidate. The fixture refuses to initialize policy on a shared `/run`.

The candidate retains at most one exact range per mount, under the
same node and dataset RAM reservation as managed peer readers. A hit
still checks the complete selected and retained graph at a fresh voter
majority and publishes through the current writer gate. The experiment
adds no wire protocol or journal record. It does not charge cluster RAM.

All eight matched Linux 6.8.0-147 carrier runs passed: a full node
retained nothing; release of node pressure admitted one cell in the
candidate; a damaged unrelated sibling caused `EIO` on the populated
range. Repair restored exact bytes on the same descriptor. An overwrite
changed the bytes for the same range, and a minority could not serve that
populated range. The cold restart and authenticated handback passed. The
full cluster-delegation Rocq audit passed with the added publication rule.

Across 64 exact 17-byte range reads, each build issued 1,792 voter-member
`pread` calls for 7,864,320 bytes. The traced candidate avoided 29,410
reply payload bytes across 130 confirmed hits over the whole run, which
also exercised larger ranges. This counts omitted payload, not TCP bytes.

| Exact 17-byte read metric | Control | Candidate |
| --- | ---: | ---: |
| Median of three 512-read runs, reads/s | 819.7 | 800.9 |
| Median p95, ms | 1.376 | 1.342 |
| Rate spread as percentage of median | 13.35% | 8.87% |
| p95 spread as percentage of median | 25.22% | 22.06% |

Both builds exceeded the 5% stability bound, and the candidate did not
reduce voter I/O. Do not promote the experiment or infer a speedup over
CephFS. A useful next experiment must reduce the authenticated voter work
or demonstrate a benefit at larger network-bound ranges.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `b0be6d40dae9fc0deaec2c819561137178cc2f6693fa719e6dd403be76489bad` |
| Candidate CLI | `356e598d20492fdf70d1c1b264fd2ba62fcfa619b5a6b278e422460c99655fb5` |
| Control trace summary | `a3ba56d5231e8a4ad880a68d769471cb8269d5038de208d2bd85272b38aa6209` |
| Candidate trace summary | `e8bb4a912e93f83fd08792daead09eba7d5c972e9257691f813c0ece5e287c30` |
| Runner | `26fb31b38ee5039a2cd17dff9c7eb94b2ca845fbac52ecf9acdd0f19ac98aed4` |
| Rocq audit | `a07dd21bcc5cbb17c0a0e72808e17099b91a4b713bd56370b3319fd08d567117` |


### Compare a held clustered directory cursor

Run `machine.py CLI KERNEL BUSYBOX NEW_OUTPUT --directory-cursor --minority`
in private mount and network namespaces. The Linux probe reads each dot
record in a separate short `getdents64` call and saves the cursor before a
synced rename. It expects no buffer change on minority `EIO`, then checks
resume, EOF, seek and the old inode/name with the same descriptor after
quorum restarts. A new descriptor enumerates the new name and the same
inode. The test returns the grant, checks a distinct FUSE successor and
verifies the single committed rename on all three cold members.

Add `--native-holder MODULE` for the native version on the matching kernel.
The current native profile fails the first entry with `EOPNOTSUPP`; this
is the missing product behavior, not an accepted native cursor run.
