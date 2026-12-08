(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* Index the final chunk, not the chunk count. A level-zero node covers
   indices 0..255. Each parent covers 256 times its child's index space. *)
Definition radix := 256.
Fixpoint width level :=
  match level with 0 => radix | S child => radix * width child end.
Fixpoint level_for (fuel last : nat) : nat :=
  match fuel with
  | 0 => 0
  | S remaining => if last <? radix then 0 else S (level_for remaining (last / radix))
  end.

Lemma width_positive level : 0 < width level.
Proof. induction level; cbn [width]; unfold radix in *; lia. Qed.

Theorem canonical_depth_covers_last fuel last :
  last < width fuel -> last < width (level_for fuel last).
Proof.
  revert last; induction fuel; intros last H; cbn [level_for]; [exact H|].
  destruct (last <? radix) eqn:E; [now apply Nat.ltb_lt in E|].
  cbn [width] in *.
  assert (Q : last / radix < width fuel).
  { apply Nat.div_lt_upper_bound; [unfold radix; lia|exact H]. }
  specialize (IHfuel _ Q).
  pose proof (Nat.div_mod last radix ltac:(unfold radix; lia)).
  pose proof (Nat.mod_upper_bound last radix ltac:(unfold radix; lia)).
  unfold radix in *; lia.
Qed.

Theorem below_canonical_depth_cannot_address_last fuel last level :
  level < level_for fuel last -> width level <= last.
Proof.
  revert last level; induction fuel; intros last [|level] H; cbn [level_for] in H; try lia;
    destruct (last <? radix) eqn:E; try lia.
  - now apply Nat.ltb_ge in E.
  - assert (L : level < level_for fuel (last / radix)) by lia.
    specialize (IHfuel _ _ L). cbn [width].
    pose proof (Nat.div_mod last radix ltac:(unfold radix; lia)).
    unfold radix in *; lia.
Qed.

(* Adding a parent with only child zero keeps every existing lookup's
   suffix. Shrink first removes high chunks, then can remove that parent. *)
Theorem zero_parent_round_trip child index :
  index < width child -> index / width child = 0 /\ index mod width child = index.
Proof. intros H. split; [apply Nat.div_small|apply Nat.mod_small]; exact H. Qed.

Print Assumptions canonical_depth_covers_last.
Print Assumptions below_canonical_depth_cannot_address_last.
Print Assumptions zero_parent_round_trip.
