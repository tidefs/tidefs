(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* A complete raw 2+1 staging batch already owns its member writes. The
   worker schedule can change only how independent barriers finish. An
   admitted join supplies one outcome from each started member; a failed
   or panicking worker is not a successful finish. Pending means started
   but not yet joined; Skipped means a prior failure stopped an inline lane
   before it reached that member. *)
Inductive member_result := Pending | Failed | Sealed | Skipped.
Inductive route := Join | Fence | Readback.

Definition after_join left middle right :=
  match left, middle, right with
  | Pending, _, _ | _, Pending, _ | _, _, Pending => Join
  | Sealed, Sealed, Sealed => Readback
  | _, _, _ => Fence
  end.

Definition selection_permitted left middle right verified :=
  match after_join left middle right with
  | Readback => verified
  | _ => false
  end.

Theorem no_selection_without_every_seal_and_readback l m r verified :
  selection_permitted l m r verified = true ->
  l = Sealed /\ m = Sealed /\ r = Sealed /\ verified = true.
Proof. destruct l, m, r; cbn; try discriminate; auto. Qed.

Theorem failed_join_fences_before_readback l m r :
  l <> Pending -> m <> Pending -> r <> Pending ->
  (l = Failed \/ m = Failed \/ r = Failed) ->
  after_join l m r = Fence.
Proof. destruct l, m, r; cbn; intuition discriminate. Qed.

Theorem no_readback_until_every_started_barrier_joins l m r :
  l = Pending \/ m = Pending \/ r = Pending -> after_join l m r = Join.
Proof. destruct l, m, r; cbn; intuition discriminate. Qed.

Theorem successful_inline_and_overlapped_barriers_admit_same_root verified :
  selection_permitted Sealed Sealed Sealed verified = verified.
Proof. reflexivity. Qed.

Theorem inline_failure_may_leave_unstarted_members l m r :
  l <> Pending -> m <> Pending -> r <> Pending ->
  (l = Skipped \/ m = Skipped \/ r = Skipped) ->
  after_join l m r = Fence.
Proof. destruct l, m, r; cbn; intuition discriminate. Qed.

Print Assumptions inline_failure_may_leave_unstarted_members.
Print Assumptions no_selection_without_every_seal_and_readback.
Print Assumptions failed_join_fences_before_readback.
Print Assumptions no_readback_until_every_started_barrier_joins.
Print Assumptions successful_inline_and_overlapped_barriers_admit_same_root.
