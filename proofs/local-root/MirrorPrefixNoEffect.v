(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive Terminal := FirstNoWrite | MateNoWrite | Uncertain | Done.
Inductive Outcome := KeepOld | Fence | Continue.
Definition outcome terminal owner left_old right_old mate_unsent :=
  match terminal with
  | FirstNoWrite => if owner && left_old && right_old && mate_unsent then KeepOld else Fence
  | Done => Continue
  | _ => Fence
  end.

Theorem mate_no_write_cannot_cancel o l r u : outcome MateNoWrite o l r u = Fence.
Proof. reflexivity. Qed.
Theorem unknown_cannot_cancel o l r u : outcome Uncertain o l r u = Fence.
Proof. reflexivity. Qed.
Theorem cancellation_needs_both_predecessors t o l r u :
  outcome t o l r u = KeepOld ->
  t = FirstNoWrite /\ o = true /\ l = true /\ r = true /\ u = true.
Proof. destruct t, o, l, r, u; simpl; intros H; try discriminate; auto. Qed.

Print Assumptions mate_no_write_cannot_cancel.
Print Assumptions unknown_cannot_cancel.
Print Assumptions cancellation_needs_both_predecessors.
