(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool Strings.String.
Import ListNotations.
(* Presence means a validated object/value, never just receipt of a message.
   No-FD CALL is not a usable notification channel for this profile. *)
Inductive need := Owner | Features | Protocol | Memory | Size | Addresses | Base | Kick | Call | Enabled.
Definition required := [Owner;Features;Protocol;Memory;Size;Addresses;Base;Kick;Call;Enabled].
Definition ready (present:need->bool) := forallb present required.
Theorem ready_exact present : ready present = true <-> forall n,present n=true.
Proof. unfold ready; rewrite forallb_forall; split; intros H n; [apply H;destruct n; simpl;tauto|auto]. Qed.
Inductive phase := Setup | Live | Draining | Stopped | Dead.
Inductive command := Start | Service | BeginStop | ObserveStop (success:bool) | ReplyBase | Fail.
Inductive step (present:need->bool) : phase->command->phase->Prop :=
| start : ready present=true -> step present Setup Start Live
| service : step present Live Service Live
| begin_stop : step present Live BeginStop Draining
| stop_ok : step present Draining (ObserveStop true) Stopped
| stop_err : step present Draining (ObserveStop false) Dead
| reply : step present Stopped ReplyBase Setup
| fault p : step present p Fail Dead.
Theorem incomplete_never_starts have n : have n=false -> ~step have Setup Start Live.
Proof. intros miss H; inversion H; subst. match goal with H:ready _=true |- _=>apply ready_exact with (n:=n) in H; congruence end. Qed.
Theorem reply_is_quiescent have p p' : step have p ReplyBase p' -> p=Stopped /\ p'=Setup.
Proof. intro H;inversion H; auto. Qed.
Inductive path (have:need->bool) : phase -> list command -> phase -> Prop :=
| here p : path have p [] p
| more p c q log t : step have p c q -> path have q log t -> path have p (c::log) t.
Theorem dead_cannot_resume have p log : path have p log Dead -> forall tail q, path have Dead tail q -> q=Dead /\ ~In ReplyBase tail.
Proof. intros _ tail q H. remember Dead as from eqn:E. induction H; subst; [simpl;auto|].
 inversion H; subst. specialize (IHpath eq_refl); split; simpl; intuition discriminate. Qed.
(* Emit start predicate and stop-then-reply script used on the socket. *)
Open Scope string_scope.
Definition token n := match n with Owner=>"owner"|Features=>"features"|Protocol=>"protocol"|Memory=>"memory"|Size=>"size"|Addresses=>"addresses"|Base=>"base"|Kick=>"kick"|Call=>"call"|Enabled=>"enabled" end.
Fixpoint print_needs xs := match xs with []=>"true"|n::rest=>token n ++ " && " ++ print_needs rest end.
Inductive stop_op := Quiesce | SendBase.
Definition stop_script := [Quiesce;SendBase].
Fixpoint trace_stop xs (ok:bool) := match xs with []=>[]|Quiesce::rest=>if ok then BeginStop::ObserveStop true::trace_stop rest ok else [BeginStop;ObserveStop false] |SendBase::rest=>ReplyBase::trace_stop rest ok end.
Theorem actual_stop_trace have ok : path have Live (trace_stop stop_script ok) (if ok then Setup else Dead).
Proof. destruct ok; cbn; repeat (econstructor;[constructor|]); constructor. Qed.
Definition stop_token op := match op with Quiesce=>"let base = stop()?;"|SendBase=>"reply(base)?;" end.
Fixpoint print_stop xs := match xs with []=>"Ok(())"|a::rest=>stop_token a ++ " " ++ print_stop rest end.
Set Printing Width 2000.
Redirect "start-rule" Eval vm_compute in print_needs required.
Redirect "stop-rule" Eval vm_compute in ("{ " ++ print_stop stop_script ++ " }").
