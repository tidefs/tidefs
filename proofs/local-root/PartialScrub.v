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

(* One pinned job. The owner maps each authenticated terminal reply to
   its exact obligation, not just a dataset name. A wave can be retired
   only after all its workers have joined. A failed reply stays failed. *)
Module WalkCoverage.
Definition reply := (nat * bool)%type.
Definition seen (rs : list reply) k := existsb (Nat.eqb k) (map fst rs).
Definition passes sealed need rs :=
  sealed && forallb snd rs && forallb (seen rs) need.

Lemma seen_exact rs k : seen rs k = true <-> In k (map fst rs).
Proof.
  unfold seen. rewrite existsb_exists. split.
  - intros [j [J E]]. apply Nat.eqb_eq in E. now subst.
  - intro H. exists k. split; [exact H|apply Nat.eqb_refl].
Qed.

Theorem full_walk sealed need rs : passes sealed need rs = true <->
  sealed = true /\ (forall r, In r rs -> snd r = true) /\ incl need (map fst rs).
Proof.
  unfold passes, incl. rewrite !andb_true_iff, !forallb_forall.
  setoid_rewrite seen_exact. tauto.
Qed.

(* With disjoint assignments and no cross-wave replies, the owner can
   fold a joined wave to one pass bit without keeping its slot array. *)
Theorem retire_wave left right a b :
  (forall k, In k left -> ~ In k right) ->
  incl (map fst a) left -> incl (map fst b) right ->
  passes true (left ++ right) (a ++ b) = (passes true left a && passes true right b).
Proof.
  intros Apart A B. apply eq_true_iff_eq. rewrite andb_true_iff, !full_walk, map_app.
  split.
  - intros [_ [Clean All]]. split; split; try reflexivity; split.
    + intros r R. apply Clean, in_or_app. now left.
    + intros k K. specialize (All k (in_or_app _ _ _ (or_introl K))).
      apply in_app_iff in All as [L|R]; [exact L|]. exfalso. now apply (Apart k K), B.
    + intros r R. apply Clean, in_or_app. now right.
    + intros k K. specialize (All k (in_or_app _ _ _ (or_intror K))).
      apply in_app_iff in All as [L|R]; [|exact R]. exfalso. exact (Apart k (A k L) K).
  - intros [[_ [X L]] [_ [Y R]]]. split; [reflexivity|]. split.
    + intros r H. apply in_app_iff in H as [H|H]; auto.
    + intros k H. apply in_or_app. apply in_app_iff in H as [H|H]; auto.
Qed.

Example file_alone_does_not_cover_volume :
  passes true [0] [(0,true)] = true /\
  passes true [0;1] [(0,true);(0,true)] = false /\
  passes true [0;1] [(1,false);(0,true);(1,true)] = false /\
  passes false [0;1] [(0,true);(1,true)] = false.
Proof. repeat split; reflexivity. Qed.
End WalkCoverage.

Print Assumptions WalkCoverage.full_walk.
Print Assumptions WalkCoverage.retire_wave.
