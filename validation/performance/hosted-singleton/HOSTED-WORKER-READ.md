# Verify raw read frames on the shared host worker

A private trial moved raw frame and placement verification out of the
FUSE dispatcher. The Pool still chooses the exact body and receipt
locations under its existing raw pin, decodes the receipt, and retains
its reply authority. No on-media format or placement rule changed.

The `TDR1` request carries those locations, the expected payload digest,
and a digest of the exact receipt bytes the Pool admitted. The trusted,
root-only worker checks both positioned frames with the existing raw
verifier and compares the payload and receipt to those two witnesses.
On success it returns only the object payload, with the submitted witness
fingerprint, in an exactly sized sealed output file. The owner checks
terminal descriptor custody, seals, size and witness fingerprint before
it consumes the bytes. It still checks the manifest checksum, chunk
identity, and live handle and view. A worker reply cannot publish or
release the owner's pin early. This does not extend trust to a remote or
unprivileged service. The Rocq model checks rejection conditions given
trusted verification; it does not prove the wire, kernel or provider.

## Mounted validation

- Injected body, trailer and receipt corruption, and a member read error,
  each returned `EIO` without data on the original FUSE request. The
  injections changed only the worker's read result, not the disk. Linux
  could retry through small reads of that unchanged file. Cold reopen
  verified the file and guard byte-exact. The test did not inject a
  separately valid raw frame with the wrong admitted receipt bytes.
- An older provider refused the new request before any body read. The
  original FUSE request returned `EIO`; cold reopen was exact.
- With a read held, a second same-mount worker read completed and a
  truncate still caused the original reply to return `ESTALE`. With a
  nonterminal read at shutdown, the owner exited in 0.469 s, withheld
  export, and denied takeover until worker death. Cold reopen was exact.
- With two Pool owner processes using one service, holding the sole
  write worker still let hosted reads on both mounts complete. Holding
  the sole read worker let both mounts complete writes and `fsync()`.
  The other request on the held lane stayed queued. Both Pools reopened
  byte-exact.

## Measured result

Twelve same-binary traced runs compared owner-side in-place verification
with worker verification, three runs per arm at each client count.
All 16 reads per run traversed the worker and reopened exactly. The
scheduled reclaim tick was omitted equally to isolate verification.
The worker-to-owner interval includes the worker's remaining computation
and output, as well as dispatch delay; it is not pure socket latency.

| Clients | Verifier | Owner frame stage, median | Last member read to owner status, median | FUSE ingress to reply send, median |
| ---: | --- | ---: | ---: | ---: |
| 1 | Owner | 405 µs | 52 µs | 913 µs |
| 1 | Worker | 15 µs | 502 µs | 884 µs |
| 2 | Owner | 403 µs | 328 µs | 1,277 µs |
| 2 | Worker | 15 µs | 526 µs | 913 µs |

Forty untraced runs used ordinary scheduled reclaim for all TideFS arms.
Five repeats per arm and client count read the same sixteen 128 KiB
files and verified the same 2 MiB set again on read-only reopen. The
OpenZFS 2.2.2 arm used the same user workload and record size. The
protected reclaim join was not combined with this trial.

| Clients | Mode | Median MiB/s | Median file p95 |
| ---: | --- | ---: | ---: |
| 1 | Native TideFS | 124.06 | 1.60 ms |
| 1 | Hosted, owner verifies | 69.09 | 10.56 ms |
| 1 | Hosted, worker verifies | 70.73 | 10.16 ms |
| 1 | OpenZFS | 278.12 | 0.72 ms |
| 2 | Native TideFS | 155.57 | 2.31 ms |
| 2 | Hosted, owner verifies | 80.84 | 11.90 ms |
| 2 | Hosted, worker verifies | 99.86 | 11.10 ms |
| 2 | OpenZFS | 466.86 | 0.78 ms |

**Keep the runtime private.** Moving verification off dispatch helped at
two clients but did not close the native or OpenZFS gap. At one client
most of the verification cost moved to the wait for the worker. Before
another narrow verifier change, address the broader placement and
maintenance dependencies: prove independent ordinary writes within one
Pool and avoid withdrawing live logical reads for maintenance that does
not change their file. Preserve the final owner and raw-pin checks.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `b6d571012154f517f4dde576bfde9e0acbd68c73` |
| Timing and mounted fixtures | `d2478540b9a88b6bee767723ccd055889b1c2ea4` |
| Older-provider fixture | `8cf6721a047d5ffbc7bd975f8b71778a69f8c0f6` |
| Linux `tidefsctl` | `58f84498f42181e1ae95324362b137ff88fd1a4d908e07257c096ae3281bc810` |
| Linux `tidefs-host-io` | `68ad94d6bbc93f67425e6bf0de2aa295c4295cde00582a7c74c13f3555683595` |
| Mounted correctness manifest | `6569f98f63999c630bc157a3d92bb1a2fbdead7cb7a6ccac8902bf35bb533cad` |
| Phase manifest | `36b6181e6da70d2a0c89536d3146ed6f15eecaefe95fa88e41e09b4b347bfb0e` |
| Timing manifest | `f854aa4d94c49626d4ddec4bae83fc41feaa1dcf3ce8e1d699630af46fed9ec7` |
