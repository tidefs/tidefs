(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One live owner. The root can be valid before the final sync completes.
   Reopening is outside this model; existing recovery validates the disk. *)
Inductive state := Dirty | NeedsFinalBarrier | Clean | RequiresReopen.
Inductive outcome := NeedsWork | Acknowledged | Refused.

Definition commit s :=
  match s with Dirty => NeedsFinalBarrier | _ => s end.

Definition finish s (succeeded : bool) :=
  match s with
  | NeedsFinalBarrier => if succeeded then Clean else RequiresReopen
  | _ => s
  end.

Definition retry s :=
  match s with
  | Clean => Acknowledged
  | RequiresReopen => Refused
  | _ => NeedsWork
  end.

Theorem a_failed_post_commit_barrier_refuses_clean_retry :
  retry (finish (commit Dirty) false) = Refused.
Proof. reflexivity. Qed.

Theorem same_owner_cannot_commit_away_a_failed_barrier :
  forall succeeded, retry (finish (commit RequiresReopen) succeeded) = Refused.
Proof. reflexivity. Qed.

Theorem clean_retry_requires_a_successful_barrier :
  forall succeeded, retry (finish (commit Dirty) succeeded) = Acknowledged ->
  succeeded = true.
Proof. destruct succeeded; simpl; congruence. Qed.

(* The owner consumes the exact selection only in the operation that obtained
   it. A contaminated suffix needs the original barrier. An uncertain final
   reread fences; it is not a reason to run the ordinary success path. *)
Inductive completion := Reuse | OriginalBarrier | Fence.
Definition scoped_finish (local fresh same clean verified : bool) :=
  if local && fresh && same && clean
  then if verified then Reuse else Fence
  else OriginalBarrier.

Theorem reuse_requires_fresh_local_exact_clean_verified : forall local fresh same clean verified,
  scoped_finish local fresh same clean verified = Reuse ->
  local = true /\ fresh = true /\ same = true /\ clean = true /\ verified = true.
Proof. intros [] [] [] [] []; simpl; try discriminate; auto. Qed.

Theorem dirty_store_keeps_the_original_barrier : forall local fresh same verified,
  scoped_finish local fresh same false verified = OriginalBarrier.
Proof. intros [] [] [] []; reflexivity. Qed.

Theorem uncertain_recheck_fences_the_owner :
  scoped_finish true true true true false = Fence /\ retry (finish NeedsFinalBarrier false) = Refused.
Proof. split; reflexivity. Qed.

Print Assumptions reuse_requires_fresh_local_exact_clean_verified.
Print Assumptions dirty_store_keeps_the_original_barrier.
Print Assumptions uncertain_recheck_fences_the_owner.

(* Exact includes the pending request, sealed dependency set, root and
   physical births. This result is consumed once by the caller. *)
Inductive reclaim_decision := IgnoreCancelled | Stale | Damage | Advance.

Definition collect_reclaim_check (cancelled exact verified : bool) :=
  if cancelled then IgnoreCancelled else
  if exact then if verified then Advance else Damage else Stale.

Definition clear_dirty_range decision (final_sync : state) (version_matches : bool) :=
  match decision, final_sync with
  | Advance, Clean => version_matches
  | _, _ => false
  end.

Theorem cancelled_reclaim_does_not_authorize_publication exact verified :
  collect_reclaim_check true exact verified = IgnoreCancelled.
Proof. reflexivity. Qed.

Theorem stale_damage_does_not_report_against_the_current_root :
  collect_reclaim_check false false false = Stale.
Proof. reflexivity. Qed.

Theorem current_reclaim_damage_is_not_a_stale_refusal :
  collect_reclaim_check false true false = Damage.
Proof. reflexivity. Qed.

Theorem reclaim_clears_only_the_exact_barriered_dirty_range cancelled exact verified succeeded version_matches :
  clear_dirty_range (collect_reclaim_check cancelled exact verified)
    (finish (commit Dirty) succeeded) version_matches = true ->
  cancelled = false /\ exact = true /\ verified = true /\
  succeeded = true /\ version_matches = true.
Proof.
  destruct cancelled, exact, verified, succeeded, version_matches;
    simpl; intros H; try discriminate; repeat split; reflexivity.
Qed.

Print Assumptions cancelled_reclaim_does_not_authorize_publication.
Print Assumptions stale_damage_does_not_report_against_the_current_root.
Print Assumptions current_reclaim_damage_is_not_a_stale_refusal.
Print Assumptions reclaim_clears_only_the_exact_barriered_dirty_range.

(* One live attempt, with a non-reused identity. Unscoped changes are
   represented by None; only a terminal result consumes its own slot. *)
Record mirror_attempt := mirror_ticket {
  attempt_id : nat;
  inode_id : nat;
  invalidated : bool
}.

