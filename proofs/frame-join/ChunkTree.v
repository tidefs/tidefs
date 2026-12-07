(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotCycle HashLoadTree.
Definition chunk_plan := Eval vm_compute in (hash_plan_of FrameHash.Chunk _ _ low_advance).
Lemma chunk_tree : hash_plan_of FrameHash.Chunk _ _ low_advance = chunk_plan. Proof. vm_compute; reflexivity. Qed.
Definition earlier_plan := Eval vm_compute in (hash_plan_of FrameHash.EarlierLeaf _ _ low_advance).
Lemma earlier_tree : hash_plan_of FrameHash.EarlierLeaf _ _ low_advance = earlier_plan. Proof. vm_compute; reflexivity. Qed.
