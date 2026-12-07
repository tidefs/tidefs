(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable
 ReceiptTree ReceiptWrite ReceiptCycle ReceiptLifetime BeatWrite EventCycle FrameFlags BeatHistory.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation ev := LoweredSemantics.interp_action.
Lemma sample_header : untouched BadHeader low_sample = true. Proof. vm_compute; reflexivity. Qed.
Lemma capture_header : untouched BadHeader low_capture = true. Proof. vm_compute; reflexivity. Qed.
Lemma sample_padding : untouched BadPadding low_sample = true. Proof. vm_compute; reflexivity. Qed.
Lemma capture_padding : untouched BadPadding low_capture = true. Proof. vm_compute; reflexivity. Qed.
Section Cycle.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)).
Local Opaque low_advance low_capture low_sample header_plan classify.
Lemma advance_header b l out w g : ev s io (sample_ctx b) log_empty l low_advance = Some(out,w,g) ->
 latest_write out BadHeader = (flag_write FrameCheck.header_error) s (classify s b) (latest_write l BadHeader).
Proof. intro Run. refine (eq_trans (projection_exact (D:=reg_equal) s io BadHeader low_advance well_structured _ _ _ _ _ _ Run) _).
 refine (eq_trans (plan_correct (D:=reg_equal) s BadHeader low_advance (sample_ctx b) _) _).
 refine (eq_trans (f_equal (fun p => @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma)
    ContextEnv s BadHeader [1726] p (sample_ctx b) (latest_write l BadHeader)) header_plan_exact) _).
 exact (header_action s b (latest_write l BadHeader)). Qed.
End Cycle.
Theorem compiled_header (s:ContextEnv.(env_t) R) (io:responder) : (compiled_state s io).[BadHeader] =
 let r := lower_r s in match (flag_write FrameCheck.header_error) r (tick_event r (lower_sigma io)) None with Some v => v | None => r.[BadHeader] end.
Proof. rewrite circuit_cycle. exact (cycle_event _ _ BadHeader ((flag_write FrameCheck.header_error) _) eq_refl capture_header sample_header (advance_header _ _)). Qed.
Section Cycle.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)).
Local Opaque low_advance low_capture low_sample padding_plan classify.
Lemma advance_padding b l out w g : ev s io (sample_ctx b) log_empty l low_advance = Some(out,w,g) ->
 latest_write out BadPadding = (flag_write FrameCheck.padding_error) s (classify s b) (latest_write l BadPadding).
Proof. intro Run. refine (eq_trans (projection_exact (D:=reg_equal) s io BadPadding low_advance well_structured _ _ _ _ _ _ Run) _).
 refine (eq_trans (plan_correct (D:=reg_equal) s BadPadding low_advance (sample_ctx b) _) _).
 refine (eq_trans (f_equal (fun p => @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma)
    ContextEnv s BadPadding [1726] p (sample_ctx b) (latest_write l BadPadding)) padding_plan_exact) _).
 exact (padding_action s b (latest_write l BadPadding)). Qed.
End Cycle.
Theorem compiled_padding (s:ContextEnv.(env_t) R) (io:responder) : (compiled_state s io).[BadPadding] =
 let r := lower_r s in match (flag_write FrameCheck.padding_error) r (tick_event r (lower_sigma io)) None with Some v => v | None => r.[BadPadding] end.
Proof. rewrite circuit_cycle. exact (cycle_event _ _ BadPadding ((flag_write FrameCheck.padding_error) _) eq_refl capture_padding sample_padding (advance_padding _ _)). Qed.
