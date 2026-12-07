(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One already-authorized, synchronous guest block queue. No asynchronous DMA.
   Bind is the successful end of validated setup, not receipt of SET_MEM_TABLE.
   AckStop is the externally visible permission to release this binding. *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia Lists.List.
Import ListNotations.

Inductive phase := Unbound | Ready | Serving (head : nat) | Draining (head : nat) | Quiet.
Record state := Q { epoch : nat; serial : nat; mode : phase }.
Record ticket := T { generation : nat; admission : nat; descriptor : nat }.
Definition initial := Q 0 0 Unbound.
Inductive access := InspectRequest | CopyToGuest | StoreStatus.
Inductive disposition := PublishUsed | Cancel.
Inductive event := Bind | Admit (head : nat) | Touch (t : ticket) (a : access)
                 | Finish (t : ticket) (d : disposition) | Stop | AckStop.

(* Independent relational contract. Finish publishes the used entry (or cancels)
   and releases the final request reference as one abstract event. *)
Section Contract.
Variables limit slots : nat.
Inductive legal : state -> event -> state -> Prop :=
| bind_ok e s : e < limit -> legal (Q e s Unbound) Bind (Q (S e) 0 Ready)
| admit_ok e s h : s < limit -> h < slots -> legal (Q e s Ready) (Admit h) (Q e (S s) (Serving h))
| serving_touch e s h a : legal (Q e s (Serving h)) (Touch (T e s h) a) (Q e s (Serving h))
| drain_touch e s h a : legal (Q e s (Draining h)) (Touch (T e s h) a) (Q e s (Draining h))
| serving_finish e s h d : legal (Q e s (Serving h)) (Finish (T e s h) d) (Q e s Ready)
| drain_finish e s h d : legal (Q e s (Draining h)) (Finish (T e s h) d) (Q e s Quiet)
| stop_idle e s : legal (Q e s Ready) Stop (Q e s Quiet)
| stop_busy e s h : legal (Q e s (Serving h)) Stop (Q e s (Draining h))
| ack_quiet e s : legal (Q e s Quiet) AckStop (Q e s Unbound).

Definition matches_ticket e s h t :=
  (generation t =? e) && (admission t =? s) && (descriptor t =? h).
Lemma matches_spec e s h t : matches_ticket e s h t = true <-> t = T e s h.
Proof. destruct t; unfold matches_ticket; cbn. rewrite !andb_true_iff, !Nat.eqb_eq.
  split; [intros [[-> ->] ->]|intros H; inversion H]; auto. Qed.

(* Total reference evaluator. A rejection issues no capability or effect. *)
Definition eval q ev : option state :=
  let '(Q e s m) := q in
  match m,ev with
  | Unbound,Bind => if e <? limit then Some (Q (S e) 0 Ready) else None
  | Ready,Admit h => if (s <? limit) && (h <? slots) then Some (Q e (S s) (Serving h)) else None
  | Serving h,Touch t _ | Draining h,Touch t _ => if matches_ticket e s h t then Some q else None
  | Serving h,Finish t _ => if matches_ticket e s h t then Some (Q e s Ready) else None
  | Draining h,Finish t _ => if matches_ticket e s h t then Some (Q e s Quiet) else None
  | Ready,Stop => Some (Q e s Quiet)
  | Serving h,Stop => Some (Q e s (Draining h))
  | Quiet,AckStop => Some (Q e s Unbound)
  | _,_ => None
  end.

Theorem eval_exact q ev q' : eval q ev = Some q' <-> legal q ev q'.
Proof.
  split.
  - destruct q as [e s m], m, ev; cbn [eval]; try discriminate;
    repeat match goal with |- context [if ?c then _ else _] => destruct c eqn:Hguard end;
    try discriminate; intros H; inversion H; subst; clear H;
    try (apply matches_spec in Hguard; subst);
    try (apply andb_true_iff in Hguard; destruct Hguard);
    repeat match goal with H : (_ <? _) = true |- _ => apply Nat.ltb_lt in H end;
    constructor; assumption.
  - intros H; destruct H; cbn [eval]; unfold matches_ticket; cbn [generation admission descriptor];
    repeat rewrite Nat.eqb_refl;
    repeat match goal with H : _ < _ |- _ => apply Nat.ltb_lt in H; rewrite H end; reflexivity.
Qed.

Inductive path : state -> list event -> state -> Prop :=
| path_nil q : path q [] q
| path_cons q ev mid rest q' : legal q ev mid -> path mid rest q' -> path q (ev :: rest) q'.
Lemma path_invariant (P : state -> Prop) :
  (forall q ev q', P q -> legal q ev q' -> P q') ->
  forall q log q', P q -> path q log q' -> P q'.
Proof. intros preserve q log q' inv run; induction run; eauto. Qed.

Definition bounded q := epoch q <= limit /\ serial q <= limit /\
  match mode q with Serving h | Draining h => h < slots | _ => True end.
Theorem reachable_bounded log q : path initial log q -> bounded q.
Proof. intro H; eapply path_invariant with (P:=bounded); [| |exact H];
  [intros ? ? ? inv step; destruct step; unfold bounded in *; cbn in *; intuition lia
  | unfold bounded,initial; cbn; auto with arith]. Qed.

Definition old_binding e q := e < epoch q \/ (e = epoch q /\ mode q = Unbound).
Lemma stays_old e q ev q' : old_binding e q -> legal q ev q' -> old_binding e q'.
Proof. intros old step; destruct step; unfold old_binding in *; cbn in *;
  destruct old as [Older|[Same F]]; try discriminate; intuition lia. Qed.
Definition uses_ticket ev t := match ev with Touch u _ | Finish u _ => t = u | _ => False end.
Theorem ack_excludes_old_effect q after log later ev next t :
  legal q AckStop after -> path after log later -> generation t <= epoch q ->
  uses_ticket ev t -> ~ legal later ev next.
Proof.
  intros ack run not_new used badstep.
  assert (old : old_binding (epoch q) later).
  { eapply path_invariant; [apply stays_old| |exact run]. inversion ack; subst; unfold old_binding; right; auto. }
  destruct badstep; cbn in used; try contradiction; subst t;
    unfold old_binding in old; cbn in *; intuition (discriminate || lia).
Qed.

(* Once a ticket finishes, even issuing another request to the same descriptor
   in the same generation cannot authorize another touch or completion by it. *)
Definition inactive m := match m with Serving _ | Draining _ => False | _ => True end.
Definition spent t q := generation t < epoch q \/
  (generation t = epoch q /\ (admission t < serial q \/ (admission t = serial q /\ inactive (mode q)))).
Lemma stays_spent t q ev q' : spent t q -> legal q ev q' -> spent t q'.
Proof. intros past step; destruct step; unfold spent in *; cbn in *; intuition lia. Qed.
Theorem finish_excludes_duplicate q t d after log later ev next :
  legal q (Finish t d) after -> path after log later -> uses_ticket ev t -> ~ legal later ev next.
Proof.
  intros fin run used badstep.
  assert (old : spent t later).
  { eapply path_invariant; [apply stays_spent| |exact run]. inversion fin; subst; unfold spent; cbn; auto. }
  destruct badstep; cbn in used; try contradiction; subst t; unfold spent in old; cbn in old; intuition lia.
Qed.

Theorem drain_pins_until_finish e s h ev q' : legal (Q e s (Draining h)) ev q' ->
  (exists a, ev = Touch (T e s h) a /\ q'=Q e s (Draining h)) \/
  (exists d, ev = Finish (T e s h) d /\ q'=Q e s Quiet).
Proof. intro H; inversion H; subst; eauto. Qed.
End Contract.
