(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Inductive reachability := Selected | Held | Unreachable.
Inductive disposition := Keep | Park | Retire.
Definition classify reach :=
  match reach with Selected => Keep | Held => Park | Unreachable => Retire end.

Fixpoint prefix (limit : nat) (rows : list reachability) : list disposition :=
  match limit, rows with
  | S remaining, head :: tail =>
      match classify head with Park => [] | step => step :: prefix remaining tail end
  | _, _ => []
  end.

Theorem no_advance_past_held limit head tail :
  length (prefix limit (head ++ Held :: tail)) <= length head.
Proof.
  revert head. induction limit; intros [|r rest]; simpl; try lia.
  destruct r; simpl; try lia; specialize (IHlimit rest); lia.
Qed.

Theorem retires_only_unreachable limit rows i :
  nth_error (prefix limit rows) i = Some Retire ->
  nth_error rows i = Some Unreachable.
Proof.
  revert rows i. induction limit; intros [|r rows] [|i] H; simpl in *;
    try discriminate; destruct r; simpl in *; eauto; discriminate.
Qed.

Definition published_cursor old (done : list disposition) funded exact selected :=
  if funded && exact && selected then old + length done else old.

Theorem refusal_keeps_cursor old done funded exact :
  published_cursor old done funded exact false = old.
Proof. unfold published_cursor. now rewrite andb_false_r. Qed.

Theorem no_advance_with_partial_retirement old done :
  published_cursor old done true false true = old.
Proof. reflexivity. Qed.

Theorem retry_after_durable_absence_advances_once old done :
  published_cursor (published_cursor old done true true false) done true true true =
  old + length done.
Proof. reflexivity. Qed.

Theorem exact_membership_progress_bound old limit rows :
  published_cursor old (prefix limit rows) true true true <= old + limit.
Proof.
  unfold published_cursor; simpl.
  assert (bound : forall budget input, length (prefix budget input) <= budget).
  { induction budget as [|budget IH]; intros input.
    - simpl; lia.
    - destruct input as [|r input]; [simpl; lia|].
      destruct r; simpl; try lia; pose proof (IH input); lia. }
  apply Nat.add_le_mono_l, bound.
Qed.

Print Assumptions no_advance_past_held.
Print Assumptions retires_only_unreachable.
Print Assumptions refusal_keeps_cursor.
Print Assumptions no_advance_with_partial_retirement.
Print Assumptions retry_after_durable_absence_advances_once.
Print Assumptions exact_membership_progress_bound.
