(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.
Require Import Rename.

(* The adapter may use the staged name plan only after the stable graph
   receipt. The old open description retains its own immutable frame. An
   unlinked inode is not an edit target in this bounded append-only profile. *)
Definition projected {A} stable (before after : A) := if stable : bool then after else before.
Theorem unpublished_keeps_projection {A} (before after : A) :
  projected false before after = before.
Proof. reflexivity. Qed.
Definition open_binding {A} (_ : option nat) (pinned : A) := pinned.
Theorem replace_preserves_held_binding {A} (pin : A) :
  open_binding (Some 1) pin = open_binding None pin.
Proof. reflexivity. Qed.
Definition can_edit (stable linked : bool) := stable && linked.
Theorem detached_cannot_edit stable : can_edit stable false = false.
Proof. unfold can_edit; now rewrite andb_false_r. Qed.
