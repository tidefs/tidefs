(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat List Lia.
Import ListNotations.

(* The iterator's range bounds give a tail strictly after the old key and
   a wrapping head at or before it. This models row work, not page I/O. *)
Section Visit.
Variable Row : Type.
Variable eligible : Row -> bool.

Definition wrapped (budget : nat) (tail_visited head : list Row) :=
  tail_visited ++ firstn (budget - length tail_visited) head.

Theorem wrap_spends_only_remaining_visits budget tail_visited head :
  length tail_visited <= budget ->
  length (wrapped budget tail_visited head) <= budget.
Proof.
  intro H. unfold wrapped. rewrite app_length, firstn_length.
  pose proof (Nat.le_min_l (budget - length tail_visited) (length head)). lia.
Qed.

Definition nominations limit (visited : list Row) := firstn limit (filter eligible visited).
Definition resume (old : option Row) (visited : list Row) :=
  match rev visited with [] => old | row :: _ => Some row end.

Theorem an_empty_nomination_page_advances old prefix row limit :
  nominations limit (prefix ++ [row]) = [] ->
  resume old (prefix ++ [row]) = Some row.
Proof. intro H. unfold resume. now rewrite rev_app_distr. Qed.

Theorem no_visits_do_not_move_cursor old : resume old [] = old.
Proof. reflexivity. Qed.
End Visit.

Print Assumptions wrap_spends_only_remaining_visits.
Print Assumptions an_empty_nomination_page_advances.
Print Assumptions no_visits_do_not_move_cursor.
