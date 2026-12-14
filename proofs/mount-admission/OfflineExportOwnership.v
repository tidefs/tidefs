(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* One Pool. Directory-lock held over import-lock record inspection and
   replacement. Live means the recorded process is still alive; its token is
   retained from admission through carrier close or offline operation. Models cooperating runtimes
   in one lock namespace, not identity across Linux PID namespaces or hosts. *)
Inductive owner := Free | Stale | Mounted | OfflineAdmin.
Inductive action := AdmitMount | AdmitOfflineAdmin | CloseMount | FinishOfflineAdmin.
Inductive transition : owner -> action -> owner -> Prop :=
| MountFree : transition Free AdmitMount Mounted
| MountStale : transition Stale AdmitMount Mounted
| AdminFree : transition Free AdmitOfflineAdmin OfflineAdmin
| AdminStale : transition Stale AdmitOfflineAdmin OfflineAdmin
| CloseCarrier : transition Mounted CloseMount Free
| AdminRelease : transition OfflineAdmin FinishOfflineAdmin Free.

Theorem no_offline_export_of_live_mount : forall a q,
  transition Mounted a q -> a = CloseMount /\ q = Free.
Proof. intros a q H; inversion H; auto. Qed.
Theorem offline_export_excludes_import : forall a q,
  transition OfflineAdmin a q -> a = FinishOfflineAdmin /\ q = Free.
Proof. intros a q H; inversion H; auto. Qed.
Theorem stale_record_is_not_live_authority :
  transition Stale AdmitOfflineAdmin OfflineAdmin.
Proof. constructor. Qed.

(* Diagnostic admission uses the same directory lock, but can only publish
   into an empty slot. It never acquires the right to remove a predecessor. *)
Definition diagnostic_admission (existing : option owner) : option owner :=
  match existing with None => Some OfflineAdmin | Some _ => None end.

Theorem diagnostic_admission_requires_vacant_record existing acquired :
  diagnostic_admission existing = Some acquired ->
  existing = None /\ acquired = OfflineAdmin.
Proof. destruct existing; simpl; try discriminate. now intros [= <-]. Qed.

Print Assumptions diagnostic_admission_requires_vacant_record.
Print Assumptions no_offline_export_of_live_mount.
Print Assumptions offline_export_excludes_import.
Print Assumptions stale_record_is_not_live_authority.

(* Snapshot export has no live-owner command. Legacy --store selects an
   offline member outside the imported-Pool runtime tree. Other paths must
   still pass the ordinary exported-member and claim checks. *)
Definition admits_legacy_snapshot_export (runtime_path exported_member : bool) :=
  negb runtime_path && exported_member.

Theorem legacy_snapshot_export_refuses_runtime_state exported_member :
  admits_legacy_snapshot_export true exported_member = false.
Proof. reflexivity. Qed.

Print Assumptions legacy_snapshot_export_refuses_runtime_state.

