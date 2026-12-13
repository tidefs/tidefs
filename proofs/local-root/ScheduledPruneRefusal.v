(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Reachable UUIDs at discovery; the endpoint checks the bound UUID again.
   This carrier cannot admit a job, even when the owner is known. *)
Inductive Reply (Owner : Type) := NoOwner | Ambiguous | Unsupported (owner : Owner).
Arguments NoOwner {Owner}.
Arguments Ambiguous {Owner}.
Arguments Unsupported {Owner} _.

Definition scheduled_prune {Owner State : Type} (owners : list Owner) (state : State)
    : Reply Owner * State :=
  (match owners with
   | [] => NoOwner
   | [owner] => Unsupported owner
   | _ => Ambiguous
   end, state).

Theorem unsupported_requires_one_owner {Owner State : Type}
    (owners : list Owner) (state : State) owner :
  fst (scheduled_prune owners state) = Unsupported owner -> owners = [owner].
Proof. destruct owners as [|first [|second rest]]; cbn; congruence. Qed.

Theorem scheduled_refusal_preserves_state {Owner State : Type}
    (owners : list Owner) (state : State) : snd (scheduled_prune owners state) = state.
Proof. reflexivity. Qed.
