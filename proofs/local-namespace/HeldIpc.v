(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive kind := Fifo | Socket | Other.

(* MKNOD and LINK can each supply a kernel lookup for an IPC inode.
   These credits govern only the adapter's removed-attribute projection. *)
Definition ipc_credit (local_linux guest delivered : bool) (node : kind) (old : nat) :=
  match node with
  | Fifo | Socket => if local_linux && negb guest && delivered then S old else old
  | Other => old
  end.

Definition retained_after_unlink (exact_inode nlink_before refs : nat) :=
  if (nlink_before =? 1) && (0 <? refs) then Some (exact_inode, 0) else None.

Theorem delivered_ipc_entry_preserves_last_unlink node inode old :
  node <> Other ->
  retained_after_unlink inode 1 (ipc_credit true false true node old) = Some (inode, 0).
Proof. destruct node; cbn; congruence. Qed.

Theorem failed_reply_does_not_add_credit local_linux guest node old :
  ipc_credit local_linux guest false node old = old.
Proof. now destruct local_linux, guest, node. Qed.

Theorem guest_and_other_kinds_keep_prior_credit local_linux guest sent node old :
  guest = true \/ node = Other -> ipc_credit local_linux guest sent node old = old.
Proof. intros [-> | ->].
  - now destruct local_linux, node.
  - reflexivity.
Qed.

Theorem no_projection_before_last_link_or_without_lookup inode links refs :
  links <> 1 \/ refs = 0 -> retained_after_unlink inode links refs = None.
Proof.
  unfold retained_after_unlink. intros [H | ->].
  - apply Nat.eqb_neq in H. now rewrite H.
  - now rewrite andb_false_r.
Qed.

Print Assumptions delivered_ipc_entry_preserves_last_unlink.
Print Assumptions failed_reply_does_not_add_credit.
Print Assumptions guest_and_other_kinds_keep_prior_credit.
Print Assumptions no_projection_before_last_link_or_without_lookup.
