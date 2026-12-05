(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Numbers.DecimalString.
Require Import FileMapCanonical.
Local Open Scope string_scope.
Definition d n := NilZero.string_of_uint (Nat.to_uint n).
(* Print the rejecting arm of strict lower bounds on a usize count. *)
Definition refuse data := match minimum data with
 | 0=>"count == 0" | S k=>"count <= " ++ d (S k) end.
Definition scan_with member visit := "{
    let rows = Tree::FileChunks.rows(&bytes)?;
    let count = rows.len();
    if " ++ refuse false ++ " { return Err(Error::InvalidNamespace); }
    let mut chunks = Vec::with_capacity(count);
    for (i, row) in rows.enumerate() {
        let chunk = Chunk::decode(row, " ++ member ++ ", id, n, root.frame.key.version, i, count)?;
        if let Chunk::Data(p) = chunk {
            if " ++ refuse true ++ " { return Err(Error::InvalidNamespace); }
            " ++ visit ++ "
        }
        chunks.push(chunk);
    }
    chunks
}".
Definition scan := scan_with "self.reader.identity" "self.visit_frame(p)?;".
Set Printing Width 2000.
Redirect "file-map-scan" Eval vm_compute in scan.
