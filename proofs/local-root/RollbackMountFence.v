(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
(* A cached name may have a separate mount covering it. The model assumes
   expiry preserves mounts and makes the next uncovered lookup revalidate.
   These are kernel properties, not theorems about FUSE or the Rust daemon. *)
Record entry := { cover : option nat; cached : bool }.
Definition expire (e : entry) := Build_entry (cover e) false.
Definition fence (supported : bool) (entries : list entry) :=
  if supported then map expire entries else entries.
Theorem covers_preserved supported entries :
  map cover (fence supported entries) = map cover entries.
Proof. unfold fence; destruct supported; [induction entries; simpl; congruence | reflexivity]. Qed.
Theorem names_revalidated entries :
  Forall (fun e => cached e = false) (fence true entries).
Proof. induction entries; simpl; constructor; auto. Qed.
Theorem unsupported_refusal entries : fence false entries = entries.
Proof. reflexivity. Qed.

(* An error can leave either namespace in memory. Inode paths are derived
   state: discard them after attempting a replacement, before serving lookups. *)
Definition path_after_rollback {Path : Type}
    (selected : option Path) (_cached : option Path) (_reported_success : bool) := selected.

Theorem rollback_error_uses_selected_path {Path : Type}
    (selected cached : option Path) :
  path_after_rollback selected cached false = selected.
Proof. reflexivity. Qed.

(* A retained handle does not prove that its inode exists in the current
   root. Only a present, clean inode may use the prior durability barrier. *)
Inductive sync_path := MissingInode | AlreadyDurable | PublishDirty.

Definition choose_sync_path (present dirty : bool) : sync_path :=
  if present then (if dirty then PublishDirty else AlreadyDurable) else MissingInode.

Theorem discarded_handle_cannot_acknowledge_sync dirty :
  choose_sync_path false dirty = MissingInode.
Proof. reflexivity. Qed.

Theorem clean_inode_in_selected_root_can_reuse_barrier :
  choose_sync_path true false = AlreadyDurable.
Proof. reflexivity. Qed.
