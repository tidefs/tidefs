(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The provider may supply bytes, but verifies none of the owner's
   expectations. EOF on the completion channel alone never permits reuse. *)
Definition accepts live exact sealed framing receipt content terminal :=
  andb live (andb exact (andb sealed (andb framing
    (andb receipt (andb content terminal))))).

Theorem successful_reply_requires_each_owner_check
    live exact sealed framing receipt content terminal :
  accepts live exact sealed framing receipt content terminal = true ->
  live = true /\ exact = true /\ sealed = true /\ framing = true /\
  receipt = true /\ content = true /\ terminal = true.
Proof.
  unfold accepts. intros H. repeat rewrite andb_true_iff in H. exact H.
Qed.

Definition may_reuse (outcome_closed terminal : bool) := terminal.

Theorem lost_outcome_is_not_terminal : may_reuse true false = false.
Proof. reflexivity. Qed.

Print Assumptions successful_reply_requires_each_owner_check.
Print Assumptions lost_outcome_is_not_terminal.
