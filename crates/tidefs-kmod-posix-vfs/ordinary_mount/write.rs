// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded synchronous in-file overwrites through the existing dataset intent log.
use super::{envelope::metadata_key, namespace::Namespace, wire};
use crate::ordinary::{
    append::RawAppend, dirty, object::Objects, record_wire, unsupported, Member,
};
use kernel::{error::code, prelude::*};

const MAX_BYTES: usize = 4096;
pub(super) const MAX_RANGES: usize = 32;

pub(super) struct Writer {
    cursor: RawAppend,
    id: [u8; 16],
    root: [u64; 3],
    // All writes share one generation and keep their original inode
    // predecessors, so FUSE can fold the selected prefix into one commit.
    generation: u64,
    next_entry_id: u64,
    covered_head: u64,
    ranges: Ranges,
    fenced: bool,
}

#[derive(Default)]
pub(super) struct Ranges(KVVec<Range>);

pub(super) enum CheckpointBytes<'a> {
    Borrowed(&'a [u8]),
    Staged(KVVec<u8>),
}

impl CheckpointBytes<'_> {
    pub(super) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(bytes) => bytes,
            Self::Staged(bytes) => bytes.as_slice(),
        }
    }
}

struct Range {
    inode: u64,
    start: u64,
    bytes: KVVec<u8>,
}

impl Writer {
    pub(super) fn new(
        cursor: RawAppend,
        id: [u8; 16],
        root: &wire::Commit,
        max_data_version: u64,
        next_entry_id: u64,
        covered_head: u64,
        ranges: Ranges,
    ) -> Result<Self> {
        let generation = target_generation(root, max_data_version)?;
        Ok(Self {
            cursor,
            id,
            root: anchor(root),
            generation,
            next_entry_id,
            covered_head,
            ranges,
            fenced: false,
        })
    }

    pub(super) fn is_fenced(&self) -> bool {
        self.fenced
    }

    pub(super) fn fence(&mut self) {
        self.fenced = true;
    }

    pub(super) fn at_checkpoint_limit(
        &self,
        ns: &Namespace,
        inode: u64,
        start: u64,
        len: usize,
    ) -> Result<bool> {
        self.check()?;
        if self.covered_head != 0 || self.next_entry_id != MAX_RANGES as u64 {
            return Ok(false);
        }
        if len == 0 || len > MAX_BYTES {
            return Err(unsupported());
        }
        ns.overwrite_base(inode, start, len)?;
        Ok(self.ranges.0.iter().all(|row| row.inode == inode))
    }

    fn check(&self) -> Result<()> {
        if self.fenced {
            return Err(code::EIO);
        }
        Ok(())
    }

    pub(super) fn sync(&self, datasync: bool) -> Result<()> {
        self.check()?;
        if !datasync && !self.ranges.0.is_empty() {
            // These range intents do not carry file timestamp metadata.
            return Err(unsupported());
        }
        Ok(())
    }

