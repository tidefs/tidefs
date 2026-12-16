(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat.
From Stdlib Require Import List.

(* The ordinary catalog owner is detached. Its claim excludes another live
   owner even if the default filesystem does not exist. *)
Definition destroy_preflight claimed authenticated quiescent leaf :=
  claimed && authenticated && quiescent && leaf.

Definition select_destroy claimed authenticated quiescent leaf
    (admitted recovered : nat) :=
  destroy_preflight claimed authenticated quiescent leaf && Nat.eqb admitted recovered.

Theorem no_claim_no_destroy authenticated quiescent leaf admitted recovered :
  select_destroy false authenticated quiescent leaf admitted recovered = false.
Proof. reflexivity. Qed.

Theorem destroy_requires_authenticated_quiescent_leaf claimed auth quiet leaf admitted recovered :
  select_destroy claimed auth quiet leaf admitted recovered = true ->
  auth = true /\ quiet = true /\ leaf = true /\ admitted = recovered.
Proof.
  unfold select_destroy, destroy_preflight.
  repeat rewrite andb_true_iff. rewrite Nat.eqb_eq. tauto.
Qed.

Definition admits_filesystem_destroy_target (_force mounted children snapshots : bool) :=
  negb (mounted || children || snapshots).

Theorem force_never_overrides_filesystem_destroy_prerequisites force mounted children snapshots :
  mounted = true \/ children = true \/ snapshots = true ->
  admits_filesystem_destroy_target force mounted children snapshots = false.
Proof. destruct mounted, children, snapshots; simpl; intuition discriminate. Qed.

Definition admits_authenticated_snapshot_state (snapshots clones : bool) :=
  negb (snapshots || clones).

Theorem retained_authenticated_snapshot_refuses_destroy snapshots clones :
  snapshots = true \/ clones = true ->
  admits_authenticated_snapshot_state snapshots clones = false.
Proof. destruct snapshots, clones; simpl; intuition discriminate. Qed.

(* The observations describe the target dataset, not the mounted root's
   access. None represents unreadable flags; Some false is not writable. *)
Definition admits_destroy_feature_access (access : option bool) :=
  match access with Some true => true | _ => false end.

Definition select_destroy_with_feature_access claimed auth quiet leaf admitted recovered
    inspected writer :=
  select_destroy claimed auth quiet leaf admitted recovered &&
  (admits_destroy_feature_access inspected && admits_destroy_feature_access writer).

Theorem offline_destroy_requires_writable_features_in_both_views
    claimed auth quiet leaf admitted recovered inspected writer :
  select_destroy_with_feature_access claimed auth quiet leaf admitted recovered inspected writer = true ->
  inspected = Some true /\ writer = Some true.
Proof.
  unfold select_destroy_with_feature_access, admits_destroy_feature_access.
  destruct inspected as [[]|], writer as [[]|]; rewrite !andb_true_iff;
    intuition discriminate.
Qed.

(* A verified absent pointer supplies the empty feature set. An unreadable
   pointer supplies no access decision, even if a serving read can fall back. *)
Inductive FeaturePointerObservation :=
| FeaturePointerAbsent
| FeaturePointerUnreadable
| FeaturePointerChecked (writable : bool).

Definition destroy_feature_access pointer :=
  match pointer with
  | FeaturePointerAbsent => Some true
  | FeaturePointerUnreadable => None
  | FeaturePointerChecked writable => Some writable
  end.

Theorem unreadable_feature_pointer_never_admits_destroy :
  admits_destroy_feature_access (destroy_feature_access FeaturePointerUnreadable) = false.
Proof. reflexivity. Qed.

(* A mounted owner supplies the exclusive claim, not authentication for a
   different detached filesystem selected through the shared catalog. *)
Theorem live_owner_still_requires_detached_authentication quiet leaf admitted recovered :
  select_destroy true false quiet leaf admitted recovered = false.
Proof. reflexivity. Qed.

(* An imported read-only Pool can resolve a named filesystem or volume,
   but cannot select its deletion. Refuse before checking its storage. *)
Definition live_destroy_disposition (writable admitted : bool) : option bool :=
  if writable then Some admitted else None.

Theorem read_only_live_destroy_refuses_before_selection admitted :
  live_destroy_disposition false admitted = None.
Proof. reflexivity. Qed.

(* A newer raw tombstone can hide the head from the ordinary lookup
   without clearing the selected prefix or a pending selector repair. *)
Definition admits_intent_absence raw_head held repair :=
  negb (raw_head || held || repair).

Theorem held_or_unsettled_intent_refuses_destroy raw_head held repair :
  held = true \/ repair = true -> admits_intent_absence raw_head held repair = false.
Proof. unfold admits_intent_absence. intros [-> | ->]; now rewrite !orb_true_r. Qed.

(* Primary payload absence is not Pool-wide absence. The Pool read may
   establish absence, find a current marker, or leave authority uncertain. *)
Definition admits_orphan_absence primary_marker (pool_marker : option bool) :=
  negb primary_marker &&
  match pool_marker with Some false => true | _ => false end.

Theorem primary_absence_cannot_override_a_current_orphan_receipt :
  admits_orphan_absence false (Some true) = false.
Proof. reflexivity. Qed.

Theorem uncertain_orphan_receipt_refuses_destroy primary_marker :
  admits_orphan_absence primary_marker None = false.
Proof. destruct primary_marker; reflexivity. Qed.

(* The derivative marker is not the selected inode table. Both checks are
   required before admission, even when the marker is genuinely absent. *)
Definition admits_orphan_quiescence primary_marker pool_marker zero_link :=
  admits_orphan_absence primary_marker pool_marker && negb zero_link.

Theorem selected_zero_link_inode_refuses_destroy primary_marker pool_marker :
  admits_orphan_quiescence primary_marker pool_marker true = false.
Proof. unfold admits_orphan_quiescence. cbn. apply andb_false_r. Qed.

(* An absent paged index is ordinary. A selected index that cannot be
   authenticated or decoded must not be discarded by selecting destruction. *)
Definition reclaim_index_admitted (readable : option bool) :=
  match readable with None => true | Some valid => valid end.

Definition select_destroy_with_reclaim_index claimed auth quiet leaf admitted recovered
    (inspected writer : option bool) :=
  select_destroy claimed auth quiet leaf admitted recovered &&
  reclaim_index_admitted inspected && reclaim_index_admitted writer.

Theorem unreadable_inspected_index_refuses_destroy claimed auth quiet leaf admitted recovered writer :
  select_destroy_with_reclaim_index claimed auth quiet leaf admitted recovered (Some false) writer = false.
Proof. unfold select_destroy_with_reclaim_index, reclaim_index_admitted. now rewrite andb_false_r. Qed.

Theorem unreadable_writer_index_refuses_destroy claimed auth quiet leaf admitted recovered inspected :
  select_destroy_with_reclaim_index claimed auth quiet leaf admitted recovered inspected (Some false) = false.
Proof. unfold select_destroy_with_reclaim_index, reclaim_index_admitted. apply andb_false_r. Qed.

(* An authenticated index is not evidence that the pages it names are
   readable. The implementation checks each page against its index row. *)
Definition admits_reclaim_pages (inspected writer : list bool) :=
  forallb (fun valid => valid) inspected && forallb (fun valid => valid) writer.

Theorem admitted_reclaim_pages_are_readable_in_both_views inspected writer :
  admits_reclaim_pages inspected writer = true ->
  forall valid, In valid inspected \/ In valid writer -> valid = true.
Proof.
  unfold admits_reclaim_pages. intros H valid [Found | Found];
    apply andb_true_iff in H as [I W].
  - exact (proj1 (forallb_forall _ _) I _ Found).
  - exact (proj1 (forallb_forall _ _) W _ Found).
Qed.

(* Readable pages can still fail row decoding or the ordering required by
   recovery. The order check carries the preceding row across page edges. *)
Definition admits_reclaim_queue inspected writer decoded ordered :=
  admits_reclaim_pages inspected writer && decoded && ordered.

Theorem invalid_reclaim_rows_refuse_destroy inspected writer decoded ordered :
  decoded = false \/ ordered = false ->
  admits_reclaim_queue inspected writer decoded ordered = false.
Proof.
  unfold admits_reclaim_queue. intros [-> | ->]; now rewrite !andb_false_r.
Qed.

(* A selected index wins, including an empty one. Fall back to the
   legacy object only when no paged index is selected. *)
Definition admits_selected_reclaim paged legacy :=
  match paged with Some valid => valid | None => reclaim_index_admitted legacy end.

Theorem invalid_legacy_queue_without_index_refuses_destroy :
  admits_selected_reclaim None (Some false) = false.
Proof. reflexivity. Qed.

Theorem selected_index_is_independent_of_legacy_queue index legacy :
  admits_selected_reclaim (Some index) legacy = index.
Proof. reflexivity. Qed.

Definition remove_selected {Root : Type} (previous : nat -> option Root)
    (admitted recovered : nat) (selectable : bool) :=
  fun id => if selectable && Nat.eqb admitted recovered && Nat.eqb id recovered
    then None else previous id.

Theorem remove_selected_preserves_sibling {Root : Type} (previous : nat -> option Root)
    admitted recovered selectable id :
  id <> admitted -> remove_selected previous admitted recovered selectable id = previous id.
Proof.
  intros H. unfold remove_selected.
  destruct selectable, (Nat.eqb admitted recovered) eqn:A, (Nat.eqb id recovered) eqn:I;
    cbn; try reflexivity.
  apply Nat.eqb_eq in A, I. congruence.
Qed.

Print Assumptions no_claim_no_destroy.
Print Assumptions destroy_requires_authenticated_quiescent_leaf.
Print Assumptions live_owner_still_requires_detached_authentication.
Print Assumptions remove_selected_preserves_sibling.

(* Receipt delivery begins only after the deletion and clean export. A
   failed write or flush reports the deleted filesystem without success. *)
Definition deliver_filesystem_destroy {Identity : Type} (deleted : Identity)
    (exported written flushed : bool) :=
  if exported then
    (written && flushed, Some deleted)
  else (false, None).

Theorem successful_filesystem_destroy_receipt_names_deleted_filesystem
    {Identity : Type} (deleted : Identity) :
  deliver_filesystem_destroy deleted true true true = (true, Some deleted).
Proof. reflexivity. Qed.

Theorem failed_filesystem_destroy_receipt_names_deleted_filesystem
    {Identity : Type} (deleted : Identity) written flushed :
  written = false \/ flushed = false ->
  deliver_filesystem_destroy deleted true written flushed = (false, Some deleted).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_filesystem_destroy_receipt_names_deleted_filesystem.

(* Export failure can report a confirmed deletion, but a failed or
   uncertain selection has no committed identity to report. *)
Definition destroy_export_failure_identity {Identity : Type}
    (committed : option Identity) (requires_reopen exported : bool) :=
  if requires_reopen || exported then None else committed.

Theorem failed_export_names_only_a_confirmed_destroyed_filesystem
    {Identity : Type} (deleted : Identity) :
  destroy_export_failure_identity (Some deleted) false false = Some deleted /\
  destroy_export_failure_identity (@None Identity) false false = None /\
  destroy_export_failure_identity (Some deleted) true false = None.
Proof. repeat split. Qed.

Section DetachedRetirement.

(* Birth identifies an exact object incarnation, not just its hash key.
   Enumeration must separately establish complete debt and keep the inputs
   needed by future batches; a lost reference is not release evidence. *)
Context {Birth : Type}.

Inductive retirement_view :=
| Named (debt : list Birth)
| Detached (debt : list Birth)
| Completed.

Definition transfer_debt (selected : bool) (debt : list Birth) :=
  if selected then Detached debt else Named debt.

Definition released_in_batch (certified unprotected handed_off : Birth -> bool)
    (birth : Birth) :=
  certified birth && unprotected birth && handed_off birth.

(* The Store selection pairs durable retirement evidence with advancing
   the obligation. A cut with unknown selection must reopen, not apply the
   staged result as though its selector won. *)
Definition settle_debt (selected : bool) certified unprotected handed_off view :=
  match view with
  | Detached debt =>
      if selected then
        Detached (filter (fun b => negb (released_in_batch certified unprotected handed_off b)) debt)
      else view
  | _ => view
  end.

Definition finish_retirement view :=
  match view with Detached nil => Completed | _ => view end.

Theorem no_release_before_destroy_selection selected certified unprotected handed_off debt :
  settle_debt selected certified unprotected handed_off (transfer_debt false debt) = Named debt.
Proof. reflexivity. Qed.

Theorem unselected_batch_preserves_detached_debt certified unprotected handed_off debt :
  settle_debt false certified unprotected handed_off (transfer_debt true debt) = Detached debt.
Proof. reflexivity. Qed.

Theorem selected_batch_keeps_every_unreleased_birth certified unprotected handed_off debt birth :
  In birth debt ->
  In birth (filter (fun b => negb (released_in_batch certified unprotected handed_off b)) debt)
  \/ (certified birth = true /\ unprotected birth = true /\ handed_off birth = true).
Proof.
  intros Hin. destruct (released_in_batch certified unprotected handed_off birth) eqn:R.
  - right. unfold released_in_batch in R. rewrite !andb_true_iff in R. tauto.
  - left. apply filter_In. rewrite R. now split.
Qed.

Theorem a_live_or_remaining_dependency_stays_owed certified unprotected handed_off debt birth :
  In birth debt -> unprotected birth = false ->
  In birth (filter (fun b => negb (released_in_batch certified unprotected handed_off b)) debt).
Proof.
  intros Hin Protected. apply filter_In. split; [exact Hin|].
  unfold released_in_batch. now rewrite Protected, !andb_false_r.
Qed.

Theorem completion_requires_no_outstanding_debt debt :
  finish_retirement (Detached debt) = Completed -> debt = nil.
Proof. destruct debt; [reflexivity|discriminate]. Qed.

End DetachedRetirement.
