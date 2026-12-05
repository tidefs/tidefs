(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Strings.String NArith.NArith.
Require PoolTrace EmitCatalog.
Local Open Scope string_scope.
Definition arm t := EmitCatalog.number (PoolTrace.code t) ++ match t with
 | PoolTrace.Filesystem=>" if capacity == 0 => {
                let manifest = decode_ref(reference, self.reader.identity, revision, |v| namespace::meta_key(id, Tree::FsRoot, v))?;
                Dataset::Filesystem(self.filesystem(id, manifest)?)
            }," | PoolTrace.Volume=>" => {
                let manifest = catalog_row::volume_manifest(reference, self.reader.identity, revision, id, capacity)?;
                Dataset::Volume(self.volume(id, capacity, manifest)?)
            }," end.
Definition catalog := "{
    for p in root.roots.refs() { self.live(p)?; }
    let lifecycle = self.reader.read_frame(&root.roots.lifecycle)?;
    if Tree::Lifecycle.rows(&lifecycle)?.next().is_some() { return Err(Error::InvalidLeaf); }
    let (revision, bytes) = root.read_catalog(self.reader)?;
    Tree::Catalog.rows(&bytes)?.try_fold(Catalog::new(), |mut datasets, row| {
        let (tag, id, capacity, reference) = catalog_row::decode(row, self.reader.identity.pool, datasets.last_key_value().map(|(k, _)| *k))?;
        let dataset = match tag {
            " ++ String.concat "
            " (map arm PoolTrace.supported) ++ "
            _ => return Err(Error::InvalidLeaf),
        };
        datasets.insert(id.0, dataset);
        Ok(datasets)
    })
}".
Definition volume := "{
    let bytes = self.visit_frame(manifest)?;
    let chunks = Tree::Volume.rows(&bytes)?.try_fold(BTreeMap::new(), |mut chunks, row| {
        let (ordinal, p) = volume_map_row::decode(row, self.reader.identity, id, chunks.last_key_value().map(|(k, _)| *k), manifest.frame.key.version, capacity)?;
        self.visit_frame(p)?;
        chunks.insert(ordinal, p);
        Ok::<_, Error>(chunks)
    })?;
    Ok(Volume { capacity, manifest, chunks })
}".
Set Printing Width 2000.
Redirect "pool-catalog-walk" Eval vm_compute in catalog.
Redirect "volume-walk" Eval vm_compute in volume.
