(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive entry_path := Create | Mknod | Link | Other.

(* The named regular-file entry credit is independent of a data handle. *)
Definition credit (local_linux guest delivered : bool) (path : entry_path) (refs : nat) :=
  match path with
  | Create | Mknod | Link => if local_linux && negb guest && delivered then S refs else refs
  | Other => refs
  end.

Definition attributes_after_unlink (identity size refs : nat) :=
  if refs =? 0 then None else Some (identity, size, 0).

Theorem delivered_entry_retains_original_attributes path identity size :
  path <> Other ->
  attributes_after_unlink identity size (credit true false true path 0) = Some (identity, size, 0).
Proof. destruct path; cbn; congruence. Qed.

Theorem failed_delivery_or_guest_does_not_add_credit local_linux guest delivered path refs :
  delivered = false \/ guest = true -> credit local_linux guest delivered path refs = refs.
Proof. intros [-> | ->]; now destruct local_linux, path; try destruct guest; try destruct delivered. Qed.

Theorem combined_reply_and_second_entry_retire_separately identity size :
  let refs := credit true false true Link (credit true false true Create 0) in
  attributes_after_unlink identity size (refs - 1) = Some (identity, size, 0) /\
  attributes_after_unlink identity size (refs - 2) = None.
Proof. now split. Qed.

Print Assumptions delivered_entry_retains_original_attributes.
Print Assumptions failed_delivery_or_guest_does_not_add_credit.
Print Assumptions combined_reply_and_second_entry_retire_separately.
