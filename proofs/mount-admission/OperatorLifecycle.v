From Coq Require Import Arith.PeanoNat Bool List.

(* The reserved catalog key is the single-component path [root], not a
   suffix of a named dataset. Other creation checks remain independent. *)
Definition live_create_reserved_root (path : list nat) :=
  match path with
  | root :: nil => Nat.eqb root 0
  | _ => false
  end.

Theorem live_create_reserves_only_the_exact_pool_root path :
  live_create_reserved_root path = true <-> path = (0 :: nil)%list.
Proof.
  destruct path as [|head [|next rest]]; cbn; try (split; discriminate).
  rewrite Nat.eqb_eq. split; intro equal; congruence.
Qed.

Print Assumptions live_create_reserves_only_the_exact_pool_root.

(* Operator entrypoints select a route before any member or owner is touched. *)
Inductive MountEntry := BareDirectoryMount | PoolBackedMount.
Inductive MountRoute := Rejected | PoolOwnerPath.

Definition mount_route entry :=
  match entry with
  | BareDirectoryMount => Rejected
  | PoolBackedMount => PoolOwnerPath
  end.

Theorem retired_mount_has_no_route : mount_route BareDirectoryMount = Rejected.
Proof. reflexivity. Qed.

Theorem pool_backed_mount_retains_owner_path :
  mount_route PoolBackedMount = PoolOwnerPath.
Proof. reflexivity. Qed.

(* Formatting cannot turn a missing owner or an incomplete evacuation into
   a receipt for a committed survivor topology. *)
Inductive RemovalResult := RemovalRefused | EvacuationIncomplete | SurvivorsCommitted.
Inductive RemovalOutput := RemovalText (result : RemovalResult)
                         | RemovalJson (result : RemovalResult).

Definition removal_output (json : bool) (owner_result : option RemovalResult) :=
  let result := match owner_result with Some result => result | None => RemovalRefused end in
  if json then RemovalJson result else RemovalText result.

Theorem removal_json_commit_requires_owner_commit result :
  removal_output true result = RemovalJson SurvivorsCommitted <->
  result = Some SurvivorsCommitted.
Proof. destruct result as [[]|]; simpl; split; congruence. Qed.

Theorem removal_json_preserves_incomplete_evacuation :
  removal_output true (Some EvacuationIncomplete) = RemovalJson EvacuationIncomplete.
Proof. reflexivity. Qed.

Print Assumptions removal_json_commit_requires_owner_commit.
Print Assumptions removal_json_preserves_incomplete_evacuation.

(* The launcher waits for a response bound to the exact child, Pool and
   mountpoint. A label or an unrelated reachable owner is not readiness. *)
Definition import_ready (exact_owner matched_mount : bool) :=
  andb exact_owner matched_mount.

Theorem mounted_import_requires_exact_owner_and_mount owner mounted :
  import_ready owner mounted = true -> owner = true /\ mounted = true.
Proof. now destruct owner, mounted. Qed.

Inductive ImportMode := WithMount | WithoutMount.

(* An explicit mountpoint needs explicit members and cannot describe a
   headless import. Refusal has no mode to pass to discovery or routing. *)
Definition requested_import_mode (no_mount explicit_mountpoint devices : bool) : option ImportMode :=
  match no_mount, explicit_mountpoint, devices with
  | true, true, _ | _, true, false => None
  | true, false, _ => Some WithoutMount
  | false, _, _ => Some WithMount
  end.

Theorem conflicting_import_mount_options_have_no_route devices :
  requested_import_mode true true devices = None.
Proof. now destruct devices. Qed.

Theorem import_mountpoint_without_devices_has_no_route no_mount :
  requested_import_mode no_mount true false = None.
Proof. now destruct no_mount. Qed.

Print Assumptions conflicting_import_mount_options_have_no_route.
Print Assumptions import_mountpoint_without_devices_has_no_route.

(* Owner readiness is mandatory in both modes. Headless import must neither
   require a FUSE mount nor report one. *)
Definition owner_ready (mode : ImportMode) (owner mounted : bool) :=
  andb owner (match mode with WithMount => mounted | WithoutMount => negb mounted end).

Theorem unmounted_import_needs_live_owner_and_no_mount owner mounted :
  owner_ready WithoutMount owner mounted = true -> owner = true /\ mounted = false.
Proof. now destruct owner, mounted. Qed.

