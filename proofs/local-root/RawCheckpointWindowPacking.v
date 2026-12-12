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

(* With exact retirement on an exhausted layout, a direct
   transition below the existing minimum useful Data window is not a
   reason to suppress a bounded pressure copy. The stop and reserve do
   not move. This is placement policy, not admission of a request. *)
Definition data_credit reserve stop window := window - (reserve + stop).
Definition pressure_repack retired old direct new copied reserve stop minimum copy_max :=
  retired = true /\ old <= reserve + stop /\
  0 < minimum /\ data_credit reserve stop direct < minimum /\
  minimum <= data_credit reserve stop new /\ copied <= copy_max.

Theorem pressure_repack_restores_credit retired old direct new copied reserve stop minimum copy_max :
  pressure_repack retired old direct new copied reserve stop minimum copy_max ->
  data_credit reserve stop old = 0 /\ reserve + stop + minimum <= new /\
  direct < new /\ old < new /\ copied <= copy_max.
Proof. unfold pressure_repack, data_credit. lia. Qed.

Theorem pressure_repack_refuses_useful_direct retired old direct new copied reserve stop minimum copy_max :
  minimum <= data_credit reserve stop direct ->
  ~ pressure_repack retired old direct new copied reserve stop minimum copy_max.
Proof. unfold pressure_repack. lia. Qed.

Theorem pressure_repack_requires_retirement retired old direct new copied reserve stop minimum copy_max :
  pressure_repack retired old direct new copied reserve stop minimum copy_max ->
  retired = true.
Proof. unfold pressure_repack. tauto. Qed.

Print Assumptions pressure_repack_restores_credit.
Print Assumptions pressure_repack_refuses_useful_direct.
Print Assumptions pressure_repack_requires_retirement.

(* Each copied frame can instead have its own staging interval. Moving a
   bridge needs the exact same lifetime rule, regardless of how its copies
   are packed. The model assumes Rust's measured interval facts and the
   selected predecessor's protection set; it does not verify the I/O. *)
Definition scattered_stage held target stages destinations :=
  Forall (avoids held) stages /\
  Forall (fun dst => disjoint target dst /\
    exists stage, In stage stages /\ within dst stage) destinations.

Theorem scattered_stage_preserves_predecessor_and_successor held target stages destinations dst x :
  scattered_stage held target stages destinations -> In dst destinations -> covers dst x ->
  disjoint target dst /\ ~ exists old, In old held /\ covers old x.
Proof.
  intros [Stages Dests] I Hit. apply Forall_forall with (x:=dst) in Dests; [|exact I].
  destruct Dests as [D [s [InStage W]]]. split; [exact D|].
  apply Forall_forall with (x:=s) in Stages; [|exact InStage].
  eapply reserve_preserves_predecessor; [exact Stages|].
  unfold within in W. unfold covers in *. lia.
Qed.

Theorem activation_scatter_keeps_exact_floor_and_strict_growth old new direct floor :
  direct < floor -> floor <= new -> old < new ->
  direct < new /\ floor <= new /\ old < new.
Proof. lia. Qed.
Print Assumptions scattered_stage_preserves_predecessor_and_successor.
Print Assumptions activation_scatter_keeps_exact_floor_and_strict_growth.

(* The small descriptor-only lane need not be large enough for a copy.
   Consuming it instead of a copy lane keeps the complete frame payable.
   The existing scattered-stage theorem protects both physical addresses. *)
Definition descriptor_fallback {A : Type} (large small : option A) :=
  match large with Some plan => Some plan | None => small end.

Theorem descriptor_fallback_keeps_a_working_plan {A} (p : A) small :
  descriptor_fallback (Some p) small = Some p.
Proof. reflexivity. Qed.

Theorem descriptor_only_lane_avoids_a_missed_whole_frame small large control frame :
  0 < control -> control <= small -> small < frame -> frame <= large ->
  large - control < frame ->
  control <= small /\ frame <= large /\
  ~ (control <= large /\ (frame <= large - control \/ frame <= small)).
Proof. lia. Qed.

Print Assumptions descriptor_fallback_keeps_a_working_plan.
Print Assumptions descriptor_only_lane_avoids_a_missed_whole_frame.
