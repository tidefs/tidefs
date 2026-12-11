(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive owner := Ready | Recover.
Definition after_readback (previous : owner) (staged verified : bool) :=
  match previous with
  | Recover => Recover
  | Ready => if staged && negb verified then Recover else Ready
  end.
Definition admits_retry (current : owner) :=
  match current with Ready => true | Recover => false end.

Theorem failed_readback_refuses_same_owner_retry o :
  admits_retry (after_readback o true false) = false.
Proof. destruct o; reflexivity. Qed.

Theorem fence_is_sticky staged verified :
  after_readback Recover staged verified = Recover.
Proof. reflexivity. Qed.

Theorem read_only_failure_does_not_fence :
  after_readback Ready false false = Ready.
Proof. reflexivity. Qed.

Print Assumptions failed_readback_refuses_same_owner_retry.
Print Assumptions fence_is_sticky.
Print Assumptions read_only_failure_does_not_fence.
