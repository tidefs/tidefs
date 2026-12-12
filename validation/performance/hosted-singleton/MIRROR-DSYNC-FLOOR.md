# A mounted mirror refuses synchronous writes below its protection floor

Both healthy FUSE runs acknowledged an aligned 4 KiB `O_DIRECT | O_DSYNC`
overwrite and recovered the new bytes after owner loss. Both runs with
one member explicitly offlined returned `EIO` and recovered the old file.
Neither arm synced or closed the writer before killing the owner.

## Carrier and cut

Use the unmodified optimized `tidefsctl` built from `tidefs/tidefs@c271f6549`,
ordinary FUSE on Linux `7.0.0-44-generic`, a fresh private mount namespace,
and two disposable 256 MiB file-backed members per case. Configure
`replicated=2`. Seed a three-page file and a guard file, sync those files
and their directory, export, and remount with both members.

Open the existing file with `O_WRONLY | O_DIRECT | O_DSYNC` while both
members report `Online`. In the refusal arm, offline one member by GUID
through the running owner and verify status reports exactly one `Offline`
and one `Online`. Write a distinct aligned page at offset 4 KiB with `pwrite`.
Keep the descriptor open, kill and reap the owner, then close the descriptor
and unmount. An `ENOTCONN` from that post-kill close is not the write result.
Reopen read-only with both backing files and verify the whole file and guard.

| Order | Members online at `pwrite` | `pwrite` result | Read-only reopen |
| --- | ---: | --- | --- |
| 1 and 4 | 2 | 4,096 bytes | New middle page; original neighbors and guard |
| 2 and 3 | 1 | `EIO` | Original 12,288-byte file and guard |

This checks the acknowledgment and refusal boundary for an existing-file
overwrite under administrative offline. It does not test a fault during
publication, missing-member import, loss of a physical drive or power,
or the latency or throughput of either route. No runtime path changed.

| Artifact | SHA-256 |
| --- | --- |
| `tidefsctl` release binary | `a8a27164d64d576548103e2d3344c1df71203393588ce05c00da685907a5b004` |
| Private fixture | `198ca02b34c452c1efee1ae9e9943a9e7d857c2c04431ee208adba3120f86893` |
| Four-case carrier log | `c0aa02608d7f48d5c1ed7a198c6109f16f2e3e6b6e1a9b94dd1e3d36a6cb939a` |
