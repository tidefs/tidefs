(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotCycle HashLoadTree.
Definition cv_plan := Eval vm_compute in (hash_plan_of FrameHash.CV _ _ low_advance).
Lemma cv_tree : hash_plan_of FrameHash.CV _ _ low_advance = cv_plan. Proof. vm_compute; reflexivity. Qed.
Definition block_plan := Eval vm_compute in (hash_plan_of FrameHash.BlockNo _ _ low_advance).
Lemma block_tree : hash_plan_of FrameHash.BlockNo _ _ low_advance = block_plan. Proof. vm_compute; reflexivity. Qed.
