(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Numbers.DecimalString.
Require Import StagedMap.
Require FileMapWire.
Local Open Scope string_scope.
Definition d n := NilZero.string_of_uint (Nat.to_uint n).
(* Translation of assemble then freeze: a failed append returns before
   encoding any leaf. No offset or row contents supply the iterator index. *)
Definition finish := "{
    if !indirect {
        let [only] = plan.as_slice() else { return Err(Error::InvalidNamespace); };
        let Chunk::Data(root) = materialize(0, only)? else { return Err(Error::InvalidNamespace); };
        Ok(FileData { root, indirect: None })
    } else {
        let chunks = plan.iter().enumerate().map(|(i, entry)| materialize(i, entry))
            .collect::<Result<Vec<_>, _>>()?;
        let mut rows = Vec::with_capacity(chunks.len() * " ++ d FileMapWire.stride ++ ");
        for chunk in &chunks { chunk.encode(&mut rows); }
        let root = self.member.persist_frame(
            key(id, n, g, Kind::Metadata, 0), &Tree::FileChunks.encode(&rows)?,
        )?;
        Ok(FileData { root, indirect: Some(chunks.into()) })
    }
}".
Set Printing Width 2000.
Redirect "staged-map" Eval vm_compute in finish.
