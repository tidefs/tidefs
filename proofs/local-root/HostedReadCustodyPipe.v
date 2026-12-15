(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* The worker retains the sole pipe writer until its member reference
   has been dropped. A lost status cannot release that writer. The model
   does not verify descriptor transfer, kernel close ordering or Rust. *)
Inductive Custody := Lent | Released.
Inductive Reply := Live | Failed | Delivered.
Inductive Event := LoseStatus | ReleaseWorker | ReadyVerified | Collect.
Inductive Output := Failure | Data.
Record State := state { custody : Custody; reply : Reply; charged : bool }.

Definition step (s : State) (event : Event) : State * list Output :=
  match event, custody s, reply s with
  | LoseStatus, _, Live => (state (custody s) Failed (charged s), [Failure])
  | ReleaseWorker, _, _ => (state Released (reply s) (charged s), [])
  | ReadyVerified, Released, Live => (state Released Delivered false, [Data])
  | Collect, Released, Failed => (state Released Failed false, [])
  | _, _, _ => (s, [])
  end.

Definition start := state Lent Live true.

Definition sound s := custody s = Lent -> charged s = true.

Lemma retain_while_lent s e : sound s -> sound (fst (step s e)).
Proof.
  destruct s as [c r b], c, r, e; simpl; intros H E; try discriminate; auto.
Qed.

Lemma closed_reply_is_silent s e : reply s <> Live ->
  snd (step s e) = [] /\ reply (fst (step s e)) <> Live.
Proof. destruct s as [c r b], c, r, e; simpl; intuition congruence. Qed.

Fixpoint run (s : State) (events : list Event) : State * list Output :=
  match events with
  | [] => (s, [])
  | e :: tail =>
    let '(next, out) := step s e in
    let '(last, later) := run next tail in (last, out ++ later)
  end.

Theorem no_second_reply events s : reply s <> Live -> snd (run s events) = [].
Proof.
  revert s. induction events as [|e tail IH]; intros s H; simpl; auto.
  pose proof (closed_reply_is_silent s e H) as [A B].
  destruct (step s e) as [next out]; simpl in *. subst out.
  specialize (IH next B). destruct (run next tail); simpl in *; exact IH.
Qed.

Theorem early_status_loss_keeps_credit :
  run start [LoseStatus; Collect] = (state Lent Failed true, [Failure]).
Proof. reflexivity. Qed.

Theorem release_after_status_loss_returns_credit_without_data :
  run start [LoseStatus; ReleaseWorker; ReadyVerified; Collect] =
  (state Released Failed false, [Failure]).
Proof. reflexivity. Qed.

Print Assumptions retain_while_lent.
Print Assumptions no_second_reply.
Print Assumptions early_status_loss_keeps_credit.
Print Assumptions release_after_status_loss_returns_credit_without_data.
