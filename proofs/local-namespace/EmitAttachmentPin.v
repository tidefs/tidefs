(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require AttachmentPin.
Local Open Scope string_scope.
Definition guard := AttachmentPin.pair_guard (fun l r=>l++" && "++r) "self.dataset == id" "self.inode == n".
Set Printing Width 2000.
Redirect "handle-scope" Eval vm_compute in guard.
