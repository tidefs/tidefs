(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The disk profile follows presence of a same-disk recovery route, not
   whether the current command happens to open a fresh Linux device. The
   kernel effects of those profiles are platform assumptions. *)
Inductive Custody := FreshOnly | AuthenticatedSameDisk.
Inductive RequestOnLoss := Fail | WaitForExactSuccessor.
Definition after_loss custody :=
  match custody with
  | FreshOnly => Fail
  | AuthenticatedSameDisk => WaitForExactSuccessor
  end.
Definition reissue custody successor_matches :=
  match custody with
  | FreshOnly => false
  | AuthenticatedSameDisk => successor_matches
  end.

Theorem no_same_disk_authority_means_no_wait_or_reissue exact :
  after_loss FreshOnly = Fail /\ reissue FreshOnly exact = false.
Proof. split; reflexivity. Qed.

Theorem reissue_requires_matching_authenticated_successor custody exact :
  reissue custody exact = true -> custody = AuthenticatedSameDisk /\ exact = true.
Proof. destruct custody; simpl; intros H; [discriminate | auto]. Qed.

Print Assumptions no_same_disk_authority_means_no_wait_or_reissue.
Print Assumptions reissue_requires_matching_authenticated_successor.
