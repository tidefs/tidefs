# Hosted EC dependency flushes

This private candidate posts the first required `fdatasync` on each member
through the existing host write provider after all hosted EC append writes
finish. The three-member fast path requires a healthy direct 2+1 roster and
no outstanding raw span seal or selector repair. A member requiring that
work makes the entire barrier use the existing owner path. The provider
holds the import description for each posted flush. It does not choose
placement, install member frontiers, or select a root.

The owner keeps the append reservation while the barrier is outstanding.
It checks the owner identity and placement epoch, waits for all required
member completions, and then installs the append and starts the ordinary
strict payload and receipt readback. A failed posted flush is not retried
locally. The owner fences mutations until reopen instead. This does not
move root publication, auxiliary metadata work, or the final full barrier
to the provider, and it does not admit multiple same-Pool appends.
The [Rocq model](../../../proofs/local-root/HostedDependencyBarrier.v)
covers the all-member success predicate and rejection of a stale owner,
not the entire runtime.

## Mounted behavior and recovery

Release candidate and fixture: `a15b07d7fdd398a0fcf87261ac917178d7bfd24d`.
The fixture held a real provider `fdatasync` while writing to a disposable
2+1 Pool. With two host write workers, another member reached its own
`fdatasync`, another Pool completed `fsync` using the same provider, and
an ordinary buffered read on the held mount returned the exact committed
bytes from both data shards via the separate read pool. The caller whose
flush was held had not received success. The earlier `33521e4ea` binary
did not reach the provider barrier in this fixture.

| Fixture | Observable result |
| --- | --- |
| `data-sync` (twice) | Held `fsync` completed after release; both Pools reopened byte-exact |
| `data-sync-error` | Injected member `EIO` before `fdatasync`; neither the request nor its retry succeeded. The held Pool recovered its exact predecessor and the peer its successor |
| `data-sync-cut` | Owner killed while the provider still held the member; reimport refused until provider release. The held Pool recovered the exact predecessor and the peer its successor |
| `read-wait`, `write-queued-error` | Existing read admission and partial append failure checks passed |

This is Linux owner-process failure evidence, not a whole-guest power
cut, a degraded-member test, or a test of the selector-repair path.

## Alternating four-client diagnostic

[Workload and media settings](RESULT.md) were unchanged: sixteen 128 KiB
files with one `fsync` per file plus directory sync, followed by two exact
2 MiB read passes after read-only reopen. The earlier hosted candidate
`33521e4ea`, the hosted barrier candidate, and OpenZFS RAIDZ1
`2.2.2-0ubuntu9.5` alternated for three runs each. All nine completed and
verified every byte. Write-phase CPU steal was 34.4–45.4%.

| Role | Durable write MiB/s (three runs) | Write p95 ms (three runs) | Median MiB/s / p95 ms |
| --- | --- | --- | --- |
| Prior hosted | 0.223 / 0.151 / 0.153 | 3,035 / 4,640 / 5,611 | 0.153 / 4,640 |
| Hosted dependency flushes | 0.179 / 0.190 / 0.179 | 3,742 / 3,702 / 4,263 | 0.179 / 3,742 |
| OpenZFS | 2.963 / 3.682 / 4.396 | 418 / 261 / 194 | 3.682 / 261 |

Variation exceeded the 5% acceptance limit. The result verifies routing
and recovery, not a repeatable speedup or OpenZFS parity. In the same
series, first-read medians were 16.224 / 9.824 / 111.626 MiB/s for the
three roles, with p95 medians of 65.92 / 161.78 / 6.88 ms; that phase was
also too noisy to attribute a regression to the new write barrier.
Keep the runtime off `master`. Next, separate the ordered root and final
flush dependencies before moving or combining more barriers; test the
raw-span transition and failure fallback independently. For timing
qualification, repeat on a less contended guest.

Alternating log SHA-256:
`60ffa4894db4e64e7a8ed9a35aff373aa0affd9fb6adf71cfc37697c0a814a98`.

The [data-only follow-up](FDATASYNC.md) tests an application `fdatasync`,
not just the member `fdatasync` used underneath the full file sync here.
