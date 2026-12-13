(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List.
Import ListNotations.

(* Matching the heads of two sorted unique key streams yields one cell per
   union key. Neither input can have a second row for that key. *)
Inductive Cell := Current (w : nat) | Protected (w : nat) | Both (a b : nat).
Definition weight (c : Cell) :=
  match c with Current w | Protected w => w | Both a b => Nat.max a b end.
Definition add_cell (sum : nat) (c : Cell) :=
  match c with Current w | Protected w => sum + w | Both a b => sum + Nat.max a b end.

Theorem scan_equals_materialized_union cells initial :
  fold_left add_cell cells initial = fold_left Nat.add (map weight cells) initial.
Proof. revert initial. induction cells as [|c rest IH]; intros initial; cbn; auto.
  rewrite IH. now destruct c.
Qed.

Theorem duplicate_key_counts_the_larger_width a b :
  (a <= b -> weight (Both a b) = b) /\ (b <= a -> weight (Both a b) = a).
Proof. cbn. split; [apply Nat.max_r | apply Nat.max_l]. Qed.

Print Assumptions scan_equals_materialized_union.
Print Assumptions duplicate_key_counts_the_larger_width.
