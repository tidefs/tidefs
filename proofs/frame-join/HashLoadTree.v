(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotIdentity SlotCycle SlotStable ReceiptTree.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition hash_plan_of h := @plan_of unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) (Hash h).
Definition low_plan := Eval vm_compute in (hash_plan_of FrameHash.LowBeat _ _ low_advance).
Lemma low_tree : hash_plan_of FrameHash.LowBeat _ _ low_advance = low_plan. Proof. vm_compute; reflexivity. Qed.
Definition msg_plan := Eval vm_compute in (hash_plan_of FrameHash.Message _ _ low_advance).
Lemma msg_tree : hash_plan_of FrameHash.Message _ _ low_advance = msg_plan. Proof. vm_compute; reflexivity. Qed.
Definition phase_plan := Eval vm_compute in (hash_plan_of FrameHash.Phase _ _ low_advance).
Lemma phase_tree : hash_plan_of FrameHash.Phase _ _ low_advance = phase_plan. Proof. vm_compute; reflexivity. Qed.
Definition projected h (s:state) b plan old := @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] plan (sample_ctx b) old.
