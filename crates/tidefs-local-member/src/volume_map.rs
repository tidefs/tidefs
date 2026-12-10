// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Sparse 32-way range pages for canonical volumes. The small-map root is a
//! single leaf; a larger root authenticates a directory of nonempty ranges.
use super::*;
use std::ops::RangeInclusive;

use tidefs_canonical_frame::volume_wire::{Node, MAX_LEVEL, RADIX};

pub(super) type Pages = BTreeMap<Node, FramePlacement>;

fn leaf_row(ordinal: u64, p: &FramePlacement) -> [u8; Tree::Volume.stride()] {
    let mut row = [0; Tree::Volume.stride()];
    row[..8].copy_from_slice(&ordinal.to_le_bytes());
    row[8..].copy_from_slice(&encode_ref(p));
    row
}

pub(super) fn encode_leaf<'a>(
    chunks: impl IntoIterator<Item = (&'a u64, &'a FramePlacement)>,
) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for (&ordinal, p) in chunks {
        rows.extend_from_slice(&leaf_row(ordinal, p));
    }
    Tree::Volume.encode(&rows)
}

fn leaf_matches(chunks: &BTreeMap<u64, FramePlacement>, bytes: &[u8]) -> Result<bool, Error> {
    let header = Tree::Volume.header(chunks.len())?;
    let Some(rows) = bytes.strip_prefix(header.as_slice()) else {
        return Ok(false);
    };
    Ok(rows.len() == chunks.len() * Tree::Volume.stride()
        && rows.chunks_exact(Tree::Volume.stride()).zip(chunks)
            .all(|(row, (&ordinal, p))| row == leaf_row(ordinal, p)))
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
    writes: Vec<Node>,
    removes: Vec<Node>,
    trim_levels: bool,
}
impl MapEdit {
    pub(super) fn plan(
        v: &Volume,
        added: impl ExactSizeIterator<Item = u64> + Clone,
        dirty: &[RangeInclusive<u64>],
    ) -> Self {
        let mut edit = Self {
            top: None,
            writes: Vec::new(),
            removes: Vec::new(),
            trim_levels: false,
        };
        if v.chunks.len() + added.len() <= Tree::Volume.limit() {
            return edit;
        }
        let max = v
            .chunks
            .last_key_value()
            .map(|(&q, _)| q)
            .into_iter()
            .chain(added.clone())
            .max()
            .expect("nonempty map");
        let top = Node::for_tip(max);
        edit.top = Some(top);
        let Some((&last, _)) = v.pages.last_key_value() else {
            // Promotion: every child of the former inline map must be staged,
            // including leaves outside this request. There are no carried pages.
            let mut pages = BTreeSet::new();
            for q in v.chunks.keys().copied().chain(added) {
                for level in 0..top.level {
                    pages.insert(Node::containing(level, q));
                }
            }
            edit.writes.extend(pages);
            return edit;
        };
        let old_height = last.level + 1;
        edit.trim_levels = top.level < old_height;
        let mut affected = BTreeSet::new();
        for level in 0..top.level {
            for range in dirty {
                let mut n = Node::containing(level, *range.start());
                while n.base <= *range.end() {
                    affected.insert(n);
                    n.base = n.end();
                }
            }
            if level >= old_height {
                // With a higher root the old zero-base path now needs its
                // own child placements, even outside the dirty ranges.
                let n = Node { level, base: 0 };
                let (start, end) = (n.base, n.end());
                if !include!("volume_map_touched.inc") {
                    affected.insert(n);
                }
            }
        }
        for n in affected {
            let span = n.base..n.end();
            if v.chunks.range(span.clone()).next().is_some()
                || added.clone().any(|q| span.contains(&q))
            {
                edit.writes.push(n);
            } else if v.pages.contains_key(&n) {
                edit.removes.push(n);
            }
        }
        edit
    }
    pub(super) fn frames(&self) -> usize {
        1 + self.writes.len()
    }

    pub(super) fn persist(
        self,
        v: &mut Volume,
        id: DatasetId,
        g: NonZeroU64,
        mut stage: impl FnMut(FrameKey, &[u8]) -> Result<FramePlacement, Error>,
    ) -> Result<(), Error> {
        // v is private to the transaction. A staging error discards it; carried
        // pages never leave the map or acquire a new physical placement.
        if self.trim_levels {
            let top = self.top.expect("indexed map");
            v.pages.split_off(&top);
        }
        for n in self.removes {
            v.pages.remove(&n);
        }
        for n in self.writes {
            let bytes = if n.level == 0 {
                encode_leaf(v.chunks.range(n.base..n.end()))?
            } else {
                encode_index(n, &v.pages)?
            };
            v.pages.insert(n, stage(n.page_key(id, g), &bytes)?);
        }
        let root = match self.top {
            Some(top) => encode_index(top, &v.pages)?,
            None => {
                v.pages.clear();
                encode_leaf(&v.chunks)?
            }
        };
        v.manifest = stage(key(id, Kind::Metadata, 0, g), &root)?;
        Ok(())
    }
}

impl Volume {
    pub(super) fn verify_map(
        &self,
        reader: &MemberReader,
        offset: u64,
        end: u64,
        checked_manifest: Option<&[u8]>,
    ) -> Result<bool, Error> {
        if self.pages.is_empty() {
            // Compare the entire verified leaf, including rows outside this
            // request. An absent row can become a hole only after this check.
            return match checked_manifest {
                Some(bytes) => leaf_matches(&self.chunks, bytes),
                None => reader.with_frame(&self.manifest, |bytes| leaf_matches(&self.chunks, bytes))?,
            };
        }
        // The exact decoded graph is held under the owner or reader lock.
        // A missing child is a hole only after checking its parent. The root
        // and every indexed page intersecting this request are authenticated.
        if checked_manifest.is_none() {
            reader.verify_frame(&self.manifest)?;
        }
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
            let level = Node::from_wire(u64_at(head, 0)).ok_or(Error::InvalidVolume)?.level + 1;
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
        if rows.len() == 0 || rows.len() > RADIX {
            return Err(Error::InvalidVolume);
        }
        let mut last = None;
        for row in rows {
            let node = parent.child(u64_at(row, 0), last).ok_or(Error::InvalidVolume)?;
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
            if page.is_some_and(|n| !n.contains(ordinal))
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

#[cfg(test)]
#[path = "volume_map/dirty_tests.rs"]
mod dirty_tests;