(* An import receipt describes the owner's configured mode, not the current
   health or write availability of its mount. A repeat request does not
   change the existing owner's mode. *)
Definition import_receipt_read_only (requested_read_only : bool)
    (existing_read_only : option bool) :=
  match existing_read_only with
  | None => requested_read_only
  | Some read_only => read_only
  end.

Theorem reused_import_receipt_reports_owner_mode requested existing :
  import_receipt_read_only requested (Some existing) = existing.
Proof. reflexivity. Qed.

Print Assumptions reused_import_receipt_reports_owner_mode.

Inductive FilesystemCarrier := Missing | Replaced | Busy | Ready.

(* Normal unmount removes one verified carrier, never the imported owner.
   Failed unmount keeps the carrier registered, including a busy mount. *)
Definition unmount_carrier owned carrier :=
  match owned, carrier with
  | true, Ready => (true, Missing)
  | _, _ => (owned, carrier)
  end.

Theorem unmount_does_not_export carrier : fst (unmount_carrier true carrier) = true.
Proof. now destruct carrier. Qed.

Theorem busy_or_replaced_carrier_is_preserved carrier :
  carrier <> Ready -> unmount_carrier true carrier = (true, carrier).
Proof. now destruct carrier. Qed.

(* Closing a prefix does not grant shutdown when a later mount refuses. *)
Definition export_drain_refusal (before remaining : nat) :=
  (before - remaining, false).

Theorem export_drain_refusal_reports_retired_prefix_without_shutdown retired remaining :
  export_drain_refusal (retired + remaining) remaining = (retired, false).
Proof. unfold export_drain_refusal. now rewrite Nat.add_sub. Qed.

Print Assumptions export_drain_refusal_reports_retired_prefix_without_shutdown.

(* Delivering the report is separate from changing Pool custody. On output
   failure the CLI exits unsuccessfully and preserves the verified outcome or
   the original refusal for stderr. *)
Definition live_export_json_delivery {Outcome : Type} (outcome : Outcome)
    owner_exit written flushed :=
  if written && flushed then (owner_exit, None) else (1, Some outcome).

Theorem live_export_json_output_failure_preserves_outcome {Outcome : Type}
    (outcome : Outcome) owner_exit written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery outcome owner_exit written flushed = (1, Some outcome).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions live_export_json_output_failure_preserves_outcome.

(* An accepted text export receipt confirms shutdown and release before
   the CLI attempts to deliver it. Output failure keeps that outcome. *)
Theorem live_export_text_output_failure_preserves_completion written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery (true, true) 0 written flushed =
    (1, Some (true, true)).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_export_text_output_failure_preserves_completion.

(* Attempted stderr fallback retains the original owner report: scrub or
   integrity verdicts and findings, or repair progress and outcome. *)
Theorem live_check_text_output_failure_preserves_report {Report : Type}
    (report : Report) owner_exit written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery report owner_exit written flushed = (1, Some report).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_check_text_output_failure_preserves_report.

(* JSON findings are retained after validation, including a failed scan's
   verdict. Report delivery is not the scan outcome. *)
Theorem live_scrub_json_output_failure_preserves_report {Report : Type}
    (report : Report) owner_exit written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery report owner_exit written flushed = (1, Some report).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_scrub_json_output_failure_preserves_report.

(* Reusing the live owner does not create or release Pool custody. A
   failed receipt still identifies the existing owner or its refusal. *)
Inductive LiveImportReuseOutcome (Owner Reason : Type) :=
  | LiveImportReused : Owner -> LiveImportReuseOutcome Owner Reason
  | LiveImportRefused : Reason -> LiveImportReuseOutcome Owner Reason.

Theorem live_import_reuse_json_output_failure_preserves_outcome {Owner Reason : Type}
    (outcome : LiveImportReuseOutcome Owner Reason) owner_exit written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery outcome owner_exit written flushed = (1, Some outcome).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_import_reuse_json_output_failure_preserves_outcome.

(* Text receipt delivery also retains the confirmed owner without implying
   that a fresh import happened or that the existing owner stopped. *)
Theorem live_import_reuse_text_output_failure_preserves_owner {Owner Reason : Type}
    (owner : Owner) written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery (@LiveImportReused Owner Reason owner) 0 written flushed =
    (1, Some (LiveImportReused Owner Reason owner)).
Proof. apply live_import_reuse_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_import_reuse_text_output_failure_preserves_owner.

(* Live Pool property updates and dataset and snapshot text reports describe
   the owner's observed outcome, including defrag counts without a durability
   claim. A failed write or flush retains the whole response for stderr. *)
Theorem live_mutation_text_delivery_failure_preserves_receipt {Receipt : Type}
    (receipt : Receipt) owner_exit written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery receipt owner_exit written flushed = (1, Some receipt).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_mutation_text_delivery_failure_preserves_receipt.

(* The reclaim client only falls back to a mutation receipt after the exact
   owner confirms the request. A status observation is not a change. *)
Definition live_reclaim_delivery {Receipt : Type}
    (confirmed_change : option Receipt) written flushed :=
  if written && flushed then (0, None) else (1, confirmed_change).

Theorem live_reclaim_output_failure_preserves_only_confirmed_change {Receipt : Type}
    (confirmed_change : option Receipt) written flushed :
  written = false \/ flushed = false ->
  live_reclaim_delivery confirmed_change written flushed = (1, confirmed_change).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions live_reclaim_output_failure_preserves_only_confirmed_change.

(* Pack receipts can describe a no-op or say publication requires reopening.
   Preserve the owner's observation exactly rather than inferring a commit.
   An undelivered status report is not a mutation receipt. *)
Definition live_local_pack_delivery {Observation : Type}
    (mutation : bool) (observed : Observation) written flushed :=
  live_reclaim_delivery (if mutation then Some observed else None) written flushed.

Theorem live_local_pack_output_failure_keeps_mutation_observation {Observation : Type}
    (observed : Observation) mutation written flushed :
  written = false \/ flushed = false ->
  live_local_pack_delivery mutation observed written flushed =
    (1, if mutation then Some observed else None).
Proof. apply live_reclaim_output_failure_preserves_only_confirmed_change. Qed.

Print Assumptions live_local_pack_output_failure_keeps_mutation_observation.

(* The original attachment and a verified held lifecycle frame are required.
   A missing row is a confirmed observation, not an unavailable response.
   No observation applies, retries, or attributes a capture. *)
Definition live_block_snapshot_observation {State Row : Type}
    (state : State) same_instance writer_ready verified
    (lookup : State -> option Row) :=
  (state, if same_instance && writer_ready && verified
          then Some (lookup state) else None).

Theorem live_block_snapshot_observation_is_read_only_and_exact {State Row : Type}
    (state : State) same_instance writer_ready verified (lookup : State -> option Row) :
  fst (live_block_snapshot_observation state same_instance writer_ready verified lookup) = state /\
  forall observed,
    snd (live_block_snapshot_observation state same_instance writer_ready verified lookup) = Some observed ->
    same_instance = true /\ writer_ready = true /\ verified = true /\ observed = lookup state.
Proof. destruct same_instance, writer_ready, verified; simpl; intuition congruence. Qed.

Print Assumptions live_block_snapshot_observation_is_read_only_and_exact.

(* Request emission is downstream of admission and peer verification. A
   full connection queue must keep the request from reaching the owner. *)
Definition live_block_job_request_admitted connected same_peer :=
  connected && same_peer.

Theorem live_block_job_no_request_without_admitted_peer connected same_peer :
  live_block_job_request_admitted connected same_peer = true ->
  connected = true /\ same_peer = true.
Proof. apply andb_true_iff. Qed.

Print Assumptions live_block_job_no_request_without_admitted_peer.

(* A dataset property edit can succeed without its human receipt reaching
   stdout. Fallback retains the subject and action, not the assigned value. *)
Definition live_dataset_set_text_delivery {Subject Value : Type}
    (subject : Subject) (clear : bool) (_value : Value) written flushed :=
  live_export_json_delivery (subject, clear) 0 written flushed.

Theorem live_dataset_set_text_failure_preserves_subject_and_action
    {Subject Value : Type} (subject : Subject) (clear : bool) (value : Value)
    written flushed :
  written = false \/ flushed = false ->
  live_dataset_set_text_delivery subject clear value written flushed =
    (1, Some (subject, clear)).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_dataset_set_text_failure_preserves_subject_and_action.

(* Path defrag obtains counts from the ioctl, not from a live admin reply.
   Preserve all the observed counts on delivery failure; the report does
   not certify that the extent changes have been durably written. *)
Theorem path_defrag_delivery_failure_preserves_report {Report : Type}
    (report : Report) written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery report 0 written flushed = (1, Some report).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions path_defrag_delivery_failure_preserves_report.

(* Direct status is a read. Its text header and body are one report: the
   CLI returns success only if both writes and the final flush succeed. *)
Definition live_status_text_delivered header body flushed :=
  header && body && flushed.

Theorem live_status_text_requires_complete_delivery header body flushed :
  live_status_text_delivered header body flushed = true <->
  header = true /\ body = true /\ flushed = true.
Proof. unfold live_status_text_delivered. rewrite !andb_true_iff. tauto. Qed.

Print Assumptions live_status_text_requires_complete_delivery.

(* Property and scoped inventory output have no classification header.
   Manual merge inventories and passive kernel status have the same delivery
   contract: success requires the body and flush, and error output carries no rows. *)
Definition live_read_text_delivery {Row : Type} written flushed : nat * option Row :=
  (if live_status_text_delivered true written flushed then 0 else 1, None).

Theorem live_read_text_requires_complete_delivery {Row : Type} written flushed :
  fst (@live_read_text_delivery Row written flushed) = 0 <->
  written = true /\ flushed = true.
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Theorem live_read_text_failure_never_copies_rows {Row : Type} written flushed :
  written = false \/ flushed = false ->
  @live_read_text_delivery Row written flushed = (1, None).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions live_read_text_requires_complete_delivery.
Print Assumptions live_read_text_failure_never_copies_rows.

(* The storage-intent report follows any requested file write. A delivery
   failure reports only its staged destination, never the document or a
   policy activation. Reports without a staged file have no destination. *)
Definition storage_intent_report_delivery {Path Report : Type}
    (staged_output : option Path) (_report : Report) written flushed :=
  if live_status_text_delivered true written flushed then (0, None)
  else (1, staged_output).

Theorem storage_intent_delivery_failure_keeps_staged_path_only
    {Path Report : Type} (staged_output : option Path) (report : Report) written flushed :
  written = false \/ flushed = false ->
  storage_intent_report_delivery staged_output report written flushed = (1, staged_output).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions storage_intent_delivery_failure_keeps_staged_path_only.

(* Offline export can verify labels without releasing custody. Delivery
   failure must not turn that result into a complete export. *)
Inductive OfflineExportOutcome := LabelsAndClaimComplete | LabelsOnly | ExportFailed.

Theorem offline_export_json_output_failure_keeps_partial_outcome written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery LabelsOnly 1 written flushed = (1, Some LabelsOnly).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions offline_export_json_output_failure_keeps_partial_outcome.

(* Offline snapshot and volume clone commands confirm only after the
   operation and export complete. Failed delivery retains the whole
   confirmation for stderr, including any reclaim outcome. *)
Definition offline_snapshot_confirmation {Receipt : Type}
    (committed : option Receipt) (exported written flushed : bool) :=
  match committed with
  | Some receipt =>
      if exported then live_export_json_delivery receipt 0 written flushed
      else (1, None)
  | None => (1, None)
  end.

Theorem offline_snapshot_stdout_failure_preserves_committed_outcome {Receipt : Type}
    (receipt : Receipt) written flushed :
  written = false \/ flushed = false ->
  offline_snapshot_confirmation (Some receipt) true written flushed = (1, Some receipt).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Theorem offline_snapshot_cannot_confirm_without_export {Receipt : Type}
    (committed : option Receipt) written flushed :
  offline_snapshot_confirmation committed false written flushed = (1, None).
Proof. now destruct committed. Qed.

Print Assumptions offline_snapshot_stdout_failure_preserves_committed_outcome.
Print Assumptions offline_snapshot_cannot_confirm_without_export.

(* Upgrade can return a complete report with individual feature failures,
   or the read-only preflight can report that no changes were needed. *)
Definition offline_upgrade_report_delivery {Report Failures : Type}
    (report : Report) (failed : list Failures) written flushed :=
  let exit := match failed with nil => 0 | cons _ _ => 1 end in
  live_export_json_delivery (report, failed) exit written flushed.

Theorem offline_upgrade_output_failure_preserves_report_and_failures
    {Report Failures : Type} (report : Report) (failed : list Failures) written flushed :
  written = false \/ flushed = false ->
  offline_upgrade_report_delivery report failed written flushed = (1, Some (report, failed)).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions offline_upgrade_output_failure_preserves_report_and_failures.

(* A dataset setter completes after the Pool claim is released. The
   confirmation applies to both an actual edit and a validated no-op. *)
Definition offline_dataset_set_delivery {Receipt : Type}
    (completed : option Receipt) (released written flushed : bool) :=
  offline_snapshot_confirmation completed released written flushed.

Theorem offline_dataset_set_stdout_failure_keeps_confirmation {Receipt : Type}
    (receipt : Receipt) written flushed :
  written = false \/ flushed = false ->
  offline_dataset_set_delivery (Some receipt) true written flushed = (1, Some receipt).
Proof. apply offline_snapshot_stdout_failure_preserves_committed_outcome. Qed.

Theorem offline_dataset_set_cannot_confirm_while_claim_held {Receipt : Type}
    (completed : option Receipt) written flushed :
  offline_dataset_set_delivery completed false written flushed = (1, None).
Proof. apply offline_snapshot_cannot_confirm_without_export. Qed.

Print Assumptions offline_dataset_set_stdout_failure_keeps_confirmation.
Print Assumptions offline_dataset_set_cannot_confirm_while_claim_held.

(* The owner has already decided whether to attach or detach. Failure to
   deliver its JSON must report that decision, not invent a carrier failure. *)
Inductive FilesystemCarrierOutcome := MountCompleted | UnmountCompleted | CarrierRefused.

Theorem filesystem_carrier_json_output_failure_preserves_outcome
    (outcome : FilesystemCarrierOutcome) owner_exit written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery outcome owner_exit written flushed = (1, Some outcome).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions filesystem_carrier_json_output_failure_preserves_outcome.

(* Human confirmations are also delivered only after the mount or unmount
   completed. A delivery error returns the original confirmation for stderr. *)
Theorem filesystem_carrier_text_output_failure_preserves_confirmation
    {Receipt : Type} (receipt : Receipt) written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery receipt 0 written flushed = (1, Some receipt).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions filesystem_carrier_text_output_failure_preserves_confirmation.

(* An accepted create or resize receipt records the completed mutation and
   any mountpoint or geometry. A delivery error retains that confirmation. *)
Theorem live_dataset_create_or_resize_text_failure_preserves_confirmation
    {Receipt : Type} (receipt : Receipt) written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery receipt 0 written flushed = (1, Some receipt).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_dataset_create_or_resize_text_failure_preserves_confirmation.

(* Report failure preserves both a confirmed deletion's identity and the
   reason for a refusal; it does not change the owner's decision. *)
Inductive DatasetDestroyOutcome (Identity Reason : Type) :=
  | DatasetDeleted : Identity -> DatasetDestroyOutcome Identity Reason
  | DatasetDestroyRefused : Reason -> DatasetDestroyOutcome Identity Reason.

Theorem dataset_destroy_json_output_failure_preserves_outcome {Identity Reason : Type}
    (outcome : DatasetDestroyOutcome Identity Reason) owner_exit written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery outcome owner_exit written flushed = (1, Some outcome).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions dataset_destroy_json_output_failure_preserves_outcome.

(* The root belongs to the pool even when there is no root carrier. Mounting
   and unmounting it don't close the pool or the logical root engine. *)
Inductive RootSession := Detached | Attached.
Definition root_session_after (owned opened : bool) (current : RootSession) :=
  if owned then if opened then Attached else Detached else current.

Theorem root_can_remount_without_reimport :
  root_session_after true true (root_session_after true false Attached) = Attached.
Proof. reflexivity. Qed.

(* The stop request targets the named attachment and keeps the owner and
   siblings alive. Kernel acceptance is not final drain completion. *)
Inductive BlockStop := BusyStop | AcceptedStop | ClosedStop.
Definition may_report_detached exact stop :=
  andb exact (match stop with ClosedStop => true | _ => false end).
Theorem detach_success_requires_exact_attachment_close exact stop :
  may_report_detached exact stop = true -> exact = true /\ stop = ClosedStop.
Proof. now destruct exact, stop. Qed.

(* Both the foreground attach client and the detach caller finish only after
   the named carrier closes. Delivery is a separate CLI result. *)
Definition block_close_confirmation_exit exact stop written flushed :=
  if may_report_detached exact stop && written && flushed then 0 else 1.

Theorem block_close_command_success_requires_close_and_complete_output exact stop written flushed :
  block_close_confirmation_exit exact stop written flushed = 0 ->
  exact = true /\ stop = ClosedStop /\ written = true /\ flushed = true.
Proof. destruct exact, stop, written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions block_close_command_success_requires_close_and_complete_output.

Inductive NativeMountCaller := OperatorMountNative | CanonicalValidation.
Definition may_attempt_native_mount caller exact_identity :=
  match caller with
  | OperatorMountNative => false
  | CanonicalValidation => exact_identity
  end.
Theorem retired_native_command_has_no_route exact_identity :
  may_attempt_native_mount OperatorMountNative exact_identity = false.
Proof. reflexivity. Qed.
Theorem canonical_probe_requires_exact_identity exact_identity :
  may_attempt_native_mount CanonicalValidation exact_identity = true -> exact_identity = true.
Proof. auto. Qed.

Inductive RootRemoval := RequestedDetach | ExternalUnmount.
Definition foreground_owner_exits exit_on_external removal :=
  match removal with
  | RequestedDetach => false
  | ExternalUnmount => exit_on_external
  end.
Theorem managed_detach_keeps_even_a_supervised_owner exit_on_external :
  foreground_owner_exits exit_on_external RequestedDetach = false.
Proof. reflexivity. Qed.

Definition may_set_initial_fuse_options foreground root_requested : bool :=
  andb foreground root_requested.
Theorem initial_fuse_options_require_foreground_root foreground root_requested :
  may_set_initial_fuse_options foreground root_requested = true ->
  foreground = true /\ root_requested = true.
Proof. now destruct foreground, root_requested. Qed.

Definition may_open_canonical_fuse exact_identity read_only edit : bool :=
  andb exact_identity (xorb read_only edit).
Theorem canonical_fuse_requires_one_mode exact_identity read_only edit :
  may_open_canonical_fuse exact_identity read_only edit = true ->
  exact_identity = true /\ read_only <> edit.
Proof. now destruct exact_identity, read_only, edit. Qed.

Definition may_request_rebuild_import foreground mounted read_only singleton : bool :=
  andb foreground (andb mounted (andb read_only singleton)).
Theorem rebuild_import_keeps_read_only_single_survivor foreground mounted read_only singleton :
  may_request_rebuild_import foreground mounted read_only singleton = true ->
  read_only = true /\ singleton = true.
Proof. now destruct foreground, mounted, read_only, singleton. Qed.

Definition may_mutate_filesystem_snapshot exact_dataset exact_carrier carrier_live :=
  andb exact_dataset (andb exact_carrier carrier_live).
Theorem snapshot_mutation_requires_exact_live_carrier exact_dataset exact_carrier carrier_live :
  may_mutate_filesystem_snapshot exact_dataset exact_carrier carrier_live = true ->
  exact_dataset = true /\ exact_carrier = true /\ carrier_live = true.
Proof. now destruct exact_dataset, exact_carrier, carrier_live. Qed.

(* The selected filesystem's mutation guard runs before the bookmark edit.
   A read-only refusal is an operation result, not an unsupported command. *)
Inductive bookmark_gate := BookmarkWritable | BookmarkReadOnly | BookmarkOtherRefusal.
Inductive bookmark_dispatch := RunBookmarkEdit | ReportBookmarkReadOnly | KeepBookmarkError.

Definition dispatch_bookmark_edit gate :=
  match gate with
  | BookmarkWritable => RunBookmarkEdit
  | BookmarkReadOnly => ReportBookmarkReadOnly
  | BookmarkOtherRefusal => KeepBookmarkError
  end.

Theorem read_only_bookmark_gate_reports_refusal_without_edit :
  dispatch_bookmark_edit BookmarkReadOnly = ReportBookmarkReadOnly /\
  dispatch_bookmark_edit BookmarkReadOnly <> RunBookmarkEdit.
Proof. split; [reflexivity | discriminate]. Qed.

Print Assumptions read_only_bookmark_gate_reports_refusal_without_edit.

(* Only create and destroy on the selected filesystem receive the
   filesystem-specific reply. Other sources and operations keep dispatch. *)
Inductive snapshot_edit_operation := CreateSnapshot | DestroySnapshot | OtherSnapshotOperation.

Definition reports_read_only_snapshot_edit operation exact_mounted_source read_only_guard :=
  match operation with
  | CreateSnapshot | DestroySnapshot => exact_mounted_source && read_only_guard
  | OtherSnapshotOperation => false
  end.

Theorem reports_read_only_only_for_selected_filesystem_edit operation selected read_only_guard :
  reports_read_only_snapshot_edit operation selected read_only_guard = true <->
  (operation = CreateSnapshot \/ operation = DestroySnapshot) /\
    selected = true /\ read_only_guard = true.
Proof. destruct operation, selected, read_only_guard; intuition discriminate. Qed.

Print Assumptions reports_read_only_only_for_selected_filesystem_edit.

Definition may_import_under_lease explicit_members authority : bool :=
  andb explicit_members authority.
Theorem remote_frontend_has_no_local_import authority :
  may_import_under_lease false authority = false.
Proof. reflexivity. Qed.

Inductive MountEntrypoint := RetiredPoolMount | FilesystemMount | RegularFileFixture.
Definition may_dispatch_mount entry imported regular_file :=
  match entry with
  | RetiredPoolMount => false
  | FilesystemMount => imported
  | RegularFileFixture => andb (negb imported) regular_file
  end.
Theorem retired_pool_mount_has_no_route imported regular_file :
  may_dispatch_mount RetiredPoolMount imported regular_file = false.
Proof. reflexivity. Qed.
Theorem selected_root_fixture_requires_exported_regular_file imported regular_file :
  may_dispatch_mount RegularFileFixture imported regular_file = true ->
  imported = false /\ regular_file = true.
Proof. now destruct imported, regular_file. Qed.

Inductive ImportOwnerChoice := UserspaceOwner | KernelOwner.
Definition import_owner_available choice :=
  match choice with UserspaceOwner => true | KernelOwner => false end.
Theorem unavailable_kernel_import_cannot_select_userspace :
  import_owner_available KernelOwner = false.
Proof. reflexivity. Qed.

(* Managed import records the root carrier in the filesystem inventory. Its
   registered identity must match the one visible to the owner at admission.
   For removal, replacement, and repair, hold both inventories, preventing a carrier from
   being admitted before the mutation completes. *)
Inductive TopologyCarrier := WritableRoot | ReadOnlyRoot | OtherFilesystem.

Definition managed_topology_admission
    (filesystems : list TopologyCarrier)
    (visible serving closing failed_fs_close block_owned failed_block_close : bool) : bool :=
  match filesystems with
  | WritableRoot :: nil =>
      visible && serving && negb closing && negb failed_fs_close &&
      negb block_owned && negb failed_block_close
  | _ => false
  end%bool.

Theorem managed_topology_requires_exact_sole_writable_root
    filesystems visible serving closing failed_fs_close block_owned failed_block_close :
  managed_topology_admission filesystems visible serving closing failed_fs_close
      block_owned failed_block_close = true <->
  filesystems = (WritableRoot :: nil)%list /\ visible = true /\ serving = true /\
  closing = false /\ failed_fs_close = false /\ block_owned = false /\
  failed_block_close = false.
Proof.
  destruct filesystems as [|carrier [|other siblings]]; try destruct carrier;
    cbn [managed_topology_admission];
    try (split; [intros H | intros [H _]]; discriminate H).
  rewrite !andb_true_iff, !negb_true_iff.
  intuition.
Qed.

Print Assumptions managed_topology_requires_exact_sole_writable_root.

(* These are the only commands that can use the managed-root exception to
   the secondary-mount guard. Rebuild keeps its separate rule. *)
Inductive MountedTopologyCommand := RemoveDevice | ReplaceDevice | RebuildDevice | RepairPool.

Definition uses_managed_root_gate (command : MountedTopologyCommand) : bool :=
  match command with RemoveDevice | ReplaceDevice | RepairPool => true | _ => false end.

Theorem managed_root_exception_excludes_rebuild command :
  uses_managed_root_gate command = true <-> command <> RebuildDevice.
Proof. destruct command; intuition discriminate. Qed.

Theorem managed_relocation_and_repair_share_admission
    command filesystems visible serving closing failed_fs_close block_owned failed_block_close :
  uses_managed_root_gate command = true ->
  (managed_topology_admission filesystems visible serving closing failed_fs_close
       block_owned failed_block_close = true <->
   filesystems = (WritableRoot :: nil)%list /\ visible = true /\ serving = true /\
   closing = false /\ failed_fs_close = false /\ block_owned = false /\
   failed_block_close = false).
Proof. intros _. apply managed_topology_requires_exact_sole_writable_root. Qed.

Print Assumptions managed_root_exception_excludes_rebuild.
Print Assumptions managed_relocation_and_repair_share_admission.

(* An ordinary direct mount has a separate primary. An empty child registry
   does not certify that previously registered children closed cleanly. *)
Definition direct_topology_admission visible no_children failed_fs_close
    blocks_closing block_owned failed_block_close :=
  visible && no_children && negb failed_fs_close &&
  negb blocks_closing && negb block_owned && negb failed_block_close.

Theorem direct_topology_refuses_failed_filesystem_close visible no_children
    blocks_closing block_owned failed_block_close :
  direct_topology_admission visible no_children true
    blocks_closing block_owned failed_block_close = false.
Proof. unfold direct_topology_admission. rewrite andb_false_r. reflexivity. Qed.

Print Assumptions direct_topology_refuses_failed_filesystem_close.

Theorem direct_topology_requires_clean_block_detach visible no_children
    failed_fs_close blocks_closing block_owned failed_block_close :
  direct_topology_admission visible no_children failed_fs_close
    blocks_closing block_owned failed_block_close = true ->
  blocks_closing = false /\ block_owned = false /\ failed_block_close = false.
Proof.
  unfold direct_topology_admission. rewrite !andb_true_iff, !negb_true_iff. tauto.
Qed.

Print Assumptions direct_topology_requires_clean_block_detach.

(* An import admitted as read-only has no repair write authority even if
   a carrier is reported writable. A read-only root also refuses through
   the inventory gate when the import itself was writable. *)
Definition managed_repair_admission import_read_only filesystems
    visible serving closing failed_fs_close block_owned failed_block_close :=
  andb (negb import_read_only)
    (managed_topology_admission filesystems visible serving closing failed_fs_close
       block_owned failed_block_close).

Theorem managed_repair_denies_read_only_owner
    filesystems visible serving closing failed_fs_close block_owned failed_block_close :
  managed_repair_admission true filesystems visible serving closing failed_fs_close
    block_owned failed_block_close = false.
Proof. reflexivity. Qed.

Print Assumptions managed_repair_denies_read_only_owner.

(* Repeating import observes the existing owner, not a remount. A caller
   can request read-only protection or leave the owner's access unchanged. *)
Definition repeat_local_import request_read_only owner_read_only :=
  negb request_read_only || owner_read_only.

Theorem successful_read_only_repeat_requires_read_only_owner owner :
  repeat_local_import true owner = true -> owner = true.
Proof. exact (fun H => H). Qed.

Theorem unrestricted_repeat_accepts_existing_access owner :
  repeat_local_import false owner = true.
Proof. reflexivity. Qed.

Print Assumptions successful_read_only_repeat_requires_read_only_owner.
Print Assumptions unrestricted_repeat_accepts_existing_access.

(* Headless reuse observes the owner without changing its mount inventory.
   A missing root carrier is not enough if a child is still mounted. *)
Definition repeat_headless_import requested root child : bool :=
  negb requested || negb (root || child).

Theorem headless_repeat_requires_no_filesystem_mount root child :
  repeat_headless_import true root child = true -> root = false /\ child = false.
Proof. now destruct root, child. Qed.

Theorem unrestricted_repeat_accepts_existing_mounts root child :
  repeat_headless_import false root child = true.
Proof. reflexivity. Qed.

Print Assumptions headless_repeat_requires_no_filesystem_mount.

(* Discovery selects distinct present leaves from the supplied paths.
   A reachable owner cannot make an unused explicit path admissible. *)
Definition repeat_explicit_import supplied selected request_read_only owner_read_only :=
  Nat.eqb supplied selected && repeat_local_import request_read_only owner_read_only.

Theorem repeat_explicit_import_refuses_unused_path supplied selected requested owner :
  selected < supplied -> repeat_explicit_import supplied selected requested owner = false.
Proof.
  intro H. assert (supplied <> selected) as Different by
    (intros ->; now apply Nat.lt_irrefl in H).
  apply Nat.eqb_neq in Different. now unfold repeat_explicit_import; rewrite Different.
Qed.

Print Assumptions repeat_explicit_import_refuses_unused_path.

(* Report the rejected scan entries before deciding which owner path to use. *)
Section BackgroundImportScan.
  Context {Path Reason : Type}.
  Variable selected : Path -> bool.

  Definition background_import_rejected_entries (scanned : list (Path * Reason)) :=
    filter (fun entry => negb (selected (fst entry))) scanned.

  Theorem background_import_reports_unselected_scan_entry scanned path reason :
    In (path, reason) (background_import_rejected_entries scanned) <->
    In (path, reason) scanned /\ selected path = false.
  Proof.
    unfold background_import_rejected_entries. rewrite filter_In. simpl.
    now rewrite negb_true_iff.
  Qed.
End BackgroundImportScan.

Print Assumptions background_import_reports_unselected_scan_entry.

(* A fresh launcher checks key syntax before creating a mountpoint. The
   child still authenticates the root; reuse does not enter this arm. *)
Definition may_launch_background_import owner_reachable key_present key_well_formed :=
  negb owner_reachable && key_present && key_well_formed.

Theorem missing_or_malformed_key_denies_launch owner present well_formed :
  present = false \/ well_formed = false ->
  may_launch_background_import owner present well_formed = false.
Proof. destruct owner, present, well_formed; cbn; intuition discriminate. Qed.

Print Assumptions missing_or_malformed_key_denies_launch.

(* Replay-key uniqueness is a fresh writer check, not a read-only gate. *)
Definition fresh_import_replay_keys_admitted read_only replay_keys_unique :=
  read_only || replay_keys_unique.

Theorem colliding_replay_keys_deny_background_writer :
  fresh_import_replay_keys_admitted false false = false.
Proof. reflexivity. Qed.

Theorem read_only_background_import_does_not_require_unique_replay_keys unique :
  fresh_import_replay_keys_admitted true unique = true.
Proof. reflexivity. Qed.

Print Assumptions colliding_replay_keys_deny_background_writer.
Print Assumptions read_only_background_import_does_not_require_unique_replay_keys.

(* The launcher knows a declared index is required only for a writer with
   a durable roster. Retained admission remains independent of this check. *)
Definition fresh_import_missing_members_allowed read_only durable_roster complete :=
  read_only || negb durable_roster || complete.

Theorem missing_durable_members_deny_background_writer :
  fresh_import_missing_members_allowed false true false = false.
Proof. reflexivity. Qed.

Theorem read_only_or_legacy_import_bypasses_missing_member_preflight read_only durable_roster complete :
  read_only = true \/ durable_roster = false ->
  fresh_import_missing_members_allowed read_only durable_roster complete = true.
Proof. destruct read_only, durable_roster, complete; cbn; intuition discriminate. Qed.

Print Assumptions missing_durable_members_deny_background_writer.
Print Assumptions read_only_or_legacy_import_bypasses_missing_member_preflight.

(* Foreground startup needs parsed key input before either custody step.
   A valid encoding is not evidence that the disk root authenticates. *)
Definition foreground_import_may_take_custody preflight key_present key_well_formed :=
  preflight && key_present && key_well_formed.

Theorem missing_or_malformed_key_denies_foreground_custody preflight present well_formed :
  present = false \/ well_formed = false ->
  foreground_import_may_take_custody preflight present well_formed = false.
Proof. destruct preflight, present, well_formed; cbn; intuition discriminate. Qed.

Print Assumptions missing_or_malformed_key_denies_foreground_custody.

(* Discovery can rule out a member that is already shorter than its label.
   A fitting discovery size does not establish capacity after reopening. *)
Theorem short_selected_member_denies_foreground_custody
    preflight declared measured key_present key_well_formed :
  measured < declared ->
  foreground_import_may_take_custody
    (preflight && Nat.leb declared measured) key_present key_well_formed = false.
Proof.
  intro H. apply Nat.leb_gt in H.
  unfold foreground_import_may_take_custody. rewrite H, andb_false_r. reflexivity.
Qed.

Print Assumptions short_selected_member_denies_foreground_custody.

(* Compare the transaction groups after label selection, not every copy.
   A mismatch in the selected set must stop startup before custody. *)
Theorem disagreeing_selected_commit_groups_deny_foreground_custody
    preflight oldest newest key_present key_well_formed :
  oldest <> newest ->
  foreground_import_may_take_custody
    (preflight && Nat.eqb oldest newest) key_present key_well_formed = false.
Proof.
  intro H. apply Nat.eqb_neq in H.
  unfold foreground_import_may_take_custody. rewrite H, andb_false_r. reflexivity.
Qed.

Print Assumptions disagreeing_selected_commit_groups_deny_foreground_custody.

(* Claiming the UUID cannot substitute for matching the name on the
   retained member. Both checks precede owner startup. *)
Definition foreground_import_may_start claim retained_uuid retained_name :=
  claim && retained_uuid && retained_name.

Theorem renamed_retained_member_denies_foreground_start claim uuid :
  foreground_import_may_start claim uuid false = false.
Proof. apply andb_false_r. Qed.

Print Assumptions renamed_retained_member_denies_foreground_start.

(* Explicit live routing shares the member-label agreement check with
   import, and also checks identity and committed-root extent containment. *)
Definition explicit_live_dispatch owner_reachable reopened_roster reopened_names
    reopened_states reopened_groups reopened_other_agreement reopened_layouts :=
  owner_reachable && reopened_roster && reopened_names && reopened_states
    && reopened_groups && reopened_other_agreement && reopened_layouts.

Theorem renamed_reopened_member_denies_explicit_live_dispatch states groups agreement layouts :
  explicit_live_dispatch true true false states groups agreement layouts = false.
Proof. reflexivity. Qed.

Theorem invalid_reopened_layout_denies_explicit_live_dispatch :
  explicit_live_dispatch true true true true true true false = false.
Proof. reflexivity. Qed.

Theorem inadmissible_reopened_states_deny_explicit_live_dispatch groups agreement layouts :
  explicit_live_dispatch true true true false groups agreement layouts = false.
Proof. reflexivity. Qed.

Theorem disagreeing_reopened_commit_groups_deny_explicit_live_dispatch agreement layouts :
  explicit_live_dispatch true true true true false agreement layouts = false.
Proof. reflexivity. Qed.

Theorem disagreeing_reopened_label_metadata_denies_explicit_live_dispatch layouts :
  explicit_live_dispatch true true true true true false layouts = false.
Proof. reflexivity. Qed.

Print Assumptions renamed_reopened_member_denies_explicit_live_dispatch.
Print Assumptions invalid_reopened_layout_denies_explicit_live_dispatch.
Print Assumptions inadmissible_reopened_states_deny_explicit_live_dispatch.
Print Assumptions disagreeing_reopened_commit_groups_deny_explicit_live_dispatch.
Print Assumptions disagreeing_reopened_label_metadata_denies_explicit_live_dispatch.

(* Ordinary Linux imports that mount need a usable directory before taking
   custody and again before mounting. Headless imports need neither check. *)
Definition foreground_mount_custody mounted directory_ok :=
  negb mounted || directory_ok.

Definition foreground_mount_start mounted preflight rechecked :=
  foreground_mount_custody mounted preflight && (negb mounted || rechecked).

Theorem invalid_mount_directory_denies_foreground_custody :
  foreground_mount_custody true false = false.
Proof. reflexivity. Qed.

Theorem foreground_mount_still_requires_directory_recheck preflight :
  foreground_mount_start true preflight false = false.
Proof. destruct preflight; reflexivity. Qed.

(* Discovery can describe a partial roster, but every supplied path must
   have a selection. The admission rescan is independent of preflight. *)
Definition foreground_import_setup (selections : list (option nat)) :=
  forallb (fun selected => match selected with Some _ => true | None => false end) selections.

Definition foreground_import_rescan (selected : option nat) (read_at : nat -> bool) :=
  match selected with Some offset => read_at offset | None => false end.

Theorem unused_path_denies_foreground_import_setup selections :
  In None selections -> foreground_import_setup selections = false.
Proof.
  intro Unused. unfold foreground_import_setup.
  destruct forallb eqn:Selected; [|reflexivity].
  rewrite forallb_forall in Selected. specialize (Selected None Unused). discriminate.
Qed.

Theorem absent_rescan_selection_has_no_primary_fallback read_at :
  foreground_import_rescan None read_at = false.
Proof. reflexivity. Qed.

Print Assumptions unused_path_denies_foreground_import_setup.
Print Assumptions absent_rescan_selection_has_no_primary_fallback.

Print Assumptions invalid_mount_directory_denies_foreground_custody.
Print Assumptions foreground_mount_still_requires_directory_recheck.

(* A zero unsupported mask and a supported transform are necessary for
   either route. They do not replace the child's retained-member checks. *)
Definition selected_filesystem_features_supported unsupported encrypted :=
  Nat.eqb unsupported 0 && negb encrypted.

Definition may_reuse_explicit_import owner_reachable unsupported : bool :=
  owner_reachable && selected_filesystem_features_supported unsupported false.

Theorem unsupported_selected_feature_denies_reuse owner unsupported :
  unsupported <> 0 -> may_reuse_explicit_import owner unsupported = false.
Proof.
  intro H. apply Nat.eqb_neq in H.
  unfold may_reuse_explicit_import, selected_filesystem_features_supported.
  rewrite H. now destruct owner.
Qed.

Theorem unsupported_selected_feature_denies_launch unsupported encrypted :
  unsupported <> 0 -> selected_filesystem_features_supported unsupported encrypted = false.
Proof. intro H. apply Nat.eqb_neq in H. unfold selected_filesystem_features_supported. now rewrite H. Qed.

Theorem encrypted_selected_feature_denies_launch unsupported :
  selected_filesystem_features_supported unsupported true = false.
Proof. unfold selected_filesystem_features_supported. now rewrite andb_false_r. Qed.

Print Assumptions unsupported_selected_feature_denies_launch.
Print Assumptions encrypted_selected_feature_denies_launch.

(* Generic member agreement does not imply a supported filesystem
   transform. Filesystem dispatch requires both on the reopened labels. *)
Definition reopened_filesystem_dispatch member_admitted encrypted :=
  member_admitted && negb encrypted.

Theorem encrypted_reopened_member_denies_filesystem_dispatch admitted :
  reopened_filesystem_dispatch admitted true = false.
Proof. apply andb_false_r. Qed.

Print Assumptions encrypted_reopened_member_denies_filesystem_dispatch.

(* A present layout must decode, describe the selected member capacity,
   match the layout produced by its declared policy, and contain the
   selected label's nonempty committed-root extent in its system area.
   This does not add a layout requirement to labels without the extension. *)
Definition selected_layout_usable present decoded capacity_matches policy_matches root_in_system : bool :=
  negb present || (decoded && capacity_matches && policy_matches && root_in_system).

Definition may_reuse_selected_layout owner present decoded capacity_matches policy_matches root_in_system : bool :=
  owner && selected_layout_usable present decoded capacity_matches policy_matches root_in_system.

Theorem invalid_selected_layout_denies_launch decoded capacity_matches policy_matches root_in_system :
  decoded = false \/ capacity_matches = false \/ policy_matches = false \/ root_in_system = false ->
  selected_layout_usable true decoded capacity_matches policy_matches root_in_system = false.
Proof. destruct decoded, capacity_matches, policy_matches, root_in_system; cbn; intuition discriminate. Qed.

Theorem invalid_selected_layout_denies_reuse owner decoded capacity_matches policy_matches root_in_system :
  decoded = false \/ capacity_matches = false \/ policy_matches = false \/ root_in_system = false ->
  may_reuse_selected_layout owner true decoded capacity_matches policy_matches root_in_system = false.
Proof.
  intro Invalid. unfold may_reuse_selected_layout.
  rewrite (invalid_selected_layout_denies_launch _ _ _ _ Invalid). apply andb_false_r.
Qed.

Print Assumptions invalid_selected_layout_denies_launch.
Print Assumptions invalid_selected_layout_denies_reuse.

(* Offline status reports label-derived health only after admission on the
   retained members. Neither this admission nor the layout check reads roots. *)
Definition may_report_offline_health admitted present decoded capacity_matches policy_matches root_in_system : bool :=
  admitted && selected_layout_usable present decoded capacity_matches policy_matches root_in_system.

Theorem offline_health_refuses_root_outside_selected_layout admitted decoded capacity_matches policy_matches :
  may_report_offline_health admitted true decoded capacity_matches policy_matches false = false.
Proof.
  unfold may_report_offline_health.
  rewrite invalid_selected_layout_denies_launch by auto. apply andb_false_r.
Qed.

Print Assumptions offline_health_refuses_root_outside_selected_layout.

(* A nonempty selection agrees on a transaction group exactly when its
   smallest and largest groups agree. Ownership cannot resolve disagreement. *)
Definition selected_commit_groups_agree (oldest newest : nat) : bool :=
  Nat.eqb oldest newest.

Definition may_reuse_commit_group owner oldest newest : bool :=
  owner && selected_commit_groups_agree oldest newest.

Theorem different_selected_commit_groups_deny_reuse owner oldest newest :
  oldest <> newest -> may_reuse_commit_group owner oldest newest = false.
Proof.
  intro H. apply Nat.eqb_neq in H.
  unfold may_reuse_commit_group, selected_commit_groups_agree.
  rewrite H. now destruct owner.
Qed.

Theorem different_selected_commit_groups_deny_launch oldest newest :
  oldest <> newest -> selected_commit_groups_agree oldest newest = false.
Proof. apply Nat.eqb_neq. Qed.

Print Assumptions different_selected_commit_groups_deny_launch.

Definition selected_feature_words_agree incompat ro compat := incompat && ro && compat.

Definition may_reuse_feature_words owner incompat ro compat :=
  owner && selected_feature_words_agree incompat ro compat.

Theorem disagreeing_selected_feature_word_denies_launch incompat ro compat :
  incompat = false \/ ro = false \/ compat = false ->
  selected_feature_words_agree incompat ro compat = false.
Proof. destruct incompat, ro, compat; cbn; intuition discriminate. Qed.

Theorem disagreeing_selected_feature_word_denies_reuse owner incompat ro compat :
  incompat = false \/ ro = false \/ compat = false ->
  may_reuse_feature_words owner incompat ro compat = false.
Proof.
  intro H. unfold may_reuse_feature_words.
  rewrite (disagreeing_selected_feature_word_denies_launch incompat ro compat H).
  now rewrite andb_false_r.
Qed.

Print Assumptions disagreeing_selected_feature_word_denies_launch.

(* Device class is read from the selected label, not inferred from the path. *)
Definition may_reuse_device_classes owner first rest :=
  owner && forallb (Nat.eqb first) rest.

Theorem disagreeing_selected_device_class_denies_launch first rest other :
  In other rest -> first <> other ->
  forallb (Nat.eqb first) rest = false.
Proof.
  intros Hin Hneq.
  destruct (forallb (Nat.eqb first) rest) eqn:Hall; [|reflexivity].
  apply forallb_forall with (x := other) in Hall; [|exact Hin].
  apply Nat.eqb_eq in Hall. contradiction.
Qed.

Theorem disagreeing_selected_device_class_denies_reuse owner first rest other :
  In other rest -> first <> other ->
  may_reuse_device_classes owner first rest = false.
Proof.
  intros Hin Hneq. unfold may_reuse_device_classes.
  rewrite (disagreeing_selected_device_class_denies_launch _ _ _ Hin Hneq).
  apply andb_false_r.
Qed.

Print Assumptions disagreeing_selected_device_class_denies_launch.

(* Fallback selection may find both Active and Exported copies. Both states
   are importable by themselves, but launch and reuse require agreement. *)
Definition selected_pool_state_usable importable states_agree :=
  importable && states_agree.

Definition may_reuse_pool_state owner importable states_agree :=
  owner && selected_pool_state_usable importable states_agree.

Theorem disagreeing_selected_pool_state_denies_launch importable :
  selected_pool_state_usable importable false = false.
Proof. apply andb_false_r. Qed.

Theorem disagreeing_selected_pool_state_denies_reuse owner importable :
  may_reuse_pool_state owner importable false = false.
Proof. destruct owner, importable; reflexivity. Qed.

Print Assumptions disagreeing_selected_pool_state_denies_launch.

(* Equality here covers absence or the exact sequence, kind and payload. *)
Section LifecycleAgreement.
  Context {record : Type}.
  Variable same_record : option record -> option record -> bool.

  Definition may_reuse_lifecycle owner first others :=
    owner && forallb (same_record first) others.

  Theorem disagreeing_selected_lifecycle_denies_launch first others other :
    In other others -> same_record first other = false ->
    forallb (same_record first) others = false.
  Proof.
    intros Present Different.
    destruct (forallb (same_record first) others) eqn:Agrees; [|reflexivity].
    apply forallb_forall with (x := other) in Agrees; congruence.
  Qed.

  Theorem disagreeing_selected_lifecycle_denies_reuse owner first others other :
    In other others -> same_record first other = false ->
    may_reuse_lifecycle owner first others = false.
  Proof.
    intros Present Different. unfold may_reuse_lifecycle.
    rewrite (disagreeing_selected_lifecycle_denies_launch _ _ _ Present Different).
    apply andb_false_r.
  Qed.
End LifecycleAgreement.

Print Assumptions disagreeing_selected_lifecycle_denies_launch.

(* This option cannot proceed to discovery or owner reuse on the userspace
   path. The refusal is independent of request format and existing ownership. *)
Definition import_mode_allowed (kernel range_writes : bool) :=
  kernel || negb range_writes.

Theorem userspace_import_refuses_range_writes :
  import_mode_allowed false true = false.
Proof. reflexivity. Qed.

Print Assumptions userspace_import_refuses_range_writes.

(* Refusal and rendering precede opening a native member or mountpoint. *)
Inductive KernelAccessRoute := KernelReadOnly | KernelRangeWrites | KernelTextRefusal | KernelJsonRefusal.

Definition kernel_access_route (read_only range_writes json : bool) :=
  match read_only, range_writes with
  | true, false => KernelReadOnly
  | false, true => KernelRangeWrites
  | _, _ => if json then KernelJsonRefusal else KernelTextRefusal
  end.

Theorem conflicting_kernel_access_refuses_in_requested_format json :
  kernel_access_route true true json = if json then KernelJsonRefusal else KernelTextRefusal.
Proof. reflexivity. Qed.

Print Assumptions conflicting_kernel_access_refuses_in_requested_format.

(* A local import refusal can carry the discovered identity before an
   owner exists, but only after selection and the caller's name agree. *)
Definition import_refusal_identity {UUID : Type} (discovered : option UUID)
    exact_members name_matches :=
  if exact_members && name_matches then discovered else None.

Theorem import_refusal_identity_requires_confirmed_selection {UUID : Type}
    discovered exact_members name_matches (uuid : UUID) :
  import_refusal_identity discovered exact_members name_matches = Some uuid <->
  discovered = Some uuid /\ exact_members = true /\ name_matches = true.
Proof. destruct exact_members, name_matches; cbn; intuition discriminate. Qed.

Print Assumptions import_refusal_identity_requires_confirmed_selection.

(* A local JSON refusal leaves stderr alone if stdout accepted the report.
   A failed write or flush sends the original reason to stderr. *)
Definition import_refusal_stderr {Reason : Type} (reason : Reason)
    written flushed :=
  if written && flushed then None else Some reason.

Theorem import_refusal_output_failure_keeps_reason {Reason : Type}
    (reason : Reason) written flushed :
  import_refusal_stderr reason written flushed = Some reason <->
  written = false \/ flushed = false.
Proof. destruct written, flushed; cbn; intuition discriminate. Qed.

Print Assumptions import_refusal_output_failure_keeps_reason.

(* There is no bounded verifier route. Presence of a parsed limit alone
   refuses, independently of whether it resolves to an integer byte count. *)
Definition integrity_check_full_scope records bytes := negb (records || bytes).

Theorem integrity_check_admits_only_without_limits records bytes :
  integrity_check_full_scope records bytes = true <-> records = false /\ bytes = false.
Proof. destruct records, bytes; cbn; intuition discriminate. Qed.

Print Assumptions integrity_check_admits_only_without_limits.

(* Only a collected verifier report can identify an inspected Pool. A
   refusal or discovery candidate alone supplies no report identity. *)
Definition offline_integrity_report_identity
    (collected : option (nat * nat)) (claim_released : bool) :=
  if claim_released then collected else None.

Theorem offline_integrity_identity_comes_from_collected_report collected released identity :
  offline_integrity_report_identity collected released = Some identity ->
  collected = Some identity /\ released = true.
Proof. destruct released; simpl; intuition discriminate. Qed.

Print Assumptions offline_integrity_identity_comes_from_collected_report.

(* Offline readers, including integrity verification and property reads,
   cannot inspect the exported Pool until their metadata directory is ready. *)
Inductive offline_read_setup_result := InspectExportedPool | RefuseOfflineReadJson | RefuseOfflineReadText.

Definition offline_read_setup prepared json :=
  if prepared : bool then InspectExportedPool
  else if json : bool then RefuseOfflineReadJson else RefuseOfflineReadText.

Theorem failed_metadata_setup_refuses_offline_read_in_requested_format json :
  offline_read_setup false json =
  (if json then RefuseOfflineReadJson else RefuseOfflineReadText).
Proof. reflexivity. Qed.

Print Assumptions failed_metadata_setup_refuses_offline_read_in_requested_format.

(* Offline snapshot mutations and local block guest startup prepare their
   metadata directory before acquiring an ordinary import claim. A live
   snapshot route does not use offline preparation. *)
Definition offline_claim_after_setup routed_live prepared :=
  negb routed_live && prepared.

Theorem failed_setup_takes_no_offline_claim routed_live :
  offline_claim_after_setup routed_live false = false.
Proof. unfold offline_claim_after_setup. apply andb_false_r. Qed.

Theorem live_snapshot_route_takes_no_offline_claim prepared :
  offline_claim_after_setup true prepared = false.
Proof. reflexivity. Qed.

Print Assumptions failed_setup_takes_no_offline_claim.

(* Mount requires an expressible mountpoint and no kernel-only option.
   Both mount and unmount require a valid dataset target; unmount has no
   mountpoint or mount-mode option to check. *)
Inductive mount_preflight_result := RouteUserspaceMount | RefuseMountJson | RefuseMountText.
Definition userspace_mount_preflight range_writes path_expressible target_valid (json : bool) :=
  if import_mode_allowed false range_writes && path_expressible && target_valid then RouteUserspaceMount
  else if json then RefuseMountJson else RefuseMountText.

Theorem userspace_mount_json_refuses_invalid_request range_writes path_expressible target_valid :
  range_writes = true \/ path_expressible = false \/ target_valid = false ->
  userspace_mount_preflight range_writes path_expressible target_valid true = RefuseMountJson.
Proof. destruct range_writes, path_expressible, target_valid; cbn; intuition discriminate. Qed.

Theorem invalid_userspace_mount_target_never_routes range_writes path_expressible json :
  userspace_mount_preflight range_writes path_expressible false json =
  (if json then RefuseMountJson else RefuseMountText).
Proof. destruct range_writes, path_expressible, json; reflexivity. Qed.

Print Assumptions userspace_mount_json_refuses_invalid_request.
Print Assumptions invalid_userspace_mount_target_never_routes.

(* Mount-table admission is about the canonical host target, not its input
   spelling. An occupied equivalent path must refuse before FUSE starts. *)
Definition userspace_mount_directory_preflight target_valid canonical_occupied :=
  target_valid && negb canonical_occupied.

Theorem canonical_occupied_mountpoint_never_starts_fuse target_valid :
  userspace_mount_directory_preflight target_valid true = false.
Proof. destruct target_valid; reflexivity. Qed.

Theorem vacant_valid_mountpoint_can_start_fuse :
  userspace_mount_directory_preflight true false = true.
Proof. reflexivity. Qed.

Print Assumptions canonical_occupied_mountpoint_never_starts_fuse.
Print Assumptions vacant_valid_mountpoint_can_start_fuse.

(* Only fresh startup can create a mount directory. Compare the original
   parent before preparing that directory; reuse keeps its own alias check. *)
Inductive background_mount_route := ReuseOwner | RefuseParent | PrepareDirectory.
Definition choose_background_mount_route (live_owner plain_parent : bool) :=
  if live_owner then ReuseOwner
  else if plain_parent then PrepareDirectory else RefuseParent.

Theorem fresh_startup_does_not_prepare_through_a_parent_alias :
  choose_background_mount_route false false = RefuseParent.
Proof. reflexivity. Qed.

Theorem existing_owner_reuse_does_not_prepare_a_mount_directory plain_parent :
  choose_background_mount_route true plain_parent = ReuseOwner.
Proof. reflexivity. Qed.

Print Assumptions fresh_startup_does_not_prepare_through_a_parent_alias.
Print Assumptions existing_owner_reuse_does_not_prepare_a_mount_directory.

(* Rename first validates the selected source. A valid source on a read-only
   live Pool cannot reach the catalog publication path. *)
Inductive live_rename_route := RejectSource | RefuseReadOnlyPool | CheckAndPublishRename.
Definition choose_live_rename_route (source_valid pool_read_only : bool) :=
  if source_valid then
    if pool_read_only then RefuseReadOnlyPool else CheckAndPublishRename
  else RejectSource.

Theorem read_only_live_rename_never_publishes source_valid :
  choose_live_rename_route source_valid true <> CheckAndPublishRename.
Proof. destruct source_valid; discriminate. Qed.

Theorem live_rename_preserves_invalid_source_refusal pool_read_only :
  choose_live_rename_route false pool_read_only = RejectSource.
Proof. reflexivity. Qed.

Print Assumptions read_only_live_rename_never_publishes.
Print Assumptions live_rename_preserves_invalid_source_refusal.

(* A live reply and admitted exported member labels can each report health,
   but label inspection is not live or Store evidence. Without either result
   the CLI cannot report health. *)
Inductive pool_health_evidence := OwnerHealth | ExportedLabelHealth | NoHealth.
Definition pool_health_source live_reply admitted_exported_labels :=
  if live_reply : bool then OwnerHealth
  else if admitted_exported_labels : bool then ExportedLabelHealth else NoHealth.

Theorem exported_pool_health_requires_label_admission live_reply admitted :
  pool_health_source live_reply admitted = ExportedLabelHealth <->
  live_reply = false /\ admitted = true.
Proof. destruct live_reply, admitted; cbn; intuition discriminate. Qed.

Print Assumptions exported_pool_health_requires_label_admission.

(* A cached identity locates the endpoint, but only a successful status
   reply can corroborate that candidate. There is no row from the cache alone. *)
Definition lists_pool success (expected : nat * nat) (reply : option (nat * nat)) :=
  match reply with
  | Some actual => success && Nat.eqb (fst expected) (fst actual) &&
                   Nat.eqb (snd expected) (snd actual)
  | None => false
  end.

Theorem pool_list_requires_matching_live_identity success expected reply :
  lists_pool success expected reply = true -> success = true /\ reply = Some expected.
Proof.
  destruct expected as [name uuid], reply as [[name' uuid']|]; simpl; [|discriminate].
  rewrite !andb_true_iff, !Nat.eqb_eq. intros [[H ->] ->]. auto.
Qed.

Print Assumptions pool_list_requires_matching_live_identity.

(* A one-shot status may request an activity-only report. A field counts
   as confirmation only if the decoded report contains Boolean true. *)
Definition live_status_report success expected reply cache_requested cache_confirmed
    activity_requested activity_confirmed :=
  lists_pool success expected reply && (negb cache_requested || cache_confirmed) &&
  (negb activity_requested || activity_confirmed).

Theorem live_activity_status_requires_both_scope_markers expected reply cache activity :
  live_status_report true expected reply true cache true activity = true ->
  reply = Some expected /\ cache = true /\ activity = true.
Proof.
  unfold live_status_report. simpl. rewrite !andb_true_iff.
  intros [[Pool Cache] Activity].
  now apply pool_list_requires_matching_live_identity in Pool as [_ Identity].
Qed.

Theorem non_activity_status_ignores_activity_marker success expected reply cache confirmed left right :
  live_status_report success expected reply cache confirmed false left =
  live_status_report success expected reply cache confirmed false right.
Proof. reflexivity. Qed.

Print Assumptions live_activity_status_requires_both_scope_markers.
Print Assumptions non_activity_status_ignores_activity_marker.

(* Discovery can read only a regular file on the opened descriptor. An
   absent path and an opened special file do not provide manifest bytes. *)
Inductive owner_manifest_file := ManifestAbsent | ManifestSpecial | ManifestRegular.
Inductive owner_manifest_action := SkipManifest | RefuseManifest | ReadManifest.

Definition owner_manifest_action_for opened :=
  match opened with
  | ManifestAbsent => SkipManifest
  | ManifestSpecial => RefuseManifest
  | ManifestRegular => ReadManifest
  end.

Theorem owner_manifest_read_requires_regular_file opened :
  owner_manifest_action_for opened = ReadManifest -> opened = ManifestRegular.
Proof. now destruct opened. Qed.

Print Assumptions owner_manifest_read_requires_regular_file.

(* The publisher and the reader admit the same encoded length. The reader
   checks one extra byte, so a valid prefix cannot hide an oversized file. *)
Definition owner_manifest_size_allowed length limit := Nat.leb length limit.

Theorem oversized_manifest_prefix_cannot_be_accepted length limit :
  limit < length -> owner_manifest_size_allowed (Nat.min length (S limit)) limit = false.
Proof.
  intro TooLong. assert (S limit <= length) as Bound by exact TooLong.
  rewrite Nat.min_r by exact Bound. unfold owner_manifest_size_allowed.
  apply Nat.leb_gt. apply Nat.lt_succ_diag_r.
Qed.

Print Assumptions oversized_manifest_prefix_cannot_be_accepted.

(* A full owner queue is not an absent endpoint or a verified inventory row.
   Keep earlier rows, record the error, and continue the inventory. *)
Inductive inventory_connection := InventoryAbsent | InventoryBusy | InventoryConnected.

Definition inventory_connection_step (connection : inventory_connection) (rows errors : nat) :=
  match connection with
  | InventoryAbsent => (rows, errors, false)
  | InventoryBusy => (rows, S errors, false)
  | InventoryConnected => (rows, errors, true)
  end.

Theorem busy_inventory_connection_preserves_rows_and_records_error rows errors :
  inventory_connection_step InventoryBusy rows errors = (rows, S errors, false).
Proof. reflexivity. Qed.

Print Assumptions busy_inventory_connection_preserves_rows_and_records_error.

(* A full queue is not evidence that a same-name owner is absent. Any
   matching busy probe prevents selection, even with one reachable UUID. *)
Definition name_only_owner_selection matching_busy (reachable : list nat) :=
  if matching_busy : bool then None
  else match reachable with cons id nil => Some id | _ => None end.

Theorem busy_name_only_lookup_never_selects_sibling reachable :
  name_only_owner_selection true reachable = None.
Proof. reflexivity. Qed.

Print Assumptions busy_name_only_lookup_never_selects_sibling.

(* Optional name-only preflight permits its no-owner diagnostic only on
   absence. A full queue is a separate refusal, not an offline transition. *)
Inductive named_owner_preflight := NoOwnerEvidence | RefuseBusyOwner | ContinueOwnerLookup.

Definition named_owner_preflight_for observation :=
  match observation with
  | InventoryAbsent => NoOwnerEvidence
  | InventoryBusy => RefuseBusyOwner
  | InventoryConnected => ContinueOwnerLookup
  end.

Theorem busy_named_owner_preflight_refuses_without_fallback :
  named_owner_preflight_for InventoryBusy = RefuseBusyOwner.
Proof. reflexivity. Qed.

Print Assumptions busy_named_owner_preflight_refuses_without_fallback.

(* An exact busy owner stops the command rather than entering the absent
   path. Dispatch must check again because the queue may fill after preflight. *)
Inductive exact_owner_route := ExactOwnerRefuse | ExactOwnerSend | ExactOwnerCheckOffline.

Definition exact_owner_queue_route preflight after_preflight :=
  match preflight, after_preflight with
  | InventoryBusy, _ => ExactOwnerRefuse
  | InventoryAbsent, _ => ExactOwnerCheckOffline
  | InventoryConnected, InventoryConnected => ExactOwnerSend
  | InventoryConnected, _ => ExactOwnerRefuse
  end.

Theorem busy_exact_owner_preflight_never_falls_back dispatch :
  exact_owner_queue_route InventoryBusy dispatch = ExactOwnerRefuse.
Proof. reflexivity. Qed.

Theorem busy_exact_owner_dispatch_never_sends :
  exact_owner_queue_route InventoryConnected InventoryBusy = ExactOwnerRefuse.
Proof. reflexivity. Qed.

Print Assumptions busy_exact_owner_preflight_never_falls_back.
Print Assumptions busy_exact_owner_dispatch_never_sends.

(* A connected owner's exchange has one deadline. Completion at or after
   the deadline records an error without adding a row. *)
Definition inventory_reply_step (now deadline rows errors : nat) :=
  if Nat.ltb now deadline then (rows, errors, true) else (rows, S errors, false).

Theorem late_inventory_reply_preserves_rows_and_records_error now deadline rows errors :
  deadline <= now -> inventory_reply_step now deadline rows errors = (rows, S errors, false).
Proof.
  intro Late. apply Nat.ltb_ge in Late. unfold inventory_reply_step. now rewrite Late.
Qed.

Print Assumptions late_inventory_reply_preserves_rows_and_records_error.

Definition live_inventory_json_success no_owner_errors written flushed :=
  no_owner_errors && written && flushed.

Theorem live_inventory_json_success_requires_finished_stdout no_owner_errors written flushed :
  live_inventory_json_success no_owner_errors written flushed = true ->
  no_owner_errors = true /\ written = true /\ flushed = true.
Proof. unfold live_inventory_json_success. rewrite !andb_true_iff. tauto. Qed.

Print Assumptions live_inventory_json_success_requires_finished_stdout.

(* Pool list keeps discovering owners after the first failed text write. The
   output status and the collected owner diagnostics are independent. *)
Definition live_pool_list_text_delivery {Error : Type}
    (errors : list Error) written flushed :=
  (live_inventory_json_success (match errors with nil => true | _ => false end) written flushed, errors).

Theorem live_pool_list_text_output_failure_preserves_diagnostics {Error : Type}
    (errors : list Error) written flushed :
  written = false \/ flushed = false ->
  live_pool_list_text_delivery errors written flushed = (false, errors).
Proof. destruct written, flushed, errors; simpl; intuition discriminate. Qed.

Print Assumptions live_pool_list_text_output_failure_preserves_diagnostics.

(* Aggregate status also writes separators. A failure at any of these
   output boundaries leaves all owner diagnostics available. *)
Definition aggregate_pool_status_text_delivery {Error : Type}
    (errors : list Error) reports separators flushed :=
  live_pool_list_text_delivery errors (reports && separators) flushed.

Theorem aggregate_pool_status_text_failure_preserves_diagnostics {Error : Type}
    (errors : list Error) reports separators flushed :
  reports = false \/ separators = false \/ flushed = false ->
  aggregate_pool_status_text_delivery errors reports separators flushed = (false, errors).
Proof.
  unfold aggregate_pool_status_text_delivery.
  intros [-> | [-> | ->]]; apply live_pool_list_text_output_failure_preserves_diagnostics;
    try (left; reflexivity); try (left; apply andb_false_r); now right.
Qed.

Print Assumptions aggregate_pool_status_text_failure_preserves_diagnostics.

(* Dataset inventory uses the same output state for owner reports, separators,
   and the empty report. A successful command needs all attempted writes and
   the final flush, as well as an empty owner diagnostic list. *)
Theorem aggregate_dataset_inventory_text_success_requires_delivery {Error : Type}
    (errors : list Error) reports separators flushed :
  aggregate_pool_status_text_delivery errors reports separators flushed = (true, errors) ->
  errors = nil /\ reports = true /\ separators = true /\ flushed = true.
Proof. destruct errors, reports, separators, flushed; simpl; intuition discriminate. Qed.

Print Assumptions aggregate_dataset_inventory_text_success_requires_delivery.

Definition live_direct_status_available now deadline identified :=
  Nat.ltb now deadline && identified.

Theorem live_direct_status_requires_timely_identified_reply now deadline identified :
  live_direct_status_available now deadline identified = true ->
  now < deadline /\ identified = true.
Proof.
  unfold live_direct_status_available. now rewrite andb_true_iff, Nat.ltb_lt.
Qed.

Print Assumptions live_direct_status_requires_timely_identified_reply.

(* Direct status, properties, scoped inventory, scrub, integrity and repair
   share the checked output path. Like export and repair, a confirmed
   device or dataset change, including setting or clearing a property,
   is reported separately from stdout delivery. *)
Definition live_report_json_exit owner_exit written flushed :=
  if written && flushed then owner_exit else 1.

Theorem live_report_json_success_requires_complete_output owner_exit written flushed :
  live_report_json_exit owner_exit written flushed = 0 ->
  owner_exit = 0 /\ written = true /\ flushed = true.
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions live_report_json_success_requires_complete_output.

Theorem live_report_json_preserves_owner_exit_only_after_flush owner_exit written flushed :
  (written && flushed) = false -> live_report_json_exit owner_exit written flushed = 1.
Proof. unfold live_report_json_exit. now intros ->. Qed.

Print Assumptions live_report_json_preserves_owner_exit_only_after_flush.

Theorem live_report_json_delivers_owner_exit_after_flush owner_exit written flushed :
  (written && flushed) = true -> live_report_json_exit owner_exit written flushed = owner_exit.
Proof. unfold live_report_json_exit. now intros ->. Qed.

Print Assumptions live_report_json_delivers_owner_exit_after_flush.

(* EOF can leave parseable JSON but cannot complete a newline-framed reply. *)
Definition live_owner_reply_accepted terminated valid := terminated && valid.

Theorem live_owner_reply_requires_terminator terminated valid :
  live_owner_reply_accepted terminated valid = true -> terminated = true.
Proof. unfold live_owner_reply_accepted. rewrite andb_true_iff. tauto. Qed.

Print Assumptions live_owner_reply_requires_terminator.

(* A scoped live dataset list publishes rows only after a complete,
   validated reply in the connected readout window. A late reply is
   unavailable even when its frame and contents would otherwise be valid. *)
Definition scoped_live_inventory_available now deadline terminated valid :=
  live_direct_status_available now deadline (live_owner_reply_accepted terminated valid).

Theorem scoped_live_inventory_requires_timely_complete_reply now deadline terminated valid :
  scoped_live_inventory_available now deadline terminated valid = true <->
  now < deadline /\ terminated = true /\ valid = true.
Proof.
  unfold scoped_live_inventory_available, live_direct_status_available, live_owner_reply_accepted.
  now rewrite !andb_true_iff, Nat.ltb_lt.
Qed.

Theorem late_scoped_live_inventory_is_unavailable now deadline terminated valid :
  deadline <= now -> scoped_live_inventory_available now deadline terminated valid = false.
Proof.
  intro Late. unfold scoped_live_inventory_available, live_direct_status_available.
  apply Nat.ltb_ge in Late. now rewrite Late.
Qed.

Print Assumptions scoped_live_inventory_requires_timely_complete_reply.
Print Assumptions late_scoped_live_inventory_is_unavailable.

(* Live snapshot inventory and hold inspection use the connected readout
   budget. A hold mutation waits for its ordinary receipt. *)
Inductive snapshot_readout_request := ListSnapshots | ReadHolds | AddHold | ReleaseHold.

Definition snapshot_reply_available operation now deadline terminated valid :=
  match operation with
  | ListSnapshots | ReadHolds => scoped_live_inventory_available now deadline terminated valid
  | AddHold | ReleaseHold => live_owner_reply_accepted terminated valid
  end.

Theorem late_snapshot_holds_reply_is_unavailable now deadline terminated valid :
  deadline <= now -> snapshot_reply_available ReadHolds now deadline terminated valid = false.
Proof. apply late_scoped_live_inventory_is_unavailable. Qed.

Theorem snapshot_hold_mutation_receipts_do_not_use_the_readout_deadline operation now deadline :
  operation <> ListSnapshots -> operation <> ReadHolds ->
  snapshot_reply_available operation now deadline true true = true.
Proof. destruct operation; intuition discriminate. Qed.

Theorem snapshot_list_requires_timely_complete_reply now deadline terminated valid :
  snapshot_reply_available ListSnapshots now deadline terminated valid = true <->
  now < deadline /\ terminated = true /\ valid = true.
Proof. apply scoped_live_inventory_requires_timely_complete_reply. Qed.

Print Assumptions snapshot_list_requires_timely_complete_reply.
Print Assumptions late_snapshot_holds_reply_is_unavailable.
Print Assumptions snapshot_hold_mutation_receipts_do_not_use_the_readout_deadline.

(* A connected property read has one deadline, as for live inventory.
   Property writes still require an ordinary complete receipt. *)
Inductive property_operation := GetProperty | ListProperties | SetProperty.

Definition property_reply_available operation now deadline terminated valid :=
  match operation with
  | GetProperty | ListProperties => scoped_live_inventory_available now deadline terminated valid
  | SetProperty => live_owner_reply_accepted terminated valid
  end.

Theorem live_property_reads_require_timely_complete_reply operation now deadline terminated valid :
  operation <> SetProperty ->
  (property_reply_available operation now deadline terminated valid = true <->
   now < deadline /\ terminated = true /\ valid = true).
Proof. destruct operation; intros; try contradiction;
  apply scoped_live_inventory_requires_timely_complete_reply. Qed.

Theorem live_property_write_keeps_ordinary_receipt now deadline terminated valid :
  property_reply_available SetProperty now deadline terminated valid =
  live_owner_reply_accepted terminated valid.
Proof. reflexivity. Qed.

Print Assumptions live_property_reads_require_timely_complete_reply.
Print Assumptions live_property_write_keeps_ordinary_receipt.

(* Decoding and dispatch require a complete request frame, even when the
   bytes preceding EOF form a valid request. *)
Definition live_owner_request_dispatch terminated valid := terminated && valid.

Theorem unterminated_live_owner_request_never_dispatches valid :
  live_owner_request_dispatch false valid = false.
Proof. reflexivity. Qed.

Print Assumptions unterminated_live_owner_request_never_dispatches.

(* The cutoff counts the entire frame; the extra observed byte distinguishes
   a valid exact fit from a frame whose length exceeds the limit. *)
Definition bounded_live_owner_request_dispatch length limit terminated valid :=
  Nat.leb (Nat.min length (S limit)) limit && live_owner_request_dispatch terminated valid.

Theorem oversized_live_owner_request_never_dispatches length limit terminated valid :
  limit < length -> bounded_live_owner_request_dispatch length limit terminated valid = false.
Proof.
  intro TooLong. unfold bounded_live_owner_request_dispatch.
  rewrite Nat.min_r by exact TooLong.
  assert (Nat.leb (S limit) limit = false) as Over by (apply Nat.leb_gt; apply Nat.lt_succ_diag_r).
  now rewrite Over.
Qed.

Print Assumptions oversized_live_owner_request_never_dispatches.

(* Partial reads keep the same deadline. A late frame cannot enter dispatch
   even if it is otherwise valid and complete. *)
Definition timely_live_owner_request_dispatch now deadline framed :=
  Nat.ltb now deadline && framed.

Theorem late_live_owner_request_never_dispatches now deadline framed :
  deadline <= now -> timely_live_owner_request_dispatch now deadline framed = false.
Proof.
  intro Late. apply Nat.ltb_ge in Late. unfold timely_live_owner_request_dispatch.
  now rewrite Late.
Qed.

Print Assumptions late_live_owner_request_never_dispatches.

(* Startup or dispatch does not start the reply drain clock. Only a reply
   writer observing shutdown starts it; further progress keeps that deadline. *)
Definition live_reply_drain_deadline (previous : option nat) shutting_down now budget :=
  match previous with
  | Some deadline => Some deadline
  | None => if shutting_down : bool then Some (now + budget) else None
  end.

Definition may_continue_live_reply now deadline :=
  match deadline with None => true | Some stop => Nat.ltb now stop end.

Theorem live_reply_progress_cannot_extend_drain stop shutting_down now budget :
  live_reply_drain_deadline (Some stop) shutting_down now budget = Some stop.
Proof. reflexivity. Qed.

Theorem expired_live_reply_drain_stops_writes now stop :
  stop <= now -> may_continue_live_reply now (Some stop) = false.
Proof. simpl. apply Nat.ltb_ge. Qed.

Print Assumptions live_reply_progress_cannot_extend_drain.
Print Assumptions expired_live_reply_drain_stops_writes.

(* Reporting live status uses the same reply identity gate, plus the
   requested projection. A malformed human projection supplies no facts. *)
Definition live_pool_status_facts success expected reply projection :=
  lists_pool success expected reply && projection.

Theorem live_pool_status_facts_require_matching_live_identity success expected reply projection :
  live_pool_status_facts success expected reply projection = true ->
  success = true /\ reply = Some expected /\ projection = true.
Proof.
  unfold live_pool_status_facts. rewrite andb_true_iff. intros [Matches Projection].
  apply pool_list_requires_matching_live_identity in Matches. tauto.
Qed.

Print Assumptions live_pool_status_facts_require_matching_live_identity.

(* Status, import and export refusals project only recognized diagnostic
   fields, not status facts or completion receipts. *)
Definition live_error_diagnostics (diagnostic : nat -> bool) fields := filter diagnostic fields.

Theorem live_error_diagnostics_do_not_publish_result_fields diagnostic fields field :
  In field (live_error_diagnostics diagnostic fields) -> diagnostic field = true.
Proof.
  unfold live_error_diagnostics. rewrite filter_In. tauto.
Qed.

Print Assumptions live_error_diagnostics_do_not_publish_result_fields.

(* Scrub findings need the selected Pool even when the report failed. The
   legacy Pool name field must agree with the structured identity. *)
Definition live_pool_scrub_report expected reply legacy_name :=
  lists_pool true expected reply && Nat.eqb (fst expected) legacy_name.

Theorem live_scrub_findings_require_matching_identity expected reply legacy_name :
  live_pool_scrub_report expected reply legacy_name = true ->
  reply = Some expected /\ legacy_name = fst expected.
Proof.
  unfold live_pool_scrub_report. rewrite andb_true_iff, Nat.eqb_eq.
  intros [Matches Name]. apply pool_list_requires_matching_live_identity in Matches.
  intuition congruence.
Qed.

Print Assumptions live_scrub_findings_require_matching_identity.

Definition live_mounted_pool_scrub_report expected reply legacy_name mounted_read_only success pass :=
  live_pool_scrub_report expected reply legacy_name && mounted_read_only && Bool.eqb success pass.

Theorem live_mounted_pool_scrub_requires_matching_scope_and_verdict
    expected reply legacy_name mounted_read_only success pass :
  live_mounted_pool_scrub_report expected reply legacy_name mounted_read_only success pass = true ->
  reply = Some expected /\ legacy_name = fst expected /\ mounted_read_only = true /\ success = pass.
Proof.
  unfold live_mounted_pool_scrub_report. rewrite !andb_true_iff, Bool.eqb_true_iff.
  intros [[Pool Scope] Verdict]. apply live_scrub_findings_require_matching_identity in Pool. tauto.
Qed.

Print Assumptions live_mounted_pool_scrub_requires_matching_scope_and_verdict.

Definition live_committed_volume_scrub_report expected reply legacy_name requested reported
    committed_read_only success pass error_matches :=
  live_pool_scrub_report expected reply legacy_name && Nat.eqb requested reported &&
  committed_read_only && Bool.eqb success pass && error_matches.

Theorem live_committed_volume_scrub_requires_exact_target_and_verdict
    expected reply legacy_name requested reported committed_read_only success pass error_matches :
  live_committed_volume_scrub_report expected reply legacy_name requested reported
    committed_read_only success pass error_matches = true ->
  reply = Some expected /\ legacy_name = fst expected /\ requested = reported /\
  committed_read_only = true /\ pass = success /\ error_matches = true.
Proof.
  unfold live_committed_volume_scrub_report. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[[[Pool Target] Scope] Verdict] Error].
  apply live_scrub_findings_require_matching_identity in Pool as [Identity Legacy].
  repeat split; try assumption.
  symmetry. apply Bool.eqb_true_iff. exact Verdict.
Qed.

Print Assumptions live_committed_volume_scrub_requires_exact_target_and_verdict.

(* Snapshot reports have one of two selector fields. Compare the selected
   field against the requested selector in that report's spelling. *)
Definition live_snapshot_scrub_report expected reply legacy_name filesystem_target volume_target
    filesystem_reply volume_reply success reported_pass :=
  live_pool_scrub_report expected reply legacy_name &&
  (match filesystem_reply, volume_reply with
  | Some actual, None => Nat.eqb filesystem_target actual
  | None, Some actual => Nat.eqb volume_target actual
  | _, _ => false
  end) && Bool.eqb success reported_pass.

Theorem live_snapshot_scrub_requires_exact_target_and_verdict
    expected reply legacy_name filesystem_target volume_target filesystem_reply volume_reply
    success reported_pass :
  live_snapshot_scrub_report expected reply legacy_name filesystem_target volume_target
    filesystem_reply volume_reply success reported_pass = true ->
  reply = Some expected /\ legacy_name = fst expected /\ reported_pass = success /\
    ((filesystem_reply = Some filesystem_target /\ volume_reply = None) \/
     (filesystem_reply = None /\ volume_reply = Some volume_target)).
Proof.
  unfold live_snapshot_scrub_report. rewrite !andb_true_iff.
  intros [[Pool Target] Verdict].
  apply live_scrub_findings_require_matching_identity in Pool as [Identity Name].
  assert (reported_pass = success) as Pass by (symmetry; now apply Bool.eqb_true_iff).
  split; [exact Identity|]. split; [exact Name|]. split; [exact Pass|].
  destruct filesystem_reply as [filesystem|], volume_reply as [volume|]; try discriminate.
  - left. apply Nat.eqb_eq in Target. now subst filesystem.
  - right. apply Nat.eqb_eq in Target. now subst volume.
Qed.

Print Assumptions live_snapshot_scrub_requires_exact_target_and_verdict.

(* None is the all-property selector. A report must have the requested
   shape (a nonempty row array, or a single named property with a value). *)
Definition live_snapshot_property_report expected reply legacy_name (target reported : nat)
    (requested returned : option nat) (valid_shape : bool) :=
  live_pool_scrub_report expected reply legacy_name && Nat.eqb target reported &&
  match requested, returned with
  | None, None => valid_shape
  | Some property, Some actual => Nat.eqb property actual && valid_shape
  | _, _ => false
  end.

Theorem live_snapshot_property_report_requires_exact_pool_target_and_selection
    expected reply legacy_name target reported requested returned valid_shape :
  live_snapshot_property_report expected reply legacy_name target reported
    requested returned valid_shape = true ->
  reply = Some expected /\ legacy_name = fst expected /\ target = reported /\
  requested = returned /\ valid_shape = true.
Proof.
  unfold live_snapshot_property_report. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[Pool Target] Shape].
  apply live_scrub_findings_require_matching_identity in Pool as [Identity Legacy].
  destruct requested, returned; try discriminate.
  - apply andb_true_iff in Shape as [Property Shape]. apply Nat.eqb_eq in Property.
    subst. intuition congruence.
  - intuition congruence.
Qed.

Print Assumptions live_snapshot_property_report_requires_exact_pool_target_and_selection.

(* A nonzero snapshot property reply is a typed refusal, not a row report.
   Optional diagnostic detail may not carry property values or success. *)
Definition live_snapshot_property_refusal failed typed_error valid_detail property_values reports_success :=
  failed && typed_error && valid_detail && negb property_values && negb reports_success.

Theorem live_snapshot_property_refusal_requires_error_without_values
    failed typed_error valid_detail property_values reports_success :
  live_snapshot_property_refusal failed typed_error valid_detail property_values reports_success = true ->
  failed = true /\ typed_error = true /\ valid_detail = true /\
  property_values = false /\ reports_success = false.
Proof.
  unfold live_snapshot_property_refusal. rewrite !andb_true_iff, !negb_true_iff. tauto.
Qed.

Print Assumptions live_snapshot_property_refusal_requires_error_without_values.

(* The Pool name appears in both the structured identity and the report
   subject. A single property and an all-property report are distinct. *)
Definition live_pool_property_report expected reply legacy_name (subject : nat)
    (requested reported : option nat) (success_shape : bool) :=
  live_pool_scrub_report expected reply legacy_name && Nat.eqb (fst expected) subject &&
  match requested, reported with
  | None, None => success_shape
  | Some property, Some returned => Nat.eqb property returned && success_shape
  | _, _ => false
  end.

Theorem live_pool_property_report_requires_selected_pool_and_property
    expected reply legacy_name subject requested reported success_shape :
  live_pool_property_report expected reply legacy_name subject requested reported success_shape = true ->
  reply = Some expected /\ legacy_name = fst expected /\ subject = fst expected /\
  requested = reported /\ success_shape = true.
Proof.
  unfold live_pool_property_report. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[Pool Subject] Report].
  apply live_scrub_findings_require_matching_identity in Pool.
  destruct requested, reported; try discriminate.
  - apply andb_true_iff in Report as [Property Shape]. apply Nat.eqb_eq in Property.
    subst. intuition congruence.
  - intuition congruence.
Qed.

Print Assumptions live_pool_property_report_requires_selected_pool_and_property.

Definition live_pool_property_values expected reply legacy_name subject requested reported
    successful value_rows :=
  successful && live_pool_property_report expected reply legacy_name subject requested reported value_rows.

Theorem live_pool_property_values_require_success_and_complete_rows
    expected reply legacy_name subject requested reported successful value_rows :
  live_pool_property_values expected reply legacy_name subject requested reported successful value_rows = true ->
  successful = true /\ reply = Some expected /\ requested = reported /\ value_rows = true.
Proof.
  unfold live_pool_property_values. rewrite andb_true_iff.
  intros [Success Report].
  apply live_pool_property_report_requires_selected_pool_and_property in Report. tauto.
Qed.

Print Assumptions live_pool_property_values_require_success_and_complete_rows.

Definition live_dataset_property_report expected reply legacy_name name reported_name kind reported_kind
    (requested reported : option nat) success_shape :=
  live_pool_scrub_report expected reply legacy_name && Nat.eqb name reported_name &&
  Nat.eqb kind reported_kind &&
  match requested, reported with
  | None, None => success_shape
  | Some property, Some returned => Nat.eqb property returned && success_shape
  | _, _ => false
  end.

Theorem live_dataset_property_report_requires_exact_pool_dataset_type_and_selection
    expected reply legacy_name name reported_name kind reported_kind requested reported success_shape :
  live_dataset_property_report expected reply legacy_name name reported_name kind reported_kind
    requested reported success_shape = true ->
  reply = Some expected /\ legacy_name = fst expected /\ name = reported_name /\ kind = reported_kind /\
  requested = reported /\ success_shape = true.
Proof.
  unfold live_dataset_property_report. rewrite !andb_true_iff, !Nat.eqb_eq.
  intros [[[Pool Name] Kind] Report].
  apply live_scrub_findings_require_matching_identity in Pool.
  destruct requested, reported; try discriminate.
  - apply andb_true_iff in Report as [Property Shape]. apply Nat.eqb_eq in Property.
    subst. intuition congruence.
  - intuition congruence.
Qed.

Print Assumptions live_dataset_property_report_requires_exact_pool_dataset_type_and_selection.

Definition live_dataset_creation_receipt expected reply legacy_name requested reported shape :=
  live_pool_scrub_report expected reply legacy_name && Nat.eqb requested reported && shape.

Theorem live_dataset_creation_requires_exact_pool_and_requested_object
    expected reply legacy_name requested reported shape :
  live_dataset_creation_receipt expected reply legacy_name requested reported shape = true ->
  reply = Some expected /\ legacy_name = fst expected /\ requested = reported /\ shape = true.
Proof.
  unfold live_dataset_creation_receipt. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[Pool Object] Shape].
  apply live_scrub_findings_require_matching_identity in Pool. tauto.
Qed.

Print Assumptions live_dataset_creation_requires_exact_pool_and_requested_object.

Definition live_volume_resize_receipt expected reply legacy_name volume reported_volume
    capacity reported_capacity block_size reported_block_size success_shape :=
  live_dataset_creation_receipt expected reply legacy_name volume reported_volume success_shape &&
  Nat.eqb capacity reported_capacity && Nat.eqb block_size reported_block_size.

Theorem live_volume_resize_requires_exact_pool_volume_and_geometry
    expected reply legacy_name volume reported_volume capacity reported_capacity block_size reported_block_size success_shape :
  live_volume_resize_receipt expected reply legacy_name volume reported_volume capacity reported_capacity
    block_size reported_block_size success_shape = true ->
  reply = Some expected /\ legacy_name = fst expected /\ volume = reported_volume /\
  capacity = reported_capacity /\ block_size = reported_block_size /\ success_shape = true.
Proof.
  unfold live_volume_resize_receipt. rewrite !andb_true_iff, !Nat.eqb_eq.
  intros [[Receipt Capacity] BlockSize].
  apply live_dataset_creation_requires_exact_pool_and_requested_object in Receipt. tauto.
Qed.

Print Assumptions live_volume_resize_requires_exact_pool_volume_and_geometry.

Definition live_volume_destroy_receipt expected reply legacy_name volume reported_volume
    successful pool_delete removed secure_erasure :=
  live_dataset_creation_receipt expected reply legacy_name volume reported_volume successful &&
  pool_delete && Nat.eqb removed 1 && negb secure_erasure.

Theorem live_volume_destroy_requires_exact_logical_removal
    expected reply legacy_name volume reported_volume successful pool_delete removed secure_erasure :
  live_volume_destroy_receipt expected reply legacy_name volume reported_volume
    successful pool_delete removed secure_erasure = true ->
  reply = Some expected /\ legacy_name = fst expected /\ volume = reported_volume /\
  successful = true /\ pool_delete = true /\ removed = 1 /\ secure_erasure = false.
Proof.
  unfold live_volume_destroy_receipt. rewrite !andb_true_iff, Nat.eqb_eq, negb_true_iff.
  intros [[[Receipt Authority] Count] Erasure].
  apply live_dataset_creation_requires_exact_pool_and_requested_object in Receipt. tauto.
Qed.

Print Assumptions live_volume_destroy_requires_exact_logical_removal.

Definition live_filesystem_destroy_receipt expected reply legacy_name requested reported
    successful removed children snapshots mounted force reported_force :=
  live_dataset_creation_receipt expected reply legacy_name requested reported successful &&
  Nat.eqb removed 1 && Nat.eqb children 0 && Nat.eqb snapshots 0 && negb mounted &&
  Bool.eqb force reported_force.

Theorem live_filesystem_destroy_requires_one_detached_requested_filesystem
    expected reply legacy_name requested reported successful removed children snapshots mounted force reported_force :
  live_filesystem_destroy_receipt expected reply legacy_name requested reported
    successful removed children snapshots mounted force reported_force = true ->
  reply = Some expected /\ legacy_name = fst expected /\ requested = reported /\
  successful = true /\ removed = 1 /\ children = 0 /\ snapshots = 0 /\ mounted = false /\ force = reported_force.
Proof.
  unfold live_filesystem_destroy_receipt.
  rewrite !andb_true_iff, !Nat.eqb_eq, negb_true_iff, Bool.eqb_true_iff.
  intros [[[[[Receipt Removed] Children] Snapshots] Mounted] Force].
  apply live_dataset_creation_requires_exact_pool_and_requested_object in Receipt. tauto.
Qed.

Print Assumptions live_filesystem_destroy_requires_one_detached_requested_filesystem.

(* An imported owner refuses destruction whether or not its filesystem
   inventory is available. Report only the observed mount state. *)
Definition live_pool_destroy_refusal (mounted : option bool) :=
  (mounted, false, false). (* mounted, shutdown requested, labels changed *)

Theorem live_pool_destroy_preserves_mount_observation_without_effects mounted reported shutdown labels :
  live_pool_destroy_refusal mounted = (reported, shutdown, labels) ->
  reported = mounted /\ shutdown = false /\ labels = false.
Proof. unfold live_pool_destroy_refusal. intros H. now inversion H. Qed.

Print Assumptions live_pool_destroy_preserves_mount_observation_without_effects.

(* A failed refusal report retains the refusal without requesting shutdown
   or changing the Pool labels. *)
Theorem live_pool_destroy_output_failure_preserves_refusal mounted written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery (live_pool_destroy_refusal mounted) 1 written flushed =
    (1, Some (mounted, false, false)).
Proof. unfold live_pool_destroy_refusal. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_pool_destroy_output_failure_preserves_refusal.

Definition live_pool_destroy_guidance refused exact_pool exact_flags no_teardown :=
  refused && exact_pool && exact_flags && no_teardown.

Theorem live_pool_destroy_guidance_requires_exact_refusal refused exact_pool exact_flags no_teardown :
  live_pool_destroy_guidance refused exact_pool exact_flags no_teardown = true ->
  refused = true /\ exact_pool = true /\ exact_flags = true /\ no_teardown = true.
Proof. unfold live_pool_destroy_guidance. rewrite !andb_true_iff. tauto. Qed.

Print Assumptions live_pool_destroy_guidance_requires_exact_refusal.

Definition live_dataset_set_receipt expected reply legacy_name object reported_object
    property reported_property value reported_value clear reported_clear success :=
  live_dataset_creation_receipt expected reply legacy_name object reported_object success &&
  Nat.eqb property reported_property && Nat.eqb value reported_value && Bool.eqb clear reported_clear.

Theorem live_dataset_set_requires_exact_property_value_and_clear_mode
    expected reply legacy_name object reported_object property reported_property value reported_value
    clear reported_clear success :
  live_dataset_set_receipt expected reply legacy_name object reported_object property reported_property
    value reported_value clear reported_clear success = true ->
  reply = Some expected /\ legacy_name = fst expected /\ object = reported_object /\
  property = reported_property /\ value = reported_value /\ clear = reported_clear /\ success = true.
Proof.
  unfold live_dataset_set_receipt. rewrite !andb_true_iff, !Nat.eqb_eq, Bool.eqb_true_iff.
  intros [[[Receipt Property] Value] Clear].
  apply live_dataset_creation_requires_exact_pool_and_requested_object in Receipt. tauto.
Qed.

Print Assumptions live_dataset_set_requires_exact_property_value_and_clear_mode.

(* The owner resolves the selector as a GUID or an exact runtime path. The
   CLI requires a valid reported GUID and one matching selector. *)
Definition live_device_property_report expected reply legacy_name member_guid_valid
    guid_matches path_matches property_matches :=
  live_pool_scrub_report expected reply legacy_name && member_guid_valid &&
  (guid_matches || path_matches) && property_matches.

Theorem live_device_property_report_requires_selected_pool_and_member
    expected reply legacy_name member_guid_valid guid_matches path_matches property_matches :
  live_device_property_report expected reply legacy_name member_guid_valid
    guid_matches path_matches property_matches = true ->
  reply = Some expected /\ legacy_name = fst expected /\ member_guid_valid = true /\
  (guid_matches = true \/ path_matches = true) /\ property_matches = true.
Proof.
  unfold live_device_property_report. rewrite !andb_true_iff, orb_true_iff.
  intros [[[Pool Member] Selector] Property].
  apply live_scrub_findings_require_matching_identity in Pool. tauto.
Qed.

Print Assumptions live_device_property_report_requires_selected_pool_and_member.

(* Administrative state receipts name the exact requested member, unlike a
   property query whose selector may be a path. Identity is not completion. *)
Definition live_device_state_receipt success expected reply member reported_member transition :=
  lists_pool success expected reply && Nat.eqb member reported_member && transition.

Theorem live_device_state_receipt_requires_exact_pool_member_and_transition
    success expected reply member reported_member transition :
  live_device_state_receipt success expected reply member reported_member transition = true ->
  success = true /\ reply = Some expected /\ member = reported_member /\ transition = true.
Proof.
  unfold live_device_state_receipt. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[Pool Member] Transition].
  apply pool_list_requires_matching_live_identity in Pool. tauto.
Qed.

Print Assumptions live_device_state_receipt_requires_exact_pool_member_and_transition.

(* The owner has completed the transition before reporting the member state.
   A failed text write or flush retains the original member confirmation. *)
Theorem live_device_state_text_output_failure_preserves_confirmation
    {Receipt : Type} (receipt : Receipt) written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery receipt 0 written flushed = (1, Some receipt).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_device_state_text_output_failure_preserves_confirmation.

(* A text delivery error does not undo a committed removal, replacement, or
   rebuild. Keep the receipt, including any limitations the owner reported. *)
Theorem live_device_topology_text_output_failure_preserves_confirmation
    {Receipt : Type} (receipt : Receipt) written flushed :
  written = false \/ flushed = false ->
  live_export_json_delivery receipt 0 written flushed = (1, Some receipt).
Proof. apply live_export_json_output_failure_preserves_outcome. Qed.

Print Assumptions live_device_topology_text_output_failure_preserves_confirmation.

Definition live_device_state_refusal expected reply member reported_member operation reported_operation refused :=
  lists_pool true expected reply && Nat.eqb member reported_member &&
  Nat.eqb operation reported_operation && refused.

Theorem live_device_state_refusal_requires_exact_pool_member_and_operation
    expected reply member reported_member operation reported_operation refused :
  live_device_state_refusal expected reply member reported_member operation reported_operation refused = true ->
  reply = Some expected /\ member = reported_member /\ operation = reported_operation /\ refused = true.
Proof.
  unfold live_device_state_refusal. rewrite !andb_true_iff, !Nat.eqb_eq.
  intros [[[Pool Member] Operation] Refused].
  apply pool_list_requires_matching_live_identity in Pool. tauto.
Qed.

Print Assumptions live_device_state_refusal_requires_exact_pool_member_and_operation.

(* A filesystem carrier receipt is published only on success. Its shape
   includes an allowed access mode and matching path for a mount. *)
Definition live_filesystem_carrier_receipt success expected reply dataset reported_dataset
    operation reported_operation shape :=
  lists_pool success expected reply && Nat.eqb dataset reported_dataset &&
  Nat.eqb operation reported_operation && shape.

Theorem live_filesystem_carrier_receipt_requires_exact_subject
    success expected reply dataset reported_dataset operation reported_operation shape :
  live_filesystem_carrier_receipt success expected reply dataset reported_dataset
    operation reported_operation shape = true ->
  success = true /\ reply = Some expected /\ dataset = reported_dataset /\
  operation = reported_operation /\ shape = true.
Proof.
  unfold live_filesystem_carrier_receipt. rewrite !andb_true_iff, !Nat.eqb_eq.
  intros [[[Pool Dataset] Operation] Shape].
  apply pool_list_requires_matching_live_identity in Pool. tauto.
Qed.

Print Assumptions live_filesystem_carrier_receipt_requires_exact_subject.

(* On failure the carrier exposes only the typed diagnostic projection. *)
Definition live_filesystem_carrier_error_fields diagnostic expected_operation reported_operation fields :=
  if Nat.eqb expected_operation reported_operation
  then live_error_diagnostics diagnostic fields else nil.

Theorem live_filesystem_carrier_errors_require_matching_operation_and_diagnostic_fields
    diagnostic expected_operation reported_operation fields field :
  In field (live_filesystem_carrier_error_fields diagnostic expected_operation reported_operation fields) ->
  expected_operation = reported_operation /\ diagnostic field = true.
Proof.
  unfold live_filesystem_carrier_error_fields.
  intros Field.
  destruct (Nat.eqb expected_operation reported_operation) eqn:Operation; [|contradiction].
  apply Nat.eqb_eq in Operation. split; [exact Operation |].
  now apply live_error_diagnostics_do_not_publish_result_fields in Field.
Qed.

Print Assumptions live_filesystem_carrier_errors_require_matching_operation_and_diagnostic_fields.

(* The requested path identifies the operation's subject. A failed
   evacuation can report progress but not a committed detach. *)
Definition live_device_removal_report success expected reply path reported_path committed shape :=
  lists_pool true expected reply && Nat.eqb path reported_path && Bool.eqb success committed && shape.

Theorem live_device_removal_report_requires_exact_pool_path_and_commit
    success expected reply path reported_path committed shape :
  live_device_removal_report success expected reply path reported_path committed shape = true ->
  reply = Some expected /\ path = reported_path /\ committed = success /\ shape = true.
Proof.
  unfold live_device_removal_report. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[[Pool Path] Commit] Shape].
  apply pool_list_requires_matching_live_identity in Pool as [_ Identity].
  split; [exact Identity |]. split; [exact Path |]. split; [|exact Shape].
  symmetry. apply Bool.eqb_true_iff. exact Commit.
Qed.

Print Assumptions live_device_removal_report_requires_exact_pool_path_and_commit.

Definition live_device_replacement_report
    success expected reply old_path reported_old new_path reported_new committed detach shape :=
  live_device_removal_report success expected reply old_path reported_old committed shape &&
  Nat.eqb new_path reported_new && Bool.eqb success detach.

Theorem live_device_replacement_report_requires_exact_paths_and_committed_detach
    success expected reply old_path reported_old new_path reported_new committed detach shape :
  live_device_replacement_report success expected reply old_path reported_old new_path reported_new
    committed detach shape = true ->
  reply = Some expected /\ old_path = reported_old /\ new_path = reported_new /\
  committed = success /\ detach = success /\ shape = true.
Proof.
  unfold live_device_replacement_report. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[Report New] Detach].
  apply live_device_removal_report_requires_exact_pool_path_and_commit in Report
    as [Pool [Old [Commit Shape]]].
  split; [exact Pool |]. split; [exact Old |]. split; [exact New |].
  split; [exact Commit |]. split; [|exact Shape].
  destruct success, detach; simpl in Detach; congruence.
