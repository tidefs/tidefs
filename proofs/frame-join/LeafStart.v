(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptLifetime BeatWrite EventCycle BeatHistory HashLoadTree HashLoad HashCycle HashPair LeafTree LeafSeed LeafLoad.
Local Notation regs := (ContextEnv.(env_t) R).
Definition chunk_index (s:regs) := Bits.to_N s.[Hash FrameHash.Chunk].
Definition block_index (s:regs) := Bits.to_N s.[Hash FrameHash.BlockNo].
Definition chain (s:regs) := s.[Hash FrameHash.CV].
Lemma seed_transport x x' y y' v v' : x=x' -> y=y' -> v=v' ->
 leaf_seed (@Bits.to_N 2 x) (@Bits.to_N 4 y) v = leaf_seed (Bits.to_N x') (Bits.to_N y') v'.
Proof. now intros -> -> ->. Qed.
Lemma seed_at (s:regs) : slot_seed (lower_r s) = leaf_seed (chunk_index s) (block_index s) (chain s).
Proof. refine (eq_trans (leaf_wiring _ _ _) _).
 exact (seed_transport _ _ _ _ _ _ (lower_r_eqn s (Hash FrameHash.Chunk)) (lower_r_eqn s (Hash FrameHash.BlockNo)) (lower_r_eqn s (Hash FrameHash.CV))). Qed.
(* One accepted high word starts a leaf, independently of the old round,
   node, scratch registers, and port behavior on earlier/later ticks. *)
Local Opaque low_advance fire classify projected mix_plan round_plan node_plan.
Theorem compiled_leaf_start (s:regs) io w : event s io = Data w -> phase s = Bits.of_nat 3 2 -> let next := compiled_state s io in
 phase next = Bits.of_nat 3 3 /\ message next = vect_app (saved_low s) w /\ next.[Hash FrameHash.Node] = Bits.zeroes 2 /\
 next.[Hash FrameHash.RoundNo] = Bits.zeroes 3 /\ next.[Hash FrameHash.MixState] = leaf_seed (chunk_index s) (block_index s) (chain s).
Proof. intros D P next. destruct (compiled_high _ _ _ D P) as [Msg Phase]. split; [exact Phase|]. split; [exact Msg|].
 pose proof (eq_trans (lower_r_eqn s hphase) P) as H. split.
 - apply (data_commit _ _ _ _ _ _ node_tree D). intros b C. exact (write_on_high _ _ _ _ _ _ _ C H (node_run _ _ _)).
 - split.
   + apply (data_commit _ _ _ _ _ _ round_tree D). intros b C. exact (write_on_high _ _ _ _ _ _ _ C H (round_run _ _ _)).
   + refine (eq_trans _ (seed_at s)). apply (data_commit _ _ _ _ _ _ mix_tree D). intros b C.
     exact (write_on_high _ _ _ _ _ _ _ C H (mix_run _ _ _)).
Qed.
