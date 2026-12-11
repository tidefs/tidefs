(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.

(* Quiescence excludes uncommitted namespace, data, and writeback. The
   additional trim condition and strict comparison bind the in-memory
   obligations to the selected, readable queue. Joining the carriers and
   actually making the selected state durable are runtime obligations. *)
Definition may_retain quiescent complete_mirror no_deferred_trims exact_queue :=
  quiescent && complete_mirror && no_deferred_trims && exact_queue.

Definition may_export quiescent complete_mirror no_deferred_trims exact_queue
    healthy owner_sync :=
  may_retain quiescent complete_mirror no_deferred_trims exact_queue
  && healthy && owner_sync.

Theorem retain_requires_quiescent_exact_queue quiet mirror trims exact healthy sync :
  may_export quiet mirror trims exact healthy sync = true ->
  quiet = true /\ mirror = true /\ trims = true /\ exact = true /\
  healthy = true /\ sync = true.
Proof. unfold may_export, may_retain. repeat rewrite andb_true_iff. tauto. Qed.

Definition export_queue {K : Type} eligible healthy synced (selected : list K) :=
  if eligible && healthy && synced then Some selected else None.

Theorem retaining_export_keeps_all_selected_obligations K eligible healthy sync
    (selected recovered : list K) :
  export_queue eligible healthy sync selected = Some recovered -> recovered = selected.
Proof. unfold export_queue; destruct (eligible && healthy && sync); congruence. Qed.

Theorem retaining_export_refuses_failed_barrier K eligible healthy (selected : list K) :
  export_queue eligible healthy false selected = None.
Proof. unfold export_queue. now rewrite andb_false_r. Qed.

Print Assumptions retain_requires_quiescent_exact_queue.
Print Assumptions retaining_export_keeps_all_selected_obligations.
Print Assumptions retaining_export_refuses_failed_barrier.
