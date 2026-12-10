# Write-intent payload admission

The intent log's byte-pressure counter tracked encoded entry records, not
the separate data objects. The synchronous-intent producer also wrote the
payload before checking entry pressure. A refusal could therefore leave an
unreferenced data object at the next intent ID.

The private candidate limits newly admitted data payloads to 4 MiB per
filesystem intent log. It checks budget and log pressure before charging the
commit group or writing a payload. It reconstructs the charge from entry
lengths on reopen and releases it only after durable retirement. This does
not change the media encoding or impose a new cutoff on earlier durable
prefixes. The [Rocq model](../../../proofs/local-root/IntentPayloadAdmission.v)
checks the admission arithmetic.

## Linux evidence

A subprocess used `sync_write_intent` to append four durable 1 MiB ranges.
It tried the next byte twice: both requests returned `Refused`. The raw
head and selected root were unchanged, and neither the payload key nor
entry key for that byte existed. A freshly loaded log still refused a
one-byte admission. After recovery and retirement, a new one-byte write
was accepted. The initial test found that a live reader could see stale
EOF after a successful intent fold; invalidating the affected inode cache
made the selected root size and the live read agree.

The same seed ran on fresh 2+1 file devices under the real Linux FUSE
import. Read-only import observed transaction 2, four pending intents,
and an empty file. Writable import selected transaction 3, retired all
four intents, and returned exactly 4,194,304 bytes. Logical and accounted
physical usage matched that size, with zero reservations. A separate
read-only reopen preserved the data, ledger, and transaction.

The focused library check passed. The wider replay filter passed 52 and
failed only the [known same-mount retry expectation](INTENT-REPLAY-LEDGER.md).
The FUSE mount exercised recovery, not intent production: normal FUSE
writes do not call this producer. The 4 MiB ceiling is not a bound on total
replay memory, which also includes decoded chunks, metadata, temporary
copies, and data from earlier prefixes. No ordinary foreground performance
improvement is claimed. The runtime remains private.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Admission runtime | `aeb95f26a71f74870d5e1df76c533264c4e9aaed` |
| Live visibility fix and focused tests | `6cfcd37bd61f5a906e8d1a6e749e317ef34c6604` |
| Mounted fixture and runner | `9666d8fc9f87eac8c012600f6a38f92faf43ce01` |
| Mounted CLI | `d0f4a37893af9b785e144260735afa348c3a7dd5301b6db00f2f3752adcead76` |
| Mounted record | `296922e8e2624c3b5f467ce396e48132646d417fa9e5da9f7e37f78e0bcd6a3a` |
| Replay sweep | `73780e36038672a9518042510834ac1eb94a40d00d715e2af2725f009d49b5c5` |
