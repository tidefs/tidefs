(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require DirectoryStream.
Local Open Scope string_scope.
(* Enumerate BEFORE skipping. A resumed page must not restart its cookies at 1. *)
Definition suffix := DirectoryStream.suffix_with
 (fun rows=>rows++".enumerate().map(|(i, row)| ((i + 1) as i64, row))")
 (fun k rows=>rows++".skip("++k++")") "rows" "start".
Set Printing Width 2000.
Redirect "directory-suffix" Eval vm_compute in suffix.
