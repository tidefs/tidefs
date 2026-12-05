(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Strings.String.
Require Import LiveGraph.
Local Open Scope string_scope.
Definition guard t := match t with BelowFrontier=>"p.offset >= self.frontier"
 | FromParentOrNew=>"p.offset < self.previous_frontier && !self.previous.contains(&p.offset)"
 | NotRepeated=>"self.seen.contains(&p.offset)"
 | SamePlacement=>"self.retained.places.get(&p.offset).is_some_and(|prior| *prior != p)"
 | SameContents=>"self.retained.identities.get(&identity).is_some_and(|prior| *prior != contents)" end.
Definition error t := match t with SameContents=>"InvalidLeaf" | _=>"InvalidAllocation" end.
Definition step t := "if " ++ guard t ++ " { return Err(Error::" ++ error t ++ "); }".
Definition render := "{
    let k = p.frame.key;
    let identity = (k.dataset.0, k.object.0, k.version, k.ordinal, if k.kind == Kind::Data { 1 } else { 2 });
    let contents = (p.frame.digest, p.frame.payload_len);
    " ++ String.concat "
    " (map step checks) ++ "
    self.seen.insert(p.offset);
    self.retained.places.insert(p.offset, p);
    self.retained.identities.insert(identity, contents);
    Ok(())
}".
Set Printing Width 2000.
Redirect "live-placement" Eval vm_compute in render.
