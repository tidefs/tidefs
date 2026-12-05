(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Effect framing over the lowered, typed Kôika language. Reads can append
   entries to the log, but cannot change the last write to a register. *)
From Koika Require Import LoweredSemantics SemanticProperties.
Import LoweredSyntax.

Section Frame.
Context {pos var reg port:Type} {dec:EqDec reg} {W:reg -> nat} {S:port -> CExternalSignature}.
Variable dst : reg.
Local Notation act := (LoweredSyntax.action pos var W S).
Fixpoint untouched {sig n} (a:act sig n) : bool := match a with
 | Write _ r v => negb (beq_dec dst r) && untouched v
 | Read _ _ | Fail _ | Var _ _ | Const _ => true
 | Unop _ x | ExternalCall _ x | APos _ x | Assign _ _ x => untouched x
 | Binop _ x y | Seq x y | Bind _ x y => untouched x && untouched y
 | If g x y => untouched g && untouched x && untouched y end.
Context {E:Env reg} (s:E.(env_t) (fun r => bits (W r))) (io:forall p, CSig_denote (S p)).
Local Notation ev := (LoweredSemantics.interp_action s io).
Lemma frame_write {sig n} (a:act sig n) : untouched a = true ->
 forall g sl l l' b g', ev g sl l a = Some (l',b,g') -> latest_write l' dst = latest_write l dst.
Proof.
  induction a; cbn [untouched]; intros Clean g sl l l' b g' Run;
    cbn [LoweredSemantics.interp_action] in Run;
    repeat match goal with H : andb _ _ = true |- _ => apply Bool.andb_true_iff in H as [? ?] end;
    repeat match type of Run with
    | context[opt_bind (ev ?g0 ?sl0 ?l0 ?a0) _] =>
      let h := fresh "E" in destruct (ev g0 sl0 l0 a0) as [[[? ?] ?]|] eqn:h; cbn [opt_bind] in Run; try discriminate
    | context[if ?test then _ else _] => destruct test eqn:?; try discriminate
    end;
    try (inversion Run; subst; clear Run);
    try rewrite latest_write_cons_eq;
    try match goal with |- context[latest_write (log_cons ?r _ _) dst] => destruct (eq_dec dst r); subst;
      [rewrite latest_write_cons_eq | rewrite latest_write_cons_neq by assumption] end;
    try match goal with H:negb (beq_dec ?x ?x) = true |- _ => rewrite beq_dec_refl in H; discriminate end;
    eauto 8 using eq_trans.
Qed.
End Frame.

(* Split a single atomic rule at the sampled bus. Failed pieces have no
   committed log. Keeping this fact generic avoids expanding the hash AST. *)
Section Pieces.
Context {pos var reg port:Type} {dec:EqDec reg} {W:reg -> nat} {S:port -> CExternalSignature}.
Context {E:Env reg} (s:E.(env_t) (fun r => bits (W r))) (io:forall p, CSig_denote (S p)).
Local Notation act := (LoweredSyntax.action pos var W S).
Local Notation ev := (LoweredSemantics.interp_action s io).
Lemma fire_pieces {n} label (a:act [] n) (b c:act [n] 0) final :
 LoweredSemantics.interp_rule s io log_empty (Bind label a (Seq b c)) = Some final ->
 exists l bus k ctx w ctx',
 ev CtxEmpty log_empty log_empty a = Some (l,bus,CtxEmpty) /\
 ev (CtxCons n bus CtxEmpty) log_empty l b = Some (k,Ob,ctx) /\
 ev ctx log_empty k c = Some (final,w,ctx').
Proof.
  unfold LoweredSemantics.interp_rule. cbn [LoweredSemantics.interp_action].
  destruct (ev CtxEmpty log_empty log_empty a) as [[[l bus] g]|] eqn:A; cbn [opt_bind]; try discriminate.
  rewrite (ceqn g) in *. destruct (ev (CtxCons n bus CtxEmpty) log_empty l b) as [[[k u] ctx]|] eqn:B;
    cbn [opt_bind]; try discriminate. destruct u.
  destruct (ev ctx log_empty k c) as [[[out w] ctx']|] eqn:C; cbn [opt_bind]; try discriminate.
  intros [= <-]. exists l,bus,k,ctx,w,ctx'. intuition.
Qed.
End Pieces.
