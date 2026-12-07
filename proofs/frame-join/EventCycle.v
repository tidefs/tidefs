(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable
 ReceiptTree ReceiptWrite ReceiptCycle ReceiptLifetime BeatWrite.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation ev := LoweredSemantics.interp_action.
Definition tick_event (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)) := match fire s io with Some _ => classify s (bus s io) | None => Quiet end.
Lemma option_passthrough {A:Type} (v:option A) (old:A) :
 (match (match v with Some w => Some w | None => None end) with Some w => w | None => old end) =
 (match v with Some w => w | None => old end).
Proof. destruct v; reflexivity. Qed.
Section Cycle.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)) (dst:reg).
Context (update:beat_event -> option (bits (width dst)) -> option (bits (width dst))).
Context (quiet:update Quiet None = None).
Context (no_capture:untouched dst low_capture = true) (no_sample:untouched dst low_sample = true).
Context (advance:forall b l out w g, ev s io (sample_ctx b) log_empty l low_advance = Some(out,w,g) ->
 latest_write out dst = update (classify s b) (latest_write l dst)).
Local Opaque low_advance low_capture low_sample classify.
Lemma fired_event out : fire s io = Some out -> latest_write out dst = update (classify s (bus s io)) None.
Proof. intro F. destruct (fired_sample s io _ F) as (j & Sample & _). unfold fire in F. rewrite rule_shape in F.
 destruct (@fire_pieces unit string reg port (lower_R R) (lower_Sigma Sigma) ContextEnv s io 1726
   "sample" low_sample low_capture low_advance out F) as (l & b & k & ctx & w & g & A & B & C).
 change (input s io = Some(l,b,CtxEmpty)) in A. rewrite Sample in A. injection A as <- <-.
 rewrite (capture_context s io _ _ _ _ B) in C.
 refine (eq_trans (advance _ _ _ _ _ C) (f_equal (update (classify s (bus s io))) _)).
 pose proof (@frame_write unit string reg port _ (lower_R R) (lower_Sigma Sigma) dst ContextEnv s io
   _ _ low_capture no_capture _ log_empty j k _ _ B) as K.
 pose proof (@frame_write unit string reg port _ (lower_R R) (lower_Sigma Sigma) dst ContextEnv s io
   [] 1726 low_sample no_sample CtxEmpty log_empty log_empty j (bus s io) CtxEmpty Sample) as J.
 exact (eq_trans K (eq_trans J (@latest_write_empty reg (fun r => bits (width r)) ContextEnv dst))).
Qed.
Lemma cycle_event : (LoweredSemantics.interp_cycle io (fun r => lower_action (rules r)) schedule s).[dst] =
 match update (tick_event s io) None with Some v => v | None => s.[dst] end.
Proof. unfold LoweredSemantics.interp_cycle. rewrite getenv_commit_update.
 change ((match latest_write (match fire s io with Some l => log_app l log_empty | None => log_empty end) dst with
   Some w => w | None => s.[dst] end) = match update (tick_event s io) None with Some v => v | None => s.[dst] end). unfold tick_event. destruct (fire s io) as [out|] eqn:F.
 - rewrite latest_write_app,latest_write_empty,(fired_event out F). exact (option_passthrough (update (classify s (bus s io)) None) s.[dst]).
 - rewrite latest_write_empty,quiet. reflexivity.
Qed.
End Cycle.
