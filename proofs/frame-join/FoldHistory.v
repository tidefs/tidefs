(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering.
Require Import FrameVerify SlotRetire ReceiptLifetime BeatWrite EventCycle BeatHistory HashPair LeafSeed LeafStart MessageSchedule RoundCycle RoundHistory MixRound MixCycle FoldValue FoldCycle FoldIndex.
Local Notation regs := (ContextEnv.(env_t) R).
Definition compress_leaf c i cv m := fold_cv (rounds_from (leaf_seed c i cv) m 7).
Local Opaque mix_round schedule_at fold_cv leaf_seed.
(* Start at the accepted high word, not at an assumed last-round state.
   Block 15 ends a chunk and may start a parent: it deliberately has no
   ordinary-block CV/phase postcondition. *)
Theorem ordinary_leaf_block (s:regs) io w h finish : event s io = Data w -> phase s = Bits.of_nat 3 2 ->
 (block_index s < 15)%N -> let start := compiled_state s io in clean_span start h -> firings start h = 6 ->
 let last := run_ticks start h in fired last finish = true -> uninterrupted last finish -> let next := compiled_state last finish in
 quiet_span start (finish::h) /\ chain next = compress_leaf (chunk_index s) (block_index s) (chain s) (vect_app (saved_low s) w) /\
 block_index next = N.succ (block_index s) /\ phase next = Bits.of_nat 3 1.
Proof. intros D P Bound start Span Six last F Clean next.
 destruct (compiled_leaf_start _ _ _ D P) as (Ph & Msg & Node & R & Seed). pose proof (f_equal (@Bits.to_N 3) R) as Zero.
 destruct (keep_span start h Ph Zero Span ltac:(lia)) as [N I]. pose proof (eq_trans I (high_index _ _ _ D P)) as Index.
 destruct (compiled_schedule_prefix start h Ph Zero Span ltac:(lia)) as (Q & Phase & Words & Last). rewrite Six in Words,Last.
 pose proof (leaf_final_round_state _ _ _ _ D P Span Six) as Mixed.
 destruct (compiled_body_finish last finish (eq_trans Phase Ph) Last (eq_trans N Node)
    (eq_rect _ (fun n => (n<15)%N) Bound _ (eq_sym Index)) F Clean) as (E & CV & Next & Ready).
 split; [exact (conj Q E)|]. split.
 - refine (eq_trans CV _). exact (f_equal2 seventh Mixed (eq_trans Words (f_equal (fun m => schedule_at m 6) Msg))).
 - exact (conj (eq_trans Next (f_equal N.succ Index)) Ready). Qed.
