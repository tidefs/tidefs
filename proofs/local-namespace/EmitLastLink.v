(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import LastLink.
Local Open Scope string_scope.
(* The checked finite scan supplies still_linked. Selection itself never
   modifies the table or an open pin; the caller applies the chosen eviction. *)
Definition rust_choice c := match c with Retain => "None" | Evict => "Some(id)" end.
Definition render_prune := "match candidate {
    None => None,
    Some(id) => {
        if still_linked(id)? {
            " ++ rust_choice (choose true) ++ "
        } else {
            " ++ rust_choice (choose false) ++ "
        }
    }
}".
Set Printing Width 2000.
Redirect "last-link" Eval vm_compute in render_prune.
