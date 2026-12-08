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
