(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List PeanoNat.

(* The delegated attachment may be reserved (not yet started), serving,
   or draining: it owns its reservation until cleanup returns custody.
   Attachment admission and the export attempt share the same lock. *)
Inductive BlockCustody := Returned | Held.
Record Owner := { block : BlockCustody; closing : bool }.
Inductive Attempt := Refused | UnmountFailed | Draining.

Definition attach s :=
  if closing s then s else {| block := Held; closing := false |}.

Definition export s (unmount_succeeds : bool) : Attempt * Owner :=
  match block s with
  | Held => (Refused, s)
  | Returned =>
      if unmount_succeeds then (Draining, {| block := Returned; closing := true |})
      else (UnmountFailed, s)
  end.

Theorem block_custody_refuses_before_unmount s ok :
  block s = Held -> export s ok = (Refused, s).
Proof. unfold export. now intros ->. Qed.

Theorem a_concurrent_attach_either_blocks_export_or_is_excluded s ok :
  closing s = false ->
  export (attach s) ok = (Refused, attach s) /\
  (forall next, export s ok = (Draining, next) ->
     block next = Returned /\ attach next = next).
Proof.
  intros Open. split.
  - apply block_custody_refuses_before_unmount. unfold attach. now rewrite Open.
  - unfold export. destruct (block s), ok; intros next H; inversion H.
    split; reflexivity.
Qed.

Theorem failed_unmount_does_not_close_admission s :
  block s = Returned -> export s false = (UnmountFailed, s).
Proof. unfold export. now intros ->. Qed.

(* Joining carriers and closing the filesystem are separate operations.
   Returning an error after writing the clean label does not preserve this
   admission rule. A permitted label write can still fail on the medium. *)
Definition may_export_labels carriers_drained filesystem_closed :=
  carriers_drained && filesystem_closed.

Theorem failed_carrier_drain_preserves_recovery_requirement filesystem_closed :
  may_export_labels false filesystem_closed = false.
Proof. reflexivity. Qed.

Theorem clean_label_requires_both_close_results carriers_drained filesystem_closed :
  may_export_labels carriers_drained filesystem_closed = true <->
  carriers_drained = true /\ filesystem_closed = true.
Proof. apply andb_true_iff. Qed.

(* An unpublished mounted owner still needs the same close evidence as a
   published owner. Startup failure is reported on either path. A failed
   drain leaves both the labels and the recovery record unchanged. *)
Inductive FailedStartup := CleanUnwind | NeedsRecovery.

Definition failed_mounted_startup carriers_drained filesystem_closed :=
  if may_export_labels carriers_drained filesystem_closed
  then CleanUnwind else NeedsRecovery.

Theorem startup_export_requires_positive_close drain close :
  failed_mounted_startup drain close = CleanUnwind <->
  drain = true /\ close = true.
Proof. destruct drain, close; cbn; intuition discriminate. Qed.

Theorem failed_startup_drain_requires_recovery close :
  failed_mounted_startup false close = NeedsRecovery.
Proof. reflexivity. Qed.

Print Assumptions startup_export_requires_positive_close.
Print Assumptions failed_startup_drain_requires_recovery.

(* Startup checks the whole registered roster again after restoring children,
   rather than treating each carrier's earlier INIT as current readiness. *)
Definition restored_carriers_ready (serving : list bool) :=
  forallb (fun live => live) serving.

Theorem stopped_restored_carrier_refuses_publication serving :
  In false serving -> restored_carriers_ready serving = false.
Proof.
  intro Stopped. destruct (restored_carriers_ready serving) eqn:Ready; [|reflexivity].
  unfold restored_carriers_ready in Ready.
  apply forallb_forall with (x := false) in Ready; [discriminate | exact Stopped].
Qed.

Theorem serving_restored_roster_allows_publication serving :
  (forall live, In live serving -> live = true) -> restored_carriers_ready serving = true.
Proof. unfold restored_carriers_ready. apply forallb_forall. Qed.

Print Assumptions stopped_restored_carrier_refuses_publication.
Print Assumptions serving_restored_roster_allows_publication.

(* The JSON receipt identifies the completed route. Only the live userspace
   owner reports shutdown completion; neither offline labels nor the kernel
   control reply establish that fact. *)
Inductive ExportCarrier := UserspaceOwner | OfflineLabels | KernelOwner.

Definition export_receipt (carrier : ExportCarrier) (completed : bool) :=
  if completed then Some carrier else None.

Theorem export_receipt_requires_completion carrier result :
  export_receipt carrier result = Some carrier <-> result = true.
Proof. destruct result; simpl; split; congruence. Qed.

Theorem exported_shutdown_receipt_identifies_userspace_owner carrier result :
  export_receipt carrier result = Some UserspaceOwner ->
  carrier = UserspaceOwner /\ result = true.
Proof. destruct result; simpl; congruence || (intro H; inversion H; auto). Qed.

Print Assumptions export_receipt_requires_completion.
Print Assumptions exported_shutdown_receipt_identifies_userspace_owner.

(* This is teardown after admission has closed, not a busy export
   request. A failed secondary close cannot waive disposing block custody. *)
Definition drain_after_shutdown (secondary_ok block_ok : bool) :=
  (true, secondary_ok && block_ok).

Theorem failed_secondary_still_attempts_block_drain block_ok :
  drain_after_shutdown false block_ok = (true, false).
Proof. reflexivity. Qed.

Theorem either_drain_failure_forbids_clean_labels secondary_ok block_ok fs_ok :
  secondary_ok = false \/ block_ok = false ->
  may_export_labels (snd (drain_after_shutdown secondary_ok block_ok)) fs_ok = false.
Proof. unfold drain_after_shutdown, may_export_labels; intros [-> | ->]; auto using andb_false_r; now destruct secondary_ok. Qed.

(* Busy leaves the carrier and its close custody intact. Once the carrier
   is detached, a failed close cannot be retried on that carrier. Retain the
   failure until the owner ends; successful closes cannot clear it. *)
Inductive SecondaryOutcome := Busy | Closed | CloseFailed.
Definition secondary_close_failed (prior : bool) (outcome : SecondaryOutcome) :=
  match outcome with CloseFailed => true | Busy | Closed => prior end.

Theorem busy_is_retryable_without_recording_a_close_failure prior :
  secondary_close_failed prior Busy = prior.
Proof. reflexivity. Qed.

Theorem detached_close_failure_survives_any_following_attempt prior next :
  secondary_close_failed (secondary_close_failed prior CloseFailed) next = true.
Proof. now destruct next. Qed.

Theorem detached_close_failure_prevents_clean_labels prior next block_ok primary_ok :
  may_export_labels
    (negb (secondary_close_failed (secondary_close_failed prior CloseFailed) next) && block_ok)
    primary_ok = false.
Proof. now rewrite detached_close_failure_survives_any_following_attempt. Qed.

Print Assumptions block_custody_refuses_before_unmount.
Print Assumptions a_concurrent_attach_either_blocks_export_or_is_excluded.
Print Assumptions failed_unmount_does_not_close_admission.
Print Assumptions failed_carrier_drain_preserves_recovery_requirement.
Print Assumptions clean_label_requires_both_close_results.
Print Assumptions failed_secondary_still_attempts_block_drain.
Print Assumptions either_drain_failure_forbids_clean_labels.
Print Assumptions busy_is_retryable_without_recording_a_close_failure.
Print Assumptions detached_close_failure_survives_any_following_attempt.
Print Assumptions detached_close_failure_prevents_clean_labels.

(* Startup never publishes a carrier on error, so the inventory must keep
   its failed close separately. No carrier or a clean unwind adds no error. *)
Definition failed_secondary_startup prior (close : option bool) :=
  secondary_close_failed prior (match close with Some false => CloseFailed | _ => Closed end).

Theorem failed_startup_join_prevents_clean_labels prior next block_ok primary_ok :
  may_export_labels
    (negb (secondary_close_failed (failed_secondary_startup prior (Some false)) next) && block_ok)
    primary_ok = false.
Proof. apply detached_close_failure_prevents_clean_labels. Qed.

Theorem no_new_close_failure_after_clean_startup_unwind prior :
  failed_secondary_startup prior None = prior /\
  failed_secondary_startup prior (Some true) = prior.
Proof. split; reflexivity. Qed.

Print Assumptions failed_startup_join_prevents_clean_labels.
Print Assumptions no_new_close_failure_after_clean_startup_unwind.

(* The adapter supplies the kernel's normal disconnect or terminal error
   (including a negotiated abort errno), or a failed session join. Do not
   infer a clean close from a stopped thread or from later filesystem sync. *)
Inductive FuseRun := Receiving | Unmounted | CarrierFailed.
Definition root_requests_shutdown run exit_on_unmount :=
  match run with Receiving => false | Unmounted => exit_on_unmount | CarrierFailed => true end.
Definition fuse_joined_clean run :=
  match run with Unmounted => true | _ => false end.

Theorem failed_root_requests_shutdown_even_without_unmount_option option :
  root_requests_shutdown CarrierFailed option = true.
Proof. reflexivity. Qed.

Theorem normal_unmount_respects_owner_lifetime option :
  root_requests_shutdown Unmounted option = option.
Proof. reflexivity. Qed.

Theorem failed_fuse_join_cannot_export secondary_ok block_ok filesystem_closed :
  may_export_labels
    (fuse_joined_clean CarrierFailed && snd (drain_after_shutdown secondary_ok block_ok))
    filesystem_closed = false.
Proof. reflexivity. Qed.

Theorem failed_managed_fuse_close_stays_failed prior next block_ok filesystem_closed :
  may_export_labels
    (negb (secondary_close_failed (secondary_close_failed prior CloseFailed) next) && block_ok)
    filesystem_closed = false.
Proof. destruct next; reflexivity. Qed.

Print Assumptions failed_root_requests_shutdown_even_without_unmount_option.
Print Assumptions normal_unmount_respects_owner_lifetime.
Print Assumptions failed_fuse_join_cannot_export.
Print Assumptions failed_managed_fuse_close_stays_failed.

(* On the managed path, a finished thread is not proof of unmount.
   Check the visible mount identity before removing an attached carrier. *)
Definition must_check_unmount thread_finished path_mounted :=
  negb thread_finished || path_mounted.
Theorem finished_but_attached_requires_unmount : must_check_unmount true true = true.
Proof. reflexivity. Qed.
Theorem finished_and_detached_needs_only_join : must_check_unmount true false = false.
Proof. reflexivity. Qed.
Print Assumptions finished_but_attached_requires_unmount.
Print Assumptions finished_and_detached_needs_only_join.

(* Both protocol destroy and transport termination use the same one-shot
   filesystem teardown receipt. Re-observation must not replace its result. *)
Definition destroy_once (prior : option bool) (new_result : bool) : option bool :=
  match prior with None => Some new_result | Some _ => prior end.
Definition fuse_close_clean (transport_ok : bool) (destroy_result : option bool) :=
  match destroy_result with None => false | Some ok => transport_ok && ok end.

Theorem duplicate_destroy_preserves_first_result first later :
  destroy_once (destroy_once None first) later = Some first.
Proof. reflexivity. Qed.

Theorem normal_disconnect_cannot_erase_a_failed_fuse_destroy retry_ok pool_ok :
  may_export_labels (fuse_close_clean true (destroy_once (Some false) retry_ok)) pool_ok = false.
Proof. reflexivity. Qed.

Theorem fuse_join_success_requires_transport_and_destroy transport_ok destroy_result :
  fuse_close_clean transport_ok destroy_result = true ->
  transport_ok = true /\ destroy_result = Some true.
Proof. destruct transport_ok, destroy_result as [[]|]; simpl; intuition congruence. Qed.

Print Assumptions duplicate_destroy_preserves_first_result.
Print Assumptions normal_disconnect_cannot_erase_a_failed_fuse_destroy.
Print Assumptions fuse_join_success_requires_transport_and_destroy.

(* An explicit remount can finish a detached root's close, but cannot take
   over a still-mounted path or override the owner's exit-on-unmount policy. *)
Definition may_finish_detached_root exit_on_unmount thread_finished path_mounted :=
  negb exit_on_unmount && negb (must_check_unmount thread_finished path_mounted).

Definition may_remount_detached_root prior_failed exit_on_unmount thread_finished path_mounted close_ok :=
  negb prior_failed && may_finish_detached_root exit_on_unmount thread_finished path_mounted && close_ok.

Theorem remount_requires_detach_and_clean_close prior exit finished mounted close :
  may_remount_detached_root prior exit finished mounted close = true ->
  prior = false /\ exit = false /\ finished = true /\ mounted = false /\ close = true.
Proof.
  unfold may_remount_detached_root, may_finish_detached_root, must_check_unmount.
  destruct prior, exit, finished, mounted, close; cbn; intuition discriminate.
Qed.

Theorem clean_detached_root_can_remount :
  may_remount_detached_root false false true false true = true.
Proof. reflexivity. Qed.

Print Assumptions remount_requires_detach_and_clean_close.
Print Assumptions clean_detached_root_can_remount.

(* Remount considers only the row for the requested dataset. Exit-on-unmount
   governs the owner's managed root, not an independently mounted child. *)
Definition may_replace_fuse_carrier same_dataset root exit prior finished mounted close :=
  same_dataset && may_remount_detached_root prior (root && exit) finished mounted close.

Theorem remount_finishes_only_the_requested_detached_carrier same root exit prior finished mounted close :
  may_replace_fuse_carrier same root exit prior finished mounted close = true ->
  same = true /\ prior = false /\ finished = true /\ mounted = false /\ close = true.
Proof.
  unfold may_replace_fuse_carrier. intros H. apply andb_true_iff in H as [Same H].
  apply remount_requires_detach_and_clean_close in H. tauto.
Qed.

Theorem child_remount_preserves_the_root_exit_policy exit :
  may_replace_fuse_carrier true false exit false true false true = true.
Proof. reflexivity. Qed.

Print Assumptions remount_finishes_only_the_requested_detached_carrier.
Print Assumptions child_remount_preserves_the_root_exit_policy.

(* The create-and-mount path checks carrier admission before namespace or
   catalog writes. Creation without mounting does not use this gate. *)
Definition create_scope_admitted (mount prior_close_failed : bool) :=
  negb mount || negb prior_close_failed.

Theorem failed_close_refuses_create_and_mount_before_publication :
  create_scope_admitted true true = false.
Proof. reflexivity. Qed.

Theorem close_failure_does_not_change_creation_without_mount prior :
  create_scope_admitted false prior = true.
Proof. reflexivity. Qed.

Print Assumptions failed_close_refuses_create_and_mount_before_publication.
Print Assumptions close_failure_does_not_change_creation_without_mount.

(* An inventory observation reports a registered path only if that exact
   Linux mount still serves it. This observation does not close the carrier
   or change the separately committed dataset row. *)
Definition observed_mount (registered visible : option nat) (loop_stopped : bool) :=
  match registered, visible with
  | Some expected, Some actual => negb loop_stopped && Nat.eqb expected actual
  | _, _ => false
  end.

Theorem reported_mount_needs_live_identity registered visible stopped :
  observed_mount registered visible stopped = true ->
  stopped = false /\ exists id, registered = Some id /\ visible = Some id.
Proof.
  destruct registered as [r|], visible as [v|], stopped; cbn; try discriminate.
  intros H. apply PeanoNat.Nat.eqb_eq in H. subst v. eauto.
Qed.

Theorem visible_kernel_mount_is_not_reported_after_request_loop_stops id :
  observed_mount (Some id) (Some id) true = false.
Proof. reflexivity. Qed.

Print Assumptions reported_mount_needs_live_identity.
Print Assumptions visible_kernel_mount_is_not_reported_after_request_loop_stops.

(* A mounted snapshot edit may dispatch only to the exact serving carrier.
   This is an admission observation, not a guarantee against later failure. *)
Definition dispatch_mounted_snapshot registered visible stopped shutting_down :=
  negb shutting_down && observed_mount registered visible stopped.

Theorem stopped_carrier_refuses_mounted_snapshot_before_dispatch id shutting_down :
  dispatch_mounted_snapshot (Some id) (Some id) true shutting_down = false.
Proof. now destruct shutting_down. Qed.

Theorem serving_carrier_allows_mounted_snapshot_dispatch id :
  dispatch_mounted_snapshot (Some id) (Some id) false false = true.
Proof. simpl. apply Nat.eqb_refl. Qed.

Print Assumptions stopped_carrier_refuses_mounted_snapshot_before_dispatch.
Print Assumptions serving_carrier_allows_mounted_snapshot_dispatch.

(* The owner retains the import profile while the root is detached.
   A child carrier does not inherit that profile. *)
Definition replacement_profile {P : Type} (root : bool) (imported : option P) :=
  if root then imported else None.

Theorem root_replacement_preserves_imported_profile {P} (p : P) :
  replacement_profile true (Some p) = Some p.
Proof. reflexivity. Qed.

Theorem child_replacement_keeps_its_own_profile {P} (imported : option P) :
  replacement_profile false imported = None.
Proof. reflexivity. Qed.

Print Assumptions root_replacement_preserves_imported_profile.
Print Assumptions child_replacement_keeps_its_own_profile.

(* An owner can observe aliases in its own mount table. Check every managed
   carrier before removing any. This snapshot does not constrain a later
   external mount or what a different namespace can see. *)
Definition export_alias_preflight (visible_aliases : list bool) :=
  forallb negb visible_aliases.

Theorem no_detach_when_any_visible_alias aliases :
  In true aliases -> export_alias_preflight aliases = false.
Proof.
  intros H. destruct (export_alias_preflight aliases) eqn:E; [ | reflexivity ].
  apply forallb_forall with (x := true) in E; [ discriminate | exact H ].
Qed.

Print Assumptions no_detach_when_any_visible_alias.


(* Path detach is not FUSE termination. The request keeps the same carrier
   on a wait timeout, including its eventual join and destroy result. A
   timeout does not advance label export, record a close failure, or abort
   the still-running carrier. An absent path can use the same wait on retry. *)
Inductive LocalPath := Original | Absent | OtherMount.
Inductive AdminDrain := RefusePath | RetainCarrier | TakeJoin.

Definition admin_detached_drain path (finished : bool) :=
  match path with
  | Original | OtherMount => RefusePath
  | Absent => if finished then TakeJoin else RetainCarrier
  end.

Theorem only_detached_and_finished_can_join path finished :
  admin_detached_drain path finished = TakeJoin <->
    path = Absent /\ finished = true.
Proof. destruct path, finished; cbn; intuition congruence. Qed.

Theorem wait_timeout_retains_until_finished :
  admin_detached_drain Absent false = RetainCarrier /\
  admin_detached_drain Absent true = TakeJoin.
Proof. auto. Qed.

Print Assumptions only_detached_and_finished_can_join.
Print Assumptions wait_timeout_retains_until_finished.

(* Administrative unmount looks up the current dataset before attempting
   path detach. A busy borrow is a refusal, not an initiated drain. *)
Definition unmount_admission (owner resolved : bool) (path : LocalPath) :=
  if owner && resolved then (true, path) else (false, path).

Theorem unmount_busy_preserves_carrier resolved path :
  unmount_admission false resolved path = (false, path).
Proof. reflexivity. Qed.

Theorem unmount_admission_requires_current_lookup owner resolved path :
  fst (unmount_admission owner resolved path) = true -> owner = true /\ resolved = true.
Proof. destruct owner, resolved; cbn; intuition discriminate. Qed.

(* A preflight refusal leaves the carrier registered. Only a failed close
   of the retired root requests owner shutdown on this administrative path. *)
Inductive ExplicitUnmount := BeforeClose | Retired (close_ok : bool).
Definition explicit_unmount_stops_owner root result :=
  match result with BeforeClose => false | Retired ok => root && negb ok end.

Theorem explicit_unmount_stops_only_on_failed_root_close root result :
  explicit_unmount_stops_owner root result = true <-> root = true /\ result = Retired false.
Proof. destruct root, result as [|[]]; cbn; intuition congruence. Qed.

Print Assumptions explicit_unmount_stops_only_on_failed_root_close.
