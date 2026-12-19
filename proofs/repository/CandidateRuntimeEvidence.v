(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* A runner allocates a fresh directory per matrix job invocation. This
   models directory identity, not the contents or validity of a report. *)
Definition collect (scratch : nat) (files : list (nat * nat)) :=
  filter (fun entry => Nat.eqb scratch (fst entry)) files.

Theorem runtime_upload_excludes_other_invocations scratch other file files :
  scratch <> other -> ~ In (other, file) (collect scratch files).
Proof.
  intros H Hfound. apply filter_In in Hfound as [_ Heq].
  apply H. now apply Nat.eqb_eq in Heq.
Qed.

Theorem runtime_upload_can_keep_a_current_failure_report scratch file files :
  In (scratch, file) files -> In (scratch, file) (collect scratch files).
Proof. intro H. apply filter_In. split; [exact H|apply Nat.eqb_refl]. Qed.

Print Assumptions runtime_upload_excludes_other_invocations.
Print Assumptions runtime_upload_can_keep_a_current_failure_report.
