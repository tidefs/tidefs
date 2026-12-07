(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
(* Free is allocator capacity before charging unpublished payload. Own is the
   old charge of exactly this handle. Others is the sum of all other charges.
   Metadata and media errors are not modeled; a reservation is not a barrier. *)
Definition replace (free others own next:nat) : option nat :=
  if (next <=? own) || (others + next <=? free) then Some (others + next) else None.
Lemma admitted_growth_fits free others own next sum :
  own < next -> replace free others own next = Some sum -> sum <= free.
Proof. unfold replace. intros H. rewrite (proj2 (Nat.leb_gt _ _) H). simpl.
  destruct (others + next <=? free) eqn:E; intros K; inversion K; subst.
  now apply Nat.leb_le. Qed.
Lemma release_works_even_under_pressure free others own next :
  next <= own -> replace free others own next = Some (others + next).
Proof. unfold replace. intro H. now rewrite (proj2 (Nat.leb_le _ _) H). Qed.
Lemma finish_leaves_siblings free others own : replace free others own 0 = Some others.
Proof. rewrite release_works_even_under_pressure by lia. now rewrite Nat.add_0_r. Qed.
Lemma charge_once free others own : replace free others own own = Some (others + own).
Proof. apply release_works_even_under_pressure. lia. Qed.
Lemma refuse_overcommit free others own next :
  own < next -> free < others + next -> replace free others own next = None.
Proof. unfold replace. intros H K. rewrite (proj2 (Nat.leb_gt _ _) H).
  now rewrite (proj2 (Nat.leb_gt _ _) K). Qed.
(* A barrier may consume at most its reserved physical append footprint.
   Under that premise the opposite order of two barriers is safe, too. *)
Lemma either_barrier_order free a b actual_a actual_b :
  a + b <= free -> actual_a <= a -> actual_b <= b ->
  b <= free - actual_a /\ a <= free - actual_b.
Proof. lia. Qed.
Lemma publication_bound n data maps roots actual_data actual_maps actual_roots :
  actual_data <= n * data -> actual_maps <= n * maps -> actual_roots <= roots ->
  actual_data + actual_maps + actual_roots <= n * (data + maps) + roots.
Proof. rewrite Nat.mul_add_distr_l. lia. Qed.
