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
