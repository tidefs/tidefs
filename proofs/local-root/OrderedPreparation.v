(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.
Require Import MissingSelector.

(* Same fixed roster, exact parent and unique candidate as MissingSelector.
   A and B prepare first, C prepares last. Only A or B can select first.
   Each transition below is one verified durable change. A cut leaves a
   prefix. Unknown effects, torn evidence or missing custody require refusal. *)
Record roster := R { a : state; b : state; c : state }.
Definition ordered t :=
  (negb (ready (c t)) || (ready (a t) && ready (b t))) &&
  (negb (active (a t) || active (b t)) || ready (c t)) &&
  (negb (active (c t)) || active (a t) || active (b t)).
Definition won t := wins (a t) (b t) (c t).

(* The full owner can abort only before selection, disarming C first.
   A recovery-only owner may use only the proved activation suffix below. *)
Inductive step : roster -> roster -> Prop :=
  | arm_a y : step (R Closed y Closed) (R Armed y Closed)
  | arm_b x : step (R x Closed Closed) (R x Armed Closed)
  | arm_c : step (R Armed Armed Closed) (R Armed Armed Armed)
  | drop_c : step (R Armed Armed Armed) (R Armed Armed Closed)
  | drop_a y : step (R Armed y Closed) (R Closed y Closed)
  | drop_b x : step (R x Armed Closed) (R x Closed Closed)
  | choose_a y z : ready z = true -> step (R Armed y z) (R Chosen y z)
  | choose_b x z : ready z = true -> step (R x Armed z) (R x Chosen z)
  | choose_c x y : active x || active y = true ->
      step (R x y Armed) (R x y Chosen).

Theorem one_step t u : step t u -> ordered t = true ->
  ordered u = true /\ (won t = true -> won u = true).
Proof.
  intro H. destruct H; repeat match goal with s : state |- _ => destruct s end;
    cbv in *; intuition discriminate.
Qed.
Inductive prefix : roster -> roster -> Prop :=
  | idle t : prefix t t
  | more t u v : step t u -> prefix u v -> prefix t v.
Theorem arbitrary_cut t u : prefix t u -> ordered t = true ->
  ordered u = true /\ (won t = true -> won u = true).
Proof.
  intro H. induction H as [|t u v S _ IH]; intro O; [auto|].
  destruct (one_step _ _ S O) as [U W]. destruct (IH U). auto.
Qed.

Inductive missing := A | B | C.
(* Without C, we see both possible first selectors. Otherwise the ordinary
   test is still necessary. In particular Armed + Armed does NOT elect. *)
Definition with_last peer last :=
  if ready last && negb (ready peer) then Invalid else classify peer last.
Definition inspect h t := match h with
  | A => with_last (b t) (c t)
  | B => with_last (a t) (c t)
  | C => match classify (a t) (b t) with Either => Forced false | e => e end
  end.
Theorem forced_is_sound h t : ordered t = true ->
  inspect h t = Forced (won t) \/ inspect h t = Either.
Proof. destruct h, t as [[] [] []]; cbv; intuition discriminate. Qed.

Definition fill h t s := match h with
  | A => R s (b t) (c t)
  | B => R (a t) s (c t)
  | C => R (a t) (b t) s
  end.
Theorem exact_observation h t result :
  (exists s, ordered (fill h t s) = true /\ won (fill h t s) = result) <->
  inspect h t = Forced result \/ inspect h t = Either.
Proof.
  split.
  - intros [[] [O W]]; destruct h, t as [[] [] []]; cbv in *; subst; intuition discriminate.
  - destruct h, t as [[] [] []], result; cbv; intros [E|E]; try discriminate;
      first [exists Closed; split; reflexivity | exists Armed; split; reflexivity
             | exists Chosen; split; reflexivity].
Qed.

(* If ambiguous, choose the surviving early peer, never C. The hidden
   member is unchanged. With a visible prior selection, do not repeat it. *)
Definition early h t := match h with
  | A => R (a t) Chosen (c t)
  | B => R Chosen (b t) (c t)
  | C => t
  end.
Definition seal t := R (a t) (b t) Chosen.
Theorem finish_ambiguous h t : ordered t = true -> inspect h t = Either ->
  h <> C /\ ready (a t) = true /\ ready (b t) = true /\ c t = Armed /\
  step t (early h t) /\ inspect h (early h t) = Forced true /\
  step (early h t) (seal (early h t)) /\
  (forall lost, inspect lost (seal (early h t)) = Forced true).
Proof.
  destruct h, t as [[] [] []]; cbv; intros O I; try discriminate;
    repeat split; try discriminate; try (constructor; reflexivity);
    intros []; reflexivity.
Qed.

(* Retry after the early selector became durable, even with no reply. *)
Theorem resume_last h t : ordered t = true -> h <> C ->
  inspect h t = Forced true -> c t = Armed ->
  step t (seal t) /\ (forall lost, inspect lost (seal t) = Forced true).
Proof.
  destruct h, t as [[] [] []]; cbv; intros O H I S; try discriminate; try congruence.
  all: split; [constructor; reflexivity|intros []; reflexivity].
Qed.

(* A returning member cannot undo the decision. For this one exact
   transition all laggards can finish once full custody returns. *)
Theorem converge t : ordered t = true -> won t = true ->
  prefix t (R Chosen Chosen Chosen).
Proof.
  destruct t as [[] [] []]; cbv; intros O W; try discriminate;
    solve [constructor | econstructor 2; [constructor; reflexivity|constructor]
      | econstructor 2; [constructor; reflexivity|econstructor 2;
          [constructor; reflexivity|constructor]]].
Qed.
Example unordered_last_could_hide_missing_prepare :
  possible Closed Armed Armed = true /\ ordered (R Closed Armed Armed) = false.
Proof. split; reflexivity. Qed.
Example unordered_first_could_hide_selection :
  possible Armed Armed Chosen = true /\ ordered (R Armed Armed Chosen) = false.
Proof. split; reflexivity. Qed.

Print Assumptions arbitrary_cut.
Print Assumptions forced_is_sound.
Print Assumptions exact_observation.
Print Assumptions finish_ambiguous.
Print Assumptions resume_last.
Print Assumptions converge.
