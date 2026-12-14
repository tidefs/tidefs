(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One unchanged replay frontier. Record a terminal plan even when none fits,
   but do not cache a lease refusal as a geometric result. A busy pin or an
   exhausted generation permits no installation. *)
Inductive outcome := NoPlan | Install | ReaderBusy | GenerationExhausted.
Definition attempted (result : outcome) : bool :=
  match result with ReaderBusy => false | _ => true end.
Definition can_write (result : outcome) : bool :=
  match result with Install => true | _ => false end.
Definition due (recorded pinned : bool) := negb (recorded || pinned).

Theorem reader_refusal_is_retryable_without_new_birth :
  can_write ReaderBusy = false /\
  due (attempted ReaderBusy) true = false /\
  due (attempted ReaderBusy) false = true.
Proof. repeat split. Qed.

Theorem terminal_outcomes_do_not_spin result :
  result <> ReaderBusy -> due (attempted result) false = false.
Proof. destruct result; simpl; auto; contradiction. Qed.

(* The actual install gate inspects the pins in the failed atomic update,
   not a second load after the read can have released its pin. *)
Definition classify (pinned room_for_generation : bool) :=
  if pinned then ReaderBusy
  else if room_for_generation then Install else GenerationExhausted.

Theorem installed_requires_advance_and_no_readers pinned room :
  can_write (classify pinned room) = true -> pinned = false /\ room = true.
Proof. destruct pinned, room; simpl; intros H; try discriminate; auto. Qed.

(* Pending append or reclaim authority can settle without an append birth
   or checkpoint epoch change. Do not spend the attempt before this gate. *)
Definition begin_attempt ready recorded pinned := ready && due recorded pinned.
Definition record_attempt ready recorded pinned :=
  recorded || begin_attempt ready recorded pinned.

Theorem unsettled_work_keeps_attempt_state recorded pinned :
  record_attempt false recorded pinned = recorded.
Proof. destruct recorded; reflexivity. Qed.

Theorem settled_work_retries_at_the_same_frontier :
  begin_attempt true (record_attempt false false false) false = true.
Proof. reflexivity. Qed.

Theorem eligible_attempt_still_bounds_repeated_no_fit :
  begin_attempt true (record_attempt true false false) false = false.
Proof. reflexivity. Qed.

Print Assumptions unsettled_work_keeps_attempt_state.
Print Assumptions settled_work_retries_at_the_same_frontier.
Print Assumptions eligible_attempt_still_bounds_repeated_no_fit.

(* The idle owner spends one caller-owned retry only on an incomplete
   read or the Store's short, predecessor-disjoint staging transfer.
   The Store fence dominates both; barriers and uncertain selection are
   outside this scheduling decision. *)
Inductive idle_failure := IncompleteRead | ShortPrivateStage | UnclassifiedFailure.
Definition retry_idle (fenced : bool) (failure : idle_failure) (remaining : nat) :=
  negb fenced &&
    (match failure with UnclassifiedFailure => false | _ => true end) &&
    Nat.ltb 0 remaining.

Theorem an_unfenced_read_failure_gets_a_bounded_retry :
  retry_idle false IncompleteRead 1 = true.
Proof. reflexivity. Qed.

Theorem a_short_private_stage_gets_the_same_retry :
  retry_idle false ShortPrivateStage 1 = true.
Proof. reflexivity. Qed.

Theorem a_fenced_checkpoint_never_retries remaining failure :
  retry_idle true failure remaining = false.
Proof. destruct failure, remaining; reflexivity. Qed.

Theorem an_unclassified_failure_never_retries fenced remaining :
  retry_idle fenced UnclassifiedFailure remaining = false.
Proof. destruct fenced, remaining; reflexivity. Qed.

Theorem exhausted_idle_budget_stops fenced failure :
  retry_idle fenced failure 0 = false.
Proof. destruct fenced, failure; reflexivity. Qed.

Print Assumptions a_short_private_stage_gets_the_same_retry.
Print Assumptions a_fenced_checkpoint_never_retries.
Print Assumptions an_unclassified_failure_never_retries.
Print Assumptions exhausted_idle_budget_stops.

(* Begin reserves one attempt under the owner. An incomplete read of a
   nominated Pool omission or the exact predecessor ends before staging
   and proves neither no-fit nor mutation uncertainty. Restore the exact
   previous history at this frontier, including its initial absence.
   A late reader pin also ends the attempt without evidence about placement.
   Other outcomes cannot erase an earlier terminal refusal. *)
Inductive checkpoint_observation :=
  IncompletePredecessor | IncompletePoolPlanningRead | IncompleteRelocationSource
  | LateReaderPin | OtherOutcome.

Definition finish_attempt {A : Type} (previous marked : option A) observed :=
  match observed with
  | IncompletePredecessor | IncompletePoolPlanningRead | IncompleteRelocationSource
  | LateReaderPin => previous
  | OtherOutcome => marked
  end.

Theorem interrupted_pool_planning_restores_only_that_attempt
    (previous marked : option (list nat)) :
  finish_attempt previous marked IncompletePoolPlanningRead = previous.
Proof. reflexivity. Qed.

