(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

Record seal := { owner : nat; span : nat; cursor : nat; record : nat; choice : nat }.
Definition same a b := (owner a =? owner b) && (span a =? span b) &&
  (cursor a =? cursor b) && (record a =? record b) && (choice a =? choice b).
Inductive job := Pending | Failed | Stable.
Inductive step := Park | Fence | DrainTail.
Definition accept completion reserved current authority :=
  match completion with
  | Pending => Park
  | Failed => Fence
  | Stable => if same reserved current && authority then DrainTail else Fence
  end.
Definition can_stage_checkpoint step tail_done :=
  match step with DrainTail => tail_done | _ => false end.

Theorem drain_requires_terminal_exact_member completion reserved current authority :
  accept completion reserved current authority = DrainTail ->
  completion = Stable /\ reserved = current /\ authority = true.
Proof.
  destruct completion; simpl; try discriminate.
  unfold same. destruct (_ && _ && _ && _ && _ && _) eqn:E; try discriminate.
  intros _. repeat rewrite andb_true_iff in E. destruct E as (((((O & S) & C) & R) & P) & A).
  apply Nat.eqb_eq in O, S, C, R, P.
  destruct reserved, current; simpl in *; subst; auto.
Qed.

Theorem stable_member_result_is_not_completion reserved current authority :
  can_stage_checkpoint (accept Stable reserved current authority) false = false.
Proof. simpl. destruct (_ && _); reflexivity. Qed.

Theorem provider_failure_never_allows_checkpoint reserved current authority tail_done :
  can_stage_checkpoint (accept Failed reserved current authority) tail_done = false.
Proof. reflexivity. Qed.

Print Assumptions drain_requires_terminal_exact_member.
Print Assumptions stable_member_result_is_not_completion.
Print Assumptions provider_failure_never_allows_checkpoint.
