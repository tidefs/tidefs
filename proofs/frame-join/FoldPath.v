(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree ReceiptWrite BeatWrite PlanPath HashBus HashLoadTree HashLoad LeafTree RoundWrite MixPath MixSite FoldValue FoldTree.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation dst := (Hash FrameHash.CV).
Definition body_path := [false;false;false;false;false;true;true;false;false;true].
Definition body_guards (s:state) b := let h := hash_input s b in
 guard (valid 259 b) false (((guard (valid 259 h) false (guard (phase_is s 0) false
  (guard (phase_is s 1) false (guard (phase_is s 2) false (guard (phase_is s 3) true
  (guard (last_round s) true (guard (eq_word s.[Hash FrameHash.Node] (Bits.of_nat 2 2)) false
   (guard (eq_word s.[Hash FrameHash.Node] (Bits.of_nat 2 1)) false
    (guard (mismatch s.[Hash FrameHash.BlockNo] (Bits.of_nat 4 15)) true true)))))))) && true) && true) && true).
Lemma body_source : follow dst cv_plan Sample body_path None = ([],Some cv_term).
Proof. vm_compute; reflexivity. Qed.
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.xor.
Lemma body_tests (s:state) b old : fst (walk (D:=reg_equal) s dst cv_plan (sample_ctx b) body_path old) = ([],body_guards s b).
Proof. reflexivity. Qed.
