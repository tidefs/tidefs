(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import RawCheckpointWindow RawOnlineWindow RawCheckpointPacking.
Import ListNotations.

(* Active now holds all immediate append and publication obligations. Stage
   is one authenticated workspace for the NEXT handoff, not append credit.
   [held] must include every address any still-selectable root can read,
   including stop headers and floors; size parameters are framed byte costs.
   The whole active extent is excluded from workspace, so an admitted write
   cannot spend a byte that the next handoff relies on. *)
Definition funded held active stage copied commit next reserve :=
  avoids (active :: held) stage /\
  first active + copied + commit <= limit active /\
  first stage + next <= limit stage /\
  first stage + reserve + first active + copied + commit <= limit stage + limit active.

Theorem next_handoff_does_not_spend_prior_or_newly_admitted_bytes
    held active stage copied commit next reserve write x :
  funded held active stage copied commit next reserve ->
  within write (low stage next) -> covers write x ->
  ~ exists old, In old (active :: held) /\ covers old x.
Proof.
  intros [A [_ [N _]]] W X.
  eapply unselected_pack_writes_do_not_touch_predecessor;
    [exact A | |].
  - apply (proj1 (pack_at_either_end_fits stage next N)).
  - unfold within in W. unfold covers in *. lia.
Qed.

Theorem funded_local_commit_fits held active stage copied commit next reserve :
  funded held active stage copied commit next reserve ->
  within (low active (copied + commit)) active.
Proof.
  intros [_ [L _]].
  assert (F : first active + (copied + commit) <= limit active) by lia.
  exact (proj1 (pack_at_either_end_fits active (copied + commit) F)).
Qed.

Theorem aggregate_space_cannot_pay_local_deficit held active stage copied commit next reserve :
  limit active < first active + copied + commit ->
  ~ funded held active stage copied commit next reserve.
Proof. unfold funded. lia. Qed.

Theorem unverified_spare_bytes_cannot_fund_refill held active stage copied commit next reserve :
  ~ avoids (active :: held) stage ->
  ~ funded held active stage copied commit next reserve.
Proof. unfold funded. tauto. Qed.

Theorem remaining_capacity_pays_reserve held active stage copied commit next reserve :
  funded held active stage copied commit next reserve ->
  reserve <= (limit active - (first active + copied + commit)) + (limit stage - first stage).
Proof. unfold funded. lia. Qed.

(* Witness of a safe size classification, conditional on the explicit held
   census. The active window cannot retain nine bytes beyond the append and
   commit, but the verified workspace can fund the difference. *)
Example two_ranges_can_fund_more_than_active_alone :
  funded [] {| first := 0; limit := 8 |} {| first := 10; limit := 16 |} 2 3 4 9.
Proof.
  unfold funded. split.
  - constructor.
    + unfold disjoint. right. change (8 <= 10). lia.
    + constructor.
  - cbn. lia.
Qed.

Definition admit_after_selection p old new need :=
  (need <=? selectable_credit p old new).
Theorem refused_cannot_make_unfunded_write_live old new need :
  old < need -> admit_after_selection Refused old new need = false.
Proof. unfold admit_after_selection, selectable_credit; now apply Nat.leb_gt. Qed.
Theorem uncertain_cannot_admit_new_bytes old new need :
  0 < need -> admit_after_selection Uncertain old new need = false.
Proof. unfold admit_after_selection, selectable_credit; now apply Nat.leb_gt. Qed.
Theorem verified_exact_credit_rechecks_full_claim old new prior request :
  admit_after_selection Verified old new (prior + request) = true <-> prior + request <= new.
Proof. unfold admit_after_selection, selectable_credit; apply Nat.leb_le. Qed.
