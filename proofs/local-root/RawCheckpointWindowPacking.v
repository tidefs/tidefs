(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import RawCheckpointWindow RawCheckpointPacking.
Import ListNotations.

(* A candidate relocates every retained record intersecting its target. A
   fixed address is never eligible for this plan. Both the packed copies
   and the inventory lie in one verified predecessor-free staging range. *)
Definition planned r target pack :=
  if ((limit r <=? first target) || (limit target <=? first r))%bool
  then r else pack.

Lemma planned_record_stays_outside_window r target pack :
  disjoint target pack -> disjoint target (planned r target pack).
Proof.
  intros D. unfold planned. destruct (Nat.leb_spec (limit r) (first target)); simpl.
  - now right.
  - destruct (Nat.leb_spec (limit target) (first r)); simpl; [now left | exact D].
Qed.

Theorem complete_relocation_exposes_target records target pack :
  disjoint target pack -> avoids (map (fun r => planned r target pack) records) target.
Proof.
  intros D. apply Forall_forall. intros r I. apply in_map_iff in I.
  destruct I as [src [<- _]]. now apply planned_record_stays_outside_window.
Qed.

Theorem stationary_records_do_not_move r target pack :
  disjoint target r -> planned r target pack = r.
Proof.
  unfold disjoint, planned. intros H.
  destruct (Nat.leb_spec (limit r) (first target)); simpl; [reflexivity|].
  destruct (Nat.leb_spec (limit target) (first r)); simpl; [reflexivity|].
  destruct H; lia.
Qed.

Theorem any_copy_or_metadata_in_pack_preserves_old held staging pack dest x :
  avoids held staging -> within pack staging -> within dest pack -> covers dest x ->
  ~ exists old, In old held /\ covers old x.
Proof.
  intros A B C D. eapply unselected_pack_writes_do_not_touch_predecessor;
    [exact A | exact B|]. unfold within in C. unfold covers in *. lia.
Qed.

(* An online relocation must earn its copy cost in writable bytes. A
   bounded idle repack may charge zero, but still must strictly grow credit.
   Charging the terminator equally to both windows cancels it out. *)
Definition justified old new copied floor ratio :=
  floor <= new /\ old + ratio * copied < new.

Theorem chosen_relocation_improves_credit old new copied floor ratio :
  justified old new copied floor ratio ->
  floor <= new /\ old < new /\ ratio * copied < new - old.
Proof. unfold justified; lia. Qed.

(* With exact retirement on the initial exhausted layout, a direct
   transition below the existing minimum useful Data window is not a
   reason to suppress a bounded pressure copy. The stop and reserve do
   not move. This is placement policy, not admission of a request. *)
Definition data_credit reserve stop window := window - (reserve + stop).
Definition pressure_repack initial retired old direct new copied reserve stop minimum copy_max :=
  initial = true /\ retired = true /\ old <= reserve + stop /\
  0 < minimum /\ data_credit reserve stop direct < minimum /\
  minimum <= data_credit reserve stop new /\ copied <= copy_max.

Theorem pressure_repack_restores_credit initial retired old direct new copied reserve stop minimum copy_max :
  pressure_repack initial retired old direct new copied reserve stop minimum copy_max ->
  data_credit reserve stop old = 0 /\ reserve + stop + minimum <= new /\
  direct < new /\ old < new /\ copied <= copy_max.
Proof. unfold pressure_repack, data_credit. lia. Qed.

Theorem pressure_repack_refuses_useful_direct initial retired old direct new copied reserve stop minimum copy_max :
  minimum <= data_credit reserve stop direct ->
  ~ pressure_repack initial retired old direct new copied reserve stop minimum copy_max.
Proof. unfold pressure_repack. lia. Qed.

Theorem pressure_repack_is_initial_and_requires_retirement initial retired old direct new copied reserve stop minimum copy_max :
  pressure_repack initial retired old direct new copied reserve stop minimum copy_max ->
  initial = true /\ retired = true.
Proof. unfold pressure_repack. tauto. Qed.

Print Assumptions pressure_repack_restores_credit.
Print Assumptions pressure_repack_refuses_useful_direct.
Print Assumptions pressure_repack_is_initial_and_requires_retirement.
