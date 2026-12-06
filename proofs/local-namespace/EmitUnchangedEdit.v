(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require UnchangedEdit.
Local Open Scope string_scope.
Definition condition := UnchangedEdit.hit_with
 (fun a b => a ++ " && " ++ b) (fun a b => a ++ " < " ++ b)
 (fun first stop => first ++ ".is_some_and(|p| p < " ++ stop ++ ")")
 "offset" "end" "self.seek_verified(offset, crate::FileRegion::Data)".
Definition punch := "{
    let end = offset.saturating_add(length.get()).min(self.len() as u64);
    if " ++ condition ++ " { Some(end) } else { None }
}".
Set Printing Width 2000.
Redirect "punch-end" Eval vm_compute in punch.
