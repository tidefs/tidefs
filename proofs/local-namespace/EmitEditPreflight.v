(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditPreflight EditReuse EditRows.
Local Open Scope string_scope.
(* A new row is recorded for each live slot. Removed old tail frames have
   to pass their read check but may not contribute a slot to the output. *)
Definition push s := choose "plan.push(PreparedChunk::Ready(c));" "plan.push(PreparedChunk::Ready(c));"
 "plan.push(PreparedChunk::Rebuild(edit.chunk(i, old_bytes)));" s.
Definition work next := let emit := match next with None=>"" | Some s=>push s end in
 match classify next with Skip=>emit | CheckDrop=>"load_old(i)?; " ++ emit
 | Prepare=>"let old_bytes = load_old(i)?; " ++ emit end.
Definition render := "{
    let mut plan = Vec::with_capacity(count);
    for i in 0..old_count.max(count) {
        let next = (i < count).then(|| without_write(i));
        match next {
            None => { " ++ work None ++ "},
            Some(Some(c @ Chunk::Data(_))) => { " ++ work (Some Retain) ++ " },
            Some(Some(c @ Chunk::Hole(_))) => { " ++ work (Some Sparse) ++ " },
            Some(None) => { " ++ work (Some Build) ++ " },
        }
    }
    plan
}".
Definition action := @dispatch unit unit string (fun _=>"Ok(*c)")
 (fun _=>"self.member.persist_frame(key(id, n, g, Kind::Data, i), data).map(Chunk::Data)").
Definition realize := "match entry {
    PreparedChunk::Ready(c) => " ++ action (@Ready unit unit (@Hole unit 0)) ++ ",
    PreparedChunk::Rebuild(data) => " ++ action (@Rebuild unit unit tt) ++ ",
}".
Set Printing Width 2000.
Redirect "edit-preflight" Eval vm_compute in render.
Redirect "edit-row" Eval vm_compute in realize.
