(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* One live owner. The root can be valid before the final sync completes.
   Reopening is outside this model; existing recovery validates the disk. *)
Inductive state := Dirty | NeedsFinalBarrier | Clean | RequiresReopen.
Inductive outcome := NeedsWork | Acknowledged | Refused.

Definition commit s :=
  match s with Dirty => NeedsFinalBarrier | _ => s end.

Definition finish s (succeeded : bool) :=
  match s with
  | NeedsFinalBarrier => if succeeded then Clean else RequiresReopen
  | _ => s
  end.

Definition retry s :=
  match s with
  | Clean => Acknowledged
  | RequiresReopen => Refused
  | _ => NeedsWork
  end.

Theorem a_failed_post_commit_barrier_refuses_clean_retry :
  retry (finish (commit Dirty) false) = Refused.
Proof. reflexivity. Qed.

Theorem same_owner_cannot_commit_away_a_failed_barrier :
  forall succeeded, retry (finish (commit RequiresReopen) succeeded) = Refused.
Proof. reflexivity. Qed.

Theorem clean_retry_requires_a_successful_barrier :
  forall succeeded, retry (finish (commit Dirty) succeeded) = Acknowledged ->
  succeeded = true.
Proof. destruct succeeded; simpl; congruence. Qed.

(* The owner consumes the exact selection only in the operation that obtained
   it. A contaminated suffix needs the original barrier. An uncertain final
   reread fences; it is not a reason to run the ordinary success path. *)
Inductive completion := Reuse | OriginalBarrier | Fence.
Definition scoped_finish (local fresh same clean verified : bool) :=
  if local && fresh && same && clean
  then if verified then Reuse else Fence
  else OriginalBarrier.

Theorem reuse_requires_fresh_local_exact_clean_verified : forall local fresh same clean verified,
  scoped_finish local fresh same clean verified = Reuse ->
  local = true /\ fresh = true /\ same = true /\ clean = true /\ verified = true.
Proof. intros [] [] [] [] []; simpl; try discriminate; auto. Qed.

Theorem dirty_store_keeps_the_original_barrier : forall local fresh same verified,
  scoped_finish local fresh same false verified = OriginalBarrier.
Proof. intros [] [] [] []; reflexivity. Qed.

Theorem uncertain_recheck_fences_the_owner :
  scoped_finish true true true true false = Fence /\ retry (finish NeedsFinalBarrier false) = Refused.
Proof. split; reflexivity. Qed.

Print Assumptions reuse_requires_fresh_local_exact_clean_verified.
Print Assumptions dirty_store_keeps_the_original_barrier.
Print Assumptions uncertain_recheck_fences_the_owner.
