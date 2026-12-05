// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Direct small files and one dense indirect leaf for larger files. The index
//! in that leaf is the authenticated data ordinal, not an offset from media.
use super::*;

pub(super) const MAX_FILE_BYTES: usize = Tree::FileChunks.limit() * MAX_PAYLOAD;

#[derive(Clone)]
pub(super) struct FileData {
    pub(super) root: FramePlacement,
    indirect: Option<Arc<[FramePlacement]>>,
}
impl FileData {
    fn chunks(&self) -> &[FramePlacement] {
        self.indirect
            .as_deref()
            .unwrap_or_else(|| std::slice::from_ref(&self.root))
    }
    pub(super) fn len(&self) -> usize {
        let chunks = self.chunks();
        (chunks.len() - 1) * MAX_PAYLOAD + chunks.last().unwrap().frame.payload_len as usize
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
            let mut data = reader.read_frame(&self.chunks()[first])?;
            let from = start % MAX_PAYLOAD;
            data.copy_within(from..from + (end - start), 0);
            data.truncate(end - start);
            return Ok(data);
        }
        let mut out = Vec::with_capacity(end - start);
        for i in first..=last {
            let data = reader.read_frame(&self.chunks()[i])?;
            let base = i * MAX_PAYLOAD;
            out.extend_from_slice(&data[start.saturating_sub(base)..(end - base).min(data.len())]);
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
    let mut object = [0; 16];
    object[..8].copy_from_slice(b"TIDEINO\0");
    object[8..].copy_from_slice(&inode.get().to_le_bytes());
    FrameKey {
        dataset: id,
        object: ObjectId(object),
        version: revision.get(),
        kind,
        ordinal: ordinal as u64,
    }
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
        let root = decode_ref(raw, self.reader.identity, revision, |v| {
            key(id, n, v, kind, 0)
        })?;
        if root.frame.key.version < n.get() {
            return Err(Error::InvalidNamespace);
        }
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
        if count < 2 {
            return Err(Error::InvalidNamespace);
        }
        let mut chunks = Vec::with_capacity(count);
        for (i, row) in rows.enumerate() {
            let p = decode_ref(row, self.reader.identity, root.frame.key.version, |v| {
                key(id, n, v, Kind::Data, i)
            })?;
            if p.frame.key.version < n.get()
                || p.frame.payload_len == 0
                || (i + 1 < count && p.frame.payload_len as usize != MAX_PAYLOAD)
            {
                return Err(Error::InvalidNamespace);
            }
            self.live(p)?;
            self.reader.read_frame(&p)?;
            chunks.push(p);
        }
        Ok(FileData {
            root,
            indirect: Some(chunks.into()),
        })
    }
}
pub(super) struct FileEdit<'a> {
    pub len: usize,
    pub at: usize,
    pub bytes: &'a [u8],
}
impl<'a> FileEdit<'a> {
    fn bounds(&self, i: usize) -> (usize, std::ops::Range<usize>) {
        let base = i * MAX_PAYLOAD;
        let size = (self.len - base).min(MAX_PAYLOAD);
        let overlap = self.at.max(base)..(self.at + self.bytes.len()).min(base + size);
        (size, overlap)
    }
    fn chunk(&self, i: usize, mut prior: Vec<u8>) -> std::borrow::Cow<'a, [u8]> {
        let base = i * MAX_PAYLOAD;
        let (size, overlap) = self.bounds(i);
        if overlap.start == base && overlap.end == base + size {
            return std::borrow::Cow::Borrowed(&self.bytes[base - self.at..base - self.at + size]);
        }
        prior.resize(size, 0);
        if !overlap.is_empty() {
            prior[overlap.start - base..overlap.end - base]
                .copy_from_slice(&self.bytes[overlap.start - self.at..overlap.end - self.at]);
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
                .checked_add(edit.bytes.len())
                .is_none_or(|end| end > edit.len)
        {
            return Err(Error::FileTooLarge);
        }
        let old = old.map(FileData::chunks).unwrap_or_default();
        let count = edit.len.div_ceil(MAX_PAYLOAD).max(1);
        let reuse = |i| {
            let (size, overlap) = edit.bounds(i);
            overlap.is_empty()
                && old
                    .get(i)
                    .is_some_and(|p: &FramePlacement| p.frame.payload_len as usize == size)
        };
        let changes = (0..count).filter(|&i| !reuse(i)).count();
        self.reserve(metadata_frames + changes as u64 + u64::from(count > 1))?;
        let read_old = |member: &mut FreshMember, p: &FramePlacement| {
            member
                .reader()
                .read_frame(p)
                .inspect_err(|_| member.fenced = true)
        };
        for p in old.iter().skip(count) {
            read_old(&mut self.member, p)?;
        }
        let mut prepare = |i: usize| -> Result<_, Error> {
            let prior = match old.get(i) {
                Some(p) => read_old(&mut self.member, p)?,
                None => Vec::new(),
            };
            Ok(edit.chunk(i, prior))
        };
        if count == 1 {
            let root = if reuse(0) {
                old[0]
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
            .filter(|&i| !reuse(i))
            .map(prepare)
            .collect::<Result<Vec<_>, _>>()?;
        let mut updates = updates.into_iter();
        let mut chunks = Vec::with_capacity(count);
        for i in 0..count {
            let p = if reuse(i) {
                old[i]
            } else {
                self.member
                    .persist_frame(key(id, n, g, Kind::Data, i), &updates.next().unwrap())?
            };
            chunks.push(p);
        }
        let mut rows = Vec::with_capacity(count * 64);
        for p in &chunks {
            push_ref(&mut rows, p);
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
