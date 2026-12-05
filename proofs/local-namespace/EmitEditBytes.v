(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditBytes.
Local Open Scope string_scope.
Definition add (a b:string) := a ++ " + " ++ b.
Definition high (a b:string) := a ++ ".max(" ++ b ++ ")".
Definition low (a b:string) := "(" ++ a ++ ").min(" ++ b ++ ")".
Definition sub (a b:string) := a ++ " - " ++ b.
Definition eq (a b:string) := a ++ " == " ++ b.
Definition both (a b:string) := a ++ " && " ++ b.
Definition choose (p yes no:string) := "if " ++ p ++ " { " ++ yes ++ " } else { " ++ no ++ " }".
Definition render_overlap := let '(lo,hi) := overlap_with add high low "base" "size" "self.at" "self.span()" in lo ++ ".." ++ hi.
Definition whole := covers_with both eq add "base" "size" "overlap.start" "overlap.end".
Definition branches op := let '(dst,src,n) := offsets_with sub "base" "self.at" "overlap.start" "overlap.end" in
  let resize := "prior.resize(size, 0); " in let owned := "std::borrow::Cow::Owned(prior)" in
  decide_with choose
    ("let src = " ++ src ++ "; std::borrow::Cow::Borrowed(&bytes[src..src + size])")
    ("let dst = " ++ dst ++ "; let src = " ++ src ++ "; let n = " ++ n ++ "; " ++ resize ++
     "prior[dst..dst + n].copy_from_slice(&bytes[src..src + n]); " ++ owned)
    ("let dst = " ++ dst ++ "; let n = " ++ n ++ "; " ++ resize ++ "prior[dst..dst + n].fill(0); " ++ owned)
    (resize ++ owned) op whole "overlap.start < overlap.end".
Definition render_edit := "match self.op {
    EditOp::Write(bytes) => " ++ branches Write ++ ",
    EditOp::Punch(_) => " ++ branches Punch ++ ",
}".
Set Printing Width 4000.
Redirect "edit-overlap" Eval vm_compute in render_overlap.
Redirect "edit-bytes" Eval vm_compute in render_edit.
