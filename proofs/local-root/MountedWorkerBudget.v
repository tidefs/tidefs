(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

(* The successful compare/exchange is the admission point. Inline calls do
   not increase the active count; only joined calls release their slots. *)
Definition acquire cap used requested :=
  if used + requested <=? cap then used + requested else used.

Theorem admission_preserves_cap cap used requested :
  used <= cap -> acquire cap used requested <= cap.
Proof. intros H. unfold acquire. destruct (used + requested <=? cap) eqn:E.
  - now apply Nat.leb_le in E.
  - exact H.
Qed.

Theorem join_preserves_cap cap used released :
  used <= cap -> used - released <= cap.
Proof. lia. Qed.
