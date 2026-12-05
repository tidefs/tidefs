(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditPreflight EditReuse.
Local Open Scope string_scope.
(* load_old returns empty bytes for a missing placement; a read error fences
   the member and the ? returns from staging, not merely from the match. *)
Definition work j := match j with Skip=>"()" | CheckDrop=>"{ load_old(i)?; }"
  | Prepare=>"updates.push(edit.chunk(i, load_old(i)?))" end.
Definition render := "{
    let mut updates = Vec::with_capacity(changes);
    for i in 0..old_count.max(count) {
        let next = (i < count).then(|| without_write(i));
        match next {
            None => " ++ work (classify None) ++ ",
            Some(Some(Chunk::Data(_))) => " ++ work (classify (Some Retain)) ++ ",
            Some(Some(Chunk::Hole(_))) => " ++ work (classify (Some Sparse)) ++ ",
            Some(None) => " ++ work (classify (Some Build)) ++ ",
        }
    }
    updates.into_iter()
}".
Set Printing Width 2000.
Redirect "edit-preflight" Eval vm_compute in render.
