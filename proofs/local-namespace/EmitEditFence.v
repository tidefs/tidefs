(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditFence.
Local Open Scope string_scope.
Definition render := "{
    " ++ String.concat "
    " (finish_with
    "let allocator = allocator_frontier::stage(&mut self.member, g, persist_allocator)?;"
    "let roots = RootSet { catalog: catalog_ref, allocator, lifecycle };
    if let Some(review) = review {
        review.verify(&self.member, catalog_ref, &catalog).inspect_err(|_| self.member.fenced = true)?;
        let prior = self.member.head;
        let stamp = publish(&mut self.member, roots, &catalog).inspect_err(|_| self.member.fenced = true)?;
        volume_receipt::confirm(&self.member, prior, stamp, roots, &self.catalog, &catalog, &review).inspect_err(|_| self.member.fenced = true)?;
        Ok::<RootStamp,Error>(stamp)
    } else { publish(&mut self.member, roots, &catalog) }") ++ "
}".
Set Printing Width 2000.
Redirect "seal-root" Eval vm_compute in render.
