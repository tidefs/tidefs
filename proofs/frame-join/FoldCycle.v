(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify SlotPort SlotIdentity SlotCycle SlotHold SlotRetire SlotStable ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory HashLoadTree HashCycle HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundWrite RoundCycle MixRound MixCycle FoldValue FoldTree FoldPath FoldWrite.
Local Notation regs := (ContextEnv.(env_t) R).
Definition node_id (s:regs) := s.[Hash FrameHash.Node].
Local Opaque low_advance fire classify projected cv_plan block_plan phase_plan seventh.
Theorem compiled_body_finish (s:regs) io : phase s = Bits.of_nat 3 3 -> round_index s = 6%N -> node_id s = Bits.zeroes 2 ->
 (block_index s < 15)%N -> fired s io = true -> uninterrupted s io -> let next := compiled_state s io in
 event s io = Quiet /\ chain next = seventh (mixing s) (message s) /\ block_index next = N.succ (block_index s) /\ phase next = Bits.of_nat 3 1.
Proof. intros P Six Node B F [Reset A] next. pose proof (eq_trans (lower_r_eqn s hphase) P) as H.
 pose proof (f_equal (@Bits.to_N 4) (lower_r_eqn s (Hash FrameHash.BlockNo))) as Idx.
 pose proof (eq_rect _ (fun n => (n<15)%N) B _ (eq_sym Idx)) as Bound.
 destruct (body_control _ _ H Reset A (eq_trans (f_equal (@Bits.to_N 3) (lower_r_eqn s (Hash FrameHash.RoundNo))) Six)
 (eq_trans (lower_r_eqn s (Hash FrameHash.Node)) Node) Bound) as [OK Q].
 split; [exact (eq_trans (fired_event_value _ _ F) Q)|]. split.
 - refine (eq_trans (on_fire _ _ _ _ cv_tree F) _).
   refine (eq_trans (f_equal (fun v => match v with Some w => w | None => (lower_r s).[Hash FrameHash.CV] end) (cv_selected _ _ OK)) _).
   exact (f_equal2 seventh (lower_r_eqn s (Hash FrameHash.MixState)) (lower_r_eqn s (Hash FrameHash.Message))).
 - split.
   + refine (eq_trans (f_equal (@Bits.to_N 4) (on_fire _ _ _ _ block_tree F)) _).
     refine (eq_trans (f_equal (fun v => @Bits.to_N 4 (match v with Some w => w | None => (lower_r s).[Hash FrameHash.BlockNo] end))
       (body_write _ _ _ _ _ _ (body_block_run _ _ None) OK)) _).
     exact (eq_trans (proj2 (ordinary_block _ Bound)) (f_equal N.succ Idx)).
   + refine (eq_trans (on_fire _ _ _ _ phase_tree F) _).
     exact (f_equal (fun v => match v with Some w => w | None => (lower_r s).[hphase] end)
        (body_write _ _ _ _ _ _ (body_phase_run _ _ None) OK)). Qed.
