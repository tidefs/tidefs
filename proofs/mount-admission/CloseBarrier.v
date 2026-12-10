(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Require Import List.
Import ListNotations.

(* One page of one inode with no concurrent writer or background barrier.
   FLUSH can push bytes but cannot retire dirty ownership. FSYNC success
   covers the page; failure provides no such evidence. *)
Inductive op := Write | CloseFlush | SyncOK | SyncError.
Definition after (dirty : bool) (e : op) :=
  match e with Write => true | SyncOK => false | _ => dirty end.
Lemma dirty_retires_only_on_success e : after true e = false <-> e = SyncOK.
Proof. destruct e; simpl; intuition congruence. Qed.
Lemma close_preserves_owner dirty : after dirty CloseFlush = dirty.
Proof. reflexivity. Qed.
Example close_then_sync :
  fold_left after [Write; CloseFlush] false = true /\
  fold_left after [Write; CloseFlush; SyncOK] false = false.
Proof. auto. Qed.

(* The supervisor has joined the original root FUSE session. The root
   engine stays in custody until final Pool close. A clean underwidth
   mirror can sync already selected state but cannot start a publication.
   [quiescent] inventories filesystem mutation; [reclaim_retained] also
   requires no unpublished queue change or deferred trim. Media sync is an
   external result, not a proof of persistence. *)
Inductive RootDrain := CommitAndSync | SyncRetainingReclaim | RefuseDrain.

Definition select_root_drain (has_width quiescent : bool) : RootDrain :=
  if has_width then CommitAndSync
  else if quiescent then SyncRetainingReclaim else RefuseDrain.

Definition root_drained (plan : RootDrain)
    (committed reclaim_retained synced : bool) : bool :=
  match plan with
  | CommitAndSync => andb committed synced
  | SyncRetainingReclaim => andb reclaim_retained synced
  | RefuseDrain => false
  end.

Theorem underwidth_root_drain_does_not_publish quiescent :
  select_root_drain false quiescent <> CommitAndSync.
Proof. destruct quiescent; discriminate. Qed.

Theorem underwidth_root_drain_requires_quiescence_and_barrier
    quiescent committed reclaim_retained synced :
  root_drained (select_root_drain false quiescent)
    committed reclaim_retained synced = true <->
  quiescent = true /\ reclaim_retained = true /\ synced = true.
Proof. destruct quiescent, reclaim_retained, synced; simpl; intuition congruence. Qed.

Theorem full_width_root_drain_requires_commit_and_barrier
    quiescent committed reclaim_retained synced :
  root_drained (select_root_drain true quiescent)
    committed reclaim_retained synced = true <-> committed = true /\ synced = true.
Proof. destruct committed, synced; simpl; intuition congruence. Qed.
