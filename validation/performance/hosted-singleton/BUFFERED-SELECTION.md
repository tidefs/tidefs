# Independent buffered selection on a singleton member

Two ordinary buffered writes to different files used one writable Linux
FUSE mount and one file-backed raw member. The private candidate routed
aligned 64 KiB writes into previously empty files through its existing
shared write provider. Neither writer used `O_DIRECT`. The fixture held
A at the provider's actual positioned body write. B reached a disjoint
range on that same member and returned from file `fsync` while A still
had not returned from `pwrite`. A normal read of A returned its previous
size; an unrelated direct read verified the existing guard. The fixture
also checked the physical offsets, finding B's marker and no A marker
while the gate was held.

| Cut or control | Exact outcome |
| --- | --- |
| Release A after B's `fsync` | Both writes and the guard recovered after clean export and reopen. |
| Kill the owner after B's `fsync`, before releasing A | Import refused while the provider still held custody. The fixture observed A's bytes reach the member after release. Cold read-only reopen recovered B and the guard byte for byte; A was still empty. |
| Same binary, one write worker | B had neither written the member nor replied during the 1.5 s hold. After release both writes and serial syncs completed and reopened exactly. |
| Kill at A's separately held receipt/manifest append | B reached the member but neither file was selected. Both predecessors recovered. |

The first one-worker fixture issued both syncs immediately after release;
(a) neither writer reached an early reply, but (b) a later `fsync` returned
`EIO` with the experimental busy-barrier handoff disabled. The passing
capacity control drains both writes before those syncs. Do not treat it
as a pass for overlapping syncs on that configuration. These were owner
process cuts on Linux `6.8.0-147-generic`, not power cuts.

## Matched OpenZFS bracket

One preallocated 512 MiB member per filesystem, 16 files of 64 KiB, four
application clients, one `fsync` per file plus final directory `fsync`.
Every run verified the same 1 MiB twice after read-only reopen. Three
rotating runs per role held the acknowledgment boundary constant: the
same TideFS binary with detached admission and its existing busy-barrier
handoff on, the same binary with both off, and OpenZFS on a single vdev.
No syscall was held during these runs.

| Role | Durable MiB/s (three timed runs) | Median MiB/s | Median file p95 ms |
| --- | --- | ---: | ---: |
| Buffered TideFS | 0.151 / 0.109 / 0.216 | 0.151 | 2,473 |
| Detached TideFS | 0.157 / 0.182 / 0.225 | 0.182 | 2,600 |
| OpenZFS | 9.204 / 14.477 / 2.515 | 9.204 | 66 |

Write CPU steal was 35.1–40.1%. The throughput spread and the worse
candidate p95 do not qualify a performance gain. Writable reopen with
experimental arena admission enabled also refused at startup; only the
read-only reopen is qualified here. Keep this runtime private. Separate
next gates: re-admit exact allocator state after writable reopen, and
hold a real root selector while checking that another file can place a
body without acknowledging a second root early.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source | `19b44ef46a347f7211b86fac3808e23a5b1ceceb` |
| Mounted fixture | `55d7ce8ddb67dc0f88960cf2c8a6682a219031f0` |
| Comparison runner | `2c045157304fd168ec7d465773e06d1a29c91e8f` |
| CLI | `9a3b286f9db1d75c92f8e0bb85be1b2e0e7a60c9d7406d959e4f5a23b4ef2c3c` |
| Provider | `07c01e50c9ab41281b2609f21c9ba2dedd647a912085545b049bfc860f0777a0` |
| Normal release | `bb406c7ac3bcc91353b921a9c562d173a48f2758523b7d3e1dab6157bfdd868e` |
| Owner cut | `37d1fe97eec436f16fdcec7ea63d610ae8e1e2ff27ab6000561be792b1e9c0a4` |
| One worker | `091cf433a5b7517f0194440ca28030e6199029aeb4513a8e399434472e1e4024` |
| Receipt cut | `a9028827a730a44062710034158acebf4601e5bd9765b0ae598f571408961fb6` |
| Matched comparison | `8f80ac83ef07f88e060c81e3c8474fb38e4f36afd9ad6763375036fcec4fff1d` |
