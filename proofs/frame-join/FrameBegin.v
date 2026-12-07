(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotRetire SlotStable ReceiptTree ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashBus HashLoadTree HashLoad HashPair LeafStart RoundCycle FoldTree ChunkTree ChunkSelect ChunkCycle.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation run h p path s b := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path None).
Definition begin_path := [false;false;true;true].
Definition begin_checks (s:state) b := let h:=hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) true (guard (valid 258 h) true true)) && true) && true) && true).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma begin_phase s b : run FrameHash.Phase phase_plan begin_path s b = ([],begin_checks s b,Some (Bits.of_nat 3 1)).
Proof. reflexivity. Qed.
Lemma begin_index s b : run FrameHash.BlockNo block_plan begin_path s b = ([],begin_checks s b,Some (Bits.zeroes 4)).
Proof. reflexivity. Qed.
Lemma begin_chunk s b : run FrameHash.Chunk chunk_plan begin_path s b = ([],begin_checks s b,Some (Bits.zeroes 2)).
Proof. reflexivity. Qed.
Lemma begin_control (s:state) b : classify s b = StartFrame -> invalid_start b = false -> begin_checks s b=true.
Proof. unfold classify. destruct (valid 259 b) eqn:R, (addressed_abort s b) eqn:Abort; try discriminate.
 destruct (open_slot s && valid 258 b) eqn:Start; [|destruct ((beat_ready s && valid 257 b) && negb (wrong_beat s b));discriminate]. intros _ Good.
 pose proof Start as S. apply Bool.andb_true_iff in S as [Open _]. unfold open_slot in Open. apply Bool.andb_true_iff in Open as [_ Eq].
 apply beq_dec_iff in Eq. assert (P0:phase_is s 0=true) by (unfold phase_is; rewrite Eq; reflexivity).
 assert (Idle:beat_ready s=false) by (unfold beat_ready,phase_is; rewrite Eq; destruct (stopped s); reflexivity).
 destruct (hash_fields (Bits.slice 0 256 b) (stop_hash s b) (starting s b) (issued s b)) as (Stop & Go & _).
 change (valid 259 (hash_input s b)=stop_hash s b) in Stop. change (valid 258 (hash_input s b)=starting s b) in Go.
 unfold begin_checks. rewrite R,P0,Stop,Go. unfold stop_hash,starting,issued. now rewrite Start,Abort,Good,Idle. Qed.
Definition valid_command (s:regs) io := invalid_start (bus (lower_r s) (lower_sigma io))=false.
Local Opaque low_advance fire classify projected phase_plan block_plan chunk_plan.
Theorem compiled_frame_begin (s:regs) io : event s io=StartFrame -> valid_command s io -> let fresh:=compiled_state s io in phase fresh=Bits.of_nat 3 1 /\ block_index fresh=0%N /\ chunk_index fresh=0%N.
Proof. intros E V fresh. destruct (fired s io) eqn:F;[|pose proof (proj2 (no_fire s io FrameHash.Phase F)) as Q;congruence].
 pose proof (begin_control _ _ (eq_trans (eq_sym (fired_event_value _ _ F)) E) V) as OK. split.
 - exact (commit_some s io F _ _ _ phase_tree (edge_write _ _ _ _ _ _ _ (begin_phase _ _) OK)).
 - split;[exact (f_equal (@Bits.to_N 4) (commit_some s io F _ _ _ block_tree (edge_write _ _ _ _ _ _ _ (begin_index _ _) OK)))|
 exact (f_equal (@Bits.to_N 2) (commit_some s io F _ _ _ chunk_tree (edge_write _ _ _ _ _ _ _ (begin_chunk _ _) OK)))]. Qed.
