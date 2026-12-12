# Reserve a raw member tail for dataset intent logs

The Store prototype excludes a fixed tail interval from ordinary append
and replay. The full member capacity still locates the backup Pool label.
The prototype does not format Pools, allocate dataset logs, or change
`fsync`. It stays off `master`.

## Boundary and compatibility

The experimental v3 raw Store header binds the Pool and member IDs, the
start of the reservation, and the end immediately before the backup label.
It checksums those fields together. The Store rejects unaligned bounds,
a reservation too small for two sectors, a reservation that leaves too
little ordinary data space, and an image whose size no longer matches
its header. A bound Store takes its ordinary-data limit from this header.
It passes the same limit to raw span recovery, record reads, and append
admission. Merely labelling a range as reserved would not do this: those
paths used the member size independently of the discovery label.

The existing v2 decoder rejects this header version. Kernel-native
ordinary admission still uses that decoder. The prototype also refuses
v3 in the unbound Store opener and the legacy bootstrap path. This tests
the old wire check, not an earlier CLI binary or a kernel mount. No
operator command creates or upgrades a member to v3.

## Linux evidence

A disposable file-backed member accepted an ordinary record ending one
record header before the reservation. The terminating header fit exactly.
Increasing the payload by one byte returned `NoSpace`. A read-only reopen
read the exact ordinary record and left the full reserved interval
byte-identical. Additional tests refused damaged header fields, invalid
geometry, and an image resized after the reservation was written. All
79 tests in the raw block-device Store group passed, including existing
v2 replay and checkpoint tests. A small Rocq model checks interval
separation, dependence on fixed capacity, and refusal by the old version
predicate. It does not prove that every consumer uses the boundary.

Before enabling the format, test both a current and older import binary
on the same labelled media, including a failed or incomplete label
update. Test raw checkpoint and relocation on reserved media rather than
inferring their behavior from v2 controls. Then bind a bounded log extent
to a dataset incarnation and verify replay, retirement, and full-log
behavior. The file-backed Store tests do not qualify power-loss recovery.

| Item | Revision or SHA-256 |
| --- | --- |
| Base revision | `0321be620371e7d402d06aaa4be95b918ff1908e` |
| Tested source | `e033c914ad444e0e87c05643a3d559152b418b69` |
| Private branch with Rocq model | `85f2a6f5db643ac5a6ba6ce1f6538b884d285c8e` |
| Linux Store test log | `0ccaa483b51bbe557f3e4e4f417edc51285c960c2246082d5297ba3eab7cbe2f` |
| Rocq log | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |
