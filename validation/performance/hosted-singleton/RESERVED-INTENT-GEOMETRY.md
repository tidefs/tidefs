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
v3 in the unbound Store opener and the legacy bootstrap path. No operator
command creates or upgrades a member to v3.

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

### Pool CLI and checkpoint relocation

On a disposable 128 MiB member, the fixture created and synced a file
through the older CLI, exported the pool, and reserved a blank 2 MiB tail.
It changed the Store header and filled the reservation with a sentinel.
Both discovery labels retained the old format. The older CLI refused both
read-only and writable imports at the Store version check, without
changing the member's SHA-256. The experimental CLI read the exact
predecessor, synced a replacement, and reopened the replacement
byte-exact. Read-only import and export left the full image unchanged.
The writable run left the entire reserved region intact.

A separate Store test retired records around a live record and ran
raw checkpoint relocation with staging near the ordinary-data limit. The new
checkpoint selected the relocated record and let an append reuse its old
range. In the fault arm, corruption of the staged copy prevented
selection and read-only reopen recovered the predecessor. Both arms
left a 12 MiB reserved tail byte-identical. All 43 related checkpoint
regression tests passed.

Before enabling the format, qualify label activation and partial label
updates, plus other import and recovery carriers. Bind bounded extents
to dataset incarnations and verify replay, retirement, and full-log
behavior. The file-backed tests do not qualify power-loss recovery.

| Item | Revision or SHA-256 |
| --- | --- |
| Base revision | `0321be620371e7d402d06aaa4be95b918ff1908e` |
| Tested source | `e033c914ad444e0e87c05643a3d559152b418b69` |
| Private branch with Rocq model | `85f2a6f5db643ac5a6ba6ce1f6538b884d285c8e` |
| Linux Store test log | `0ccaa483b51bbe557f3e4e4f417edc51285c960c2246082d5297ba3eab7cbe2f` |
| Rocq log | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |
| Mounted import fixture | `9ecc788b4fa4132c16cf68527de60bf0bfc802a9` |
| Older Linux CLI | `943a97ebec423e592c42a63d2d3185422dd7a5ee2596e2565b04924273f9e7b1` |
| Experimental Linux CLI | `02a72650ffab15c9e31eec479a629ea109c18eac5e13b5a1d85539471fc6af1d` |
| Mounted import log | `7d302ff1bee32254732cca369448840b7eb377f32efde1508bbcce47598ce01f` |
| Reserved checkpoint fixture | `2489a040a142c832a56327f03249817b74f28c2a` |
| Checkpoint and regression log | `dab659c96c8e2cbf2b4fdbc576941fc52aeb0fda180a3d40df88f53bf8abe329` |
