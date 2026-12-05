(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditFence.
Local Open Scope string_scope.
Definition render := "{
    " ++ String.concat "
    " (finish_with
    "let allocator = persist_allocator(&mut self.member, PoolTree::Allocator.key(pool, g), &free)?;"
    "self.member.publish_root(RootSet { catalog: catalog_ref, allocator, lifecycle })") ++ "
}".
Set Printing Width 2000.
Redirect "seal-root" Eval vm_compute in render.
