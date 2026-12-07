(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort SlotIdentity MixRound MixSite MixValue MixPath MixStore.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Notation act := (LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma)).
(* BLAKE3's first eight output words: XOR word i with word i+8. The
   low half is the earlier eight words in the little-endian state. *)
Definition fold_cv (v:bits 512) : bits 256 := Bits.xor (Bits.slice 0 256 v) (Bits.slice 256 256 v).
Definition seventh (z m:bits 512) := fold_cv (mix_round z m).
Definition s_var {sg} : act (512::sg) 512 := LoweredSyntax.Var "s" (MemberHd 512 _).
Definition xor_halves {sg} : act (512::sg) 256 := LoweredSyntax.Binop (PrimTyped.Xor 256)
 (LoweredSyntax.Unop (PrimTyped.Slice 512 0 256) s_var) (LoweredSyntax.Unop (PrimTyped.Slice 512 256 256) s_var).
Definition cv_term : term 256 := Term (Push (Push site_scope site_body) xor_halves) (LoweredSyntax.Var "cv" (MemberHd 256 _)).
Lemma fold_binding {sg} (s:state) b (g:prefix sg) (a:act sg 512) :
 value (Hash FrameHash.CV) s b None (Some (Term (Push (Push g a) xor_halves) (LoweredSyntax.Var "cv" (MemberHd 256 _)))) =
 Some (fold_cv (obs s a (restore s b g))).
Proof. reflexivity. Qed.
Local Opaque site_body site_scope outer_scope obs restore mix_round fold_cv.
Lemma fold_value (s:state) b : value (Hash FrameHash.CV) s b None (Some cv_term) = Some (seventh s.[Hash FrameHash.MixState] s.[Hash FrameHash.Message]).
Proof. refine (eq_trans (fold_binding s b site_scope site_body) _). apply (f_equal (fun v => Some (fold_cv v))).
 refine (eq_trans (f_equal (obs s site_body) (bound_message s b)) _). exact (site_value s _ (restore s b outer_scope)). Qed.
