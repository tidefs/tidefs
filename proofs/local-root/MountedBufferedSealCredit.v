(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* Gaps can accommodate body frames. They cannot be spent on ordered
   references or receipts by an owner with only one serial frontier. A
   buffered serial fallback has no preassigned detached-body placements. *)
Definition funded free held body closure := held + body + closure <=? free.

Theorem admitted_keeps_ordered_closure free held body closure :
  funded free held body closure = true -> closure <= free - (held + body).
Proof. unfold funded. intros H. apply Nat.leb_le in H. lia. Qed.

Theorem aggregate_credit_can_admit_without_a_seal
    serial detached body closure :
  serial < closure -> body + closure <= detached ->
  funded (Nat.max serial detached) 0 body closure = true /\
  funded serial 0 body closure = false.
Proof. unfold funded. split; [apply Nat.leb_le|apply Nat.leb_gt]; lia. Qed.

Theorem captured_writeback_cut :
  funded (Nat.max 1567 1182060) 0 1056246 114991 = true /\
  funded 1567 0 1056246 114991 = false.
Proof. vm_compute. auto. Qed.

Print Assumptions admitted_keeps_ordered_closure.
Print Assumptions aggregate_credit_can_admit_without_a_seal.
Print Assumptions captured_writeback_cut.
