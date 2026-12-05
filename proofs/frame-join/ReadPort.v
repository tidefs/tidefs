(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Combinational expressions used before the single VerifyIO call. Reads on
   port zero see the old state even when earlier expressions logged reads. *)
From Koika Require Import LoweredSemantics SemanticProperties.
Import LoweredSyntax.
Section Observe.
Context {pos var reg port:Type} {W:reg -> nat} {S:port -> CExternalSignature}.
Local Notation act := (LoweredSyntax.action pos var W S).
Fixpoint read_only {sig n} (a:act sig n) : bool := match a with
 | Var _ _ | Const _ | Read P0 _ => true
 | APos _ x | Unop _ x => read_only x
 | Bind _ x y | Binop _ x y => read_only x && read_only y
 | If g x y => read_only g && read_only x && read_only y | _ => false end.
Context {E:Env reg} (s:E.(env_t) (fun r => bits (W r))).
Fixpoint obs {sig n} (a:act sig n) : lcontext sig -> bits n :=
 match a in LoweredSyntax.action _ _ _ _ sg w return lcontext sg -> bits w with
 | Var _ m => fun g => cassoc m g | Const v => fun _ => v | Read P0 r => fun _ => E.(getenv) s r
 | APos _ x => obs x | Unop f x => fun g => CircuitPrimSpecs.sigma1 f (obs x g)
 | Binop f x y => fun g => CircuitPrimSpecs.sigma2 f (obs x g) (obs y g)
 | If c t e => fun g => if Bits.single (obs c g) then obs t g else obs e g
 | Bind _ x y => fun g => obs y (CtxCons _ (obs x g) g)
 | _ => fun _ => Bits.zero end.
Context (io:forall p, CSig_denote (S p)).
(* A port expression may append reads, but cannot reserve a write port. *)
Definition all_read0 (l:CLog W E) := forall r f, f LogRead P0 = false -> log_existsb l r f = false.
Lemma empty_read0 : all_read0 log_empty.
Proof. intros r f _. apply log_existsb_empty. Qed.
Lemma cons_read0 {D:EqDec reg} r l : all_read0 l -> all_read0 (log_cons r (LE LogRead P0 tt) l).
Proof. intros H dst f F. destruct (eq_dec dst r); subst.
 - unfold log_existsb. rewrite log_cons_eq. cbn. rewrite F. apply H, F.
 - unfold log_existsb. rewrite log_cons_neq by assumption. apply H, F.
Qed.
Context {D:EqDec reg}.
Lemma read_only_exec {sig n} (a:act sig n) : read_only a = true -> forall g l, all_read0 l ->
 exists out, all_read0 out /\ LoweredSemantics.interp_action (REnv:=E) s io g log_empty l a = Some (out,obs a g,g).
Proof.
  induction a; cbn [read_only]; intros Good g l Clean; try discriminate;
    repeat match goal with H : andb _ _ = true |- _ => apply Bool.andb_true_iff in H as [? ?] end;
    cbn [obs LoweredSemantics.interp_action]; try (exists l; split; [assumption | reflexivity]).
  - destruct (IHa1 ltac:(assumption) g l Clean) as (mid & Mid & A). rewrite A. cbn [opt_bind].
    destruct (IHa2 ltac:(assumption) (CtxCons _ (obs a1 g) g) mid Mid) as (out & Out & B).
    rewrite B. exists out; split; auto.
  - destruct (IHa1 ltac:(assumption) g l Clean) as (mid & Mid & A). rewrite A. cbn [opt_bind].
    destruct (Bits.single (obs a1 g)); auto.
  - destruct port0; try discriminate. unfold may_read, log_existsb, log_empty.
    rewrite getenv_create. eexists; split; [apply cons_read0, Clean|reflexivity].
  - destruct (IHa Good g l Clean) as (mid & Mid & A). rewrite A. exists mid; split; auto.
  - destruct (IHa1 ltac:(assumption) g l Clean) as (mid & Mid & A). rewrite A. cbn [opt_bind].
    destruct (IHa2 ltac:(assumption) g mid Mid) as (out & Out & B). rewrite B. exists out; split; auto.
  - auto.
Qed.
End Observe.
