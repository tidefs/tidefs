(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory HashLoadTree HashCycle HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundCycle MixCycle FoldValue FoldTree FoldCycle ChunkTree ChunkGuard ChunkRuns ChunkSelect.
Local Notation regs := (ContextEnv.(env_t) R).
Definition left_child (s:regs) := s.[Hash FrameHash.EarlierLeaf].
(* The odd branch stays in compression. Its 64-byte message puts the saved
   child first; the flag is PARENT, not ROOT or CHUNK_END. *)
Definition chunk_transition (i:N) (left out:bits 256) (next:regs) :=
 if N.odd i then message next = vect_app left out /\ mixing next = parent_seed /\ node_id next = Bits.of_nat 2 1 /\
 round_index next = 0%N /\ phase next = Bits.of_nat 3 3 /\ chunk_index next = i
 else left_child next = out /\ chunk_index next = N.succ i /\ phase next = Bits.of_nat 3 1.
Lemma odd_index (v:bits 2) : valid 0 v = N.odd (Bits.to_N v).
Proof. destruct v as [a [b []]]. destruct a,b; reflexivity. Qed.
Lemma even_successor (v:bits 2) : N.odd (Bits.to_N v) = false -> Bits.to_N (next_chunk v) = N.succ (Bits.to_N v).
Proof. destruct v as [a [b []]]. destruct a,b; vm_compute; intuition discriminate. Qed.
Local Opaque low_advance fire classify projected msg_plan earlier_plan mix_plan phase_plan block_plan node_plan round_plan chunk_plan seventh parent_seed vect_app.
Section Commit.
Context (s:regs) (io:responder) (F:fired s io = true).
Let r := lower_r s.
Let b := bus r (lower_sigma io).
Lemma commit_some h p v : hash_plan_of h _ _ low_advance = p -> projected h r b p None = Some v -> (compiled_state s io).[Hash h] = v.
Proof. intros Tree W. refine (eq_trans (on_fire _ _ _ _ Tree F) _).
 exact (f_equal (fun x => match x with Some w => w | None => r.[Hash h] end) W). Qed.
Lemma commit_none h p : hash_plan_of h _ _ low_advance = p -> projected h r b p None = None -> (compiled_state s io).[Hash h] = s.[Hash h].
Proof. intros Tree W. refine (eq_trans (on_fire _ _ _ _ Tree F) _).
 refine (eq_trans (f_equal (fun x => match x with Some w => w | None => r.[Hash h] end) W) _). exact (lower_r_eqn s (Hash h)). Qed.
Theorem compiled_chunk_finish : phase s = Bits.of_nat 3 3 -> round_index s = 6%N -> node_id s = Bits.zeroes 2 ->
 block_index s = 15%N -> uninterrupted s io -> let next := compiled_state s io in event s io = Quiet /\ block_index next = 0%N /\
 chunk_transition (chunk_index s) (left_child s) (seventh (mixing s) (message s)) next.
Proof. intros P Six Node Block [Reset A] next.
 destruct (edge_control r b (eq_trans (lower_r_eqn s hphase) P) Reset A
  (eq_trans (f_equal (@Bits.to_N 3) (lower_r_eqn s (Hash FrameHash.RoundNo))) Six) (eq_trans (lower_r_eqn s (Hash FrameHash.Node)) Node)
  (eq_trans (f_equal (@Bits.to_N 4) (lower_r_eqn s (Hash FrameHash.BlockNo))) Block)) as (Edge & Pair & Q).
 pose proof (f_equal (@Bits.to_N 2) (lower_r_eqn s (Hash FrameHash.Chunk))) as Idx.
 pose proof (eq_trans (odd_index r.[Hash FrameHash.Chunk]) (f_equal N.odd Idx)) as Odd.
 pose proof (f_equal2 seventh (lower_r_eqn s (Hash FrameHash.MixState)) (lower_r_eqn s (Hash FrameHash.Message))) as Out.
 split; [exact (eq_trans (fired_event_value _ _ F) Q)|]. split.
 - exact (f_equal (@Bits.to_N 4) (commit_some _ _ _ block_tree (edge_write _ _ _ _ _ _ _ (reset_block _ _ None) Edge))).
 - unfold chunk_transition. destruct (N.odd (chunk_index s)) eqn:Side; specialize (Pair _ (eq_trans Odd Side)).
   + split; [|split;[|split;[|split;[|split]]]].
     * exact (eq_trans (commit_some _ _ _ msg_tree (loaded_children _ _ Pair)) (f_equal2 (@vect_app bool 256 256) (lower_r_eqn s (Hash FrameHash.EarlierLeaf)) Out)).
     * exact (commit_some _ _ _ mix_tree (edge_write _ _ _ _ _ _ _ (parent_mix _ _ None) Pair)).
     * exact (commit_some _ _ _ node_tree (edge_write _ _ _ _ _ _ _ (parent_node _ _ None) Pair)).
     * exact (f_equal (@Bits.to_N 3) (commit_some _ _ _ round_tree (edge_write _ _ _ _ _ _ _ (parent_round _ _ None) Pair))).
     * exact (eq_trans (commit_none _ _ phase_tree (edge_write _ _ _ _ _ _ _ (odd_phase _ _ None) Pair)) P).
     * exact (f_equal (@Bits.to_N 2) (commit_none _ _ chunk_tree (edge_write _ _ _ _ _ _ _ (odd_chunk _ _ None) Pair))).
   + split; [exact (eq_trans (commit_some _ _ _ earlier_tree (saved_left _ _ Pair)) Out)|]. split.
     * refine (eq_trans (f_equal (@Bits.to_N 2) (commit_some _ _ _ chunk_tree (edge_write _ _ _ _ _ _ _ (even_chunk _ _ None) Pair))) _).
       exact (eq_trans (even_successor _ (eq_trans (f_equal N.odd Idx) Side)) (f_equal N.succ Idx)).
     * exact (commit_some _ _ _ phase_tree (edge_write _ _ _ _ _ _ _ (even_phase _ _ None) Pair)). Qed.
End Commit.
