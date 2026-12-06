(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable
 ReceiptTree ReceiptWrite ReceiptCycle ReceiptLifetime BeatWrite EventCycle BeatHistory HashLoadTree HashLoad.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation regs := (ContextEnv.(env_t) R).
(* The sample and command capture do not write any hash register. *)
Lemma hash_framed h : untouched (Hash h) low_capture = true /\ untouched (Hash h) low_sample = true.
Proof. destruct h; split; vm_compute; reflexivity. Qed.
Section AnyRegister.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)) (dst:reg) (pl:@plan unit string reg port (lower_R R) (lower_Sigma Sigma) [1726]).
Context (Framed:untouched dst low_capture=true /\ untouched dst low_sample=true).
Local Notation project := (@eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s dst [1726]).
Context (Tree:@plan_of unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) dst _ _ low_advance = pl).
Local Opaque low_advance low_capture low_sample.
Lemma fired_project out : fire s io = Some out -> latest_write out dst = project pl (sample_ctx (bus s io)) None.
Proof. intro F. destruct (fired_sample s io _ F) as (j & Sample & _). unfold fire in F. rewrite rule_shape in F.
 destruct (@fire_pieces unit string reg port (lower_R R) (lower_Sigma Sigma) ContextEnv s io 1726
   "sample" low_sample low_capture low_advance out F) as (l & b & k & ctx & v & g & A & B & C).
 change (input s io = Some(l,b,CtxEmpty)) in A. rewrite Sample in A. injection A as <- <-.
 rewrite (capture_context s io _ _ _ _ B) in C.
 destruct Framed as [Cap Sam].
 pose proof (@frame_write unit string reg port _ (lower_R R) (lower_Sigma Sigma) dst ContextEnv s io
   _ _ low_capture Cap _ log_empty j k _ _ B) as K.
 pose proof (@frame_write unit string reg port _ (lower_R R) (lower_Sigma Sigma) dst ContextEnv s io
   [] 1726 low_sample Sam CtxEmpty log_empty log_empty j (bus s io) CtxEmpty Sample) as J.
 refine (eq_trans (projection_exact (D:=reg_equal) s io dst low_advance well_structured _ _ _ _ _ _ C) _).
 refine (eq_trans (plan_correct (D:=reg_equal) s dst low_advance (sample_ctx _) _) _).
 refine (eq_trans (f_equal (fun p => project p (sample_ctx (bus s io)) (latest_write k dst)) Tree) _).
 exact (f_equal (project pl (sample_ctx (bus s io))) (eq_trans K (eq_trans J (@latest_write_empty reg (fun r => bits (width r)) ContextEnv dst)))).
Qed.
Lemma register_cycle : (LoweredSemantics.interp_cycle io (fun r => lower_action (rules r)) schedule s).[dst] =
 match fire s io with Some _ => match project pl (sample_ctx (bus s io)) None with Some v => v | None => s.[dst] end | None => s.[dst] end.
Proof. unfold LoweredSemantics.interp_cycle. rewrite getenv_commit_update.
 change ((match latest_write (match fire s io with Some l => log_app l log_empty | None => log_empty end) dst with
   Some w => w | None => s.[dst] end) = match fire s io with Some _ => match project pl (sample_ctx (bus s io)) None with Some v => v | None => s.[dst] end | None => s.[dst] end). destruct (fire s io) as [out|] eqn:F.
 - rewrite latest_write_app,latest_write_empty,(fired_project _ F). apply option_passthrough.
 - now rewrite latest_write_empty.
Qed.
End AnyRegister.
Lemma compiled_load (s:regs) (io:responder) h pl : hash_plan_of h _ _ low_advance = pl ->
 (compiled_state s io).[Hash h] = let r := lower_r s in let i := lower_sigma io in
 match fire r i with Some _ => match projected h r (bus r i) pl None with Some v => v | None => r.[Hash h] end | None => r.[Hash h] end.
Proof. intro T. rewrite circuit_cycle. exact (register_cycle _ _ _ _ (hash_framed h) T). Qed.
