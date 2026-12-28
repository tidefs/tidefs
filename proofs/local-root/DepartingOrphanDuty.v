(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The adapter supplies the last open-handle witness. The owner checks
   current inode authority before staging the tombstone. *)
Definition nominate last writable := last && writable.
Definition may_finalize joined last zero_link := joined && last && zero_link.
Definition still_owed pending final_barrier := pending && negb final_barrier.

Theorem other_handle_blocks_nomination writable : nominate false writable = false.
Proof. reflexivity. Qed.

Theorem linked_inode_cannot_be_finalized joined last :
  may_finalize joined last false = false.
Proof. unfold may_finalize. now rewrite andb_false_r. Qed.

Theorem failed_final_barrier_keeps_duty : still_owed true false = true.
Proof. reflexivity. Qed.
