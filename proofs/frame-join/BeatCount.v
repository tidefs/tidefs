(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable
 ReceiptTree ReceiptWrite ReceiptCycle ReceiptLifetime BeatWrite.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation ev := LoweredSemantics.interp_action.
Section Cycle.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)).
Local Opaque low_advance low_capture low_sample count_plan classify.
Lemma advance_count b l out w g : ev s io (sample_ctx b) log_empty l low_advance = Some(out,w,g) ->
 latest_write out Beats = counter_write s (classify s b) (latest_write l Beats).
Proof. intro Run. refine (eq_trans (projection_exact (D:=reg_equal) s io Beats low_advance well_structured _ _ _ _ _ _ Run) _).
 refine (eq_trans (plan_correct (D:=reg_equal) s Beats low_advance (sample_ctx b) _) _).
 refine (eq_trans (f_equal (fun p => @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma)
    ContextEnv s Beats [1726] p (sample_ctx b) (latest_write l Beats)) count_plan_exact) _).
 exact (count_write_exact s b (latest_write l Beats)). Qed.
Lemma fired_count out : fire s io = Some out -> latest_write out Beats = counter_write s (classify s (bus s io)) None.
Proof. intro F. destruct (fired_sample s io _ F) as (j & Sample & _). unfold fire in F. rewrite rule_shape in F.
 destruct (@fire_pieces unit string reg port (lower_R R) (lower_Sigma Sigma) ContextEnv s io 1726
   "sample" low_sample low_capture low_advance out F) as (l & b & k & ctx & w & g & A & B & C).
 change (input s io = Some(l,b,CtxEmpty)) in A. rewrite Sample in A. injection A as <- <-.
 rewrite (capture_context s io _ _ _ _ B) in C.
 refine (eq_trans (advance_count _ _ _ _ _ C) (f_equal (counter_write s (classify s (bus s io))) _)).
 pose proof (@frame_write unit string reg port _ (lower_R R) (lower_Sigma Sigma) Beats ContextEnv s io
   _ _ low_capture no_capture_count _ log_empty j k _ _ B) as K.
 pose proof (@frame_write unit string reg port _ (lower_R R) (lower_Sigma Sigma) Beats ContextEnv s io
   [] 1726 low_sample no_sample_count CtxEmpty log_empty log_empty j (bus s io) CtxEmpty Sample) as J.
 exact (eq_trans K (eq_trans J (@latest_write_empty reg (fun r => bits (width r)) ContextEnv Beats))).
Qed.
Definition tick_event := match fire s io with Some _ => classify s (bus s io) | None => Quiet end.
Lemma cycle_count : (LoweredSemantics.interp_cycle io (fun r => lower_action (rules r)) schedule s).[Beats] =
 match counter_write s tick_event None with Some v => v | None => s.[Beats] end.
Proof. unfold LoweredSemantics.interp_cycle. rewrite getenv_commit_update.
 change ((match latest_write (match fire s io with Some l => log_app l log_empty | None => log_empty end) Beats with
   Some w => w | None => s.[Beats] end) = match counter_write s tick_event None with Some v => v | None => s.[Beats] end). unfold tick_event. destruct (fire s io) as [out|] eqn:F.
 - rewrite latest_write_app,latest_write_empty,(fired_count out F). destruct (counter_write _ _ None); reflexivity.
 - rewrite latest_write_empty. reflexivity.
Qed.
End Cycle.
Theorem compiled_count (s:ContextEnv.(env_t) R) (io:responder) : (compiled_state s io).[Beats] =
 let r := lower_r s in match counter_write r (tick_event r (lower_sigma io)) None with Some v => v | None => r.[Beats] end.
Proof. rewrite circuit_cycle. exact (cycle_count (lower_r s) (lower_sigma io)). Qed.
