(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Numbers.DecimalString.
Require LinkedRows Inodes.
Local Open Scope string_scope.
Definition width := NilZero.string_of_uint (Nat.to_uint Inodes.width).
Definition scan := "{
    const WIDTH: usize = " ++ width ++ ";
    let mut expected = linked.into_iter();
    let mut inodes = Inodes::new();
    for row in Tree::Inodes.rows(bytes)? {
        let n = NonZeroU64::new(u64::from_le_bytes(row[..WIDTH].try_into().unwrap())).ok_or(Error::InvalidNamespace)?;
        if expected.next() != Some(n) { return Err(Error::InvalidNamespace); }
        let data = self.file_data(id, n, table.frame.key.version, &row[WIDTH..])?;
        inodes.insert(n, data);
    }
    if expected.next().is_some() { return Err(Error::InvalidNamespace); }
    Ok(inodes)
}".
Definition writer := "{
    let linked: BTreeSet<_> = names.values().copied().collect();
    if !linked.iter().eq(inodes.keys()) { return Err(Error::InvalidNamespace); }
    let mut rows = Vec::new();
    for (&n, file) in inodes { file.append_inode(&mut rows, member, id, n, parent)?; }
    Tree::Inodes.encode(&rows)
}".
Set Printing Width 2000.
Redirect "linked-inode-scan" Eval vm_compute in scan.
Redirect "linked-inode-write" Eval vm_compute in writer.
