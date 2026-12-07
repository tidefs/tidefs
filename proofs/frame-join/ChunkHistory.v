(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptTree ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashBus HashLoadTree HashLoad HashCycle HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundWrite RoundCycle RoundHistory MixRound MixCycle FoldValue FoldCycle FoldIndex FoldHistory ChunkTree ChunkCycle.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation run h p path s b := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path None).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma load_chunk s b : run FrameHash.Chunk chunk_plan load_path s b = ([],load_guards s b,None).
Proof. reflexivity. Qed.
Lemma load_left s b : run FrameHash.EarlierLeaf earlier_plan load_path s b = ([],load_guards s b,None).
Proof. reflexivity. Qed.
Lemma round_chunk s b : run FrameHash.Chunk chunk_plan middle_path s b = ([],middle_checks s b,None).
Proof. reflexivity. Qed.
Lemma round_left s b : run FrameHash.EarlierLeaf earlier_plan middle_path s b = ([],middle_checks s b,None).
Proof. reflexivity. Qed.
Local Opaque low_advance fire classify projected earlier_plan chunk_plan.
Section Framing.
Context (h:FrameHash.reg) p (Tree:hash_plan_of h _ _ low_advance = p).
Context (Load:forall s b, run h p load_path s b = ([],load_guards s b,None)).
Context (Step:forall s b, run h p middle_path s b = ([],middle_checks s b,None)).
Lemma kept_at_load (s:regs) io w : event s io = Data w -> phase s = Bits.of_nat 3 2 -> (compiled_state s io).[Hash h] = s.[Hash h].
Proof. intros D P. pose proof (eq_trans (lower_r_eqn s hphase) P) as H. rewrite (compiled_load _ _ _ _ Tree). cbv zeta. unfold event,tick_event in D.
 destruct (fire _ _) eqn:F; [|discriminate]. destruct (data_bus _ _ _ D) as (R & Stop & A & _). destruct (phase_tests2 _ H) as (P0 & P1 & P2).
 set (r := lower_r s) in *. set (b := bus r (lower_sigma io)) in *.
 assert (K:projected h r b p None = None).
 { apply (walk_sound (D:=reg_equal) r (Hash h) p (sample_ctx b) load_path None []). rewrite Load. unfold load_guards. now rewrite R,Stop,P0,P1,P2. }
 rewrite K. exact (lower_r_eqn s (Hash h)). Qed.
Lemma kept_until_last (s:regs) hist : phase s = Bits.of_nat 3 3 -> round_index s = 0%N -> clean_span s hist -> firings s hist <= 6 ->
 (run_ticks s hist).[Hash h] = s.[Hash h].
Proof. intros P R. induction hist as [|io t IH]; [reflexivity|]. intros [Span Clean]. cbn [firings]. set (a := run_ticks s t) in *.
 destruct (fired a io) eqn:F; intro Bound.
 - destruct (compiled_schedule_prefix s t P R Span ltac:(lia)) as (_ & Ph & _ & N). destruct (Clean eq_refl) as [Reset NoAbort].
   assert (B:(round_index a < 6)%N) by (unfold a; rewrite N; lia).
   pose proof (f_equal (@Bits.to_N 3) (lower_r_eqn a (Hash FrameHash.RoundNo))) as Idx.
   destruct (middle_selected _ _ (eq_trans (lower_r_eqn a hphase) (eq_trans Ph P)) Reset NoAbort
     (eq_rect _ (fun n => (n<6)%N) B _ (eq_sym Idx))) as [OK Q].
   refine (eq_trans (commit_none a io F _ _ Tree (middle_write _ _ _ _ _ _ (Step _ _) OK)) (IH Span ltac:(lia))).
 - exact (eq_trans (proj1 (no_fire a io h F)) (IH Span Bound)). Qed.
End Framing.
Local Opaque chunk_transition compress_leaf mix_round schedule_at fold_cv leaf_seed.
Theorem chunk_ending_leaf_block (s:regs) io w hist finish : event s io = Data w -> phase s = Bits.of_nat 3 2 -> block_index s = 15%N ->
 let start := compiled_state s io in clean_span start hist -> firings start hist = 6 -> let last := run_ticks start hist in fired last finish = true -> uninterrupted last finish ->
 let next := compiled_state last finish in quiet_span start (finish::hist) /\ block_index next = 0%N /\
 chunk_transition (chunk_index s) (left_child s) (compress_leaf (chunk_index s) (block_index s) (chain s) (vect_app (saved_low s) w)) next.
Proof. intros D P End start Span Six last F Clean next.
 destruct (compiled_leaf_start _ _ _ D P) as (Ph & Msg & Node & R & Seed). pose proof (f_equal (@Bits.to_N 3) R) as Zero.
 destruct (keep_span start hist Ph Zero Span ltac:(lia)) as [N I]. pose proof (eq_trans I (high_index _ _ _ D P)) as Index.
 destruct (compiled_schedule_prefix start hist Ph Zero Span ltac:(lia)) as (Q & Phase & Words & Last). rewrite Six in Words,Last.
 pose proof (leaf_final_round_state _ _ _ _ D P Span Six) as Mixed.
 destruct (compiled_chunk_finish last finish F (eq_trans Phase Ph) Last (eq_trans N Node) (eq_trans Index End) Clean) as (E & Block & Result).
 split; [exact (conj Q E)|]. split;[exact Block|].
 assert (C:last.[Hash FrameHash.Chunk] = s.[Hash FrameHash.Chunk]).
 { exact (eq_trans (kept_until_last _ _ chunk_tree round_chunk start hist Ph Zero Span ltac:(lia)) (kept_at_load _ _ chunk_tree load_chunk _ _ _ D P)). }
 assert (L:left_child last = left_child s).
 { exact (eq_trans (kept_until_last _ _ earlier_tree round_left start hist Ph Zero Span ltac:(lia)) (kept_at_load _ _ earlier_tree load_left _ _ _ D P)). }
 assert (V:seventh (mixing last) (message last) = compress_leaf (chunk_index s) (block_index s) (chain s) (vect_app (saved_low s) w)).
 { exact (f_equal2 seventh Mixed (eq_trans Words (f_equal (fun m => schedule_at m 6) Msg))). }
 pose proof (f_equal (@Bits.to_N 2) C) as IndexC. change (chunk_index last = chunk_index s) in IndexC. now rewrite IndexC,L,V in Result. Qed.
