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
