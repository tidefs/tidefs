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

(* The mate's reservation is not a write witness. It protects only the
   old, disjoint rows of the exact paired turn. Sending and revocation
   close that read window; neither releases the other member's hold. *)
Module PairedTurn.
Inductive Member := Draft | Reserved | Sending | Posted | Withdrawn.
Definition covered m := match m with Reserved | Posted => true | _ => false end.
Definition issued m := match m with Posted => true | _ => false end.
Definition prior m owner exact disjoint := covered m && owner && exact && disjoint.
Definition expose first mate :=
  match first, mate with Posted, Draft => Reserved | _, _ => mate end.
Theorem old_pair_progress : prior (expose Posted Draft) true true true = true.
Proof. reflexivity. Qed.
Theorem prior_is_exact m o e d : prior m o e d = true ->
  (m = Reserved \/ m = Posted) /\ o = true /\ e = true /\ d = true.
Proof. destruct m, o, e, d; simpl; intro H; try discriminate; auto. Qed.
Theorem no_early_advance a : issued (expose a Draft) = false.
Proof. destruct a; reflexivity. Qed.
Theorem revoked_stays_closed a o e d : prior (expose a Withdrawn) o e d = false.
Proof. destruct a; reflexivity. Qed.

(* A physical cancellation restores both append positions. It does NOT
   settle the earlier mounted write. A singleton may retain the dirty
   version on a proved refusal; a failed mounted mirror must reopen. *)
Definition file_continues singleton result :=
  match result with KeepOld => singleton | Fence => false | Continue => true end.
Theorem failed_mirror_fences t o l r u : t <> Done ->
  file_continues false (outcome t o l r u) = false.
Proof. destruct t, o, l, r, u; simpl; intros; congruence. Qed.
Theorem old_singleton_can_retry : file_continues true KeepOld = true.
Proof. reflexivity. Qed.
Print Assumptions prior_is_exact.
Print Assumptions no_early_advance.
Print Assumptions revoked_stays_closed.
Print Assumptions failed_mirror_fences.
Print Assumptions old_singleton_can_retry.
End PairedTurn.
