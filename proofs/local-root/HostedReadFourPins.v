(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* The low three bits of the process-local generation word distinguish
   occupancy from generation identity. The CAS and Linux custody protocol
   are premises, not modeled here. *)
Definition shared (limit pins : nat) : option nat :=
  if pins <? limit then Some (S pins) else None.
Definition exclusive (pins : nat) : option nat :=
  if pins =? 0 then Some 7 else None.
Definition checkpoint (pins : nat) : bool := pins =? 0.

Theorem no_fifth_shared_pin : shared 4 4 = None.
Proof. reflexivity. Qed.

Theorem grant_is_bounded_and_not_exclusive : forall limit pins next,
  limit <= 4 -> shared limit pins = Some next -> next <= limit /\ next <> 7.
Proof.
  intros limit pins next bounded grant. unfold shared in grant.
  destruct (pins <? limit) eqn:capacity; inversion grant; subst.
  apply Nat.ltb_lt in capacity. lia.
Qed.

Theorem exclusive_blocks_both_shared_classes :
  shared 2 7 = None /\ shared 4 7 = None.
Proof. split; reflexivity. Qed.

Theorem live_pins_block_reuse : forall pins,
  pins <> 0 -> checkpoint pins = false /\ exclusive pins = None.
Proof. intros pins live; apply Nat.eqb_neq in live; unfold checkpoint, exclusive; now rewrite live. Qed.

Print Assumptions no_fifth_shared_pin.
Print Assumptions grant_is_bounded_and_not_exclusive.
Print Assumptions exclusive_blocks_both_shared_classes.
Print Assumptions live_pins_block_reuse.
