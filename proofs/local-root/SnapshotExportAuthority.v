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
