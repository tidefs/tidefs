(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The mirror has exactly two direct, online authorities. Each gets the
   same sized payload frames and receipt frames, and each keeps its own
   Data reserve. The owner pins an unchanged topology and append window;
   a policy watermark, pending labels, or a generation-marker barrier
   is not eligible. The physical Store supplies conservative frame costs
   and the window; this model does not attest those observations. *)
Fixpoint cost (frames : list nat) : nat :=
  match frames with [] => 0 | n :: rest => n + cost rest end.

Record member := { free : nat; reserve : nat }.
Definition fits (frames : list nat) (m : member) : bool :=
  cost frames <=? free m - reserve m.
Definition eligible
    (stable_layout has_watermark reserved_generations : bool)
    frames left right :=
  stable_layout && negb has_watermark && reserved_generations &&
  fits frames left && fits frames right.

Lemma concatenation_cost a b : cost (a ++ b) = cost a + cost b.
Proof. induction a as [|x xs IH]; simpl; lia. Qed.

Theorem admitted_prefix_preserves_each_reserve
    stable watermark generations prefix suffix left right :
  eligible stable watermark generations (prefix ++ suffix) left right = true ->
  cost prefix + cost suffix <= free left - reserve left /\
  cost prefix + cost suffix <= free right - reserve right.
Proof.
  unfold eligible, fits. intros H.
  apply andb_true_iff in H as [H R].
  apply andb_true_iff in H as [_ L].
  apply Nat.leb_le in L, R. now rewrite concatenation_cost in L, R.
Qed.

Section Copy.
Context {Error Root : Type}.
Variables serial batch : Error + unit.
Variable publish : Error + Root.
Inductive result := RefusedBeforeRoot (e : Error) | PublicationReturned (reply : Error + Root).
Definition finish (stage : Error + unit) : result :=
  match stage with inl e => RefusedBeforeRoot e | inr tt => PublicationReturned publish end.
Definition run stable watermark generations frames left right :=
  if eligible stable watermark generations frames left right
  then finish batch else finish serial.

Theorem unfunded_member_preserves_serial stable watermark generations frames left right :
  (free left - reserve left < cost frames \/ free right - reserve right < cost frames) ->
  run stable watermark generations frames left right = finish serial.
Proof.
  unfold run, eligible, fits. intros [L|R].
  - apply Nat.leb_gt in L. now rewrite L, andb_false_r.
  - apply Nat.leb_gt in R. now rewrite R, andb_false_r.
Qed.

Theorem watermark_or_marker_uses_serial stable watermark generations frames left right :
  watermark = true \/ generations = false ->
  run stable watermark generations frames left right = finish serial.
Proof.
  intros [W|G]; unfold run, eligible.
  - rewrite W. simpl. repeat rewrite andb_false_r. reflexivity.
  - rewrite G. repeat rewrite andb_false_r. reflexivity.
Qed.

Theorem attempted_io_error_is_not_a_retry stable watermark generations frames left right e :
  eligible stable watermark generations frames left right = true -> batch = inl e ->
  run stable watermark generations frames left right = RefusedBeforeRoot e.
Proof. intros E F. unfold run, finish. now rewrite E, F. Qed.
End Copy.

Print Assumptions admitted_prefix_preserves_each_reserve.
Print Assumptions unfunded_member_preserves_serial.
Print Assumptions watermark_or_marker_uses_serial.
Print Assumptions attempted_io_error_is_not_a_retry.
