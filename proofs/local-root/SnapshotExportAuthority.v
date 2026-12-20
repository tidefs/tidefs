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

From Stdlib Require Import Arith List.

(* The retained root supplies both the inode row and its decoded extent map.
   Extents are a disjoint list; the model abstracts from the allocator's
   index and derives a byte count before rounding to 512-byte blocks. *)
Inductive Allocation := Data (bytes : nat) | Unwritten (bytes : nat).
Definition allocation_bytes allocation :=
  match allocation with Data bytes | Unwritten bytes => bytes end.

Record InodeImage := {
  eof : nat;
  allocations : list Allocation;
}.

Definition allocated_bytes image :=
  fold_right (fun entry n => allocation_bytes entry + n) 0 (allocations image).
Definition saved_attributes (retained : InodeImage) :=
  (eof retained, allocated_bytes retained).

Definition export_attributes entry authority (live retained : InodeImage) :=
  if admits_data entry authority then Some (saved_attributes retained) else None.

Theorem admitted_export_uses_retained_eof_and_allocation entry verified live retained :
  admits_data entry verified = true ->
  export_attributes entry verified live retained = Some (eof retained, allocated_bytes retained).
Proof. unfold export_attributes, saved_attributes. now intros ->. Qed.

Theorem live_extent_edits_do_not_change_export entry verified live edited retained :
  export_attributes entry verified live retained = export_attributes entry verified edited retained.
Proof. reflexivity. Qed.

Theorem exported_empty_file_can_report_unwritten_allocation live bytes :
  export_attributes Snapshot true live {| eof := 0; allocations := Unwritten bytes :: nil |} =
  Some (0, bytes).
Proof. unfold export_attributes, saved_attributes, allocated_bytes. cbn.
  now rewrite Nat.add_0_r.
Qed.

Print Assumptions admitted_export_uses_retained_eof_and_allocation.
Print Assumptions live_extent_edits_do_not_change_export.
Print Assumptions exported_empty_file_can_report_unwritten_allocation.
