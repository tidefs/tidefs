(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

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

(* The idle owner retries only read-side failures before a mutation fence,
   with a caller-owned finite budget. Success resets that budget; this model
   concerns scheduling only, not the device read or checkpoint publication. *)
Definition retry_idle_read (fenced read_error : bool) (remaining : nat) :=
  negb fenced && read_error && Nat.ltb 0 remaining.

Theorem an_unfenced_read_failure_gets_a_bounded_retry :
  retry_idle_read false true 1 = true.
Proof. reflexivity. Qed.

Theorem a_fenced_checkpoint_never_retries remaining read_error :
  retry_idle_read true read_error remaining = false.
Proof. destruct read_error, remaining; reflexivity. Qed.

Theorem a_non_read_failure_never_retries fenced remaining :
  retry_idle_read fenced false remaining = false.
Proof. destruct fenced, remaining; reflexivity. Qed.

Theorem exhausted_idle_read_budget_stops fenced :
  retry_idle_read fenced true 0 = false.
Proof. destruct fenced; reflexivity. Qed.

Print Assumptions an_unfenced_read_failure_gets_a_bounded_retry.
Print Assumptions a_fenced_checkpoint_never_retries.
Print Assumptions exhausted_idle_read_budget_stops.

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

(* On the mounted path a deferred read also restores the nomination cursor.
   Replanning from that cursor under a new owner turn requires fresh media
   observations; it cannot turn an incomplete read into omission evidence. *)
Definition mounted_finish (before inspected remaining : nat) (fenced read_error : bool) :=
  if retry_idle_read fenced read_error remaining
  then (before, Nat.pred remaining)
  else (inspected, 0).

Theorem mounted_retry_preserves_cursor_and_spends_one before inspected n :
  mounted_finish before inspected (S n) false true = (before, n).
Proof. reflexivity. Qed.

Theorem mounted_retry_exhausted_does_not_restore_cursor before inspected fenced :
  mounted_finish before inspected 0 fenced true = (inspected, 0).
Proof. destruct fenced; reflexivity. Qed.

Theorem mounted_retry_never_rewinds_after_fence before inspected remaining read_error :
  mounted_finish before inspected remaining true read_error = (inspected, 0).
Proof. destruct read_error, remaining; reflexivity. Qed.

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
