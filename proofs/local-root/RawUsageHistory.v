(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

(* One authenticated current-name Store account. Pool receipt history, a
   logical pin, an exact location hold, and a pending lifetime all opt out.
   The current observation is from durable predecessor replay; no earlier
   birth is a recovery fallback. The installer and I/O remain trusted. *)
Definition keep (current : nat) (protected : nat -> bool) (v : nat) :=
  Nat.eqb v current || protected v.
Definition retained current protected history := filter (keep current protected) history.

Theorem current_survives current protected history :
  In current history -> In current (retained current protected history).
Proof. intro H. apply filter_In. split; auto. unfold keep. now rewrite Nat.eqb_refl. Qed.

Theorem protected_survives current protected history birth :
  In birth history -> protected birth = true ->
  In birth (retained current protected history).
Proof. intros H P. apply filter_In. split; auto. unfold keep. now rewrite P, orb_true_r. Qed.

Theorem superseded_unprotected_is_omitted current protected history birth :
  birth <> current -> protected birth = false ->
  ~ In birth (retained current protected history).
Proof.
  intros H P I. apply filter_In in I as [_ K].
  unfold keep in K. rewrite P, orb_false_r in K. apply Nat.eqb_eq in K. contradiction.
Qed.

Theorem current_and_hold_enumeration current history birth :
  In birth history -> In birth (retained current (fun _ => true) history).
Proof. intros H. now apply protected_survives. Qed.
Print Assumptions current_survives.
Print Assumptions protected_survives.
Print Assumptions superseded_unprotected_is_omitted.
Print Assumptions current_and_hold_enumeration.
