(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.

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
