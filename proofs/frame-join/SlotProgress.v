(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering.
Require Import FrameVerify ReadPort SlotPort SlotIdentity SlotCycle SlotHold SlotRelease SlotRetire SlotStable ReceiptTree ReceiptCycle ReceiptOrigin ReceiptLifetime RoundCycle WorkProgress.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation regs := (ContextEnv.(env_t) R).
Definition after_capture (r:reg) := negb (@beq_dec _ reg_equal r Command).
(* Reserve Command even when the start pins did not cause a capture. No
   branch of the rest of the rule needs that write port. *)
Lemma work_checked : exists after, @check unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) _ _ low_advance after_capture=Some after.
Proof. assert (OK:match @check unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) _ _ low_advance after_capture with Some _=>true|None=>false end=true) by (vm_compute;reflexivity).
 destruct (check (D:=reg_equal) low_advance after_capture);[eauto|discriminate]. Qed.
Local Opaque low_advance low_sample input fire offer may_write.
Lemma capture_then_work (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)) l b : input s io=Some(l,b,CtxEmpty) -> @all_read0 reg width ContextEnv l -> exists out, fire s io=Some out.
Proof. intros I Clean. destruct work_checked as [after OK].
 assert (Writable:forall r, may_write log_empty (reads l) P0 r=true) by (intro r;apply read_log_writable,capture_reads_clean,Clean).
 assert (Cap:exists k, LoweredSemantics.interp_action s io (sample_ctx b) log_empty l low_capture=Some(k,Ob,sample_ctx b) /\ fresh_for after_capture k).
 { unfold low_capture. rewrite capture_exact. destruct (load s b).
   - rewrite Writable. eexists;split;[reflexivity|]. intros r A. rewrite other_writable;[apply Writable|]. intro Eq;subst;unfold after_capture in A;rewrite beq_dec_refl in A;discriminate.
   - eexists;split;[reflexivity|]. intros r _. apply Writable. }
 destruct Cap as (k & C & Free). destruct (check_exec (D:=reg_equal) s io low_advance _ _ OK (sample_ctx b) k Free) as (out & w & _ & W).
 destruct w. exists out. exact (fire_on_input s io l b k out I C W).
Qed.
Theorem slot_fires_iff (s:regs) io : fired s io=true <-> backpressure (offer (lower_r s)) (incoming s io)=false.
Proof. set (r:=lower_r s). set (ports:=lower_sigma io). destruct (callback_exact r ports) as (l & L & A). cbv zeta in A.
 change ((match fire r ports with Some _=>true|None=>false end)=true <-> backpressure (offer r) (ports VerifyIO (offer r))=false).
 destruct (backpressure (offer r) (ports VerifyIO (offer r))) eqn:P.
 - destruct (fire r ports) as [out|] eqn:F;[|intuition discriminate].
   destruct (committed_word r ports _ F) as (j & b & Sample & _). rewrite A in Sample. discriminate.
 - destruct (capture_then_work r ports l _ A L) as [out F]. split;[intro;reflexivity|]. intro.
   exact (f_equal (fun v=>match v with Some _=>true|None=>false end) F).
Qed.
