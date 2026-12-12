(* SPDX-License-Identifier: GPL-2.0-only *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Definition occupied (t : nat) (window : nat * nat) : bool :=
  (fst window <=? t) && (t <? snd window).
Definition busy members t := existsb (occupied t) members.
Definition elapsed (window : nat * nat) := seq (fst window) (snd window - fst window).
Definition overlap members window := length (filter (busy members) (elapsed window)).

(* This definition counts the union, even if both members are active.
   The observation of matched start/end events is a separate premise. *)
Theorem overlap_is_bounded_by_elapsed : forall members window,
  overlap members window <= snd window - fst window.
Proof.
  intros; unfold overlap, elapsed.
  set (ticks := seq (fst window) (snd window - fst window)).
  rewrite <- (length_seq (snd window - fst window) (fst window)); fold ticks.
  induction ticks as [|tick rest IH]; simpl; [lia|].
  destruct (busy members tick); simpl; lia.
Qed.

Theorem same_interval_on_both_members_is_counted_once : forall w windows measured,
  overlap (w :: w :: windows) measured = overlap (w :: windows) measured.
Proof.
  intros; unfold overlap. f_equal. apply filter_ext.
  intro t; unfold busy; simpl; destruct (occupied t w); reflexivity.
Qed.

Theorem measured_time_partitions_into_overlap_and_remainder : forall members window,
  overlap members window + (snd window - fst window - overlap members window) =
  snd window - fst window.
Proof. intros; pose proof (overlap_is_bounded_by_elapsed members window); lia. Qed.

Print Assumptions overlap_is_bounded_by_elapsed.
Print Assumptions same_interval_on_both_members_is_counted_once.
Print Assumptions measured_time_partitions_into_overlap_and_remainder.