Theorem unobserved_predecessor_does_not_spend_an_idle_attempt marked :
  @finish_attempt nat None marked IncompletePredecessor = None.
Proof. reflexivity. Qed.

Theorem incomplete_predecessor_preserves_exact_earlier_attempts
    (previous marked : option (list nat)) :
  finish_attempt previous marked IncompletePredecessor = previous.
Proof. reflexivity. Qed.

Theorem terminal_checkpoint_does_not_reopen_attempt previous marked :
  @finish_attempt (list nat) previous marked OtherOutcome = marked.
Proof. reflexivity. Qed.

Print Assumptions unobserved_predecessor_does_not_spend_an_idle_attempt.
Print Assumptions incomplete_predecessor_preserves_exact_earlier_attempts.
Print Assumptions terminal_checkpoint_does_not_reopen_attempt.
Print Assumptions interrupted_pool_planning_restores_only_that_attempt.

(* Source reads occur before the selecting barrier. Any earlier staged
   copies are disjoint from the predecessor (RawRelocationStaging).
   Retry starts a new plan and does not inherit their install witnesses. *)
Theorem incomplete_relocation_source_preserves_exact_earlier_attempts
    (previous marked : option (list nat)) :
  finish_attempt previous marked IncompleteRelocationSource = previous.
Proof. reflexivity. Qed.

Print Assumptions incomplete_relocation_source_preserves_exact_earlier_attempts.

(* The reserved foreground turn may replan once, only before its
   original deadline. Neither a failed first attempt nor a failed retry
   authorizes submission of the waiting edit. *)
Definition retry_reserved (fenced before_deadline : bool) failure :=
  before_deadline && retry_idle fenced failure 1.

Theorem reserved_retry_requires_unfenced_time fenced live failure :
  retry_reserved fenced live failure = true -> fenced = false /\ live = true.
Proof. now destruct fenced, live, failure; simpl; intros H; try discriminate. Qed.

Definition reserved_edit_readmission first_ok retry_allowed retry_ok :=
  first_ok || (retry_allowed && retry_ok).

Theorem failed_reserved_attempts_never_readmit retry_allowed :
  reserved_edit_readmission false retry_allowed false = false.
Proof. now destruct retry_allowed. Qed.

(* On the mounted path a deferred transfer also restores the nomination cursor.
   Replanning from that cursor under a new owner turn requires fresh media
   observations; it cannot turn an incomplete read into omission evidence. *)
Definition mounted_finish (before inspected remaining : nat) (fenced : bool) (failure : idle_failure) :=
  if retry_idle fenced failure remaining
  then (before, Nat.pred remaining)
  else (inspected, 0).

Theorem mounted_retry_preserves_cursor_and_spends_one before inspected n :
  mounted_finish before inspected (S n) false ShortPrivateStage = (before, n).
Proof. reflexivity. Qed.

Theorem mounted_retry_exhausted_does_not_restore_cursor before inspected fenced :
  mounted_finish before inspected 0 fenced ShortPrivateStage = (inspected, 0).
Proof. destruct fenced; reflexivity. Qed.

Theorem mounted_retry_never_rewinds_after_fence before inspected remaining failure :
  mounted_finish before inspected remaining true failure = (inspected, 0).
Proof. destruct failure, remaining; reflexivity. Qed.

Print Assumptions mounted_retry_preserves_cursor_and_spends_one.
Print Assumptions mounted_retry_exhausted_does_not_restore_cursor.
Print Assumptions mounted_retry_never_rewinds_after_fence.

Theorem late_reader_retry_preserves_prior_no_fit request earlier :
  finish_attempt (Some earlier) (Some (cons request earlier)) LateReaderPin =
    @Some (list nat) earlier.
Proof. reflexivity. Qed.

Theorem unmarked_reader_collision_keeps_existing_history
    (history : option (list nat)) :
  finish_attempt history history LateReaderPin = history.
Proof. reflexivity. Qed.

Print Assumptions late_reader_retry_preserves_prior_no_fit.
Print Assumptions unmarked_reader_collision_keeps_existing_history.

(* Grant geometry is stronger than ordinary checkpoint geometry. A no-fit
   grant spends one request slot, not the independent ordinary turn. File
   retirement still marks the ordinary turn once it inspects history. *)
From Stdlib Require Import Lists.List Arith.PeanoNat Lia.

Record turn_history := { ordinary_spent : bool; requests : list nat }.
Definition ordinary_ready history := negb (ordinary_spent history).
Definition use_request history request blocks_ordinary :=
  {| ordinary_spent := ordinary_spent history || blocks_ordinary;
     requests := cons request (requests history) |}.
Definition request_ready history request limit :=
  Nat.ltb (length (requests history)) limit &&
  negb (existsb (Nat.eqb request) (requests history)).

Theorem grant_refusal_keeps_independent_ordinary_turn history request :
  ordinary_ready (use_request history request false) = ordinary_ready history.
Proof. unfold ordinary_ready, use_request; simpl; now rewrite Bool.orb_false_r. Qed.

Theorem grant_refusal_does_not_repeat_same_request history request cap :
  request_ready (use_request history request false) request cap = false.
