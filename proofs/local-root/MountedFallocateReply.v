(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* One extending mode-zero FALLOCATE before its reply. The engine may
   accept or refuse it. On a local Linux Writeback callback the kernel
   owns the size transition and can still be waiting for this reply. *)
Definition kernel_owns_growth linux host guest writeback :=
  linux && host && negb guest && writeback.

Definition grow_reply_actions linux host guest writeback accepted :=
  (accepted, accepted && negb (kernel_owns_growth linux host guest writeback)).

Theorem writeback_growth_reconciles_daemon_without_page_notify :
  grow_reply_actions true true false true true = (true, false).
Proof. reflexivity. Qed.

Theorem refusal_has_no_cache_actions linux host guest writeback :
  grow_reply_actions linux host guest writeback false = (false, false).
Proof. reflexivity. Qed.

Theorem other_growth_keeps_both_actions linux host guest writeback :
  kernel_owns_growth linux host guest writeback = false ->
  grow_reply_actions linux host guest writeback true = (true, true).
Proof. unfold grow_reply_actions; now intros ->. Qed.

Print Assumptions writeback_growth_reconciles_daemon_without_page_notify.
Print Assumptions refusal_has_no_cache_actions.
Print Assumptions other_growth_keeps_both_actions.
