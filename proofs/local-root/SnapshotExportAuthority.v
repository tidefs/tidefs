(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Readability of an older root is not permission to load it. The selected
   entry must itself retain data and match the catalog and typed root. *)
Inductive Entry := Snapshot | Clone | Bookmark.

Definition admits_data (entry : Entry) (matching_catalog_and_root : bool) : bool :=
  match entry with
  | Snapshot | Clone => matching_catalog_and_root
  | Bookmark => false
  end.

Theorem bookmark_refuses_before_loading_root authority :
  admits_data Bookmark authority = false.
Proof. reflexivity. Qed.

Theorem loading_requires_matching_retained_authority entry authority :
  admits_data entry authority = true ->
  authority = true /\ (entry = Snapshot \/ entry = Clone).
Proof. destruct entry; simpl; intuition discriminate. Qed.

Print Assumptions bookmark_refuses_before_loading_root.
Print Assumptions loading_requires_matching_retained_authority.

(* A missing mountpoint may be created only after checking the source and
   the existing prefix of the path. This models admission, not a path pin. *)
Definition may_create_mountpoint (source_verified plain_prefix : bool) : bool :=
  source_verified && plain_prefix.

Theorem nonplain_prefix_never_creates_mountpoint verified :
  may_create_mountpoint verified false = false.
Proof. destruct verified; reflexivity. Qed.

Theorem mountpoint_creation_requires_verified_source plain :
  may_create_mountpoint false plain = false.
Proof. reflexivity. Qed.