Qed.

Print Assumptions live_device_replacement_report_requires_exact_paths_and_committed_detach.

Definition live_missing_member_rebuild_report
    success expected reply path reported_path member reported_member committed read_only shape :=
  live_device_removal_report success expected reply path reported_path committed shape &&
  Nat.eqb member reported_member && read_only.

Theorem live_rebuild_report_requires_exact_pool_member_path_and_read_only_namespace
    success expected reply path reported_path member reported_member committed read_only shape :
  live_missing_member_rebuild_report success expected reply path reported_path member reported_member
    committed read_only shape = true ->
  reply = Some expected /\ path = reported_path /\ member = reported_member /\
  committed = success /\ read_only = true /\ shape = true.
Proof.
  unfold live_missing_member_rebuild_report. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[Report Member] ReadOnly].
  apply live_device_removal_report_requires_exact_pool_path_and_commit in Report. tauto.
Qed.

Print Assumptions live_rebuild_report_requires_exact_pool_member_path_and_read_only_namespace.

(* Row counts can both be zero; identity and both row arrays are still required. *)
Definition live_snapshot_inventory expected reply (filesystem_rows volume_rows : bool) :=
  lists_pool true expected reply && filesystem_rows && volume_rows.

Theorem live_snapshot_inventory_requires_identity_and_both_arrays
    expected reply filesystem_rows volume_rows :
  live_snapshot_inventory expected reply filesystem_rows volume_rows = true ->
  reply = Some expected /\ filesystem_rows = true /\ volume_rows = true.
