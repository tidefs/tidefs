(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The member identity and complete prior choice are opaque exact values.
   The I/O phase supplies both readbacks and the first copy's final recheck. *)
Record authority := Authority { member : nat; choice : nat }.
Definition accept current expected first second final_first :=
  (member current =? member expected) && (choice current =? choice expected) &&
  first && second && final_first.

Theorem accepted_io_belongs_to_the_exact_predecessor current expected a b c :
  accept current expected a b c = true -> current = expected.
Proof.
  destruct current as [m x], expected as [n y]; unfold accept; simpl.
  repeat rewrite andb_true_iff. intros [[[[M X] _] _] _].
  apply Nat.eqb_eq in M, X. now subst.
Qed.

Theorem lost_first_copy_blocks_acceptance current expected a b :
  accept current expected a b false = false.
Proof. unfold accept. apply andb_false_r. Qed.

Print Assumptions accepted_io_belongs_to_the_exact_predecessor.
Print Assumptions lost_first_copy_blocks_acceptance.
