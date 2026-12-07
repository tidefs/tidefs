(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptTree ReceiptOrigin ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashLoadTree HashLoad HashPair LeafStart RoundCycle FoldTree FoldIndex ChunkTree ChunkSelect ChunkCycle ChunkHistory ParentTree ParentCycle BlockCarry LateReceipt InputPausePaths.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation run h p path s b := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path None).
(* Observe pins, not unchanged registers. A receipt can arrive on a pause. *)
Definition input_pause (s:regs) io := let b:=incoming s io in
 valid 387 (offer (lower_r s))=false /\ valid 259 b=false /\ valid 257 b=false /\ valid 1725 b=false.
Fixpoint pauses (s:regs) (h:list responder) := match h with [] => True | io::t => pauses s t /\ input_pause (run_ticks s t) io end.
Record carries (s t:regs) : Prop := Carries {
 same_phase : phase t=phase s; same_low : saved_low t=saved_low s;
 same_index : block_index t=block_index s; same_chunk : chunk_index t=chunk_index s;
 same_chain : chain t=chain s; same_left : left_child t=left_child s; same_tree : left_tree t=left_tree s }.
Lemma carry_trans s t u : carries s t -> carries t u -> carries s u.
Proof. intros A B. constructor; etransitivity; first [apply B|apply A]. Qed.
Lemma pause_bus (s:regs) io : input_pause s io -> bus (lower_r s) (lower_sigma io)=incoming s io.
Proof. intros [Invalid [Reset _]]. exact (pending_sample _ _ Reset Invalid). Qed.
Local Opaque low_advance fire classify projected phase_plan block_plan chunk_plan cv_plan earlier_plan subtree_plan.
Lemma pause_tick high (s:regs) io : phase s=phase_number high -> input_pause s io -> carries s (compiled_state s io) /\ event s io=Quiet.
Proof. intros P Pins. set (r:=lower_r s) in *. set (b:=bus r (lower_sigma io)).
 assert (Bus:b=incoming s io) by exact (pause_bus _ _ Pins).
 destruct Pins as (_ & Reset & V & Abort). rewrite <- Bus in Reset,V,Abort.
 destruct (pause_control high r b (eq_trans (lower_r_eqn s hphase) P) Reset V Abort) as (Keep & Step & Q).
 assert (E:event s io=Quiet).
 { destruct (fired s io) eqn:F;[exact (eq_trans (fired_event_value s io F) Q)|exact (proj2 (no_fire s io FrameHash.Phase F))]. }
 split;[|exact E].
 assert (Held:forall h p path k, hash_plan_of h _ _ low_advance=p -> run h p path r b=([],k,None) -> k=true ->
   (compiled_state s io).[Hash h]=s.[Hash h]).
 { intros h p path k T W OK. destruct (fired s io) eqn:F; [exact (commit_none s io F _ _ T (edge_write _ _ _ _ _ _ _ W OK))|exact (proj1 (no_fire s io h F))]. }
 assert (Carry:forall h p, hash_plan_of h _ _ low_advance=p -> run h p low_path r b=([],low_keep_checks r b,None) ->
   run h p load_path r b=([],load_guards r b,None) -> (compiled_state s io).[Hash h]=s.[Hash h]).
 { intros h p Tree L H. destruct high; [exact (Held _ _ _ _ Tree H Keep)|exact (Held _ _ _ _ Tree L Keep)]. }
 constructor.
 - exact (Held _ _ _ _ phase_tree (phase_pause high r b) Step).
 - exact (quiet_low s io E).
 - exact (f_equal (@Bits.to_N 4) (Carry _ _ block_tree (low_index r b) (index_load_run r b None))).
 - exact (f_equal (@Bits.to_N 2) (Carry _ _ chunk_tree (low_chunk r b) (load_chunk r b))).
 - exact (Carry _ _ cv_tree (low_chain r b) (cv_high r b)).
 - exact (Carry _ _ earlier_tree (low_left r b) (load_left r b)).
 - exact (Carry _ _ subtree_tree (subtree_low r b) (subtree_high r b)).
Qed.
Theorem input_pause_span high s h : phase s=phase_number high -> pauses s h -> carries s (run_ticks s h) /\ quiet_span s h.
Proof. intro P. induction h as [|port h IH]; cbn [pauses run_ticks quiet_span].
 - intros _. split;[constructor;reflexivity|exact I].
 - intros [Earlier Pin]. destruct (IH Earlier) as [A Q]. destruct (pause_tick high _ _ (eq_trans (same_phase _ _ A) P) Pin) as [B E].
   exact (conj (carry_trans _ _ _ A B) (conj Q E)).
Qed.
