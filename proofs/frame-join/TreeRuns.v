(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties CompilerCorrectness.LoweringCorrectness.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotRetire SlotStable ReceiptTree ReceiptWrite ReceiptLifetime BeatWrite EventCycle BeatHistory PlanPath HashLoadTree HashLoad HashPair LeafTree LeafSeed LeafStart MessageSchedule RoundCycle RoundHistory FoldTree FoldCycle FoldIndex ChunkTree ChunkSelect ChunkCycle ChunkHistory ParentTree ParentGuard ParentCycle ParentHistory BlockCarry BlockStep ChunkStream.
Local Notation regs := (ContextEnv.(env_t) R).
Local Notation run h p path s b := (@walk unit string reg port reg_equal (lower_R R) (lower_Sigma Sigma) ContextEnv s (Hash h) [1726] p (sample_ctx b) path None).
Definition kind_path parent := finish_path ++ [false;parent].
Definition kind_checks s b parent := finish_checks s b (guard (root_test s) false (guard (parent_test s) parent true)).
Local Opaque Bits.slice beq_dec vect_app Bits.plus.
Lemma subtree_low s b : run FrameHash.LeftTree subtree_plan low_path s b = ([],low_keep_checks s b,None).
Proof. reflexivity. Qed.
Lemma subtree_high s b : run FrameHash.LeftTree subtree_plan load_path s b = ([],load_guards s b,None).
Proof. reflexivity. Qed.
Lemma subtree_leaf s b : run FrameHash.LeftTree subtree_plan (kind_path false) s b = ([],kind_checks s b false,None).
Proof. reflexivity. Qed.
Lemma index_parent s b : run FrameHash.BlockNo block_plan (kind_path true) s b = ([],kind_checks s b true,None).
Proof. reflexivity. Qed.
Lemma leaf_checks (s:ContextEnv.(env_t) (fun r => bits (width r))) b : finish_checks s b true=true -> s.[Hash FrameHash.Node]=Bits.zeroes 2 -> kind_checks s b false=true.
Proof. intros G N. unfold kind_checks,root_test,parent_test. rewrite N. exact G. Qed.
Lemma parent_checks (s:ContextEnv.(env_t) (fun r => bits (width r))) b : finish_checks s b true=true -> s.[Hash FrameHash.Node]=Bits.of_nat 2 1 -> kind_checks s b true=true.
Proof. intros G N. unfold kind_checks,root_test,parent_test. rewrite N. exact G. Qed.
