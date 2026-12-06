(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotRetire SlotStable ReceiptTree ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashLoadTree HashCycle HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundCycle RoundHistory FoldTree FoldPath FoldWrite FoldCycle FoldIndex FoldHistory ChunkTree ChunkCycle ChunkHistory BlockCarry.
Local Notation regs := (ContextEnv.(env_t) R).
Local Opaque low_advance fire classify projected earlier_plan chunk_plan block_plan cv_plan compress_leaf chunk_transition.
Lemma carry_ordinary (s:regs) io w h finish : event s io = Data w -> phase s = Bits.of_nat 3 2 -> (block_index s < 15)%N ->
 let start := compiled_state s io in clean_span start h -> firings start h = 6 -> let last := run_ticks start h in fired last finish = true -> uninterrupted last finish ->
 let next := compiled_state last finish in chunk_index next = chunk_index s /\ left_child next = left_child s.
Proof. intros D P Bound start Span Six last F [Reset A] next.
 destruct (compiled_leaf_start _ _ _ D P) as (Ph & Msg & Node & R & Seed). pose proof (f_equal (@Bits.to_N 3) R) as Zero.
 destruct (keep_span start h Ph Zero Span ltac:(lia)) as [N I]. pose proof (eq_trans I (high_index _ _ _ D P)) as Index.
 destruct (compiled_schedule_prefix start h Ph Zero Span ltac:(lia)) as (_ & Phase & _ & Last). rewrite Six in Last.
 pose proof (eq_trans (f_equal (@Bits.to_N 4) (lower_r_eqn last (Hash FrameHash.BlockNo))) Index) as Idx.
 destruct (body_control _ _ (eq_trans (lower_r_eqn last hphase) (eq_trans Phase Ph)) Reset A
  (eq_trans (f_equal (@Bits.to_N 3) (lower_r_eqn last (Hash FrameHash.RoundNo))) Last) (eq_trans (lower_r_eqn last (Hash FrameHash.Node)) (eq_trans N Node))
  (eq_rect _ (fun n => (n<15)%N) Bound _ (eq_sym Idx))) as [OK Q]. split.
 - apply (f_equal (@Bits.to_N 2)). refine (eq_trans (commit_none last finish F _ _ chunk_tree (body_write _ _ _ _ _ _ (body_chunk _ _) OK)) _).
   exact (eq_trans (kept_until_last _ _ chunk_tree round_chunk start h Ph Zero Span ltac:(lia)) (kept_at_load _ _ chunk_tree load_chunk _ _ _ D P)).
 - refine (eq_trans (commit_none last finish F _ _ earlier_tree (body_write _ _ _ _ _ _ (body_left _ _) OK)) _).
   exact (eq_trans (kept_until_last _ _ earlier_tree round_left start h Ph Zero Span ltac:(lia)) (kept_at_load _ _ earlier_tree load_left _ _ _ D P)). Qed.
(* A trace segment is chronological at the interface, newest tick first in
   run_ticks. The validity predicates concern events and firing, not hashes. *)
Record segment := Segment { low_io : responder; high_io : responder; middle : list responder; finish_io : responder }.
Definition ticks t := (finish_io t :: middle t) ++ [high_io t;low_io t].
Definition after (s:regs) t := run_ticks s (ticks t).
Definition complete_block (s:regs) t (lo hi:bits 256) := let half := compiled_state s (low_io t) in
 let start := compiled_state half (high_io t) in let last := run_ticks start (middle t) in
 event s (low_io t) = Data lo /\ event half (high_io t) = Data hi /\ clean_span start (middle t) /\ firings start (middle t) = 6 /\ fired last (finish_io t) = true /\ uninterrupted last (finish_io t).
Lemma after_ticks (s:regs) t : after s t = compiled_state (run_ticks (compiled_state (compiled_state s (low_io t)) (high_io t)) (middle t)) (finish_io t).
Proof. unfold after,ticks. rewrite run_append. reflexivity. Qed.
Lemma low_carries (s:regs) io w : event s io = Data w -> phase s = Bits.of_nat 3 1 -> let half := compiled_state s io in
 saved_low half = w /\ phase half = Bits.of_nat 3 2 /\ block_index half = block_index s /\ chunk_index half = chunk_index s /\ chain half = chain s /\ left_child half = left_child s.
Proof. intros D P half. destruct (compiled_low _ _ _ D P) as [W Ph]. split;[exact W|]. split;[exact Ph|]. split.
 - exact (f_equal (@Bits.to_N 4) (kept_at_low _ _ block_tree low_index _ _ _ D P)).
 - split;[exact (f_equal (@Bits.to_N 2) (kept_at_low _ _ chunk_tree low_chunk _ _ _ D P))|].
   exact (conj (kept_at_low _ _ cv_tree low_chain _ _ _ D P) (kept_at_low _ _ earlier_tree low_left _ _ _ D P)). Qed.
Theorem ordinary_segment (s:regs) t lo hi : complete_block s t lo hi -> phase s = Bits.of_nat 3 1 -> (block_index s < 15)%N -> let next := after s t in
 chain next = compress_leaf (chunk_index s) (block_index s) (chain s) (vect_app lo hi) /\ block_index next = N.succ (block_index s) /\ phase next = Bits.of_nat 3 1 /\ chunk_index next = chunk_index s /\ left_child next = left_child s.
Proof. intros (L & H & A & Six & F & C) P Bound. cbv zeta. rewrite after_ticks. destruct (low_carries _ _ _ L P) as (W & Ph & I & J & V & Left).
 set (half := compiled_state s (low_io t)) in *. assert (B:(block_index half < 15)%N) by (rewrite I; exact Bound).
 destruct (ordinary_leaf_block _ _ _ _ _ H Ph B A Six F C) as (Q & CV & Next & Ready).
 destruct (carry_ordinary _ _ _ _ _ H Ph B A Six F C) as [K T]. rewrite W,I,J,V in CV. exact (conj CV (conj (eq_trans Next (f_equal N.succ I)) (conj Ready (conj (eq_trans K J) (eq_trans T Left))))). Qed.
Theorem last_segment (s:regs) t lo hi : complete_block s t lo hi -> phase s = Bits.of_nat 3 1 -> block_index s = 15%N -> let next := after s t in
 block_index next = 0%N /\ chunk_transition (chunk_index s) (left_child s) (compress_leaf (chunk_index s) 15 (chain s) (vect_app lo hi)) next.
Proof. intros (L & H & A & Six & F & C) P End. cbv zeta. rewrite after_ticks. destruct (low_carries _ _ _ L P) as (W & Ph & I & J & V & Left).
 pose proof (eq_trans I End) as Last. destruct (chunk_ending_leaf_block _ _ _ _ _ H Ph Last A Six F C) as (_ & B & T).
 rewrite J,Left,Last,V,W in T. exact (conj B T). Qed.
