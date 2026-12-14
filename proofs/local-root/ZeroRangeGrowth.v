(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* A clean refusal must leave the live inode and its prior accepted work
   intact. The durable selector and ambiguous I/O are separate concerns. *)
Section Growth.
Context {Byte : Type} (zero : Byte).
Record Image := image {
  eof : nat;
  bytes : nat -> Byte;
  charged : nat -> bool
}.
Definition covers first count pos := (first <=? pos) && (pos <? first + count).
Definition grow_zero (prior : Image) first count : Image :=
  image (Nat.max (eof prior) (first + count))
    (fun pos => if covers first count pos || (eof prior <=? pos)
               then zero else bytes prior pos)
    (fun pos => covers first count pos || charged prior pos).
Definition zero_range (admitted staged : bool) prior first count :=
  if admitted && staged then grow_zero prior first count else prior.

Theorem no_growth_on_refusal prior first count staged :
  zero_range false staged prior first count = prior.
Proof. reflexivity. Qed.

Theorem no_growth_on_failed_stage prior first count admitted :
  zero_range admitted false prior first count = prior.
Proof. now destruct admitted. Qed.

Theorem extending_gap_reads_zero_without_new_charge prior first count pos :
  eof prior <= pos < first ->
  bytes (zero_range true true prior first count) pos = zero /\
  charged (zero_range true true prior first count) pos = charged prior pos.
Proof.
  intros [Past Before]. unfold zero_range, grow_zero, covers; cbn.
  now rewrite (proj2 (Nat.leb_gt first pos) Before), (proj2 (Nat.leb_le _ _) Past).
Qed.

Theorem extending_write_zeros_only_the_range_and_new_tail prior first count pos :
  first <= pos < first + count ->
  eof (zero_range true true prior first count) = Nat.max (eof prior) (first + count) /\
  bytes (zero_range true true prior first count) pos = zero /\
  charged (zero_range true true prior first count) pos = true.
Proof.
  intros [Start End].
  assert (covers first count pos = true) as Hit.
  { unfold covers. now rewrite (proj2 (Nat.leb_le _ _) Start), (proj2 (Nat.ltb_lt _ _) End). }
  change (Nat.max (eof prior) (first + count) = Nat.max (eof prior) (first + count) /\
    (if covers first count pos || (eof prior <=? pos) then zero else bytes prior pos) = zero /\
    (covers first count pos || charged prior pos) = true).
  now rewrite Hit.
Qed.

Theorem crossing_growth_preserves_old_prefix prior first count pos :
  pos < eof prior -> pos < first ->
  bytes (zero_range true true prior first count) pos = bytes prior pos.
Proof.
  intros Old Before. unfold zero_range, grow_zero, covers; cbn.
  now rewrite (proj2 (Nat.leb_gt first pos) Before), (proj2 (Nat.leb_gt _ _) Old).
Qed.
End Growth.
Print Assumptions no_growth_on_refusal.
Print Assumptions no_growth_on_failed_stage.
Print Assumptions extending_gap_reads_zero_without_new_charge.
Print Assumptions extending_write_zeros_only_the_range_and_new_tail.
Print Assumptions crossing_growth_preserves_old_prefix.

Section Allocate.
Context {Byte : Type} (zero : Byte).
Definition allocate (admitted staged : bool) (old : @Image Byte) first count :=
  if admitted && staged then
    image (Nat.max (eof old) (first + count))
      (fun pos => if pos <? eof old then bytes old pos else zero)
      (fun pos => covers first count pos || charged old pos)
  else old.

Theorem failed_allocate_preserves_file_and_charge admitted old first count :
  allocate admitted false old first count = old.
Proof. now destruct admitted. Qed.

Theorem succeeded_allocate_preserves_accepted_bytes old first count pos :
  pos < eof old -> bytes (allocate true true old first count) pos = bytes old pos.
Proof. intros H; cbn [allocate andb bytes]; now rewrite (proj2 (Nat.ltb_lt _ _) H). Qed.

Theorem succeeded_allocate_charges_only_requested_range old first count pos :
  covers first count pos = false ->
  charged (allocate true true old first count) pos = charged old pos.
Proof. intros H; cbn [allocate andb charged]; now rewrite H. Qed.
End Allocate.
Print Assumptions failed_allocate_preserves_file_and_charge.
Print Assumptions succeeded_allocate_preserves_accepted_bytes.
Print Assumptions succeeded_allocate_charges_only_requested_range.

Section KeepSizeZero.
Context {Byte : Type} (zero : Byte).
Definition keep_size_zero admitted staged (old : @Image Byte) first count :=
  let edited := zero_range zero admitted staged old first count in
  image (eof old) (bytes edited) (charged edited).

