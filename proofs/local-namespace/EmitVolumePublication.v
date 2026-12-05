(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require VolumePublication.
Local Open Scope string_scope.
Definition review := "{
    let Some(Dataset::Volume(v)) = catalog.get(&self.id.0) else { return Err(Error::VolumeNotFound); };
    verify_map_at(writer, candidate, self.id, v)?;
    for (ord, expected) in self.updates {
        let p = v.chunks.get(ord).ok_or(Error::InvalidVolume)?;
        if writer.member.read_frame(p)? != *expected { return Err(Error::ReadbackMismatch); }
    }
    Ok(())
}".
Set Printing Width 2000.
Redirect "volume-publication-review" Eval vm_compute in review.
