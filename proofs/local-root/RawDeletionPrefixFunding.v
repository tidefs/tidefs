(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Pool has already verified the nominated receipt and body for each row.
   The Store's exact prefix check owns the physical layout and barrier.
   These properties do not assume the check is monotone across a seal. *)
Section Funding.
  Context {A : Type}.
  Variable fits : list A -> bool.
  Fixpoint longest (rows : list A) (n : nat) : nat :=
    match n with
    | 0 => 0
    | S m => if fits (firstn n rows) then n else longest rows m
    end.

  Lemma bounded rows n : longest rows n <= n.
  Proof. induction n; simpl; auto; destruct (fits _); lia. Qed.

  Theorem funded_or_empty rows n :
    longest rows n = 0 \/ fits (firstn (longest rows n) rows) = true.
  Proof.
    induction n as [|n IH].
    - now left.
    - change ((if fits (firstn (S n) rows) then S n else longest rows n) = 0
        \/ fits (firstn (if fits (firstn (S n) rows) then S n else longest rows n) rows) = true).
      destruct (fits (firstn (S n) rows)) eqn:H.
      + now right.
      + exact IH.
  Qed.

  Theorem no_larger_funded_prefix rows n m :
    0 < m -> m <= n -> fits (firstn m rows) = true -> m <= longest rows n.
  Proof.
    induction n as [|n IH]; intros positive bound ok; try lia.
    change (m <= if fits (firstn (S n) rows) then S n else longest rows n).
    destruct (fits (firstn (S n) rows)) eqn:H; [exact bound|].
    apply IH; try assumption.
    destruct (Nat.eq_dec m (S n)) as [->|different]; [congruence|lia].
  Qed.

  Theorem preserve_unsubmitted_suffix rows :
    let n := longest rows (length rows) in
    firstn n rows ++ skipn n rows = rows.
  Proof. simpl. apply firstn_skipn. Qed.
End Funding.
Print Assumptions funded_or_empty.
Print Assumptions no_larger_funded_prefix.
Print Assumptions preserve_unsubmitted_suffix.

(* One committed singleton handoff has an ordered suffix. The exact
   append quote counts only names still selected after reopening. *)
Definition committed_replay_bytes (frame : nat) (names : list nat) :=
  frame * length names.

Lemma replay_cut_never_increases_quote frame names cut :
  committed_replay_bytes frame (skipn cut names) <= committed_replay_bytes frame names.
Proof.
  unfold committed_replay_bytes. rewrite length_skipn.
  apply Nat.mul_le_mono_l. lia.
Qed.

Lemma replay_suffix_keeps_handoff_last (names : list nat) handoff cut :
  cut <= length names ->
  skipn cut (names ++ [handoff]) = skipn cut names ++ [handoff].
Proof.
  revert names. induction cut as [|cut IH]; intros [|name names] H; simpl in *;
    try reflexivity; try lia. apply IH. lia.
Qed.

Print Assumptions replay_cut_never_increases_quote.
Print Assumptions replay_suffix_keeps_handoff_last.
