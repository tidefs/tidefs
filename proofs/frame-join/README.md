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

## Receipt delivery refinement

`ReceiptRefinement.v` checks the typed Kôika expression in
[`ReceiptMatch.v`](../../gateware/frame/ReceiptMatch.v), not a copy of the
comparator written in the model. `match_true_iff` covers every raw input word,
including the valid bit and manifest digest slice. Join mode must be set and
all 512 receipt bits must match. `latch_exact` covers clear, enable, duplicate
and hold. `receipt_tick_refines` relates an ordinary receipt substep to
`FrameJoin`: it either preserves the receipt bit or emits a legal `Receipt`
for the current command. No collision-resistance hypothesis is used.

The theorem assumes the current pins represent an admitted command and a
valid incoming record was published for *some* admitted, fenced write. It
**derives** that a matching record belongs to this command (including its
extent and generations) from wire equality and admission freshness. It does
not derive a physical fence from wire equality. The environment must justify
publication of the raw bytes, and the caller must establish the pin relation.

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

To check the implementation substep as well, use the compiled Kôika modules
and revision named in `gateware/frame/README.md`:

```sh
proofs/frame-join/check.sh "$KOIKA_COQ_DIR"
```
