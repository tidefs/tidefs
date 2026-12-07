(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree PlanPath HashLoadTree LeafTree LeafSeed FoldTree ChunkGuard ChunkTree.
Local Notation run h p path s b old := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path old).
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.xor.
Definition next_chunk (x:bits 2) := Bits.plus x (Bits.of_nat 2 1).
Definition parent_seed := pack_seed blake_iv iv_prefix (Bits.zeroes 32) (Bits.zeroes 32) (Bits.of_N 32 64) (Bits.of_N 32 4).
Lemma leaf_tests s b : fst (run FrameHash.EarlierLeaf earlier_plan (pair_path false) s b None) = ([],pair_guards s b false).
Proof. reflexivity. Qed.
Lemma parent_tests s b : fst (run FrameHash.Message msg_plan (pair_path true) s b None) = ([],pair_guards s b true).
Proof. reflexivity. Qed.
Lemma reset_block s b old : run FrameHash.BlockNo block_plan edge_path s b old = ([],edge_guards s b true,Some (Bits.zeroes 4)).
Proof. reflexivity. Qed.
Lemma even_chunk s b old : run FrameHash.Chunk chunk_plan (pair_path false) s b old = ([],pair_guards s b false,Some (next_chunk s.[Hash FrameHash.Chunk])).
Proof. reflexivity. Qed.
Lemma odd_chunk s b old : run FrameHash.Chunk chunk_plan (pair_path true) s b old = ([],pair_guards s b true,old).
Proof. reflexivity. Qed.
Lemma even_phase s b old : run FrameHash.Phase phase_plan (pair_path false) s b old = ([],pair_guards s b false,Some (Bits.of_nat 3 1)).
Proof. reflexivity. Qed.
Lemma odd_phase s b old : run FrameHash.Phase phase_plan (pair_path true) s b old = ([],pair_guards s b true,old).
Proof. reflexivity. Qed.
Lemma parent_round s b old : run FrameHash.RoundNo round_plan (pair_path true) s b old = ([],pair_guards s b true,Some (Bits.zeroes 3)).
Proof. reflexivity. Qed.
Lemma parent_node s b old : run FrameHash.Node node_plan (pair_path true) s b old = ([],pair_guards s b true,Some (Bits.of_nat 2 1)).
Proof. reflexivity. Qed.
Local Transparent vect_app.

Lemma parent_mix s b old : run FrameHash.MixState mix_plan (pair_path true) s b old = ([],pair_guards s b true,Some parent_seed).
Proof. reflexivity. Qed.
