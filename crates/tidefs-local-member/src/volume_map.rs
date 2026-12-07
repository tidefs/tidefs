// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Sparse 32-way range pages for canonical volumes. The small-map root is a
//! single leaf; a larger root authenticates a directory of nonempty ranges.
use super::*;
use std::ops::RangeInclusive;

const BITS: u32 = 5;
const MAX_LEVEL: u8 = 10;
const LEVEL_SHIFT: u32 = 56;
const BASE_MASK: u64 = (1 << LEVEL_SHIFT) - 1;
const _: () = assert!(u64::MAX / CHUNK < 1u64 << ((MAX_LEVEL as u32 + 1) * BITS));

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Node {
    level: u8,
    base: u64,
}
impl Node {
    fn containing(level: u8, ordinal: u64) -> Self {
        let mask = Self::span(level) - 1;
        Self {
            level,
            base: ordinal & !mask,
        }
    }
    fn span(level: u8) -> u64 {
        1 << ((u32::from(level) + 1) * BITS)
    }
    fn end(self) -> u64 {
        self.base + Self::span(self.level)
    }
    fn for_tip(max: u64) -> Self {
        let level = (1..=MAX_LEVEL)
            .find(|&level| max < Self::span(level))
            .expect("admitted ordinal");
        Self { level, base: 0 }
    }
    fn from_wire(raw: u64) -> Result<Self, Error> {
        let level = (raw >> LEVEL_SHIFT) as u8;
        let base = raw & BASE_MASK;
        if level >= MAX_LEVEL || base >= Self::span(MAX_LEVEL) {
            return Err(Error::InvalidVolume);
        }
        let node = Self::containing(level, base);
        if node.base != base {
            return Err(Error::InvalidVolume);
        }
        Ok(node)
    }
    fn wire(self) -> u64 {
        (u64::from(self.level) << LEVEL_SHIFT) | self.base
    }
    fn page_key(self, id: DatasetId, g: NonZeroU64) -> FrameKey {
        FrameKey {
            object: ObjectId(*b"TIDE:VOL:IDX:v1\0"),
            ..key(id, Kind::Metadata, self.wire(), g)
        }
    }
}

pub(super) type Pages = BTreeMap<Node, FramePlacement>;

pub(super) fn encode_leaf<'a>(
    chunks: impl IntoIterator<Item = (&'a u64, &'a FramePlacement)>,
) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for (ordinal, p) in chunks {
        rows.extend_from_slice(&ordinal.to_le_bytes());
        push_ref(&mut rows, p);
    }
    Tree::Volume.encode(&rows)
}

fn encode_index(node: Node, pages: &Pages) -> Result<Vec<u8>, Error> {
    let from = Node {
        level: node.level - 1,
        base: node.base,
    };
    let to = Node {
        base: node.end(),
        ..from
    };
    let mut rows = Vec::new();
    for (child, p) in pages.range(from..to) {
        rows.extend_from_slice(&child.wire().to_le_bytes());
        push_ref(&mut rows, p);
    }
    if rows.is_empty() {
        return Err(Error::InvalidVolume);
    }
    Tree::VolumeIndex.encode(&rows)
}

/// Count the exact new metadata pages before touching member slots. `added`
/// names the pending data frames (their old entries have already been removed).
pub(super) struct MapEdit {
    top: Option<Node>,
    pages: Vec<(Node, bool)>,
    frames: usize,
}
impl MapEdit {
    pub(super) fn plan(
        v: &Volume,
        added: impl ExactSizeIterator<Item = u64> + Clone,
        dirty: RangeInclusive<u64>,
    ) -> Self {
        if v.chunks.len() + added.len() <= Tree::Volume.limit() {
            return Self {
                top: None,
                pages: Vec::new(),
                frames: 1,
            };
        }
        let max = v
            .chunks
            .keys()
            .copied()
            .chain(added.clone())
            .max()
            .expect("nonempty map");
        let top = Node::for_tip(max);
        let mut level: BTreeSet<_> = v
            .chunks
            .keys()
            .copied()
            .chain(added)
            .map(|q| Node::containing(0, q))
            .collect();
        let mut pages = Vec::new();
        let mut frames = 1;
        for depth in 0..top.level {
            let next = if depth + 1 < top.level {
                level
                    .iter()
                    .map(|n| Node::containing(depth + 1, n.base))
                    .collect()
            } else {
                BTreeSet::new()
            };
            for node in level {
                let touched = node.end() > *dirty.start() && node.base <= *dirty.end();
                let write = touched || !v.pages.contains_key(&node);
                frames += usize::from(write);
                pages.push((node, write));
            }
            level = next;
        }
        Self {
            top: Some(top),
            pages,
            frames,
        }
    }
    pub(super) fn frames(&self) -> usize {
        self.frames
    }

