# Retaining unchanged filesystem tables on a raw 2+1 Pool

After selecting a filesystem root, the owner persists the quota table
and the feature-flag directory as independently decoded objects. On raw
EC the previous code replaced these objects even when their bytes had
not changed. The private candidate `b13b38866bdde4137d01a5d99ec285afb037c2e9`
keeps an unchanged receipt only on a complete, writable, healthy raw
2+1 roster with unchanged topology and no pending deletion for that
key. The strict reader verifies the current receipt and every recorded
shard, including parity, and re-observes the receipt. The write omission
requires the same bytes, epoch and three distinct current members, plus
the existing receipt-generation authority check. Readable reconstructed
bytes alone are not sufficient. A miss takes the ordinary write path;
it does not certify durability or bypass that path's authority checks.

This applies only to the quota object and the feature-flag directory,
not the feature trees themselves, accounting, or orphan cleanup. Root
selection and the final full barrier are unchanged. The
[Rocq model](../../../proofs/local-root/UnchangedEcFilesystemTable.v)
covers the all-member, same-byte and current-epoch reuse predicate.

## Exactness checks

- On fresh three-member file media, the scoped Pool test refused a
  missing table, a changed table, a stale epoch and a parity shard
  deliberately replaced with other bytes. Ordinary EC reads still
  reconstructed the exact payload in the last case, but reuse refused.
- The Linux filesystem tests (`b303065aa37716c311ccbf5e1d1d44a02d032795`)
  exercised both raw 2+1 and the existing raw mirror path. After a
  namespace commit with no table changes, both tables retained their
  exact receipts. A real quota change created a newer receipt, and a
  read-only reopen loaded the new limit, the unchanged feature directory,
  and the exact renamed namespace. These are filesystem-library tests,
  not mounted fault injection.
- All nine mounted CLI comparison runs verified both read passes after
  read-only reopen. No member faults were injected in the CLI series.

## Four-client comparison

The [same workload and media configuration](RESULT.md) alternated the
previous hosted dependency-barrier candidate (`a15b07d7`), the unchanged
EC table candidate, and OpenZFS RAIDZ1 `2.2.2-0ubuntu9.5`, three runs each.
Write-phase CPU steal was 32.9–41.1% and variation exceeded 5%.

| Role | Durable write MiB/s (three runs) | Median MiB/s | Median write p95 ms |
| --- | --- | ---: | ---: |
| Prior hosted | 0.286 / 0.179 / 0.207 | 0.207 | 2,757 |
| Unchanged EC tables | 0.238 / 0.276 / 0.246 | 0.246 | 2,438 |
| OpenZFS | 2.796 / 2.091 / 5.979 | 2.796 | 301 |

First-read medians were 23.548 / 11.535 / 191.620 MiB/s. With this
variation, neither the higher write median nor the lower first-read
median establishes a repeatable change. Keep the candidate private.
Next, trace which changed accounting objects recovery actually needs
before deciding whether to carry them in the root transaction. A stable
comparison and mounted failure evidence for the affected metadata
remain required before runtime integration.

Alternating log SHA-256:
`5b602c9f16cbb1bf658899bf79381afa2f53e0e4a745d5e65bf713bea8bff09a`.
