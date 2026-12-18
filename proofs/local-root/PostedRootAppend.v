(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The provider may transfer the exact bytes but it has no selection
   authority. The owner checks the witness and performs both barriers. *)
Inductive phase := Pending | Received | Prepared | Selected | Fenced.
Inductive status := Waiting | Exact | Lost.

Definition rejoin (s : status) (same_owner_tail : bool) :=
  if same_owner_tail then
    match s with Waiting => Pending | Exact => Received | Lost => Fenced end
  else Fenced.

Definition prepare (p : phase) stop_before barrier stop_after witness prefix :=
  match p with
  | Received => if stop_before && barrier && stop_after && witness && prefix
                then Prepared else Fenced
  | _ => p
  end.

Definition select (p : phase) (durable_normals : bool) :=
  match p with
  | Prepared => if durable_normals then Selected else Fenced
  | _ => p
  end.

Theorem no_selection_without_exact_status_and_both_barriers
    s exact stop_before barrier stop_after witness prefix durable_normals :
  select (prepare (rejoin s exact) stop_before barrier stop_after witness prefix) durable_normals = Selected ->
  s = Exact /\ exact = true /\ stop_before = true /\ barrier = true /\
  stop_after = true /\ witness = true /\ prefix = true /\ durable_normals = true.
Proof.
  destruct s, exact, stop_before, barrier, stop_after, witness, prefix, durable_normals;
    simpl; intros; try discriminate; repeat split.
Qed.

Theorem late_success_cannot_select_after_loss stop_before barrier stop_after witness prefix durable_normals :
  select (prepare (rejoin Lost true) stop_before barrier stop_after witness prefix) durable_normals = Fenced.
Proof. reflexivity. Qed.

Theorem no_durability_effect_from_a_nonterminal_reply stop_before barrier stop_after witness prefix durable_normals :
  select (prepare (rejoin Waiting true) stop_before barrier stop_after witness prefix) durable_normals = Pending.
Proof. reflexivity. Qed.

Print Assumptions no_selection_without_exact_status_and_both_barriers.
Print Assumptions late_success_cannot_select_after_loss.
Print Assumptions no_durability_effect_from_a_nonterminal_reply.

(* The Pool distinguishes a foreign collector, which cannot consume this
   token, from a terminal error in the actual owner's attempt. New and
   reused dependency checks are both independent of the worker reply. *)
Definition collect_checkpoint (same_owner : bool) (p : phase)
    (staged_exact reused_exact durable_normals : bool) :=
  if same_owner then
    match p with
    | Prepared => if staged_exact && reused_exact then select p durable_normals else Fenced
    | _ => p
    end
  else p.

Theorem foreign_pool_cannot_consume_the_continuation p staged reused normals :
  collect_checkpoint false p staged reused normals = p.
Proof. reflexivity. Qed.

Theorem prepared_checkpoint_requires_new_and_reused_dependencies staged reused normals :
  collect_checkpoint true Prepared staged reused normals = Selected ->
  staged = true /\ reused = true /\ normals = true.
Proof. destruct staged, reused, normals; simpl; intros; try discriminate; auto. Qed.

Theorem exact_worker_reply_is_not_dependency_verification reused normals :
  collect_checkpoint true (prepare (rejoin Exact true) true true true true true)
    false reused normals = Fenced.
Proof. reflexivity. Qed.

Print Assumptions foreign_pool_cannot_consume_the_continuation.
Print Assumptions prepared_checkpoint_requires_new_and_reused_dependencies.
Print Assumptions exact_worker_reply_is_not_dependency_verification.

(* The native turn can serve a pinned read while its sole pending selector
   obligation remains outstanding. The reactor only releases dirty admission
   on a terminal result, and only the owner may install on selection. *)
Definition serve_pinned_read (p : phase) (binding_valid : bool) :=
  (p, binding_valid).

Definition settle_native_turn (p : phase) (install_and_barrier_complete : bool) :=
  match p with
  | Selected => (true, install_and_barrier_complete)
  | Fenced => (true, false)
  | _ => (false, false)
  end.

Theorem pinned_read_does_not_finish_the_waiting_fsync binding installed :
  settle_native_turn (fst (serve_pinned_read Pending binding)) installed = (false, false).
Proof. reflexivity. Qed.

Theorem native_fsync_requires_selection_and_local_install p installed :
  snd (settle_native_turn p installed) = true -> p = Selected /\ installed = true.
Proof. destruct p, installed; simpl; intros; try discriminate; auto. Qed.

Print Assumptions pinned_read_does_not_finish_the_waiting_fsync.
Print Assumptions native_fsync_requires_selection_and_local_install.
