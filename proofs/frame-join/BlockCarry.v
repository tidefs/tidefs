(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptTree ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashBus HashLoadTree HashLoad HashCycle HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundWrite RoundCycle FoldTree FoldPath FoldWrite FoldCycle FoldIndex ChunkTree ChunkSelect ChunkCycle ChunkHistory.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation run h p path s b := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path None).
Definition low_path := [false;false;false;true].
Definition low_keep_checks (s:state) b := let h := hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false (guard (phase_is s 1) true true)) && true) && true) && true).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma low_chunk s b : run FrameHash.Chunk chunk_plan low_path s b = ([],low_keep_checks s b,None).
Proof. reflexivity. Qed.
Lemma low_index s b : run FrameHash.BlockNo block_plan low_path s b = ([],low_keep_checks s b,None).
Proof. reflexivity. Qed.
Lemma low_chain s b : run FrameHash.CV cv_plan low_path s b = ([],low_keep_checks s b,None).
Proof. reflexivity. Qed.
Lemma low_left s b : run FrameHash.EarlierLeaf earlier_plan low_path s b = ([],low_keep_checks s b,None).
Proof. reflexivity. Qed.
Lemma body_chunk s b : run FrameHash.Chunk chunk_plan body_path s b = ([],body_guards s b,None).
Proof. reflexivity. Qed.
Lemma body_left s b : run FrameHash.EarlierLeaf earlier_plan body_path s b = ([],body_guards s b,None).
Proof. reflexivity. Qed.
Local Opaque low_advance fire classify projected earlier_plan chunk_plan block_plan cv_plan.
Lemma kept_at_low h p (Tree:hash_plan_of h _ _ low_advance=p) (Keep:forall s b, run h p low_path s b = ([],low_keep_checks s b,None)) (s:regs) io w :
 event s io = Data w -> phase s = Bits.of_nat 3 1 -> (compiled_state s io).[Hash h] = s.[Hash h].
Proof. intros D P. pose proof (eq_trans (lower_r_eqn s hphase) P) as H. rewrite (compiled_load _ _ _ _ Tree). cbv zeta. unfold event,tick_event in D.
 destruct (fire _ _) eqn:F; [|discriminate]. destruct (data_bus _ _ _ D) as (R & Stop & A & _). destruct (phase_tests1 _ H) as (P0 & P1).
 set (r := lower_r s) in *. set (b := bus r (lower_sigma io)) in *.
 assert (K:projected h r b p None = None).
 { apply (walk_sound (D:=reg_equal) r (Hash h) p (sample_ctx b) low_path None []). rewrite Keep. unfold low_keep_checks. now rewrite R,Stop,P0,P1. }
 rewrite K. exact (lower_r_eqn s (Hash h)). Qed.
