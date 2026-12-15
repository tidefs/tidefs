# Same-mount read during an ordinary file sync's cold manifest read

An ordinary TideFS read completed while `fsync` on another file on the same
mount waited for its predecessor manifest. With the experiment disabled, that
read waited for the manifest hold to end. Both runs returned exact bytes after
a clean export and cold reopen.

## What the proof and test cover

The candidate lends a read-only member descriptor and the exact import record
lock to a separate host read process. A raw generation pin protects the two
selected frame addresses during the handoff. The worker returns the receipt
and manifest in a sealed memory file and closes its descriptors before replying.
The Pool owner checks both frames, their receipt and the current predecessor
before it uses the layout. The existing final `fsync` still controls the reply.
`HostedFsyncManifest.v` on the experiment branch models the terminal-custody
and verified-use conditions; it does not prove the socket implementation.

On Linux `7.0.0-44-generic`, the same release CLI created and imported a fresh
256 MiB singleton file member for each row. The control held the owner's first
positioned manifest read. The candidate held the host worker before it fetched
the manifest frame on the exact member. The fixture opened the two file handles
before arming either hold, and checked that `fsync` did not reply early.

| Row | Ordinary read on the same mount | File `fsync` |
| --- | --- | --- |
| Host reader disabled | Waited through the hold | Succeeded after release |
| Host reader enabled | Completed during the hold | Succeeded after release |
| Host worker returned `EIO` | Completed during the hold | Returned `EIO`; retry on the same handle succeeded |

Every row checked exact writer and guard bytes after a clean reopen. The error
row injected the failure before the worker read the manifest; it did not alter
the member. Clean reopen after retry is not a power-loss recovery test.

## Dirty close, process loss, and shared worker capacity

The first candidate held the only primary dirty-image credit while the host
worker fetched the manifest. A close on a different dirty file waited for
that credit on the same dispatcher that handles host completions. Neither
call returned after the worker was released. The revised candidate budgets
raw manifest reads separately. It acquires a dirty-image credit after the
worker finishes and checks the exact Pool, dataset, mount and inode before
materializing the file. The close returned during the hold; the original
`fsync` returned after release. All three files matched after cold reopen.

| Linux fault or limit | Observed outcome |
| --- | --- |
| Kill the host worker during the manifest hold | `fsync` returned `EIO`. A new provider served a retry on the same handle. The writer and guard matched after cold reopen. |
| Kill the Pool owner while the worker holds its member | The waiting `fsync` disconnected. A read-only import refused takeover and left the member unchanged. After the worker drained, the same provider process stayed up and the Pool reopened at the exact pre-sync state. |
| One read worker, two separate mounted Pool owners | While A held the worker, B's ordinary read completed, but its `fsync` did not enter the provider's manifest read. B reached that read and synced after release. |
| Two read workers, same two-owner fixture | B reached the provider's manifest read and completed `fsync` before A's release. |

Both worker-count rows used the same CLI and provider binaries, with fresh
members for each Pool. Both Pools reopened with exact writer and guard bytes.
This shows that the bounded manifest reads share host workers across Pool
processes; it does not measure throughput or the general foreground read pool.

## Queued syncs on one mount

The earlier candidate returned `EAGAIN` to a second qualifying `fsync`
while the first held the Pool's manifest-read credit. The revised adapter
queues the second request without pinning a member range or capturing a
write image. It rechecks the handle and current state when the first reply
retires. An unrelated direct read completed while both syncs were waiting.
An injected `EIO` on the first sync did not prevent the second from
completing before the first caller retried. All files matched on cold reopen.

The queue test also filled the experimental limit with one active sync and
32 parked requests on separate inodes. The next request got `EBUSY` and an
unrelated read still completed. After release, all parked callers completed
and the refused caller retried successfully. This refusal is an experiment
limit, not the final product backpressure policy.

## Retire the manifest read after losing its status connection

The earlier worker-kill test proved that the worker had exited before a
retry. A closed status connection alone does not prove that the worker
has released the member. In the older experiment, an error could consume
the pending manifest and free its raw range. The teardown drain also
accepted end-of-file without a status as success. Neither path is on
`master`.

The new experiment fails the original `fsync` once and keeps the raw
range and manifest credit charged. With per-request pipe custody, the
adapter polls that pipe after status loss. It starts the next queued
`fsync` only after release. Without release evidence it fences further
mutation and leaves the raw range charged until reopen. In either case
the abandoned manifest cannot materialize the write. The Pool still
owns selection and both barriers.

In two mounted status-loss runs, A received `EIO` while the worker still
held the manifest read. An unrelated read on the same mount completed.
The trace found only A's manifest submission before release. B then
submitted its own read and synced before A retried. The other four
mounted runs covered a terminal worker error, the ordinary queue,
its 32-request limit, and progress on another Pool using the second
shared worker. All six exported and reopened with exact writer and
guard bytes. In a separate owner-kill control, import refused takeover
while the worker held the delegated claim. After release it reopened the
exact predecessor and guard without changing the member.

Four focused Linux transport tests covered early status loss, an early
success status, untracked end-of-file, and a terminal worker error.
[HostedFsyncManifestRetirement.v](../../../proofs/local-root/HostedFsyncManifestRetirement.v)
checks the credit, successor, and single-reply rules given a correct
release observation. These rows do not measure handoff cost or
power-loss recovery. Keep the runtime experimental.

