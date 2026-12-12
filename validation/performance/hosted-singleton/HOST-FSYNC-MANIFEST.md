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

## Scope and next gate

The experiment covers the initial predecessor read for a bounded, plain
manifest on a writable Linux singleton root mount. It does not move ordinary
read payloads, later predecessor reads, encoding, member writes or publication
onto shared lanes. The owner still copies the small sealed frame pair into its
verification buffer. No cross-Pool capacity, cancellation, provider loss,
crash-recovery or matched throughput claim follows from these rows. The
runtime stays on `experiment/host-fsync-manifest`.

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
