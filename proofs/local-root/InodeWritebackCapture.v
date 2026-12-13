(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.

(* One byte of a tracked inode. Range splitting and the final storage
   barrier are outside this model; the caller serializes inode mutation. *)
Inductive lifecycle := Clean | Dirty | Pending | Poisoned.

Definition select (target inode : nat) (state : lifecycle) : bool :=
  if Nat.eqb inode target then
    match state with Dirty | Poisoned => true | _ => false end
  else false.

Definition capture target inode state :=
  if select target inode state then Pending else state.

Theorem capture_leaves_other_inodes target inode state :
  inode <> target -> capture target inode state = state.
Proof. intro H. apply Nat.eqb_neq in H. unfold capture, select. now rewrite H. Qed.

Theorem capture_does_not_claim_existing_pending target inode :
  select target inode Pending = false /\ capture target inode Pending = Pending.
Proof. unfold capture, select. destruct (Nat.eqb inode target); split; reflexivity. Qed.

Theorem capture_selects_only_dirty_or_retryable_bytes target inode state :
  select target inode state = true <->
  inode = target /\ (state = Dirty \/ state = Poisoned).
Proof.
  unfold select. destruct (Nat.eqb inode target) eqn:E.
  - apply Nat.eqb_eq in E. subst. destruct state; firstorder congruence.
  - apply Nat.eqb_neq in E. intuition congruence.
Qed.

Print Assumptions capture_leaves_other_inodes.
Print Assumptions capture_does_not_claim_existing_pending.
Print Assumptions capture_selects_only_dirty_or_retryable_bytes.
