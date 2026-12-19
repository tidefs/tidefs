(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool Strings.String.
Open Scope string_scope.

(* Exact CLI values are checked before create can write a member or an
   envelope. Other features belong to the separate filesystem command. *)
Definition create_feature (value : string) : option bool :=
  if String.eqb value "" then Some false
  else if String.eqb value "encryption" then Some true
  else None.

Theorem encryption_requires_exact_opt_in value :
  create_feature value = Some true <-> value = "encryption".
Proof.
  unfold create_feature.
  destruct (String.eqb_spec value "") as [->|H]; [simpl; intuition discriminate|].
  destruct (String.eqb_spec value "encryption"); intuition discriminate.
Qed.

Theorem unsupported_feature_refuses value :
  value <> "" -> value <> "encryption" -> create_feature value = None.
Proof.
  unfold create_feature.
  intros E K. apply String.eqb_neq in E, K. now rewrite E, K.
Qed.

Print Assumptions encryption_requires_exact_opt_in.
Print Assumptions unsupported_feature_refuses.

(* This is admission to side effects, not a proof of later mount success.
   available comes from the same compiled Pool policy check as mount. *)
Inductive mode := Mount | Exported.
Inductive decision := Refuse | Create (automatic : bool).
Definition admit (requested : mode) (available : bool) :=
  match requested with
  | Exported => Create false
  | Mount => if available then Create true else Refuse
  end.

Inductive next : decision -> bool -> bool -> Prop :=
| SideEffectFreeRefusal : next Refuse false false
| CreateMembers automatic : next (Create automatic) automatic true.

Theorem unavailable_mount_has_no_create_effects mount_started members_written :
  next (admit Mount false) mount_started members_written ->
  mount_started = false /\ members_written = false.
Proof. simpl; intros H; inversion H; auto. Qed.

Theorem exported_creation_does_not_require_mount_support available :
  next (admit Exported available) false true.
Proof. constructor. Qed.

Definition admit_with_encryption requested available encrypted :=
  admit requested (available && negb encrypted).

Theorem encrypted_auto_mount_refuses_before_create available :
  admit_with_encryption Mount available true = Refuse.
Proof. now destruct available. Qed.

Theorem encrypted_exported_create_does_not_require_mount_support available :
  admit_with_encryption Exported available true = Create false.
Proof. reflexivity. Qed.

Print Assumptions encrypted_auto_mount_refuses_before_create.
Print Assumptions encrypted_exported_create_does_not_require_mount_support.

Definition admit_create_options requested available encrypted envelope :=
  if Bool.eqb encrypted envelope then admit_with_encryption requested available encrypted
  else Refuse.

Theorem envelope_without_encryption_has_no_create_effects requested available mount_started members_written :
  next (admit_create_options requested available false true) mount_started members_written ->
  mount_started = false /\ members_written = false.
Proof. simpl; intros H; inversion H; auto. Qed.

Print Assumptions envelope_without_encryption_has_no_create_effects.

(* The create path may encode only names that fit without truncation. *)
Definition admit_create_name (byte_length label_limit : nat) admitted :=
  if Nat.leb byte_length label_limit then admitted else Refuse.

Theorem overlong_name_has_no_create_effects byte_length label_limit admitted mount_started members_written :
  Nat.leb byte_length label_limit = false ->
  next (admit_create_name byte_length label_limit admitted) mount_started members_written ->
  mount_started = false /\ members_written = false.
Proof. unfold admit_create_name. intros H. rewrite H. intros Step. inversion Step; auto. Qed.

Theorem name_at_the_limit_preserves_admission label_limit admitted :
  admit_create_name label_limit label_limit admitted = admitted.
Proof. unfold admit_create_name. now rewrite Nat.leb_refl. Qed.

Print Assumptions overlong_name_has_no_create_effects.

(* A preflight refusal is rendered before member or envelope creation. It
   must not use the report for a committed Pool whose automatic mount fails. *)
Inductive create_preflight_report := ContinueCreate | CreateNotStartedJson | CreateRefusedText.
Definition report_create_preflight (admitted : decision) (json : bool) :=
  match admitted with
  | Refuse => if json then CreateNotStartedJson else CreateRefusedText
  | Create _ => ContinueCreate
  end.

Theorem create_not_started_json_is_a_preflight_refusal admitted mount_started members_written :
  report_create_preflight admitted true = CreateNotStartedJson ->
  next admitted mount_started members_written ->
  mount_started = false /\ members_written = false.
Proof. destruct admitted; cbn; intros H Step; inversion H; inversion Step; auto. Qed.

Print Assumptions create_not_started_json_is_a_preflight_refusal.

(* The directory preflight uses the exact catalog key, not the basename.
   A later writer check still decides whether catalog publication succeeds. *)
Definition prepare_child_mount_directory (contains : string -> bool) (target : string) :=
  negb (contains target).

Theorem duplicate_child_refuses_directory_preparation contains target :
  contains target = true -> prepare_child_mount_directory contains target = false.
Proof. unfold prepare_child_mount_directory. now intros ->. Qed.

Example explicit_root_child_does_not_block_bare_child :
  prepare_child_mount_directory (String.eqb "root/data") "data" = true.
Proof. reflexivity. Qed.

Print Assumptions duplicate_child_refuses_directory_preparation.

Definition admit_create_root_key (encrypted automatic valid_key : bool) admitted :=
  if (encrypted || automatic) && negb valid_key then Refuse else admitted.

Theorem required_root_key_failure_reports_not_started encrypted automatic admitted :
  (encrypted || automatic) = true ->
  report_create_preflight (admit_create_root_key encrypted automatic false admitted) true =
    CreateNotStartedJson.
Proof. unfold admit_create_root_key. now intros ->. Qed.

Theorem unencrypted_unmounted_create_does_not_require_root_key admitted :
  admit_create_root_key false false false admitted = admitted.
Proof. reflexivity. Qed.

Print Assumptions required_root_key_failure_reports_not_started.
Print Assumptions unencrypted_unmounted_create_does_not_require_root_key.

Definition admit_create_mountpoint (prepared : bool) (admitted : decision) :=
  match admitted with
  | Create true => if prepared then admitted else Refuse
  | _ => admitted
  end.

Theorem failed_mount_preparation_reports_not_started :
  report_create_preflight (admit_create_mountpoint false (Create true)) true =
    CreateNotStartedJson.
Proof. reflexivity. Qed.

Print Assumptions failed_mount_preparation_reports_not_started.

(* Once member initialization is attempted, a failed write or sync does not
   establish either successful creation or that the media remained unchanged. *)
Section InitialMemberWrites.
Context {PoolId : Type}.
Inductive member_create_report :=
| MemberWritesNotStarted
| MemberInitializationUnconfirmed (attempted : PoolId)
| MemberInitializationComplete (pool : PoolId).

Definition report_member_create (attempt : option (PoolId * bool)) :=
  match attempt with
  | None => MemberWritesNotStarted
  | Some (pool, false) => MemberInitializationUnconfirmed pool
  | Some (pool, true) => MemberInitializationComplete pool
  end.

Theorem failed_member_initialization_keeps_attempted_identity pool :
  report_member_create (Some (pool, false)) = MemberInitializationUnconfirmed pool.
Proof. reflexivity. Qed.

Theorem member_creation_receipt_requires_complete_initialization attempt pool :
  report_member_create attempt = MemberInitializationComplete pool ->
  attempt = Some (pool, true).
Proof. destruct attempt as [[id []]|]; simpl; congruence. Qed.

Print Assumptions failed_member_initialization_keeps_attempted_identity.
Print Assumptions member_creation_receipt_requires_complete_initialization.
End InitialMemberWrites.

(* An exclusive envelope create is attempted after read-only member
   admission. Both envelope syncs must pass before any member write. *)
Definition encrypted_member_writes preflight vacant file_synced dir_synced :=
  preflight && vacant && file_synced && dir_synced.

Theorem occupied_envelope_refuses_member_writes preflight file_synced dir_synced :
  encrypted_member_writes preflight false file_synced dir_synced = false.
Proof. now destruct preflight. Qed.

Theorem member_writes_require_synced_envelope preflight vacant file_synced dir_synced :
  encrypted_member_writes preflight vacant file_synced dir_synced = true ->
  preflight = true /\ vacant = true /\ file_synced = true /\ dir_synced = true.
Proof. destruct preflight, vacant, file_synced, dir_synced; simpl; intuition discriminate. Qed.

Print Assumptions occupied_envelope_refuses_member_writes.
Print Assumptions member_writes_require_synced_envelope.

Inductive envelope_report := EnvelopeRefused | EnvelopeUnconfirmed | EnvelopePublished.

Definition report_envelope (created_by_attempt synced : bool) :=
  if created_by_attempt then
    if synced then EnvelopePublished else EnvelopeUnconfirmed
  else EnvelopeRefused.

Theorem unconfirmed_envelope_reports_creation_without_member_writes preflight created synced :
  report_envelope created synced = EnvelopeUnconfirmed ->
  created = true /\ encrypted_member_writes preflight created synced true = false.
Proof. destruct preflight, created, synced; cbn; intuition discriminate. Qed.

Print Assumptions unconfirmed_envelope_reports_creation_without_member_writes.

(* An admission refusal precedes envelope publication as well as all
   member initialization; it is not the outcome of either write phase. *)
Theorem refused_creation_admission_does_not_start_writes vacant file_synced dir_synced :
  encrypted_member_writes false vacant file_synced dir_synced = false.
Proof. reflexivity. Qed.

Print Assumptions refused_creation_admission_does_not_start_writes.

(* Fresh envelope publication generates a new key. Retained encrypted
   labels cannot authorize that key, so this path must stop before publication. *)
Definition fresh_envelope_admitted member_preflight retained_encrypted_label :=
  member_preflight && negb retained_encrypted_label.

Theorem retained_encrypted_label_refuses_fresh_envelope member_preflight :
  fresh_envelope_admitted member_preflight true = false.
Proof. now destruct member_preflight. Qed.

Print Assumptions retained_encrypted_label_refuses_fresh_envelope.

(* Live named creation has two authorities: the parent's namespace and the
   new dataset's catalog entry. A verified directory barrier establishes
   each required edge before the catalog may select the new entry. *)
Definition parent_namespace_ready (valid leaf_synced needs_ancestor ancestor_synced : bool) :=
  valid && leaf_synced && (negb needs_ancestor || ancestor_synced).

Inductive named_create : bool -> bool -> bool -> Prop :=
| ParentRefused : named_create false false false
| CatalogRefused : named_create true false false
| AttachRefused : named_create true true false
| NamedMounted : named_create true true true.

Theorem failed_parent_sync_does_not_select_catalog valid needs_ancestor ancestor_synced selected mounted :
  named_create (parent_namespace_ready valid false needs_ancestor ancestor_synced) selected mounted ->
  selected = false /\ mounted = false.
Proof. unfold parent_namespace_ready. destruct valid; cbn; intros H; inversion H; auto. Qed.

Theorem new_catalog_entry_has_recoverable_parent valid leaf_synced needs_ancestor ancestor_synced mounted :
  named_create (parent_namespace_ready valid leaf_synced needs_ancestor ancestor_synced) true mounted ->
  valid = true /\ leaf_synced = true /\ (needs_ancestor = true -> ancestor_synced = true).
Proof. destruct valid, leaf_synced, needs_ancestor, ancestor_synced; cbn; intros H; inversion H; auto. Qed.

(* Validation is read-only. Only a validated request enters the namespace
   preparation phase, which may write even if a later barrier or create fails. *)
Inductive auto_create : bool -> bool -> bool -> bool -> bool -> Prop :=
| InvalidBeforeNamespace : forall ready, auto_create false ready false false false
| AfterValidation : forall ready wrote selected mounted,
    named_create ready selected mounted ->
    auto_create true ready wrote selected mounted.

Theorem invalid_auto_create_does_not_write_namespace ready wrote selected mounted :
  auto_create false ready wrote selected mounted ->
  wrote = false /\ selected = false /\ mounted = false.
Proof. intros H; inversion H; auto. Qed.

Theorem admitted_auto_create_selects_only_after_parent_barriers
    valid leaf_synced needs_ancestor ancestor_synced wrote mounted :
  auto_create true (parent_namespace_ready valid leaf_synced needs_ancestor ancestor_synced)
    wrote true mounted ->
  valid = true /\ leaf_synced = true /\ (needs_ancestor = true -> ancestor_synced = true).
Proof. intro H; inversion H; eauto using new_catalog_entry_has_recoverable_parent. Qed.

Print Assumptions invalid_auto_create_does_not_write_namespace.
Print Assumptions admitted_auto_create_selects_only_after_parent_barriers.

(* Restore can check the same existing directories in either mode, but
   only writable restore may create a missing directory. Explicit attach
   uses an existing host directory instead of this namespace preparation. *)
Inductive directory_action := CheckExisting | CreateMissing | RefuseMissing.
Definition restore_directory read_only present :=
  if present : bool then CheckExisting
  else if read_only : bool then RefuseMissing else CreateMissing.

Theorem read_only_restore_does_not_create_directory present :
  restore_directory true present <> CreateMissing.
Proof. destruct present; discriminate. Qed.

(* Startup cleanup may delete a path only in the launcher's private namespace.
   Creating a user-selected path does not give the launcher that authority. *)
Definition remove_mountpoint_on_failure (private startup_failed : bool) :=
  private && startup_failed.

Theorem startup_cleanup_does_not_remove_explicit_mountpoint failed :
  remove_mountpoint_on_failure false failed = false.
Proof. reflexivity. Qed.

Definition restored_edge present synced := if present : bool then true else synced.
Definition writable_restore_ready ancestor leaf ancestor_synced leaf_synced :=
  restored_edge ancestor ancestor_synced && restored_edge leaf leaf_synced.

Theorem writable_restore_requires_barrier_for_each_created_edge ancestor leaf ancestor_synced leaf_synced :
  writable_restore_ready ancestor leaf ancestor_synced leaf_synced = true ->
  (ancestor = false -> ancestor_synced = true) /\ (leaf = false -> leaf_synced = true).
Proof. destruct ancestor, leaf, ancestor_synced, leaf_synced; cbn; intuition discriminate. Qed.
