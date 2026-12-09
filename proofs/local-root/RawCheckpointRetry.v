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
