// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded synchronous in-file overwrites through the existing dataset intent log.
use super::{envelope::metadata_key, namespace::Namespace, wire};
use crate::ordinary::{
    append::RawAppend, dirty, object::Objects, record_wire, unsupported, Member,
};
use kernel::{error::code, prelude::*};

const MAX_BYTES: usize = wire::ORDINARY_SYNC_RANGE_BYTES;
pub(super) const MAX_RANGES: usize = wire::ORDINARY_SYNC_RANGE_ENTRIES;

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

#[derive(Clone, Copy)]
pub(super) enum Checkpoint {
    Eligible,
    Fsync(u64),
    Prepared,
}

pub(super) struct CheckpointFile<'a> {
    pub(super) inode: u64,
    pub(super) version: u64,
    pub(super) timestamp: u64,
    pub(super) bytes: CheckpointBytes<'a>,
}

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
    timestamp: u64,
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

    pub(super) fn check_full_sync_extent(&self, ns: &Namespace, inode: u64) -> Result<()> {
        self.check()?;
        // The metadata fold cannot combine pending writes to different
        // inodes or materialize a multi-extent file. Reject these before
        // selecting a data-only entry for the full-sync caller.
        if self.ranges.0.iter().any(|row| row.inode != inode)
            || ns.single_checkpoint_extent(inode, MAX_BYTES)?.is_none()
        {
            return Err(unsupported());
        }
        ns.inode_row(inode)?;
        Ok(())
    }

    fn check(&self) -> Result<()> {
        if self.fenced {
            return Err(code::EIO);
        }
        Ok(())
    }

    pub(super) fn needs_checkpoint(&self, inode: u64, datasync: bool) -> Result<bool> {
        self.check()?;
        Ok(!datasync && self.latest_timestamp(inode).is_some())
    }

    pub(super) fn latest_timestamp(&self, inode: u64) -> Option<u64> {
        self.ranges
            .0
            .iter()
            .rev()
            .find(|row| row.inode == inode)
            .map(|row| row.timestamp)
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
                timestamp,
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
            if range.timestamp > i64::MAX as u64 {
                return Err(dirty());
            }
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
                        timestamp: range.timestamp,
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

    /// Reconstruct the same bounded file for synchronous publication and
    /// prepared repair. A settled cold open need not fold a short partial
    /// history unless explicitly asked to make its metadata durable.
    #[inline(never)]
    pub(super) fn checkpoint_file<'a>(
        &'a self,
        ns: &'a Namespace,
        head: u64,
        checkpoint: Checkpoint,
    ) -> Result<Option<CheckpointFile<'a>>> {
        let Some(last) = self.0.last() else {
            return Ok(None);
        };
        if self.0.len() as u64 != head
            || matches!(checkpoint, Checkpoint::Fsync(n) if n != last.inode)
            // Only explicit full sync (and its exact prepared replay) folds
            // an inode with aliases. Automatic checkpoint admission is unchanged.
            || (matches!(checkpoint, Checkpoint::Eligible) && ns.attr(last.inode)?.links() != 1)
            || self.0.iter().any(|row| row.inode != last.inode)
        {
            return Ok(None);
        }
        if let Some(version) = ns.whole_file_version(last.inode, last.bytes.len()) {
            if self
                .0
                .iter()
                .all(|row| row.start == 0 && row.bytes.len() == last.bytes.len())
            {
                return Ok(Some(CheckpointFile {
                    inode: last.inode,
                    version,
                    timestamp: last.timestamp,
                    bytes: CheckpointBytes::Borrowed(&last.bytes),
                }));
            }
        }
        if matches!(checkpoint, Checkpoint::Eligible) && head != MAX_RANGES as u64 {
            return Ok(None);
        }
        let Some((version, old)) = ns.single_checkpoint_extent(last.inode, MAX_BYTES)? else {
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
        Ok(Some(CheckpointFile {
            inode: last.inode,
            version,
            timestamp: last.timestamp,
            bytes: CheckpointBytes::Staged(bytes),
        }))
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
