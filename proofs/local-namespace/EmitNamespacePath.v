(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Numbers.DecimalString Lists.List.
Require Import NamespacePath EmitFileKey.
Local Open Scope string_scope.
Definition d x := NilZero.string_of_uint (Nat.to_uint x).
Definition tree t := match t with Manifest=>"Tree::FsRoot" | Directory=>"Tree::Names" | Inodes=>"Tree::Inodes" end.
Definition checks t := "    assert!(" ++ tree t ++ " as u8 == " ++ d (tag t) ++ " && " ++ tree t ++ ".stride() == " ++ d (stride t) ++ ");".
Definition module_text := "use super::*;

const _: () = {
" ++ String.concat "
" (map checks (Manifest::Directory::Inodes::nil)) ++ "
};

pub(in super::super) fn meta_key(id: DatasetId, role: Tree, v: NonZeroU64) -> FrameKey {
    FrameKey {
        object: ObjectId([
            " ++ byte_list prefix ++ ", role as u8,
        ]),
        kind: Kind::Metadata,
        dataset: id,
        version: v.get(),
        ordinal: 0,
    }
}

pub(super) fn encode_fsroot(dir: FramePlacement, table: FramePlacement) -> Result<Vec<u8>, Error> {
    let mut row = Vec::with_capacity(" ++ tree Manifest ++ ".stride());
    push_ref(&mut row, &dir);
    push_ref(&mut row, &table);
    " ++ tree Manifest ++ ".encode(&row)
}

pub(super) fn table_refs(
    id: DatasetId,
    member: MemberIdentity,
    parent: u64,
    bytes: &[u8],
) -> Result<(FramePlacement, FramePlacement), Error> {
    let mut rows = " ++ tree Manifest ++ ".rows(bytes)?;
    let row = rows.next().ok_or(Error::InvalidNamespace)?;
    if rows.next().is_some() {
        return Err(Error::InvalidNamespace);
    }
    let (dir, table) = row.split_at(" ++ d ref_width ++ ");
    let read = |r: &[u8], role| decode_ref(r, member, parent, |v| meta_key(id, role, v));
    Ok((read(dir, " ++ tree Directory ++ ")?, read(table, " ++ tree Inodes ++ ")?))
}".
Set Printing Width 2000.
Redirect "namespace-path" Eval vm_compute in module_text.
