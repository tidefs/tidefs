(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.

(* The adapter plans the whole list against a copy, not the live flags.
   Admission grants one writer only after the plan succeeds. *)
Definition writer_admitted (has_claim : bool) (accepted_steps : list bool) :=
  has_claim && forallb (fun step => step) accepted_steps.

Theorem rejected_step_refuses_the_whole_strategy claim steps :
  In false steps -> writer_admitted claim steps = false.
Proof.
  intros rejected.
  destruct (writer_admitted claim steps) eqn:admitted; [|reflexivity].
  unfold writer_admitted in admitted.
  apply andb_true_iff in admitted as [_ all].
  apply forallb_forall with (x := false) in all; [discriminate|exact rejected].
Qed.

Print Assumptions rejected_step_refuses_the_whole_strategy.
