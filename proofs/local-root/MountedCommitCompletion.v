(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The adapter supplies a verified root selection. Finishing the mount's
   commit is different from selecting that root and from the caller's final
   sync barrier. A failed finish cannot roll back the selected root. *)
Record owner := Owner { selected : nat; dirty : bool; fenced : bool }.

Definition complete s (published : option nat) ok :=
  match published with
  | Some root => Owner root false (fenced s || negb ok)
  | None => s
  end.

Definition may_skip_scoped_sync s := negb (dirty s) && negb (fenced s).

Theorem failed_finish_preserves_selection_and_refuses_clean_retry s root :
  selected (complete s (Some root) false) = root /\
  may_skip_scoped_sync (complete s (Some root) false) = false.
Proof. destruct s as [before pending needs_reopen]; destruct needs_reopen; split; reflexivity. Qed.

Theorem successful_finish_preserves_the_existing_fence s root :
  fenced (complete s (Some root) true) = fenced s.
Proof. destruct s as [before pending needs_reopen]; destruct needs_reopen; reflexivity. Qed.

Theorem no_selection_does_not_add_a_post_publication_fence s ok :
  complete s None ok = s.
Proof. reflexivity. Qed.

(* Publication success revokes caller rollback before the next filesystem
   readback. A failed readback prevents mutation, not selection. *)
Definition live_after_readback (before candidate : nat) (publisher_selected : bool) :=
  if publisher_selected then candidate else before.

Definition may_mutate_after_readback publisher_selected readback_ok :=
  negb publisher_selected || readback_ok.

Theorem failed_readback_does_not_restore_the_predecessor before candidate :
  live_after_readback before candidate true = candidate /\
  may_mutate_after_readback true false = false.
Proof. split; reflexivity. Qed.

(* The foreground root is already verified. Forgetting completed entries
   in the reclaim queue is a separate publication, with its own barrier.
   The selected queue still records the entries on pre-stage capacity
   refusal. Durable handoffs can be recognized again after reopen. *)
Inductive forget_result := QueueSelected | NoSpaceBeforeStage | QueueUncertain.

Definition finish_forget (s : owner) (old_queue new_queue : nat) result :=
  match result with
  | QueueSelected => (s, new_queue)
  | NoSpaceBeforeStage => (s, old_queue)
  | QueueUncertain => (Owner (selected s) (dirty s) true, old_queue)
  end.

Theorem forget_capacity_keeps_root_queue_and_custody s old_queue new_queue :
  finish_forget s old_queue new_queue NoSpaceBeforeStage = (s, old_queue).
Proof. reflexivity. Qed.

Theorem forget_uncertainty_still_fences_without_rollback s old_queue new_queue :
  let after := fst (finish_forget s old_queue new_queue QueueUncertain) in
  fenced after = true /\ selected after = selected s.
Proof. split; reflexivity. Qed.

Print Assumptions forget_capacity_keeps_root_queue_and_custody.
Print Assumptions forget_uncertainty_still_fences_without_rollback.
