(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import AdaptiveServingPlacement.
Import ListNotations.

(* One (resource or demand cohort, context generation) per affected entry.
   The owner supplies a complete footprint, including shared bottlenecks
   and beneficiaries. Only changes that affect an entry bump its generation. *)
Definition context := list (nat * nat).
Definition current (live : nat -> nat) (recorded : context) :=
  forallb (fun row => live (fst row) =? snd row) recorded.

Definition may_add margin live recorded complete_footprint no_conflicting_trial trial :=
  complete_footprint && no_conflicting_trial && current live recorded &&
  earns_payback margin trial.

Theorem added_action_needs_marginal_evidence margin live recorded complete quiet trial :
  may_add margin live recorded complete quiet trial = true ->
  complete = true /\ quiet = true /\ current live recorded = true /\
  earns_payback margin trial = true.
Proof. unfold may_add. rewrite !andb_true_iff. tauto. Qed.

Theorem a_changed_incumbent_invalidates_its_shared_evidence margin live recorded resource old complete quiet trial :
  In (resource, old) recorded -> live resource <> old ->
  may_add margin live recorded complete quiet trial = false.
Proof.
  intros I Changed. apply Bool.not_true_is_false. intro Allowed.
  apply added_action_needs_marginal_evidence in Allowed as [_ [_ [H _]]].
  apply forallb_forall with (x := (resource, old)) in H; auto.
  simpl in H. now apply Nat.eqb_eq in H.
Qed.

Theorem unrelated_change_does_not_invalidate_evidence margin live next recorded complete quiet trial :
  (forall resource gen, In (resource, gen) recorded -> live resource = next resource) ->
  may_add margin live recorded complete quiet trial = may_add margin next recorded complete quiet trial.
Proof.
  intro Same. unfold may_add. assert (C : current live recorded = current next recorded).
  { unfold current. apply Bool.eq_true_iff_eq. rewrite !forallb_forall.
    split; intros H [id gen] I; simpl in *.
    - rewrite <- (Same id gen I). now apply (H (id, gen)).
    - rewrite (Same id gen I). now apply (H (id, gen)). }
  now rewrite C.
Qed.

(* The paired arms keep incumbents fixed. The same candidate can reduce
   wait from 100 to 60 alone, but only from 60 to 58 with incumbents. *)
Example two_solo_wins_do_not_earn_joint_admission :
  let alone := TrialWindow true true true 100 60 5 in
  let alongside := TrialWindow true true true 60 58 5 in
  earns_payback 1 alone = true /\ may_add 1 (fun _ => 1) [(1, 1)] true true alongside = false.
Proof. split; reflexivity. Qed.

Example stale_solo_measurement_refused_even_if_reused_unchanged :
  let alone := TrialWindow true true true 100 60 5 in
  may_add 1 (fun _ => 2) [(1, 1)] true true alone = false.
Proof. reflexivity. Qed.

Print Assumptions added_action_needs_marginal_evidence.
Print Assumptions a_changed_incumbent_invalidates_its_shared_evidence.
Print Assumptions unrelated_change_does_not_invalidate_evidence.
