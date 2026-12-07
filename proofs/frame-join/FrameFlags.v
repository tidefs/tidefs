(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree ReceiptWrite BeatWrite.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
(* Comparator inputs as sampled at the beginning of a tick. The host cannot
   substitute a live manifest or its own previous-error bits. *)
Definition pins (s:state) (word:bits 256) : FrameCheck.pins := ContextEnv.(create)
 (V:=fun p => bits (FrameCheck.width p)) (fun p => match p with
 | FrameCheck.Beat => word | FrameCheck.Index => Bits.slice 0 7 s.[Beats]
 | FrameCheck.Kind => field s 0 16 | FrameCheck.Length => field s 16 32
 | FrameCheck.Object => field s 48 128 | FrameCheck.Version => field s 176 64
 | FrameCheck.Ordinal => field s 240 64 | FrameCheck.Dataset => field s 304 128
 | FrameCheck.SeenHeaderError => s.[BadHeader] | FrameCheck.SeenPaddingError => s.[BadPadding]
 | FrameCheck.Received => byte_count s | FrameCheck.ExpectedHash => expected s
 | FrameCheck.ActualHash => s.[Hash FrameHash.CV] | FrameCheck.HashDone => Ob~(phase_is s 4) end).
Definition flag_write (gate:FrameCheck.wire 1) (s:state) (e:beat_event) (prior:option (bits 1)) :=
 match e with Quiet => prior | StartFrame => Some (Ob~0) | Data w => Some (FrameCheck.eval (pins s w) gate) end.
Definition header_plan_of := @plan_of unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) BadHeader.
Definition header_plan := Eval vm_compute in (header_plan_of _ _ low_advance).
Lemma header_plan_exact : header_plan_of _ _ low_advance = header_plan. Proof. vm_compute; reflexivity. Qed.
Definition padding_plan_of := @plan_of unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) BadPadding.
Definition padding_plan := Eval vm_compute in (padding_plan_of _ _ low_advance).
Lemma padding_plan_exact : padding_plan_of _ _ low_advance = padding_plan. Proof. vm_compute; reflexivity. Qed.
Local Opaque Bits.slice vect_extend_end beq_dec Bits.unsigned_gt Bits.unsigned_ge vect_app Bits.plus.
Lemma header_action (s:state) b old : @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma)
 ContextEnv s BadHeader [1726] header_plan (sample_ctx b) old = flag_write FrameCheck.header_error s (classify s b) old.
Proof.
 change ((if valid 259 b then old else if addressed_abort s b then old else if open_slot s && valid 258 b then Some (Ob~0)
   else if (beat_ready s && valid 257 b) && negb (wrong_beat s b) then Some (FrameCheck.eval (pins s (Bits.slice 0 256 b)) FrameCheck.header_error) else old) = flag_write FrameCheck.header_error s (classify s b) old).
 unfold classify. destruct (valid 259 b), (addressed_abort s b), (open_slot s && valid 258 b),
 ((beat_ready s && valid 257 b) && negb (wrong_beat s b)); reflexivity.
Qed.
Lemma padding_action (s:state) b old : @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma)
 ContextEnv s BadPadding [1726] padding_plan (sample_ctx b) old = flag_write FrameCheck.padding_error s (classify s b) old.
Proof.
 change ((if valid 259 b then old else if addressed_abort s b then old else if open_slot s && valid 258 b then Some (Ob~0)
   else if (beat_ready s && valid 257 b) && negb (wrong_beat s b) then Some (FrameCheck.eval (pins s (Bits.slice 0 256 b)) FrameCheck.padding_error) else old) = flag_write FrameCheck.padding_error s (classify s b) old).
 unfold classify. destruct (valid 259 b), (addressed_abort s b), (open_slot s && valid 258 b),
 ((beat_ready s && valid 257 b) && negb (wrong_beat s b)); reflexivity.
Qed.
