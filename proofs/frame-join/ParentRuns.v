(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree PlanPath HashLoadTree LeafTree LeafSeed FoldTree ChunkTree ParentGuard ParentTree.
Local Notation run h p path s b old := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path old).
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.xor.
Definition root_seed := pack_seed blake_iv iv_prefix (Bits.zeroes 32) (Bits.zeroes 32) (Bits.of_N 32 64) (Bits.of_N 32 12).
Lemma subtree_store_tests s b : fst (run FrameHash.LeftTree subtree_plan (subtree_path false) s b None) = ([],subtree_checks s b false).
Proof. reflexivity. Qed.
Lemma subtree_merge_tests s b : fst (run FrameHash.Message msg_plan (subtree_path true) s b None) = ([],subtree_checks s b true).
Proof. reflexivity. Qed.
Lemma root_cv_tests s b : fst (run FrameHash.CV cv_plan root_path s b None) = ([],root_checks s b).
Proof. reflexivity. Qed.
Lemma resume_chunk s b old : run FrameHash.Chunk chunk_plan (subtree_path false) s b old = ([],subtree_checks s b false,Some (Bits.of_nat 2 2)).
Proof. reflexivity. Qed.
Lemma resume_phase s b old : run FrameHash.Phase phase_plan (subtree_path false) s b old = ([],subtree_checks s b false,Some (Bits.of_nat 3 1)).
Proof. reflexivity. Qed.
Lemma root_round s b old : run FrameHash.RoundNo round_plan (subtree_path true) s b old = ([],subtree_checks s b true,Some (Bits.zeroes 3)).
Proof. reflexivity. Qed.
Lemma root_node s b old : run FrameHash.Node node_plan (subtree_path true) s b old = ([],subtree_checks s b true,Some (Bits.of_nat 2 2)).
Proof. reflexivity. Qed.
Lemma root_phase s b old : run FrameHash.Phase phase_plan (subtree_path true) s b old = ([],subtree_checks s b true,old).
Proof. reflexivity. Qed.
Lemma result_phase s b old : run FrameHash.Phase phase_plan root_path s b old = ([],root_checks s b,Some (Bits.of_nat 3 4)).
Proof. reflexivity. Qed.
Local Transparent vect_app.
Lemma root_mix s b old : run FrameHash.MixState mix_plan (subtree_path true) s b old = ([],subtree_checks s b true,Some root_seed).
Proof. reflexivity. Qed.
