(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Linux sets FUSE_WRITE_CACHE for a delayed page-cache write and can send
   a guessed handle. A range notification for a page under writeback may
   wait for the kernel to receive the pending WRITE reply. *)
Definition direct_write page_cache handle_direct request_direct :=
  negb page_cache && (handle_direct || request_direct).

Inductive next : Type := Reply | WaitForReply | NotifyThenReply.

Definition before_write_reply (page_writeback_held notify_range : bool) :=
  if notify_range then
    if page_writeback_held then WaitForReply else NotifyThenReply
  else Reply.

Theorem kernel_writeback_does_not_wait_for_its_own_reply handle request :
  before_write_reply true (direct_write true handle request) = Reply.
Proof. reflexivity. Qed.

Theorem guessed_direct_handle_would_wait_without_the_protocol_flag :
  before_write_reply true (direct_write false true false) = WaitForReply.
Proof. reflexivity. Qed.

Theorem explicit_direct_write_keeps_its_cache_rule handle request :
  direct_write false handle request = (handle || request).
Proof. reflexivity. Qed.

Print Assumptions kernel_writeback_does_not_wait_for_its_own_reply.
Print Assumptions guessed_direct_handle_would_wait_without_the_protocol_flag.
Print Assumptions explicit_direct_write_keeps_its_cache_rule.
