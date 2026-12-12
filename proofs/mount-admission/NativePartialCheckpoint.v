(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Section Checkpoint.
Context {Byte : Type}.
Definition File := nat -> Byte.
Definition Range := (nat * list Byte)%type.

Definition range_at (r : Range) (pos : nat) : option Byte :=
  if fst r <=? pos then nth_error (snd r) (pos - fst r) else None.
Definition apply_range (data : File) (r : Range) : File :=
  fun pos => match range_at r pos with Some byte => byte | None => data pos end.
Fixpoint read_newest (data : File) (newest : list Range) (pos : nat) : Byte :=
  match newest with
  | [] => data pos
  | r :: rs => match range_at r pos with Some byte => byte | None => read_newest data rs pos end
  end.

Lemma read_newest_append data newer older pos :
  read_newest data (newer ++ older) pos =
  read_newest (read_newest data older) newer pos.
Proof. induction newer as [|r rs IH]; simpl; auto. now destruct (range_at r pos). Qed.

Theorem chronological_checkpoint_matches_newest_first_reads data writes pos :
  fold_left apply_range writes data pos = read_newest data (rev writes) pos.
Proof.
  revert data. induction writes as [|r rs IH]; simpl; intros data; auto.
  rewrite IH, read_newest_append. now unfold apply_range; simpl.
Qed.

Definition in_existing_file (size : nat) (r : Range) :=
  fst r + length (snd r) <= size.

Lemma range_past_eof size r pos :
  in_existing_file size r -> size <= pos -> range_at r pos = None.
Proof.
  unfold in_existing_file, range_at. intros Hfit Hpos.
  destruct (fst r <=? pos) eqn:Hle; [|reflexivity].
  apply nth_error_None; lia.
Qed.

Theorem no_change_past_eof size data writes pos :
  Forall (in_existing_file size) writes -> size <= pos ->
  fold_left apply_range writes data pos = data pos.
Proof.
  rewrite chronological_checkpoint_matches_newest_first_reads.
  intros Hfit Hpos. apply Forall_rev in Hfit. induction Hfit; simpl; auto.
  now rewrite (range_past_eof size x pos H Hpos).
Qed.

Theorem old_overlay_and_full_checkpoint_survive_selector_cut data writes pos (selected : bool) :
  (if selected then fold_left apply_range writes data pos
   else read_newest data (rev writes) pos) = read_newest data (rev writes) pos.
Proof. destruct selected; auto using chronological_checkpoint_matches_newest_first_reads. Qed.
End Checkpoint.

Print Assumptions chronological_checkpoint_matches_newest_first_reads.
Print Assumptions no_change_past_eof.
Print Assumptions old_overlay_and_full_checkpoint_survive_selector_cut.
