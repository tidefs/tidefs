(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Project one register write through a successful lowered action. The rule
   may still fail: neither scheduler conflicts nor Fail are assumed away. *)
From Koika Require Import LoweredSemantics SemanticProperties.
Require Import RegisterFrame ReadPort.
Import LoweredSyntax.
Section Project.
Context {pos var reg port:Type} {D:EqDec reg} {W:reg -> nat} {S:port -> CExternalSignature}.
Local Notation act := (LoweredSyntax.action pos var W S).
Context {E:Env reg} (s:E.(env_t) (fun r => bits (W r))) (io:forall p, CSig_denote (S p)).
Local Notation ev := (LoweredSemantics.interp_action s io).
Lemma observation {sig n} (a:act sig n) : read_only a = true -> forall g sl l k v g',
 ev g sl l a = Some(k,v,g') -> v = obs s a g /\ g'=g.
Proof.
 induction a; cbn [read_only]; intros Good g sl l out w g' Run; try discriminate;
 repeat match goal with H:andb _ _ = true |- _ => apply Bool.andb_true_iff in H as [? ?] end;
 cbn [LoweredSemantics.interp_action] in Run; cbn [obs];
 repeat match type of Run with
 | context[opt_bind (ev ?g0 ?sl0 ?l0 ?a0) _] => let A := fresh in
   destruct (ev g0 sl0 l0 a0) as [[[? ?] ?]|] eqn:A; cbn [opt_bind] in Run; try discriminate;
   match goal with I: forall (_:_=true) _ _ _ _ _ _, _ -> _ /\ _ |- _ =>
    let h := fresh in pose proof (I ltac:(assumption) _ _ _ _ _ _ A) as h; destruct h as [-> ->] end
 end; try (inversion Run; subst; auto; fail).
 - destruct (Bits.single (obs s a1 g)); eauto.
 - destruct port0; try discriminate. destruct (may_read sl P0 idx); inversion Run; auto.
 - eapply IHa; eassumption.
Qed.
Fixpoint structured {sig n} (a:act sig n) : bool := match a with
 | Seq x y => structured x && structured y | Bind _ x y => read_only x && structured y
 | If c t e => read_only c && structured t && structured e | Write _ _ x => read_only x
 | APos _ x => structured x | Fail _ => true | _ => read_only a end.
Lemma structured_ctx {sig n} (a:act sig n) : structured a = true -> forall g sl l out w g',
 ev g sl l a = Some(out,w,g') -> g'=g.
Proof.
 induction a; intros Good g sl l out w g' Run;
 try solve [exact (proj2 (observation _ Good _ _ _ _ _ _ Run))];
 cbn [structured] in Good; cbn [LoweredSemantics.interp_action] in Run; try discriminate;
 repeat match goal with H:andb _ _ = true |- _ => apply Bool.andb_true_iff in H as [? ?] end;
 repeat match type of Run with
 | context[opt_bind (ev ?g0 ?sl0 ?l0 ?a0) _] => let A := fresh in
   destruct (ev g0 sl0 l0 a0) as [[[? ?] ?]|] eqn:A; cbn [opt_bind] in Run; try discriminate;
   first [let X := fresh in pose proof (observation a0 ltac:(assumption) _ _ _ _ _ _ A) as X; destruct X as [_ ->] |
          match goal with I:structured a0 = true -> _ |- _ => rewrite (I ltac:(assumption) _ _ _ _ _ _ A) in * end]
 | context[if ?test then _ else _] => destruct test; try discriminate
 end; try (inversion Run; reflexivity); eauto.
Qed.
Variable dst:reg.
Definition store r (v:bits (W r)) (old:option (bits (W dst))) :=
 match eq_dec r dst with left e => Some (eq_rect r (fun i => bits (W i)) v dst e) | right _ => old end.
Fixpoint project {sig n} (a:act sig n) (g:lcontext sig) (old:option (bits (W dst))) : option (bits (W dst)) :=
 if untouched dst a then old else
 (match a in LoweredSyntax.action _ _ _ _ sg _ return lcontext sg -> option (bits (W dst)) with
 | Seq x y => fun g => project y g (project x g old)
 | Bind _ x y => fun g => project y (CtxCons _ (obs s x g) g) old
 | If c t e => fun g => if Bits.single (obs s c g) then project t g old else project e g old
 | Write _ r x => fun g => store r (obs s x g) old | APos _ x => fun g => project x g old | _ => fun _ => old end) g.
Lemma ro_untouched {sig n} (a:act sig n) : read_only a = true -> untouched dst a = true.
Proof. induction a; cbn; intros H; try discriminate; auto;
 repeat match goal with H : andb _ _ = true |- _ => apply Bool.andb_true_iff in H as [? ?] end;
 repeat match goal with |- andb _ _ = true => apply Bool.andb_true_iff; split end; auto. Qed.
Lemma store_exact r p (v:bits (W r)) (l:CLog W E) : latest_write (log_cons r (LE LogWrite p v) l) dst = store r v (latest_write l dst).
Proof. unfold store. destruct (eq_dec r dst); subst. rewrite latest_write_cons_eq; reflexivity.
 now rewrite latest_write_cons_neq by congruence. Qed.
Lemma projection_exact {sig n} (a:act sig n) : structured a = true -> forall g sl l out w g',
 ev g sl l a = Some(out,w,g') -> latest_write out dst = project a g (latest_write l dst).
Proof.
 induction a; intros Good g sl l out w g' Run;
 lazymatch goal with |- _ = project ?a0 _ _ => destruct (untouched dst a0) eqn:U;
  [cbn [project]; try rewrite U; exact (frame_write dst s io _ U _ _ _ _ _ _ Run)|] end;
 try solve [exfalso; apply ro_untouched in Good; congruence];
 cbn [structured] in Good; cbn [LoweredSemantics.interp_action] in Run; try discriminate;
 cbn [project]; rewrite ?U;
 repeat match goal with H:andb _ _ = true |- _ => apply Bool.andb_true_iff in H as [? ?] end.
 - destruct (ev g sl l a1) as [[[j b] h]|] eqn:A; cbn [opt_bind] in Run; try discriminate.
   pose proof (structured_ctx a1 ltac:(assumption) _ _ _ _ _ _ A) as ->.
   rewrite <- (IHa1 ltac:(assumption) _ _ _ _ _ _ A). eapply IHa2; eassumption.
 - destruct (ev g sl l a1) as [[[j b] h]|] eqn:A; cbn [opt_bind] in Run; try discriminate.
   destruct (observation a1 ltac:(assumption) _ _ _ _ _ _ A) as [-> ->].
   destruct (ev (CtxCons _ (obs s a1 g) g) sl j a2) as [[[out2 u] h2]|] eqn:B; cbn [opt_bind] in Run; try discriminate.
   injection Run as <- <- <-. rewrite <- (frame_write dst s io a1 (ro_untouched a1 ltac:(assumption)) _ _ _ _ _ _ A).
   eapply IHa2; eassumption.
 - destruct (ev g sl l a1) as [[[j b] h]|] eqn:A; cbn [opt_bind] in Run; try discriminate.
   destruct (observation a1 ltac:(assumption) _ _ _ _ _ _ A) as [-> ->].
   rewrite <- (frame_write dst s io a1 (ro_untouched a1 ltac:(assumption)) _ _ _ _ _ _ A).
   destruct (Bits.single (obs s a1 g)); [eapply IHa2|eapply IHa3]; eassumption.
 - destruct (ev g sl l a) as [[[j b] h]|] eqn:A; cbn [opt_bind] in Run; try discriminate.
   destruct (observation a Good _ _ _ _ _ _ A) as [-> ->].
   destruct (may_write sl j port0 idx); try discriminate. inversion Run; subst out.
   rewrite store_exact,(frame_write dst s io a (ro_untouched a Good) _ _ _ _ _ _ A). reflexivity.
 - eapply IHa; eassumption.
Qed.
(* Specialize the syntax before interpreting open terms. Keep binder
   expressions and guards; discard only actions already proved not to write
   dst. This avoids reducing the hash datapath on symbolic input words. *)
Inductive plan : lsig -> Type :=
| Keep {sig} : plan sig
| Save {sig} r : act sig (W r) -> plan sig
| Then {sig} : plan sig -> plan sig -> plan sig
| LetIn {sig n} : act sig n -> plan (n::sig) -> plan sig
| Test {sig} : act sig 1 -> plan sig -> plan sig -> plan sig.
Fixpoint plan_of {sig n} (a:act sig n) : plan sig := if untouched dst a then Keep else
 match a with
 | Seq x y => Then (plan_of x) (plan_of y)
 | Bind _ x y => LetIn x (plan_of y)
 | If c t e => Test c (plan_of t) (plan_of e)
 | Write _ r x => Save r x | APos _ x => plan_of x | _ => Keep end.
Fixpoint eval_plan {sig} (p:plan sig) : lcontext sig -> option (bits (W dst)) -> option (bits (W dst)) :=
 match p with
 | Keep => fun g old => old | Then x y => fun g old => eval_plan y g (eval_plan x g old)
 | LetIn x y => fun g old => eval_plan y (CtxCons _ (obs s x g) g) old
 | Test x t e => fun g old => if Bits.single (obs s x g) then eval_plan t g old else eval_plan e g old
 | Save r x => fun g old => store r (obs s x g) old end.
Lemma plan_correct {sig n} (a:act sig n) : forall g old, project a g old = eval_plan (plan_of a) g old.
Proof. induction a; intros; cbn [project plan_of];
 try match goal with |- (if ?guard then _ else _) = _ => destruct guard end;
 cbn [eval_plan]; try rewrite ?IHa, ?IHa1, ?IHa2, ?IHa3; reflexivity. Qed.
End Project.
