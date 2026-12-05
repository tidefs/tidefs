// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Direct small files and one possibly sparse indirect leaf for larger files. The index
//! in that leaf is the authenticated data ordinal, not an offset from media.
use super::*;
use crate::leaf::decode_ref_since;

pub(super) const MAX_FILE_BYTES: usize = Tree::FileChunks.limit() * MAX_PAYLOAD;

#[derive(Clone, Copy)]
enum Chunk {
    Data(FramePlacement),
    Hole(u32),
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
#[derive(Clone)]
pub(super) struct FileData {
    pub(super) root: FramePlacement,
    indirect: Option<Arc<[Chunk]>>,
}
impl FileData {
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
        self.indirect
            .as_ref()
            .map_or(self.root.frame.payload_len as usize, |c| {
                (c.len() - 1) * MAX_PAYLOAD + c.last().unwrap().len()
            })
    }
    pub(super) fn allocated_bytes(&self) -> u64 {
        let children = self.indirect.as_ref().map_or(0, |c| {
            c.iter().filter(|c| matches!(c, Chunk::Data(_))).count()
        });
        (1 + children as u64) * BLOCK
    }
    pub(super) fn seek(&self, offset: u64, region: crate::FileRegion) -> Option<u64> {
        let len = self.len() as u64;
        if offset >= len {
            return None;
        }
        if let Some(chunks) = &self.indirect {
            let start = offset as usize / MAX_PAYLOAD;
            for (i, chunk) in chunks.iter().enumerate().skip(start) {
                let class = match chunk {
                    Chunk::Data(_) => crate::FileRegion::Data,
                    Chunk::Hole(_) => crate::FileRegion::Hole,
                };
                if region == class {
                    return Some(offset.max((i * MAX_PAYLOAD) as u64));
                }
            }
        } else if region == crate::FileRegion::Data {
            return Some(offset);
        }
        // Every file has a virtual hole at EOF; EOF itself is not a valid start.
        (region == crate::FileRegion::Hole).then_some(len)
    }
    pub(super) fn read(
        &self,
        reader: &MemberReader,
        offset: u64,
        size: u32,
    ) -> Result<Vec<u8>, Error> {
        let len = self.len();
        if offset >= len as u64 || size == 0 {
            return Ok(Vec::new());
        }
        let start = offset as usize;
        let end = start.saturating_add(size as usize).min(len);
        let first = start / MAX_PAYLOAD;
        let last = (end - 1) / MAX_PAYLOAD;
        if first == last {
            let Some(p) = self.data_at(first) else {
                return Ok(vec![0; end - start]);
            };
            let mut data = reader.read_frame(&p)?;
            let from = start % MAX_PAYLOAD;
            data.copy_within(from..from + (end - start), 0);
            data.truncate(end - start);
            return Ok(data);
        }
        let mut out = vec![0; end - start];
        for i in first..=last {
            if let Some(p) = self.data_at(i) {
                let data = reader.read_frame(&p)?;
                let base = i * MAX_PAYLOAD;
                let (from, to) = (base.max(start), (base + data.len()).min(end));
                out[from - start..to - start].copy_from_slice(&data[from - base..to - base]);
            }
        }
        Ok(out)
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
impl Walk<'_> {
    pub(super) fn file_data(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        revision: u64,
        raw: &[u8],
    ) -> Result<FileData, Error> {
        let kind = match raw.get(28..32) {
            Some([1, 0, 0, 0]) => Kind::Data,
            Some([2, 0, 0, 0]) => Kind::Metadata,
            _ => return Err(Error::InvalidNamespace),
        };
        let root = decode_ref_since(raw, self.reader.identity, n, revision, |v| {
            key(id, n, v, kind, 0)
        })?;
        self.live(root)?;
        let bytes = self.reader.read_frame(&root)?;
        if kind == Kind::Data {
            return Ok(FileData {
                root,
                indirect: None,
            });
        }
        let rows = Tree::FileChunks.rows(&bytes)?;
        let count = rows.len();
        if count == 0 {
            return Err(Error::InvalidNamespace);
        }
        let mut chunks = Vec::with_capacity(count);
        for (i, row) in rows.enumerate() {
            let chunk = Chunk::decode(
                row,
                self.reader.identity,
                id,
                n,
                root.frame.key.version,
                i,
                count,
            )?;
            if let Chunk::Data(p) = chunk {
                // A single data frame must use the direct representation.
                if count == 1 {
                    return Err(Error::InvalidNamespace);
                }
                self.live(p)?;
                self.reader.read_frame(&p)?;
            }
            chunks.push(chunk);
        }
        Ok(FileData {
            root,
            indirect: Some(chunks.into()),
        })
    }
}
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
    fn bounds(&self, i: usize) -> (usize, std::ops::Range<usize>) {
        let base = i * MAX_PAYLOAD;
        let size = (self.len - base).min(MAX_PAYLOAD);
        let overlap = self.at.max(base)..(self.at + self.span()).min(base + size);
        (size, overlap)
    }
    fn chunk(&self, i: usize, mut prior: Vec<u8>) -> std::borrow::Cow<'a, [u8]> {
        let base = i * MAX_PAYLOAD;
        let (size, overlap) = self.bounds(i);
        if let EditOp::Write(bytes) = self.op {
            if overlap.start == base && overlap.end == base + size {
                return std::borrow::Cow::Borrowed(&bytes[base - self.at..base - self.at + size]);
            }
        }
        prior.resize(size, 0);
        if !overlap.is_empty() {
            let dest = &mut prior[overlap.start - base..overlap.end - base];
            match self.op {
                EditOp::Punch(_) => dest.fill(0),
                EditOp::Write(bytes) => {
                    dest.copy_from_slice(&bytes[overlap.start - self.at..overlap.end - self.at])
                }
            }
        }
        std::borrow::Cow::Owned(prior)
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
        metadata_frames: u64,
    ) -> Result<FileData, Error> {
        if edit.len > MAX_FILE_BYTES
            || edit
                .at
                .checked_add(edit.span())
                .is_none_or(|end| end > edit.len)
        {
            return Err(Error::FileTooLarge);
        }
        let count = edit.len.div_ceil(MAX_PAYLOAD).max(1);
        let old_count = old.map_or(0, FileData::count);
        let prior = |i| old.and_then(|f| f.data_at(i));
        let without_write = |i| -> Option<Chunk> {
            let (size, overlap) = edit.bounds(i);
            if !overlap.is_empty() {
                if matches!(edit.op, EditOp::Punch(_))
                    && (prior(i).is_none() || overlap.len() == size)
                {
                    return Some(Chunk::Hole(size as u32));
                }
                return None;
            }
            match prior(i) {
                Some(p) if p.frame.payload_len as usize == size => Some(Chunk::Data(p)),
                p if size != 0 && p.is_none_or(|p| p.frame.payload_len == 0) => {
                    Some(Chunk::Hole(size as u32))
                }
                _ => None,
            }
        };
        let changes = (0..count).filter(|&i| without_write(i).is_none()).count();
        let indirect = count > 1 || matches!(without_write(0), Some(Chunk::Hole(_)));
        self.reserve(metadata_frames + changes as u64 + u64::from(indirect))?;
        let read_old = |member: &mut FreshMember, p: FramePlacement| {
            member
                .reader()
                .read_frame(&p)
                .inspect_err(|_| member.fenced = true)
        };
        // Verify dropped data as well as replaced data before staging anything.
        for i in 0..old_count {
            if i >= count || matches!(without_write(i), Some(Chunk::Hole(_))) {
                if let Some(p) = prior(i) {
                    read_old(&mut self.member, p)?;
                }
            }
        }
        let mut prepare = |i| -> Result<_, Error> {
            let prior = prior(i)
                .map(|p| read_old(&mut self.member, p))
                .transpose()?
                .unwrap_or_default();
            Ok(edit.chunk(i, prior))
        };
        if !indirect {
            let root = if let Some(Chunk::Data(p)) = without_write(0) {
                p
            } else {
                let data = prepare(0)?;
                self.member
                    .persist_frame(key(id, n, g, Kind::Data, 0), &data)?
            };
            return Ok(FileData {
                root,
                indirect: None,
            });
        }
        let updates = (0..count)
            .filter(|&i| without_write(i).is_none())
            .map(prepare)
            .collect::<Result<Vec<_>, _>>()?;
        let mut updates = updates.into_iter();
        let mut chunks = Vec::with_capacity(count);
        let mut rows = Vec::with_capacity(count * 64);
        for i in 0..count {
            let chunk = match without_write(i) {
                Some(c) => c,
                None => Chunk::Data(
                    self.member
                        .persist_frame(key(id, n, g, Kind::Data, i), &updates.next().unwrap())?,
                ),
            };
            chunk.encode(&mut rows);
            chunks.push(chunk);
        }
        let root = self.member.persist_frame(
            key(id, n, g, Kind::Metadata, 0),
            &Tree::FileChunks.encode(&rows)?,
        )?;
        Ok(FileData {
            root,
            indirect: Some(chunks.into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_recovery_rejects_an_authenticated_map_with_a_noncanonical_hole() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for dirty in [false, true] {
            let path = t.path().join(if dirty { "digest-in-hole" } else { "hole" });
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"target", b"old").unwrap();
            let rev = p.revision().unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let (n, _) = s.lookup(b"target").unwrap();
            let mut rows = Vec::new();
            Chunk::Hole(19).encode(&mut rows);
            if dirty {
                rows[63] = 1;
            }
            let map = Tree::FileChunks.encode(&rows).unwrap();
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
            if dirty {
                assert!(matches!(recovered, Err(Error::InvalidNamespace)));
            } else {
                assert_eq!(
                    recovered.unwrap().read_named_file(id, b"target").unwrap(),
                    [0; 19]
                );
            }
        }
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
