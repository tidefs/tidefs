(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool Lia.

(* The same requested, uncovered spans can be assembled by two different
   consumers. Legacy pinned plans have a smaller budget and require their
   historical base shape; hosted delivery has independently funded space. *)
Inductive consumer := ImmutablePlan | Hosted.
Definition span_budget c := match c with ImmutablePlan => 16 | Hosted => 256 end.
Definition admit c (shape : bool) rows :=
  (0 <? rows) && (rows <=? span_budget c) &&
  match c with ImmutablePlan => shape | Hosted => true end.

Definition read_base requested overwritten := requested && negb overwritten.

Theorem immutable_plan_keeps_its_shape_and_budget shape rows :
  admit ImmutablePlan shape rows = true -> shape = true /\ rows <= 16.
Proof.
  unfold admit. simpl. intro H.
  apply andb_true_iff in H as [H Hshape].
  apply andb_true_iff in H as [_ Hrows].
  split; [exact Hshape|now apply Nat.leb_le in Hrows].
Qed.
Theorem larger_hosted_envelope_does_not_expand_immutable_plan :
  admit Hosted false 256 = true /\ admit ImmutablePlan true 256 = false.
Proof. split; reflexivity. Qed.
Theorem overwritten_base_is_not_a_source requested : read_base requested true = false.
Proof. destruct requested; reflexivity. Qed.

Print Assumptions immutable_plan_keeps_its_shape_and_budget.
Print Assumptions larger_hosted_envelope_does_not_expand_immutable_plan.
Print Assumptions overwritten_base_is_not_a_source.
