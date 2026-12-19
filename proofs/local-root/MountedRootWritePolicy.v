(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The retained root owner carries the explicit mount-level sync choice.
   A named attachment has no such root policy. This model does not cover
   descriptor flags, mapping writeback, or the implementation of the barrier. *)
Definition synchronous_mount (saved_root_sync : option bool) : bool :=
  match saved_root_sync with Some enabled => enabled | None => false end.

Inductive write_reply := ReadOnly | Deferred | Confirmed | BarrierError.
Definition reply saved_root_sync (read_only barrier_ok : bool) :=
  if read_only then ReadOnly else
    if synchronous_mount saved_root_sync then
      if barrier_ok then Confirmed else BarrierError
    else Deferred.

Theorem remounted_sync_write_requires_completed_barrier barrier_ok :
  reply (Some true) false barrier_ok = Confirmed <-> barrier_ok = true.
Proof. destruct barrier_ok; simpl; intuition discriminate. Qed.

Theorem remounted_sync_write_propagates_barrier_error :
  reply (Some true) false false = BarrierError.
Proof. reflexivity. Qed.

Theorem mount_sync_does_not_change_named_or_read_only_attachments barrier_ok saved :
  reply None false barrier_ok = Deferred /\ reply saved true barrier_ok = ReadOnly.
Proof. split; reflexivity. Qed.

Print Assumptions remounted_sync_write_requires_completed_barrier.
Print Assumptions remounted_sync_write_propagates_barrier_error.
Print Assumptions mount_sync_does_not_change_named_or_read_only_attachments.
