(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The adapter holds the exact admission record while probing. A failed
   probe passes a still-pending owner to the existing export/unwind path. *)
Inductive Labels := Unchanged | Pending | Active.
Inductive Access := Refused | ReadOnly | Writable.

Definition claim requested_readonly :=
  if requested_readonly : bool then Unchanged else Pending.

Definition after_probe labels access exact_claim :=
  match labels, access, exact_claim with
  | Pending, Writable, true => Active
  | _, _, _ => labels
  end.

Definition writes_on_export labels :=
  match labels with Active => true | _ => false end.

Theorem failed_probe_and_unwind_cannot_touch_labels ro exact_claim :
  writes_on_export (after_probe (claim ro) Refused exact_claim) = false.
Proof. now destruct ro. Qed.

Theorem resolved_readonly_cannot_touch_labels ro exact_claim :
  writes_on_export (after_probe (claim ro) ReadOnly exact_claim) = false.
Proof. now destruct ro. Qed.

Theorem replaced_claim_cannot_activate ro :
  after_probe (claim ro) Writable false = claim ro.
Proof. now destruct ro. Qed.

Theorem admitted_writable_exports_active_labels :
  writes_on_export (after_probe (claim false) Writable true) = true.
Proof. reflexivity. Qed.

Print Assumptions failed_probe_and_unwind_cannot_touch_labels.
Print Assumptions resolved_readonly_cannot_touch_labels.
Print Assumptions replaced_claim_cannot_activate.
Print Assumptions admitted_writable_exports_active_labels.

Definition access_with_features catalog_readonly incompatible feature_readonly :=
  if incompatible : bool then Refused
  else if catalog_readonly || feature_readonly then ReadOnly else Writable.

Theorem unknown_incompat_refuses_before_writable_labels catalog_readonly feature_readonly exact :
  access_with_features catalog_readonly true feature_readonly = Refused /\
  after_probe Pending (access_with_features catalog_readonly true feature_readonly) exact = Pending.
Proof. split; reflexivity. Qed.

Theorem unknown_ro_compat_stays_readonly_before_writable_labels catalog_readonly exact :
  access_with_features catalog_readonly false true = ReadOnly /\
  after_probe Pending (access_with_features catalog_readonly false true) exact = Pending.
Proof. now destruct catalog_readonly. Qed.

Print Assumptions unknown_incompat_refuses_before_writable_labels.
Print Assumptions unknown_ro_compat_stays_readonly_before_writable_labels.

Definition access_with_data_policy supported selected access :=
  if selected && negb supported then Refused else access.

Theorem unsupported_selected_data_policy_leaves_labels_pending access exact :
  after_probe Pending (access_with_data_policy false true access) exact = Pending.
Proof. reflexivity. Qed.

Theorem supported_data_policy_keeps_access selected access :
  access_with_data_policy true selected access = access.
Proof. now destruct selected. Qed.

Print Assumptions unsupported_selected_data_policy_leaves_labels_pending.
Print Assumptions supported_data_policy_keeps_access.

(* The standalone Pool's claim starts Pending, even if a predecessor's
   carrier is being recovered. A fresh refusal releases only the claim.
   A takeover refusal keeps custody of the existing carrier; neither
   path activates or exports labels for a refused startup. *)
Inductive CarrierClaim := Fresh | Takeover.

Definition refused_carrier_unwind kind :=
  match kind with
  | Fresh => (writes_on_export (after_probe Pending Refused true), false)
  | Takeover => (false, true)
  end.

Theorem standalone_refusal_does_not_write_or_drop_takeover kind :
  refused_carrier_unwind kind =
    (false, match kind with Fresh => false | Takeover => true end).
Proof. now destruct kind. Qed.

Print Assumptions standalone_refusal_does_not_write_or_drop_takeover.

(* A standalone block target is authenticated through a read-only Pool before
   the writable Pool is opened. Rejected target names therefore cannot run
   roster repair, reclaim handoff, or any other writable-open recovery. *)
Inductive TargetAdmission := TargetRefused | TargetAdmitted.
Inductive RecoveryWrite := RecoveryDeferred | RecoveryAllowed.

Definition recovery_after_target admission :=
  match admission with
  | TargetRefused => RecoveryDeferred
  | TargetAdmitted => RecoveryAllowed
  end.

Theorem rejected_standalone_target_cannot_run_recovery :
  recovery_after_target TargetRefused = RecoveryDeferred.
Proof. reflexivity. Qed.

Theorem only_admitted_standalone_target_can_run_recovery admission :
  recovery_after_target admission = RecoveryAllowed ->
  admission = TargetAdmitted.
Proof. now destruct admission. Qed.

Print Assumptions rejected_standalone_target_cannot_run_recovery.
Print Assumptions only_admitted_standalone_target_can_run_recovery.

(* The complete-roster probe shares the writer's strict read predicate for
   present-member replacement. Exactness stands for the predecessor fence,
   the recorded replacement identity and epoch, and strict survivor checks.
   The proof treats those checks and the read-only member opens as premises. *)
