(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List Bool.Bool Lia.
Import ListNotations.

(* Absolute ordinal ranges; a child is never selected by physical adjacency.
   The space of ordinals is bounded independently by admitted byte geometry. *)
Definition radix := 32.
Definition base span q := q / span * span.
Lemma contained span q : 0 < span -> base span q <= q < base span q + span.
Proof. unfold base;intros P;pose proof (Nat.div_mod q span ltac:(lia));pose proof (Nat.mod_upper_bound q span ltac:(lia));nia. Qed.
Theorem disjoint_same_level span a b : 0 < span -> base span a <> base span b ->
 forall q, ~ (base span a <= q < base span a + span /\ base span b <= q < base span b + span).
Proof.
 unfold base;intros Pos N q [[A B] [C D]].
 destruct (Nat.lt_trichotomy (a/span) (b/span)) as [L|[E|R]].
 - assert (H:(S (a/span))*span <= (b/span)*span) by (apply Nat.mul_le_mono_r;lia).
   rewrite Nat.mul_succ_l in H;lia.
 - congruence.
 - assert (H:(S (b/span))*span <= (a/span)*span) by (apply Nat.mul_le_mono_r;lia).
   rewrite Nat.mul_succ_l in H;lia.
Qed.
Theorem unchanged_range lo hi first last q :
 (hi <= first \/ last < lo) -> lo <= q < hi -> ~ (first <= q <= last).
Proof. lia. Qed.

(* The planner marks each live page as newly staged or carried. The root is
   always new. Reserving that many map frames leaves room for data and both
   pool leaves, assuming the writer's successful stage consumes one slot. *)
Definition map_frames plan := S (length (filter (fun x : bool => x) plan)).
Lemma count_staged plan : length (filter (fun x : bool => x) plan) <= length plan.
Proof. induction plan as [|b rest IH];cbn;[lia|destruct b;cbn;lia]. Qed.
Theorem reserve_for_publication plan data remaining :
 data + map_frames plan + 2 <= remaining ->
 map_frames plan + 2 <= remaining - data.
Proof. lia. Qed.
