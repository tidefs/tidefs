(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotStable.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation flag s r := (Bits.single s.[r]) (only parsing).
Definition reg_equal : EqDec reg.
Proof. constructor. decide equality; decide equality. Defined.
Definition slot_plan := @plan_of unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ReceiptSeen.
Definition receipt_plan := Eval vm_compute in (slot_plan _ _ low_advance).
Lemma receipt_plan_exact : slot_plan _ _ low_advance = receipt_plan. Proof. vm_compute; reflexivity. Qed.
Lemma well_structured : structured low_advance = true. Proof. vm_compute; reflexivity. Qed.
Definition receipt_projection (s:state) b old :=
 @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s ReceiptSeen [1726]
 receipt_plan (sample_ctx b) old.
