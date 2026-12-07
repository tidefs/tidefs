(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Koika Require Import CircuitSemantics LoweredSemantics Lowering PrimitiveProperties.
Require Import FrameVerify ReadPort WriteProjection SlotPort SlotIdentity SlotCycle SlotStable ReceiptTree PlanPath HashLoadTree LeafTree RoundWrite MixRound MixSite MixValue MixPath.
Local Notation state := (ContextEnv.(env_t) (fun r => bits (width r))).
Local Opaque Bits.slice beq_dec vect_app Bits.plus Bits.xor.
Local Notation dst := (Hash FrameHash.MixState).
Definition result_term : term 512 := Term (Push site_scope site_body) (LoweredSyntax.Var "s" (MemberHd 512 _)).
Lemma mix_source : follow dst mix_plan Sample middle_path None = ([],Some result_term).
Proof. vm_compute; reflexivity. Qed.
Lemma mix_guards (s:state) b old : fst (walk (D:=reg_equal) s dst mix_plan (sample_ctx b) middle_path old) = ([],middle_checks s b).
Proof. reflexivity. Qed.
(* Read the result through its lexical binding before substituting the message.
   Keeping this boundary opaque avoids inlining all eight G operations. *)
Lemma top_term {sig} (s:state) b (g:prefix sig) (a:LoweredSyntax.action unit string (lower_R R) (lower_Sigma Sigma) sig 512) :
 value dst s b None (Some (Term (Push g a) (LoweredSyntax.Var "s" (MemberHd 512 _)))) = Some (obs s a (restore s b g)).
Proof. reflexivity. Qed.
Definition outer_sig := List.tl site_sig.
Definition outer_scope : prefix outer_sig.
Proof. let e := eval unfold site_scope in site_scope in lazymatch e with Push ?g _ => exact g end. Defined.
Lemma message_scope : site_scope = Push outer_scope (LoweredSyntax.Read P0 (Hash FrameHash.Message)).
Proof. reflexivity. Qed.
Lemma read_message (s:state) b {sg} (g:prefix sg) : restore s b (Push g (LoweredSyntax.Read P0 (Hash FrameHash.Message))) =
 @CtxCons nat Bits.bits _ 512 s.[Hash FrameHash.Message] (restore s b g).
Proof. reflexivity. Qed.
Local Opaque site_body site_scope outer_scope obs mix_round restore.
Lemma bound_message (s:state) b : restore s b site_scope = @CtxCons nat Bits.bits _ 512 s.[Hash FrameHash.Message] (restore s b outer_scope).
Proof. refine (eq_trans (f_equal (restore s b) message_scope) (read_message s b outer_scope)). Qed.
Lemma mix_value (s:state) b : value dst s b None (Some result_term) = Some (mix_round s.[dst] s.[Hash FrameHash.Message]).
Proof. refine (eq_trans (top_term s b site_scope site_body) _). apply (f_equal (@Some (bits 512))).
 refine (eq_trans (f_equal (obs s site_body) (bound_message s b)) _). exact (site_value s _ (restore s b outer_scope)). Qed.
Local Transparent restore.
Local Opaque walk follow mix_plan result_term.
Lemma mix_selected (s:state) b : middle_checks s b = true -> projected FrameHash.MixState s b mix_plan None = Some (mix_round s.[dst] s.[Hash FrameHash.Message]).
Proof. intro OK. pose proof (follow_sound dst s b None mix_plan Sample middle_path None) as V.
 rewrite mix_source in V. pose proof (mix_guards s b None) as G. rewrite OK in G.
 apply (walk_sound (D:=reg_equal) s dst mix_plan (sample_ctx b) middle_path None []).
 change (let '(r,_,v) := walk (D:=reg_equal) s dst mix_plan (sample_ctx b) middle_path None in r=[] /\ v=value dst s b None (Some result_term)) in V.
 destruct (walk (D:=reg_equal) s dst mix_plan (sample_ctx b) middle_path None) as [[q k] w]. cbn [fst] in G. injection G as -> ->.
 destruct V as [_ ->]. now rewrite mix_value. Qed.