Proof.
  unfold live_snapshot_inventory. repeat rewrite andb_true_iff.
  intros [[Pool Filesystems] Volumes].
  apply pool_list_requires_matching_live_identity in Pool. intuition congruence.
Qed.

Print Assumptions live_snapshot_inventory_requires_identity_and_both_arrays.

Definition live_snapshot_rows success expected reply filesystem_array volume_array
    (valid_filesystem valid_volume : nat -> bool) filesystems volumes :=
  success && live_snapshot_inventory expected reply filesystem_array volume_array &&
  forallb valid_filesystem filesystems && forallb valid_volume volumes.

Theorem live_snapshot_rows_require_success_and_every_row
    success expected reply filesystem_array volume_array
    valid_filesystem valid_volume filesystems volumes :
  live_snapshot_rows success expected reply filesystem_array volume_array
    valid_filesystem valid_volume filesystems volumes = true ->
  success = true /\ reply = Some expected /\ filesystem_array = true /\ volume_array = true /\
  (forall row, In row filesystems -> valid_filesystem row = true) /\
  (forall row, In row volumes -> valid_volume row = true).
Proof.
  unfold live_snapshot_rows. rewrite !andb_true_iff, !forallb_forall.
  intros [[[Success Inventory] Filesystems] Volumes].
  apply live_snapshot_inventory_requires_identity_and_both_arrays in Inventory. tauto.
