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

(* The removed inode contributes either the exact access ACL or known
   absence of one. A failed read is not permission to use mode bits. *)
Inductive acl_result := MissingInode | MissingAcl | Acl (bytes : list nat) | AclError.
Definition capture_acl result :=
  match result with MissingAcl | Acl _ => Some result | _ => None end.

Definition held_acl local_linux guest access_name refs current saved :=
  match current with
  | MissingInode =>
      if local_linux && negb guest && access_name && negb (refs =? 0) then
        match saved with Some projection => projection | None => MissingInode end
      else MissingInode
  | _ => current
  end.

Theorem no_acl_reply_without_captured_absence local_linux guest access_name refs observed :
  held_acl local_linux guest access_name refs MissingInode (capture_acl observed) = MissingAcl ->
  observed = MissingAcl /\ local_linux = true /\ guest = false /\ access_name = true /\ refs <> 0.
Proof. destruct local_linux, guest, access_name, refs, observed; cbn; intuition congruence. Qed.

Theorem detached_acl_reply_is_the_captured_value refs bytes :
  refs <> 0 -> held_acl true false true refs MissingInode (capture_acl (Acl bytes)) = Acl bytes.
Proof. destruct refs; cbn; congruence. Qed.

Theorem held_acl_after_forget linux guest name saved :
  held_acl linux guest name 0 MissingInode saved = MissingInode.
Proof. destruct linux, guest, name; reflexivity. Qed.

Theorem held_acl_preserves_live_result linux guest name refs current saved :
  current <> MissingInode -> held_acl linux guest name refs current saved = current.
Proof. now destruct current. Qed.

Print Assumptions no_acl_reply_without_captured_absence.
Print Assumptions detached_acl_reply_is_the_captured_value.
Print Assumptions held_acl_after_forget.
Print Assumptions held_acl_preserves_live_result.
