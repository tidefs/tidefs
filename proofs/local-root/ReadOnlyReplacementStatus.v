(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Inputs are observations of the admitted labels on opened handles. The
   model does not establish label decoding or synchronization on media. *)
Record Evidence := {
  exact_pool : bool;
  terminal : bool;
  stable : bool;
  exact_epoch_and_roster : bool;
  all_members_open : bool;
  exact_opened_successor : bool
}.

Definition reports_completion (e : Evidence) :=
  exact_pool e && terminal e && stable e && exact_epoch_and_roster e &&
  all_members_open e && exact_opened_successor e.

Theorem completed_status_requires_exact_opened_successor : forall e,
  reports_completion e = true <->
    exact_pool e = true /\ terminal e = true /\ stable e = true /\
    exact_epoch_and_roster e = true /\ all_members_open e = true /\
    exact_opened_successor e = true.
Proof.
  intros [p t s r o k]. destruct p, t, s, r, o, k; cbn; intuition discriminate.
Qed.

Theorem incomplete_lifecycle_cannot_report_completion : forall e,
  terminal e = false -> reports_completion e = false.
Proof. intros [p t s r o k] H; cbn in H; subst t. now destruct p. Qed.

Print Assumptions completed_status_requires_exact_opened_successor.
Print Assumptions incomplete_lifecycle_cannot_report_completion.
