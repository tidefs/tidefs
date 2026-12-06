(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Sufficient conditions for a single lowered action to finish. Reads on P0
   see the pre-state. Reserve writes once per path, not once per syntax tree:
   different branches may write the same register. *)
From Koika Require Import LoweredSemantics SemanticProperties.
Require Import ReadPort.
Import LoweredSyntax.
Section Progress.
Context {pos var reg port:Type} {D:EqDec reg} {W:reg -> nat} {S:port -> CExternalSignature}.
Local Notation act := (LoweredSyntax.action pos var W S).
Context {E:Env reg} (s:E.(env_t) (fun r => bits (W r))) (io:forall p, CSig_denote (S p)).
Local Notation ev := (LoweredSemantics.interp_action s io).
Definition fresh_for (allow:reg->bool) (l:CLog W E) := forall r, allow r=true -> may_write log_empty l P0 r=true.
Lemma read_preserves allow (l:CLog W E) src : fresh_for allow l -> fresh_for allow (log_cons src (LE LogRead P0 tt) l).
Proof. intros H r A. specialize (H r A). unfold may_write in *. rewrite !log_existsb_app,!log_existsb_empty in *. unfold log_existsb.
 destruct (eq_dec r src);subst;[rewrite !log_cons_eq|rewrite !log_cons_neq by assumption];exact H. Qed.
Lemma reserved allow (l:CLog W E) dst (v:bits (W dst)) : fresh_for allow l ->
 fresh_for (fun r=>allow r && negb (beq_dec r dst)) (log_cons dst (LE LogWrite P0 v) l).
Proof. intros H r A. apply Bool.andb_true_iff in A as [A Ne]. assert (N:r<>dst) by (intro Eq;subst;rewrite beq_dec_refl in Ne;discriminate).
 specialize (H r A). unfold may_write in *. rewrite !log_existsb_app,!log_existsb_empty in *. unfold log_existsb. now rewrite !log_cons_neq by exact N. Qed.
Lemma readonly_fresh {sig n} (a:act sig n) : read_only a=true -> forall allow g l, fresh_for allow l ->
 exists out, fresh_for allow out /\ ev g log_empty l a=Some(out,obs s a g,g).
Proof.
 induction a; cbn [read_only]; intros Good allow g l Free; try discriminate;
 repeat match goal with H:andb _ _=true |- _ => apply Bool.andb_true_iff in H as [? ?] end;
 cbn [obs LoweredSemantics.interp_action];try (exists l;split;[exact Free|reflexivity]).
 - destruct (IHa1 ltac:(assumption) allow g l Free) as (mid & M & A). rewrite A. cbn [opt_bind].
   destruct (IHa2 ltac:(assumption) allow (CtxCons _ (obs s a1 g) g) mid M) as (out & O & B). rewrite B. exists out;auto.
 - destruct (IHa1 ltac:(assumption) allow g l Free) as (mid & M & A). rewrite A. cbn [opt_bind]. destruct (Bits.single (obs s a1 g));auto.
 - destruct port0;try discriminate. unfold may_read. rewrite !log_existsb_empty. eexists;split;[apply read_preserves,Free|reflexivity].
 - destruct (IHa Good allow g l Free) as (mid & M & A). rewrite A. exists mid;auto.
 - destruct (IHa1 ltac:(assumption) allow g l Free) as (mid & M & A). rewrite A. cbn [opt_bind]. destruct (IHa2 ltac:(assumption) allow g mid M) as (out & O & B). rewrite B. exists out;auto.
 - auto.
Qed.
Fixpoint check {sig n} (a:act sig n) (allow:reg->bool) : option (reg->bool) := match a with
 | Seq x y => match check x allow with Some rest => check y rest | None => None end
 | Bind _ x y => if read_only x then check y allow else None
 | If c t f => if read_only c then match check t allow, check f allow with Some u,Some v => Some (fun r=>u r && v r) | _,_ => None end else None
 | Write P0 r x => if read_only x && allow r then Some (fun q=>allow q && negb (beq_dec q r)) else None
 | APos _ x => check x allow
 | _ => if read_only a then Some allow else None end.
Lemma check_exec {sig n} (a:act sig n) : forall allow after, check a allow=Some after -> forall g l, fresh_for allow l ->
 exists out w, fresh_for after out /\ ev g log_empty l a=Some(out,w,g).
Proof.
 induction a; intros allow after OK g l F;
 try solve [match type of OK with check ?ax _ = _ => change ((if read_only ax then Some allow else None)=Some after) in OK end;
   match type of OK with (if ?good then _ else _)=_ => destruct good eqn:G;[injection OK as <-|discriminate];
   destruct (readonly_fresh _ G allow g l F) as (out & O & Run);eauto end];
 cbn [check] in OK;try discriminate.
 - destruct (check a1 allow) as [mid|] eqn:C;[|discriminate]. destruct (IHa1 _ _ C g l F) as (j & v & J & A).
   destruct (IHa2 _ _ OK g j J) as (final_log & w & K & B). exists final_log,w;split;[exact K|cbn [LoweredSemantics.interp_action];now rewrite A].
 - destruct (read_only a1) eqn:G;[|discriminate]. destruct (readonly_fresh _ G allow g l F) as (j & J & A).
   destruct (IHa2 _ _ OK (CtxCons _ (obs s a1 g) g) j J) as (final_log & w & K & B). exists final_log,w;split;[exact K|cbn [LoweredSemantics.interp_action];rewrite A;cbn [opt_bind];now rewrite B].
 - destruct (read_only a1) eqn:G;[|discriminate]. destruct (check a2 allow) as [t|] eqn:T, (check a3 allow) as [f|] eqn:N;try discriminate. injection OK as <-.
   destruct (readonly_fresh _ G allow g l F) as (j & J & A). cbn [LoweredSemantics.interp_action]. rewrite A. cbn [opt_bind].
   destruct (Bits.single (obs s a1 g));[destruct (IHa2 _ _ T g j J) as (final_log & w & K & B)|destruct (IHa3 _ _ N g j J) as (final_log & w & K & B)];
   exists final_log,w;split;try exact B;intros r U;apply K;apply Bool.andb_true_iff in U as [U V];assumption.
 - destruct port0;[|discriminate]. destruct (read_only a && allow idx) eqn:G;[|discriminate]. injection OK as <-. apply Bool.andb_true_iff in G as [R A].
   destruct (readonly_fresh _ R allow g l F) as (j & J & B). cbn [LoweredSemantics.interp_action]. rewrite B. cbn [opt_bind]. rewrite (J idx A). eexists; eexists;split;[apply reserved,J|reflexivity].
 - exact (IHa allow after OK g l F).
Qed.
End Progress.