Qed.

Print Assumptions live_snapshot_rows_require_success_and_every_row.

(* The complete batch must pass before any row is merged. An empty matching
   inventory is valid; a matching envelope does not vouch for a foreign row. *)
Definition live_dataset_inventory success expected reply items_array (row_in_scope : nat -> bool) rows :=
  lists_pool success expected reply && items_array && forallb row_in_scope rows.

Theorem live_dataset_inventory_requires_exact_pool_and_all_rows_in_scope
    success expected reply items_array row_in_scope (rows : list nat) :
  live_dataset_inventory success expected reply items_array row_in_scope rows = true ->
  success = true /\ reply = Some expected /\ items_array = true /\
  (forall row, In row rows -> row_in_scope row = true).
Proof.
  unfold live_dataset_inventory. rewrite !andb_true_iff.
  intros [[Pool Items] Rows].
  apply pool_list_requires_matching_live_identity in Pool as [Success Identity].
  split; [exact Success |]. split; [exact Identity |]. split; [exact Items |].
  exact (proj1 (forallb_forall row_in_scope rows) Rows).
Qed.

Print Assumptions live_dataset_inventory_requires_exact_pool_and_all_rows_in_scope.

Fixpoint unique_dataset_keys (keys : list nat) : bool :=
  match keys with
  | nil => true
  | key :: rest => if in_dec Nat.eq_dec key rest then false else unique_dataset_keys rest
  end.

