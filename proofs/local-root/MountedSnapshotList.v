(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* Model the components printed in a list selector. The ordinary CLI selector
   admits one @ separator; the model does not cover other catalog inputs. *)
Inductive Filesystem (Path : Type) := Root | Named (path : Path).

Definition selector {Path Name : Type} (fs : Filesystem Path) (name : Name)
    : option Path * Name :=
  match fs with
  | Root _ => (None, name)
  | Named _ path => (Some path, name)
  end.

Theorem root_keeps_short_name {Path Name : Type} (name : Name) :
  selector (Root Path) name = (None, name).
Proof. reflexivity. Qed.

Theorem equal_named_selectors_require_the_same_filesystem {Path Name : Type}
    (first second : Path) (name : Name) :
  selector (Named Path first) name = selector (Named Path second) name -> first = second.
Proof. cbn. intros same; now injection same. Qed.

Print Assumptions root_keeps_short_name.
Print Assumptions equal_named_selectors_require_the_same_filesystem.

(* The owner admits the primary separately. A secondary contributes only
   while its mount is visible, and contributes under its own qualified path. *)
Definition secondary_rows {Path Name : Type}
    (visible : bool) (path : Path) (names : list Name) :=
  if visible then map (selector (Named Path path)) names else nil.

Theorem secondary_row_requires_visible_source {Path Name : Type}
    visible (path : Path) (names : list Name) row :
  In row (secondary_rows visible path names) ->
  visible = true /\ exists name, In name names /\ row = (Some path, name).
Proof.
  destruct visible; simpl; [|contradiction].
  intro listed. apply in_map_iff in listed.
  destruct listed as [name [<- member]].
  split; [reflexivity|now exists name].
Qed.

Print Assumptions secondary_row_requires_visible_source.

(* Qualification changes only the selector, not metadata from that entry. *)
Inductive EntryKind := RetainedSnapshot | Clone | Bookmark.

Definition entry_row {Path Name : Type}
    (fs : Filesystem Path) (name : Name) (kind : EntryKind)
    (origin : option Name) (holds : nat) :=
  (selector fs name, (kind, origin, holds)).

Theorem entry_row_keeps_catalog_metadata {Path Name : Type}
    (fs : Filesystem Path) (name : Name) kind origin holds :
  snd (entry_row fs name kind origin holds) = (kind, origin, holds).
Proof. reflexivity. Qed.

Print Assumptions entry_row_keeps_catalog_metadata.

(* The JSON projection consumes admitted filesystem and volume rows, not
   the carrier that supplied them. A refusal has no inventory rows. *)
Inductive Inventory (FilesystemRow VolumeRow Failure : Type) :=
  | Listed (filesystems : list FilesystemRow) (volumes : list VolumeRow)
  | Refused (reason : Failure).

Definition json_inventory {F V E : Type} (outcome : Inventory F V E) :=
  match outcome with
  | Listed _ _ _ filesystems volumes => Some (filesystems, volumes)
  | Refused _ _ _ _ => None
  end.

Theorem json_preserves_admitted_rows {F V E : Type} filesystems volumes :
  json_inventory (Listed F V E filesystems volumes) = Some (filesystems, volumes).
Proof. reflexivity. Qed.

Theorem refused_inventory_has_no_rows {F V E : Type} (reason : E) :
  json_inventory (Refused F V E reason) = None.
Proof. reflexivity. Qed.

Print Assumptions json_preserves_admitted_rows.
Print Assumptions refused_inventory_has_no_rows.