Inductive PresentReplacementOpen := Writer | StandaloneProbe | InspectOnly.

Definition admits_present_replacement_read mode exact :=
  match mode with Writer | StandaloneProbe => exact | InspectOnly => false end.

Definition admits_present_replacement_mutation mode :=
  match mode with Writer => true | StandaloneProbe | InspectOnly => false end.

Theorem standalone_replacement_probe_retains_exact_reads_without_mutation exact :
  admits_present_replacement_read StandaloneProbe exact =
    admits_present_replacement_read Writer exact /\
  admits_present_replacement_mutation StandaloneProbe = false.
Proof. split; reflexivity. Qed.

Print Assumptions standalone_replacement_probe_retains_exact_reads_without_mutation.

(* Local named attach probes host capability before arming a slot, replacing
   a Pool claim, or opening the writable Pool. This is a prerequisite, not
   a reservation; the serving loop checks its actual control fd again. *)
Inductive HostProbe := HostRefused | HostAdmitted.

Definition claim_after_host probe old :=
  match probe with HostRefused => old | HostAdmitted => Some Pending end.

Definition recovery_after_host probe target :=
  match probe with
  | HostRefused => RecoveryDeferred
  | HostAdmitted => recovery_after_target target
  end.

Theorem unsupported_host_keeps_original_claim_and_defers_recovery old target :
  claim_after_host HostRefused old = old /\
  recovery_after_host HostRefused target = RecoveryDeferred.
Proof. split; reflexivity. Qed.

Theorem host_preflight_preserves_admitted_target_decision target :
  recovery_after_host HostAdmitted target = recovery_after_target target.
Proof. reflexivity. Qed.

Print Assumptions unsupported_host_keeps_original_claim_and_defers_recovery.
Print Assumptions host_preflight_preserves_admitted_target_decision.

(* The claimed carrier's resolved access chooses its runtime mode before
   Pool open. If the read-only projection is inadmissible, it does not
   escalate to writable recovery. The carrier claim has the same lifetime
   for either access and is not write permission. *)
Inductive CarrierRuntime := ReopenReadOnly | ReopenWritable.

Definition carrier_runtime access :=
  match access with
  | Refused => None
  | ReadOnly => Some ReopenReadOnly
  | Writable => Some ReopenWritable
  end.

Definition writable_effects runtime :=
  match runtime with ReopenWritable => true | ReopenReadOnly => false end.

Definition serve_carrier access exact_target runtime_admitted :=
  if exact_target && runtime_admitted then carrier_runtime access else None.

Theorem no_writable_effects_for_readonly_carrier exact admitted :
  serve_carrier ReadOnly exact admitted <> Some ReopenWritable /\
  writable_effects ReopenReadOnly = false /\
  writes_on_export (after_probe Pending ReadOnly exact) = false.
Proof. now destruct exact, admitted. Qed.

Theorem failed_readonly_reopen_does_not_escalate exact :
  serve_carrier ReadOnly exact false = None.
Proof. now destruct exact. Qed.

Theorem writable_carrier_needs_exact_authentication_and_admission access exact admitted :
  serve_carrier access exact admitted = Some ReopenWritable ->
  access = Writable /\ exact = true /\ admitted = true.
Proof. now destruct access, exact, admitted. Qed.

(* A secondary disk cannot override a read-only Pool runtime even when its
   own volume property would permit writes under a writable owner. *)
Definition effective_volume_readonly runtime volume_ro :=
  negb (writable_effects runtime) || volume_ro.

Theorem readonly_carrier_keeps_every_sibling_readonly volume_ro :
  effective_volume_readonly ReopenReadOnly volume_ro = true.
Proof. reflexivity. Qed.

Print Assumptions no_writable_effects_for_readonly_carrier.
Print Assumptions failed_readonly_reopen_does_not_escalate.
Print Assumptions writable_carrier_needs_exact_authentication_and_admission.
Print Assumptions readonly_carrier_keeps_every_sibling_readonly.

(* The no-write access probe sees the same held prefix as the later writer.
   A selected EOF prefix is not yet a writable-recovery mode. *)
Definition access_with_selected_eof selected_eof access :=
  match access with
  | Writable => if selected_eof : bool then Refused else Writable
  | _ => access
  end.

Theorem unsupported_eof_refuses_before_writable_labels exact_claim :
  after_probe Pending (access_with_selected_eof true Writable) exact_claim = Pending /\
  writes_on_export (after_probe Pending (access_with_selected_eof true Writable) exact_claim) = false.
Proof. split; reflexivity. Qed.

Theorem selected_eof_preserves_readonly_probe :
  access_with_selected_eof true ReadOnly = ReadOnly.
Proof. reflexivity. Qed.

Theorem no_eof_keeps_probe_access access :
  access_with_selected_eof false access = access.
Proof. now destruct access. Qed.

Print Assumptions unsupported_eof_refuses_before_writable_labels.
Print Assumptions selected_eof_preserves_readonly_probe.
Print Assumptions no_eof_keeps_probe_access.
