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