    pub(super) fn persist(
        self,
        v: &mut Volume,
        id: DatasetId,
        g: NonZeroU64,
        mut stage: impl FnMut(FrameKey, &[u8]) -> Result<FramePlacement, Error>,
    ) -> Result<(), Error> {
        let mut pages = Pages::new();
        for (node, write) in self.pages {
            let placement = if !write {
                *v.pages.get(&node).ok_or(Error::InvalidVolume)?
            } else {
                let bytes = if node.level == 0 {
                    encode_leaf(v.chunks.range(node.base..node.end()))?
                } else {
                    encode_index(node, &pages)?
                };
                stage(node.page_key(id, g), &bytes)?
            };
            pages.insert(node, placement);
        }
        let root = match self.top {
            Some(top) => encode_index(top, &pages)?,
            None => encode_leaf(&v.chunks)?,
        };
        v.manifest = stage(key(id, Kind::Metadata, 0, g), &root)?;
        v.pages = pages;
        Ok(())
    }
}

impl Volume {
    pub(super) fn verify_map(
        &self,
        reader: &MemberReader,
        offset: u64,
        end: u64,
    ) -> Result<bool, Error> {
        if self.pages.is_empty() {
            return Ok(reader.read_frame(&self.manifest)? == encode_leaf(&self.chunks)?);
        }
        // The exact decoded graph is held under the owner or reader lock.
        // A missing child is a hole only after checking its parent. The root
        // and every indexed page intersecting this request are authenticated.
        reader.verify_frame(&self.manifest)?;
        if offset < end {
            let first = offset / CHUNK;
            let last = (end - 1) / CHUNK;
            for level in 0..MAX_LEVEL {
                let a = Node::containing(level, first);
                let b = Node::containing(level, last);
                for (_, placement) in self.pages.range(a..=b) {
                    reader.verify_frame(placement)?;
                }
            }
        }
        Ok(true)
    }
}

impl Walk<'_> {
    pub(super) fn volume(
        &mut self,
        id: DatasetId,
        capacity: u64,
        manifest: FramePlacement,
    ) -> Result<Volume, Error> {
        self.shared_frame(manifest)?;
        let bytes = self.reader.read_frame(&manifest)?;
        let mut v = Volume {
            capacity,
            manifest,
            chunks: BTreeMap::new(),
            pages: Pages::new(),
        };
        if bytes.get(10..12) == Some(&(Tree::VolumeIndex as u16).to_le_bytes()) {
            let rows = Tree::VolumeIndex.rows(&bytes)?;
            let head = rows.clone().next().ok_or(Error::InvalidVolume)?;
            let level = Node::from_wire(u64_at(head, 0))?.level + 1;
            self.index(id, &mut v, Node { level, base: 0 }, manifest, rows)?;
            let (&max, _) = v.chunks.last_key_value().ok_or(Error::InvalidVolume)?;
            if v.chunks.len() <= Tree::Volume.limit() || Node::for_tip(max).level != level {
                return Err(Error::InvalidVolume);
            }
        } else {
            self.map_rows(id, &mut v, None, manifest, &bytes)?;
        }
        Ok(v)
    }

    fn index(
        &mut self,
        id: DatasetId,
        v: &mut Volume,
        parent: Node,
        bound: FramePlacement,
        rows: std::slice::ChunksExact<'_, u8>,
    ) -> Result<(), Error> {
        if rows.len() == 0 || rows.len() > (1 << BITS) {
            return Err(Error::InvalidVolume);
        }
        let mut last = None;
        for row in rows {
            let node = Node::from_wire(u64_at(row, 0))?;
            if node.level + 1 != parent.level
                || node.base < parent.base
                || node.end() > parent.end()
                || last.is_some_and(|p| p >= node.base)
            {
                return Err(Error::InvalidVolume);
            }
            last = Some(node.base);
            let p = decode_ref(
                &row[8..],
                self.reader.identity,
                bound.frame.key.version,
                |g| node.page_key(id, g),
            )?;
            self.shared_frame(p)?;
            let bytes = self.reader.read_frame(&p)?;
            v.pages.insert(node, p);
            if node.level == 0 {
                self.map_rows(id, v, Some(node), p, &bytes)?;
            } else {
                self.index(id, v, node, p, Tree::VolumeIndex.rows(&bytes)?)?;
            }
        }
        Ok(())
    }

    fn map_rows(
        &mut self,
        id: DatasetId,
        v: &mut Volume,
        page: Option<Node>,
        bound: FramePlacement,
        bytes: &[u8],
    ) -> Result<(), Error> {
        let rows = Tree::Volume.rows(bytes)?;
        if page.is_some() && rows.len() == 0 {
            return Err(Error::InvalidVolume);
        }
        for row in rows {
            let ordinal = u64_at(row, 0);
            if page.is_some_and(|n| !(n.base..n.end()).contains(&ordinal))
                || v.chunks
                    .last_key_value()
                    .is_some_and(|(k, _)| *k >= ordinal)
            {
                return Err(Error::InvalidVolume);
            }
            let p = crate::leaf::decode_using(
                &row[8..],
                self.reader.identity,
                bound.frame.key.version,
                |rev| key(id, Kind::Data, ordinal, rev),
                Some(self.reader.layout),
            )?;
            if p.frame.payload_len as usize != chunk_len(v.capacity, ordinal)? {
                return Err(Error::InvalidVolume);
            }
            if self.reader.layout.external(&p) {
                let bits = self.retained.external;
                let slot = p.offset;
                self.retained.external = include!("authority_mark.in");
                self.logical(p)?;
                self.reader.verify_frame(&p)?;
            } else {
                self.verify_local_data(p)?;
            }
            v.chunks.insert(ordinal, p);
        }
        Ok(())
    }
}
