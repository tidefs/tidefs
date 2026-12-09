(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List.

Section OrderedWindows.
Context {Row : Type}.
Inductive tree := Leaf (rows : list Row) | Join (left right : tree).

Fixpoint rows t := match t with Leaf r => r | Join l r => rows l ++ rows r end.
Fixpoint count t := match t with Leaf r => length r | Join l r => count l + count r end.

Theorem count_is_logical_length t : count t = length (rows t).
Proof. induction t; simpl; [reflexivity|now rewrite length_app, IHt1, IHt2]. Qed.

Fixpoint drop_rank t offset :=
  match t with
  | Leaf r => skipn offset r
  | Join l r =>
      if offset <? count l then drop_rank l offset ++ rows r
      else drop_rank r (offset - count l)
  end.

Theorem drop_rank_has_exact_suffix t offset : drop_rank t offset = skipn offset (rows t).
Proof.
  revert offset. induction t as [r|l IHl r IHr]; intros offset; simpl; [reflexivity|].
  rewrite count_is_logical_length, skipn_app.
  destruct (offset <? length (rows l)) eqn:Bound.
  - apply Nat.ltb_lt in Bound. rewrite IHl.
    replace (offset - length (rows l)) with 0 by (symmetry; apply Nat.sub_0_le; now apply Nat.lt_le_incl).
    reflexivity.
  - apply Nat.ltb_ge in Bound. rewrite IHr, (skipn_all2 (rows l) Bound). reflexivity.
Qed.

Theorem bounded_window_has_exact_ranks t offset limit :
  firstn limit (drop_rank t offset) = firstn limit (skipn offset (rows t)).
Proof. now rewrite drop_rank_has_exact_suffix. Qed.

Theorem rotate_preserves_exact_view a b c :
  rows (Join (Join a b) c) = rows (Join a (Join b c)).
Proof. simpl. symmetry. apply app_assoc. Qed.
End OrderedWindows.

Print Assumptions count_is_logical_length.
Print Assumptions bounded_window_has_exact_ranks.
Print Assumptions rotate_preserves_exact_view.
