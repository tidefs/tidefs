(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditFence.
Local Open Scope string_scope.
Definition render := "{
    " ++ String.concat "
    " (finish_with
    "let allocator = allocator_frontier::stage(&mut self.member, g, persist_allocator)?;"
    "if let Some(review) = review { review.verify(&self.member, catalog_ref, &catalog).inspect_err(|_| self.member.fenced = true)?; }
    self.member.publish_root(RootSet { catalog: catalog_ref, allocator, lifecycle })") ++ "
}".
Set Printing Width 2000.
Redirect "seal-root" Eval vm_compute in render.
