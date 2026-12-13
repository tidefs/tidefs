(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool PeanoNat.

(* The adapter plans the whole list against a copy, not the live flags.
   Admission grants one writer only after the plan succeeds. *)
Definition writer_admitted (has_claim : bool) (accepted_steps : list bool) :=
  has_claim && forallb (fun step => step) accepted_steps.

Theorem rejected_step_refuses_the_whole_strategy claim steps :
  In false steps -> writer_admitted claim steps = false.
Proof.
  intros rejected.
  destruct (writer_admitted claim steps) eqn:admitted; [|reflexivity].
  unfold writer_admitted in admitted.
  apply andb_true_iff in admitted as [_ all].
  apply forallb_forall with (x := false) in all; [discriminate|exact rejected].
Qed.

Print Assumptions rejected_step_refuses_the_whole_strategy.

(* An empty request is an inspection, even under an otherwise valid claim. *)
Definition edit_admits_writer claim steps :=
  match steps with nil => false | _ => writer_admitted claim steps end.

Theorem no_strategy_edits_cannot_activate_a_writer claim :
  edit_admits_writer claim nil = false.
Proof. reflexivity. Qed.

Print Assumptions no_strategy_edits_cannot_activate_a_writer.

(* On an already mounted owner, a rejected plan must retain the previous
   visible values as well as avoiding publication. This does not model an
   I/O error after an accepted plan reaches persistence. *)
Definition install_staged_flags {Flags : Type} (previous proposed : Flags)
    (accepted_steps : list bool) :=
  if forallb (fun step => step) accepted_steps then proposed else previous.

Theorem rejected_live_strategy_keeps_visible_flags {Flags : Type}
    (previous proposed : Flags) steps :
  In false steps -> install_staged_flags previous proposed steps = previous.
Proof.
  intros rejected. unfold install_staged_flags.
  pose proof (rejected_step_refuses_the_whole_strategy true steps rejected) as refusal.
  cbn in refusal. rewrite refusal. reflexivity.
Qed.

Print Assumptions rejected_live_strategy_keeps_visible_flags.

(* Persistence can fail after modifying one of several storage objects. Model
   only the live view and fence; no atomic cold recovery is assumed. *)
Inductive FeaturePersistence := BeforeWriteRefusal | Confirmed | Uncertain.
Definition complete_live_edit {Flags : Type} (previous proposed : Flags)
    (outcome : FeaturePersistence) : Flags * bool :=
  match outcome with
  | BeforeWriteRefusal => (previous, false)
  | Confirmed => (proposed, false)
  | Uncertain => (previous, true)
  end.

Theorem uncertain_feature_persistence_retains_live_view_and_fences
    {Flags : Type} (previous proposed : Flags) :
  complete_live_edit previous proposed Uncertain = (previous, true).
Proof. reflexivity. Qed.

Print Assumptions uncertain_feature_persistence_retains_live_view_and_fences.

(* The read-only and writable opens both select the requested filesystem.
   Revalidation precedes installation, which is scoped to the mounted ID. *)
Definition named_strategy_install {Flags : Type} claim steps
    admitted recovered mounted (previous : nat -> Flags) (proposed : Flags) :=
  fun id =>
    if edit_admits_writer claim steps && Nat.eqb admitted recovered
      && Nat.eqb recovered mounted && Nat.eqb id mounted
    then proposed else previous id.

Theorem named_strategy_cannot_change_a_sibling {Flags : Type}
    claim steps admitted recovered mounted (previous : nat -> Flags) proposed id :
  id <> admitted ->
  named_strategy_install claim steps admitted recovered mounted previous proposed id = previous id.
Proof.
  intros H. unfold named_strategy_install.
  destruct (edit_admits_writer claim steps), (Nat.eqb admitted recovered) eqn:A,
    (Nat.eqb recovered mounted) eqn:R, (Nat.eqb id mounted) eqn:I; cbn; try reflexivity.
  apply Nat.eqb_eq in A, R, I. congruence.
Qed.

Theorem named_strategy_refuses_replaced_identity {Flags : Type}
    claim steps admitted recovered mounted (previous : nat -> Flags) proposed id :
  admitted <> recovered ->
  named_strategy_install claim steps admitted recovered mounted previous proposed id = previous id.
Proof.
  intros H. unfold named_strategy_install.
  apply Nat.eqb_neq in H. rewrite H. now destruct (edit_admits_writer claim steps).
Qed.

Print Assumptions named_strategy_cannot_change_a_sibling.
Print Assumptions named_strategy_refuses_replaced_identity.