Theorem keep_size_zero_never_changes_eof admitted staged old first count :
  eof (keep_size_zero admitted staged old first count) = eof old.
Proof. reflexivity. Qed.

Theorem keep_size_zero_refuses_the_whole_range admitted staged old first count :
  (admitted && staged) = false ->
  keep_size_zero admitted staged old first count = old.
Proof.
  unfold keep_size_zero, zero_range; intros H; rewrite H; destruct old; reflexivity.
Qed.

Theorem keep_size_zero_charges_every_requested_byte old first count pos :
  first <= pos < first + count ->
  charged (keep_size_zero true true old first count) pos = true.
Proof.
  intros [Before After].
  change (covers first count pos || charged old pos = true).
  unfold covers. now rewrite (proj2 (Nat.leb_le _ _) Before), (proj2 (Nat.ltb_lt _ _) After).
Qed.

Theorem keep_size_zero_preserves_in_file_bytes_outside_range old first count pos :
  pos < eof old -> covers first count pos = false ->
  bytes (keep_size_zero true true old first count) pos = bytes old pos.
Proof.
  intros InFile Out; unfold keep_size_zero, zero_range, grow_zero; cbn.
  now rewrite Out, (proj2 (Nat.leb_gt _ _) InFile).
Qed.
End KeepSizeZero.
Print Assumptions keep_size_zero_never_changes_eof.
Print Assumptions keep_size_zero_refuses_the_whole_range.
Print Assumptions keep_size_zero_charges_every_requested_byte.
Print Assumptions keep_size_zero_preserves_in_file_bytes_outside_range.

Section KeepSizePunch.
Context {Byte : Type} (zero : Byte).
Definition punch (staged : bool) (old : @Image Byte) first count :=
  if staged then
    image (eof old)
      (fun pos => if (pos <? eof old) && covers first count pos then zero else bytes old pos)
      (fun pos => charged old pos && negb (covers first count pos))
  else old.

Theorem punch_preserves_eof staged old first count :
  eof (punch staged old first count) = eof old.
Proof. now destruct staged. Qed.

Theorem punch_releases_the_entire_requested_allocation old first count pos :
  covers first count pos = true -> charged (punch true old first count) pos = false.
Proof. intros H; cbn [punch charged]; now rewrite H, andb_false_r. Qed.

Theorem punch_preserves_other_charges old first count pos :
  covers first count pos = false ->
  charged (punch true old first count) pos = charged old pos.
Proof. intros H; cbn [punch charged]; now rewrite H, andb_true_r. Qed.

Theorem punch_preserves_bytes_outside_the_visible_edit old first count pos :
  (pos <? eof old) && covers first count pos = false ->
  bytes (punch true old first count) pos = bytes old pos.
Proof. intros H; cbn [punch bytes]; now rewrite H. Qed.

Theorem failed_punch_stage_preserves_the_prior_image old first count :
  punch false old first count = old.
Proof. reflexivity. Qed.
End KeepSizePunch.
Print Assumptions punch_preserves_eof.
Print Assumptions punch_releases_the_entire_requested_allocation.
Print Assumptions punch_preserves_other_charges.
Print Assumptions punch_preserves_bytes_outside_the_visible_edit.
Print Assumptions failed_punch_stage_preserves_the_prior_image.

Section HoleCopy.
Context {Byte : Type} (zero : Byte).
Definition copy_hole (staged : bool) (old : @Image Byte) first count :=
  if staged then
    image (Nat.max (eof old) (first + count))
      (fun pos => if covers first count pos || (eof old <=? pos) then zero else bytes old pos)
      (fun pos => charged old pos && negb (covers first count pos))
  else old.

Lemma failed_hole_copy_preserves_destination old first count :
  copy_hole false old first count = old.
Proof. reflexivity. Qed.

Lemma selected_hole_copy_grows_and_releases_only_copied_allocation old first count :
  eof (copy_hole true old first count) = Nat.max (eof old) (first + count) /\
  (forall pos, charged (copy_hole true old first count) pos =
    charged old pos && negb (covers first count pos)).
Proof. split; reflexivity. Qed.

Lemma selected_hole_copy_preserves_prior_bytes_outside_range old first count pos :
  pos < eof old -> covers first count pos = false ->
  bytes (copy_hole true old first count) pos = bytes old pos.
Proof.
  intros InFile Out; cbn [copy_hole bytes].
  now rewrite Out, (proj2 (Nat.leb_gt _ _) InFile).
Qed.
End HoleCopy.
Print Assumptions failed_hole_copy_preserves_destination.
Print Assumptions selected_hole_copy_grows_and_releases_only_copied_allocation.
Print Assumptions selected_hole_copy_preserves_prior_bytes_outside_range.