Lemma unique_dataset_keys_no_duplicates keys :
  unique_dataset_keys keys = true -> NoDup keys.
Proof.
  induction keys as [|key rest IH]; simpl; [constructor |].
  destruct (in_dec Nat.eq_dec key rest) as [Present | Fresh]; [discriminate |].
  intro Accepted. constructor; [exact Fresh | now apply IH].
Qed.

Definition live_dataset_inventory_keys_valid (valid_id : nat * nat -> bool) rows :=
  forallb valid_id rows && unique_dataset_keys (map fst rows) && unique_dataset_keys (map snd rows).

Theorem live_dataset_inventory_requires_valid_ids_and_unique_paths_and_ids valid_id rows :
  live_dataset_inventory_keys_valid valid_id rows = true ->
  (forall row, In row rows -> valid_id row = true) /\ NoDup (map fst rows) /\ NoDup (map snd rows).
Proof.
  unfold live_dataset_inventory_keys_valid. rewrite !andb_true_iff, forallb_forall.
  intros [[Valid Paths] Ids]. split; [exact Valid |].
  split; now apply unique_dataset_keys_no_duplicates.
Qed.

Print Assumptions live_dataset_inventory_requires_valid_ids_and_unique_paths_and_ids.

Definition live_snapshot_inventory_keys_valid filesystem_names volume_paths volume_ids :=
  unique_dataset_keys filesystem_names && unique_dataset_keys volume_paths && unique_dataset_keys volume_ids.

