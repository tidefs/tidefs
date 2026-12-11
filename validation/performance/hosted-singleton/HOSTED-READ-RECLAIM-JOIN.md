# Hosted reads across a protected reclaim turn

A private trial separated the open handle's logical view from the raw
source used to admit another read. During the singleton's scheduled
protected file reclaim, the owner closed admission from that source.
A pending read waited for the turn to settle without freeing its raw
pin. Success still required the worker's terminal descriptor, unchanged
handle and view identities, and all existing byte checks. A failed turn
withdraws the view. Other mutation and checkpoint paths still revoke the
view as before. No on-media change or mount-local worker was added.

## Mounted correctness and limits

The fixture gated the real scheduled reclaim service until the host read
worker was held inside the exact member operation. The trace matched the
pending post, a populated view withdrawal, and the end of the protected
turn, in that order. Only then did the fixture release the worker. The
original FUSE request returned all 128 KiB exactly, with no small-read
retry. The Pool reopened byte-exact. The turn retired no entries. A
second fixture that unlinked eight files saw 19 protected turns while
the worker was held but did not observe a nonzero retirement count. This
is not proof of positive retirement or independent checkpoint progress
under a pin. The raw checkpoint install still requires zero pins.

On the same binary, a truncate still caused the original FUSE `READ` to
return `ESTALE`; a second hosted read on the mount completed under the
hold. Separately, aborting the mount while the worker was held caused
owner exit in 0.469 s. The owner withheld label export, and takeover was
refused until the worker died. The read-only reopen verified the exact
file and guard. The Rocq model checks separate admission, reply and reuse
conditions; it does not prove that the real reclaim turn preserves
logical contents, or prove the Linux wakeup and I/O protocol.

## Measured result

In 12 separate traced runs, the original hosted arm produced six stale
replies and 192 small reads. The candidate produced none. The trace
observed three pending posts through a protected turn without a stale
reply. This removes one source of tail amplification, not the remaining
verification work or delays caused by maintenance holding the owner.

Two rounds of untraced tests then interleaved five repeats per arm and
client count. Each run read the same 16 committed 128 KiB files and
reopened them byte-exact. The TideFS arms shared one binary; all kept
scheduled reclaim enabled. OpenZFS 2.2.2 used the same file workload and
record size. Each cell reports median MiB/s and median run file p95.

| Clients | Mode | Round 1 MiB/s / p95 | Round 2 MiB/s / p95 |
| ---: | --- | ---: | ---: |
| 1 | Native TideFS | 124.54 / 1.64 ms | 77.11 / 10.69 ms |
| 1 | Original hosted | 61.36 / 10.52 ms | 59.64 / 10.90 ms |
| 1 | Reclaim-aware hosted | 58.88 / 10.69 ms | 62.43 / 10.35 ms |
| 1 | OpenZFS | 265.25 / 0.78 ms | 277.21 / 0.71 ms |
| 2 | Native TideFS | 101.98 / 8.14 ms | 145.17 / 2.27 ms |
| 2 | Original hosted | 115.25 / 2.94 ms | 43.23 / 24.52 ms |
| 2 | Reclaim-aware hosted | 69.50 / 11.84 ms | 80.61 / 11.20 ms |
| 2 | OpenZFS | 435.45 / 0.81 ms | 458.77 / 0.79 ms |

Across both rounds, no candidate run exceeded 13 ms p95. The original
hosted arm exceeded 35 ms at two clients in each round. The two-client
median moved in opposite directions between rounds, and in both rounds
the candidate remained slower than native. **Do not promote this
runtime.** Next, reduce or move the [measured frame and receipt
verification work](HOSTED-READ-ATTRIBUTION.md) off dispatch while keeping
identical checks and terminal custody. Revisit maintenance scheduling
with a fixture that proves actual work under concurrent reads rather than
inferring it from a completed turn.

| Item | Revision or SHA-256 |
| --- | --- |
| Private join runtime | `81354c1569b9141a61f793a2cc90b48a90eee5f4` |
| Traced fixture | `1c5202f1619ac46fcf31407c7eb26e642598656a` |
| Timing and causal fixture runtime | `8dd6c5d0821339946fd87d42598790017f0e7710` |
| Causal fixture | `082aa6fd06b4a9aab38c7e0adb69d8e4b8b77243` |
| Positive-work fixture that did not qualify | `a4198137deeda376097f8dd519331fed9b702f9a` |
| Timing and causal `tidefsctl` | `9389e329ab886c12234d5a60c61963a777569e1574944110a90dc9aa9427635f` |
| `tidefs-host-io` | `94e165aaebc72b00ddfa0b96c5dc867bbacfc922743356a278e4535a11f5c9af` |
| Causal artifact manifest | `cae80638875343237976d8413eaf6f41be9064821e78aa928b1a4ff3286ecd21` |
| Traced artifact manifest | `9331f999c75244954a04bf4a6637ed3a0bc6217f44a21bad17a2504b52a72fd5` |
| Round 1 timing artifact manifest | `45c210f63ec1802283cee45634f4072738843e490d94e01aa0f8f32d561a346e` |
| Round 2 timing artifact manifest | `e39ca9256f77f24ad6467a51fdbbf5cffab043d516526cb39cb2ab5597379aa5` |
