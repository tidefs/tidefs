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
