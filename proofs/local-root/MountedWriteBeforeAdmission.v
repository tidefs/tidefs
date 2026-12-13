(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive attempt := Pending | Failed | Stable.
Definition accept predecessor current state :=
  match state with
  | Stable => predecessor =? current
  | _ => false
  end.
Definition project (prior next : nat) predecessor current state :=
  if accept predecessor current state then next else prior.

Theorem unacknowledged_body_is_not_a_commit_dependency prior next predecessor current :
  project prior next predecessor current Pending = prior.
Proof. reflexivity. Qed.

Theorem acceptance_requires_exact_predecessor_and_stable_body predecessor current state :
  accept predecessor current state = true -> state = Stable /\ predecessor = current.
Proof. destruct state; cbn; try discriminate. intros H. split. reflexivity. now apply Nat.eqb_eq. Qed.
Print Assumptions acceptance_requires_exact_predecessor_and_stable_body.

(* Only the speculative owner acquisitions can decline the hosted route.
   Once posted, its custody determines the reply, not ordinary fallback. *)
Inductive append_stage := Capture | BeforePost | Posted.
Inductive barrier_route := Ordinary | WaitForWorker | ReportFailure.
Definition route (stage : append_stage) (busy : bool) :=
  match stage with
  | Capture | BeforePost => if busy then Ordinary else WaitForWorker
  | Posted => if busy then ReportFailure else WaitForWorker
  end.

Theorem owner_refusal_can_fall_back_only_before_post stage :
  route stage true = Ordinary <-> stage <> Posted.
Proof. destruct stage; cbn; split; intros H; congruence. Qed.

Theorem posted_failure_never_uses_ordinary : route Posted true = ReportFailure.
Proof. reflexivity. Qed.

Print Assumptions owner_refusal_can_fall_back_only_before_post.
Print Assumptions posted_failure_never_uses_ordinary.
