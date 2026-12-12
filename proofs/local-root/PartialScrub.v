(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import EcFailureEnvelope.
Import ListNotations.

(* One authenticated stripe, one observation per exact target. A target
   number is local to this stripe and receipt. Failure masks have already
   been projected onto these slots. No claim about later media health. *)
Inductive observation := Verified | Unavailable | Unchecked.
Definition losses (obs : nat -> observation) (pessimistic : bool) : loss :=
  fun slot => match obs slot with
              | Verified => false | Unavailable => true
              | Unchecked => pessimistic
              end.
Definition consistent (obs : nat -> observation) (actual : loss) := forall slot,
  match obs slot with Verified => actual slot = false
                    | Unavailable => actual slot = true
                    | Unchecked => True end.
Lemma endpoints obs p : consistent obs (losses obs p).
Proof. intro i. unfold losses. now destruct (obs i). Qed.

Section Bounds.
Variable stripe : list target.
Variable k : nat.
Variable cut : loss.
Variable obs : nat -> observation.
Definition enough lost := recoverable k (union_loss cut lost) stripe.
Lemma monotone (a b : loss) :
  (forall i, a i = true -> b i = true) -> enough b = true -> enough a = true.
Proof.
  intro H. apply larger_loss_covers_subsets_for_shard_count.
  unfold covers_on. apply forallb_forall. intros t _.
  unfold union_loss. destruct (cut (member t)); simpl; [reflexivity|].
  destruct (a (member t)) eqn:A; simpl; [now apply H|reflexivity].
Qed.
Theorem verified_enough : enough (losses obs true) = true <->
  forall actual, consistent obs actual -> enough actual = true.
Proof.
  split.
  - intros E actual C. apply (monotone actual (losses obs true)); [|exact E].
    intro i. specialize (C i). unfold losses. destruct (obs i); congruence.
  - intro All. exact (All _ (endpoints _ _)).
Qed.
Theorem possibly_enough : enough (losses obs false) = true <->
  exists actual, consistent obs actual /\ enough actual = true.
Proof.
  split.
  - intro E. exists (losses obs false). split; [apply endpoints|exact E].
  - intros [actual [C E]]. apply (monotone (losses obs false) actual); [|exact E].
    intro i. specialize (C i). unfold losses. destruct (obs i); congruence.
Qed.
End Bounds.

Definition pair := [Target 0 0; Target 0 1].
Definition half_checked i := if i =? 0 then Verified else Unchecked.
Example readable_but_unproven_after_loss :
  enough pair 1 (by_members []) (losses half_checked true) = true /\
  enough pair 1 (by_members [0]) (losses half_checked true) = false /\
  enough pair 1 (by_members [0]) (losses half_checked false) = true.
Proof. repeat split; reflexivity. Qed.
Example duplicates_cannot_fill_a_missing_index :
  enough [Target 0 0; Target 0 1; Target 1 2] 2 (by_members [2])
    (losses half_checked false) = false.
Proof. reflexivity. Qed.

Print Assumptions verified_enough.
Print Assumptions possibly_enough.
