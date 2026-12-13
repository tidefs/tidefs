(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith.PeanoNat.

(* The marker is an observation at each handoff, not a lock against future
   changes. A refusal keeps the authoritative member and the linked inode. *)
Definition within_ceiling observed ceiling := observed <=? ceiling.

Definition accept verified same_cut admitted observed hard_limit ceiling :=
  verified && same_cut && (admitted =? observed) && within_ceiling hard_limit ceiling.

Definition publish same_cut accepted admitted observed hard_limit ceiling :=
  accepted && same_cut && (admitted =? observed) && within_ceiling hard_limit ceiling.

Theorem drift_after_link_refuses_receipt verified same_cut admitted observed hard_limit ceiling :
  admitted <> observed -> accept verified same_cut admitted observed hard_limit ceiling = false.
Proof. intro H. apply Nat.eqb_neq in H. unfold accept. now rewrite H, andb_false_r. Qed.

Theorem drift_after_accept_refuses_placement same_cut accepted admitted observed hard_limit ceiling :
  admitted <> observed -> publish same_cut accepted admitted observed hard_limit ceiling = false.
Proof. intro H. apply Nat.eqb_neq in H. unfold publish. now rewrite H, andb_false_r. Qed.

Theorem raised_limit_after_link_refuses_receipt verified same_cut admitted ceiling hard_limit :
  ceiling < hard_limit ->
  accept verified same_cut admitted admitted hard_limit ceiling = false.
Proof. intro H. unfold accept, within_ceiling. rewrite Nat.eqb_refl.
  now rewrite (proj2 (Nat.leb_gt _ _) H), andb_false_r.
Qed.

Theorem raised_limit_after_accept_refuses_placement same_cut accepted admitted ceiling hard_limit :
  ceiling < hard_limit ->
  publish same_cut accepted admitted admitted hard_limit ceiling = false.
Proof. intro H. unfold publish, within_ceiling. rewrite Nat.eqb_refl.
  now rewrite (proj2 (Nat.leb_gt _ _) H), andb_false_r.
Qed.

Print Assumptions drift_after_link_refuses_receipt.
Print Assumptions drift_after_accept_refuses_placement.
Print Assumptions raised_limit_after_link_refuses_receipt.
Print Assumptions raised_limit_after_accept_refuses_placement.
