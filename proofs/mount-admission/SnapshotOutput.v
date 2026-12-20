(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool List.

(* The create and rollback confirmation describes a root verified by readback.
   A failed sink changes delivery status, not the selected root. A refusal
   supplies no verified root to report. *)
Definition deliver_canonical_snapshot {Target Root : Type}
    (verified : option (Target * Root)) (written flushed : bool) :=
  if written && flushed then
    (match verified with Some _ => true | None => false end, None)
  else (false, verified).

Theorem failed_canonical_snapshot_confirmation_keeps_verified_root
    {Target Root : Type} (target : Target) (root : Root) written flushed :
  written = false \/ flushed = false ->
  deliver_canonical_snapshot (Some (target, root)) written flushed =
    (false, Some (target, root)).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Theorem refused_canonical_snapshot_has_no_confirmation {Target Root : Type}
    written flushed :
  @deliver_canonical_snapshot Target Root None written flushed = (false, None).
Proof. destruct written, flushed; reflexivity. Qed.

Print Assumptions failed_canonical_snapshot_confirmation_keeps_verified_root.

(* An attached capture preserves the verified root with both the attachment
   and snapshot identities. An unconfirmed publication is not a verified
   capture and does not enter the receipt delivery path. *)
Theorem failed_live_block_capture_keeps_exact_confirmation
    {Instance Snapshot Root : Type} (instance : Instance) (snapshot : Snapshot)
    (root : Root) written flushed :
  written = false \/ flushed = false ->
  deliver_canonical_snapshot (Some ((instance, snapshot), root)) written flushed =
    (false, Some ((instance, snapshot), root)).
Proof. apply failed_canonical_snapshot_confirmation_keeps_verified_root. Qed.

Print Assumptions failed_live_block_capture_keeps_exact_confirmation.

(* Milliseconds from the start of each read. A frame needs timely EOF in
   addition to its bytes. Extending the capture reply does not extend any
   request or authorize a later receipt; an expired wait stays unknown. *)
Definition live_capture_accepts_request complete eof elapsed :=
  complete && eof && Nat.ltb elapsed 1000.

Definition live_capture_confirms_reply exact eof elapsed :=
  exact && eof && Nat.ltb elapsed 10000.

Theorem live_capture_wait_is_longer_but_bounded :
  live_capture_accepts_request true true 1500 = false /\
  live_capture_confirms_reply true true 1500 = true /\
  (forall elapsed, live_capture_confirms_reply true true elapsed = true -> elapsed < 10000).
Proof.
  split; [reflexivity |]. split; [reflexivity |].
  intros elapsed H. now apply Nat.ltb_lt in H.
Qed.

Print Assumptions live_capture_wait_is_longer_but_bounded.

(* The requested path is separate from the privately staged file. Commit
   checks the destination again after writing and syncing; a successful
   commit is not a guarantee of lasting directory state after power loss. *)
Inductive destination := Vacant | Previous | Complete.

Definition publish output_written file_synced path :=
  if output_written && file_synced then
    match path with Vacant => Complete | _ => path end
  else path.

Theorem failed_output_leaves_requested_path_vacant synced :
  publish false synced Vacant = Vacant.
Proof. reflexivity. Qed.

Theorem delayed_write_error_does_not_publish written :
  publish written false Vacant = Vacant.
Proof. destruct written; reflexivity. Qed.

Theorem existing_or_concurrent_output_is_not_replaced written synced :
  publish written synced Previous = Previous.
Proof. destruct written, synced; reflexivity. Qed.

Theorem new_output_requires_complete_synced_body written synced :
  publish written synced Vacant = Complete -> written = true /\ synced = true.
Proof. destruct written, synced; cbn; intuition discriminate. Qed.

(* Offline extraction and VFSSEND1 share an unnamed file stage. It has
   no directory entry at any prefix. Its only possible link is the final
   name, after writing the complete output, sync, and claim release. *)
Definition offline_unnamed_output_cut written file_synced claim_released linked path :=
  (if linked && claim_released then publish written file_synced path else path, false).

Theorem offline_unnamed_output_cut_before_link_leaves_no_entries
    written file_synced claim_released :
  offline_unnamed_output_cut written file_synced claim_released false Vacant = (Vacant, false).
Proof. reflexivity. Qed.

Theorem offline_unnamed_output_link_requires_complete_file_and_release
    written file_synced claim_released linked :
  offline_unnamed_output_cut written file_synced claim_released linked Vacant = (Complete, false) ->
  written = true /\ file_synced = true /\ claim_released = true /\ linked = true.
Proof. destruct written, file_synced, claim_released, linked; cbn; intuition discriminate. Qed.

Theorem offline_unnamed_output_never_replaces_existing_file
    written file_synced claim_released linked :
  offline_unnamed_output_cut written file_synced claim_released linked Previous = (Previous, false).
Proof. unfold offline_unnamed_output_cut. now rewrite existing_or_concurrent_output_is_not_replaced; destruct linked, claim_released. Qed.

Print Assumptions offline_unnamed_output_cut_before_link_leaves_no_entries.
Print Assumptions offline_unnamed_output_link_requires_complete_file_and_release.
Print Assumptions offline_unnamed_output_never_replaces_existing_file.

(* Bundle filenames form an ordered list of candidates. A collision leaves
   the existing entry alone and retries only the next candidate. *)
Fixpoint publish_bundle written synced candidates : list destination :=
  match candidates with
  | nil => nil
  | Vacant :: rest => publish written synced Vacant :: rest
  | occupied :: rest => occupied :: publish_bundle written synced rest
  end.

Theorem bundle_collision_preserves_earlier_output written synced rest :
  publish_bundle written synced (Previous :: rest) =
  Previous :: publish_bundle written synced rest.
Proof. reflexivity. Qed.

Theorem incomplete_bundle_preserves_all_candidates written synced candidates :
  written && synced = false -> publish_bundle written synced candidates = candidates.
Proof.
  intros Incomplete. induction candidates as [|[| |] rest IH]; simpl;
    try rewrite IH; try reflexivity.
  unfold publish. now rewrite Incomplete.
Qed.

Print Assumptions bundle_collision_preserves_earlier_output.
Print Assumptions incomplete_bundle_preserves_all_candidates.

(* The unnamed branch has no staging entry. A completed link changes
   only the first available candidate; a directory-sync failure changes
   the verdict but not the already complete bundle. *)
Definition unnamed_bundle_result (written synced linked directory_synced : bool)
    (candidates : list destination) :=
  (if linked then publish_bundle written synced candidates else candidates,
   false, written && synced && linked && directory_synced).

Theorem unnamed_bundle_cut_before_link_leaves_no_entries
    written synced directory_synced candidates :
  unnamed_bundle_result written synced false directory_synced candidates =
  (candidates, false, false).
Proof. destruct written, synced; reflexivity. Qed.

Theorem unnamed_bundle_failed_directory_sync_leaves_complete_bundle :
  unnamed_bundle_result true true true false (Previous :: Vacant :: nil) =
  (Previous :: Complete :: nil, false, false).
Proof. reflexivity. Qed.

Theorem unnamed_bundle_success_requires_sync written synced linked directory_synced candidates :
  snd (unnamed_bundle_result written synced linked directory_synced candidates) = true ->
  written = true /\ synced = true /\ linked = true /\ directory_synced = true.
Proof. destruct written, synced, linked, directory_synced; simpl; intuition discriminate. Qed.

Print Assumptions unnamed_bundle_cut_before_link_leaves_no_entries.
Print Assumptions unnamed_bundle_failed_directory_sync_leaves_complete_bundle.
Print Assumptions unnamed_bundle_success_requires_sync.

(* Stdout is a stream, not an atomic file publication. A failing sink can
   retain a prefix, but the command must not report successful completion. *)
Definition stdout_report_succeeded formatted written flushed :=
  formatted && written && flushed.

Theorem stdout_report_success_requires_complete_delivery formatted written flushed :
  stdout_report_succeeded formatted written flushed = true <->
  formatted = true /\ written = true /\ flushed = true.
Proof. unfold stdout_report_succeeded. now rewrite !andb_true_iff; tauto. Qed.

Print Assumptions stdout_report_success_requires_complete_delivery.

(* The live stdout spool must be open before its name can be removed.
   Removing the name does not close the file that the CLI reads. *)
Definition live_stdout_spool (owner_staged opened removed : bool) :=
  let held := owner_staged && opened in
  let detached := held && removed in
  (owner_staged && negb detached, held, detached).

Theorem live_stdout_delivery_has_open_file_and_no_spool_path
    owner_staged opened removed :
  snd (live_stdout_spool owner_staged opened removed) = true ->
  live_stdout_spool owner_staged opened removed = (false, true, true).
Proof. destruct owner_staged, opened, removed; simpl; intuition discriminate. Qed.

Theorem live_stdout_spool_cleanup_failure_holds_back_output owner_staged opened :
  snd (live_stdout_spool owner_staged opened false) = false.
Proof. destruct owner_staged, opened; reflexivity. Qed.

Print Assumptions live_stdout_delivery_has_open_file_and_no_spool_path.
Print Assumptions live_stdout_spool_cleanup_failure_holds_back_output.

(* Live extraction and send return a file receipt after the owner publishes
   the destination. Losing the receipt does not undo that publication. *)
Definition live_snapshot_file_confirmation {Receipt : Type}
    (published : destination) (receipt : Receipt) written flushed :=
  (published, if written && flushed then (true, None) else (false, Some receipt)).

Theorem live_snapshot_file_confirmation_failure_keeps_publication_and_receipt
    {Receipt : Type} (receipt : Receipt) written flushed :
  written = false \/ flushed = false ->
  live_snapshot_file_confirmation Complete receipt written flushed =
  (Complete, (false, Some receipt)).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions live_snapshot_file_confirmation_failure_keeps_publication_and_receipt.

(* Once the receiver acknowledges a push, a requested local copy is
   attempted regardless of receipt delivery. It is not a second push. *)
Definition remote_snapshot_send_confirmation {Receipt : Type}
    (ack : option Receipt) copy_requested written flushed :=
  match ack with
  | None => (false, (false, None))
  | Some receipt =>
      (copy_requested, if written && flushed then (true, None) else (false, Some receipt))
  end.

Theorem remote_snapshot_output_failure_keeps_ack_and_copy_attempt
    {Receipt : Type} (receipt : Receipt) copy_requested written flushed :
  written = false \/ flushed = false ->
  remote_snapshot_send_confirmation (Some receipt) copy_requested written flushed =
    (copy_requested, (false, Some receipt)).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions remote_snapshot_output_failure_keeps_ack_and_copy_attempt.

(* Deliver the local prune report after obtaining the confirmed count. *)
Definition local_prune_stdout (committed : nat) formatted written flushed :=
  (committed, stdout_report_succeeded formatted written flushed).

Theorem local_prune_stdout_failure_keeps_committed_count committed formatted written flushed :
  stdout_report_succeeded formatted written flushed = false ->
  local_prune_stdout committed formatted written flushed = (committed, false).
Proof. unfold local_prune_stdout. now intros ->. Qed.

Print Assumptions local_prune_stdout_failure_keeps_committed_count.

(* An offline integrity check finishes before its result is written. A
   failed stream must not turn its verdict into a refusal or hide custody. *)
Inductive integrity_outcome := InspectionRefused | VerifiedPass | VerifiedFail.

Definition integrity_exit_ok outcome released delivered :=
  match outcome with
  | VerifiedPass => released && delivered
  | InspectionRefused | VerifiedFail => false
  end.

Definition integrity_output_fallback (outcome : integrity_outcome) (released delivered : bool) :=
  if delivered then None else Some (outcome, released).

Theorem offline_integrity_success_requires_verdict_release_and_delivery
    outcome released delivered :
  integrity_exit_ok outcome released delivered = true <->
  outcome = VerifiedPass /\ released = true /\ delivered = true.
Proof. destruct outcome, released, delivered; cbn; intuition discriminate. Qed.

Theorem offline_integrity_output_failure_preserves_verdict_and_release outcome released :
  integrity_output_fallback outcome released false = Some (outcome, released).
Proof. reflexivity. Qed.

Print Assumptions offline_integrity_success_requires_verdict_release_and_delivery.
Print Assumptions offline_integrity_output_failure_preserves_verdict_and_release.

(* The scrub report is available only after successful verification and
   claim release. Failed text delivery retains the same report on stderr. *)
Definition offline_snapshot_scrub_text {Report : Type}
    (verified : option Report) (released written flushed : bool) :=
  match verified with
  | Some report =>
      if released then
        if written && flushed then (true, None) else (false, Some report)
      else (false, None)
  | None => (false, None)
  end.

Theorem offline_snapshot_scrub_text_failure_keeps_verified_report {Report : Type}
    (report : Report) written flushed :
  written = false \/ flushed = false ->
  offline_snapshot_scrub_text (Some report) true written flushed = (false, Some report).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Theorem offline_snapshot_scrub_text_refuses_confirmation_without_release {Report : Type}
    (verified : option Report) written flushed :
  offline_snapshot_scrub_text verified false written flushed = (false, None).
Proof. now destruct verified. Qed.

Print Assumptions offline_snapshot_scrub_text_failure_keeps_verified_report.
Print Assumptions offline_snapshot_scrub_text_refuses_confirmation_without_release.

(* The canonical text report carries the exact selected stamp and copy
   finding. A failed stream retains both and cannot deliver a passing exit. *)
Definition canonical_integrity_text_delivery {Stamp Copies : Type}
    (stamp : Stamp) (copies : Copies) outcome written flushed :=
  let delivered := stdout_report_succeeded true written flushed in
  (integrity_exit_ok outcome true delivered,
   if delivered then None else Some (stamp, copies)).

Theorem failed_canonical_integrity_text_preserves_stamp_and_copies
    {Stamp Copies : Type} (stamp : Stamp) (copies : Copies) outcome written flushed :
  written = false \/ flushed = false ->
  canonical_integrity_text_delivery stamp copies outcome written flushed =
    (false, Some (stamp, copies)).
Proof. destruct written, flushed, outcome; simpl; intuition discriminate. Qed.

Print Assumptions failed_canonical_integrity_text_preserves_stamp_and_copies.

(* Snapshot capture owns a Pool borrow. Once the bytes have been captured,
   publishing them needs neither that borrow nor the FUSE engine lock. *)
Definition may_write_on_mount captured pool_borrowed engine_locked :=
  captured && negb pool_borrowed && negb engine_locked.

Theorem mounted_output_can_run_after_capture : may_write_on_mount true false false = true.
Proof. reflexivity. Qed.

Theorem mounted_output_rejects_reentrant_lock captured pool_borrowed :
  may_write_on_mount captured pool_borrowed true = false.
Proof. destruct captured, pool_borrowed; reflexivity. Qed.

Definition send_on_mount encoded pool_borrowed engine_locked synced path :=
  publish (may_write_on_mount encoded pool_borrowed engine_locked) synced path.

Theorem mounted_send_requires_encoded_bytes_and_released_locks encoded borrowed locked synced :
  send_on_mount encoded borrowed locked synced Vacant = Complete ->
  encoded = true /\ borrowed = false /\ locked = false /\ synced = true.
Proof. destruct encoded, borrowed, locked, synced; cbn; intuition discriminate. Qed.

(* Model path components before filesystem lookup, without interpreting
   symlinks or requiring the final entry to exist. *)
Inductive output_path := Relative (parts : list nat) | Absolute (parts : list nat).

Definition anchor_output caller path :=
  match path with Relative parts => Absolute (caller ++ parts) | Absolute _ => path end.

Definition resolve_output cwd path :=
  match path with Relative parts => cwd ++ parts | Absolute parts => parts end.

Theorem live_output_preserves_caller_lookup caller owner path :
  resolve_output owner (anchor_output caller path) = resolve_output caller path.
Proof. destruct path; reflexivity. Qed.

(* Stdout has no destination entry. A file lookup is in the caller;
   the owner still checks for a concurrent entry when publishing. *)
Definition may_request_extract (path : option destination) :=
  match path with None | Some Vacant => true | Some _ => false end.

Theorem occupied_extract_output_skips_owner :
  may_request_extract (Some Previous) = false.
Proof. reflexivity. Qed.

Theorem stdout_extract_still_reaches_owner : may_request_extract None = true.
Proof. reflexivity. Qed.

(* A file request is checked before anchoring, which might otherwise erase
   a directory-only suffix. The owner still rechecks the resolved name. *)
Inductive output_leaf := FileName | DirectoryOnly.
Definition may_route_snapshot_output (leaf : option output_leaf) path :=
  match leaf with
  | Some DirectoryOnly => false
  | _ => may_request_extract path
  end.

Theorem directory_only_output_is_refused_before_routing path :
  may_route_snapshot_output (Some DirectoryOnly) path = false.
Proof. reflexivity. Qed.

Theorem ordinary_file_output_still_checks_occupancy path :
  may_route_snapshot_output (Some FileName) path = may_request_extract path.
Proof. reflexivity. Qed.

Print Assumptions directory_only_output_is_refused_before_routing.
Print Assumptions ordinary_file_output_still_checks_occupancy.

(* Delivery cannot change a confirmed hold count. In particular, a
   confirmed zero is distinct from a refused mutation. *)
Definition local_hold_receipt (confirmed : option nat) formatted written flushed :=
  (confirmed, match confirmed with
  | Some _ => stdout_report_succeeded formatted written flushed
  | None => false
  end).

Theorem local_hold_stdout_failure_keeps_confirmed_count count formatted written flushed :
  stdout_report_succeeded formatted written flushed = false ->
  local_hold_receipt (Some count) formatted written flushed = (Some count, false).
Proof. unfold local_hold_receipt. now intros ->. Qed.

Print Assumptions local_hold_stdout_failure_keeps_confirmed_count.
