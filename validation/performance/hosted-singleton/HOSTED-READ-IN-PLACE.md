# Verify the hosted read buffer in place

The private verifier borrows the payload and receipt from the worker's
terminal output buffer instead of copying each into a second buffer. The
raw verifier recomputes the compact checksum over the encoded chunk and
compares it with the record header. The filesystem then compares that
verified value with the manifest checksum rather than hashing the same
slice again. Raw framing, both production trailer digests, the placement
payload digest, the decoded receipt comparison, and filesystem chunk
length and identity checks remain separate. Custody and final live-view
checks are unchanged. The Rocq model establishes the compact checksum
comparison equivalence for the same input; it does not prove the wire
verifier or the mounted carrier.

## Mounted correctness

A disposable mounted fixture injected, in separate runs, a corrupted
body, trailer or receipt frame, or an `EIO` at the worker's positioned
read. Each original FUSE `READ` returned `EIO` with no bytes. Linux could
retry a one-shot fault as 32 successful 4 KiB reads of the untouched file;
this is not success of the refused hosted request. Each Pool reopened
byte-exact. With a held read, the second same-mount read completed and a
truncate still made the original reply return `ESTALE`. Another held read
withheld export and denied takeover until worker death; the owner exited
in 0.419 s and the successor read exact bytes.

The raw faults test rejection at the original request boundary, not a
separately authenticated but inconsistent manifest checksum. The proof
covers the latter equality condition, not its real filesystem injection.

## Performance

Twelve traced runs compared the original and in-place variants of the
same binary at one and two clients. This diagnostic omitted scheduled
reclaim in both arms to isolate verification. All 16 reads per run
reached the host worker and reopened exactly. The median chunk and
binding stage fell from 138 to 63 µs at one client and from 133 to 53 µs
at two. The preceding frame and receipt stage did not improve reliably:
416 to 691 µs at one client and 429 to 425 µs at two. The one-client
end-to-end trace regressed. The diagnostic kept the reclaim-join
candidate separate.

Forty untraced runs compared the two variants, native TideFS, and
OpenZFS 2.2.2 using the same sixteen 128 KiB files, five repeats per arm
and client count. Scheduled reclaim remained enabled for TideFS. Every
run returned and reopened the same 2 MiB set byte-exact. Each cell below
is median throughput and median file p95.

| Clients | Mode | MiB/s | p95 |
| ---: | --- | ---: | ---: |
| 1 | Native TideFS | 113.91 | 2.76 ms |
| 1 | Original hosted | 54.06 | 11.57 ms |
| 1 | In-place hosted | 62.87 | 10.80 ms |
| 1 | OpenZFS | 288.50 | 0.72 ms |
| 2 | Native TideFS | 149.14 | 2.30 ms |
| 2 | Original hosted | 66.18 | 12.83 ms |
| 2 | In-place hosted | 88.55 | 10.67 ms |
| 2 | OpenZFS | 448.39 | 0.84 ms |

**Keep the runtime private.** This removes duplicate work without
closing the performance gap. The next verification trial should run the
whole raw-frame and receipt verifier on a bounded host read worker, keep
final file-view authority in the owner, and repeat the corruption and
custody tests. Treat the production trailer's distinct digest domains as
required; changing them would be an on-media redesign rather than a
redundant-pass elimination.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `0e0f75e8f6bea224ffaa1418cf8d20be45bb8e5e` |
| Matched fixtures | `904019bec9b4aa92d3f6e79cc1226e8583c1afed` |
| Causal fixture | `6647caba26836ca70b51a24770f63401e2ef1dec` |
| Linux `tidefsctl` | `20c7a3eb1ed2cc788aa6716931d105ff0d34fb1584cd185df9e8d87bc29eb5bf` |
| Linux `tidefs-host-io` | `8a89ade6f2be5ec33e12b7d691b458f0f6a129c7140f23278c8aa603479f1fbb` |
| Causal manifest | `180655b257099c5bbef8df8bea8d0ba2b39f994dd9b01f08c354021f8d38eaed` |
| Phase manifest | `ec35c5f3f586236cbca6c5079ea9965e71a6a7c491f712c1087b88d9cd835c64` |
| Timing manifest | `455704193196c71c8e34de36ee3468aa9be74f971fd54b6ef1fa9d23508c7145` |
