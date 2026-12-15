(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* One serial worker. Fresh allocates an empty scratch pipe. A successful
   copy can report success only after draining it. Release of a request's
   separate custody writer is outside this model. *)
Section Scratch.
Context {Byte : Type}.
Inductive Scratch := Fresh | Idle (contents : list Byte).
Inductive Outcome := Drained | Failed (remaining : list Byte).

Definition claim scratch :=
  match scratch with Fresh => [] | Idle bytes => bytes end.

Definition finish outcome :=
  match outcome with Drained => Idle [] | Failed _ => Fresh end.

Lemma next_offer_starts_empty outcome : claim (finish outcome) = [].
Proof. now destruct outcome. Qed.

Theorem completed_copies_cannot_cross_offers outcomes :
  Forall (fun outcome => claim (finish outcome) = []) outcomes.
Proof. apply Forall_forall. intros outcome _. apply next_offer_starts_empty. Qed.

Theorem partial_copy_discards_even_nonempty_scratch bytes :
  finish (Failed bytes) = Fresh.
Proof. reflexivity. Qed.
End Scratch.
Print Assumptions next_offer_starts_empty.
Print Assumptions completed_copies_cannot_cross_offers.
Print Assumptions partial_copy_discards_even_nonempty_scratch.
