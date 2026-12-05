(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Lists.List Numbers.DecimalString.
Require InodeWriter Inodes.
Local Open Scope string_scope.
Definition width := NilZero.string_of_uint (Nat.to_uint Inodes.width).
Definition refuse c := match c with InodeWriter.SameBirth=>"read_birth != n"
 | InodeWriter.SameMember=>"read.identity != self.root.identity"
 | InodeWriter.SameShape=>"read.frame.key.kind != shape"
 | InodeWriter.SamePlace=>"read.offset != self.root.offset || read.allocation_generation != self.root.allocation_generation || read.frame != self.root.frame" end.
Definition append := "{
    const WIDTH: usize = " ++ width ++ ";
    let start = rows.len();
    rows.extend_from_slice(&n.get().to_le_bytes());
    push_ref(rows, &self.root);
    let (birth, raw) = rows[start..].split_at(WIDTH);
    let read_birth = NonZeroU64::new(u64::from_le_bytes(birth.try_into().unwrap())).ok_or(Error::InvalidNamespace)?;
    let read = root_ref(raw, member, id, read_birth, parent.get())?;
    let shape = if self.indirect.is_some() { Kind::Metadata } else { Kind::Data };
    if " ++ String.concat "
        || " (map refuse InodeWriter.checks) ++ " { return Err(Error::InvalidNamespace); }
    Ok(())
}".
Set Printing Width 2000.
Redirect "append-inode" Eval vm_compute in append.
