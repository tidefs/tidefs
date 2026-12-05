(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import FileLength.
Local Open Scope string_scope.
Definition times (a b:string) := a ++ " * " ++ b.
Definition plus (a b:string) := a ++ " + " ++ b.
(* split_last supplies the prefix and tail of the nonempty, admitted map.
   No scan and no subtraction on an unchecked unsigned descriptor count. *)
Definition render_length := "match self.indirect.as_deref() {
    None => self.root.frame.payload_len as usize,
    Some(chunks) => {
        let (tail, prefix) = chunks.split_last().unwrap();
        " ++ compact_with times plus "prefix.len()" "MAX_PAYLOAD" "tail.len()" ++ "
    }
}".
Set Printing Width 2000.
Redirect "file-length" Eval vm_compute in render_length.
