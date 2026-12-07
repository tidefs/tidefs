(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory HashLoadTree HashCycle HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundWrite RoundCycle RoundHistory MixRound MixStore.
Local Notation regs := (ContextEnv.(env_t) R).
Definition mixing (s:regs) := s.[Hash FrameHash.MixState].
Local Opaque low_advance fire classify projected mix_plan mix_round.
Theorem compiled_mix_step (s:regs) io : phase s = Bits.of_nat 3 3 -> (round_index s < 6)%N ->
 fired s io = true -> uninterrupted s io -> mixing (compiled_state s io) = mix_round (mixing s) (message s).
Proof. intros P B F [Reset A]. pose proof (eq_trans (lower_r_eqn s hphase) P) as H.
 pose proof (f_equal (@Bits.to_N 3) (lower_r_eqn s (Hash FrameHash.RoundNo))) as Idx.
 pose proof (eq_rect _ (fun n => (n<6)%N) B _ (eq_sym Idx)) as Bound.
 destruct (middle_selected (lower_r s) (bus (lower_r s) (lower_sigma io)) H Reset A Bound) as [OK Q].
 refine (eq_trans (on_fire _ _ _ _ mix_tree F) _).
 refine (eq_trans (f_equal (fun v => match v with Some w => w | None => (lower_r s).[Hash FrameHash.MixState] end)
 (mix_selected _ _ OK)) _).
 exact (f_equal2 mix_round (lower_r_eqn s (Hash FrameHash.MixState)) (lower_r_eqn s (Hash FrameHash.Message))). Qed.
Fixpoint rounds_from (z m:bits 512) k := match k with 0 => z | S n => mix_round (rounds_from z m n) (schedule_at m n) end.
Theorem compiled_mix_prefix (s:regs) h : phase s = Bits.of_nat 3 3 -> round_index s = 0%N ->
 clean_span s h -> firings s h <= 6 -> mixing (run_ticks s h) = rounds_from (mixing s) (message s) (firings s h).
Proof. intros P R. induction h as [|io t IH]; [reflexivity|]. intros [Span Clean]. cbn [firings].
 set (a := run_ticks s t) in *. destruct (fired a io) eqn:F; intro Bound.
 - destruct (compiled_schedule_prefix s t P R Span ltac:(lia)) as (_ & Ph & M & N).
   assert (B:(round_index a < 6)%N) by (unfold a; rewrite N; lia).
   refine (eq_trans (compiled_mix_step a io (eq_trans Ph P) B F (Clean eq_refl)) _).
   exact (f_equal2 mix_round (IH Span ltac:(lia)) M).
 - exact (eq_trans (proj1 (no_fire a io FrameHash.MixState F)) (IH Span Bound)). Qed.
Theorem leaf_final_round_state (s:regs) io w h : event s io = Data w -> phase s = Bits.of_nat 3 2 ->
 let start := compiled_state s io in clean_span start h -> firings start h = 6 ->
 mixing (run_ticks start h) = rounds_from (leaf_seed (chunk_index s) (block_index s) (chain s)) (vect_app (saved_low s) w) 6.
Proof. intros D P start C Six. destruct (compiled_leaf_start _ _ _ D P) as (Ph & Msg & _ & Round & Seed).
 pose proof (f_equal (@Bits.to_N 3) Round) as Zero. pose proof (compiled_mix_prefix start h Ph Zero C ltac:(lia)) as V.
 rewrite Six in V. exact (eq_trans V (f_equal2 (fun z m => rounds_from z m 6) Seed Msg)). Qed.
