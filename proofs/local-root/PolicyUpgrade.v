(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import EcFailureEnvelope DatasetProtection.
Import ListNotations.

(* One fixed target and topology. Each number identifies an exact dependency
   occurrence, including its binding, immutable version and physical evidence.
   Moving an edge to a different scope or changing evidence creates a new
   number. The seed enumeration contains every live occurrence at prepare. *)
Section Transition.
Variable cuts : list loss.
Variable placement : nat -> dependency.
Variable admitted : nat -> Prop. (* width, eligibility and exact validation *)
Definition next_view xs := View cuts (map placement xs).
Definition ready x := admitted x /\
  forall c, In c (by_members [] :: cuts) -> survives c (placement x) = true.
Definition tracked live pending := forall x, In x live -> ready x \/ In x pending.

(* Each step is a selected result. Unselected copies make no progress.
   Writes, replay and copy installs may remove arbitrary old occurrences,
   but only inherit unchanged ones or introduce qualified replacements. *)
Inductive progress : list nat -> list nat -> list nat -> Prop :=
  | start seed : progress seed seed seed
  | edit seed live pending changed :
      progress seed live pending ->
      (forall x, In x changed -> In x live \/ ready x) ->
      progress seed changed pending
  | advance seed live x tail :
      progress seed live (x :: tail) ->
      (In x live -> ready x) -> progress seed live tail.

Theorem no_untracked_debt seed live pending :
  progress seed live pending -> tracked live pending.
Proof.
  intro H. induction H as [s |s l p n _ IH E|s l x tl _ IH A];
    intros y Y; [now right| |].
  - destruct (E y Y); auto.
  - destruct (IH y Y) as [R|[<-|T]]; auto.
Qed.

Theorem activation seed live common retained :
  progress seed live [] -> live <> [] ->
  protected common (by_members [] :: cuts) = true ->
  jointly_covered common retained = true ->
  Forall admitted live /\ jointly_covered common (next_view live :: retained) = true.
Proof.
  intros P NE C Old.
  assert (All : forall x, In x live -> ready x).
  { intros x H. destruct (no_untracked_debt _ _ _ P x H) as [R|[]]; exact R. }
  split.
  - apply Forall_forall. intros x H. exact (proj1 (All x H)).
  - apply exact_shared_obligations. intros v [<-|V] cut L.
    + split.
      * unfold protected in C. rewrite forallb_forall in C. now apply C.
      * unfold complete. apply andb_true_iff. split.
        -- destruct live; [contradiction|reflexivity].
        -- apply forallb_forall. intros d H. apply in_map_iff in H as [x [<- X]].
           exact (proj2 (All x X) cut L).
    + exact (proj1 (exact_shared_obligations _ _) Old v V cut L).
Qed.
End Transition.

Print Assumptions no_untracked_debt.
Print Assumptions activation.
