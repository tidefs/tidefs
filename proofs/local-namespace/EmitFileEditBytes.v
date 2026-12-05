(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require FileEditBytes.
Local Open Scope string_scope.
Definition apply_op op := match op with FileEditBytes.Write _=>"prior[self.at..end].copy_from_slice(bytes)"|FileEditBytes.Punch _=>"prior[self.at..end].fill(0)" end.
Definition expected := "{
    let end = self.at.checked_add(self.span()).ok_or(Error::InvalidNamespace)?;
    if end > self.len || self.len > MAX_FILE_BYTES { return Err(Error::InvalidNamespace); }
    prior.resize(self.len, 0);
    match self.op {
        EditOp::Write(bytes) => " ++ apply_op (FileEditBytes.Write nil) ++ ",
        EditOp::Punch(_) => " ++ apply_op (FileEditBytes.Punch 0) ++ ",
    }
    Ok(prior)
}".
Set Printing Width 2000.
Redirect "file-edit-expected" Eval vm_compute in expected.
