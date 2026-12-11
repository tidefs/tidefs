(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* A transport failure may conceal a committed rename. No subsequent
   namespace operation may start while the exact pending request is unresolved. *)
Inductive state := Idle | Pending | Closed.
Definition may_observe s := match s with Idle => true | _ => false end.
Definition may_start s := may_observe s.
Definition resolve s exact quorum :=
  match s with Pending => if exact && quorum then Idle else Pending | other => other end.
Definition may_return s unmounted := match s with Idle => unmounted | _ => false end.
Theorem pending_blocks_observation_and_return unmounted :
  may_observe Pending = false /\ may_start Pending = false /\ may_return Pending unmounted = false.
Proof. repeat split. Qed.
Theorem unused_unmounted_queue_may_return : may_return Idle true = true.
Proof. reflexivity. Qed.
Theorem pending_resolves_only_after_exact_quorum exact quorum :
  resolve Pending exact quorum = Idle -> exact = true /\ quorum = true.
Proof. simpl. destruct (exact && quorum) eqn:E; [now apply andb_true_iff in E|discriminate]. Qed.

(* The adapter captures the previously verified ordered rows at open. The
   existing DirectoryPage theorems apply only after fresh admission. *)
Definition directory_rows {A} s majority (captured : list A) :=
  if may_observe s && majority then Some captured else None.
Theorem directory_reply_is_captured {A} s majority (capture reply : list A) :
  directory_rows s majority capture = Some reply ->
  s = Idle /\ majority = true /\ reply = capture.
Proof. destruct s, majority; simpl; try discriminate. intros [= <-]. auto. Qed.
Theorem minority_never_serves_directory {A} s (capture : list A) :
  directory_rows s false capture = None.
Proof. now destruct s. Qed.

(* A reservation is accounting only: it neither authenticates a capture
   nor permits an existing handle to answer after a quorum loss. *)
Definition retain_capture confirmed reserved fits delivered :=
  confirmed && reserved && fits && delivered.

Theorem configured_capture_needs_quorum_and_cell q cell fits sent :
  retain_capture q cell fits sent = true -> q = true /\ cell = true.
Proof. destruct q, cell, fits, sent; simpl; intuition discriminate. Qed.

Theorem failed_open_reply_retains_no_capture q cell fits :
  retain_capture q cell fits false = false.
Proof. destruct q, cell, fits; reflexivity. Qed.

Print Assumptions configured_capture_needs_quorum_and_cell.
Print Assumptions failed_open_reply_retains_no_capture.

(* File and directory sync share the exact retry and final barrier. A
   directory capture is only a handle check here, never a durability token. *)
Definition directory_sync live s exact retry_majority barrier_majority :=
  live && may_observe (resolve s exact retry_majority) && barrier_majority.

Theorem directory_sync_requires_live_handle_and_fresh_barrier live s exact retry majority :
  directory_sync live s exact retry majority = true -> live = true /\ majority = true.
Proof.
  unfold directory_sync. intro H. apply andb_true_iff in H as [H M].
  apply andb_true_iff in H as [L _]. now split.
Qed.

Theorem pending_directory_sync_requires_exact_quorum live exact retry majority :
  directory_sync live Pending exact retry majority = true -> exact = true /\ retry = true.
Proof.
  unfold directory_sync; cbn. destruct (exact && retry) eqn:E.
  - intro H. now apply andb_true_iff in E.
  - rewrite andb_false_r. discriminate.
Qed.
