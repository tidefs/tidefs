# One seal for a fresh signed rebake

**Keep the candidate off `master`.** On the Linux loop fixture, one
staging seal saved a barrier and shortened total time spent in the seal
calls. Its longest individual seal was slower in every pair. That could
lengthen an individual foreground stall on the shared append cursor;
these tests did not measure mounted request latency.

## Comparison

The private candidate, `tidefs/tidefs@d218868c0d404eceb23adc868956a76b829836ce`,
exercised the [single-seal design](../../../docs/design/rebake-combined-staging.md)
and the existing two-seal path in the same release test binary. The
worker in the fresh arm signed the successor in the source-copy job.
The original owner checked the non-owning receipt quote, then used the
same funded Store issuer and publisher. The serial arm used the existing
fixture and transaction-slot and signer controls. In both arms the
measurement surrounds only staging calls, not the controls, acquisition,
worker scheduling, graph validation, or publication.

Run `signed_serial_rebake_reopens_only_the_selected_filesystem_root`
and `signed_serial_rebake_fresh_batch_selects_and_reopens` with
`--nocapture --test-threads=1` and the private two-slot host roster.
Alternate the order across seven untraced pairs, using a fresh
preallocated 64 MiB ext4-backed Linux loop member for each run. The guest
ran Linux `7.0.0-44-generic`. No fault preload or `strace` was attached
for timing. All 14 runs passed exact reopen checks for the selected file,
snapshot, retained receipt and applicable foreground guard data.

| Pair | Two seals, longest (ms) | Two seals, total (ms) | One seal (ms) |
| --- | ---: | ---: | ---: |
| 1 | 2.997 | 5.111 | 3.228 |
| 2 | 3.183 | 5.063 | 3.212 |
| 3 | 2.737 | 4.859 | 3.041 |
| 4 | 3.079 | 5.172 | 3.104 |
| 5 | 2.957 | 4.879 | 3.433 |
| 6 | 3.247 | 5.420 | 3.283 |
| 7 | 2.929 | 4.754 | 3.131 |
| Median | 2.997 | 5.063 | 3.212 |

## Carrier checks

The focused suite passed 22 tests. Thirteen separate traced loop cases
passed, including the nine existing cases. On the fresh path the traces
showed:

| Case | Member activity during staging | Result |
| --- | --- | --- |
| Successful seal | Six predecessor reads, one 137,469-byte append, tail read, `fdatasync`, full prefix readback | Exact new receipt and selected file on reopen |
| Foreground append spends the quote while the worker is paused | No member I/O during refusal | Foreground receipt used the quoted generation without selecting a new root; old file, snapshot and foreground guard reopened exactly |
| Owner dropped after seal, before root selection | One complete seal, no selection | Old root, file and snapshot reopened exactly |
| No staging barrier credit | Six charged predecessor reads; no append or barrier | Old root and file unchanged |
| Append shortened to 64 bytes | One short append, no later staging I/O | Owner fenced; old file and snapshot reopened exactly |
| `fdatasync` returns `EIO` | One append and one failed barrier; no prefix readback | Owner fenced; old file and snapshot reopened exactly |

The short write and failed barrier used two separate fault runs on real
loop members. They were not power cuts. The candidate did not separately
exercise occupied new keys or a damaged canonical predecessor; the
existing two-seal controls for collision and canonical damage ran.
The [checked Rocq model](../../../proofs/local-root/RebakeCombinedStage.v)
checks the quoted-generation and seal-order rules, not the Rust or Linux
replay implementation.

The benchmark does not qualify mounted throughput, application tail
latency, progress under sustained foreground allocations, cheap hardware,
HPC workloads, or parity with OpenZFS or Ceph. Keep the serial path and
test genuinely disjoint, recoverable placement before moving an issued
barrier off-owner. A narrower admission window is only useful if it can
bound foreground stalls without starving rebake.

| Artifact | SHA-256 |
| --- | --- |
| Test binary | `44365b6452359dbfa19e9c07e32b8297d28088e1a61377b67ce5ef5f700b65a9` |
| Focused suite and loop cases | `6c7296541b870adb61ade90710fcaa2145ac70ff8c56d5177b649ceab7ff946d` |
| Untraced timing log | `81746895a9e611a6c90905c4a1462d850196e394c2f76580869e9e8f1bec8c67` |
| Successful fresh seal trace | `005da1a09cc502dd54b22ff98bd6fdd14ae610baf876eacd5ca1bb6b5d784698` |
| Spent quote trace | `53423ccd9739d53a837c4daa35560702b83f1a22b040d0b291ab57b23ddcc3ab` |
| Short append trace | `a9ad785d4acf5cdc41630c56b1a1855884007f2f15927bd5100572bb140472d8` |
| Failed barrier trace | `5e9ff529b876818382f30255c6422dd0e1df40444f84e24b90647e6ec1cec47e` |