(* Explicit offline export requires every input and every member declared
   by the held labels, with supported features and usable layout records on
   every selected copy. The name on every held copy must still match the
   operator's request, and every opened backing must cover its selected
   label's declared capacity. A present layout must contain the selected
   label's nonempty committed-root extent. An absent optional layout is usable. *)
Definition admits_offline_export (claim : owner) (supplied admitted declared : nat)
    (supported layout_valid name_matches capacity_fits : bool) :=
  match claim with
  | OfflineAdmin => Nat.eqb supplied admitted && Nat.eqb declared admitted &&
      supported && layout_valid && name_matches && capacity_fits
  | _ => false
  end.

Theorem offline_export_refuses_an_unused_input claim supplied admitted declared supported layout_valid name_matches capacity_fits :
  admitted < supplied -> admits_offline_export claim supplied admitted declared supported layout_valid name_matches capacity_fits = false.
Proof.
  intro H. assert (supplied <> admitted) as Different by
    (intros ->; now apply Nat.lt_irrefl in H).
  apply Nat.eqb_neq in Different. now destruct claim; simpl; try rewrite Different.
Qed.

Theorem offline_export_refuses_a_missing_member claim supplied admitted declared supported layout_valid name_matches capacity_fits :
  admitted < declared -> admits_offline_export claim supplied admitted declared supported layout_valid name_matches capacity_fits = false.
Proof.
  intro H. assert (declared <> admitted) as Different by
    (intros ->; now apply Nat.lt_irrefl in H).
  apply Nat.eqb_neq in Different. destruct claim; simpl; try reflexivity.
  now rewrite Different, andb_false_r.
Qed.

Theorem offline_export_refuses_unsupported_features claim supplied admitted declared layout_valid name_matches capacity_fits :
  admits_offline_export claim supplied admitted declared false layout_valid name_matches capacity_fits = false.
Proof. destruct claim; simpl; try reflexivity; now rewrite andb_false_r. Qed.

Theorem offline_export_refuses_invalid_layout claim supplied admitted declared supported name_matches capacity_fits :
  admits_offline_export claim supplied admitted declared supported false name_matches capacity_fits = false.
Proof. destruct claim; simpl; try reflexivity; now rewrite andb_false_r. Qed.

Definition export_layout_usable present layout_valid root_in_system :=
  negb present || (layout_valid && root_in_system).

Theorem offline_export_refuses_root_outside_system
    claim supplied admitted declared supported layout_valid name_matches capacity_fits :
  admits_offline_export claim supplied admitted declared supported
    (export_layout_usable true layout_valid false) name_matches capacity_fits = false.
Proof. unfold export_layout_usable; simpl. rewrite andb_false_r.
  apply offline_export_refuses_invalid_layout. Qed.

Theorem offline_export_refuses_changed_name claim supplied admitted declared supported layout_valid capacity_fits :
  admits_offline_export claim supplied admitted declared supported layout_valid false capacity_fits = false.
Proof. destruct claim; simpl; try reflexivity; now rewrite andb_false_r. Qed.

Theorem offline_export_refuses_shortened_member claim supplied admitted declared supported layout_valid name_matches :
  admits_offline_export claim supplied admitted declared supported layout_valid name_matches false = false.
Proof. destruct claim; simpl; try reflexivity; apply andb_false_r. Qed.

Print Assumptions offline_export_refuses_a_missing_member.
Print Assumptions offline_export_refuses_unsupported_features.
Print Assumptions offline_export_refuses_invalid_layout.
Print Assumptions offline_export_refuses_root_outside_system.
Print Assumptions offline_export_refuses_changed_name.
Print Assumptions offline_export_refuses_shortened_member.

(* The launcher may route explicit export only if discovery selected every
   supplied path and the member ranges are disjoint. Force does not affect
   this decision. Offline export checks the held roster separately. *)
Definition route_explicit_export (claim : owner) (supplied selected : nat)
    (disjoint : bool) :=
  match claim with Mounted => Nat.eqb supplied selected && disjoint | _ => false end.

Theorem live_export_refuses_an_unused_input claim supplied selected disjoint :
  selected < supplied -> route_explicit_export claim supplied selected disjoint = false.
Proof.
  intro H. assert (supplied <> selected) as Different by
    (intros ->; now apply Nat.lt_irrefl in H).
  apply Nat.eqb_neq in Different. now destruct claim; simpl; try rewrite Different.
Qed.

Theorem live_export_refuses_overlapping_ranges claim supplied selected :
  route_explicit_export claim supplied selected false = false.
Proof. destruct claim; simpl; try reflexivity; apply andb_false_r. Qed.

Print Assumptions live_export_refuses_an_unused_input.
Print Assumptions live_export_refuses_overlapping_ranges.

(* Offline catalog inspection borrows authority only for an exported Pool.
   A live owner is routed separately and never observed by reopening members. *)
Section CatalogInspection.
  Variable catalog : Type.
  Definition inspect_catalog (claim : owner) (exported exact : bool) (selected : catalog) :=
    match claim with
    | OfflineAdmin => if andb exported exact then Some selected else None
    | _ => None
    end.

  Theorem catalog_inspection_requires_exported_exact_claim claim exported exact selected result :
    inspect_catalog claim exported exact selected = Some result ->
    claim = OfflineAdmin /\ exported = true /\ exact = true /\ result = selected.
  Proof.
    destruct claim, exported, exact; simpl; try discriminate.
    intros H; inversion H; auto.
  Qed.

  Theorem catalog_inspection_refuses_unused_input claim exported supplied admitted selected :
    admitted < supplied ->
    inspect_catalog claim exported (Nat.eqb supplied admitted) selected = None.
  Proof.
    intro H. assert (supplied <> admitted) by (intros ->; now apply Nat.lt_irrefl in H).
    apply Nat.eqb_neq in H0. rewrite H0. destruct claim, exported; reflexivity.
  Qed.
End CatalogInspection.

Print Assumptions catalog_inspection_refuses_unused_input.

(* Label discovery does not authorize an offline status result. Present
   members must be disjoint and cover their declared capacity. Missing
   members still report degraded health. *)
Inductive status_health := Online | Degraded.
Definition offline_status (claim : owner) (exported exact disjoint capacity_fits missing : bool) :=
  if disjoint && capacity_fits then inspect_catalog status_health claim exported exact
    (if missing then Degraded else Online)
  else None.

Theorem overlapping_members_refuse_offline_status claim exported exact capacity_fits missing :
  offline_status claim exported exact false capacity_fits missing = None.
Proof. reflexivity. Qed.

Theorem short_member_refuses_offline_status claim exported exact disjoint missing :
  offline_status claim exported exact disjoint false missing = None.
Proof. unfold offline_status. now rewrite andb_false_r. Qed.

Theorem admitted_missing_members_are_degraded :
  offline_status OfflineAdmin true true true true true = Some Degraded.
Proof. reflexivity. Qed.

(* Strict consumers require release before using an inspection value.
   Report inspection and release failures independently. *)
Definition finish_read_only_inspection {fact failure : Type}
    (inspected : fact + failure) (release_error : option failure) :
    fact + (option failure * option failure) :=
  match inspected, release_error with
  | inl value, None => inl value
  | inl _, Some release => inr (None, Some release)
  | inr problem, release => inr (Some problem, release)
  end.

Theorem failed_inspection_and_release_report_both_without_facts
    {fact failure : Type} (problem release : failure) :
  @finish_read_only_inspection fact failure (inr problem) (Some release) =
  inr (Some problem, Some release).
Proof. reflexivity. Qed.

Print Assumptions failed_inspection_and_release_report_both_without_facts.

(* An offline extraction hands its private stage to the publisher only
   after this gate returns it. A release error discards even a complete stage. *)
Theorem failed_release_withholds_successful_inspection
    {fact failure : Type} (value : fact) (release : failure) :
  finish_read_only_inspection (inl value) (Some release) =
  inr (None, Some release).
Proof. reflexivity. Qed.

Print Assumptions failed_release_withholds_successful_inspection.

(* A scrub can report completed evidence without conferring custody or
   reporting overall success. Incomplete scans still report only errors. *)
Definition finish_scrub_inspection {fact failure : Type}
    (inspected : fact + failure) (release_error : option failure) :=
  match inspected with
  | inl value => (Some value, None, release_error)
  | inr problem => (None, Some problem, release_error)
  end.

Definition scrub_inspection_pass {fact failure : Type}
    (result : option fact * option failure * option failure) :=
  match result with (Some _, None, None) => true | _ => false end.

Theorem failed_release_preserves_completed_scrub_evidence
    {fact failure : Type} (value : fact) (release : failure) :
  let report := finish_scrub_inspection (inl value) (Some release) in
  report = (Some value, None, Some release) /\ scrub_inspection_pass report = false.
Proof. split; reflexivity. Qed.

Print Assumptions failed_release_preserves_completed_scrub_evidence.

(* A reachable owner answers for the discovered Pool. It cannot authorize
   unused inputs, overlapping ranges, or backing shorter than declared. *)
Definition live_inspection_admitted supplied selected reachable disjoint capacity_fits :=
  Nat.eqb supplied selected && reachable && disjoint && capacity_fits.

Theorem live_inspection_refuses_unused_input supplied selected reachable disjoint capacity_fits :
  selected < supplied -> live_inspection_admitted supplied selected reachable disjoint capacity_fits = false.
Proof.
  intro H. assert (supplied <> selected) as Different by
    (intros ->; now apply Nat.lt_irrefl in H).
  apply Nat.eqb_neq in Different. now unfold live_inspection_admitted; rewrite Different.
Qed.

Theorem live_inspection_refuses_overlapping_ranges supplied selected reachable capacity_fits :
  live_inspection_admitted supplied selected reachable false capacity_fits = false.
Proof. unfold live_inspection_admitted. now rewrite andb_false_r. Qed.

Theorem live_inspection_refuses_short_members supplied selected reachable disjoint :
  live_inspection_admitted supplied selected reachable disjoint false = false.
Proof. unfold live_inspection_admitted; apply andb_false_r. Qed.

Print Assumptions live_inspection_refuses_unused_input.
Print Assumptions live_inspection_refuses_overlapping_ranges.
Print Assumptions live_inspection_refuses_short_members.

(* Forwarding export can stop a mounted owner. Its reachability does not
   waive feature or layout validation on the paths in the request. *)
Definition live_export_admitted supplied selected reachable disjoint capacity_fits supported layout_valid :=
  live_inspection_admitted supplied selected reachable disjoint capacity_fits && supported && layout_valid.

Theorem live_export_requires_selected_features_and_layouts
    supplied selected reachable disjoint capacity_fits supported layout_valid :
  live_export_admitted supplied selected reachable disjoint capacity_fits supported layout_valid = true ->
  supported = true /\ layout_valid = true.
Proof.
  unfold live_export_admitted. rewrite !andb_true_iff. intros [[_ H] L]; auto.
Qed.

Theorem live_export_refuses_short_members supplied selected reachable disjoint supported layout_valid :
  live_export_admitted supplied selected reachable disjoint false supported layout_valid = false.
Proof. unfold live_export_admitted. now rewrite live_inspection_refuses_short_members. Qed.

Print Assumptions live_export_requires_selected_features_and_layouts.
Print Assumptions live_export_refuses_short_members.

(* Count selected and opened members, not every path passed by the caller.
   A blank device cannot contribute to this count. *)
Definition admits_offline_store (opened : nat) (complete_singleton : bool) :=
  match opened with
  | 0 => false
  | 1 => complete_singleton
  | _ => true
  end.

Theorem one_opened_member_requires_complete_singleton complete :
  admits_offline_store 1 complete = true -> complete = true.
Proof. simpl; auto. Qed.

(* Discovery can fail before supplying a Pool identity. A failure report
   never carries health or verification evidence. *)
Section DiscoveryReport.
  Context {Identity Evidence : Type}.
  Definition inspect_devices (found : option Identity)
      (inspect : Identity -> Identity * option Evidence) :=
    match found with
    | Some id => let '(id, report) := inspect id in (Some id, report)
    | None => (None, None)
    end.

  Theorem failed_discovery_has_no_identity_or_evidence inspect :
    inspect_devices None inspect = (None, None).
  Proof. reflexivity. Qed.
End DiscoveryReport.

(* Fenced, synchronous offline work can relinquish its exact local claim
   after I/O stops, without turning uncertain member labels into an export. *)
Inductive recovery_label_state := StillExported | ActiveOrUncertain.
Definition release_offline_recovery (claim : owner) (stopped exact ordinary : bool)
    (labels : recovery_label_state) :=
  match claim with
  | OfflineAdmin =>
      if andb stopped (andb exact ordinary) then Some (Free, labels) else None
  | _ => None
  end.

Theorem recovery_release_requires_stopped_exact_ordinary_owner
    claim stopped exact ordinary labels result :
  release_offline_recovery claim stopped exact ordinary labels = Some result ->
  claim = OfflineAdmin /\ stopped = true /\ exact = true /\ ordinary = true /\
  result = (Free, labels).
Proof.
  destruct claim, stopped, exact, ordinary; simpl; try discriminate.
  intros H; inversion H; repeat split; reflexivity.
Qed.

Theorem recovery_release_leaves_uncertain_labels_active :
  release_offline_recovery OfflineAdmin true true true ActiveOrUncertain =
  Some (Free, ActiveOrUncertain).
Proof. reflexivity. Qed.

(* Final label export and exact claim release are separate outcomes. Local
   custody can end on a label failure without certifying a clean export. *)
Definition finish_offline_export (claim : owner) (stopped exact ordinary : bool)
    (labels_verified claim_removed : bool) :=
  match release_offline_recovery claim stopped exact ordinary ActiveOrUncertain with
  | Some (next, _) => Some (if claim_removed then next else claim,
                             andb labels_verified claim_removed)
  | None => None
  end.

Theorem failed_label_export_can_release_but_never_certifies_export :
  finish_offline_export OfflineAdmin true true true false true = Some (Free, false).
Proof. reflexivity. Qed.

(* Label failures include any unconfirmed rollback. A refusal can report
   that evidence and the failed claim removal without certifying export. *)
Definition offline_export_failures {failure : Type}
    (label_failure release_failure : option failure) :=
  (label_failure, release_failure,
   match label_failure, release_failure with None, None => true | _, _ => false end).

Theorem failed_label_export_and_release_keep_both_failures {failure : Type}
    (labels release : failure) :
  offline_export_failures (Some labels) (Some release) =
  (Some labels, Some release, false).
Proof. reflexivity. Qed.

Print Assumptions failed_label_export_and_release_keep_both_failures.

(* Report verified labels without claiming a completed export when removal
   of the local claim failed. Skipping label publication is not verification. *)
Definition verified_labels_with_retained_claim (labels_verified claim_removed : bool) :=
  andb labels_verified (negb claim_removed).

Theorem reports_verified_labels_with_retained_claim_only_after_verification
    labels_verified claim_removed :
  verified_labels_with_retained_claim labels_verified claim_removed = true <->
  labels_verified = true /\ claim_removed = false.
Proof. destruct labels_verified, claim_removed; simpl; intuition discriminate. Qed.

Print Assumptions reports_verified_labels_with_retained_claim_only_after_verification.

(* Separate the acknowledged mutation, verified labels, and clean export. *)
Definition offline_snapshot_mutation_report
    (mutation_confirmed labels_verified claim_removed : bool) :=
  (mutation_confirmed,
   verified_labels_with_retained_claim labels_verified claim_removed,
   mutation_confirmed && labels_verified && claim_removed).

Theorem confirmed_snapshot_with_retained_claim_is_not_success :
  offline_snapshot_mutation_report true true false = (true, true, false).
Proof. reflexivity. Qed.

Theorem refused_snapshot_with_retained_claim_is_not_confirmed :
  offline_snapshot_mutation_report false true false = (false, true, false).
Proof. reflexivity. Qed.

Print Assumptions confirmed_snapshot_with_retained_claim_is_not_success.
Print Assumptions refused_snapshot_with_retained_claim_is_not_confirmed.

(* Exact mutation evidence may accompany the retained claim diagnostic; it
   does not certify that the claim was released. *)
Definition offline_snapshot_retained_claim_receipt {Receipt : Type}
    (confirmed : option Receipt) labels_verified claim_removed :=
  if verified_labels_with_retained_claim labels_verified claim_removed
  then confirmed else None.

Theorem offline_snapshot_claim_failure_keeps_exact_receipt {Receipt : Type}
    (receipt : Receipt) :
  offline_snapshot_retained_claim_receipt (Some receipt) true false = Some receipt /\
  offline_snapshot_mutation_report true true false = (true, true, false).
Proof. split; reflexivity. Qed.

Theorem offline_snapshot_refusal_has_no_retained_claim_receipt {Receipt : Type}
    labels_verified claim_removed :
  @offline_snapshot_retained_claim_receipt Receipt None labels_verified claim_removed = None.
Proof. destruct labels_verified, claim_removed; reflexivity. Qed.

Print Assumptions offline_snapshot_claim_failure_keeps_exact_receipt.
Print Assumptions offline_snapshot_refusal_has_no_retained_claim_receipt.

(* A refusal may name the original selection, even if the opened roster
   is incomplete or changes. It never certifies the exported state. *)
Definition offline_export_json_identity {UUID : Type} (selected : option UUID)
    (completed : bool) :=
  if completed then (None, selected) else (selected, None).

Theorem offline_export_refusal_reports_attempt_not_completion {UUID : Type}
    (selected : option UUID) attempted verified :
  offline_export_json_identity selected false = (attempted, verified) ->
  attempted = selected /\ verified = None.
Proof. cbn. intro Report. inversion Report. auto. Qed.

Print Assumptions offline_export_refusal_reports_attempt_not_completion.

Theorem clean_offline_export_requires_verified_labels_and_claim_release
    claim stopped exact ordinary labels_verified claim_removed :
  finish_offline_export claim stopped exact ordinary labels_verified claim_removed = Some (Free, true) ->
  claim = OfflineAdmin /\ stopped = true /\ exact = true /\ ordinary = true /\
  labels_verified = true /\ claim_removed = true.
Proof.
  destruct claim, stopped, exact, ordinary, labels_verified, claim_removed;
    simpl; try discriminate.
  intros H; repeat split; reflexivity.
Qed.
