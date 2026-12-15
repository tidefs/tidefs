(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* One funded manifest transfer. Status and worker release are independent.
   The reader's range remains charged until release, or until a new owner
   acquires the delegated import fence. The latter is outside this model. *)
Inductive State := Waiting | Retiring | Done | Fenced.
Inductive Event := LoseStatus | ObserveRelease | UnknownDrain.
Inductive Action := FailReply | StartNext | FenceOwner.

Definition step (s : State) (e : Event) : State * list Action :=
  match s, e with
  | Waiting, LoseStatus => (Retiring, [FailReply])
  | Retiring, ObserveRelease => (Done, [StartNext])
  | Waiting, UnknownDrain => (Fenced, [FailReply; FenceOwner])
  | Retiring, UnknownDrain => (Fenced, [FenceOwner])
  | _, _ => (s, [])
  end.

Definition charged (s : State) : bool :=
  match s with Done => false | _ => true end.

Theorem no_credit_or_successor_before_release s e :
  charged s = true -> e <> ObserveRelease ->
  charged (fst (step s e)) = true /\ ~ In StartNext (snd (step s e)).
Proof. destruct s, e; simpl; intuition congruence. Qed.

Theorem retirement_never_replies_twice e :
  ~ In FailReply (snd (step Retiring e)).
Proof. destruct e; simpl; intuition congruence. Qed.

Theorem unknown_drain_fences_without_releasing :
  step Retiring UnknownDrain = (Fenced, [FenceOwner]) /\ charged Fenced = true.
Proof. split; reflexivity. Qed.

Theorem observed_release_admits_the_next_request :
  step Retiring ObserveRelease = (Done, [StartNext]) /\ charged Done = false.
Proof. split; reflexivity. Qed.

Print Assumptions no_credit_or_successor_before_release.
Print Assumptions retirement_never_replies_twice.
Print Assumptions unknown_drain_fences_without_releasing.
Print Assumptions observed_release_admits_the_next_request.
