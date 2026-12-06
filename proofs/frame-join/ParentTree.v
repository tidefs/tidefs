(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotCycle HashLoadTree.
Definition subtree_plan := Eval vm_compute in (hash_plan_of FrameHash.LeftTree _ _ low_advance).
Lemma subtree_tree : hash_plan_of FrameHash.LeftTree _ _ low_advance = subtree_plan.
Proof. vm_compute; reflexivity. Qed.
