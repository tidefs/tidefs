(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties TypeInference Desugaring.
Require Import FrameHash ReadPort MixRound.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Definition quarter_sig : tsig string := [("a",bits_t 32);("b",bits_t 32);("c",bits_t 32);("d",bits_t 32);("x",bits_t 32);("y",bits_t 32)].
Definition quarter_check := tc_action R Sigma tt quarter_sig (bits_t 128)
 (desugar_action tt (g (UVar "a") (UVar "b") (UVar "c") (UVar "d") (UVar "x") (UVar "y"))).
Definition quarter_action := Eval vm_compute in (lower_action (extract_success quarter_check (eq_refl true <: is_success quarter_check = true))).
Definition six_words (a b c d x y:u32) : lcontext [32;32;32;32;32;32] := CtxCons _ a (CtxCons _ b (CtxCons _ c (CtxCons _ d (CtxCons _ x (CtxCons _ y CtxEmpty))))).
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.xor.
Lemma g_refines (s:state) a b c d x y : obs s quarter_action (six_words a b c d x y) = quarter a b c d x y.
Proof. reflexivity. Qed.