Definition note_mirror_change (target : option nat) (a : mirror_attempt) :=
  mirror_ticket (attempt_id a) (inode_id a)
    (invalidated a || match target with None => true | Some i => Nat.eqb i (inode_id a) end).

Definition finish_mirror_attempt (id : nat) (durable : bool) (a : mirror_attempt) :=
  if Nat.eqb id (attempt_id a) then (None, durable && negb (invalidated a))
  else (Some a, false).

Theorem same_inode_change_preserves_dirty_mirrors id durable a :
  snd (finish_mirror_attempt id durable (note_mirror_change (Some (inode_id a)) a)) = false.
Proof.
  unfold finish_mirror_attempt, note_mirror_change. simpl. rewrite Nat.eqb_refl.
  now destruct (invalidated a), (Nat.eqb id (attempt_id a)), durable.
Qed.

Theorem unscoped_change_preserves_dirty_mirrors id durable a :
  snd (finish_mirror_attempt id durable (note_mirror_change None a)) = false.
Proof.
  unfold finish_mirror_attempt, note_mirror_change. simpl. rewrite orb_true_r.
  now destruct (Nat.eqb id (attempt_id a)), durable.
Qed.

Theorem old_completion_cannot_consume_replacement id durable a :
  id <> attempt_id a -> finish_mirror_attempt id durable a = (Some a, false).
Proof. intro H. apply Nat.eqb_neq in H. unfold finish_mirror_attempt. now rewrite H. Qed.

Print Assumptions same_inode_change_preserves_dirty_mirrors.
Print Assumptions unscoped_change_preserves_dirty_mirrors.
Print Assumptions old_completion_cannot_consume_replacement.

(* A worker's failure carries the same identity as its success. An unready
   check is not damage. Queue and dirty boundaries belong to the owner. *)
Inductive wave_result := Verified | Unavailable | Fault.
Inductive checkpoint_action := KeepPending | Discard | ReportDamage | Select.

Definition collect_checkpoint (owner_id worker_id : nat)
    (cancelled root_matches queue_matches dirty_matches : bool) (outcome : wave_result) :=
  if Nat.eqb owner_id worker_id then
    if cancelled then Discard else
    if root_matches && queue_matches && dirty_matches then
      match outcome with Verified => Select | Unavailable => Discard | Fault => ReportDamage end
    else Discard
  else KeepPending.

Theorem foreign_wave_preserves_pending id other cancelled root queue dirty outcome :
  id <> other -> collect_checkpoint id other cancelled root queue dirty outcome = KeepPending.
Proof. intro H. apply Nat.eqb_neq in H. unfold collect_checkpoint. now rewrite H. Qed.

Theorem select_needs_current_owner_boundaries id other cancelled root queue dirty outcome :
  collect_checkpoint id other cancelled root queue dirty outcome = Select ->
  id = other /\ cancelled = false /\ root = true /\ queue = true /\ dirty = true /\ outcome = Verified.
Proof.
  unfold collect_checkpoint. destruct (Nat.eqb id other) eqn:E; try discriminate.
  apply Nat.eqb_eq in E. destruct cancelled, root, queue, dirty, outcome;
    cbn; intros H; try discriminate; repeat split; assumption || reflexivity.
Qed.

Theorem stale_wave_cannot_report_damage id queue dirty :
  collect_checkpoint id id false false queue dirty Fault = Discard.
Proof. unfold collect_checkpoint. now rewrite Nat.eqb_refl. Qed.

Print Assumptions foreign_wave_preserves_pending.
Print Assumptions select_needs_current_owner_boundaries.
Print Assumptions stale_wave_cannot_report_damage.

(* Cancellation is sampled at a page boundary. An already issued pair
   drains before observing that bit; its result cannot authorize selection. *)
Definition next_wave_read (cancelled : bool) (remaining : nat) :=
  if cancelled then None else
  match remaining with 0 => None | S suffix => Some suffix end.

Theorem cancelled_wave_does_not_issue_suffix id root queue dirty outcome remaining :
  next_wave_read true remaining = None /\
  collect_checkpoint id id true root queue dirty outcome = Discard.
Proof. split; [reflexivity | unfold collect_checkpoint; now rewrite Nat.eqb_refl]. Qed.

Print Assumptions cancelled_wave_does_not_issue_suffix.

(* Preparation and completion share the same undo. An already fenced
   owner must not restore it; a selected root can only be fenced. *)
Inductive commit_failure := AlreadyFenced | FenceSelected | RestorePreparation.

Definition settle_commit_error (owner_fenced pool_fenced selected : bool) :=
  if owner_fenced then AlreadyFenced else
  if selected then FenceSelected else
  if pool_fenced then AlreadyFenced else RestorePreparation.

Theorem restore_requires_unselected_unfenced owner pool selected :
  settle_commit_error owner pool selected = RestorePreparation ->
  owner = false /\ pool = false /\ selected = false.
