(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia.
Import ListNotations.

(* One already authorized compact bank. A successful span must supply
   every requested page from the same member and exact byte range. The
   retained view is outside the bank. This does not model storage ordering. *)
Section Bank.
Context {Page : Type}.
Variable equal_page : forall a b : Page, {a = b} + {a <> b}.

Definition matches (expected got : list Page) : bool :=
  if list_eq_dec equal_page expected got then true else false.

Lemma matches_exact expected got : matches expected got = true <-> got = expected.
Proof. unfold matches. destruct (list_eq_dec equal_page expected got); intuition congruence. Qed.

Definition verifies checkpoint deltas retained bank_read retained_read :=
  matches (checkpoint ++ deltas) bank_read &&
  matches [retained] retained_read.

Theorem successful_span_verifies_every_page checkpoint deltas retained bank outside :
  verifies checkpoint deltas retained bank outside = true ->
  firstn (length checkpoint) bank = checkpoint /\
  skipn (length checkpoint) bank = deltas /\ outside = [retained].
Proof.
  unfold verifies. rewrite andb_true_iff, !matches_exact.
  intros [-> ->]. rewrite firstn_app, firstn_all, Nat.sub_diag. simpl.
  rewrite app_nil_r, skipn_app, skipn_all, Nat.sub_diag. simpl. auto.
Qed.

Theorem a_short_read_cannot_verify checkpoint deltas retained bank outside :
  length bank < length checkpoint + length deltas ->
  verifies checkpoint deltas retained bank outside = false.
Proof.
  unfold verifies. destruct (matches (checkpoint ++ deltas) bank) eqn:E; simpl; auto.
  apply matches_exact in E. subst bank. rewrite app_length. lia.
Qed.

Theorem any_bank_difference_refuses checkpoint deltas retained bank outside :
  bank <> checkpoint ++ deltas ->
  verifies checkpoint deltas retained bank outside = false.
Proof.
  unfold verifies. destruct (matches (checkpoint ++ deltas) bank) eqn:E; simpl; auto.
  apply matches_exact in E. contradiction.
Qed.

Theorem retained_difference_refuses checkpoint deltas retained bank outside :
  outside <> [retained] -> verifies checkpoint deltas retained bank outside = false.
Proof.
  unfold verifies. destruct (matches [retained] outside) eqn:E.
  - apply matches_exact in E. contradiction.
  - now rewrite andb_false_r.
Qed.
End Bank.
Print Assumptions successful_span_verifies_every_page.
Print Assumptions a_short_read_cannot_verify.
Print Assumptions any_bank_difference_refuses.
Print Assumptions retained_difference_refuses.
