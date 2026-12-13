(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* One serialized insertion. Membership is tested against the exact retained
   identity; byte authentication and permission to publish are separate. *)
Definition retain {A} limit duplicate (entries:list A) entry :=
  if (limit =? 0) || duplicate then entries else
  (if length entries =? limit then tl entries else entries) ++ [entry].
Theorem retain_at_most_limit {A} limit duplicate (entries:list A) entry :
  length entries <= limit -> length (retain limit duplicate entries entry) <= limit.
Proof.
 intros H. unfold retain. destruct ((limit =? 0) || duplicate) eqn:B; auto.
 apply orb_false_iff in B as [L _]. apply Nat.eqb_neq in L.
 rewrite length_app. destruct (length entries =? limit) eqn:E.
 - apply Nat.eqb_eq in E. destruct entries; simpl in *; lia.
 - apply Nat.eqb_neq in E. simpl. lia.
Qed.
Theorem zero_limit_retains_nothing {A} duplicate (entries:list A) entry :
  length entries <= 0 -> retain 0 duplicate entries entry = [].
Proof. destruct entries; simpl; intros; auto; lia. Qed.

(* Closing admission and discarding cache storage are separate from
   settling the device and the provider. A prepared fill is private. *)
Definition release_cell retired cleared := retired && cleared.
Definition publish_fill retired (limit : nat) := negb retired && negb (limit =? 0).
Definition return_grant cache_empty device_drained receive_drained :=
  cache_empty && device_drained && receive_drained.

Theorem released_cell_cannot_refill retired cleared limit :
  release_cell retired cleared = true ->
  cleared = true /\ publish_fill retired limit = false.
Proof. unfold release_cell, publish_fill. intros H. apply andb_true_iff in H as [R C]. now rewrite R. Qed.

Theorem freed_cell_is_not_drain_evidence clear :
  return_grant clear false true = false /\ return_grant clear true false = false.
Proof. now destruct clear. Qed.

Print Assumptions released_cell_cannot_refill.
Print Assumptions freed_cell_is_not_drain_evidence.

(* The outstanding contender is not a cache owner. A retry spends the
   same exclusive dataset lock and one cell before enabling retention. *)
Definition promote waiting retired same_policy dataset_lock cell :=
  waiting && negb retired && same_policy && dataset_lock && cell.

Theorem promotion_requires_both_locks waiting retired same_policy dataset_lock cell :
  promote waiting retired same_policy dataset_lock cell = true ->
  same_policy = true /\ dataset_lock = true /\ cell = true.
Proof.
 unfold promote. intros H. repeat rewrite andb_true_iff in H. tauto.
Qed.

Theorem recall_refuses_promotion waiting policy dataset cell :
  promote waiting true policy dataset cell = false.
Proof. now destruct waiting. Qed.

Print Assumptions promotion_requires_both_locks.
Print Assumptions recall_refuses_promotion.
