# Raw `2+1` repair rewrites more than the missing shard

Repairing one absent 128 KiB body read each surviving shard twice,
wrote three shard bodies and three placement receipt copies, and issued
17 member sync calls. With two bodies absent, the same path refused
without writing. Both results were repeated on fresh Linux loop members.

## Method

Use the existing Pool test
`raw_erasure_read_repair_rewrites_the_stripe_only_with_enough_shards`.
It writes a deterministic 256 KiB object, deletes one or two of the
indexed shard bodies, syncs that state, and reopens writable before
calling `get_erasure_with_repair_receipt`. All three members and the
original receipt remain present. Before the repair, the strict read
must refuse. After the call, the fixture drops the owner without an
extra sync and reopens read-only to check the selected receipt and
strict payload result.

The private diagnostic adds only operation markers and exact receipt
and shard frame locations to the test. Its Linux block override,
`TIDEFS_TEST_EC_REPAIR_MEMBERS`, takes six distinct disposable block
devices, the first three for the one-body case and the last three
for the two-body case. **The test initializes these devices.** Run it
with the optimized `tidefs-local-object-store` test binary:

```sh
cargo test --release --offline --locked -p tidefs-local-object-store \
  --lib --no-run
# Run the resulting test binary under strace with the block override.
# Pass the exact test name, --nocapture, and --test-threads=1.
```

Trace `pread64,pwrite64,pwritev,fdatasync,fsync,write,writev,lseek` with
member fd annotations. Count only member calls between `REPAIR_BEGIN`
and `REPAIR_END`. Match body and receipt reads and writes to the
member-local frame offsets from the test. Setup, the prior strict read,
and read-only reopen are outside the measured windows. The regular-file
test and two fresh sets of six 64 MiB Linux loop members passed on
`7.0.0-44-generic`.

## Observed member submissions

| In the repairing call | One absent body | Two absent bodies |
| --- | ---: | ---: |
| Positioned reads | 45 | 5 |
| Bytes returned by those reads | 538,302 | 133,234 |
| Survivor body reads, excluding frame header calls | 4 | 1 |
| Shard payload bytes written | 393,216 | 0 |
| Total write bytes, including framing and tail writes | 398,600 | 0 |
| Sequential / positioned writes | 44 / 11 | 0 / 0 |
| `fdatasync` / `fsync` calls | 11 / 6 | 0 / 0 |

In the one-body case, the repairing reader read each surviving body
once. The immediate rewrite then reread those same births while
capturing the predecessor for rollback. The rewrite installed fresh
bodies on all three targets, not just on the missing target, and
published three copies of the new placement receipt. The observed
control work included three generation-marker appends, three receipt
appends, two writes attaching replacement evidence for obsolete
placements, and strict member syncs. The trace shows no canonical Pool
root selection for this object repair. Read-only reopen verified all
three target bodies against the new receipt and returned the exact
object.

In the two-body case, the call read the three existing receipt copies
and the one surviving body, returned no payload or replacement, and
left the append frontiers unchanged. Reopen confirmed the original
receipt and continued strict refusal.

## What the trace supports

Budget the actual full rewrite path, including repeat survivor reads,
generation authority, receipt publication and reclaim handoff. A
missing-shard byte count underprices the current path. A narrower path
must independently prove its rollback, publication and retirement rules;
these observations do not make those checks redundant.

The member calls are syscall counts, not physical operations or an upper
latency bound. The loop devices share a backing host. This is diagnostic
Pool evidence, not a mounted repair run, reclaim drain, rack-loss or
power-loss test, or a matched OpenZFS/Ceph comparison.

| Pinned artifact | Revision or SHA-256 |
| --- | --- |
| Private test source | `tidefs/tidefs@d22f4f8ee` |
| Test-only diff against `tidefs/tidefs@c562b64a4` | `8b99b3f359b893dc6b6798b9bb17909d37a609085c8cf2e7d3822186ab4b2d4e` |
| Release test binary | `f7f1ab6c0212720dfde4c6a1c89f0d0205da053c3758ede8b7a0dbce257a1fe0` |
| Two-trial trace summary | `ee8541cac60482bc24b4e1bf12cdea505ec336636d771349d56a4aeaf6d923d4` |

## Restore the previous slot, not the decoder's view

A decoder treats both absent and digest-mismatched shards as unavailable.
Rollback must distinguish them. The private
`raw_erasure_rollback_preserves_absence_or_digest_mismatch` test injected
the existing receipt-verification failure after rewriting the stripe.
It compared two cases on a complete raw `2+1` roster:

| State before repair | Result after the error and on read-only reopen |
| --- | --- |
| The parity slot is absent | The slot remains absent and the original receipt is current. |
| The parity slot has a valid Store frame with bytes that disagree with the receipt digest | The slot contains the exact divergent bytes and the original receipt is current. |

Both cases returned the exact logical object through ordinary reconstruction,
but strict protection still refused. The second case did not inject a bad
frame checksum or a read error. The fixture chose a placement in which the
writer targeted the same member and parity key. The regular-file run and
two fresh pairs of three 64 MiB Linux loop members per trial passed. Each
case reopened without an extra sync after the fault. The test did not
interrupt rollback, prove preservation of the old physical birth, or
exercise a new reuse path.

| Pinned artifact | Revision or SHA-256 |
| --- | --- |
| Private test source | `tidefs/tidefs@2299aa573` |
| Test-only diff against `tidefs/tidefs@8c328bf88` | `f800c20503b0616f8a753bd829ccc9bcba7286d1666c4a467009ddfa8786c2db` |
| Release test binary | `1d9afaf8922b5a108d168720606d088598e2075312c3ab14d74f220f82609e9f` |
| Two Linux loop trials | `fc00b7f6ce6911827192bc7677e6a895ca657ed1d6d3dfac90ab6a4592699104` |
