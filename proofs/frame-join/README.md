# Local frame join: specification and proof boundary

`FrameJoin.v` is the implementation-independent safety contract for the successful
`JoinPersist` observation in the [participant design](../../openspec/changes/design-verified-tidefs/fpga-participant.md).
It imports no Rust, Kôika, or test-vector definitions. Its `step` relation is the
specification; register updates and API returns are not definitions of correctness.

`stable_return_requires_both` proves, by induction over legal histories, that a
stable-local return has a valid check of the admitted frame and a receipt for
that command since its admission, with no reset between them and return. The
receipt requires a covering medium fence after the corresponding write request.
The command includes the full destination (pool, member, extent, placement and
allocation generations), independent reference, immutable bytes and operation
identity. Equal digests alone do not identify two operations. `both_orders` proves
that success is reachable with either check or receipt first; this is not a
liveness or fairness proof.

**Open refinement obligations.** Relate the actual slot registers, accepted beats,
command/binding map and outstanding storage effects to the abstract slot and
trace. For each admitted concrete execution, each tick or software step must
stutter or emit legal abstract events, including reset/abort and result transfer.
The bridge must establish register/tag freshness, exact receipt decoding and the
meaning of the checked frame; it may not assume the stable result it is meant
to prove. Justify the mapping of successful file/device fences separately for
each admitted backing profile. An unknown fence return need not mean the bytes
are absent. The present projection allows conservative rejection and does not
specify every error, the physical crash state of the disk, quorum publication
or `fsync`. It is one component of the portable semantics, not the whole system.

Recheck with Coq 8.20.1 (no Kôika installation needed):

```sh
set -eu
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cp proofs/frame-join/FrameJoin.v "$scratch/"
(cd "$scratch" && coqc -q FrameJoin.v && coqchk -silent FrameJoin)
```
