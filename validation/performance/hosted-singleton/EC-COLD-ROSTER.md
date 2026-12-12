# Cold `4+2` composition refuses missing receipt targets

The Pool could reconstruct the exact canonical root and the selected
volume root with four or five members present. The Runtime still refused
to open the selected composition: its strict canonical read could not
resolve every receipt target. With three members, the ordinary
receipt-backed reads returned no root bytes either. No import rule changed.

## Linux carrier

The fixture wrote and flushed a 4 KiB block in a named volume, created a
snapshot, and synced a six-member raw `4+2` Pool. It saved the exact
canonical and typed root bytes, their receipts, and the per-member append
frontiers. Each loss case built a new read-only Pool with the listed
members omitted from the configuration. The remaining labels and receipts
were not damaged. Then it called the existing `PoolRuntime::open` on that
read-only Pool. The full-roster control before and after the cases checked
the selected generation, typed reference, snapshot catalog, volume bytes,
and all raw frontiers.

| Omitted members | Survivors | Ordinary receipt-backed reads of both roots | Cold Runtime open |
| --- | ---: | --- | --- |
| Slot 2 | 5 | Exact | Refused |
| Slots 0 and 1 (declared rack) | 4 | Exact | Refused |
| Slots 1, 3 and 5 (declared feed) | 3 | No payload | Refused |

Both root receipts and the surviving frontiers matched in every case.
All omissions returned `strict read could not resolve every receipt target`
from Runtime open. In two Linux loop runs, the marked inspection interval
issued 879 block `pread64` calls per run and no observed block writes or
barriers in the traced syscall set. The regular-file arm passed the same
assertions. These are refusal and recovery controls, not timing results.

To reproduce, build the Runtime test with the Store erasure feature:

```sh
cargo test --release --offline --locked -p tidefs-pool-runtime \
  --features tidefs-local-object-store/distributed-repair --lib \
  cold_erasure_composition_refuses_absent_targets_despite_readable_roots \
  -- --ignored --nocapture --test-threads=1
```

Without an override, the fixture uses regular raw files. For block
coverage, pass six distinct disposable paths as the colon-separated
`TIDEFS_TEST_COLD_EC_MEMBERS`. The fixture **initializes and writes those
devices**. The block runs used fresh 64 MiB Linux loop devices on
`7.0.0-44-generic`. Omitted members remained attached to the guest but
were not supplied to the Pool open; the fixture did not simulate an
unplug, loss of a controller, or a power cut.

## Authority boundary

The current missing-target allowance for strict observation is limited to
replication. The incomplete canonical-prepare recovery path also requires
the full raw roster. Neither ordinary reconstruction nor a checked volume
root permits a cold open to bypass those rules. The
[failure-envelope model](../../../proofs/local-root/EcFailureEnvelope.v)
separates shard reconstruction from serving authority; the fixture checks
that separation at the Runtime boundary.

Do not turn this refusal into a fallback to ordinary reads. A degraded
read-only path would first need an exact, durable selection decision
provable from the survivors even across an interrupted publication. Then
it could check the surviving payloads and references. No degraded write,
restoration capacity, or topology guarantee follows from this result.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Tested source | `tidefs/tidefs@1cd7a2faa0f6c350b66a321d97a0256553bc2a8f` |
| Test binary | `b22bbc8cef0755a9f6be4af39d075c0d22297e97d7580916ba51e385f3ac81cf` |
| Test log | `6462fe09f5f8edefd21375cec0475e16961713be145c21cd8e445cecf52e0f7e` |
| Loop trace 1 | `2df40c68e87f13b1b1d34bc9cb0ca3c20aa4ba3684f5e7225945c089c62c0eaf` |
| Loop trace 2 | `75b3a8128f75aad92476d2064ffc3e59b25c0c455c8c9586851ce023077557c7` |