    #[inline(never)]
    pub(super) fn overwrite(
        &mut self,
        member: &Member,
        ns: &Namespace,
        inode: u64,
        start: u64,
        bytes: &[u8],
        timestamp: u64,
    ) -> Result<()> {
        self.check()?;
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(unsupported());
        }
        let base = ns.overwrite_base(inode, start, bytes.len())?;
        let mut saved = KVVec::from_elem(0, bytes.len(), GFP_KERNEL)?;
        saved.as_mut_slice().copy_from_slice(bytes);
        if self.covered_head != 0 {
            let mut keys = KVVec::new();
            for entry in 0..self.covered_head {
                keys.push(
                    metadata_key(self.id, &wire::intent_entry_name(entry)),
                    GFP_KERNEL,
                )?;
                keys.push(
                    metadata_key(self.id, &wire::intent_data_name(entry)),
                    GFP_KERNEL,
                )?;
            }
            let head = [metadata_key(self.id, wire::INTENT_HEAD_NAME)];
            let mut started = false;
            let result = self
                .cursor
                .delete_raw(member, &head, &mut started)
                .and_then(|()| self.cursor.delete_raw(member, &keys, &mut started));
            if let Err(error) = result {
                self.fenced = started;
                return Err(error);
            }
            self.covered_head = 0;
            self.next_entry_id = 0;
        }
        if self.next_entry_id == MAX_RANGES as u64 {
            return Err(code::ENOSPC);
        }
        let entry_id = self.next_entry_id;
        let entry = wire::sync_range_intent(
            entry_id,
            timestamp,
            self.root,
            [
                inode,
                start,
                bytes.len() as u64,
                record_wire::checksum64(bytes),
            ],
            [base, self.generation],
        );
        let head = (entry_id + 1).to_le_bytes();
        // Stage before publishing the new head. A failed append removes the
        // unpublished in-memory patch.
        self.ranges.0.push(
            Range {
                inode,
                start,
                bytes: saved,
            },
            GFP_KERNEL,
        )?;
        let mut started = false;
        let result = self.cursor.publish_range(
            member,
            [
                (
                    metadata_key(self.id, &wire::intent_data_name(entry_id)),
                    bytes,
                ),
                (
                    metadata_key(self.id, &wire::intent_entry_name(entry_id)),
                    &entry,
                ),
                (metadata_key(self.id, wire::INTENT_HEAD_NAME), &head),
            ],
            &mut started,
        );
        if result.is_err() {
            self.ranges.0.pop();
            self.fenced = started;
        }
        if result.is_ok() {
            self.next_entry_id += 1;
        }
        result
    }

    pub(super) fn segment<'a>(
        &'a self,
        ns: &'a Namespace,
        inode: u64,
        at: u64,
        len: usize,
    ) -> Result<(Option<&'a [u8]>, usize)> {
        self.check()?;
        self.ranges.segment(ns, inode, at, len)
    }
}

fn anchor(root: &wire::Commit) -> [u64; 3] {
    [root.transaction, root.generation, root.manifest_checksum]
}

pub(super) fn target_generation(root: &wire::Commit, maximum: u64) -> Result<u64> {
    root.generation
        .max(maximum)
        .checked_add(1)
        .ok_or(code::EOVERFLOW)
}

pub(super) fn read_head(objects: &Objects<'_>, id: [u8; 16]) -> Result<u64> {
    let Some(head) = objects.read_raw_optional(metadata_key(id, wire::INTENT_HEAD_NAME), 8)? else {
        return Ok(0);
    };
    Ok(u64::from_le_bytes(
        head.as_slice().try_into().map_err(|_| dirty())?,
    ))
}

impl Ranges {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn read_selected(
        objects: &Objects<'_>,
        id: [u8; 16],
        root: &wire::Commit,
        ns: &Namespace,
        head: u64,
    ) -> Result<Self> {
        if head == 0 {
            return Ok(Self::default());
        }
        if head > MAX_RANGES as u64 {
            return Err(unsupported());
        }
        let root_anchor = anchor(root);
        let pending_generation = target_generation(root, ns.max_data_version())?;
        let mut saw_pending = false;
        let mut ranges = KVVec::new();
        for entry in 0..head {
            let raw = objects
                .read_raw_optional(
                    metadata_key(id, &wire::intent_entry_name(entry)),
                    wire::SYNC_RANGE_INTENT_BYTES,
                )?
                .ok_or_else(dirty)?;
            if raw.get(wire::INTENT_KIND_OFFSET) != Some(&wire::KIND_SYNC_WRITE_RANGE) {
                return Err(unsupported());
            }
            let range = wire::decode_sync_range_intent(&raw).ok_or_else(dirty)?;
            let _ = range.timestamp;
            let len = usize::try_from(range.length).map_err(|_| unsupported())?;
            if len == 0 || len > MAX_BYTES || range.entry != entry {
                return Err(dirty());
            }
            let pending = range.root == root_anchor
                && range.generation == pending_generation
                && ns.overwrite_base(range.inode, range.offset, len)? == range.base;
            if pending {
                saw_pending = true;
                let bytes = objects
                    .read_raw_optional(metadata_key(id, &wire::intent_data_name(entry)), len)?
                    .ok_or_else(dirty)?;
                if bytes.len() != len || record_wire::checksum64(&bytes) != range.digest {
                    return Err(dirty());
                }
                ranges.push(
                    Range {
                        inode: range.inode,
                        start: range.offset,
                        bytes,
                    },
                    GFP_KERNEL,
                )?;
                continue;
            }
            // A selected root can precede retirement of the exact old head.
            // Covered rows must precede any live rows in this append-only log.
            let covered = !saw_pending
                && range.root[0] != 0
                && range.root[0] < root.transaction
                && range.root[1] != 0
                && range.root[1] <= root.generation
                && range.root[0] >= range.root[1]
                && range.root[2] != 0
                && range.base < range.generation
                && range.generation <= root.generation
                && ns.covers_range(range.inode, range.offset, len, range.generation)?;
            if !covered {
                return Err(dirty());
            }
        }
        Ok(Self(ranges))
    }

