(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Strings.String Numbers.DecimalString NArith.NArith.
Require Import CrashFileView EmitFileMapScan.
Require Row Frame.
Import ListNotations.
Local Open Scope string_scope.
Definition d n := NilZero.string_of_uint (Nat.to_uint n).
Definition kind_bytes k := "[" ++ String.concat ", " (map (fun n=>d (N.to_nat n)) (Row.put (Row.width Row.Kind) (Frame.code k))) ++ "]".
Definition pos := Row.position Row.ref_fields Row.Kind.
(* The parent reference supplies the kind before the child is fetched. The
   verified root determines whether the chunk scanner ever runs. *)
Definition decoded_root := "{
    let kind = match raw.get(" ++ d pos ++ ".." ++ d (pos + Row.width Row.Kind) ++ ") {
        Some(" ++ kind_bytes Frame.Data ++ ") => Kind::Data,
        Some(" ++ kind_bytes Frame.Metadata ++ ") => Kind::Metadata,
        _ => return Err(Error::InvalidNamespace),
    };
    decode_ref_since(raw, member, n, revision, |v| key(id, n, v, kind, 0))
}".
Definition file_root := "{
    let root = root_ref(raw, self.reader.identity, id, n, revision)?;
    let bytes = self.visit_frame(root)?;
    let indirect = match root.frame.key.kind {
        Kind::Data => None,
        Kind::Metadata => {
            let chunks = " ++ EmitFileMapScan.scan ++ ";
            Some(chunks.into())
        }
    };
    Ok(FileData { root, indirect })
}".
Set Printing Width 2000.
Redirect "inode-root-ref" Eval vm_compute in decoded_root.
Redirect "file-root-view" Eval vm_compute in file_root.
