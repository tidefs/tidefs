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
