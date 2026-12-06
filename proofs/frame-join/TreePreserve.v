(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotRetire SlotStable ReceiptTree ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashLoadTree HashLoad HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundCycle RoundHistory FoldTree FoldCycle FoldIndex ChunkTree ChunkSelect ChunkCycle ChunkHistory ParentTree ParentGuard ParentCycle ParentHistory BlockCarry BlockStep ChunkStream TreeRuns InputPausePaths.
Local Notation regs := (ContextEnv.(env_t) R).
Local Opaque low_advance fire classify projected subtree_plan block_plan.
Lemma segment_tree (s:regs) t lo hi : complete_block s t lo hi -> phase s = Bits.of_nat 3 1 -> left_tree (after s t) = left_tree s.
Proof. intros (Before & L & Between & H & A & Six & F & Clean) P.
 destruct (input_carries s t _ P Before L Between) as (_ & Two & _ & _ & _ & _ & Tree).
 destruct (compiled_leaf_start _ _ _ H Two) as (Ph & _ & Node & R & _). pose proof (f_equal (@Bits.to_N 3) R) as Zero.
 destruct (at_seventh _ _ Ph Zero A Six) as (_ & P' & I & N & _). destruct (finish_tick _ _ F P' I Clean) as [G _].
 set (half := high_ready s t) in *. set (start := compiled_state half (high_io t)) in *. set (last := run_ticks start (middle t)) in *.
 set (r := lower_r last) in *. set (b := bus r (lower_sigma (finish_io t))) in *.
 pose proof (eq_trans (lower_r_eqn last (Hash FrameHash.Node)) (eq_trans N Node)) as Leaf.
 pose proof (leaf_checks r b G Leaf) as OK.
 rewrite after_ticks. refine (eq_trans (commit_none last (finish_io t) F _ _ subtree_tree (edge_write _ _ _ _ _ _ _ (subtree_leaf r b) OK)) _).
 refine (eq_trans (kept_until_last _ _ subtree_tree subtree_kept start (middle t) Ph Zero A ltac:(lia)) _).
 exact (eq_trans (kept_at_load _ _ subtree_tree subtree_high half _ _ H Two) Tree). Qed.
Lemma parent_index (s:regs) h finish : phase s = Bits.of_nat 3 3 -> round_index s = 0%N -> node_id s = Bits.of_nat 2 1 -> clean_span s h -> firings s h = 6 ->
 let last := run_ticks s h in fired last finish = true -> uninterrupted last finish -> block_index (compiled_state last finish) = block_index s.
Proof. intros P R Node A Six last F Clean. destruct (at_seventh _ _ P R A Six) as (_ & Ph & I & N & _).
 destruct (finish_tick _ _ F Ph I Clean) as [G _]. set (r := lower_r last) in *. set (b := bus r (lower_sigma finish)) in *.
 pose proof (eq_trans (lower_r_eqn last (Hash FrameHash.Node)) (eq_trans N Node)) as K.
 pose proof (parent_checks r b G K) as OK.
 refine (eq_trans (f_equal (@Bits.to_N 4) (commit_none last finish F _ _ block_tree (edge_write _ _ _ _ _ _ _ (index_parent r b) OK))) _).
 exact (proj2 (keep_span s h P R A ltac:(lia))). Qed.
Lemma chunk_tree_held ps : forall (s:regs), phase s = Bits.of_nat 3 1 -> accepted s ps -> (block_index s + N.of_nat (List.length ps) <= 16)%N ->
 left_tree (run_ticks s (stream_ticks ps)) = left_tree s.
Proof. induction ps as [|p ps IH]; intros s Ph A B;[reflexivity|]. destruct A as [V Rest].
 pose proof (segment_tree s (timing p) _ _ V Ph) as Hold. cbn [stream_ticks]. rewrite run_append. fold (after s (timing p)).
 destruct ps as [|q ps];[exact Hold|]. cbn [List.length] in B. destruct (ordinary_segment s (timing p) _ _ V Ph ltac:(lia)) as (_ & Idx & P & _).
 refine (eq_trans (IH _ P Rest _) Hold). rewrite Idx. cbn [List.length]. lia. Qed.
