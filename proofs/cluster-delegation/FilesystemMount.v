(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.
Require FilesystemApply.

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

(* History, not authority. An inode check cannot submit an edit. A write
   blocked by an earlier pending request must not be attributed to this one.
   [route] abstracts the optional voter slot and error class, never operands. *)
Inductive write_step := InodeCheck | EditStep.
Record write_failure := Failure { step : write_step; pending_at_error : bool;
                                  route : option (nat * nat) }.
Definition remember_write (prior : option write_failure) before after at_step eio failed_route :=
  match prior, before, eio with
  | None, Idle, true =>
      match at_step, after with
      | InodeCheck, Idle => Some (Failure InodeCheck false failed_route)
      | EditStep, Pending => Some (Failure EditStep true failed_route)
      | EditStep, Idle => Some (Failure EditStep false failed_route)
      | _, _ => None
      end
  | _, _, _ => prior
  end.

Theorem first_write_failure_sticks first before after at_step eio r :
  remember_write (Some first) before after at_step eio r = Some first.
Proof. reflexivity. Qed.
Theorem write_report_pending_exact before after at_step eio r recorded :
  remember_write None before after at_step eio r = Some recorded ->
  before = Idle /\ eio = true /\ step recorded = at_step /\ route recorded = r /\
  (pending_at_error recorded = true <-> at_step = EditStep /\ after = Pending).
Proof.
  destruct before, after, at_step, eio; simpl; try discriminate;
    intros [= <-]; simpl; intuition discriminate.
Qed.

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

(* A forwarded SYNCFS has no handle. It runs the same queue barrier. A
   kernel-only return, even zero, supplies no owner result (None). *)
Definition mount_sync negotiated delivered s exact retry majority :=
  if negotiated && delivered then Some (directory_sync true s exact retry majority)
  else None.

Theorem pending_mount_sync_exact negotiated delivered exact retry majority :
  mount_sync negotiated delivered Pending exact retry majority = Some true <->
  negotiated = true /\ delivered = true /\ exact = true /\ retry = true /\ majority = true.
Proof.
  destruct negotiated, delivered, exact, retry, majority; simpl; intuition discriminate.
Qed.

Theorem mount_sync_refuses_minority s exact retry :
  mount_sync true true s exact retry false = Some false.
Proof. unfold mount_sync, directory_sync. now rewrite andb_false_r. Qed.

(* Linux did not receive a size change. Only resolution of the outstanding
   edit as a committed refusal can lift the fence. A later barrier alone
   cannot repair a stale kernel size, even if it succeeds. *)
Definition clear_size_fence s (decision : option bool) :=
  match s, decision with
  | Pending, Some false => true
  | _, _ => false
  end.

Theorem size_fence_lift_requires_unchanged_root s committed exact choice prior next root decision :
  FilesystemApply.apply_space_decision committed exact choice prior next = (root, decision) ->
  clear_size_fence s decision = true ->
  s = Pending /\ committed = true /\ exact = true /\
  choice = FilesystemApply.RefuseEdit /\ root = prior.
Proof.
  destruct s, decision as [[|]|]; simpl; try discriminate.
  intros H _. split; [reflexivity|].
  eapply FilesystemApply.storage_full_requires_committed_exact_decision. exact H.
Qed.

Theorem pending_no_space_clears_size_fence prior next :
  clear_size_fence Pending (snd (FilesystemApply.apply_space_decision
    true true FilesystemApply.RefuseEdit prior next)) = true.
Proof. reflexivity. Qed.
