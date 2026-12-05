(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditReuse.
Local Open Scope string_scope.
Definition choose (p yes no:string) := "if " ++ p ++ " { " ++ yes ++ " } else { " ++ no ++ " }".
Definition both (a b:string) := a ++ " && " ++ b.
Definition either (a b:string) := "(" ++ a ++ " || " ++ b ++ ")".
(* Bind the placement once, independently of whether it is kept or discarded.
   No read or content-based deduplication is hidden in the classifier. *)
Definition render := "{
    let placement = prior(i);
    let width = placement.map(|p| p.frame.payload_len as usize);
    " ++ route_with choose both either "placement.map(Chunk::Data)" "Some(Chunk::Hole(size as u32))" "None"
      "!overlap.is_empty()" "matches!(edit.op, EditOp::Punch(_))" "placement.is_none()" "overlap.len() == size"
      "width == Some(size)" "size != 0" "width.unwrap_or(0) == 0" ++ "
}".
Set Printing Width 2000.
Redirect "edit-reuse" Eval vm_compute in render.
