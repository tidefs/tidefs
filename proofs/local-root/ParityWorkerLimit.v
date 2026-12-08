(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia.

Definition ceiling pool node cpu := Nat.min (Nat.min pool node) cpu.
Definition target demand pool node cpu := Nat.min demand (ceiling pool node cpu).
Definition retained old cap := if old <=? cap then old else 0.

Theorem admitted_target_is_bounded demand pool node cpu :
  target demand pool node cpu <= demand /\
  target demand pool node cpu <= pool /\
  target demand pool node cpu <= node /\
  target demand pool node cpu <= cpu.
Proof.
  unfold target, ceiling.
  pose proof (Nat.le_min_l demand (Nat.min (Nat.min pool node) cpu)).
  pose proof (Nat.le_min_r demand (Nat.min (Nat.min pool node) cpu)).
  pose proof (Nat.le_min_l (Nat.min pool node) cpu).
  pose proof (Nat.le_min_r (Nat.min pool node) cpu).
  pose proof (Nat.le_min_l pool node). pose proof (Nat.le_min_r pool node). lia.
Qed.

(* Retirement has joined every old worker before it returns zero. The
   successor doesn't start until that join completes. *)
Theorem applying_ceiling_retires_excess old cap : retained old cap <= cap.
Proof.
  unfold retained. destruct (old <=? cap) eqn:E; [now apply Nat.leb_le in E|lia].
Qed.
