(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import LiveDirectory.
Local Open Scope string_scope.
Definition render := capture_with
 (fun m k=>"{
    let (dir, table) = " ++ m ++ "?;
    Ok(" ++ k ("dir", "table") ++ ")
}") "filesystem_leaves(reader, id, self.manifest)" (fun edge table=>"(read_names(reader, " ++ edge ++ ")?, " ++ table ++ ")").
Set Printing Width 2000.
Redirect "live-directory" Eval vm_compute in render.
