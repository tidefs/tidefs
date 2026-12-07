(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptTree ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashBus HashLoadTree HashLoad HashCycle HashPair LeafTree LeafStart RoundWrite RoundCycle RoundHistory FoldTree FoldCycle.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation run h p path s b old := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path old).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma node_keep s b old : run FrameHash.Node node_plan middle_path s b old = ([],middle_checks s b,old).
Proof. reflexivity. Qed.
Lemma index_keep s b old : run FrameHash.BlockNo block_plan middle_path s b old = ([],middle_checks s b,old).
Proof. reflexivity. Qed.
(* Loading a high word changes the node type, not the block number. The
   block-number projection has no nested data-accept test at phase 2. *)
Definition load_path := [false;false;false;false;true].
Definition load_guards (s:state) b := let h := hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false
  (guard (phase_is s 1) false (guard (phase_is s 2) true true))) && true) && true) && true).
Lemma index_load_run s b old : run FrameHash.BlockNo block_plan load_path s b old = ([],load_guards s b,old).
Proof. reflexivity. Qed.
Lemma index_load (s:state) b w : classify s b = Data w -> s.[hphase] = Bits.of_nat 3 2 -> projected FrameHash.BlockNo s b block_plan None = None.
Proof. intros D P. destruct (data_bus _ _ _ D) as (R & Stop & A & _). destruct (phase_tests2 _ P) as (P0 & P1 & P2).
 apply (walk_sound (D:=reg_equal) s (Hash FrameHash.BlockNo) block_plan (sample_ctx b) load_path None []).
 rewrite index_load_run. unfold load_guards. now rewrite R,Stop,P0,P1,P2. Qed.
Local Opaque low_advance fire classify projected block_plan node_plan.
Lemma high_index (s:regs) io w : event s io = Data w -> phase s = Bits.of_nat 3 2 -> block_index (compiled_state s io) = block_index s.
Proof. intros D P. pose proof (eq_trans (lower_r_eqn s hphase) P) as H. unfold block_index.
 apply f_equal. rewrite (compiled_load _ _ _ _ block_tree). cbv zeta. unfold event,tick_event in D.
 destruct (fire _ _) eqn:F; [rewrite (index_load _ _ _ D H)|discriminate]. exact (lower_r_eqn s (Hash FrameHash.BlockNo)). Qed.
Lemma middle_keep (s:regs) io : phase s = Bits.of_nat 3 3 -> (round_index s < 6)%N -> fired s io = true -> uninterrupted s io ->
 let next := compiled_state s io in node_id next = node_id s /\ block_index next = block_index s.
Proof. intros P B F [Reset A] next. pose proof (eq_trans (lower_r_eqn s hphase) P) as H.
 pose proof (f_equal (@Bits.to_N 3) (lower_r_eqn s (Hash FrameHash.RoundNo))) as Idx.
 pose proof (eq_rect _ (fun n => (n<6)%N) B _ (eq_sym Idx)) as Bound.
 destruct (middle_selected _ _ H Reset A Bound) as [OK Q]. split.
 - refine (eq_trans (on_fire _ _ _ _ node_tree F) _).
   refine (eq_trans (f_equal (fun v => match v with Some w => w | None => (lower_r s).[Hash FrameHash.Node] end)
      (middle_write _ _ _ _ _ _ (node_keep _ _ None) OK)) _). exact (lower_r_eqn s (Hash FrameHash.Node)).
 - apply (f_equal (@Bits.to_N 4)). refine (eq_trans (on_fire _ _ _ _ block_tree F) _).
   refine (eq_trans (f_equal (fun v => match v with Some w => w | None => (lower_r s).[Hash FrameHash.BlockNo] end)
      (middle_write _ _ _ _ _ _ (index_keep _ _ None) OK)) _). exact (lower_r_eqn s (Hash FrameHash.BlockNo)). Qed.
Lemma keep_span (s:regs) h : phase s = Bits.of_nat 3 3 -> round_index s = 0%N -> clean_span s h -> firings s h <= 6 ->
 let last := run_ticks s h in node_id last = node_id s /\ block_index last = block_index s.
Proof. intros P R. induction h as [|io t IH]; [split;reflexivity|]. intros [Span Clean]. cbn [firings]. set (a := run_ticks s t) in *.
 destruct (fired a io) eqn:F; intro Bound.
 - destruct (compiled_schedule_prefix s t P R Span ltac:(lia)) as (_ & Ph & _ & N).
   assert (B:(round_index a < 6)%N) by (unfold a; rewrite N; lia).
   destruct (middle_keep a io (eq_trans Ph P) B F (Clean eq_refl)) as [K I]. destruct (IH Span ltac:(lia)) as [N0 I0].
   exact (conj (eq_trans K N0) (eq_trans I I0)).
 - destruct (IH Span Bound) as [N0 I0]. split.
   + exact (eq_trans (proj1 (no_fire a io FrameHash.Node F)) N0).
   + exact (eq_trans (f_equal (@Bits.to_N 4) (proj1 (no_fire a io FrameHash.BlockNo F))) I0). Qed.
