(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashLoadTree HashCycle HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundCycle MixCycle MixPath FoldValue FoldTree FoldCycle ChunkTree ChunkSelect ChunkCycle ParentTree ParentGuard ParentRuns ParentData.
Local Notation regs := (ContextEnv.(env_t) R).
Definition left_tree (s:regs) := s.[Hash FrameHash.LeftTree].
Definition parent_transition (i:N) (left out:bits 256) (next:regs) :=
 if N.eqb i 3 then message next = vect_app left out /\ mixing next = root_seed /\ node_id next = Bits.of_nat 2 2 /\ round_index next = 0%N /\ phase next = Bits.of_nat 3 3
 else left_tree next = out /\ chunk_index next = 2%N /\ phase next = Bits.of_nat 3 1.
Lemma last_pair_index (v:bits 2) : eq_word v (Bits.of_nat 2 3) = N.eqb (Bits.to_N v) 3.
Proof. destruct v as [a [b []]]. destruct a,b; reflexivity. Qed.
Local Opaque low_advance fire classify projected walk follow root_term cv_term subtree_plan msg_plan phase_plan mix_plan round_plan node_plan cv_plan chunk_plan seventh vect_app root_seed.
Section Finish.
Context (s:regs) (io:responder) (F:fired s io = true).
Let r := lower_r s.
Let b := bus r (lower_sigma io).
Lemma finish_tick : phase s = Bits.of_nat 3 3 -> round_index s = 6%N -> uninterrupted s io -> finish_checks r b true = true /\ event s io = Quiet.
Proof. intros P Six [Reset Abort]. destruct (finish_control r b (eq_trans (lower_r_eqn s hphase) P) Reset Abort
 (eq_trans (f_equal (@Bits.to_N 3) (lower_r_eqn s (Hash FrameHash.RoundNo))) Six)) as [G Q]. exact (conj G (eq_trans (fired_event_value _ _ F) Q)). Qed.
Theorem compiled_parent_finish : phase s = Bits.of_nat 3 3 -> round_index s = 6%N -> node_id s = Bits.of_nat 2 1 -> uninterrupted s io ->
 event s io = Quiet /\ parent_transition (chunk_index s) (left_tree s) (seventh (mixing s) (message s)) (compiled_state s io).
Proof. intros P Six Node Clean. destruct (finish_tick P Six Clean) as [G Q]. split;[exact Q|].
 pose proof (f_equal (@Bits.to_N 2) (lower_r_eqn s (Hash FrameHash.Chunk))) as Idx.
 pose proof (eq_trans (last_pair_index r.[Hash FrameHash.Chunk]) (f_equal (fun i => N.eqb i 3) Idx)) as Pair.
 pose proof (f_equal2 seventh (lower_r_eqn s (Hash FrameHash.MixState)) (lower_r_eqn s (Hash FrameHash.Message))) as Out.
 unfold parent_transition. destruct (N.eqb (chunk_index s) 3) eqn:Side; pose proof (subtree_control r b _ G (eq_trans (lower_r_eqn s (Hash FrameHash.Node)) Node) (eq_trans Pair Side)) as OK.
 - split; [|split;[|split;[|split]]].
   + refine (eq_trans (commit_some s io F _ _ _ msg_tree _) (f_equal2 (@vect_app bool 256 256) (lower_r_eqn s (Hash FrameHash.LeftTree)) Out)).
     exact (eq_trans (saved_on_path _ _ _ _ _ _ _ root_message_source (subtree_merge_tests r b) OK) (root_message_value r b)).
   + exact (commit_some s io F _ _ _ mix_tree (edge_write _ _ _ _ _ _ _ (root_mix _ _ None) OK)).
   + exact (commit_some s io F _ _ _ node_tree (edge_write _ _ _ _ _ _ _ (root_node _ _ None) OK)).
   + exact (f_equal (@Bits.to_N 3) (commit_some s io F _ _ _ round_tree (edge_write _ _ _ _ _ _ _ (root_round _ _ None) OK))).
   + exact (eq_trans (commit_none s io F _ _ phase_tree (edge_write _ _ _ _ _ _ _ (root_phase _ _ None) OK)) P).
 - split; [|split].
   + refine (eq_trans (commit_some s io F _ _ _ subtree_tree _) Out).
     exact (eq_trans (saved_on_path _ _ _ _ _ _ _ first_pair_source (subtree_store_tests r b) OK) (fold_value r b)).
   + exact (f_equal (@Bits.to_N 2) (commit_some s io F _ _ _ chunk_tree (edge_write _ _ _ _ _ _ _ (resume_chunk _ _ None) OK))).
   + exact (commit_some s io F _ _ _ phase_tree (edge_write _ _ _ _ _ _ _ (resume_phase _ _ None) OK)). Qed.
Theorem compiled_root_finish : phase s = Bits.of_nat 3 3 -> round_index s = 6%N -> node_id s = Bits.of_nat 2 2 -> uninterrupted s io ->
 let next := compiled_state s io in event s io = Quiet /\ chain next = seventh (mixing s) (message s) /\ phase next = Bits.of_nat 3 4.
Proof. intros P Six Node Clean next. destruct (finish_tick P Six Clean) as [G Q]. pose proof (root_control r b G (eq_trans (lower_r_eqn s (Hash FrameHash.Node)) Node)) as OK.
 split;[exact Q|]. split.
 - refine (eq_trans (commit_some s io F _ _ _ cv_tree _) (f_equal2 seventh (lower_r_eqn s (Hash FrameHash.MixState)) (lower_r_eqn s (Hash FrameHash.Message)))).
   exact (eq_trans (saved_on_path _ _ _ _ _ _ _ digest_source (root_cv_tests r b) OK) (fold_value r b)).
 - exact (commit_some s io F _ _ _ phase_tree (edge_write _ _ _ _ _ _ _ (result_phase _ _ None) OK)). Qed.
End Finish.
