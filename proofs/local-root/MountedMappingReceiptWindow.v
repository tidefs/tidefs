(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* The provider defines the checked persisted ceiling. This model does not
   claim the latest unverified marker survives a device interruption. *)
Definition reopen_next (durable_ceiling : nat) := S durable_ceiling.
Definition through (last slack limit : nat) := Nat.min (last + slack) limit.

Theorem reopened_range_does_not_repeat last slack limit issued :
  last <= limit -> issued <= through last slack limit ->
  issued < reopen_next (through last slack limit).
Proof. unfold reopen_next. lia. Qed.

Theorem widened_range_fits_without_using_exhaustion_value last slack maximum :
  last < maximum -> last <= through last slack (maximum - 1)
    /\ through last slack (maximum - 1) < maximum.
Proof. unfold through. lia. Qed.
