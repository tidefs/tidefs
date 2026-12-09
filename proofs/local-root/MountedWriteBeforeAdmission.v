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