Theorem live_snapshot_inventory_requires_distinct_names_paths_and_ids
    filesystem_names volume_paths volume_ids :
  live_snapshot_inventory_keys_valid filesystem_names volume_paths volume_ids = true ->
  NoDup filesystem_names /\ NoDup volume_paths /\ NoDup volume_ids.
Proof.
  unfold live_snapshot_inventory_keys_valid. rewrite !andb_true_iff.
  intros [[Names Paths] Ids]. repeat split; now apply unique_dataset_keys_no_duplicates.
Qed.

Print Assumptions live_snapshot_inventory_requires_distinct_names_paths_and_ids.

(* Exit success alone is not a passing live filesystem integrity report. *)
Definition live_integrity_evidence success expected reply passing_filesystem_check :=
  lists_pool success expected reply && passing_filesystem_check.

Theorem live_integrity_evidence_requires_exact_checked_pool success expected reply checked :
  live_integrity_evidence success expected reply checked = true ->
  success = true /\ reply = Some expected /\ checked = true.
Proof.
  unfold live_integrity_evidence. rewrite andb_true_iff. intros [Matches Checked].
  apply pool_list_requires_matching_live_identity in Matches. tauto.
Qed.

Print Assumptions live_integrity_evidence_requires_exact_checked_pool.

(* A nonzero verifier result can still supply findings. The checked scope
   and Pool must agree, and the reported verdict must match the exit code. *)
Definition live_integrity_findings success expected reply live_filesystem reported_pass :=
  lists_pool true expected reply && live_filesystem && Bool.eqb success reported_pass.

Theorem live_integrity_findings_require_exact_scope_and_verdict
    success expected reply live_filesystem reported_pass :
  live_integrity_findings success expected reply live_filesystem reported_pass = true ->
  reply = Some expected /\ live_filesystem = true /\ reported_pass = success.
Proof.
  unfold live_integrity_findings. rewrite !andb_true_iff.
  intros [[Matches Scope] Verdict].
  apply pool_list_requires_matching_live_identity in Matches as [_ Identity].
  split; [exact Identity | split; [exact Scope |]].
  symmetry. apply Bool.eqb_true_iff. exact Verdict.
Qed.

Print Assumptions live_integrity_findings_require_exact_scope_and_verdict.

Inductive repair_report_outcome := RepairCompleted | RepairIncomplete | RepairRefused.

Definition live_repair_report success expected reply legacy_name from_owner outcome pass completed :=
  live_pool_scrub_report expected reply legacy_name && from_owner &&
  match outcome with
  | RepairCompleted => success && pass && completed
  | RepairIncomplete | RepairRefused => negb success && negb pass && negb completed
  end.

Theorem live_repair_report_requires_exact_pool_and_truthful_completion
    success expected reply legacy_name from_owner outcome pass completed :
  live_repair_report success expected reply legacy_name from_owner outcome pass completed = true ->
  reply = Some expected /\ legacy_name = fst expected /\ from_owner = true /\
  pass = success /\ completed = success /\ (outcome = RepairCompleted <-> success = true).
Proof.
  unfold live_repair_report. rewrite !andb_true_iff.
  intros [[Named Owner] Verdict].
  apply live_scrub_findings_require_matching_identity in Named as [Identity Legacy].
  split; [exact Identity |]. split; [exact Legacy |]. split; [exact Owner |].
  destruct outcome, success, pass, completed; simpl in Verdict; try discriminate;
    repeat split; intros; congruence.
Qed.

Print Assumptions live_repair_report_requires_exact_pool_and_truthful_completion.

(* An admission refusal reports the serving owner, not a repair result.
   No scrub, repair, or receipt publication has started. *)
Definition live_repair_admission_report (owner : nat) :=
  (owner, RepairRefused, false, false, false).

Theorem live_repair_admission_report_preserves_owner_without_progress
    owner reported outcome scrub_started repair_attempted published :
  live_repair_admission_report owner =
    (reported, outcome, scrub_started, repair_attempted, published) ->
  reported = owner /\ outcome = RepairRefused /\ scrub_started = false /\
  repair_attempted = false /\ published = false.
Proof. unfold live_repair_admission_report. intros H. now inversion H. Qed.

Print Assumptions live_repair_admission_report_preserves_owner_without_progress.

(* Reusing a live owner needs the exact identity and a receipt for reuse,
   not a status reply for the same Pool. Projection happens afterward. *)
Definition live_pool_import_reuse success expected reply reuse_receipt :=
  lists_pool success expected reply && reuse_receipt.

Theorem live_import_reuse_requires_exact_receipt success expected reply reuse_receipt :
  live_pool_import_reuse success expected reply reuse_receipt = true ->
  success = true /\ reply = Some expected /\ reuse_receipt = true.
Proof.
  unfold live_pool_import_reuse. rewrite andb_true_iff. intros [Matches Receipt].
  apply pool_list_requires_matching_live_identity in Matches. tauto.
Qed.

Print Assumptions live_import_reuse_requires_exact_receipt.

(* Member admission belongs to the explicit-device client. The owner
   accepts mode arguments, but not member paths, and retains its devices. *)
Definition explicit_live_import_reuse local_admission has_member_paths
    success expected reply reuse_receipt :=
  (local_admission && negb has_member_paths) &&
  live_pool_import_reuse success expected reply reuse_receipt.

Theorem explicit_live_import_requires_local_admission_without_wire_paths
    local_admission has_member_paths success expected reply reuse_receipt :
  explicit_live_import_reuse local_admission has_member_paths
    success expected reply reuse_receipt = true ->
  local_admission = true /\ has_member_paths = false /\ reply = Some expected.
Proof.
  unfold explicit_live_import_reuse. rewrite !andb_true_iff.
  intros [[Admitted Pathless] Reused]. apply negb_true_iff in Pathless.
  apply live_import_reuse_requires_exact_receipt in Reused. tauto.
Qed.

Print Assumptions explicit_live_import_requires_local_admission_without_wire_paths.

(* A qualified reuse receipt must also honor the requested access and
   mount constraints; omitting a flag does not change the existing owner. *)
Definition live_import_reuse_modes request_read_only request_no_mount reported_read_only reports_mount :=
  (negb request_read_only || reported_read_only) && (negb request_no_mount || negb reports_mount).

Theorem live_import_reuse_requires_requested_modes read_only no_mount owner_read_only mounted :
  live_import_reuse_modes read_only no_mount owner_read_only mounted = true ->
  (read_only = true -> owner_read_only = true) /\ (no_mount = true -> mounted = false).
Proof.
  unfold live_import_reuse_modes.
  destruct read_only, no_mount, owner_read_only, mounted; simpl; intro Accepted;
    try discriminate Accepted; split; intro Requested; try discriminate Requested; reflexivity.
Qed.

Print Assumptions live_import_reuse_requires_requested_modes.

(* A finished FUSE thread is still owned until its carrier is removed and
   its close result is known. A failed close also prevents headless reuse. *)
Definition local_headless_reuse registered close_failed :=
  negb registered && negb close_failed.

Theorem headless_reuse_requires_absent_carriers_and_clean_close registered close_failed :
  local_headless_reuse registered close_failed = true <->
  registered = false /\ close_failed = false.
Proof. unfold local_headless_reuse. now rewrite andb_true_iff, !negb_true_iff. Qed.

Print Assumptions headless_reuse_requires_absent_carriers_and_clean_close.

(* Close evidence is distinct from the currently observed Pool access. *)
Definition live_status_close_evidence {Error : Type} (access : nat) (recorded : option Error) :=
  (access, recorded).

Theorem live_status_reports_recorded_close_without_changing_access
    {Error : Type} (access : nat) (recorded : option Error) :
  fst (live_status_close_evidence access recorded) = access /\
  snd (live_status_close_evidence access recorded) = recorded.
Proof. split; reflexivity. Qed.

Print Assumptions live_status_reports_recorded_close_without_changing_access.

(* The consumer checks the operation on a retryable registry refusal. *)
Definition registry_busy_reply (requested_operation : nat) := (requested_operation, false).

Definition registry_busy_accepted requested (reply : nat * bool) :=
  Nat.eqb requested (fst reply) && negb (snd reply).

Theorem busy_registry_reply_accepted_only_for_its_operation requested observed :
  registry_busy_accepted requested (registry_busy_reply observed) = true <->
  requested = observed.
Proof. unfold registry_busy_accepted, registry_busy_reply. cbn. now rewrite andb_true_r, Nat.eqb_eq. Qed.

Print Assumptions busy_registry_reply_accepted_only_for_its_operation.

