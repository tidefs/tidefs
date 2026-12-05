(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable
 ReceiptTree ReceiptWrite ReceiptCycle ReceiptLifetime.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation ev := LoweredSemantics.interp_action.
Inductive beat_event := Quiet | StartFrame | Data (word:bits 256).
Definition classify (s:state) (b:bits 1726) : beat_event :=
 if valid 259 b then Quiet else if addressed_abort s b then Quiet else
 if open_slot s && valid 258 b then StartFrame else
 if (beat_ready s && valid 257 b) && negb (wrong_beat s b) then Data (Bits.slice 0 256 b) else Quiet.
Definition counter_write (s:state) (e:beat_event) (prior:option (bits 8)) := match e with
 | Quiet => prior | StartFrame => Some (Bits.zeroes 8) | Data _ => Some (Bits.plus s.[Beats] (Bits.of_nat 8 1)) end.
Definition count_plan_of := @plan_of unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) Beats.
Definition count_plan := Eval vm_compute in (count_plan_of _ _ low_advance).
Lemma count_plan_exact : count_plan_of _ _ low_advance = count_plan. Proof. vm_compute; reflexivity. Qed.
Definition count_projection (s:state) b old := @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma)
 ContextEnv s Beats [1726] count_plan (sample_ctx b) old.
Local Opaque Bits.slice vect_extend_end beq_dec Bits.unsigned_gt vect_app Bits.plus.
Lemma count_write_exact (s:state) b old : count_projection s b old = counter_write s (classify s b) old.
Proof.
 change ((if valid 259 b then old else if addressed_abort s b then old else if open_slot s && valid 258 b
   then Some (Bits.zeroes 8) else if (beat_ready s && valid 257 b) && negb (wrong_beat s b)
   then Some (Bits.plus s.[Beats] (Bits.of_nat 8 1)) else old) = counter_write s (classify s b) old).
 unfold classify. destruct (valid 259 b), (addressed_abort s b), (open_slot s && valid 258 b),
 ((beat_ready s && valid 257 b) && negb (wrong_beat s b)); reflexivity.
Qed.
Lemma no_sample_count : untouched Beats low_sample = true. Proof. vm_compute; reflexivity. Qed.
Lemma no_capture_count : untouched Beats low_capture = true. Proof. vm_compute; reflexivity. Qed.
