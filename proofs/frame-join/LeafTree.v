(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotCycle HashLoadTree.
Definition mix_plan := Eval vm_compute in (hash_plan_of FrameHash.MixState _ _ low_advance).
Lemma mix_tree : hash_plan_of FrameHash.MixState _ _ low_advance = mix_plan. Proof. vm_compute; reflexivity. Qed.
Definition round_plan := Eval vm_compute in (hash_plan_of FrameHash.RoundNo _ _ low_advance).
Lemma round_tree : hash_plan_of FrameHash.RoundNo _ _ low_advance = round_plan. Proof. vm_compute; reflexivity. Qed.
Definition node_plan := Eval vm_compute in (hash_plan_of FrameHash.Node _ _ low_advance).
Lemma node_tree : hash_plan_of FrameHash.Node _ _ low_advance = node_plan. Proof. vm_compute; reflexivity. Qed.
