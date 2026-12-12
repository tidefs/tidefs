(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* A file or volume capture draws one slot from the same imported Pool.
   Returning a slot is local bookkeeping, not a durability event. *)
Definition acquire limit held := if held <? limit then S held else held.
Definition release held := Nat.pred held.

Theorem acquire_keeps_combined_bound limit held :
  held <= limit -> acquire limit held <= limit.
Proof. unfold acquire. intros H. destruct (held <? limit) eqn:E; [apply Nat.ltb_lt in E |]; lia. Qed.

Theorem a_file_and_volume_exhaust_the_same_two_slots :
  acquire 2 (acquire 2 0) = 2 /\ acquire 2 (acquire 2 (acquire 2 0)) = 2.
Proof. split; reflexivity. Qed.

Theorem release_returns_one_slot limit held :
  0 < held <= limit -> acquire limit (release held) = held.
Proof. unfold acquire, release. intros H. destruct (Nat.pred held <? limit) eqn:E.
- lia.
- apply Nat.ltb_ge in E. lia.
Qed.

Print Assumptions acquire_keeps_combined_bound.
Print Assumptions a_file_and_volume_exhaust_the_same_two_slots.
Print Assumptions release_returns_one_slot.
