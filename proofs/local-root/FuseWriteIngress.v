(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One funded mount credit. A retained request cannot enter the dirty
   owner on cancellation, provider loss, or a stale handle. The provider
   must retire custody before a terminal result can authorize dispatch. *)
Inductive phase := Vacant | Posted | Poisoned.
Record ingress := Slot { state : phase; tag : nat }.
Definition post slot identity (funded : bool) :=
  match state slot with
  | Vacant => if funded then Slot Posted identity else slot
  | _ => slot
  end.
Definition finish slot identity (terminal same_handle exact_body canceled : bool) :=
  match state slot with
  | Posted =>
      if terminal && (identity =? tag slot)
      then (Slot Vacant identity, same_handle && exact_body && negb canceled)
      else (Slot Poisoned (tag slot), false)
  | _ => (slot, false)
  end.

Theorem no_second_post slot identity funded :
  state slot <> Vacant -> post slot identity funded = slot.
Proof. unfold post. now destruct (state slot). Qed.

Theorem finish_requires_exact_live_result slot identity terminal binding exact canceled next :
  finish slot identity terminal binding exact canceled = (next, true) ->
  state slot = Posted /\ identity = tag slot /\ terminal = true /\ binding = true /\ exact = true /\ canceled = false.
Proof.
  unfold finish. destruct (state slot) eqn:S; try discriminate.
  destruct (terminal && (identity =? tag slot)) eqn:T; try discriminate.
  intro H. injection H as A B.
  apply andb_true_iff in T as [T I]. apply Nat.eqb_eq in I.
  apply andb_true_iff in B as [B C]. apply andb_true_iff in B as [B E].
  apply negb_true_iff in C. repeat split; assumption.
Qed.

Theorem lost_work_stays_charged slot identity binding exact canceled :
  state slot = Posted ->
  fst (finish slot identity false binding exact canceled) = Slot Poisoned (tag slot).
Proof. intro H. now unfold finish; rewrite H. Qed.

Print Assumptions no_second_post.
Print Assumptions finish_requires_exact_live_result.
Print Assumptions lost_work_stays_charged.
