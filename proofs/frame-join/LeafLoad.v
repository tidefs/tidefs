(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree BeatWrite PlanPath HashBus HashLoadTree HashLoad LeafTree LeafSeed.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Definition high_path := [false;false;false;false;true;true].
Definition slot_seed (s:state) := wired_seed s.[Hash FrameHash.Chunk] s.[Hash FrameHash.BlockNo] s.[Hash FrameHash.CV].
Lemma high_checked (s:state) b w : classify s b = Data w -> s.[hphase] = Bits.of_nat 3 2 -> high_checks s b = true.
Proof. intros D P. destruct (data_bus _ _ _ D) as (R & Stop & A & _). destruct (phase_tests2 _ P) as (P0 & P1 & P2).
 unfold high_checks. now rewrite R,Stop,P0,P1,P2,A. Qed.
Lemma mix_run (s:state) b old : @walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s
 (Hash FrameHash.MixState) [1726] mix_plan (sample_ctx b) high_path old = ([],high_checks s b,Some (slot_seed s)).
Proof. reflexivity. Qed.
Lemma node_run (s:state) b old : @walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s
 (Hash FrameHash.Node) [1726] node_plan (sample_ctx b) high_path old = ([],high_checks s b,Some (Bits.zeroes 2)).
Proof. reflexivity. Qed.
Lemma round_run (s:state) b old : @walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s
 (Hash FrameHash.RoundNo) [1726] round_plan (sample_ctx b) high_path old = ([],high_checks s b,Some (Bits.zeroes 3)).
Proof. reflexivity. Qed.
Lemma write_on_high (s:state) b w h pl old v : classify s b = Data w -> s.[hphase] = Bits.of_nat 3 2 ->
 @walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] pl (sample_ctx b) high_path old = ([],high_checks s b,Some v) ->
 projected h s b pl old = Some v.
Proof. intros D P Run. apply (walk_sound (D:=reg_equal) s (Hash h) pl (sample_ctx b) high_path old []).
 exact (eq_trans Run (f_equal (fun ok => ((@nil bool),ok,Some v)) (high_checked _ _ _ D P))). Qed.
