(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.

(* A child slot identifies one half-open interval within the parent. The
   caller authenticates the parent, including both its route and its slots. *)
Definition in_child base width slot key :=
  base + slot * width <= key < base + S slot * width.

Theorem only_one_child_owns_a_key base width a b key :
  in_child base width a key -> in_child base width b key -> a = b.
Proof.
  unfold in_child; intros A B.
  destruct (Nat.lt_trichotomy a b) as [L | [E | L]]; [|exact E|];
    [pose proof (Nat.mul_le_mono_r (S a) b width ltac:(lia))|
     pose proof (Nat.mul_le_mono_r (S b) a width ltac:(lia))]; lia.
Qed.

Definition rewrite_slot {A} (children : nat -> A) slot replacement :=
  fun i => if Nat.eqb i slot then replacement else children i.

Theorem a_changed_slot_keeps_other_references A (children : nat -> A) slot replacement i :
  i <> slot -> rewrite_slot children slot replacement i = children i.
Proof. unfold rewrite_slot; intro H; apply Nat.eqb_neq in H; now rewrite H. Qed.

(* The detached reader admits only the price of the next exact read. *)
Definition take_read remaining cost :=
  if cost <=? remaining then Some (remaining - cost) else None.

Theorem charge_before_read remaining cost left :
  take_read remaining cost = Some left -> cost + left = remaining.
Proof.
  unfold take_read. destruct (cost <=? remaining) eqn:E; [|discriminate].
  apply Nat.leb_le in E. intros [= <-]; lia.
Qed.

Print Assumptions only_one_child_owns_a_key.
Print Assumptions a_changed_slot_keeps_other_references.
Print Assumptions charge_before_read.
