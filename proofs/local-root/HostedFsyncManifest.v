(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive Custody := Local | Posted | Terminal.
Definition may_release (s : Custody) :=
  match s with Posted => false | _ => true end.
Definition may_consume (s : Custody) (receipt frame birth : bool) :=
  match s with Terminal => receipt && frame && birth | _ => false end.

Theorem no_release_before_terminal : may_release Posted = false.
Proof. reflexivity. Qed.

Theorem verified_completion_requires_live_birth s receipt frame birth :
  may_consume s receipt frame birth = true ->
  s = Terminal /\ receipt = true /\ frame = true /\ birth = true.
Proof. destruct s, receipt, frame, birth; simpl; tauto || discriminate. Qed.

Print Assumptions no_release_before_terminal.
Print Assumptions verified_completion_requires_live_birth.

(* The provider ticket caps pinned read frames, not dirty images. The
   existing write credit may already be occupied by an independent close. *)
Definition manifest_work (s : Custody) :=
  match s with Posted | Terminal => true | Local => false end.
Definition may_admit_write (write_credit_in_use : bool) :=
  negb write_credit_in_use.
Definition may_materialize (s : Custody) (write_credit attested : bool) :=
  match s with Terminal => write_credit && attested | _ => false end.

Theorem posted_read_allows_independent_close :
  manifest_work Posted = true /\ may_admit_write false = true.
Proof. reflexivity || (split; reflexivity). Qed.

Theorem resumption_requires_terminal_write_credit_and_exact_mount s write_credit attested :
  may_materialize s write_credit attested = true ->
  s = Terminal /\ write_credit = true /\ attested = true.
Proof. destruct s, write_credit, attested; simpl; tauto || discriminate. Qed.

Print Assumptions posted_read_allows_independent_close.
Print Assumptions resumption_requires_terminal_write_credit_and_exact_mount.

From Stdlib Require Import List Arith.
Import ListNotations.

(* Queue entries contain only a reply and request identity. Selecting the
   next request, not enqueuing it, grants permission to try a raw lease. *)
Definition enqueue_sync {A} (limit : nat) (q : list A) (request : A) :=
  if length q <? limit then Some (q ++ [request]) else None.
Definition select_sync {A} (active : bool) (q : list A) :=
  if active then None else hd_error q.

Theorem queued_sync_is_bounded {A} limit (q queued : list A) request :
  enqueue_sync limit q request = Some queued -> length queued <= limit.
Proof.
  unfold enqueue_sync; destruct (length q <? limit) eqn:H; try discriminate.
  inversion 1; subst; rewrite length_app; simpl; apply Nat.ltb_lt in H.
  now rewrite Nat.add_1_r.
Qed.

Theorem active_sync_owns_the_only_post {A} (q : list A) :
  select_sync true q = None.
Proof. reflexivity. Qed.

Theorem failed_or_successful_retirement_promotes_head {A} (head : A) tail :
  select_sync false (head :: tail) = Some head.
Proof. reflexivity. Qed.

Print Assumptions queued_sync_is_bounded.
Print Assumptions active_sync_owns_the_only_post.
Print Assumptions failed_or_successful_retirement_promotes_head.
