(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Lia.

(* One Pool's serialized administrative root history. A creation allocates the
   next durable generation with the catalog entry. Rename and destroy keep
   advancing the Pool generation. Bounds and exact recovery of the selected
   root are adapter premises. No retired-id table is needed for this namespace. *)
Definition named_id (pool_namespace predecessor : nat) :=
  (pool_namespace, S predecessor).

Theorem newer_creation_cannot_reuse_id pool old next :
  old < next -> named_id pool old <> named_id pool next.
Proof. unfold named_id; intros H E; injection E; lia. Qed.

Definition recover_generation (predecessor : nat) (selected : bool) :=
  if selected then S predecessor else predecessor.

Theorem selected_create_cannot_reuse_id_on_retry pool previous :
  named_id pool previous <> named_id pool (recover_generation previous true).
Proof. apply newer_creation_cannot_reuse_id; simpl; lia. Qed.

Theorem no_named_id_is_reserved_root pool previous :
  named_id pool previous <> (0, 0).
Proof. discriminate. Qed.

Print Assumptions newer_creation_cannot_reuse_id.
Print Assumptions selected_create_cannot_reuse_id_on_retry.
Print Assumptions no_named_id_is_reserved_root.
