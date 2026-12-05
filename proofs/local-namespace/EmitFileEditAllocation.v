(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require FileEditAllocation EditLayout EmitEditLayout EmitEditReuse.
Local Open Scope string_scope.
Definition choose (p yes no:string) := "if " ++ p ++ " {
            " ++ yes ++ "
        } else {
            " ++ no ++ "
        }".
Definition either (a b:string) := a ++ " || " ++ b.
Definition neg (x:string) := "!(" ++ x ++ ")".
Definition data := FileEditAllocation.data_with choose EmitEditReuse.both either neg
 "!overlap.is_empty()" "matches!(self.op, EditOp::Punch(_))" "prior.is_some()" "overlap.len() == width" "width == 0" "prior.is_some_and(|p| p.frame.payload_len != 0)".
Definition expected := "{
    let count = " ++ EditLayout.count_with EmitEditLayout.pred EmitEditLayout.divide EmitEditLayout.succ "self.len" "MAX_PAYLOAD" ++ ";
    let runs: Vec<_> = (0..count).map(|i| {
        let prior = source.data_at(i);
        let (width, overlap) = self.bounds(i);
        let allocated = " ++ data ++ ";
        (allocated, width)
    }).collect();
    let indirect = " ++ EditLayout.indirect_with EmitEditLayout.both EmitEditLayout.either "self.len != 0" "count > 1" "!runs[0].0" ++ ";
    AllocationMap { indirect, runs }
}".
Definition matches_map := "{
    let direct = [Chunk::Data(file.root)];
    let chunks = file.indirect.as_deref().unwrap_or(&direct);
    self.indirect == file.indirect.is_some() && self.runs.iter().copied().eq(
        chunks.iter().map(|c| (matches!(c, Chunk::Data(_)), c.len())))
}".
Definition add (a b:string) := a ++ " + " ++ b.
Definition frames m := FileEditAllocation.frames_with "1" add m "chunks.iter().filter(|c| matches!(c, Chunk::Data(_))).count() as u64".
Definition charge := "{
    let frames = match &self.indirect {
        Some(chunks) => " ++ frames true ++ ",
        None => " ++ frames false ++ ",
    };
    frames * BLOCK
}".
Set Printing Width 2000.
Redirect "file-edit-allocation" Eval vm_compute in expected.
Redirect "file-allocation-match" Eval vm_compute in matches_map.
Redirect "file-allocation-charge" Eval vm_compute in charge.
