// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Direct small files and one possibly sparse indirect leaf for larger files. The index
//! in that leaf is the authenticated data ordinal, not an offset from media.
use super::*;
use crate::leaf::decode_ref_since;
#[path = "file_edit_admission.rs"]
mod admission;

pub(super) const MAX_FILE_BYTES: usize = include!("file_map_limit.inc");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Chunk {
    Data(FramePlacement),
    Hole(u32),
}
// One entry per output row. A hole or retained allocation cannot shift the
// bytes of a later rebuild into a different ordinal.
enum PreparedChunk<'a> {
    Ready(Chunk),
    Rebuild(std::borrow::Cow<'a, [u8]>),
}
impl Chunk {
    fn len(self) -> usize {
        match self {
            Self::Data(p) => p.frame.payload_len as usize,
            Self::Hole(len) => len as usize,
        }
    }
    fn placement(self) -> Option<FramePlacement> {
        match self {
            Self::Data(p) => Some(p),
            Self::Hole(_) => None,
        }
    }
    fn decode(
        row: &[u8],
        member: MemberIdentity,
        id: DatasetId,
        n: NonZeroU64,
        revision: u64,
        i: usize,
        count: usize,
    ) -> Result<Self, Error> {
        let row: &[u8; 64] = row.try_into().map_err(|_| Error::InvalidNamespace)?;
        let chunk = include!("chunk_select.inc");
        let len = chunk.len();
        let interior = i + 1 < count;
        if !include!("chunk_span.inc") {
            return Err(Error::InvalidNamespace);
        }
        Ok(chunk)
    }
    fn encode(self, rows: &mut Vec<u8>) {
        match self {
            Self::Data(p) => push_ref(rows, &p),
            Self::Hole(len) => {
                let row = include!("hole_row.inc");
                rows.extend_from_slice(&row);
            }
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct FileData {
    pub(super) root: FramePlacement,
    indirect: Option<Arc<[Chunk]>>,
}
// Logical allocation in ordinal order, independent of placement identities and contents.
pub(super) struct AllocationMap {
    indirect: bool,
    runs: Vec<(bool, usize)>,
}
impl AllocationMap {
    pub(super) fn matches(&self, file: &FileData) -> bool {
        include!("file_allocation_match.inc")
    }
}
impl FileData {
    pub(super) fn append_inode(
        &self,
        rows: &mut Vec<u8>,
        member: MemberIdentity,
        id: DatasetId,
        n: NonZeroU64,
        parent: NonZeroU64,
    ) -> Result<(), Error> {
        include!("append_inode.inc")
    }
    fn count(&self) -> usize {
        self.indirect.as_ref().map_or(1, |c| c.len())
    }
    fn data_at(&self, i: usize) -> Option<FramePlacement> {
        match &self.indirect {
            Some(chunks) => chunks.get(i).and_then(|c| c.placement()),
            None => (i == 0).then_some(self.root),
        }
    }
    pub(super) fn len(&self) -> usize {
        include!("file_length.inc")
    }
    pub(super) fn allocated_bytes(&self) -> u64 {
        include!("file_allocation_charge.inc")
    }
    pub(super) fn verify_map(
        &self,
        reader: &MemberReader,
        id: DatasetId,
        n: NonZeroU64,
    ) -> Result<(), Error> {
        include!("live_file_map.inc")
    }
    pub(super) fn seek(
        &self,
        reader: &MemberReader,
        id: DatasetId,
        n: NonZeroU64,
        offset: u64,
        region: crate::FileRegion,
    ) -> Result<Option<u64>, Error> {
        self.verify_map(reader, id, n)?;
        Ok(self.seek_verified(offset, region))
    }
    // A skip based on this cached map is only a plan; the caller checks the held file.
    pub(super) fn punch_end(&self, offset: u64, length: NonZeroU64) -> Option<u64> {
        include!("punch_end.inc")
    }
    fn seek_verified(&self, offset: u64, region: crate::FileRegion) -> Option<u64> {
        include!("sparse_seek.inc")
    }
    pub(super) fn read(
        &self,
        reader: &MemberReader,
        id: DatasetId,
        n: NonZeroU64,
        offset: u64,
        size: u32,
    ) -> Result<Vec<u8>, Error> {
        self.verify_map(reader, id, n)?;
        let len = self.len();
        include!("recovered_read.inc")
    }
}
fn key(
    id: DatasetId,
    inode: NonZeroU64,
    revision: NonZeroU64,
    kind: Kind,
    ordinal: usize,
) -> FrameKey {
    include!("file_key.inc")
}
pub(super) fn root_ref(
    raw: &[u8],
    member: MemberIdentity,
    id: DatasetId,
    n: NonZeroU64,
    revision: u64,
) -> Result<FramePlacement, Error> {
    include!("inode_root_ref.inc")
}
impl Walk<'_> {
    pub(super) fn file_data(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        revision: u64,
        raw: &[u8],
    ) -> Result<FileData, Error> {
        include!("file_root_view.inc")
    }
}
#[derive(Clone, Copy)]
pub(super) struct FileEdit<'a> {
    len: usize,
    at: usize,
    op: EditOp<'a>,
}
#[derive(Clone, Copy)]
enum EditOp<'a> {
    Write(&'a [u8]),
    Punch(usize),
}
impl<'a> FileEdit<'a> {
    pub(super) fn write(len: usize, at: usize, bytes: &'a [u8]) -> Self {
        Self {
            len,
            at,
            op: EditOp::Write(bytes),
        }
    }
    pub(super) fn punch(len: usize, at: usize, span: usize) -> Self {
        Self {
            len,
            at,
            op: EditOp::Punch(span),
        }
    }
    fn span(&self) -> usize {
        match self.op {
            EditOp::Write(b) => b.len(),
            EditOp::Punch(span) => span,
        }
    }
    pub(super) fn expected(&self, mut prior: Vec<u8>) -> Result<Vec<u8>, Error> {
        include!("file_edit_expected.inc")
    }
    pub(super) fn expected_allocation(&self, source: &FileData) -> AllocationMap {
        include!("file_edit_allocation.inc")
    }
    fn bounds(&self, i: usize) -> (usize, std::ops::Range<usize>) {
        let base = i * MAX_PAYLOAD;
        let size = include!("edit_width.inc");
        let overlap = include!("edit_overlap.inc");
        (size, overlap)
    }
    fn chunk(&self, i: usize, mut prior: Vec<u8>) -> std::borrow::Cow<'a, [u8]> {
        let base = i * MAX_PAYLOAD;
        let (size, overlap) = self.bounds(i);
        include!("edit_bytes.inc")
    }
}
impl LocalPool {
    /// Reserve the whole transaction and verify changed or removed chunks
    /// before the first write. Unchanged chunks retain their immutable identity.
    pub(super) fn stage_file_data(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        g: NonZeroU64,
        old: Option<&FileData>,
        edit: FileEdit<'_>,
    ) -> Result<FileData, Error> {
        if edit.len > MAX_FILE_BYTES
            || edit
                .at
                .checked_add(edit.span())
                .is_none_or(|end| end > edit.len)
        {
            return Err(Error::FileTooLarge);
        }
        if let Some(file) = old {
            admission::admit(&self.member, &self.catalog, id, n, file)
                .inspect_err(|_| self.member.fenced = true)?;
        }
        let count = include!("edit_count.inc");
        let old_count = old.map_or(0, FileData::count);
        let prior = |i| old.and_then(|f| f.data_at(i));
        let without_write = |i| -> Option<Chunk> {
            let (size, overlap) = edit.bounds(i);
            include!("edit_reuse.inc")
        };
        let changes = (0..count).filter(|&i| without_write(i).is_none()).count();
        let indirect = include!("edit_map.inc");
        self.reserve(include!("edit_charge.inc"))?;
        let plan = include!("edit_preflight.inc");
        let mut materialize =
            |i, entry: &PreparedChunk<'_>| -> Result<Chunk, Error> { include!("edit_row.inc") };
        include!("staged_map.inc")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_cannot_publish_an_unrelated_misbound_inode_root() {
        use std::num::NonZeroU64;
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in [
            "inode",
            "dataset",
            "member",
            "ordinal",
            "direct-as-map",
            "map-as-direct",
            "future",
            "prebirth",
            "allocation",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 45).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"edit", b"old").unwrap();
            let contents = vec![
                0x4d;
                if fault == "map-as-direct" {
                    MAX_PAYLOAD + 1
                } else {
                    4
                }
            ];
            let tip = p.create_file(id, b"kept", &contents).unwrap();
            let Dataset::Filesystem(s) = p.catalog.get_mut(&id.0).unwrap() else {
                unreachable!()
            };
            let (n, _) = s.lookup(b"kept").unwrap();
            let file = s.inodes.get_mut(&n).unwrap();
            // Corrupt ONLY the cached, unchanged row. Normal editing of a
            // different inode must not serialize that row into a new root.
            match fault {
                "inode" => file.root.frame.key.object.0[0] ^= 1,
                "dataset" => file.root.frame.key.dataset = DatasetId([5; 16]),
                "member" => file.root.identity.member[0] ^= 1,
                "ordinal" => file.root.frame.key.ordinal = 1,
                "direct-as-map" => file.indirect = Some(Vec::new().into()),
                "map-as-direct" => file.indirect = None,
                "future" => file.root.frame.key.version = tip.generation.get() + 2,
                "prebirth" => file.root.frame.key.version = n.get() - 1,
                "allocation" => file.root.allocation_generation = NonZeroU64::new(2).unwrap(),
                _ => unreachable!(),
            }
            let edit = p.set_file_contents(id, b"edit", b"new");
            assert!(
                matches!(edit, Err(Error::InvalidNamespace | Error::InvalidLeaf)),
                "{fault}: {edit:?}"
            );
            drop(p);
            let r = MemberReader::open(&path, owner).unwrap();
            let recovered = r.recover_pool(tip.generation.get()).unwrap();
            assert_eq!(recovered.stamp(), tip, "{fault} published a new root");
            assert_eq!(recovered.read_named_file(id, b"edit").unwrap(), b"old");
            assert_eq!(recovered.read_named_file(id, b"kept").unwrap(), contents);
        }
    }

    #[test]
    fn rename_keep_requires_real_aliases_and_never_changes_backing_bytes() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in [
            "stale alias",
            "stale placement",
            "unreadable file",
            "healthy",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"a", b"identical").unwrap();
            let mut tip = p.create_file(id, b"other", b"identical").unwrap();
            let h = p.open_file(id, b"a").unwrap();
            let n = h.inode;
            if fault != "stale alias" {
                tip = p.link_inode(id, n, b"alias").unwrap();
            }
            let Dataset::Filesystem(s) = p.catalog.get_mut(&id.0).unwrap() else {
                unreachable!()
            };
            let at =
                s.inodes.get(&n).unwrap().root.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
            let to = if fault == "stale alias" {
                s.names.insert(b"other".to_vec(), n);
                b"other".as_slice()
            } else {
                b"alias".as_slice()
            };
            if fault == "stale placement" {
                let other = s.lookup(b"other").unwrap().1.clone();
                s.inodes.insert(n, other);
            }
            if fault == "unreadable file" {
                use std::os::unix::fs::FileExt;
                let raw = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                raw.write_all_at(b"!", at).unwrap();
                raw.sync_all().unwrap();
            }
            let before = std::fs::read(&path).unwrap();
            let next = p.member.next;
            let head = p.member.head;
            if fault == "healthy" {
                assert!(matches!(
                    p.rename_with(id, b"a", to, crate::RenameMode::NoReplace),
                    Err(Error::NameExists)
                ));
                for mode in [crate::RenameMode::Replace, crate::RenameMode::Exchange] {
                    assert_eq!(p.rename_with(id, b"a", to, mode).unwrap(), tip);
                    assert_eq!(p.rename_with(id, b"a", b"a", mode).unwrap(), tip);
                }
                assert_eq!(p.read_handle(&h).unwrap(), b"identical");
            } else {
                let r = p.rename_with(id, b"a", to, crate::RenameMode::Exchange);
                assert!(
                    r.is_err(),
                    "acknowledged invalid rename no-op ({fault}): {r:?}"
                );
                assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            }
            assert_eq!(p.member.next, next);
            assert_eq!(p.member.head, head);
            drop(p);
            assert!(
                std::fs::read(&path).unwrap() == before,
                "rename no-op wrote backing bytes ({fault})"
            );
        }
    }

    #[test]
    fn move_checks_source_identity_victim_alias_and_late_damage() {
        let dir = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in [
            "wrong source",
            "lost victim alias",
            "late victim damage",
            "valid retained victim",
        ] {
            let path = dir.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 96 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"src", b"identical").unwrap();
            p.create_file(id, b"other", b"identical").unwrap();
            p.create_file(id, b"dst", b"victim").unwrap();
            let h = p.open_file(id, b"dst").unwrap();
            let k = h.inode;
            let n = fs(&p.catalog, id).unwrap().lookup(b"src").unwrap().0;
            let mut prior = p.link_inode(id, n, b"src-alias").unwrap();
            if fault == "lost victim alias" || fault == "valid retained victim" {
                prior = p.link_inode(id, k, b"victim-alias").unwrap();
            }
            let g = p.revision().unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let at =
                s.inodes.get(&k).unwrap().root.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
            let other = s.lookup(b"other").unwrap().0;
            s.names.remove(b"src".as_slice());
            s.names.insert(
                b"dst".to_vec(),
                if fault == "wrong source" { other } else { n },
            );
            if fault == "lost victim alias" {
                s.names.remove(b"victim-alias".as_slice());
            }
            let mut labels = false;
            let r = p.finish_move(
                id,
                s,
                g,
                ([b"src", b"dst"], crate::RenameMode::Replace, Some(k)),
                |w, roots| {
                    labels = true;
                    if fault == "late victim damage" {
                        w.publish_with_damage(roots, at)
                    } else {
                        w.publish_root(roots)
                    }
                },
            );
            if fault == "valid retained victim" {
                let stamp = r.unwrap();
                assert!(labels);
                assert_eq!(p.read_handle(&h).unwrap(), b"victim");
                drop(p);
                let rd = MemberReader::open(&path, owner).unwrap();
                let v = rd.recover_pool(stamp.generation.get()).unwrap();
                let live = fs(&v.catalog, id).unwrap();
                assert_eq!(live.lookup(b"dst").unwrap().0, n);
                assert_eq!(live.lookup(b"victim-alias").unwrap().0, k);
                assert!(matches!(live.lookup(b"src"), Err(Error::NameNotFound)));
                continue;
            }
            assert!(r.is_err(), "acknowledged invalid move ({fault}): {r:?}");
            assert_eq!(labels, fault == "late victim damage");
            assert_eq!(fs(&p.catalog, id).unwrap().lookup(b"dst").unwrap().0, k);
            assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            drop(p);
            let rd = MemberReader::open(&path, owner).unwrap();
            if labels {
                assert!(rd.recover_root(g.get()).is_ok());
                assert!(rd.recover_pool(g.get()).is_err());
            } else {
                let v = rd.recover_pool(prior.generation.get()).unwrap();
                assert_eq!(v.stamp(), prior);
                let live = fs(&v.catalog, id).unwrap();
                assert_eq!(live.lookup(b"src").unwrap().0, n);
                assert_eq!(live.lookup(b"dst").unwrap().0, k);
                if fault == "lost victim alias" {
                    assert_eq!(live.lookup(b"victim-alias").unwrap().0, k);
                }
            }
        }
    }

    #[test]
    fn exchange_requires_both_reversed_inodes_and_unchanged_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in ["no swap", "retargeted alias", "label-time damage"] {
            let path = dir.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"left", b"identical").unwrap();
            p.create_file(id, b"right", b"identical").unwrap();
            let h = p.open_file(id, b"left").unwrap();
            let n = h.inode;
            let prior = p.link_inode(id, n, b"alias").unwrap();
            let g = p.revision().unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let (other, right) = s.lookup(b"right").unwrap();
            assert_ne!(n, other);
            let at = right.root.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
            if fault != "no swap" {
                s.names.insert(b"left".to_vec(), other);
                s.names.insert(b"right".to_vec(), n);
            }
            if fault == "retargeted alias" {
                s.names.insert(b"alias".to_vec(), other);
            }
            let mut labels = false;
            let r = p.finish_exchange(id, s, g, [b"left", b"right"], |w, roots| {
                labels = true;
                if fault == "label-time damage" {
                    w.publish_with_damage(roots, at)
                } else {
                    w.publish_root(roots)
                }
            });
            assert!(r.is_err(), "acknowledged invalid exchange ({fault}): {r:?}");
            assert_eq!(labels, fault == "label-time damage");
            assert_eq!(fs(&p.catalog, id).unwrap().lookup(b"left").unwrap().0, n);
            assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            drop(p);
            let rd = MemberReader::open(&path, owner).unwrap();
            if labels {
                assert!(rd.recover_root(g.get()).is_ok());
                assert!(rd.recover_pool(g.get()).is_err());
            } else {
                let v = rd.recover_pool(prior.generation.get()).unwrap();
                assert_eq!(v.stamp(), prior);
                let f = fs(&v.catalog, id).unwrap();
                assert_eq!(f.lookup(b"left").unwrap().0, n);
                assert_eq!(f.lookup(b"alias").unwrap().0, n);
                assert_eq!(f.lookup(b"right").unwrap().0, other);
            }
        }
    }

    #[test]
    fn unlink_checks_which_alias_disappears_and_preserves_every_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in ["wrong alias", "collateral rename", "late damage"] {
            let path = dir.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"victim", b"keep pinned").unwrap();
            let mut prior = p.create_file(id, b"sibling", b"keep named").unwrap();
            let h = p.open_file(id, b"victim").unwrap();
            let n = h.inode;
            if fault == "wrong alias" {
                prior = p.link_inode(id, n, b"alias").unwrap();
            }
            let g = p.revision().unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let at =
                s.inodes.get(&n).unwrap().root.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
            s.names
                .remove(if fault == "wrong alias" {
                    b"alias".as_slice()
                } else {
                    b"victim".as_slice()
                })
                .unwrap();
            if fault == "collateral rename" {
                let k = s.names.remove(b"sibling".as_slice()).unwrap();
                s.names.insert(b"changed".to_vec(), k);
            }
            let mut labels = false;
            let r = p.finish_unlink(id, s, g, n, b"victim", |w, roots| {
                labels = true;
                if fault == "late damage" {
                    w.publish_with_damage(roots, at)
                } else {
                    w.publish_root(roots)
                }
            });
            assert!(r.is_err(), "acknowledged invalid unlink ({fault}): {r:?}");
            assert_eq!(labels, fault == "late damage");
            assert_eq!(fs(&p.catalog, id).unwrap().lookup(b"victim").unwrap().0, n);
            assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            drop(p);
            let rd = MemberReader::open(&path, owner).unwrap();
            if labels {
                assert!(rd.recover_root(g.get()).is_ok());
                assert!(rd.recover_pool(g.get()).is_err());
            } else {
                let v = rd.recover_pool(prior.generation.get()).unwrap();
                assert_eq!(v.stamp(), prior);
                assert_eq!(v.read_named_file(id, b"victim").unwrap(), b"keep pinned");
                assert_eq!(v.read_named_file(id, b"sibling").unwrap(), b"keep named");
                if fault == "wrong alias" {
                    assert_eq!(v.read_named_file(id, b"alias").unwrap(), b"keep pinned");
                }
            }
        }
    }

    #[test]
    fn hard_link_refuses_a_misdirected_name_and_a_label_time_read_failure() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in ["wrong alias", "renamed sibling", "label-time file damage"] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"a", b"same").unwrap();
            let prior = p.create_file(id, b"b", b"same").unwrap();
            let h = p.open_file(id, b"a").unwrap();
            let n = h.inode;
            let g = p.revision().unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let at =
                s.inodes.get(&n).unwrap().root.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
            let other = *s.names.get(b"b".as_slice()).unwrap();
            s.names.insert(
                b"alias".to_vec(),
                if fault == "wrong alias" { other } else { n },
            );
            if fault == "renamed sibling" {
                s.names.remove(b"b".as_slice());
                s.names.insert(b"collateral".to_vec(), other);
            }
            let mut labels = false;
            let r = p.finish_link(id, s, g, n, b"alias", |w, roots| {
                labels = true;
                if fault == "label-time file damage" {
                    w.publish_with_damage(roots, at)
                } else {
                    w.publish_root(roots)
                }
            });
            assert!(
                r.is_err(),
                "acknowledged invalid hard link ({fault}): {r:?}"
            );
            assert_eq!(labels, fault == "label-time file damage");
            assert!(!fs(&p.catalog, id)
                .unwrap()
                .names
                .contains_key(b"alias".as_slice()));
            assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            drop(p);
            let rd = MemberReader::open(&path, owner).unwrap();
            if labels {
                assert!(rd.recover_root(g.get()).is_ok());
                assert!(rd.recover_pool(g.get()).is_err());
            } else {
                let v = rd.recover_pool(prior.generation.get()).unwrap();
                assert_eq!(v.stamp(), prior);
                assert_eq!(v.read_named_file(id, b"a").unwrap(), b"same");
                assert_eq!(v.read_named_file(id, b"b").unwrap(), b"same");
                assert!(matches!(
                    v.read_named_file(id, b"alias"),
                    Err(Error::NameNotFound)
                ));
            }
        }
    }

    #[test]
    fn birth_refuses_wrong_initial_bytes_and_detects_damage_during_label_io() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in [
            "wrong bytes",
            "retargeted sibling name",
            "label-time sibling damage",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            let prior = p.create_file(id, b"prior", b"keep").unwrap();
            let g = p.revision().unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let at = s.lookup(b"prior").unwrap().1.root.offset
                + tidefs_canonical_frame::HEADER_BYTES as u64;
            let want = vec![0x4a; MAX_PAYLOAD + 2];
            let mut payload = want.clone();
            if fault == "wrong bytes" {
                payload[MAX_PAYLOAD] ^= 1;
            }
            if fault == "retargeted sibling name" {
                let k = s.names.remove(b"prior".as_slice()).unwrap();
                s.names.insert(b"moved".to_vec(), k);
            }
            let fresh = p
                .stage_file_data(id, g, g, None, FileEdit::write(payload.len(), 0, &payload))
                .unwrap();
            let mut wrote = false;
            let r = p.finish_birth(id, b"new", &want, g, fresh, s, |w, roots| {
                wrote = true;
                if fault == "label-time sibling damage" {
                    w.publish_with_damage(roots, at)
                } else {
                    w.publish_root(roots)
                }
            });
            assert!(r.is_err(), "acknowledged invalid birth: {fault}");
            assert_eq!(wrote, fault == "label-time sibling damage");
            assert!(!fs(&p.catalog, id)
                .unwrap()
                .names
                .contains_key(b"new".as_slice()));
            assert!(matches!(p.sync_directory(id), Err(Error::WriterFenced)));
            drop(p);
            let rd = MemberReader::open(&path, owner).unwrap();
            if wrote {
                assert!(rd.recover_root(g.get()).is_ok());
                assert!(rd.recover_pool(g.get()).is_err());
            } else {
                let v = rd.recover_pool(prior.generation.get()).unwrap();
                assert_eq!(v.stamp(), prior);
                assert_eq!(v.read_named_file(id, b"prior").unwrap(), b"keep");
                assert!(matches!(
                    v.read_named_file(id, b"new"),
                    Err(Error::NameNotFound)
                ));
            }
        }
    }

    #[test]
    fn existing_file_edits_cannot_publish_collateral_namespace_changes() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let peer = DatasetId([5; 16]);
        for fault in ["sibling", "alias", "peer"] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 100 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_volume(peer, 2 * BLOCK).unwrap();
            p.write_volume(peer, 0, b"volume").unwrap();
            p.create_file(id, b"a", b"old").unwrap();
            let h = p.open_file(id, b"a").unwrap();
            let n = h.inode;
            let old = p.handles.placement(&h).unwrap().clone();
            p.link_inode(id, n, b"alias").unwrap();
            let tip = p.create_file(id, b"b", b"sibling").unwrap();
            let g = p.revision().unwrap();
            let edit = FileEdit::write(3, 0, b"new");
            let staged = p.stage_file_data(id, n, g, Some(&old), edit).unwrap();
            // Construct a valid but out-of-scope change after source admission.
            // The target bytes, holes and root are correct in every candidate.
            match fault {
                "sibling" => {
                    let q = fs(&p.catalog, id).unwrap().lookup(b"b").unwrap().0;
                    let bad = FileData {
                        root: p
                            .member
                            .persist_frame(key(id, q, g, Kind::Data, 0), b"stolen")
                            .unwrap(),
                        indirect: None,
                    };
                    let Some(Dataset::Filesystem(s)) = p.catalog.get_mut(&id.0) else {
                        unreachable!()
                    };
                    s.inodes.insert(q, bad);
                }
                "alias" => {
                    let mut s = fs(&p.catalog, id).unwrap().clone();
                    let b = s.lookup(b"b").unwrap().0;
                    s.names.insert(b"alias".to_vec(), b);
                    s.dir = p
                        .stage_fs(id, g, Tree::Names, &encode_names(&s.names, g).unwrap())
                        .unwrap();
                    p.catalog.insert(id.0, Dataset::Filesystem(s));
                }
                _ => {
                    p.catalog.remove(&peer.0);
                }
            }
            let mut labels = false;
            let result = p.finish_edit(id, n, g, staged, edit, |writer, roots| {
                labels = true;
                writer.publish_root(roots)
            });
            assert!(result.is_err(), "published collateral {fault}: {result:?}");
            assert!(!labels, "already wrote labels for {fault}");
            assert!(p.handles.placement(&h).unwrap() == &old);
            assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            drop(p);
            let r = MemberReader::open(&path, owner).unwrap();
            let v = r.recover_pool(tip.generation.get()).unwrap();
            assert_eq!(v.stamp(), tip);
            assert_eq!(v.read_named_file(id, b"a").unwrap(), b"old");
            assert_eq!(v.read_named_file(id, b"alias").unwrap(), b"old");
            assert_eq!(v.read_named_file(id, b"b").unwrap(), b"sibling");
            assert_eq!(v.read_volume(peer, 0, 6).unwrap(), b"volume");
        }
    }

    #[test]
    fn identical_zero_bytes_cannot_hide_a_wrong_published_allocation() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let c = MAX_PAYLOAD;
        let zeros = vec![0; 2 * c];
        for fault in ["moved hole", "partial punch", "zero write", "grow empty"] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(
                id,
                b"file",
                if fault == "grow empty" { &[] } else { &zeros },
            )
            .unwrap();
            let h = p.open_file(id, b"file").unwrap();
            let n = h.inode;
            if fault == "zero write" {
                p.edit_inode(id, n, FileEdit::punch(2 * c, 0, c)).unwrap();
            }
            let old = p.handles.placement(&h).unwrap().clone();
            let prior = p.member.head.unwrap().0;
            let g = p.revision().unwrap();
            let (edit, wrong) = match fault {
                "moved hole" => (FileEdit::punch(2 * c, 0, c), FileEdit::punch(2 * c, c, c)),
                "partial punch" => (
                    FileEdit::punch(2 * c, 1, c - 1),
                    FileEdit::punch(2 * c, 0, c),
                ),
                "zero write" => (
                    FileEdit::write(2 * c, 1, &[0]),
                    FileEdit::punch(2 * c, 0, c),
                ),
                _ => (
                    FileEdit::write(2 * c, 0, &[]),
                    FileEdit::write(2 * c, 0, &zeros),
                ),
            };
            let staged = p.stage_file_data(id, n, g, Some(&old), wrong).unwrap();
            let mut labels = false;
            let reply = p.finish_edit(id, n, g, staged, edit, |writer, roots| {
                labels = true;
                writer.publish_root(roots)
            });
            assert!(!labels, "wrote labels for {fault}");
            assert!(
                matches!(reply, Err(Error::ReadbackMismatch)),
                "acknowledged wrong sparse map ({fault}): {reply:?}"
            );
            assert!(p.handles.placement(&h).unwrap() == &old);
            assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            drop(p);
            let reader = MemberReader::open(&path, owner).unwrap();
            let v = reader.recover_pool(prior.generation.get()).unwrap();
            assert_eq!(v.stamp(), prior);
            let f = fs(&v.catalog, id).unwrap().inodes.get(&n).unwrap();
            assert!(f == &old, "reopened a different allocation for {fault}");
            assert_eq!(
                v.read_named_file(id, b"file").unwrap(),
                if fault == "grow empty" {
                    &[][..]
                } else {
                    &zeros[..]
                }
            );
        }
    }

    #[test]
    fn readable_staged_file_is_not_a_receipt_for_a_different_edit() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let c = MAX_PAYLOAD;
        let initial: Vec<u8> = (0..2 * c + 7).map(|i| (1 + i % 239) as u8).collect();
        for fault in [
            "within write",
            "outside write",
            "punch",
            "extension gap",
            "truncate",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"file", &initial).unwrap();
            let h = p.open_file(id, b"file").unwrap();
            let old = p.handles.placement(&h).unwrap().clone();
            let n = h.inode;
            let prior = p.member.head.unwrap().0;
            let g = p.revision().unwrap();
            let len = initial.len();
            let patch = b"abcdef";
            let mut wrong = initial.clone();
            let edit = match fault {
                "within write" | "outside write" => {
                    wrong[c - 3..c + 3].copy_from_slice(patch);
                    wrong[if fault == "within write" { c } else { len - 1 }] ^= 1;
                    FileEdit::write(len, c - 3, patch)
                }
                "punch" => {
                    wrong[c - 3..c + 3].fill(0);
                    wrong[c] = 1;
                    FileEdit::punch(len, c - 3, 6)
                }
                "extension gap" => {
                    wrong.resize(len + 31, 0);
                    wrong[len + 10] = 1;
                    wrong[len + 30] = 0x4d;
                    FileEdit::write(len + 31, len + 30, b"M")
                }
                _ => {
                    wrong.truncate(c + 1);
                    FileEdit::write(c, 0, &[])
                }
            };
            // Valid staged frames, map and inode; only the claimed operation is wrong.
            let staged = p
                .stage_file_data(
                    id,
                    n,
                    g,
                    Some(&old),
                    FileEdit::write(wrong.len(), 0, &wrong),
                )
                .unwrap();
            let mut labels = false;
            let reply = p.finish_edit(id, n, g, staged, edit, |writer, roots| {
                labels = true;
                writer.publish_root(roots)
            });
            assert!(!labels, "wrote labels for {fault}");
            assert!(
                matches!(reply, Err(Error::ReadbackMismatch)),
                "acknowledged wrong bytes ({fault}): {reply:?}"
            );
            assert!(p.handles.placement(&h).unwrap() == &old);
            assert!(fs(&p.catalog, id).unwrap().inodes.get(&n) == Some(&old));
            assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            drop(p);
            let reader = MemberReader::open(&path, owner).unwrap();
            let view = reader.recover_pool(prior.generation.get()).unwrap();
            assert_eq!(view.stamp(), prior);
            assert_eq!(view.read_named_file(id, b"file").unwrap(), initial);
        }
    }

    #[test]
    fn file_edits_do_not_refresh_pins_when_label_io_damages_the_graph() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in [
            "new data",
            "new map",
            "predecessor-only data",
            "untouched data",
            "prior label",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 80 * BLOCK).unwrap();
            p.create_filesystem(id).unwrap();
            let before = vec![0x42; 2 * MAX_PAYLOAD];
            p.create_file(id, b"file", &before).unwrap();
            let h = p.open_file(id, b"file").unwrap();
            let n = h.inode;
            let old = p.handles.placement(&h).unwrap().clone();
            let prior = p.member.head.unwrap().0;
            let payload = tidefs_canonical_frame::HEADER_BYTES as u64;
            let at = match fault {
                "new data" => p.member.next + payload,
                "new map" => p.member.next + BLOCK + payload,
                "predecessor-only data" => old.data_at(0).unwrap().offset + payload,
                "untouched data" => old.data_at(1).unwrap().offset + payload,
                _ => (1 + prior.generation.get() % 2) * BLOCK,
            };
            // Corrupt after staging and during the primary label write, not during admission.
            let edit =
                p.edit_inode_using(id, n, FileEdit::write(before.len(), 1, b"patch"), |w, r| {
                    w.publish_with_damage(r, at)
                });
            assert!(edit.is_err(), "acknowledged unreadable {fault}: {edit:?}");
            assert!(p.handles.placement(&h).unwrap() == &old);
            assert!(fs(&p.catalog, id).unwrap().inodes.get(&n) == Some(&old));
            assert!(matches!(p.read_handle(&h), Err(Error::WriterFenced)));
            if fault != "prior label" {
                let reader = p.member.reader();
                assert!(reader.recover_root(prior.generation.get() + 1).is_ok());
                assert!(reader.recover_pool(prior.generation.get() + 1).is_err());
            }
        }
    }

    #[test]
    fn an_edit_cannot_reuse_an_authentic_but_retired_file_root() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 64 * BLOCK).unwrap();
        p.create_filesystem(id).unwrap();
        p.create_file(id, b"file", &vec![42; 2 * MAX_PAYLOAD])
            .unwrap();
        let (n, old) = fs(&p.catalog, id).unwrap().lookup(b"file").unwrap();
        let retired = old.clone();
        let tip = p
            .edit_inode(id, n, FileEdit::write(2 * MAX_PAYLOAD, 0, b"current"))
            .unwrap();
        let Dataset::Filesystem(s) = p.catalog.get_mut(&id.0).unwrap() else {
            unreachable!()
        };
        s.inodes.insert(n, retired);
        let before = std::fs::read(&path).unwrap();
        let result = p.edit_inode(
            id,
            n,
            FileEdit::write(2 * MAX_PAYLOAD, MAX_PAYLOAD, b"patch"),
        );
        assert!(
            matches!(result, Err(Error::InvalidNamespace)),
            "published a partial write over a retired inode: {result:?}"
        );
        assert!(matches!(p.sync_directory(id), Err(Error::WriterFenced)));
        drop(p);
        assert!(std::fs::read(&path).unwrap() == before);
        let m = MemberReader::open(&path, owner).unwrap();
        let v = m.recover_pool(tip.generation.get()).unwrap();
        assert_eq!(v.stamp(), tip);
        assert_eq!(&v.read_named_file(id, b"file").unwrap()[..7], b"current");
    }

    #[test]
    fn linked_sparse_file_cannot_reintroduce_an_unallocated_last_chunk() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 50 * BLOCK).unwrap();
        p.create_filesystem(id).unwrap();
        p.create_file(id, b"a", b"first").unwrap();
        let n = fs(&p.catalog, id).unwrap().lookup(b"a").unwrap().0;
        p.link_inode(id, n, b"b").unwrap();
        let at = 2 * MAX_PAYLOAD;
        p.edit_inode(id, n, FileEdit::write(at + 1, at, b"X"))
            .unwrap();
        let stale = fs(&p.catalog, id)
            .unwrap()
            .lookup(b"a")
            .unwrap()
            .1
            .data_at(2)
            .unwrap();
        let prev = p
            .edit_inode(id, n, FileEdit::write(at + 1, at, b"Y"))
            .unwrap();
        let view = p.view().unwrap();
        for name in [b"a", b"b"] {
            let bytes = view.read_named_file(id, name).unwrap();
            assert_eq!(bytes[at], b'Y');
            assert!(bytes[MAX_PAYLOAD..at].iter().all(|&b| b == 0));
        }
        // Publish an otherwise valid map with the final data row from the
        // previous edit. The inode root and both metadata tables are valid.
        let mut s = fs(&p.catalog, id).unwrap().clone();
        let g = p.revision().unwrap();
        let mut cs = s.inodes[&n].indirect.as_ref().unwrap().to_vec();
        assert!(matches!(
            cs.as_slice(),
            [Chunk::Data(_), Chunk::Hole(_), Chunk::Data(_)]
        ));
        cs[2] = Chunk::Data(stale);
        let mut rows = Vec::new();
        for c in &cs {
            c.encode(&mut rows);
        }
        let root = p
            .member
            .persist_frame(
                key(id, n, g, Kind::Metadata, 0),
                &Tree::FileChunks.encode(&rows).unwrap(),
            )
            .unwrap();
        s.inodes.insert(
            n,
            FileData {
                root,
                indirect: Some(cs.into()),
            },
        );
        s.table = p
            .stage_fs(id, g, Tree::Inodes, &encode_inodes(&s.inodes).unwrap())
            .unwrap();
        let tip = p.finish_fs(id, s, g).unwrap();
        drop(p);
        let r = MemberReader::open(&path, owner).unwrap();
        assert_eq!(r.recover_root(prev.generation.get()).unwrap().stamp, tip);
        assert_eq!(r.read_frame(&stale).unwrap(), b"X");
        assert_eq!(
            Tree::FileChunks
                .rows(&r.read_frame(&root).unwrap())
                .unwrap()
                .len(),
            3
        );
        drop(r);
        let unchanged = std::fs::read(&path).unwrap();
        assert!(matches!(
            LocalPool::import(&path, owner, prev.generation.get()),
            Err(Error::InvalidAllocation)
        ));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            unchanged,
            "refusal published a takeover"
        );
    }

    #[test]
    fn full_recovery_requires_canonical_authenticated_file_maps() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        #[derive(Clone, Copy, Debug)]
        enum Case {
            Tail,
            DigestInHole,
            ShortInterior,
            EmptyMap,
            UncountedRow,
            OneHole,
            OneData,
        }
        use Case::*;
        for case in [
            Tail,
            DigestInHole,
            ShortInterior,
            EmptyMap,
            UncountedRow,
            OneHole,
            OneData,
        ] {
            let path = t.path().join(format!("{case:?}"));
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"target", b"old").unwrap();
            let rev = p.revision().unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let (n, _) = s.lookup(b"target").unwrap();
            let mut rows = Vec::new();
            match case {
                Tail | ShortInterior => {
                    let first = if matches!(case, Tail) {
                        MAX_PAYLOAD as u32
                    } else {
                        19
                    };
                    Chunk::Hole(first).encode(&mut rows);
                    Chunk::Hole(19).encode(&mut rows);
                }
                DigestInHole => {
                    Chunk::Hole(19).encode(&mut rows);
                    rows[63] = 1;
                }
                EmptyMap => {}
                UncountedRow | OneHole => Chunk::Hole(19).encode(&mut rows),
                // This directly reachable, authenticated child is valid. Only
                // wrapping it as a one-data-row indirect map is noncanonical.
                OneData => Chunk::Data(s.inodes[&n].root).encode(&mut rows),
            }
            let mut map = Tree::FileChunks.encode(&rows).unwrap();
            if matches!(case, UncountedRow) {
                // A valid/checksummed second hole is not part of the declared leaf.
                Chunk::Hole(19).encode(&mut map);
            }
            // Authenticate this exact payload. A failed digest check would
            // test a different failure than accepting a hole with a reference.
            let root = p
                .member
                .persist_frame(key(id, n, rev, Kind::Metadata, 0), &map)
                .unwrap();
            s.inodes.get_mut(&n).unwrap().root = root;
            s.table = p
                .stage_fs(id, rev, Tree::Inodes, &encode_inodes(&s.inodes).unwrap())
                .unwrap();
            p.finish_fs(id, s, rev).unwrap();
            drop(p);
            let reader = MemberReader::open(&path, owner).unwrap();
            assert_eq!(reader.read_frame(&root).unwrap(), map);
            reader.recover_root(rev.get()).unwrap();
            let recovered = reader.recover_pool(rev.get());
            match case {
                Tail => assert_eq!(
                    recovered.unwrap().read_named_file(id, b"target").unwrap(),
                    vec![0; MAX_PAYLOAD + 19]
                ),
                UncountedRow => assert!(matches!(recovered, Err(Error::InvalidLeaf))),
                OneHole => assert_eq!(
                    recovered.unwrap().read_named_file(id, b"target").unwrap(),
                    vec![0; 19]
                ),
                DigestInHole | ShortInterior | EmptyMap | OneData => assert!(
                    matches!(recovered, Err(Error::InvalidNamespace)),
                    "{case:?}"
                ),
            }
        }
    }

    #[test]
    fn authenticated_map_with_equal_payloads_at_swapped_ordinals_refuses_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut pool =
            LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 32 * BLOCK).unwrap();
        pool.create_filesystem(id).unwrap();
        pool.create_file(id, b"target", b"old").unwrap();
        let rev = pool.revision().unwrap();
        let mut s = fs(&pool.catalog, id).unwrap().clone();
        let (n, _) = s.lookup(b"target").unwrap();
        // Fresh placements avoid a prior-generation allocation conflict masking
        // the authenticated child-key mismatch that this case exercises.
        let mut child = |i| {
            pool.member
                .persist_frame(key(id, n, rev, Kind::Data, i), &[0x6d; MAX_PAYLOAD])
                .unwrap()
        };
        let (first, second) = (child(0), child(1));
        assert_ne!(first.offset, second.offset);
        assert_eq!(
            pool.member.reader().read_frame(&first).unwrap(),
            pool.member.reader().read_frame(&second).unwrap()
        );
        let mut rows = Vec::new();
        Chunk::Data(second).encode(&mut rows);
        Chunk::Data(first).encode(&mut rows);
        let map = Tree::FileChunks.encode(&rows).unwrap();
        let root = pool
            .member
            .persist_frame(key(id, n, rev, Kind::Metadata, 0), &map)
            .unwrap();
        s.inodes.get_mut(&n).unwrap().root = root;
        s.table = pool
            .stage_fs(id, rev, Tree::Inodes, &encode_inodes(&s.inodes).unwrap())
            .unwrap();
        pool.finish_fs(id, s, rev).unwrap();
        drop(pool);
        let reader = MemberReader::open(&path, owner).unwrap();
        reader.recover_root(rev.get()).unwrap();
        assert_eq!(reader.read_frame(&root).unwrap(), map);
        assert!(matches!(
            reader.recover_pool(rev.get()),
            Err(Error::Frame(
                tidefs_canonical_frame::FrameError::HeaderMismatch
            ))
        ));
    }

    #[test]
    fn recovery_checks_file_revisions_at_each_immediate_parent() {
        #[derive(Clone, Copy, Debug)]
        enum Case {
            Reuse,
            RootBeforeBirth,
            RootAfterTable,
            ChunkBeforeBirth,
            ChunkAfterRoot,
        }
        use Case::*;
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let bytes = vec![0x5b; MAX_PAYLOAD];
        for case in [
            Reuse,
            RootBeforeBirth,
            RootAfterTable,
            ChunkBeforeBirth,
            ChunkAfterRoot,
        ] {
            let path = t.path().join(format!("{case:?}"));
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"target", &bytes).unwrap();
            let middle = p.create_file(id, b"marker", b"mark").unwrap().generation;
            let table = p.revision().unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let (n, f) = s.lookup(b"target").unwrap();
            assert!(n < middle && middle < table);
            let before = NonZeroU64::new(n.get() - 1).unwrap();
            let data = match case {
                ChunkBeforeBirth | ChunkAfterRoot => {
                    // The future chunk fits the outer table's ceiling; only
                    // the immediate map's ceiling rules it out.
                    let v = if matches!(case, ChunkBeforeBirth) {
                        before
                    } else {
                        table
                    };
                    p.member
                        .persist_frame(key(id, n, v, Kind::Data, 0), &bytes)
                        .unwrap()
                }
                _ => f.root,
            };
            assert_eq!(p.member.reader().read_frame(&data).unwrap(), bytes);
            let mut rows = Vec::new();
            Chunk::Data(data).encode(&mut rows);
            Chunk::Hole(1).encode(&mut rows);
            let map_rev = match case {
                RootBeforeBirth => before,
                RootAfterTable => table.checked_add(1).unwrap(),
                _ => middle,
            };
            let map = Tree::FileChunks.encode(&rows).unwrap();
            let root = p
                .member
                .persist_frame(key(id, n, map_rev, Kind::Metadata, 0), &map)
                .unwrap();
            assert_eq!(p.member.reader().read_frame(&root).unwrap(), map);
            s.inodes.get_mut(&n).unwrap().root = root;
            s.table = p
                .stage_fs(id, table, Tree::Inodes, &encode_inodes(&s.inodes).unwrap())
                .unwrap();
            p.finish_fs(id, s, table).unwrap();
            drop(p);
            let reader = MemberReader::open(&path, owner).unwrap();
            reader.recover_root(table.get()).unwrap();
            let recovered = reader.recover_pool(table.get());
            match case {
                Reuse => {
                    let mut expected = bytes.clone();
                    expected.push(0);
                    assert_eq!(
                        recovered.unwrap().read_named_file(id, b"target").unwrap(),
                        expected
                    );
                }
                RootBeforeBirth | ChunkBeforeBirth => assert!(
                    matches!(recovered, Err(Error::InvalidNamespace)),
                    "{case:?}"
                ),
                RootAfterTable | ChunkAfterRoot => {
                    assert!(matches!(recovered, Err(Error::InvalidLeaf)), "{case:?}")
                }
            }
        }
    }

    #[test]
    fn canonical_file_key_preserves_all_eight_inode_bytes() {
        let d = DatasetId([0xae; 16]);
        let k = key(
            d,
            NonZeroU64::new(0xfedc_ba98_7654_3210).unwrap(),
            NonZeroU64::MAX,
            Kind::Metadata,
            7,
        );
        assert_eq!(k.object.0, *b"TIDEINO\0\x10\x32\x54\x76\x98\xba\xdc\xfe");
        assert_eq!(
            (k.dataset, k.version, k.kind, k.ordinal),
            (d, u64::MAX, Kind::Metadata, 7)
        );
    }

    #[test]
    fn accepted_reference_row_reencodes_every_input_byte() {
        let member = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let dataset = DatasetId([3; 16]);
        let mut wire = [0u8; 64];
        // Syntactically valid reference, not a claim that the address is live.
        wire[..8].copy_from_slice(&0xfedc_ba98_7654_3000u64.to_le_bytes());
        wire[8] = 1;
        wire[16..24].copy_from_slice(&0xfe01_8203_8405_8607u64.to_le_bytes());
        wire[24..28].copy_from_slice(&0x0c01u32.to_le_bytes());
        wire[28] = 1;
        for (i, b) in wire[32..].iter_mut().enumerate() {
            *b = 255 - 7 * i as u8;
        }
        let chunk = Chunk::decode(&wire, member, dataset, NonZeroU64::MIN, u64::MAX, 4, 5).unwrap();
        assert_eq!(chunk.placement().unwrap().frame.key.ordinal, 4);
        let mut encoded = Vec::new();
        chunk.encode(&mut encoded);
        assert_eq!(encoded, wire);
    }

    #[test]
    fn recovery_never_treats_an_ambiguous_or_missized_descriptor_as_a_hole() {
        let id = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let decode = |row: &[u8], ordinal| {
            Chunk::decode(row, id, DatasetId([3; 16]), NonZeroU64::MIN, 2, ordinal, 2)
        };
        let mut row = vec![];
        Chunk::Hole(5).encode(&mut row);
        assert!(matches!(decode(&row, 1), Ok(Chunk::Hole(5))));
        assert!(decode(&row, 0).is_err()); // short interior row would shift following bytes
        for i in (0..24).chain(28..64) {
            row[i] = 1;
            assert!(decode(&row, 1).is_err());
            row[i] = 0;
        }
        for len in [0, MAX_PAYLOAD as u32 + 1, u32::MAX] {
            row[24..28].copy_from_slice(&len.to_le_bytes());
            assert!(decode(&row, 1).is_err());
        }
    }
}
