(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool NArith.NArith Lists.List Lia.
Import ListNotations.
Local Open Scope N_scope.

(* The wrapper qualifies writes by session and supplies clear on reset or
   release. Ignore is an unrelated or unaddressed bus cycle, not a bad write. *)
Inductive word := Ignore | Low | High | Trigger.
Record edge := E { clear : bool; addr : word; full : bool; data : N }.
Definition pair32 hi lo := hi * 2^32 + lo.
Inductive phase := Empty | HaveLow | Armed | Reserved.
Record regs := R { state : phase; lo : N; hi : N }.
Inductive pending := Nothing | Partial (l:N) | Prepared (op:N).
Definition view r := match state r with
  | HaveLow => Partial (lo r) | Armed => Prepared (pair32 (hi r) (lo r))
  | _ => Nothing end.

(* Bus contract, independent of the shadow registers. A failed addressed
   write invalidates the partial sequence. Only a trigger can expose an ID. *)
Definition spec p e : (bool * option N) * pending :=
  if clear e then ((false,None),Nothing) else match addr e with
  | Ignore => ((false,None),p)
  | Low => if full e then ((true,None),Partial (data e)) else ((false,None),Nothing)
  | High => match p with Partial l => let op:=pair32 (data e) l in
        if full e && negb (op =? 0) then ((true,None),Prepared op) else ((false,None),Nothing)
      | _=>((false,None),Nothing) end
  | Trigger => match p with Prepared op =>
        if full e && (data e =? 1) then ((true,Some op),Nothing) else ((false,None),Nothing)
      | _=>((false,None),Nothing) end end.

Inductive test := Clear | AtLow | AtHigh | AtTrigger | Full | LowSet | Ready | Nonzero | One.
Inductive action := Keep | Forget | Stage | Load | Fire.
Inductive tree := Act (a:action) | If (p:test) (yes no:tree).
Coercion Act : action >-> tree.
Definition rule := If Clear Forget (If AtLow (If Full Stage Forget)
  (If AtHigh (If Full (If LowSet (If Nonzero Load Forget) Forget) Forget)
   (If AtTrigger (If Full (If Ready (If One Fire Forget) Forget) Forget) Keep))).
Definition pin r e p := match p with
  | Clear => clear e | Full => full e | AtLow => match addr e with Low=>true|_=>false end
  | AtHigh => match addr e with High=>true|_=>false end
  | AtTrigger => match addr e with Trigger=>true|_=>false end
  | LowSet => match state r with HaveLow=>true|_=>false end
  | Ready => match state r with Armed=>true|_=>false end
  | Nonzero => negb (pair32 (data e) (lo r) =? 0) | One => data e =? 1 end.
Fixpoint select (sense:test->bool) t := match t with Act a=>a
  | If p y n=>if sense p then select sense y else select sense n end.
Definition acknowledged a := match a with Stage|Load|Fire=>true|_=>false end.
Definition triggers a := match a with Fire=>true|_=>false end.
(* Shared with the emitter: determine next phase and both register sources. *)
Definition assignments {P W R:Type} (put:P->W->W->R) (old empty low armed:P)
    (l h d:W) a := match a with Keep=>put old l h | Forget|Fire=>put empty l h
      | Stage=>put low d h | Load=>put armed l d end.
Definition step r e := let a:=select (pin r e) rule in
  ((acknowledged a, if triggers a then Some (pair32 (hi r) (lo r)) else None),
   assignments R (state r) Empty HaveLow Armed (lo r) (hi r) (data e) a).

Lemma one_edge : forall r e, let '(out,next):=step r e in (out,view next)=spec (view r) e.
Proof. intros [s l h] [rst w mask d]; destruct rst,w,mask,s;
  cbn [step rule select pin view assignments spec acknowledged triggers clear addr full data state lo hi];
  try reflexivity; destruct (pair32 d l =? 0), (d =? 1); reflexivity. Qed.

Section Histories.
  Context {S:Type} (advance:S->edge->(bool*option N)*S).
  Fixpoint run s es : list (bool*option N)*S := match es with []=>([],s)| e::rest=>
    let '(out,next):=advance s e in let '(outs,last):=run next rest in (out::outs,last) end.
End Histories.
Theorem abort_history : forall es r, let '(outs,last):=run step r es in
  (outs,view last)=run spec (view r) es.
Proof. induction es as [|e es IH]; intros r; cbn [run]; [reflexivity|].
  pose proof (one_edge r e) as H. destruct (step r e) as [out next]. rewrite <- H.
  specialize (IH next). destruct (run step next es) as [outs last]. rewrite <- IH; reflexivity. Qed.

Theorem clear_erases_prefix : forall r w mask d es,
  let '(outs,last):=run step r (E true w mask d::es) in
  (outs,view last)=let '(tail,p):=run spec Nothing es in ((false,None)::tail,p).
Proof. intros. pose proof (abort_history (E true w mask d::es) r) as H.
  destruct (run step r (E true w mask d::es)); exact H. Qed.
Theorem fired_once : forall p e op next, spec p e=((true,Some op),next) ->
  p=Prepared op /\ next=Nothing /\ addr e=Trigger /\ clear e=false /\ full e=true /\ data e=1.
Proof. intros p [rst w m d] op next. destruct rst,w,m,p; cbn [spec clear addr full data];
  try discriminate; try (destruct (negb (pair32 d l =? 0)); discriminate).
  destruct (d =? 1) eqn:B; [|discriminate]. apply N.eqb_eq in B. intro H; inversion H; subst; auto 8. Qed.
Theorem pair_fits : forall hi lo, hi<2^32 -> lo<2^32 -> pair32 hi lo<2^64.
Proof. intros h l H L. unfold pair32. change (h<4294967296) in H.
  change (l<4294967296) in L. change (h*4294967296+l<18446744073709551616); lia. Qed.
