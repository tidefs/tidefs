(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotRetire SlotStable ReceiptTree ReceiptWrite ReceiptLifetime HashCycle.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation tree dst := (@plan_of unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) dst _ _ low_advance).
Local Notation eval_at s dst p b := (@eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s dst [1726] p (sample_ctx b) None).
Definition size_tree := Eval vm_compute in (tree BadSize).
Definition refusal_tree := Eval vm_compute in (tree Refused).
Definition abort_tree := Eval vm_compute in (tree Aborted).
Lemma unchanged_when_pending (r:state) b : r.[hphase]=Bits.of_nat 3 4 -> valid 259 b=false -> addressed_abort r b=false ->
 eval_at r BadSize size_tree b=None /\ eval_at r Refused refusal_tree b=None /\ eval_at r Aborted abort_tree b=None.
Proof. intros P Reset NoAbort.
 assert (Idle:open_slot r=false) by (unfold open_slot;rewrite P;change (negb (stopped r) && false=false);apply Bool.andb_false_r).
 assert (Ready:beat_ready r=false) by (unfold beat_ready,phase_is;rewrite P;change (negb (stopped r) && false=false);apply Bool.andb_false_r).
 set (refuse:=(open_slot r && valid 258 b) && invalid_start b). set (wrong:=(beat_ready r && valid 257 b) && wrong_beat r b).
 assert (N:refuse=false) by (unfold refuse;now rewrite Idle). assert (W:wrong=false) by (unfold wrong;now rewrite Ready).
 Local Opaque Bits.slice beq_dec vect_app Bits.unsigned_gt.
 change ((if valid 259 b then Some (Ob~0) else if addressed_abort r b then None else if refuse then None else if wrong then Some (Ob~1) else None)=None /\
 (if valid 259 b then Some (Ob~0) else if addressed_abort r b then None else if refuse then Some (Ob~1) else None)=None /\
 (if valid 259 b then Some (Ob~0) else if addressed_abort r b then Some (Ob~1) else None)=None).
 now rewrite Reset,NoAbort,N,W.
Qed.
Local Opaque low_advance low_capture low_sample fire.
Lemma projected_hold (s:ContextEnv.(env_t) R) io dst pl : untouched dst low_capture=true /\ untouched dst low_sample=true -> tree dst=pl ->
 eval_at (lower_r s) dst pl (bus (lower_r s) (lower_sigma io))=None -> (compiled_state s io).[dst]=s.[dst].
Proof. intros Fr Tree Keep. rewrite circuit_cycle,(register_cycle _ _ dst pl Fr Tree). rewrite Keep. destruct (fire _ _);exact (lower_r_eqn s dst). Qed.
Lemma clean_stop_flags (s:ContextEnv.(env_t) R) io : let r:=lower_r s in let b:=bus r (lower_sigma io) in r.[hphase]=Bits.of_nat 3 4 -> valid 259 b=false -> addressed_abort r b=false ->
 let next:=compiled_state s io in next.[BadSize]=s.[BadSize] /\ next.[Refused]=s.[Refused] /\ next.[Aborted]=s.[Aborted].
Proof. intros r b P R A next. destruct (unchanged_when_pending _ _ P R A) as (Size & Refuse & Abort).
 split;[apply (projected_hold _ _ _ size_tree)|split;[apply (projected_hold _ _ _ refusal_tree)|apply (projected_hold _ _ _ abort_tree)]];
 first [exact Size|exact Refuse|exact Abort|split;vm_compute;reflexivity|vm_compute;reflexivity]. Qed.