    /// Whole-file writes can use the final payload directly. At the slot
    /// limit, a single plain extent can also absorb a partial history.
    /// Both normal publication and prepared recovery call this same fold.
    #[inline(never)]
    pub(super) fn checkpoint_file<'a>(
        &'a self,
        ns: &'a Namespace,
        head: u64,
    ) -> Result<Option<(u64, u64, CheckpointBytes<'a>)>> {
        if let Some((inode, version, bytes)) = self.whole_file(ns, head) {
            return Ok(Some((inode, version, CheckpointBytes::Borrowed(bytes))));
        }
        if head != MAX_RANGES as u64 || self.0.len() != MAX_RANGES {
            return Ok(None);
        }
        let inode = self.0[0].inode;
        if self.0.iter().any(|row| row.inode != inode) {
            return Ok(None);
        }
        let Some((version, old)) = ns.single_checkpoint_extent(inode, MAX_BYTES)? else {
            return Ok(None);
        };
        let mut bytes = KVVec::new();
        bytes.extend_from_slice(old, GFP_KERNEL)?;
        for row in self.0.iter() {
            let start = usize::try_from(row.start).map_err(|_| dirty())?;
            let stop = start.checked_add(row.bytes.len()).ok_or_else(dirty)?;
            bytes
                .as_mut_slice()
                .get_mut(start..stop)
                .ok_or_else(dirty)?
                .copy_from_slice(&row.bytes);
        }
        Ok(Some((inode, version, CheckpointBytes::Staged(bytes))))
    }

    fn whole_file<'a>(&'a self, ns: &Namespace, head: u64) -> Option<(u64, u64, &'a [u8])> {
        let last = self.0.last()?;
        if self.0.len() as u64 != head
            || !self.0.iter().all(|row| {
                row.inode == last.inode && row.start == 0 && row.bytes.len() == last.bytes.len()
            })
        {
            return None;
        }
        let old_version = ns.whole_file_version(last.inode, last.bytes.len())?;
        Some((last.inode, old_version, &last.bytes))
    }

    pub(super) fn segment<'a>(
        &'a self,
        ns: &'a Namespace,
        inode: u64,
        at: u64,
        mut len: usize,
    ) -> Result<(Option<&'a [u8]>, usize)> {
        // A newer range either supplies the first byte, or sets the end
        // of a read from an older range or from the committed namespace.
        for range in self.0.iter().rev().filter(|range| range.inode == inode) {
            if at < range.start {
                len = len.min(usize::try_from(range.start - at).unwrap_or(usize::MAX));
            } else if at - range.start < range.bytes.len() as u64 {
                let from = (at - range.start) as usize;
                let n = len.min(range.bytes.len() - from);
                return Ok((Some(&range.bytes[from..from + n]), n));
            }
        }
        ns.segment(inode, at, len)
    }
}
