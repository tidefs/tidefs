(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* The deletion handoff is already durable: replay of a completed obligation
   sees absence or a still-protected exact generation. A fresh redirect
   cannot be mistaken for the retired one. The candidate only removes rows;
   there are no new obligations waiting on this rewrite. *)
Inductive RemovalPublication := NoWriteNoSpace | Verified | OutcomeUncertain.
Section Replay.
Context {entry : Type}.
Definition remaining (completed : entry -> bool) queue :=
  filter (fun e => negb (completed e)) queue.
Definition cleanup (completed : entry -> bool) queue publication :=
  match publication with
  | NoWriteNoSpace => (queue, false)
  | Verified => (remaining completed queue, false)
  | OutcomeUncertain => (queue, true)
  end.

Theorem no_write_preserves_queue_and_owner completed queue :
  cleanup completed queue NoWriteNoSpace = (queue, false).
Proof. reflexivity. Qed.

Theorem uncertain_outcome_never_reuses_owner completed queue :
  snd (cleanup completed queue OutcomeUncertain) = true.
Proof. reflexivity. Qed.

Theorem unresolved_work_stays_pending completed queue e publication :
  In e queue -> completed e = false ->
  In e (fst (cleanup completed queue publication)).
Proof.
  intros H E; destruct publication; simpl; try exact H.
  unfold remaining. apply filter_In. now rewrite E.
Qed.

Theorem successful_cleanup_can_replay completed queue :
  remaining completed (remaining completed queue) = remaining completed queue.
Proof.
  unfold remaining. induction queue as [|e es IH]; cbn; try reflexivity.
  destruct (completed e) eqn:E; cbn; rewrite ?E, IH; reflexivity.
Qed.
End Replay.

(* On the exact raw path the plan reserves all five records per key before
   writing. A plain refusal cannot mutate the queue, append an incomplete
   serial deletion, or make another root unacknowledgeable. *)
Definition planned_retirement (admitted verified : bool) :=
  if admitted then (if verified then Verified else OutcomeUncertain)
  else NoWriteNoSpace.

Theorem unadmitted_retirement_keeps_every_obligation {entry : Type}
    (completed : entry -> bool) queue verified :
  cleanup completed queue (planned_retirement false verified) = (queue, false).
Proof. reflexivity. Qed.

Theorem admitted_unverified_retirement_requires_recovery {entry : Type}
    (completed : entry -> bool) queue :
  snd (cleanup completed queue (planned_retirement true false)) = true.
Proof. reflexivity. Qed.

Print Assumptions unadmitted_retirement_keeps_every_obligation.
Print Assumptions admitted_unverified_retirement_requires_recovery.

(* Before the idle drain starts, a checkpoint may already have retired a
   file from both inventories. The live queue need not equal the replay
   queue. Only a verified barrier can authorize the next handoff. *)
Inductive DrainStart := DeferDrain | AllowDrain | ReportFailure.
Definition before_drain {queue : Type} (live selected : queue) (idle : bool) result :=
  match result with
  | NoWriteNoSpace => (live, selected, if idle then DeferDrain else ReportFailure)
  | Verified => (live, live, AllowDrain)
  | OutcomeUncertain => (live, selected, ReportFailure)
  end.

Theorem idle_refusal_keeps_both_queues {Q : Type} (live selected : Q) :
  before_drain live selected true NoWriteNoSpace = (live, selected, DeferDrain).
Proof. reflexivity. Qed.

Theorem drain_requires_selected_live_queue {Q : Type} (live selected next : Q) idle result :
  before_drain live selected idle result = (live, next, AllowDrain) ->
  result = Verified /\ next = live.
Proof. destruct idle, result; simpl; intros H; inversion H; auto. Qed.

Theorem only_idle_refusal_defers {Q : Type} (live selected : Q) idle result :
  snd (before_drain live selected idle result) = DeferDrain ->
  idle = true /\ result = NoWriteNoSpace.
Proof. destruct idle, result; simpl; intuition discriminate. Qed.
Print Assumptions idle_refusal_keeps_both_queues.
Print Assumptions drain_requires_selected_live_queue.
Print Assumptions only_idle_refusal_defers.
