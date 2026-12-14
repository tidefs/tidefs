(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia PeanoNat.
Import ListNotations.

(* A qualified bookmark edit can cross from read-only admission to the
   writer only for the same filesystem and entry on a writable root. *)
Definition recovered_bookmark_may_edit (same_filesystem same_entry writable : bool) :=
  same_filesystem && same_entry && writable.

Theorem recovered_bookmark_requires_same_entry_in_same_filesystem
    same_filesystem same_entry writable :
  recovered_bookmark_may_edit same_filesystem same_entry writable = true ->
  same_filesystem = true /\ same_entry = true /\ writable = true.
Proof. destruct same_filesystem, same_entry, writable; cbn; intuition discriminate. Qed.

Print Assumptions recovered_bookmark_requires_same_entry_in_same_filesystem.

(* Snapshot creation can retain a sparse source, but a referenced map must
   authenticate in both the inspected and recovered views. *)
Definition verified_snapshot_source_map (node : option bool) :=
  match node with None => true | Some valid => valid end.

Definition can_capture_volume inspected recovered :=
  verified_snapshot_source_map inspected && verified_snapshot_source_map recovered.

Theorem damaged_source_map_refuses_preflight :
  verified_snapshot_source_map (Some false) = false.
Proof. reflexivity. Qed.

Theorem damaged_recovered_source_map_cannot_be_captured inspected :
  can_capture_volume inspected (Some false) = false.
Proof. unfold can_capture_volume. simpl. apply andb_false_r. Qed.

(* Capturing a volume advances its selected root and therefore requires
   writable access in both the inspected and recovered catalogs. *)
Definition can_capture_writable_volume inspected recovered :=
  negb inspected && negb recovered.

Theorem read_only_source_refuses_snapshot inspected :
  can_capture_writable_volume inspected true = false.
Proof. unfold can_capture_writable_volume. simpl. apply andb_false_r. Qed.

Theorem volume_snapshot_needs_both_writable_views inspected recovered :
  can_capture_writable_volume inspected recovered = true ->
  inspected = false /\ recovered = false.
Proof. destruct inspected, recovered; simpl; intuition discriminate. Qed.

(* Deletion requires a valid reclaim graph and a candidate count within the
   plan limit, both before activation and again in the recovered view. *)
Definition admits_volume_snapshot_delete verified candidates limit :=
  verified && (candidates <=? limit).

Theorem damaged_retained_map_refuses_delete_preflight candidates limit :
  admits_volume_snapshot_delete false candidates limit = false.
Proof. reflexivity. Qed.

Theorem volume_snapshot_delete_requires_both_reclaim_plans
    inspected recovered initial count limit :
  admits_volume_snapshot_delete inspected initial limit &&
  admits_volume_snapshot_delete recovered count limit = true ->
  inspected = true /\ recovered = true /\ initial <= limit /\ count <= limit.
Proof.
  unfold admits_volume_snapshot_delete. rewrite !andb_true_iff, !Nat.leb_le. tauto.
Qed.

(* Offline filesystem deletion reads the captured manifest before writable
   recovery. The writer still checks the exact admitted snapshot reference. *)
Definition may_activate_filesystem_snapshot_delete catalog_valid manifest_readable :=
  catalog_valid && manifest_readable.

Theorem unreadable_captured_manifest_refuses_filesystem_delete_activation catalog_valid :
  may_activate_filesystem_snapshot_delete catalog_valid false = false.
Proof. unfold may_activate_filesystem_snapshot_delete. apply andb_false_r. Qed.

(* On a mounted owner the same preflight precedes the deleting selection,
   not the later reclaim handoff. *)
Definition live_filesystem_snapshot_retained catalog_valid manifest_readable selected :=
  negb (may_activate_filesystem_snapshot_delete catalog_valid manifest_readable && selected).

Theorem unreadable_captured_manifest_keeps_live_filesystem_snapshot catalog_valid selected :
  live_filesystem_snapshot_retained catalog_valid false selected = true.
Proof.
  unfold live_filesystem_snapshot_retained.
  now rewrite unreadable_captured_manifest_refuses_filesystem_delete_activation.
Qed.

(* Ordinary volume removal adds a catalog admission check before the same
   reclaim plan. Either refusal prevents opening the offline writer. *)
Definition admits_offline_volume_destroy catalog_valid graph_valid candidates limit :=
  catalog_valid && admits_volume_snapshot_delete graph_valid candidates limit.

Theorem offline_volume_destroy_requires_valid_catalog_and_reclaim
    catalog graph count limit :
  admits_offline_volume_destroy catalog graph count limit = true ->
  catalog = true /\ graph = true /\ count <= limit.
Proof.
  unfold admits_offline_volume_destroy, admits_volume_snapshot_delete.
  rewrite !andb_true_iff, Nat.leb_le. tauto.
Qed.

(* A matching voter binding denies local authority before checking the
   proposed reclaim graph. Report it as refusal, not damage to the Pool. *)
Inductive volume_destroy_admission := QuorumRequired | InvalidDestroyPlan | DestroyAllowed.

Definition check_volume_destroy (bound : option nat) (target : nat)
    (catalog graph : bool) (count limit : nat) :=
  if match bound with Some dataset => dataset =? target | None => false end then QuorumRequired
  else if admits_offline_volume_destroy catalog graph count limit then DestroyAllowed
  else InvalidDestroyPlan.

Theorem matching_voter_binding_precedes_destroy_plan target catalog graph count limit :
  check_volume_destroy (Some target) target catalog graph count limit = QuorumRequired.
Proof. unfold check_volume_destroy. now rewrite Nat.eqb_refl. Qed.

(* Promotion only changes lineage. Deletion also needs the reclaim plan. *)
Definition admits_offline_volume_clone_change (deleting lineage graph : bool) (count limit : nat) :=
  lineage && (if deleting then admits_volume_snapshot_delete graph count limit else true).

Theorem clone_delete_needs_reclaim_before_activation lineage graph count limit :
  admits_offline_volume_clone_change true lineage graph count limit = true ->
  lineage = true /\ graph = true /\ count <= limit.
Proof. apply offline_volume_destroy_requires_valid_catalog_and_reclaim. Qed.

(* After logical deletion and clean export, output failure must not hide
   the deleted identity or promote the reclaim outcome to secure erasure. *)
Definition deliver_offline_volume_destroy {identity reclaim : Type}
    (deleted : identity) (outcome : reclaim) (written flushed : bool) :=
  if written && flushed then (true, None) else (false, Some (deleted, outcome, false)).

Theorem failed_volume_destroy_receipt_preserves_logical_deletion
    {identity reclaim : Type} (deleted : identity) (outcome : reclaim) written flushed :
  written = false \/ flushed = false ->
  deliver_offline_volume_destroy deleted outcome written flushed =
    (false, Some (deleted, outcome, false)).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_volume_destroy_receipt_preserves_logical_deletion.

Theorem clone_promotion_does_not_require_reclaim lineage graph count limit :
  admits_offline_volume_clone_change false lineage graph count limit = lineage.
Proof. destruct lineage; reflexivity. Qed.

(* Once the clone and lineage have been admitted, only deletion changes
   the volume root. Promotion does not remove that root. *)
Definition clone_change_requires_quorum (deleting : bool) (bound : option nat) (clone : nat) :=
  deleting && match bound with Some dataset => dataset =? clone | None => false end.

Theorem deleting_bound_clone_requires_quorum clone :
  clone_change_requires_quorum true (Some clone) clone = true.
Proof. unfold clone_change_requires_quorum. now rewrite Nat.eqb_refl. Qed.

Theorem promoting_bound_clone_keeps_local_authority clone :
  clone_change_requires_quorum false (Some clone) clone = false.
Proof. reflexivity. Qed.

(* One source filesystem keyspace, held by its exclusive Pool writer. The
   occupancy predicate is true if any transaction key it would write is
   already present (including a receipt or a partial preparation). This
   model assumes the carrier probes these keys without losing read errors. *)
Fixpoint first_absent (occupied : nat -> bool) (candidate stride fuel : nat)
    : option nat :=
  match fuel with
  | 0 => None
  | S remaining =>
      if occupied candidate
      then first_absent occupied (candidate + stride) stride remaining
      else Some candidate
  end.

Theorem selection_is_absent_and_advances :
  forall occupied fuel start stride selected,
    first_absent occupied start stride fuel = Some selected ->
    occupied selected = false /\ exists steps, selected = start + steps * stride.
Proof.
  intros occupied fuel. induction fuel as [|fuel IH]; intros start stride selected H.
  - discriminate.
  - cbn in H. destruct (occupied start) eqn:E.
    + specialize (IH _ _ _ H) as [Absent [steps At]]. split; [exact Absent|].
      exists (S steps). cbn. lia.
    + injection H as <-. split; [exact E|]. exists 0. cbn. lia.
Qed.

Definition transaction_floor (generation : nat) (sources : list nat) : nat :=
  fold_left (fun floor source => Nat.max floor (S source)) sources generation.

Theorem transaction_floor_covers_sources : forall sources generation,
  generation <= transaction_floor generation sources /\
  (forall source, In source sources -> source < transaction_floor generation sources).
Proof.
  induction sources as [|s l IH]; intros generation.
  - cbn. split; [lia|contradiction].
  - change (generation <= transaction_floor (Nat.max generation (S s)) l /\
            (forall source, s = source \/ In source l ->
                            source < transaction_floor (Nat.max generation (S s)) l)).
    specialize (IH (Nat.max generation (S s))) as [Bound Members].
    pose proof (Nat.le_max_l generation (S s)).
    pose proof (Nat.le_max_r generation (S s)).
    split; [lia|]. intros source [<-|InTail]; [lia|now apply Members].
Qed.

(* Starting at the ring placement of the floor, retrying by an entire
   ring never skips a logical root slot. In Rust, checked addition refuses
   overflow instead of permitting wrap; the finite model may return None. *)
Theorem canonical_selection_preserves_ring_and_follows_retained_sources :
  forall occupied sources generation fuel start selected,
    transaction_floor generation sources <= start ->
    first_absent occupied start 4 fuel = Some selected ->
    occupied selected = false /\ selected mod 4 = start mod 4 /\
    (forall source, In source sources -> source < selected).
Proof.
  intros occupied sources generation fuel start selected Floor Pick.
  apply selection_is_absent_and_advances in Pick as [Free [steps At]].
  split; [exact Free|]. split.
  - rewrite At.
    apply Nat.Div0.mod_add.
  - intros source Member.
    pose proof (proj2 (transaction_floor_covers_sources sources generation) source Member). lia.
Qed.

(* A torn publication may leave some prepared objects behind but cannot
   make its root visible. The next publication must use another vacant id
   from the same successor slot, not overwrite the abandoned objects. *)
Theorem interrupted_preparation_is_not_reused :
  forall occupied fuel previous start selected,
    previous < start -> occupied start = true ->
    first_absent occupied start 4 fuel = Some selected ->
    start < selected /\ occupied selected = false /\
    previous < selected /\ selected mod 4 = start mod 4.
Proof.
  intros occupied fuel previous start selected After Collision Pick.
  apply selection_is_absent_and_advances in Pick as [Free [steps At]].
  assert (start <> selected) by (intro Eq; rewrite <- Eq in Free; congruence).
  repeat split; try lia; try exact Free.
  rewrite At. apply Nat.Div0.mod_add.
Qed.

Example skip_occupied_snapshot_successor :
  first_absent (fun tx => tx =? 4) 4 1 2 = Some 5.
Proof. reflexivity. Qed.

Example fail_closed_when_no_candidate_was_checked_free :
  first_absent (fun _ => true) 4 1 2 = None.
Proof. reflexivity. Qed.

Print Assumptions selection_is_absent_and_advances.
Print Assumptions transaction_floor_covers_sources.
Print Assumptions canonical_selection_preserves_ring_and_follows_retained_sources.
Print Assumptions interrupted_preparation_is_not_reused.

(* There need not be a previously selected filesystem root. Dataset creation
   starts from its initial floor and still must not overwrite staged keys. *)
Theorem initial_preparation_skips_occupied_floor :
  forall occupied fuel floor selected,
    occupied floor = true -> first_absent occupied floor 4 fuel = Some selected ->
    floor < selected /\ occupied selected = false /\ selected mod 4 = floor mod 4.
Proof.
  intros occupied fuel floor selected Occupied Pick.
  apply selection_is_absent_and_advances in Pick as [Free [steps At]].
  assert (floor <> selected) by (intro Eq; rewrite <- Eq in Free; congruence).
  split; [lia|]. split; [exact Free|]. rewrite At. apply Nat.Div0.mod_add.
Qed.
Print Assumptions initial_preparation_skips_occupied_floor.

(* The pathname is not an immutable snapshot. The writer compares the
   admitted typed reference with the reference at that path after recovery. *)
Definition rollback_admits (admitted recovered : nat * nat) :=
  (fst admitted =? fst recovered) && (snd admitted =? snd recovered).

Theorem rollback_admits_only_the_recovered_exact_reference admitted recovered :
  rollback_admits admitted recovered = true -> admitted = recovered.
Proof.
  destruct admitted as [identity digest], recovered as [next_identity next_digest].
  unfold rollback_admits. cbn. intros H.
  apply andb_true_iff in H as [I D].
  apply Nat.eqb_eq in I. apply Nat.eqb_eq in D. now subst.
Qed.

(* Destroy has the same exact-reference admission as rollback. A different
   reference must leave the reselected catalog entry in place. *)
Definition destroy_admitted_snapshot (admitted recovered : nat * nat) :=
  if rollback_admits admitted recovered then None else Some recovered.

Theorem destroy_preserves_a_replaced_snapshot admitted recovered :
  admitted <> recovered -> destroy_admitted_snapshot admitted recovered = Some recovered.
Proof.
  intros Different. unfold destroy_admitted_snapshot.
  destruct (rollback_admits admitted recovered) eqn:Selected; [|reflexivity].
  exfalso. apply Different. now apply rollback_admits_only_the_recovered_exact_reference.
Qed.

(* Writable recovery can change the hold count without changing the root
   reference. Recheck both before removing an admitted filesystem snapshot. *)
Definition filesystem_snapshot_destroy_admits admitted recovered writable holds :=
  rollback_admits admitted recovered && writable && (holds =? 0).

Theorem filesystem_snapshot_destroy_requires_exact_writable_unheld
    admitted recovered writable holds :
  filesystem_snapshot_destroy_admits admitted recovered writable holds = true ->
  admitted = recovered /\ writable = true /\ holds = 0.
Proof.
  unfold filesystem_snapshot_destroy_admits. rewrite !andb_true_iff, Nat.eqb_eq.
  intros [[Same Writable] Unheld].
  split; [now apply rollback_admits_only_the_recovered_exact_reference | auto].
Qed.

Print Assumptions filesystem_snapshot_destroy_requires_exact_writable_unheld.

(* Creation admits a source identity, not its preflight generation. A
   recovered root of that same volume is the content to capture. *)
Definition capture_admitted_volume (admitted recovered generation : nat) :=
  if admitted =? recovered then Some generation else None.

Theorem capture_uses_the_recovered_generation_of_the_admitted_volume
    admitted recovered generation selected :
  capture_admitted_volume admitted recovered generation = Some selected ->
  admitted = recovered /\ selected = generation.
Proof.
  unfold capture_admitted_volume.
  destruct (admitted =? recovered) eqn:Same; [|discriminate].
  intros H. split; [now apply Nat.eqb_eq|congruence].
Qed.

(* Filesystem capture also checks the destination name after recovery.
   No capture is selected if it would replace an existing entry. *)
Definition capture_admitted_filesystem
    (admitted recovered generation : nat) (writable vacant : bool) :=
  if writable && vacant then capture_admitted_volume admitted recovered generation else None.

Theorem filesystem_capture_requires_exact_writable_source_and_vacant_name
    admitted recovered generation writable vacant selected :
  capture_admitted_filesystem admitted recovered generation writable vacant = Some selected ->
  admitted = recovered /\ selected = generation /\ writable = true /\ vacant = true.
Proof.
  destruct writable, vacant; cbn; try discriminate.
  intro captured.
  apply capture_uses_the_recovered_generation_of_the_admitted_volume in captured as [same current].
  auto.
Qed.

Print Assumptions filesystem_capture_requires_exact_writable_source_and_vacant_name.

(* A hold operation addresses the admitted retained reference, but computes
   its count change on the recovered state of that same snapshot. *)
Definition change_admitted_snapshot_hold (admitted recovered : nat * nat)
    (adjust : nat -> option nat) (count : nat) :=
  if rollback_admits admitted recovered then adjust count else None.

Theorem hold_change_requires_exact_snapshot_and_recovered_count
    admitted recovered adjust count next :
  change_admitted_snapshot_hold admitted recovered adjust count = Some next ->
  admitted = recovered /\ adjust count = Some next.
Proof.
  unfold change_admitted_snapshot_hold.
  destruct (rollback_admits admitted recovered) eqn:Same; [|discriminate].
  intros H. split; [now apply rollback_admits_only_the_recovered_exact_reference|exact H].
Qed.

(* A qualified hold also requires the recovered filesystem and writable policy. *)
Definition change_qualified_snapshot_hold
    (filesystem recovered_filesystem : nat) (writable : bool)
    admitted recovered adjust count :=
  if Nat.eqb filesystem recovered_filesystem && writable
  then change_admitted_snapshot_hold admitted recovered adjust count else None.

Theorem qualified_hold_change_requires_exact_writable_filesystem
    filesystem recovered_filesystem writable admitted recovered adjust count next :
  change_qualified_snapshot_hold filesystem recovered_filesystem writable
    admitted recovered adjust count = Some next ->
  filesystem = recovered_filesystem /\ writable = true /\
  admitted = recovered /\ adjust count = Some next.
Proof.
  unfold change_qualified_snapshot_hold.
  destruct (_ && _) eqn:Gate; [|discriminate].
  apply andb_true_iff in Gate as [Same Writable].
  apply Nat.eqb_eq in Same.
  intro Changed. apply hold_change_requires_exact_snapshot_and_recovered_count in Changed.
  auto.
Qed.

Print Assumptions qualified_hold_change_requires_exact_writable_filesystem.

(* Before the first offline prune deletion, compare the entire deterministic
   selection of names and retained references against writable recovery. *)
Section OfflinePruneAdmission.
  Variable target : Type.
  Variable target_eq_dec : forall x y : target, {x = y} + {x <> y}.
  Variable manifest_readable : target -> bool.

  Definition prune_manifests_admitted (targets : list target) :=
    forallb manifest_readable targets.

  Theorem unreadable_prune_target_refuses_write_activation targets bad :
    In bad targets -> manifest_readable bad = false ->
    prune_manifests_admitted targets = false.
  Proof.
    intros Present Unreadable.
    unfold prune_manifests_admitted.
    destruct (forallb manifest_readable targets) eqn:Readable; [|reflexivity].
    rewrite forallb_forall in Readable.
    specialize (Readable bad Present). congruence.
  Qed.

  Definition admit_prune (admitted recovered : list target) :=
    if prune_manifests_admitted recovered then
      if list_eq_dec target_eq_dec admitted recovered then Some recovered else None
    else None.

  Theorem changed_prune_selection_deletes_nothing admitted recovered :
    admitted <> recovered -> admit_prune admitted recovered = None.
  Proof.
    unfold admit_prune.
    destruct (prune_manifests_admitted recovered); [|trivial].
    destruct (list_eq_dec target_eq_dec admitted recovered); congruence.
  Qed.

  Theorem admitted_prune_deletes_only_selected_targets admitted recovered deletions :
    admit_prune admitted recovered = Some deletions -> deletions = admitted.
  Proof.
    unfold admit_prune.
    destruct (prune_manifests_admitted recovered); [|discriminate].
    destruct (list_eq_dec target_eq_dec admitted recovered); congruence.
  Qed.

  Theorem unreadable_recovered_prune_target_prevents_first_delete admitted recovered bad :
    In bad recovered -> manifest_readable bad = false ->
    admit_prune admitted recovered = None.
  Proof.
    intros Present Unreadable. unfold admit_prune.
    now rewrite (unreadable_prune_target_refuses_write_activation recovered bad Present Unreadable).
  Qed.

  Definition noncoupled_mounted_prune (targets : list target) :=
    if prune_manifests_admitted targets then targets else [].

  Theorem unreadable_target_blocks_noncoupled_mounted_prune targets bad :
    In bad targets -> manifest_readable bad = false ->
    noncoupled_mounted_prune targets = [].
  Proof.
    intros Present Unreadable. unfold noncoupled_mounted_prune.
    now rewrite (unreadable_prune_target_refuses_write_activation targets bad Present Unreadable).
  Qed.
End OfflinePruneAdmission.

Print Assumptions unreadable_prune_target_refuses_write_activation.
Print Assumptions unreadable_recovered_prune_target_prevents_first_delete.
Print Assumptions unreadable_target_blocks_noncoupled_mounted_prune.

(* One checkpoint changes visibility for the whole group. Its reclaim handoff
   may fail, but cannot undo a confirmed deletion or authorize an unknown one. *)
Inductive PruneGroupOutcome :=
  | PruneGroupNotSelected
  | PruneGroupSelectionUnknown
  | PruneGroupSelected.

Section MountedPruneGroup.
  Variable name : Type.

  Definition reported_prune_deletions (earlier group : list name) outcome :=
    match outcome with
    | PruneGroupSelected => earlier ++ group
    | _ => earlier
    end.

  Definition prune_reclaim_handoff (group : list name) outcome :=
    match outcome with
    | PruneGroupSelected => group
    | _ => []
    end.

  Theorem unconfirmed_prune_group_has_no_new_report_or_handoff earlier group outcome :
    outcome <> PruneGroupSelected ->
    reported_prune_deletions earlier group outcome = earlier /\
    prune_reclaim_handoff group outcome = [].
  Proof. destruct outcome; simpl; intuition. Qed.

  Theorem confirmed_prune_group_is_reported_despite_handoff_failure earlier group :
    reported_prune_deletions earlier group PruneGroupSelected = earlier ++ group.
  Proof. reflexivity. Qed.
End MountedPruneGroup.

(* An ungrouped prune selects one name at a time. Stop if that deletion
   was not confirmed or if its handoff failed, even when it is reportable. *)
Definition prune_may_continue outcome handoff_ok : bool :=
  match outcome with
  | PruneGroupSelected => handoff_ok
  | _ => false
  end.

Theorem confirmed_single_prune_with_failed_handoff_reports_and_stops
    (name : Type) (earlier : list name) (selected : name) :
  reported_prune_deletions name earlier [selected] PruneGroupSelected =
    earlier ++ [selected] /\
  prune_may_continue PruneGroupSelected false = false.
Proof. split; reflexivity. Qed.

Print Assumptions unconfirmed_prune_group_has_no_new_report_or_handoff.
Print Assumptions confirmed_prune_group_is_reported_despite_handoff_failure.
Print Assumptions confirmed_single_prune_with_failed_handoff_reports_and_stops.

(* Explicit deletion can fail before selection, at an unknown selector,
   or during handoff after confirmed selection. Only the last reports a
   deletion and additionally requires reopening before more mutations. *)
Definition single_destroy_reports_deleted (outcome : PruneGroupOutcome) :=
  match outcome with PruneGroupSelected => true | _ => false end.

Definition single_destroy_must_reopen (outcome : PruneGroupOutcome) (handoff_ok : bool) :=
  match outcome with
  | PruneGroupSelected => negb handoff_ok
  | PruneGroupSelectionUnknown => true
  | _ => false
  end.

Theorem confirmed_destroy_with_failed_handoff_reports_deletion_and_requires_reopen :
  single_destroy_reports_deleted PruneGroupSelected = true /\
  single_destroy_must_reopen PruneGroupSelected false = true.
Proof. split; reflexivity. Qed.

Theorem uncertain_destroy_does_not_report_confirmed_deletion :
  single_destroy_reports_deleted PruneGroupSelectionUnknown = false /\
  single_destroy_must_reopen PruneGroupSelectionUnknown true = true.
Proof. split; reflexivity. Qed.

(* A read-only prune finding does not select a root. Losing the claim release
   changes the command status, not the finding or selected generation. *)
Definition finish_prune_noop {Report : Type} (report : Report) (released : bool) :=
  (report, 0, released).

Theorem failed_prune_noop_release_preserves_report_and_zero_deletions
    {Report : Type} (report : Report) :
  finish_prune_noop report false = (report, 0, false).
Proof. reflexivity. Qed.

Print Assumptions failed_prune_noop_release_preserves_report_and_zero_deletions.
