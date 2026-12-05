(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require VolumeMapWrite PoolTrace EmitCatalog.
Local Open Scope string_scope.
Definition pack := "{
    let mut rows = Vec::new();
    let mut previous = None;
    let mut seen = BTreeSet::new();
    for (&ordinal, p) in chunks {
        let at = rows.len();
        volume_map_row::append(&mut rows, ordinal, p);
        let actual = volume_map_row::decode(&rows[at..], writer.member.identity, id, previous, parent, capacity)?;
        if actual != (ordinal, *p) { return Err(Error::InvalidVolume); }
        if !writer.member.layout.contains_frame(p.offset) || p.offset >= writer.next || !seen.insert(p.offset) { return Err(Error::InvalidAllocation); }
        previous = Some(ordinal);
    }
    Tree::Volume.encode(&rows)
}".
Definition source := "{
    let (stamp, roots) = writer.head.ok_or(Error::NoPublishedRoot)?;
    let (revision, bytes) = (RecoveredRoot { stamp, roots }).read_catalog(&writer.member)?;
    let mut previous = None;
    let mut selected = None;
    for row in Tree::Catalog.rows(&bytes)? {
        let (tag, owner, cap, raw) = catalog_row::decode(row, writer.member.identity.pool, previous)?;
        previous = Some(owner.0);
        if owner == id {
            if tag != " ++ EmitCatalog.number (PoolTrace.code PoolTrace.Volume) ++ " || cap != v.capacity { return Err(Error::InvalidVolume); }
            selected = Some(catalog_row::volume_manifest(raw, writer.member.identity, revision, owner, cap)?);
        }
    }
    let manifest = selected.ok_or(Error::VolumeNotFound)?;
    if manifest != v.manifest { return Err(Error::InvalidVolume); }
    let observed = writer.member.read_frame(&manifest)?;
    let cached = encode_map(writer, id, manifest.frame.key.version, v.capacity, &v.chunks)?;
    if observed != cached { return Err(Error::InvalidVolume); }
    Ok(())
}".
Set Printing Width 2000.
Redirect "volume-map-pack" Eval vm_compute in pack.
Redirect "volume-map-source" Eval vm_compute in source.
