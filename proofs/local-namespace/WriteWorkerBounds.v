(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import PeanoNat Lia.

Definition ceiling pool node cpu := Nat.min (Nat.min pool node) cpu.
Definition target pool node cpu ready := Nat.min (Nat.div2 (Nat.min ready 16)) (ceiling pool node cpu).
Definition after_limit running cap := if cap <? running then 0 else running.
Definition after_work running desired := if 2 <=? desired then Nat.max running desired else running.

Theorem reconciled_workers_are_bounded running pool node cpu ready :
  let cap := ceiling pool node cpu in
  let live := after_work (after_limit running cap) (target pool node cpu ready) in
  live <= pool /\ live <= node /\ live <= cpu.
Proof.
  intros cap live.
  assert (after_limit running cap <= cap) as limit.
  { unfold after_limit. destruct (cap <? running) eqn:E; [lia|now apply Nat.ltb_ge in E]. }
  assert (live <= cap) as allowed.
  { unfold live, after_work. destruct (2 <=? target _ _ _ _); [|assumption].
    apply Nat.max_lub; [assumption|apply Nat.le_min_r]. }
  unfold cap, ceiling in allowed.
  assert (Nat.min (Nat.min pool node) cpu <= Nat.min pool node) by apply Nat.le_min_l.
  assert (Nat.min (Nat.min pool node) cpu <= cpu) by apply Nat.le_min_r.
  assert (Nat.min pool node <= pool) by apply Nat.le_min_l.
  assert (Nat.min pool node <= node) by apply Nat.le_min_r.
  lia.
Qed.

Theorem empty_work_never_starts_workers running pool node cpu :
  after_work running (target pool node cpu 0) = running.
Proof. reflexivity. Qed.

Theorem zero_pool_stops_workers running node cpu ready :
  after_work (after_limit running (ceiling 0 node cpu)) (target 0 node cpu ready) = 0.
Proof.
  unfold ceiling, target, after_work, after_limit. simpl.
  rewrite Nat.min_0_r. now destruct running.
Qed.
