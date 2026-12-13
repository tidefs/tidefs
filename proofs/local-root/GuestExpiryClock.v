(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Bool.

(* Linux's observed wall time, not the requested virtual RTC setting, is
   the input to the certificate verifier. Checked time is inside the gap
   between the target pin's end and every still valid pin's end. *)
Definition observation target surviving now := andb (target <? now) (now <? surviving).

Theorem admitted_after_target_before_survivor target surviving now :
  observation target surviving now = true -> target < now < surviving.
Proof. unfold observation. rewrite Bool.andb_true_iff, !Nat.ltb_lt. auto. Qed.

Theorem unchanged_clock_cannot_supply_expiry_evidence target surviving initial :
  initial <= target -> observation target surviving initial = false.
Proof. intro H. unfold observation. apply Nat.ltb_ge in H. now rewrite H. Qed.

Theorem inside_window_supplies_expiry_evidence target surviving now :
  target < now < surviving -> observation target surviving now = true.
Proof. unfold observation. rewrite Bool.andb_true_iff, !Nat.ltb_lt. auto. Qed.

Print Assumptions admitted_after_target_before_survivor.
Print Assumptions unchanged_clock_cannot_supply_expiry_evidence.
Print Assumptions inside_window_supplies_expiry_evidence.
