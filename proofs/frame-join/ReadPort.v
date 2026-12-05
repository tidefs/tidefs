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
Lemma read_only_exec {sig n} (a:act sig n) : read_only a = true -> forall g l,
 exists out, LoweredSemantics.interp_action (REnv:=E) s io g log_empty l a = Some (out,obs a g,g).
Proof.
  induction a; cbn [read_only]; intros Good g l; try discriminate;
    repeat match goal with H : andb _ _ = true |- _ => apply Bool.andb_true_iff in H as [? ?] end;
    cbn [obs LoweredSemantics.interp_action]; try (eexists; reflexivity).
  - destruct (IHa1 ltac:(assumption) g l) as (mid & A). rewrite A. cbn [opt_bind].
    destruct (IHa2 ltac:(assumption) (CtxCons _ (obs a1 g) g) mid) as (out & B).
    rewrite B. eexists; reflexivity.
  - destruct (IHa1 ltac:(assumption) g l) as (mid & A). rewrite A. cbn [opt_bind].
    destruct (Bits.single (obs a1 g)); auto.
  - destruct port0; try discriminate. unfold may_read, log_existsb, log_empty.
    rewrite getenv_create. eexists; reflexivity.
  - destruct (IHa Good g l) as (mid & A). rewrite A. eexists; reflexivity.
  - destruct (IHa1 ltac:(assumption) g l) as (mid & A). rewrite A. cbn [opt_bind].
    destruct (IHa2 ltac:(assumption) g mid) as (out & B). rewrite B. eexists; reflexivity.
  - auto.
Qed.
End Observe.
