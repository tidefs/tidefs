(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics SemanticProperties Lowering.
Require Import FrameVerify ReadPort RegisterFrame WriteProjection ReceiptTree ReceiptWrite
  SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable SlotVerdict.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation journal := (CLog width ContextEnv).
Local Notation ev := LoweredSemantics.interp_action.
Section Cycle.
Context (s:state) (io:forall p, CSig_denote (lower_Sigma Sigma p)).
Local Opaque low_advance low_capture low_sample receipt_plan.
Lemma advance_writes b l out w g : ev s io (sample_ctx b) log_empty l low_advance = Some(out,w,g) ->
 latest_write out ReceiptSeen = Some (Ob~(receipt_value s b)).
Proof.
 intro Run. pose proof (projection_exact (D:=reg_equal) s io ReceiptSeen low_advance well_structured _ _ _ _ _ _ Run) as E.
 refine (eq_trans E (eq_trans (plan_correct (D:=reg_equal) s ReceiptSeen low_advance (sample_ctx b) _) _)).
 refine (eq_trans (f_equal (fun p => @eval_plan unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma)
    ContextEnv s ReceiptSeen [1726] p (sample_ctx b) (latest_write l ReceiptSeen)) receipt_plan_exact) _).
 exact (receipt_projection_exact s b (latest_write l ReceiptSeen)).
Qed.
Lemma capture_context b l k g : ev s io (sample_ctx b) log_empty l low_capture = Some(k,Ob,g) -> g=sample_ctx b.
Proof. change (ev s io (sample_ctx b) log_empty l (lower_action checked_capture) = Some(k,Ob,g) -> g=sample_ctx b).
 rewrite capture_exact. destruct (load s b); [destruct (may_write log_empty (reads l) P0 Command)|]; congruence. Qed.
Lemma fired_receipt out : fire s io = Some out -> exists l b,
 input s io = Some(l,b,CtxEmpty) /\ latest_write out ReceiptSeen = Some (Ob~(receipt_value s b)).
Proof. unfold fire. rewrite rule_shape. intro F.
 destruct (@fire_pieces unit string reg port (lower_R R) (lower_Sigma Sigma) ContextEnv s io 1726
  "sample" low_sample low_capture low_advance out F) as (l & b & k & ctx & w & g & A & B & C).
 exists l,b. split; [exact A|]. rewrite (capture_context b l k ctx B) in C. exact (advance_writes _ _ _ _ _ C).
Qed.
Definition reply := io VerifyIO (offer s).
Definition latch_after := match fire s io with
 | Some _ => Ob~(receipt_value s (sample_word (offer s) reply)) | None => s.[ReceiptSeen] end.
Lemma cycle_receipt : (LoweredSemantics.interp_cycle io (fun r => lower_action (rules r)) schedule s).[ReceiptSeen] = latch_after.
Proof. unfold LoweredSemantics.interp_cycle. rewrite getenv_commit_update.
 change ((match latest_write (match fire s io with Some l => log_app l log_empty | None => log_empty end) ReceiptSeen with
   Some w => w | None => s.[ReceiptSeen] end) = latch_after). unfold latch_after.
 destruct (fire s io) as [out|] eqn:F; [|now rewrite latest_write_empty].
 destruct (fired_receipt out F) as (l & b & A & W). rewrite latest_write_app,latest_write_empty,W.
 destruct (callback_exact s io) as (j & _ & I). cbv zeta in I. fold reply in I.
 rewrite I in A. destruct (backpressure (offer s) reply); congruence.
Qed.
End Cycle.
Theorem compiled_receipt (s:ContextEnv.(env_t) R) (io:forall p, Sig_denote (Sigma p)) :
 (compiled_state s io).[ReceiptSeen] = latch_after (lower_r s) (lower_sigma io).
Proof. rewrite circuit_cycle. exact (cycle_receipt (lower_r s) (lower_sigma io)). Qed.
