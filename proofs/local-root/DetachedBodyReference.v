(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Record Frame := frame { member : nat; offset : nat; birth : nat; digest : nat }.
Definition same expected actual :=
  (member expected =? member actual) && (offset expected =? offset actual) &&
  (birth expected =? birth actual) && (digest expected =? digest actual).
Definition can_read selected expected actual := selected && same expected actual.

Theorem no_read_from_unselected_body expected actual :
  can_read false expected actual = false.
Proof. reflexivity. Qed.

Theorem read_requires_exact_frame selected expected actual :
  can_read selected expected actual = true -> selected = true /\ expected = actual.
Proof.
  unfold can_read, same. repeat rewrite andb_true_iff.
  intros [Selected [[[M O] B] D]].
  repeat rewrite Nat.eqb_eq in *. split; [assumption|].
  destruct expected, actual; cbn in *. congruence.
Qed.
Print Assumptions read_requires_exact_frame.
