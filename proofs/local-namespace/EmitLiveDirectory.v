(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import LiveDirectory.
Local Open Scope string_scope.
Definition render := capture_with
 (fun m k=>"{
    let (dir, _inodes) = " ++ m ++ "?;
    Ok(" ++ k ("dir", "_inodes") ++ "?.into_iter().collect())
}") "filesystem_leaves(reader, id, self.manifest)" (fun edge=>"read_names(reader, " ++ edge ++ ")").
Set Printing Width 2000.
Redirect "live-directory" Eval vm_compute in render.
