(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.
Require Import HostExecutorLaneBudget.

(* Project the disposable compact WRITE broker onto job slots and payload
   grains. This does not account for scratch, descriptors, or ownership. *)
Definition shared_write_fits (used : charge) (workers width : nat) :=
  fits (plus_charge used (Charge 1 width))
       (Charge workers (workers + 1)).

Example compact_wide_refused_in_free_worker :
  let busy_pool := Charge 2 3 in
  let idle_pool := Charge 0 0 in
  slots busy_pool < 3 /\
  fits (plus_charge idle_pool (Charge 1 2)) (Charge 2 3) = true /\
  shared_write_fits busy_pool 3 2 = false /\
  shared_write_fits busy_pool 3 1 = true.
Proof. repeat split; compute; auto with arith. Qed.

Theorem one_free_worker_does_not_cover_wide_at_payload_ceiling workers :
  0 < workers ->
  let used := Charge (workers - 1) workers in
  slots used < workers /\
  shared_write_fits used workers 2 = false /\
  shared_write_fits used workers 1 = true.
Proof.
  intro Positive. cbn [slots]. split; [lia |]. split.
  - destruct (shared_write_fits (Charge (workers - 1) workers) workers 2) eqn:E;
      [|reflexivity].
    unfold shared_write_fits in E. apply fits_within in E.
    unfold within in E. cbn in E. lia.
  - unfold shared_write_fits. apply fits_within. unfold within.
    cbn [plus_charge slots bytes]. lia.
Qed.

(* A reservation promises room for a maximum-width request in each slot.
   These are logical charges in any one resource dimension. The same test
   must hold for all dimensions before the receiver admits real work. *)
Definition backs_next (used cap : charge) maximum :=
  slots used < slots cap /\
  bytes used <= slots used * maximum /\
  slots cap * maximum <= bytes cap.

Theorem full_width_request_fits used cap maximum width :
  backs_next used cap maximum -> width <= maximum ->
  fits (plus_charge used (Charge 1 width)) cap = true.
Proof.
  intros [Slots [Used Capacity]] Width. apply fits_within.
  unfold within. cbn [plus_charge slots bytes]. split; [lia | nia].
Qed.

Theorem peer_reservation_funds_wide_admission used caps host maximum width :
  valid used caps -> within (total caps) host ->
  backs_next (second used) (second caps) maximum -> width <= maximum ->
  exists next,
    reserve used caps Second width = Some next /\
    first next = first used /\ control next = control used /\
    within (total next) host.
Proof.
  intros Valid Funded Room Width.
  pose proof (full_width_request_fits _ _ _ _ Room Width) as Fits.
  unfold reserve. cbn [row]. rewrite Fits. eexists.
  split; [reflexivity |]. split; [reflexivity |]. split; [reflexivity |].
  apply backed_reservations_bound_host_usage with (cap := caps); [|exact Funded].
  pose proof (submission_preserves_limits used caps Second width Valid) as Bound.
  unfold submit, reserve in Bound. cbn [row] in Bound. now rewrite Fits in Bound.
Qed.

(* The small protected profile is two A jobs of widths 1/2, plus one
   two-grain B job. The current compact inode geometry limits A to three
   grains. Without that geometry, two wide A jobs need four grains. *)
Example compact_profile_needs_five_grains :
  within (plus_charge (Charge 2 3) (Charge 1 2)) (Charge 3 5) /\
  ~ within (plus_charge (Charge 2 3) (Charge 1 2)) (Charge 3 4).
Proof. unfold within; cbn; lia. Qed.

Example general_pair_profile_needs_six_grains :
  within (plus_charge (Charge 2 4) (Charge 1 2)) (Charge 3 6) /\
  ~ within (plus_charge (Charge 2 4) (Charge 1 2)) (Charge 3 5).
Proof. unfold within; cbn; lia. Qed.

Print Assumptions compact_wide_refused_in_free_worker.
Print Assumptions one_free_worker_does_not_cover_wide_at_payload_ceiling.
Print Assumptions full_width_request_fits.
Print Assumptions peer_reservation_funds_wide_admission.
Print Assumptions compact_profile_needs_five_grains.
Print Assumptions general_pair_profile_needs_six_grains.
