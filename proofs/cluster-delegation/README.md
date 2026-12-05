# Delegation safety model

Run `proofs/cluster-delegation/check.sh` with Rocq (checked with 9.3) and
`ocamlc`. No board or cluster is needed. The script rechecks the `.vo` files,
audits the listed theorems for assumptions and runs an OCaml handoff using the
extracted transition functions. It builds outside the checkout.

`Holder.v` models one originating cache domain, incarnation and dataset. A
monotonic floor closes older grants even when recall beats offer. Each admitted
operation pins a `(grant, use)` until its last side effect. `no_resurrection`
covers unbounded subsequent event lists, not just the two deliveries in the
example. `cannot_return_undrained` covers arbitrary interleavings lacking the
matching completion, including duplicates of other completions. A write needs
a write grant. Delayed or missing completions can prevent progress indefinitely.

`Reservations.v` models a single dataset's committed reservation table. The
issue sequence is dataset-wide (stronger than per-holder freshness). Acquire
refuses incompatible holders. A recalling row remains incompatible until
removed; removal requires the exact holder and serial and a recalling row.
`no_competing_writer` says a writer is the sole row after any command history.
`returned` takes an **already authenticated and qualified** return; the proof
does not show that a peer produced it from the holder gate. There is no timeout
release, recovery shortcut or external fence oracle in this implementation.

The executable history admits two readers, reorders recall before offer,
leaves two operations outstanding across recall, replays a completion,
hands off to a writer, and returns to a new read grant on the original holder.
The extracted program uses small nonnegative integers for this witness. The
Rocq proofs use naturals, not wrapping machine words. Neither one proves a
production codec, persistent restart, root-pin lifetime, quorum, a fair waiting
queue, RDMA quiescence, or that a stock kernel mediates every cache hit. See
the [protocol and carrier boundaries](../../openspec/changes/design-verified-tidefs/delegation.md).
