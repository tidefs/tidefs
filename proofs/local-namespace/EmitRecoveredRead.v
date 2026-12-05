(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import RecoveredRead EmitSparseRead.
Local Open Scope string_scope.
(* Keep the offset as u64 until the clipped length is nonzero: only then is
   the offset smaller than the file length and representable as a usize. *)
Definition read_window := available_with sub meet "(len as u64)" "offset" "u64::from(size)".
Definition expr := "{
    let mut count = " ++ read_window ++ " as usize;
    if count == 0 { return Ok(Vec::new()); }
    let mut off = offset as usize;
    let direct = [Chunk::Data(self.root)];
    let chunks = self.indirect.as_deref().unwrap_or(&direct);
    let mut out = Vec::with_capacity(count);
    for chunk in chunks {
        let width = chunk.len();
        let (take, next_off, leftover) = " ++ render_step ++ ";
        " ++ render_piece ++ ";
        off = next_off;
        count = leftover;
        if count == 0 { break; }
    }
    Ok(out)
}".
Set Printing Width 2000.
Redirect "recovered-read" Eval vm_compute in expr.
