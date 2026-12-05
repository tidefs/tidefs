(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Strings.String.
Require Manifest ManifestAppend Catalog.
Local Open Scope string_scope.
Definition side r := match r with Manifest.Directory=>"(dir, Tree::Names)" | Manifest.Table=>"(table, Tree::Inodes)" | Manifest.Root=>"(manifest, Tree::FsRoot)" end.
Definition gate f := match f with Catalog.Nonzero=>"let v = NonZeroU64::new(p.frame.key.version).ok_or(Error::InvalidNamespace)?;"
 | Catalog.AtMostParent=>"if v > generation { return Err(Error::InvalidNamespace); }"
 | Catalog.FitsFrame=>"if p.frame.payload_len as usize > MAX_PAYLOAD { return Err(Error::InvalidNamespace); }"
 | Catalog.Virgin=>"if p.allocation_generation != crate::VIRGIN { return Err(Error::InvalidNamespace); }"
 | Catalog.ExpectedKind=>"if p.frame.key != meta_key(id, role, v) { return Err(Error::InvalidNamespace); }" end.
Definition render := "{
    if dir.offset == table.offset { return Err(Error::InvalidNamespace); }
    let mut row = Vec::with_capacity(Tree::FsRoot.stride());
    for (p, role) in [" ++ String.concat ", " (map side Manifest.sides) ++ "] {
        if !layout.contains_frame(p.offset) || p.offset >= next || p.identity != member { return Err(Error::InvalidNamespace); }
        " ++ String.concat "
        " (map gate Catalog.guards) ++ "
        push_ref(&mut row, &p);
    }
    Tree::FsRoot.encode(&row)
}".
Set Printing Width 2000.
Redirect "manifest-append" Eval vm_compute in render.
