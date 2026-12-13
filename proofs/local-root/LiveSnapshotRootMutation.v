(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Discovery supplies the distinct reachable UUIDs of the requested name.
   An ambiguous request must not execute either owner's mutation. *)
Definition live_snapshot_root_mutation {Owner State : Type}
    (owners : list Owner) (mutate : Owner -> State -> State) (state : State) : State :=
  match owners with
  | [owner] => mutate owner state
  | _ => state
  end.

Theorem ambiguous_snapshot_mutation_preserves_state {Owner State : Type}
    (first second : Owner) other mutate (state : State) :
  live_snapshot_root_mutation (first :: second :: other) mutate state = state.
Proof. reflexivity. Qed.

Theorem unique_snapshot_mutation_uses_exact_owner {Owner State : Type}
    (owner : Owner) mutate (state : State) :
  live_snapshot_root_mutation [owner] mutate state = mutate owner state.
Proof. reflexivity. Qed.
