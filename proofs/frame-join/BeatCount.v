(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable
 ReceiptTree ReceiptWrite ReceiptCycle ReceiptLifetime BeatWrite EventCycle.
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
End Cycle.
Theorem compiled_count (s:ContextEnv.(env_t) R) (io:responder) : (compiled_state s io).[Beats] =
 let r := lower_r s in match counter_write r (tick_event r (lower_sigma io)) None with Some v => v | None => r.[Beats] end.
Proof. rewrite circuit_cycle. exact (cycle_event _ _ Beats (counter_write _) eq_refl no_capture_count no_sample_count (advance_count _ _)). Qed.
