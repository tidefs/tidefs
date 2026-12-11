(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The owner already serializes mounted operations. Commit disposition and
   the member sync result are observations from lower layers; this model
   does not establish persistence, replay, or read-only kernel forwarding. *)
Inductive owner := Writable | RequiresReopen.
Inductive reply := Acknowledged | OriginalError | ReopenError.
Inductive preparation := CommitRefused (after : owner) | ReadyForFinalBarrier.

Definition finish (before : owner) (step : preparation) (barrier_ok : bool)
    : owner * reply :=
  match before with
  | RequiresReopen => (RequiresReopen, ReopenError)
  | Writable =>
      match step with
      | CommitRefused after => (after, OriginalError)
      | ReadyForFinalBarrier =>
          if barrier_ok then (Writable, Acknowledged)
          else (RequiresReopen, OriginalError)
      end
  end.

Definition admits_scoped_sync (state : owner) :=
  match state with Writable => true | RequiresReopen => false end.

Theorem no_new_acknowledgement_after_failed_final_sync :
  forall step ok,
    let failure := finish Writable ReadyForFinalBarrier false in
    snd failure = OriginalError /\
    admits_scoped_sync (fst failure) = false /\
    finish (fst failure) step ok = (RequiresReopen, ReopenError).
Proof. reflexivity || (intros; repeat split; reflexivity). Qed.

Theorem preserve_the_commit_refusal : forall after ok,
  finish Writable (CommitRefused after) ok = (after, OriginalError).
Proof. reflexivity. Qed.

Theorem acknowledgement_requires_the_real_barrier : forall before step ok,
  snd (finish before step ok) = Acknowledged ->
  before = Writable /\ step = ReadyForFinalBarrier /\ ok = true.
Proof. destruct before, step, ok; simpl; intros H; try discriminate; auto. Qed.
