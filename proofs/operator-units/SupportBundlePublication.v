(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive bundle_receipt (Path : Type) :=
  | NotPublished
  | NamedUnconfirmed (path : Path)
  | Confirmed (path : Path).
Arguments NotPublished {Path}.
Arguments NamedUnconfirmed {Path} _.
Arguments Confirmed {Path} _.

(* One open directory supplies the staging and naming paths and the final
   barrier. Name collisions are handled before this step, without replacing
   a previous bundle. *)
Definition finish_bundle {Path : Type} (path : Path)
    (file_synced named directory_synced : bool) :=
  if file_synced && named then
    if directory_synced then Confirmed path else NamedUnconfirmed path
  else NotPublished.

Theorem confirmed_bundle_requires_both_barriers {Path : Type} (path : Path)
    file_synced named directory_synced :
  finish_bundle path file_synced named directory_synced = Confirmed path ->
  file_synced = true /\ named = true /\ directory_synced = true.
Proof. destruct file_synced, named, directory_synced; cbn; intuition discriminate. Qed.

Theorem failed_bundle_directory_sync_keeps_named_path {Path : Type} (path : Path) :
  finish_bundle path true true false = NamedUnconfirmed path.
Proof. reflexivity. Qed.

Print Assumptions confirmed_bundle_requires_both_barriers.
Print Assumptions failed_bundle_directory_sync_keeps_named_path.