Proof. destruct owner, pool, selected; simpl; intros H; try discriminate; auto. Qed.

Theorem postselection_failure_fences pool :
  settle_commit_error false pool true = FenceSelected.
Proof. reflexivity. Qed.

Print Assumptions restore_requires_unselected_unfenced.
Print Assumptions postselection_failure_fences.

(* The owner retains the exact replayed inode set on its commit attempt. *)
Definition cache_after_replay_rollback (replayed : nat -> bool)
    (cache : nat -> option nat) inode :=
  if replayed inode then None else cache inode.

Theorem rolled_back_replay_cannot_return_a_cached_inode replayed cache inode :
  replayed inode = true -> cache_after_replay_rollback replayed cache inode = None.
Proof. intro H. unfold cache_after_replay_rollback. now rewrite H. Qed.

Theorem rollback_preserves_cache_of_unreplayed_inode replayed cache inode :
  replayed inode = false ->
  cache_after_replay_rollback replayed cache inode = cache inode.
Proof. intro H. unfold cache_after_replay_rollback. now rewrite H. Qed.

Print Assumptions rolled_back_replay_cannot_return_a_cached_inode.
Print Assumptions rollback_preserves_cache_of_unreplayed_inode.

(* The private carrier refuses before starting selection while a disjoint
   read remains uncollected. A result can be ready without authorizing the
   owner to publish. This models the gate, not pin release or I/O latency. *)
Definition collect_with_read id other cancelled root queue dirty outcome (read_pending : bool) :=
  if read_pending then Discard
  else collect_checkpoint id other cancelled root queue dirty outcome.

Theorem retained_read_prevents_parked_selection id root queue dirty outcome :
  collect_with_read id id false root queue dirty outcome true = Discard.
Proof. reflexivity. Qed.

Theorem drained_read_keeps_existing_selection_checks id other cancelled root queue dirty outcome :
  collect_with_read id other cancelled root queue dirty outcome false =
  collect_checkpoint id other cancelled root queue dirty outcome.
Proof. reflexivity. Qed.

Print Assumptions retained_read_prevents_parked_selection.
Print Assumptions drained_read_keeps_existing_selection_checks.

(* An append confined to unused space can preserve a reader's exact
   births. The caller must establish that property and exclude reuse;
   this model does not turn a successful fixture into admission evidence. *)
Definition collect_append_with_read id other cancelled root queue dirty outcome
    (read_pending append_only births_unchanged : bool) :=
  if read_pending && negb (append_only && births_unchanged) then Discard
  else collect_checkpoint id other cancelled root queue dirty outcome.

Theorem selection_with_read_requires_preserved_births id other cancelled root queue dirty outcome append_only same :
  collect_append_with_read id other cancelled root queue dirty outcome true append_only same = Select ->
  append_only = true /\ same = true /\
  collect_checkpoint id other cancelled root queue dirty outcome = Select.
Proof. destruct append_only, same; cbn; intros H; try discriminate; auto. Qed.

Print Assumptions selection_with_read_requires_preserved_births.

(* A directory sync can offer reuse only with an empty local log without
   a separate log device, or an untouched volatile create prefix. An
   independent raw intent head excludes both routes. *)
Definition directory_finish creates empty_local_log raw_head local fresh same clean verified :=
  scoped_finish ((creates || empty_local_log) && negb raw_head && local) fresh same clean verified.

Theorem other_directory_prefix_keeps_barrier raw_head local fresh same clean verified :
  directory_finish false false raw_head local fresh same clean verified = OriginalBarrier.
Proof. reflexivity. Qed.

Theorem raw_intent_head_keeps_directory_barrier creates empty_local_log local fresh same clean verified :
  directory_finish creates empty_local_log true local fresh same clean verified = OriginalBarrier.
Proof. destruct creates, empty_local_log; reflexivity. Qed.

Theorem directory_reuse_requires_root_only_and_exact_clean_seal creates empty_local_log raw_head local fresh same clean verified :
  directory_finish creates empty_local_log raw_head local fresh same clean verified = Reuse ->
  (creates = true \/ empty_local_log = true) /\ raw_head = false /\ local = true /\
  fresh = true /\ same = true /\ clean = true /\ verified = true.
Proof.
  unfold directory_finish. intros H.
  apply reuse_requires_fresh_local_exact_clean_verified in H as [G [F [S [C V]]]].
  apply andb_true_iff in G as [R L]. apply andb_true_iff in R as [I N].
  apply orb_true_iff in I. apply negb_true_iff in N. auto 8.
Qed.

Print Assumptions other_directory_prefix_keeps_barrier.
Print Assumptions raw_intent_head_keeps_directory_barrier.
Print Assumptions directory_reuse_requires_root_only_and_exact_clean_seal.
