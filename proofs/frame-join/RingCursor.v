(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool NArith.NArith Lists.List Lia.
Import ListNotations.
Local Open Scope N_scope.

(* One host-owned 64-bit cursor. An edge addresses at most one word of this
   bank. The enclosing session decoder supplies Idle for an unrelated write. *)
Inductive word := Idle | Low | High.
Record edge := E { clear : bool; opened : bool; addr : word; whole : bool;
                   data : N; device : N }.
Definition pair32 hi lo := hi * 2^32 + lo.
Record regs := R { published : N; shadow : N; valid : bool }.
Definition view r := (published r, if valid r then Some (shadow r) else None).

(* Decision tree consumed by both the evaluator and the RTL emitter. *)
Inductive test := Clear | Open | AtLow | AtHigh | Whole | Valid | Forward | Window.
Inductive action := Reset | Hold | Forget | Stage | Commit.
Inductive tree := Act (a:action) | If (p:test) (yes no:tree).
Coercion Act : action >-> tree.
Definition rule := If Clear Reset (If Open
  (If AtLow (If Whole Stage Forget)
   (If AtHigh (If Whole (If Valid (If Forward (If Window Commit Forget) Forget) Forget) Forget) Hold)) Forget).
Definition candidate r e := pair32 (data e) (shadow r).
(* The unsigned comparisons and the guarded subtraction are shared with the
   printer; the independent spec below instead bounds c by unbounded d+64. *)
Definition window_expr {W B : Type} (mux : B->B->B->B) (both:B->B->B)
   (le:W->W->B) (sub:W->W->W) (limit:W) (consumer:B) (c d:W) :=
  mux consumer (le c d) (both (le d c) (le (sub c d) limit)).
Definition inside := window_expr (fun (b x y:bool)=>if b then x else y)
  andb N.leb N.sub 64.
Definition pin consumer r e p := match p with
  | Clear => clear e | Open => opened e | AtLow => match addr e with Low=>true|_=>false end
  | AtHigh => match addr e with High=>true|_=>false end | Whole => whole e | Valid => valid r
  | Forward => published r <=? candidate r e | Window => inside consumer (candidate r e) (device e) end.
Fixpoint select (v:test->bool) t := match t with Act a=>a | If p y n=>select v (if v p then y else n) end.
Definition accepted a := match a with Stage | Commit => true | _ => false end.
(* Parametric register assignments: instantiate with values to execute or
   signal names to print. Invalid shadow contents are deliberately retained. *)
Definition assignments {P L B A : Type} (mk : P->L->B->A)
   (old zero new:P) (low fresh:L) (v off on:B) a := match a with
  | Reset=>mk zero low off | Hold=>mk old low v | Forget=>mk old low off
  | Stage=>mk old fresh on | Commit=>mk new low off end.
Definition update a r e := assignments R (published r) 0 (candidate r e)
  (shadow r) (data e) (valid r) false true a.
Definition step consumer r e := let a:=select (pin consumer r e) rule in (accepted a,update a r e).

(* Independent protocol state: an absolute position and at most one unspent
   complete low word. Use an unbounded upper limit, not a wrapping addition. *)
Definition allowed (consumer:bool) old c d := (old <=? c) &&
  (if consumer then c <=? d else (d <=? c) && (c <=? d+64)).
Definition spec consumer (s : N * option N) e := let '(old,lo):=s in
  if clear e then (false,(0,None)) else if opened e then
    match addr e with Idle => (false,s)
    | Low => if whole e then (true,(old,Some (data e))) else (false,(old,None))
    | High => match lo with Some l => let c:=pair32 (data e) l in
          if whole e && allowed consumer old c (device e)
          then (true,(c,None)) else (false,(old,None))
        | None=>(false,(old,None)) end end
  else (false,(old,None)).

Lemma window_equiv : forall consumer c d,
  inside consumer c d = if consumer then c <=? d else (d <=? c) && (c <=? d+64).
Proof. intros [] c d; cbn [inside window_expr]; auto. destruct (d <=? c) eqn:B; simpl; auto.
  apply N.leb_le in B. apply Bool.eq_true_iff_eq. rewrite !N.leb_le. lia. Qed.

Theorem one_edge : forall consumer r e,
  let '(ack,next):=step consumer r e in (ack,view next)=spec consumer (view r) e.
Proof.
  intros consumer [old lo have] [rst op w mask hi d].
  destruct rst,op,w,mask,have; cbv [step rule select pin view update assignments accepted spec
    candidate published shadow valid clear opened addr whole data device]; try reflexivity.
  unfold allowed. rewrite window_equiv. destruct (old <=? pair32 hi lo),
    (if consumer then pair32 hi lo <=? d else (d <=? pair32 hi lo) && (pair32 hi lo <=? d+64)); reflexivity.
Qed.

Section Histories.
  Context {S:Type} (advance:S->edge->bool*S).
  Fixpoint run s es : list bool * S := match es with []=>([],s) | e::rest=>
    let '(ok,next):=advance s e in let '(acks,last):=run next rest in (ok::acks,last) end.
End Histories.
Theorem cursor_history : forall consumer es r,
  let '(acks,final):=run (step consumer) r es in
  (acks,view final)=run (spec consumer) (view r) es.
Proof. intros consumer es. induction es as [|e es IH]; intros r; cbn [run]; [reflexivity|].
  pose proof (one_edge consumer r e) as H. destruct (step consumer r e) as [ok next].
  rewrite <- H. specialize (IH next). destruct (run (step consumer) next es) as [acks last].
  rewrite <- IH; reflexivity. Qed.

Theorem legal_commit : forall consumer old c d,
  allowed consumer old c d = true <-> old <= c /\
  (if consumer then c <= d else d <= c /\ c <= d+64).
Proof. intros [] old c d; unfold allowed; rewrite !Bool.andb_true_iff, !N.leb_le; tauto. Qed.

(* The producer subtraction is a 64-bit SV operation. Its comparison matters
   only under d<=c, where unsigned subtraction does not wrap. *)
Theorem hardware_gap : forall c d, c < 2^64 -> d <= c ->
  (c-d) mod (2^64) = c-d.
Proof. intros; apply N.mod_small; lia. Qed.
Theorem candidate_fits : forall hi lo, hi < 2^32 -> lo < 2^32 -> pair32 hi lo < 2^64.
Proof. unfold pair32; intros; change (hi * 4294967296 + lo < 18446744073709551616); lia. Qed.