Proof. unfold request_ready, use_request; simpl; rewrite Nat.eqb_refl. now destruct (Nat.ltb _ _). Qed.

Theorem grant_refusal_still_spends_shared_request_budget history request cap :
  length (requests history) + 1 >= cap ->
  forall later, request_ready (use_request history request false) later cap = false.
Proof.
  intros H later. unfold request_ready, use_request; simpl.
  assert (Nat.ltb (S (length (requests history))) cap = false) as short by (apply Nat.ltb_ge; lia).
  now rewrite short.
Qed.

Theorem late_pin_preserves_both_turn_classes (old : option turn_history) tentative :
  finish_attempt old tentative LateReaderPin = old.
Proof. reflexivity. Qed.

Print Assumptions grant_refusal_keeps_independent_ordinary_turn.
Print Assumptions grant_refusal_does_not_repeat_same_request.
Print Assumptions grant_refusal_still_spends_shared_request_budget.
Print Assumptions late_pin_preserves_both_turn_classes.

(* The mounted mirror may ask for the same bounded scan before byte pressure.
   Birth counts come from local Store history on both exact members. The
   count is a scheduling input, not a proof of retirement or of free space.
   [settled_pair] includes no peer claim (checked by Runtime), an exact
   writable roster, and both Stores settled and unpinned. The window key
   contains both inventory epochs and the Pool placement epoch; a successful
   inventory may reset the retained count without resetting Pool generation. *)
Definition near_birth_limit (a b : nat) :=
  (896 <=? Nat.max a b) && (Nat.max a b <=? 1024).

Definition may_retry_birth_scan (same_window : bool) (last current : nat) :=
  negb same_window || (last + 32 <=? current).

Definition mount_birth_scan settled_pair a b same_window last :=
  settled_pair && near_birth_limit a b && may_retry_birth_scan same_window last (Nat.max a b).

Theorem birth_scan_checks_both_counts ready a b same last :
  mount_birth_scan ready a b same last = true -> ready = true /\ a <= 1024 /\ b <= 1024.
Proof.
  unfold mount_birth_scan, near_birth_limit.
  repeat rewrite andb_true_iff.
  intros [[Hready [_ Hcap]] _]. apply Nat.leb_le in Hcap.
  split; [exact Hready|split].
  - eapply Nat.le_trans; [apply Nat.le_max_l|exact Hcap].
  - eapply Nat.le_trans; [apply Nat.le_max_r|exact Hcap].
Qed.

Theorem unchanged_inventory_needs_thirty_two_more_births ready a b last :
  mount_birth_scan ready a b true last = true -> last + 32 <= Nat.max a b.
Proof.
  unfold mount_birth_scan, may_retry_birth_scan. simpl.
  rewrite andb_true_iff. intros [_ H]. now apply Nat.leb_le.
Qed.

Theorem early_scan_cannot_spin_at_unchanged_birth_count ready a b :
  mount_birth_scan ready a b true (Nat.max a b) = false.
Proof.
  unfold mount_birth_scan, may_retry_birth_scan. simpl.
  destruct (Nat.leb_spec (Nat.max a b + 32) (Nat.max a b)); [lia | now rewrite andb_false_r].
Qed.

Print Assumptions birth_scan_checks_both_counts.
Print Assumptions unchanged_inventory_needs_thirty_two_more_births.
Print Assumptions early_scan_cannot_spin_at_unchanged_birth_count.

(* Cold reads may select an inventory from one exact witness. That recovered
   view does not grant another online checkpoint a live predecessor pair.
   Store barriers still own repair and validate both copies. *)
Definition pair_ready_for_scan (settled repair_pending : bool) :=
  settled && negb repair_pending.

Theorem recovered_span_with_mate_repair_cannot_start_scan settled :
  pair_ready_for_scan settled true = false.
Proof. unfold pair_ready_for_scan. now rewrite andb_false_r. Qed.

Theorem completed_span_repair_does_not_consume_scan_eligibility settled :
  pair_ready_for_scan settled false = settled.
Proof. unfold pair_ready_for_scan. now rewrite andb_true_r. Qed.

Print Assumptions recovered_span_with_mate_repair_cannot_start_scan.
Print Assumptions completed_span_repair_does_not_consume_scan_eligibility.

(* The local foreground pass runs before the edit owns credit or bytes.
   Replan once on an unfenced transfer error. A second failure is final;
   a successful pass still needs the ordinary edit admission. *)
Inductive foreground_pass := PassReady | PassTransfer | PassRefused.

Definition foreground_preflight first (fenced : bool) second :=
  match first with
  | PassReady => PassReady
  | PassTransfer => if fenced then PassTransfer else second
  | PassRefused => PassRefused
  end.

Theorem foreground_transfer_may_admit_only_after_success fenced second :
  foreground_preflight PassTransfer fenced second = PassReady ->
  fenced = false /\ second = PassReady.
Proof. now destruct fenced. Qed.

Theorem foreground_transfer_stops_after_second_failure :
  foreground_preflight PassTransfer false PassTransfer = PassTransfer.
Proof. reflexivity. Qed.
