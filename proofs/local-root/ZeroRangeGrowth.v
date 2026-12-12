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
