(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import HandleSerial OpenIssue.
Local Open Scope string_scope.
Definition select_branch a := match a with NoSlot=>"return Err(libc::EMFILE);"
 | CheckedSuccessor=>"last.checked_add(1).ok_or(libc::EOVERFLOW)?" end.
Definition reserve (k:string) := "let fh = if handles.len() >= 128 {
        " ++ select_branch (choose_serial true) ++ "
    } else {
        " ++ select_branch (choose_serial false) ++ "
    };
    " ++ k.
Definition prepare (k:string) := "let (open, value) = prepare(handles)?;
    " ++ k.
Definition install := "handles.insert(fh, open);
    *last = fh;
    Ok((fh, value))".
Definition render := "{
    " ++ sequence reserve prepare install ++ "
}".
Set Printing Width 2000.
Redirect "open-issue" Eval vm_compute in render.
