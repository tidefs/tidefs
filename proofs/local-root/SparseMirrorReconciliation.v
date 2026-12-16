(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The adapter takes the snapshot on the serialized local FUSE path. A
   resident page can disappear between snapshot and lookup, but no writer
   inserts a new mirror until the callback returns. Page keys below are
   aligned page numbers; byte geometry is expressed by the page width. *)
Definition covered width start stop page :=
  (start <? S page * width) && (page * width <? stop).

Definition walked width start stop resident :=
  filter (fun p => existsb (Nat.eqb p) resident)
    (seq (start / width) (S ((stop - 1) / width) - start / width)).

Definition selected width start stop resident :=
  filter (covered width start stop) resident.

Lemma quot_interval width start stop page :
  0 < width -> start < stop ->
  (start / width <= page <= (stop-1) / width <->
   start < S page * width /\ page * width < stop).
Proof.
  intros W R.
  pose proof (Nat.div_mod start width ltac:(lia)) as S.
  pose proof (Nat.div_mod (stop-1) width ltac:(lia)) as E.
  pose proof (Nat.mod_upper_bound start width ltac:(lia)) as SR.
  pose proof (Nat.mod_upper_bound (stop-1) width ltac:(lia)) as ER.
  nia.
Qed.

Theorem resident_selection_matches_page_walk width start stop resident page :
  0 < width -> start < stop ->
  (In page (selected width start stop resident) <->
   In page (walked width start stop resident)).
Proof.
  intros W R. unfold selected, walked.
  assert (Order : start / width <= (stop-1) / width).
  { now apply PeanoNat.Nat.Div0.div_le_mono; lia. }
  rewrite !filter_In, in_seq. unfold covered.
  rewrite andb_true_iff, !Nat.ltb_lt.
  rewrite existsb_exists.
  assert (Found : (exists x, In x resident /\ (page =? x) = true) <-> In page resident).
  { split. - intros [x [I Eq]]. now apply Nat.eqb_eq in Eq; subst.
    - intro I. exists page. now rewrite Nat.eqb_refl. }
  rewrite Found.
  rewrite <- (quot_interval width start stop page W R).
  set (first := start / width) in *.
  set (last := (stop - 1) / width) in *.
  split.
  - intros [Live [Low High]]. split; [lia|exact Live].
  - intros [[Low High] Live]. split; [exact Live|lia].
Qed.

(* On the selected page, only bytes in [start, stop) change. The adapter
   uses the same patch for a page reached by either walk. *)
Definition zero_byte start stop byte (old : nat) :=
  if (start <=? byte) && (byte <? stop) then 0 else old.

Corollary byte_zeroed_only_in_range start stop byte old :
  byte < start \/ stop <= byte -> zero_byte start stop byte old = old.
Proof.
  unfold zero_byte. intros [Before|After].
  - now rewrite (proj2 (Nat.leb_gt start byte) Before).
  - now rewrite (proj2 (Nat.ltb_ge byte stop) After), andb_false_r.
Qed.

Print Assumptions resident_selection_matches_page_walk.
Print Assumptions byte_zeroed_only_in_range.
