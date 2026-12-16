(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* The provider supplies the exact readback outcome. This model does not
   derive it from a device barrier or from the raw inventory. *)
Definition planned_pair (first : nat) := (first, S first).
Definition observed_pair (leaf receipt : nat) := (leaf, receipt).
Definition exposed first leaf receipt checked :=
  if (checked && (Nat.eqb first leaf && Nat.eqb (S first) receipt))%bool
  then Some (planned_pair first) else None.

Theorem exposed_pair_matches_readback first leaf receipt checked birth :
  exposed first leaf receipt checked = Some birth ->
  checked = true /\ birth = observed_pair leaf receipt.
Proof.
  unfold exposed.
  destruct (checked && (Nat.eqb first leaf && Nat.eqb (S first) receipt))%bool eqn:G; try discriminate.
  intros H. injection H as H. subst birth.
  apply andb_true_iff in G as [C G].
  apply andb_true_iff in G as [L R].
  apply Nat.eqb_eq in L, R. subst leaf receipt. split; [exact C | reflexivity].
Qed.

Theorem uncertain_readback_exposes_nothing first leaf receipt :
  exposed first leaf receipt false = None.
Proof. reflexivity. Qed.
