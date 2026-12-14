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

(* One row per shared resource. Spent service does not return on
   collection; remaining provider work is charged separately. Use the
   service budget's accounting window, not a window started by switching. *)
Record changed_axis := ChangedAxis {
  spent : nat; outstanding : nat; proposed : nat; capacity : nat
}.

Definition changed_charge a := Axis (spent a + outstanding a + proposed a) (capacity a).

Definition switch_bound exact complete funded healthy floors elapsed limit axes collect_wait phases :=
  deadline_fits exact complete funded healthy floors elapsed limit
    (map changed_charge axes) (collect_wait :: phases).

Theorem switch_cannot_drop_carried_charge
    exact complete funded healthy floors elapsed limit axes wait phases a :
  In a axes -> capacity a < spent a + outstanding a + proposed a ->
  switch_bound exact complete funded healthy floors elapsed limit axes wait phases = false.
Proof.
  intros Member Short. unfold switch_bound.
  apply one_short_resource_refuses with (a := changed_charge a).
  - apply in_map. exact Member.
  - exact Short.
Qed.

Theorem switch_keeps_the_original_clock_and_collection_wait
    exact complete funded healthy floors elapsed limit axes wait phases :
  switch_bound exact complete funded healthy floors elapsed limit axes wait phases = true ->
  elapsed + wait + duration phases <= limit.
Proof.
  unfold switch_bound, deadline_fits. intros H.
  apply andb_true_iff in H as [_ Time]. apply Nat.leb_le in Time. simpl in Time. lia.
Qed.

Example an_alternate_route_cannot_reuse_credit_on_the_shared_link :
  switch_bound true true true true true 2 10 [ChangedAxis 2 1 4 6] 1 [3] = false.
Proof. reflexivity. Qed.

Example collection_does_not_refund_spent_service :
  switch_bound true true true true true 3 10 [ChangedAxis 3 0 4 6] 0 [3] = false.
Proof. reflexivity. Qed.

Example a_funded_route_can_miss_the_deadline_while_collecting :
  switch_bound true true true true true 5 10 [ChangedAxis 1 1 3 6] 0 [4] = true /\
  switch_bound true true true true true 5 10 [ChangedAxis 1 1 3 6] 2 [4] = false.
Proof. split; reflexivity. Qed.

(* Even a route with sufficient resources and time cannot issue while
   the old same-stripe reads remain in flight. *)
Definition may_issue_replacement_reads old_collected revised_grant := old_collected && revised_grant.

Theorem no_duplicate_stripe_reads_without_collection grant :
  may_issue_replacement_reads false grant = false.
Proof. reflexivity. Qed.

Print Assumptions certificate_requires_current_complete_funded_scope.
Print Assumptions one_short_resource_refuses.
Print Assumptions serial_certificate_covers_elapsed_and_remaining.
Print Assumptions old_scope_cannot_certify.
Print Assumptions unselected_work_cannot_settle.
Print Assumptions switch_cannot_drop_carried_charge.
Print Assumptions switch_keeps_the_original_clock_and_collection_wait.
Print Assumptions no_duplicate_stripe_reads_without_collection.
