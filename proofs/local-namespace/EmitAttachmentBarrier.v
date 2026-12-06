(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require AttachmentBarrier.
Local Open Scope string_scope.
Definition guard := AttachmentBarrier.pair_guard (fun l r=>l++" && "++r) "h.dataset == *id" "h.inode == n".
Definition expr := "{
    pool.member.require_writer()?;
    let h = pins.get(&n).ok_or(Error::NameNotFound)?;
    if !(" ++ guard ++ ") {
        pool.member.fenced = true;
        return Err(Error::InvalidNamespace);
    }
    pool.sync_file(h)
}".
Set Printing Width 2000.
Redirect "attachment-barrier" Eval vm_compute in expr.
