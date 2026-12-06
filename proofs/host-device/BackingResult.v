(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia.
Require Import CompletionErrno.
Local Open Scope Z_scope.
(* A backing CQE reports bytes, not a Linux request-slot number. A short
   data transfer is an observation; the host request owner decides exactness. *)
Inductive operation := Data (submitted:Z) | NoData.
Definition limit op := match op with Data n=>n | NoData=>0 end.
Definition decode op (r:Z) := if r <? 0 then inr (signed r) else
 if r <=? limit op then inl r else inr (-fallback).
Theorem bytes_exact op r n : decode op r=inl n <-> 0<=r<=limit op /\ n=r.
Proof. unfold decode;destruct (r<?0) eqn:S;[apply Z.ltb_lt in S|apply Z.ltb_ge in S];
 try destruct (r<=?limit op) eqn:L;try apply Z.leb_le in L;try apply Z.leb_gt in L;
 split;try discriminate;intros H;try (inversion H;lia);intuition congruence. Qed.
Theorem zero_only r : decode NoData r=inl 0 <-> r=0.
Proof. rewrite bytes_exact;cbn;lia. Qed.
Theorem failed_bounds op r err : decode op r=inr err -> -maximum<=err<0.
Proof. unfold decode;destruct (r<?0), (r<=?limit op);intros H;inversion H;subst;try apply signed_bounds;unfold maximum,fallback;lia. Qed.
Definition observe tag op r := (tag:Z,decode op r).
Theorem receipt_identity tag op r tag' outcome : observe tag op r=(tag',outcome) -> tag'=tag /\ outcome=decode op r.
Proof. unfold observe;intros H;inversion H;auto. Qed.
