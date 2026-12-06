(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Lia.
Require Import WriterSchedule.
Inductive mode := View | Edit.

(* Boundary: a successful namespace attachment. An interrupted or refused
   writer import is NOT necessarily a no-op; its cuts are in WriterSchedule.
   'initialized' is the adapter readiness signal. InitReply refines this
   to a full device write, not proof of subsequent kernel use. A session can end normally before receiving INIT. *)
Inductive exit := UninitializedError | UninitializedEnd | ServiceError | Served.
Definition outcome initialized clean := match initialized,clean with
| false,false=>UninitializedError | false,true=>UninitializedEnd
| true,false=>ServiceError | true,true=>Served end.
Theorem success_exact initialized clean : outcome initialized clean=Served <-> initialized=true /\ clean=true.
Proof. destruct initialized,clean; simpl; intuition discriminate. Qed.
Inductive effect := Observed | Committed.
Definition attached_effect m := match m with View=>Observed | Edit=>Committed end.
Definition acquired m old := match attached_effect m with Observed=>old | Committed=>S old end.
Theorem takeover_receipt old : acquired Edit old = floor_after old (S old) Delivered /\
  let s:=stopped publication Delivered in durable_checked (fst s) /\ durable_checked (snd s).
Proof. split; [reflexivity|exact reply_requires_both]. Qed.

Inductive phase := Owned | Initialized | Done (why:exit).
Record state := St { stage:phase; tip:nat; claimed:bool }.
Inductive step (m:mode) : state -> state -> Prop :=
| init g : step m (St Owned g true) (St Initialized g true)
| edit_ack g : m=Edit -> step m (St Initialized g true) (St Initialized (S g) true)
| close_before g clean : step m (St Owned g true) (St (Done (outcome false clean)) g false)
| close_after g clean : step m (St Initialized g true) (St (Done (outcome true clean)) g false).
Inductive reachable m old : state -> Prop :=
| opened : reachable m old (St Owned (acquired m old) true)
| next a b : reachable m old a -> step m a b -> reachable m old b.
Definition before_init why := match why with UninitializedError|UninitializedEnd=>true | _=>false end.
Definition invariant m old s :=
  (claimed s = match stage s with Done _=>false | _=>true end) /\
  acquired m old <= tip s /\ (m=View -> tip s=old) /\
  (match stage s with Owned=>True | Done why=>before_init why=true | Initialized=>False end -> tip s=acquired m old).
Theorem lifecycle_exact m old s : reachable m old s -> invariant m old s.
Proof. intro H; induction H as [|a b A IH T].
  - destruct m; unfold invariant,acquired,attached_effect; cbn; intuition (try discriminate; lia).
  - inversion T; subst; unfold invariant in *; cbn in *;
    try destruct clean; cbn in *; intuition (subst; try discriminate; lia).
Qed.
Theorem startup_refused m old why g held : reachable m old (St (Done why) g held) ->
  before_init why=true -> held=false /\ g = match m with View=>old | Edit=>S old end.
Proof. intros H B; apply lifecycle_exact in H. destruct H as [C [_ [_ E]]]; cbn in C,E; split; [exact C|]. specialize (E B); now destruct m. Qed.
Theorem stopped_writes_never_undo_takeover old why g held : reachable Edit old (St (Done why) g held) ->
  held=false /\ S old <= g.
Proof. intro H; apply lifecycle_exact in H; unfold invariant in H; tauto. Qed.
