(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Lists.List.
Require CatalogWrite PoolTrace EmitCatalog.
Local Open Scope string_scope.
Definition arm t := EmitCatalog.number (PoolTrace.code t) ++ match t with
 | PoolTrace.Filesystem=>" if capacity == 0 => Link::Filesystem(decode_ref(reference, member, g, |v| namespace::meta_key(id, Tree::FsRoot, v))?),"
 | PoolTrace.Volume=>" => Link::Volume(capacity, catalog_row::volume_manifest(reference, member, g, id, capacity)?)," end.
Definition tag t := match t with PoolTrace.Volume=>"catalog_row::VOLUME"|PoolTrace.Filesystem=>EmitCatalog.number (PoolTrace.code t) end.
Definition source := "use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
 pub(super) enum Link { Filesystem(FramePlacement), Volume(u64, FramePlacement) }

 pub(super) fn read_row(row: &[u8], member: MemberIdentity, g: u64, previous: Option<[u8; 16]>) -> Result<(DatasetId, Link), Error> {
    let (tag, id, capacity, reference) = catalog_row::decode(row, member.pool, previous)?;
    let link = match tag {
        " ++ String.concat "
        " (map arm PoolTrace.supported) ++ "
        _ => return Err(Error::InvalidLeaf),
    };
    Ok((id, link))
 }

 pub(super) fn encode_catalog(writer: &FreshMember, g: NonZeroU64, catalog: &Catalog) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let mut previous = None;
    for (&id, dataset) in catalog {
        let (tag, capacity, manifest, intended) = match dataset {
            Dataset::Filesystem(fs) => (" ++ tag PoolTrace.Filesystem ++ ", 0, fs.manifest, Link::Filesystem(fs.manifest)),
            Dataset::Volume(v) => (" ++ tag PoolTrace.Volume ++ ", v.capacity, v.manifest, Link::Volume(v.capacity, v.manifest)),
        };
        let start = rows.len();
        catalog_row::append(&mut rows, tag, &id, capacity, Some(&manifest));
        let actual = read_row(&rows[start..], writer.member.identity, g.get(), previous)?;
        if actual != (DatasetId(id), intended) { return Err(Error::InvalidLeaf); }
        if !writer.member.layout.contains_frame(manifest.offset) || manifest.offset >= writer.next || !seen.insert(manifest.offset) { return Err(Error::InvalidAllocation); }
        previous = Some(id);
    }
    Tree::Catalog.encode(&rows)
 }".
Set Printing Width 2000.
Redirect "catalog-writer" Eval vm_compute in source.