| Custody evidence | Revision or SHA-256 |
| --- | --- |
| Experiment and fixtures | `f67ab4ccfd9ed87d1514659907c054cfb91bc0a3` |
| Six mounted queue and worker cases | `bccf3cbfd5a5ea3332e17f064dd18f6d08cf665369af16145a064beb1430fd7f` |
| Mounted owner-kill control | `3864444dce75f444b5756dfff2ef8752228120159b2959abc01298d89c9f465f` |
| Focused Linux transport tests | `2885f4b669a6d34cbe4a36a209fbb055c42d197fdab5c3dadcb2c408b8496511` |
| Rocq compile and kernel check | `4e6e23b69747d3a217c0e11ef7103537249f7faaf03bab475c9da54cf2e3d32a` |


## Export after the worker loses its status connection

After `fsync` returned `EIO`, `pool export` refused while the last file
handle was open. The adapter did not start its drain. The close returned
success while the worker still held the read. The fixture then retried
normal export, without a lazy unmount or a forced disconnect.

| Worker release | Export and cold reopen |
| --- | --- |
| Held past the two-second drain deadline | The adapter reported teardown failure and the CLI returned nonzero. The mount detached without changing the member. Read-only import refused takeover while the worker held its claim. After release, the original writer, sibling and guard matched byte for byte. |
| Released after the adapter entered drain | The adapter completed its drain and export succeeded. Read-only reopen found the exact patch staged by close and the unchanged sibling and guard. The original `fsync` had already failed; export supplied the later durability boundary. |

Two runs per arm used fresh disposable file members. A separate control
repeated the queued `fsync` test on the same binaries. Test-only trace
points bracketed the adapter call and did not change its deadline. This
qualification changed no runtime source. It covers graceful export of
the opt-in predecessor fetch, not failure during physical writes or
root selection.

| Export evidence | Revision or SHA-256 |
| --- | --- |
| Mounted fixture and trace points | `c19fd2df4e100fc5699999222b9801b8c2ccd2f9` |
| Five mounted runs | `f1af65c98bbbbbce63dbb66aa2adfa8c53f9bc810654a5137150675b950637a6` |
| Exact input and binary manifest | `36701320faa5371d82f5119f56e564538fe4ed0d3693f7b1d6da3b0f17cb4ff0` |


## Scope and next gate

The experiment covers the initial predecessor read for a bounded, plain
manifest on a writable Linux singleton root mount. It does not move ordinary
read payloads, later predecessor reads, encoding, member writes or publication
onto shared lanes. The owner still copies the small sealed frame pair into its
verification buffer. The process-loss rows do not exercise power loss during
media writes, selected-root recovery or cancellation. The bounded queue
covers the primary mount only. Production backpressure, host admission
when the provider's socket queue is full, the shared write lane and matched
throughput remain open. The runtime stays on `experiment/host-fsync-manifest`.

| Input | Commit or SHA-256 |
| --- | --- |
| CLI source | `0816580e45eb8d42f1db5775b242a8f24f5e825b` |
| Fixture source, paired hold | `9038b09594b75244fbfafa3982fef26f92ebe67b` |
| Fixture source, failure and retry | `fc9bc2c86cc6b13b3caa47601de80e4a72370394` |
| CLI binary | `855e2f9b937e4dabb8981f79fb001de629136a0fd559401585d447c6a05c6c44` |
| Worker binary, paired hold | `de387f1c1f27fa703ee1b8293a08e889ebf0aeb7373fb522a5eb8284d947aee1` |
| Worker binary, failure and retry | `df6ab412fe25f9799223b52ee1b8c678d901994a75ef99c049d7f45d06b3df48` |
| Paired hold log | `ed15cc121bf6164c3b7cd317d9cf9ec23b80790fdad114b6910a80488872538b` |
| Failure and retry log | `90c3f9604f98df795d107381b6842d1c16cb9ffb5d7bc25a6b29150e3bf123f3` |
| Revised CLI source | `68d3fefff7ee4919949ba0bee12b028af4921189` |
| Dirty close fixture | `e5b6deee42e7c2566d7dac4d60dc6b635ef75400` |
| Worker-death fixture | `b88bc16f00a7047315b8b14cdcc1f22ba38bd346` |
| Owner-death fixture | `46ef12de31516166b67ff4c9faa405e7943bb6be` |
| Two-Pool fixture | `eb49ac8e962c6b1d7b0f6530a6a562b22ccbe0c6` |
| Revised CLI binary | `bfe28953abd151ff1ea0737035e243e6a085d80515f5bc2074954dd8e129368d` |
| Worker binary, two Pool | `0bddd0cb3cc937e5a21abb5d4a4401c0bcd437439f88b23ad2512b0919e85449` |
| Dirty close control log | `74dd02eca29f0ee3f97e02d6f716c1cc0ddaa8c9ed967c90de86848594d43da7` |
| Dirty close candidate log | `769a268a633479c4acfa1d8dfad62a4f513c39afcbaa30bcbaf262b51295df86` |
| Worker-death log | `63331c626052be5170f8a5828b53eaa7bcfe3cd739b54e9c710abd5ab20c3b7c` |
| Owner-death log | `a0fdd3c0282719e96e31d3aa68bb25b574de60e39c947c7bdc28c7d11bf258e9` |
| Two-Pool log | `1eb56f11a71c4d6b732406f5d77ce63d0a2bf1c9c3c9864ff95f131109af3ec3` |
| Queued CLI source | `068caac06057d2f6297399966776072d353e109c` |
| Queued CLI binary | `89740435b9c005bbfaadef4536eca7e20e5d4ee2e177a4857d762760d7b2700e` |
| Queued success and failure fixture | `e691a1f1f0eed5c3dd69bb0abe9ea7109c222468` |
| Queue cap fixture | `01b4ceb4599cca21204012476ce052ed67909137` |
| Queued success and failure log | `1e492509c1ba3aace70b8b3633cfa90c4a99288734ea4547557c44681560266b` |
| Queue cap log | `d154fd1d6e5065ae58c466815314c8023fec70d473925e2b6a24d1c1964528a4` |
