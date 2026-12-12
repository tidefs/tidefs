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

(* Witness equality denotes exact Pool and both exact frame references.
   This decides admission only after verification and the publication gate. *)
Definition admit_pair reused overlap repeated :=
  negb (reused && negb overlap && negb repeated).

Definition publish_pair {A} live reused overlap repeated (resident fetched : list A) :=
  if live && admit_pair reused overlap repeated then fetched else resident.

Theorem cold_scan_does_not_replace_a_reused_pair {A} (resident fetched : list A) :
  publish_pair true true false false resident fetched = resident.
Proof. reflexivity. Qed.

Theorem repeated_exact_witness_can_replace_a_reused_pair {A} (resident fetched : list A) :
  publish_pair true true false true resident fetched = fetched.
Proof. reflexivity. Qed.

Theorem pair_admission_cannot_publish_after_refusal {A} reused overlap repeated (resident fetched : list A) :
  publish_pair false reused overlap repeated resident fetched = resident.
Proof. reflexivity. Qed.

Print Assumptions cold_scan_does_not_replace_a_reused_pair.
Print Assumptions repeated_exact_witness_can_replace_a_reused_pair.
Print Assumptions pair_admission_cannot_publish_after_refusal.
