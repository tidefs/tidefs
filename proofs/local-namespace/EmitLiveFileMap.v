(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require LiveFileMap EmitFileMapScan.
Local Open Scope string_scope.
Definition check := "{
    let root = self.root;
    let revision = NonZeroU64::new(root.frame.key.version).ok_or(Error::InvalidNamespace)?;
    let kind = if self.indirect.is_some() { Kind::Metadata } else { Kind::Data };
    if n > revision || root.frame.key != key(id, n, revision, kind, 0) || root.identity != reader.identity { return Err(Error::InvalidNamespace); }
    if let Some(cached) = &self.indirect {
        let bytes = reader.read_frame(&root)?;
        let actual = " ++ EmitFileMapScan.scan_with "reader.identity" "let _ = p; // Only the requested data frames are fetched." ++ ";
        if actual.as_slice() != cached.as_ref() { return Err(Error::InvalidNamespace); }
    }
    Ok(())
}".
Set Printing Width 2000.
Redirect "live-file-map" Eval vm_compute in check.
