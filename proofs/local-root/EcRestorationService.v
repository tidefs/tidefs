(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Conditional guarantees for one named loss history. The caller attests
   complete work and resource coverage, exact selected scope, and safe
   foreground and recovery floors. Space and placement have separate gates. *)
Record axis := Axis { demand : nat; reserved : nat }.
Definition axes_fit (axes : list axis) :=
  forallb (fun a => demand a <=? reserved a) axes.

(* For the first certificate, phases run in order, even if some could
   overlap. Phase bounds include reserved-service wait. The epochs start
   at the declared loss cut, not at an arbitrary retry. *)
Definition duration (phases : list nat) := fold_right Nat.add 0 phases.
Definition deadline_fits exact complete funded healthy floors elapsed limit axes phases :=
  exact && complete && funded && healthy && floors && axes_fit axes &&
  (elapsed + duration phases <=? limit).

Theorem certificate_requires_current_complete_funded_scope
    exact complete funded healthy floors elapsed limit axes phases :
  deadline_fits exact complete funded healthy floors elapsed limit axes phases = true ->
  exact = true /\ complete = true /\ funded = true /\ healthy = true /\ floors = true.
Proof. unfold deadline_fits. rewrite !andb_true_iff. tauto. Qed.

Theorem one_short_resource_refuses exact complete funded healthy floors elapsed limit axes phases a :
  In a axes -> reserved a < demand a ->
  deadline_fits exact complete funded healthy floors elapsed limit axes phases = false.
Proof.
  intros Member Short. apply Bool.not_true_is_false. intro H.
  unfold deadline_fits in H. apply andb_true_iff in H as [H _].
  apply andb_true_iff in H as [_ Fit].
  unfold axes_fit in Fit. rewrite forallb_forall in Fit.
  specialize (Fit a Member). apply Nat.leb_le in Fit. lia.
Qed.

Lemma phase_bounds_sum actual bounds :
  Forall2 le actual bounds -> duration actual <= duration bounds.
Proof. intro H. induction H; simpl; lia. Qed.

Theorem serial_certificate_covers_elapsed_and_remaining
    exact complete funded healthy floors elapsed limit axes bounds actual :
  deadline_fits exact complete funded healthy floors elapsed limit axes bounds = true ->
  Forall2 le actual bounds -> elapsed + duration actual <= limit.
Proof.
  intros Fit Bound. unfold deadline_fits in Fit.
  apply andb_true_iff in Fit as [_ Time]. apply Nat.leb_le in Time.
  apply phase_bounds_sum in Bound. lia.
Qed.

Theorem old_scope_cannot_certify complete funded healthy floors elapsed limit axes phases :
  deadline_fits false complete funded healthy floors elapsed limit axes phases = false.
Proof. reflexivity. Qed.

(* Budgeting or even a terminal provider result is not selected repair. *)
Definition settle (complete verified selected : bool) := complete && verified && selected.
Theorem unselected_work_cannot_settle complete verified : settle complete verified false = false.
Proof. unfold settle. apply andb_false_r. Qed.

Example each_resource_fits_but_dependency_chain_misses :
  axes_fit [Axis 4 5; Axis 4 5; Axis 3 5] = true /\
  deadline_fits true true true true true 0 10
    [Axis 4 5; Axis 4 5; Axis 3 5] [4; 4; 3] = false.
Proof. split; reflexivity. Qed.

Example retry_does_not_get_a_new_deadline :
  deadline_fits true true true true true 3 10 [Axis 1 5] [8] = false.
Proof. reflexivity. Qed.

Example distinct_sinks_do_not_duplicate_common_read_service :
  let local := [Axis 3 4; Axis 3 4] in
  axes_fit local = true /\ axes_fit (Axis (3 + 3) 5 :: local) = false.
Proof. split; reflexivity. Qed.

Print Assumptions certificate_requires_current_complete_funded_scope.
Print Assumptions one_short_resource_refuses.
Print Assumptions serial_certificate_covers_elapsed_and_remaining.
Print Assumptions old_scope_cannot_certify.
Print Assumptions unselected_work_cannot_settle.
