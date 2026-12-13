(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.
Require Import MixedMirrorTail.

(* The mirror pair joins both workers before returning. Their observed
   intervals may overlap. Only count their wall union inside the joined
   phase, not the sum of both worker elapsed times. Sort by entry first. *)
Definition pair_wall cut a b c d :=
  if b <? c then after cut a b + after cut c d
  else after cut a (Nat.max b d).

Theorem overlapping_pair_counts_intersection_once cut a b c d :
  a <= c -> c <= b -> c <= d ->
  pair_wall cut a b c d + after cut c (Nat.min b d) =
  after cut a b + after cut c d.
Proof.
  intros A B C. unfold pair_wall, after.
  rewrite (proj2 (Nat.ltb_ge b c) B).
  lia.
Qed.

Theorem joined_pair_fits_owner_frame cut lo hi a b c d :
  lo <= a -> a <= b -> a <= c -> c <= d -> b <= hi -> d <= hi ->
  pair_wall cut a b c d <= after cut lo hi.
Proof.
  intros. unfold pair_wall, after.
  destruct (b <? c) eqn:E; [apply Nat.ltb_lt in E | apply Nat.ltb_ge in E]; lia.
Qed.

Theorem joined_wall_and_unattributed_wall_are_exact cut lo hi a b c d :
  lo <= a -> a <= b -> a <= c -> c <= d -> b <= hi -> d <= hi ->
  let covered := pair_wall cut a b c d in
  covered + (after cut lo hi - covered) = after cut lo hi.
Proof. intros. pose proof (joined_pair_fits_owner_frame cut lo hi a b c d ltac:(assumption) ltac:(assumption) ltac:(assumption) ltac:(assumption) ltac:(assumption) ltac:(assumption)). lia. Qed.

Print Assumptions overlapping_pair_counts_intersection_once.
Print Assumptions joined_pair_fits_owner_frame.
Print Assumptions joined_wall_and_unattributed_wall_are_exact.
