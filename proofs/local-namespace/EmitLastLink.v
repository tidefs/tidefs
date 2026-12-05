(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import LastLink.
Local Open Scope string_scope.
(* Mirror run_prune's Option and finite scan. The only effectful primitive in
   this target is removing the candidate from the private inode table. *)
Definition rust_choice c := match c with Retain => "false" | Evict => "inodes.remove(&id);
            true" end.
Definition render_prune := "match candidate {
    None => false,
    Some(id) => {
        if names.values().any(|v| *v == id) {
            " ++ rust_choice (choose true) ++ "
        } else {
            " ++ rust_choice (choose false) ++ "
        }
    }
}".
Set Printing Width 2000.
Redirect "last-link" Eval vm_compute in render_prune.
