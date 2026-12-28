(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Capacity admission cannot extend the volume's physical peer cut. *)
Definition place cutoff birth paid within : bool :=
  (birth <=? cutoff) && paid && within.

Theorem newer_debit_cannot_place cutoff birth paid within :
  cutoff < birth -> place cutoff birth paid within = false.
Proof.
  intros H. unfold place.
  assert (E : (birth <=? cutoff) = false) by (apply Nat.leb_gt; lia).
  rewrite E. reflexivity.
Qed.

Theorem already_funded_debit_keeps_permission cutoff birth :
  birth <= cutoff -> place cutoff birth true true = true.
Proof.
  intros H. unfold place.
  assert (E : (birth <=? cutoff) = true) by (apply Nat.leb_le; exact H).
  rewrite E. reflexivity.
Qed.
