(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith.

Inductive Barrier := Full | Data.
Inductive Result := Written (n : nat) | Error (errno : nat).

(* Preserve existing buffered zero-length processing. Direct writes with
   no accepted bytes, failed writes, and asynchronous writes need no barrier. *)
Definition requested_barrier direct mode result : option Barrier :=
  match result with
  | Error _ => None
  | Written n => if direct && (n =? 0) then None else mode
  end.

Definition finish direct mode result (sync_error : Barrier -> option nat) :=
  match requested_barrier direct mode result with
  | None => result
  | Some barrier =>
      match sync_error barrier with Some e => Error e | None => result end
  end.

Theorem positive_write_selects_same_barrier direct mode n :
  requested_barrier direct (Some mode) (Written (S n)) = Some mode.
Proof. destruct direct; reflexivity. Qed.

Theorem synchronous_success_requires_barrier_success direct mode n sync_error :
  finish direct (Some mode) (Written (S n)) sync_error = Written (S n) ->
  sync_error mode = None.
Proof.
  unfold finish. rewrite positive_write_selects_same_barrier.
  destruct (sync_error mode); congruence.
Qed.

Theorem synchronous_failure_is_returned direct mode n sync_error e :
  sync_error mode = Some e ->
  finish direct (Some mode) (Written (S n)) sync_error = Error e.
Proof. unfold finish. rewrite positive_write_selects_same_barrier. intros ->. reflexivity. Qed.

Theorem direct_async_write_needs_no_barrier n :
  requested_barrier true None (Written n) = None.
Proof. destruct n; reflexivity. Qed.

Theorem direct_empty_write_needs_no_barrier mode :
  requested_barrier true mode (Written 0) = None.
Proof. reflexivity. Qed.

Theorem write_error_is_returned direct mode e sync_error :
  finish direct mode (Error e) sync_error = Error e.
Proof. reflexivity. Qed.
