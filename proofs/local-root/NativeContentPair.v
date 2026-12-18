(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith List.
Import ListNotations.

(* The owner already has accepted buffers. This is not a request queue:
   reading beyond two buffers, or waiting for another FSYNC, is unnecessary. *)
Definition capture (first : nat) (ready : list nat) : list nat :=
  match ready with
  | [lhs; rhs] =>
      if (first =? lhs) && negb (lhs =? rhs) then [first; rhs]
      else if (first =? rhs) && negb (lhs =? rhs) then [first; lhs]
      else [first]
  | _ => [first]
  end.

Theorem one_ready_proceeds_alone first : capture first [first] = [first].
Proof. reflexivity. Qed.

Theorem pair_preserves_initiator_and_exact_peer first ready a b :
  capture first ready = [a; b] ->
  a = first /\ a <> b /\ (ready = [a; b] \/ ready = [b; a]).
Proof.
  destruct ready as [|x [|y [|z xs]]]; cbn; try discriminate.
  destruct ((first =? x) && negb (x =? y)) eqn:L.
  - apply andb_true_iff in L as [L N]. apply Nat.eqb_eq in L.
    apply negb_true_iff, Nat.eqb_neq in N. inversion 1; subst. auto.
  - destruct ((first =? y) && negb (x =? y)) eqn:R; try discriminate.
    apply andb_true_iff in R as [R N]. apply Nat.eqb_eq in R.
    apply negb_true_iff, Nat.eqb_neq in N. inversion 1; subst. auto.
Qed.

(* These booleans stand for joins performed by the owner at the existing
   Store boundaries. The model does not model write ordering on media. *)
Inductive Stage := BeforeTransfer | InFlight | Verified | Prepared | Selected.
Definition may_install (stage : Stage) (exact : bool) : bool :=
  match stage with Verified => exact | _ => false end.
Definition may_ack (stage : Stage) (final_exact : bool) : bool :=
  match stage with Selected => final_exact | _ => false end.
Definition may_fallback (stage : Stage) (no_effect : bool) : bool :=
  match stage with BeforeTransfer => no_effect | _ => false end.

Theorem dirty_pair_install_requires_checked_effect stage exact :
  may_install stage exact = true -> stage = Verified /\ exact = true.
Proof. destruct stage; cbn; try discriminate; auto. Qed.

Theorem no_ack_from_content_or_prepare stage exact :
  may_ack stage exact = true -> stage = Selected /\ exact = true.
Proof. destruct stage; cbn; try discriminate; auto. Qed.

Theorem no_fallback_after_possible_transfer stage no_effect :
  may_fallback stage no_effect = true -> stage = BeforeTransfer /\ no_effect = true.
Proof. destruct stage; cbn; try discriminate; auto. Qed.

Print Assumptions one_ready_proceeds_alone.
Print Assumptions pair_preserves_initiator_and_exact_peer.
Print Assumptions dirty_pair_install_requires_checked_effect.
Print Assumptions no_ack_from_content_or_prepare.
Print Assumptions no_fallback_after_possible_transfer.