(* An omitted mountpoint imposes no extra constraint. An explicit one
   must resolve in the caller's view and match the path in the receipt. *)
Definition live_import_mountpoint_matches (requested : bool) (resolved reported : option nat) :=
  if requested then
    match resolved, reported with
    | Some expected, Some actual => Nat.eqb expected actual
    | _, _ => false
    end
  else true.

Theorem live_import_reuse_requires_resolved_mountpoint resolved reported :
  live_import_mountpoint_matches true resolved reported = true ->
  exists expected, resolved = Some expected /\ reported = Some expected.
Proof.
  destruct resolved as [expected|], reported as [actual|]; cbn;
    intro Matches; try discriminate.
  apply Nat.eqb_eq in Matches. subst actual. now exists expected.
Qed.

Print Assumptions live_import_reuse_requires_resolved_mountpoint.

(* An exported-state report requires a receipt for the selected Pool and
   completion of shutdown, not merely acceptance of the request. *)
Definition live_pool_export_receipt success expected reply export_result requested completed :=
  lists_pool success expected reply && export_result && requested && completed.

Theorem live_export_requires_matching_completed_receipt success expected reply export_result requested completed :
  live_pool_export_receipt success expected reply export_result requested completed = true ->
  success = true /\ reply = Some expected /\ export_result = true /\ requested = true /\ completed = true.
Proof.
  unfold live_pool_export_receipt. rewrite !andb_true_iff.
  intros [[[Matches Exported] Requested] Completed].
  apply pool_list_requires_matching_live_identity in Matches. tauto.
Qed.

Print Assumptions live_export_requires_matching_completed_receipt.

(* Startup needs identity on the reply as well as the child PID, carrier
   and mountpoint. Matching process attributes do not identify a Pool. *)
Definition launched_pool_ready success expected reply pid carrier mountpoint :=
  lists_pool success expected reply && pid && carrier && mountpoint.

Theorem launched_pool_ready_requires_matching_identity success expected reply pid carrier mountpoint :
  launched_pool_ready success expected reply pid carrier mountpoint = true ->
  success = true /\ reply = Some expected /\ pid = true /\ carrier = true /\ mountpoint = true.
Proof.
  unfold launched_pool_ready. rewrite !andb_true_iff. intros [[[Matches Pid] Carrier] Mountpoint].
  apply pool_list_requires_matching_live_identity in Matches. tauto.
Qed.

Print Assumptions launched_pool_ready_requires_matching_identity.

(* Startup reports the access actually selected by the owner. A default
   import can open read-only, but an explicit read-only request cannot
   accept a writable owner. A missing or unready mode supplies no receipt. *)
Inductive startup_access := StartupReadOnly | StartupReadWrite.

Definition launched_pool_access (qualified requested_read_only : bool)
    (reported : option startup_access) :=
  if qualified then
    match reported with
    | Some StartupReadWrite => if requested_read_only then None else reported
    | _ => reported
    end
  else None.

Theorem launched_pool_access_reports_only_allowed_owner_mode qualified requested reported mode :
  launched_pool_access qualified requested reported = Some mode ->
  qualified = true /\ reported = Some mode /\
  (requested = true -> mode = StartupReadOnly).
Proof. destruct qualified, requested, reported as [[|]|]; simpl; intuition congruence. Qed.

Print Assumptions launched_pool_access_reports_only_allowed_owner_mode.

(* The same effective mode selects the FUSE mount flags and the receipt.
   An unsuccessful mount has no mode to report. *)
Definition explicit_mount_access (ready requested pool_read_only dataset_read_only : bool) :=
  if ready then Some (requested || pool_read_only || dataset_read_only) else None.

Theorem explicit_mount_receipt_matches_access ready requested pool_read_only dataset_read_only mode :
  explicit_mount_access ready requested pool_read_only dataset_read_only = Some mode ->
  ready = true /\ (mode = true <->
    requested = true \/ pool_read_only = true \/ dataset_read_only = true).
Proof.
  destruct ready; [| discriminate]. cbn. intros [= <-].
  rewrite !orb_true_iff. tauto.
Qed.

Print Assumptions explicit_mount_receipt_matches_access.

(* Owner status may survive a covered or detached root. Report the path
   only if the running root still has its exact unambiguous mount record. *)
Definition managed_root_status_path (running : bool) (expected : nat)
    (observed : option nat) :=
  if running then
    match observed with
    | Some found => if Nat.eqb found expected then Some found else None
    | None => None
    end
  else None.

Theorem managed_root_status_path_requires_running_and_matching_mount running expected observed path :
  managed_root_status_path running expected observed = Some path ->
  running = true /\ observed = Some expected /\ path = expected.
Proof.
  destruct running, observed as [found|]; cbn; try discriminate.
  destruct (Nat.eqb_spec found expected); intuition congruence.
Qed.

Print Assumptions managed_root_status_path_requires_running_and_matching_mount.

(* Each link in the recorded mount ancestry must be free of covers that
   would intercept lookup before it reached the selected mount. *)
Definition mount_inventory_path running expected observed (covers : list bool) :=
  if existsb (fun covered => covered) covers then None
  else managed_root_status_path running expected observed.

Theorem mount_inventory_path_requires_uncovered_ancestry running expected observed covers path :
  mount_inventory_path running expected observed covers = Some path ->
  running = true /\ observed = Some expected /\ path = expected /\ ~ In true covers.
Proof.
  unfold mount_inventory_path.
  destruct (existsb (fun covered => covered) covers) eqn:Covers; [discriminate|].
  intro Selected. apply managed_root_status_path_requires_running_and_matching_mount in Selected.
  assert (~ In true covers) as Clear.
  { intro Covered. assert (existsb (fun covered => covered) covers = true).
    { apply existsb_exists. now exists true. }
    congruence. }
  tauto.
Qed.

Print Assumptions mount_inventory_path_requires_uncovered_ancestry.

(* An imported engine is not itself proof of a carrier. The local scan
   selects a running, visible carrier for the canonical root dataset. *)
Definition mounted_pool_scrub_carrier root (carrier : option nat) running expected observed covers :=
  match carrier with
  | Some dataset =>
      if Nat.eqb root dataset then mount_inventory_path running expected observed covers else None
  | None => None
  end.

Theorem mounted_pool_scrub_requires_visible_root root carrier running expected observed covers path :
  mounted_pool_scrub_carrier root carrier running expected observed covers = Some path ->
  carrier = Some root /\ running = true /\ observed = Some expected /\ path = expected /\ ~ In true covers.
Proof.
  unfold mounted_pool_scrub_carrier. destruct carrier as [dataset|]; [|discriminate].
  destruct (Nat.eqb_spec root dataset); [subst dataset|discriminate].
  intro Scan. apply mount_inventory_path_requires_uncovered_ancestry in Scan. tauto.
Qed.

Print Assumptions mounted_pool_scrub_requires_visible_root.

(* Managed topology changes use the same mount ancestry observation as status. *)
Definition managed_topology_with_mount_ancestry filesystems serving closing failed_fs_close
    block_owned failed_block_close expected observed covers :=
  managed_topology_admission filesystems
    (match mount_inventory_path serving expected observed covers with
     | Some _ => true
     | None => false
     end) serving closing failed_fs_close block_owned failed_block_close.

Theorem managed_topology_requires_uncovered_root_ancestry filesystems serving closing
    failed_fs_close block_owned failed_block_close expected observed covers :
  managed_topology_with_mount_ancestry filesystems serving closing failed_fs_close
    block_owned failed_block_close expected observed covers = true -> ~ In true covers.
Proof.
  unfold managed_topology_with_mount_ancestry.
  intro Admitted. apply managed_topology_requires_exact_sole_writable_root in Admitted.
  destruct Admitted as [_ [Visible _]].
  destruct (mount_inventory_path serving expected observed covers) as [path|] eqn:Mount;
    [| discriminate].
  apply mount_inventory_path_requires_uncovered_ancestry in Mount. tauto.
Qed.

Print Assumptions managed_topology_requires_uncovered_root_ancestry.

(* Extraction dispatches only to the selected source's visible carrier. *)
Definition live_snapshot_extract_carrier source carrier running expected observed covers :=
  if Nat.eqb source carrier then mount_inventory_path running expected observed covers else None.

Theorem live_snapshot_extract_requires_visible_source source carrier running expected observed covers path :
  live_snapshot_extract_carrier source carrier running expected observed covers = Some path ->
  source = carrier /\ running = true /\ observed = Some expected /\ path = expected /\ ~ In true covers.
Proof.
  unfold live_snapshot_extract_carrier.
  destruct (Nat.eqb source carrier) eqn:Source; [| discriminate].
  apply Nat.eqb_eq in Source.
  intro Selected. apply mount_inventory_path_requires_uncovered_ancestry in Selected. tauto.
Qed.

Print Assumptions live_snapshot_extract_requires_visible_source.

(* The CLI gives an omitted filesystem the same catalog key as an
   explicit root. Neither selection consults the owner's first mount. *)
Definition extract_source (root : nat) (named : option nat) :=
  match named with None => root | Some source => source end.

Theorem extract_bare_is_explicit_root root carrier running expected observed covers :
  live_snapshot_extract_carrier (extract_source root None) carrier running expected observed covers =
  live_snapshot_extract_carrier (extract_source root (Some root)) carrier running expected observed covers.
Proof. reflexivity. Qed.

Theorem extract_bare_never_reads_named_carrier root carrier running expected observed covers :
  root <> carrier ->
  live_snapshot_extract_carrier (extract_source root None) carrier running expected observed covers = None.
Proof.
  intro Different. unfold live_snapshot_extract_carrier, extract_source.
  apply Nat.eqb_neq in Different. now rewrite Different.
Qed.

Print Assumptions extract_bare_is_explicit_root.
Print Assumptions extract_bare_never_reads_named_carrier.

(* The two-operand command always requests the root, even when the primary
   mounted engine belongs to a named filesystem. *)
Definition live_legacy_hold_carrier root carrier running expected observed covers :=
  live_snapshot_extract_carrier root carrier running expected observed covers.

Theorem live_legacy_hold_requires_visible_root root carrier running expected observed covers path :
  live_legacy_hold_carrier root carrier running expected observed covers = Some path ->
  carrier = root /\ running = true /\ observed = Some expected /\ ~ In true covers.
Proof.
  unfold live_legacy_hold_carrier. intro Selected.
  apply live_snapshot_extract_requires_visible_source in Selected. intuition congruence.
Qed.

Print Assumptions live_legacy_hold_requires_visible_root.

(* Inventory row spelling comes from the source path, not mount order.
   None represents the bare snapshot name reserved for the root. *)
Definition live_hold_inventory_source (root source : nat) : option nat :=
  if Nat.eqb root source then None else Some source.

Theorem live_hold_inventory_names_the_filesystem root source :
  (live_hold_inventory_source root source = None <-> source = root) /\
  (source <> root -> live_hold_inventory_source root source = Some source).
Proof.
  unfold live_hold_inventory_source. destruct (Nat.eqb root source) eqn:Root.
  - apply Nat.eqb_eq in Root. intuition congruence.
  - apply Nat.eqb_neq in Root. intuition congruence.
Qed.

Print Assumptions live_hold_inventory_names_the_filesystem.

(* Defrag may dispatch an unmatched name for a diagnostic but may only edit
   the exact filesystem on a visible writable mount. *)
Definition live_defrag_admits source carrier running writable expected observed covers :=
  writable && match live_snapshot_extract_carrier source carrier running expected observed covers with
  | Some _ => true
  | None => false
  end.

Theorem live_defrag_requires_visible_writable_carrier
    source carrier running writable expected observed covers :
  live_defrag_admits source carrier running writable expected observed covers = true ->
  source = carrier /\ running = true /\ writable = true /\ observed = Some expected /\ ~ In true covers.
Proof.
  unfold live_defrag_admits. rewrite andb_true_iff.
  destruct (live_snapshot_extract_carrier source carrier running expected observed covers)
    as [path|] eqn:Mount; [| intuition discriminate].
  intros [Writable _]. apply live_snapshot_extract_requires_visible_source in Mount. tauto.
Qed.

Print Assumptions live_defrag_requires_visible_writable_carrier.

(* The selected filesystem's read-only refusal is a command response,
   not a permission to edit and not an unsupported-command result. *)
Inductive defrag_write_guard := DefragWritable | DefragReadOnly | DefragOtherRefusal.

Definition live_defrag_guard_response guard : option defrag_write_guard :=
  match guard with
  | DefragReadOnly => Some DefragReadOnly
  | _ => None  (* defer to the existing dispatch path *)
  end.

Theorem live_defrag_reports_read_only_without_admitting_edit
    source carrier running expected observed covers :
  live_defrag_guard_response DefragReadOnly = Some DefragReadOnly /\
  live_defrag_admits source carrier running false expected observed covers = false.
Proof. split; reflexivity. Qed.

Print Assumptions live_defrag_reports_read_only_without_admitting_edit.

(* Explicit mountpoint reuse needs the same visible root as status. A
   resolved path may exist on a cover rather than on the mounted Pool. *)
Definition explicit_root_import_reuse resolved running expected observed covers :=
  live_import_mountpoint_matches true resolved
    (mount_inventory_path running expected observed covers).

Theorem explicit_root_import_reuse_requires_visible_mount resolved running expected observed covers :
  explicit_root_import_reuse resolved running expected observed covers = true ->
  resolved = Some expected /\ running = true /\ observed = Some expected /\ ~ In true covers.
Proof.
  unfold explicit_root_import_reuse. intro Accepted.
  apply live_import_reuse_requires_resolved_mountpoint in Accepted as [path [Resolved Mount]].
  apply mount_inventory_path_requires_uncovered_ancestry in Mount.
  destruct Mount as [Running [Observed [-> Clear]]]. auto.
Qed.

Print Assumptions explicit_root_import_reuse_requires_visible_mount.

(* Progress on a socket does not create a new deadline. A complete reply
   received or qualified at the deadline cannot establish readiness. *)
Definition timely_pool_ready qualified now deadline :=
  qualified && Nat.ltb now deadline.

Theorem elapsed_startup_budget_refuses_readiness qualified now deadline :
  deadline <= now -> timely_pool_ready qualified now deadline = false.
Proof.
  intro Late. apply Nat.ltb_ge in Late. unfold timely_pool_ready.
  rewrite Late. apply andb_false_r.
Qed.

Print Assumptions elapsed_startup_budget_refuses_readiness.

(* An unestablished startup connection cannot enter the socket exchange.
   A failed nonblocking attempt leaves the launcher in charge of the budget. *)
Inductive startup_socket_step := PollStartupAgain | ExchangeStartupReply.

Definition startup_socket_next (connected : bool) :=
  if connected then ExchangeStartupReply else PollStartupAgain.

Theorem unestablished_startup_socket_returns_to_launcher :
  startup_socket_next false = PollStartupAgain.
Proof. reflexivity. Qed.

Print Assumptions unestablished_startup_socket_returns_to_launcher.

(* After routing selects the offline path, filesystem property and strategy
   reads parse the key before claiming the Pool. The selected root is still
   authenticated under custody. Refusal uses the requested format. *)
Inductive property_key_step := InspectFilesystem | RefusePropertyJson | RefusePropertyText.
Definition offline_filesystem_property_key (valid_key json : bool) :=
  if valid_key then InspectFilesystem
  else if json then RefusePropertyJson else RefusePropertyText.

Theorem invalid_offline_property_key_refuses_before_inspection json :
  offline_filesystem_property_key false json =
  (if json then RefusePropertyJson else RefusePropertyText).
Proof. reflexivity. Qed.

Print Assumptions invalid_offline_property_key_refuses_before_inspection.

(* Permission and the exported roster are checked before this decision.
   Raw filesystem slots may veto a volume-only no-op but cannot authorize
   filesystem bootstrap. Real updates still use the existing writer path. *)
Inductive volume_only_property_action := KeepMembers | RefuseRawSlots | OpenPropertyWriter.

Definition volume_only_property_step (changed raw_slots : bool) :=
  if changed then OpenPropertyWriter
  else if raw_slots then RefuseRawSlots else KeepMembers.

Theorem volume_only_property_noop_never_opens_writer raw_slots :
  volume_only_property_step false raw_slots <> OpenPropertyWriter.
Proof. destruct raw_slots; discriminate. Qed.

Theorem volume_only_property_noop_requires_absent_slots raw_slots :
  volume_only_property_step false raw_slots = KeepMembers <-> raw_slots = false.
Proof. destruct raw_slots; cbn; intuition discriminate. Qed.

Print Assumptions volume_only_property_noop_never_opens_writer.
Print Assumptions volume_only_property_noop_requires_absent_slots.

(* The import claim already pins the Pool UUID. The name that qualifies
   inventory rows must also match the name on the retained opened Pool. *)
Definition offline_inventory {A : Type} requested opened (rows : A) :=
  if Nat.eqb requested opened then Some rows else None.

Theorem offline_inventory_refuses_reopened_name_mismatch {A : Type} requested opened (rows : A) :
  requested <> opened -> offline_inventory requested opened rows = None.
Proof. intro H. apply Nat.eqb_neq in H. now unfold offline_inventory; rewrite H. Qed.

Print Assumptions offline_inventory_refuses_reopened_name_mismatch.

(* A reachable endpoint cannot supply a command the protocol lacks. *)
Inductive cluster_status_route := ClusterStatusNoOwner | ClusterStatusUnsupported | RequestClusterStatus.

Definition cluster_status_preflight (reachable typed_request : bool) :=
  if reachable then if typed_request then RequestClusterStatus else ClusterStatusUnsupported
  else ClusterStatusNoOwner.

Theorem missing_cluster_status_command_refuses_without_dispatch reachable :
  cluster_status_preflight reachable false =
    (if reachable then ClusterStatusUnsupported else ClusterStatusNoOwner).
Proof. now destruct reachable. Qed.

Print Assumptions missing_cluster_status_command_refuses_without_dispatch.

(* A listing failure needs only an output error; an edit report must survive
   even when the admitted batch had no net effect on the stored flags. *)
Definition offline_strategy_delivery {Report : Type} (edit : bool)
    (report : Report) (written flushed : bool) :=
  if written && flushed then (0, None)
  else (1, if edit then Some report else None).

Theorem offline_strategy_stdout_failure_keeps_edit_report {Report : Type}
    edit (report : Report) written flushed :
  written = false \/ flushed = false ->
  offline_strategy_delivery edit report written flushed =
  (1, if edit then Some report else None).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions offline_strategy_stdout_failure_keeps_edit_report.

(* Startup progress is not a readiness receipt. The open claim reaches the
   owner regardless of delivery; only startup can establish readiness. *)
Definition foreground_import_progress (admitted started delivered : bool) :=
  (admitted, admitted && started, negb delivered).

Theorem foreground_progress_failure_preserves_custody_and_readiness admitted started :
  foreground_import_progress admitted started false = (admitted, admitted && started, true).
Proof. reflexivity. Qed.

Theorem foreground_progress_cannot_announce_readiness admitted delivered :
  foreground_import_progress admitted false delivered = (admitted, false, negb delivered).
Proof. now destruct admitted. Qed.

Print Assumptions foreground_progress_failure_preserves_custody_and_readiness.
Print Assumptions foreground_progress_cannot_announce_readiness.
