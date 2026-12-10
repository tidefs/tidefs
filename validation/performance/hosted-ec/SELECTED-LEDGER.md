# Checked filesystem accounting at root selection

The private prototype places the checked dataset ledger in the authenticated
transaction superblock. It uses the same checked delta application as the
live owner, before publication. The selected ledger and Pool reservation
index must agree. Recovery no longer consults the separately flushed
filesystem counters or takes the maximum of those counters and `SpaceBook`.
The store's `SpaceBook` update remains a derivative for other consumers.
This removes the separate mutable filesystem counter write, not the root's
selection or final barrier. The [Rocq model](../../../proofs/local-root/CheckedLedgerPublication.v)
covers the selection rule, not arithmetic or storage authentication.

## Ordinary mounted commits

Four operations previously exercised in the [accounting cut](ACCOUNTING-CUT.md)
were repeated on fresh mounted 2+1 EC media: 128 KiB write, truncate to zero,
128 KiB reservation, and punch out that reservation without changing file
size. The fixture checks exact file bytes, `st_blocks`, and the CLI's logical,
accounted physical, reserved, orphan, and snapshot-pinned counters.

| Observation point | Result |
| --- | --- |
| Clean export and read-only reopen | All four successors matched |
| Owner exit before staging filesystem metadata | All four predecessors matched |
| Owner exit after durable metadata staging and readback, before root selection | All four predecessors matched |
| Owner exit after selected-root verification, before later filesystem metadata work | All four successors matched |

After the selected growth cut, logical and accounted physical usage were
both 128 KiB. After the selected shrink cut, both were zero. Reservation
grants and releases agreed with the root on both sides of selection. The
superblock unit test also rejected truncated and surplus ledger bytes.
These are owner-process exits, not power cuts or degraded-media tests.

Early and selected cuts used `f5af8b63c7b5c1ebbe66e12256e5c61a8055881f`;
staged cuts and the decoder check used `3f6325c07a7e566488ac602c8f7dc7d389750540`.

## Replay disproved readiness in the first prototype

See the [follow-up replay evidence](INTENT-REPLAY-LEDGER.md) for the private
range-accounting change and its remaining gates.

An existing Linux subprocess fixture commits an 18-byte file, persists an
intent that grows it to 22 bytes, and exits before publishing that intent in
a root. In `15dc02421210d1567591a61760fd7665cd98b4a3`, writable recovery
replayed all 22 bytes and selected a new root, but reading that root's
authenticated ledger returned 18 for both logical and accounted physical
usage. The test reads the selected ledger directly, not the live projection
that can raise logical usage during mount. Root binding prevents a race
between publication and counter persistence, but cannot make stale inputs
correct. Replay must account for the exact content transition, including
sparse overlap and unwritten conversion, once in the same transaction. The
live fold must not count changes a second time. Receive, named attachment,
capacity enforcement and the operator-data format boundary also remain
unqualified. Do not ship this prototype or import operator media with it.

## Four-client comparison

The [same workload and media configuration](RESULT.md) alternated the
previous candidate `b13b38866`, the uninstrumented ledger candidate
`3706fbc66e36bad95ee1dd74e0bdcf4681f18418`, and OpenZFS RAIDZ1
`2.2.2-0ubuntu9.5`, three runs each. All nine ordinary workload runs
verified both 2 MiB passes after read-only reopen. No replay was exercised
in the benchmark. Write-phase CPU steal was 29.6–44.4%.

| Role | Durable write MiB/s (three runs) | Median MiB/s | Median write p95 ms |
| --- | ---: | ---: | ---: |
| Previous hosted | 0.240 / 0.256 / 0.228 | 0.240 | 2,790 |
| Selected ledger | 0.268 / 0.383 / 0.346 | 0.346 | 2,081 |
| OpenZFS | 7.508 / 2.615 / 9.831 | 7.508 | 98 |

Run variation exceeded 5%. The higher write median is diagnostic, not
performance qualification. Close replay correctness before repeating
this bracket or proposing a cutover under the
[unreleased authority rules](../../../docs/UNRELEASED_AUTHORITY_POLICY.md).

| Raw record | SHA-256 |
| --- | --- |
| Clean, early, and selected cuts | `a0b8f052818b6876f24d3e1fd673dbb556ca02a064d7fb9c0439932f3465fb98` |
| Four staged preselection cuts | `5e74d3c7fb73cec874d6d9f00bd6036ae79bed05c69a5a85890794380dcc6022` |
| Replay negative | `e3ec70f941e5a24f5cea3436d103cc97cf792cf7c014004eca72633efdc92206` |
| Alternating diagnostic | `c4b13c0818c01e6a0a0cce6da8594de4a578a407709ddd9264abb5112533dfcb` |
