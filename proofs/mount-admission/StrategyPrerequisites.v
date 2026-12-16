(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.

Section Strategy.
  Context {feature : Type}.
  Variable dependencies : list (feature * feature).

  Definition admissible (enabled : feature -> bool) :=
    forallb (fun '(dependent, prerequisite) =>
      negb (enabled dependent) || enabled prerequisite) dependencies.

  Definition apply_edit previous candidate :=
    if admissible candidate then candidate else previous.

  Theorem missing_prerequisite_preserves_previous previous candidate dependent prerequisite :
    In (dependent, prerequisite) dependencies ->
    candidate dependent = true -> candidate prerequisite = false ->
    apply_edit previous candidate = previous.
  Proof.
    intros Hmember Hdependent Hprerequisite.
    unfold apply_edit. destruct (admissible candidate) eqn:Hclosed; [|reflexivity].
    unfold admissible in Hclosed. rewrite forallb_forall in Hclosed.
    specialize (Hclosed _ Hmember). cbn in Hclosed.
    rewrite Hdependent, Hprerequisite in Hclosed. discriminate.
  Qed.

  Theorem closed_final_set_is_admitted previous candidate :
    admissible candidate = true -> apply_edit previous candidate = candidate.
  Proof. intros H. unfold apply_edit. now rewrite H. Qed.
End Strategy.

Print Assumptions missing_prerequisite_preserves_previous.
Print Assumptions closed_final_set_is_admitted.
