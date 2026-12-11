(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.PeanoNat Lia.

(* Width is the verified contiguous successor, not aggregate free space.
   The member's stop, recovery reserve and receipt costs are unavailable. *)
Definition payable (width stop reserve receipts demand : nat) :=
  stop + reserve + receipts + demand <= width.

Theorem grant_write_keeps_recovery_space width stop reserve receipts demand :
  payable width stop reserve receipts demand ->
  stop + reserve <= width - receipts - demand.
Proof. unfold payable; lia. Qed.

Theorem unselected_window_is_not_credit current proposed stop reserve receipts demand :
  ~ payable current stop reserve receipts demand ->
  payable proposed stop reserve receipts demand ->
  current < proposed.
Proof. unfold payable; lia. Qed.
