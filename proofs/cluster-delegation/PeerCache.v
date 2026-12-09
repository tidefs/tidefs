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
