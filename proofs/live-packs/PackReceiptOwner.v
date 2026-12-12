(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith.PeanoNat.

(* The marker is an observation at each handoff, not a lock against future
   changes. A refusal keeps the authoritative member and the linked inode. *)
Definition accept verified same_cut admitted observed :=
  verified && same_cut && (admitted =? observed).

Definition publish same_cut accepted admitted observed :=
  accepted && same_cut && (admitted =? observed).

Theorem drift_after_link_refuses_receipt verified same_cut admitted observed :
  admitted <> observed -> accept verified same_cut admitted observed = false.
Proof. intro H. apply Nat.eqb_neq in H. unfold accept. rewrite H. apply andb_false_r. Qed.

Theorem drift_after_accept_refuses_placement same_cut accepted admitted observed :
  admitted <> observed -> publish same_cut accepted admitted observed = false.
Proof. intro H. apply Nat.eqb_neq in H. unfold publish. rewrite H. apply andb_false_r. Qed.

Print Assumptions drift_after_link_refuses_receipt.
Print Assumptions drift_after_accept_refuses_placement.
