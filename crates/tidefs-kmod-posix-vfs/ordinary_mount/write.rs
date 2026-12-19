// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded synchronous in-file overwrites through the existing dataset intent log.
use super::{namespace::{Attr, Namespace}, wire};
use crate::ordinary::{
    append::RawAppend, dirty, object::Objects, pool_keys_wire, publish::Credit, record_wire, unsupported, Member,
};
use kernel::{error::code, prelude::*};

const MAX_BYTES: usize = wire::ORDINARY_SYNC_RANGE_BYTES;
pub(super) const MAX_RANGES: usize = wire::ORDINARY_SYNC_RANGE_ENTRIES;

pub(super) struct Writer {
    cursor: RawAppend,
    id: [u8; 16],
    root: [u64; 3],
    base_root: [u8; 32],
    fold_credit: Option<(u64, Credit)>,
    // All writes share one generation and keep their original inode
    // predecessors, so FUSE can fold the selected prefix into one commit.
    generation: u64,
    next_entry_id: u64,
    covered_head: u64,
    ranges: Ranges,
    fenced: bool,
}

#[derive(Default)]
pub(super) struct Ranges(KVVec<Range>, [u8; 32], Option<AppendView>);

struct AppendView {
    inode: u64,
    eof: u64,
    timestamp: u64,
}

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
    /// From the same reader that admitted every selected range in this fold.
    pub(super) intent_coverage: [u8; 32],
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
            base_root: root.authentication.as_ref().ok_or_else(dirty)?.code,
            fold_credit: None,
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

    pub(super) fn checkpoint_before_overwrite(
        &self, member: &Member, ns: &Namespace, inode: u64, start: u64, len: usize,
    ) -> Result<Option<u64>> {
        self.check()?;
        if len == 0 || len > MAX_BYTES {
            return Err(unsupported());
        }
        ns.overwrite_base(inode, start, len)?;
        let Some(last) = self.ranges.0.last() else { return Ok(None); };
        if last.inode != inode || self.next_entry_id == MAX_RANGES as u64 {
            return Ok(Some(last.inode));
        }
        let Some(credit) = self.quoted_fold(inode) else { return Ok(Some(last.inode)); };
        let credit = credit.with_tombstones(1 + 2 * (self.next_entry_id as usize + 1))?;
        Ok((!self.cursor.fits_range(member, len, wire::SYNC_RANGE_INTENT_BYTES, credit)).then_some(last.inode))
    }

    pub(super) fn replenish_credit(&self, member: &Member, inode: u64, len: usize) -> Result<Option<Credit>> {
        self.check()?;
        if !self.ranges.is_empty() || self.next_entry_id != 0 {
            return Ok(None);
        }
        let fold = self.quoted_fold(inode).ok_or_else(unsupported)?;
        let old = if self.covered_head == 0 { 0 } else { 1 + 2 * self.covered_head as usize };
        let all_retirement = fold.with_tombstones(old + 3)?;
        let entry = wire::SYNC_RANGE_INTENT_BYTES;
        if self.cursor.fits_range(member, len, entry, all_retirement) {
            return Ok(None);
        }
        let need = RawAppend::range_credit(len, entry, all_retirement).ok_or(code::EOVERFLOW)?;
        Ok(self.cursor.can_move_for_range(need).then_some(need))
    }

    pub(super) fn check_empty_cursor(&self, cursor: &RawAppend, objects: &Objects<'_>) -> Result<()> {
        if &self.cursor != cursor || !self.ranges.is_empty() || self.next_entry_id != 0 {
            return Err(dirty());
        }
        let cleanup = checked_raw_cleanup_count(objects, self.id)?;
        if self.covered_head != cleanup { return Err(dirty()); }
        Ok(())
    }

    pub(super) fn check_replenished(&self, next: &Self) -> Result<()> {
        if self.id != next.id || self.root != next.root || self.base_root != next.base_root
            || self.generation != next.generation || self.covered_head != next.covered_head
            || next.next_entry_id != 0 || !next.ranges.is_empty()
        {
            return Err(dirty());
        }
        Ok(())
    }

    pub(super) fn quoted_fold(&self, inode: u64) -> Option<Credit> {
        self.fold_credit.filter(|(i, _)| *i == inode).map(|(_, quote)| quote)
    }

    pub(super) fn bind_fold_quote(&mut self, root: &wire::Commit, id: [u8; 16], inode: u64, quote: Credit) -> Result<()> {
        if id != self.id || anchor(root) != self.root || !self.ranges.is_empty()
            || root.authentication.as_ref().is_none_or(|auth| auth.code != self.base_root)
        {
            return Err(dirty());
        }
        self.fold_credit = Some((inode, quote));
        Ok(())
    }

    pub(super) fn check_full_sync_extent(&self, ns: &Namespace, inode: u64) -> Result<()> {
        self.check()?;
        // The metadata fold cannot combine pending writes to different
        // inodes or materialize a multi-extent file. Reject these before
        // selecting a data-only entry for the full-sync caller.
        if self.ranges.0.iter().any(|row| row.inode != inode)
            || ns.single_checkpoint_extent(inode)?.is_none()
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
            // Old unbound cleanup must not consume the new range's fold
            // reserve. Both deletion rounds and the new range share a stop.
            let credit = self.quoted_fold(inode).ok_or_else(unsupported)?
                .with_tombstones(1 + 2 * self.covered_head as usize + 3)?;
            if !self.cursor.fits_range(member, bytes.len(), wire::SYNC_RANGE_INTENT_BYTES, credit) {
                return Err(code::ENOSPC);
            }
            let mut keys = KVVec::new();
            for entry in 0..self.covered_head {
                keys.push(
                    pool_keys_wire::ordinary_intent_entry_key(self.id, entry),
                    GFP_KERNEL,
                )?;
                keys.push(
                    pool_keys_wire::ordinary_intent_data_key(self.id, entry),
                    GFP_KERNEL,
                )?;
            }
            let head = [pool_keys_wire::ordinary_intent_head_key(self.id)];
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
        let credit = self.quoted_fold(inode).ok_or_else(unsupported)?
            .with_tombstones(1 + 2 * (entry_id as usize + 1))?;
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
        match self.cursor.publish_range(member, self.id, self.base_root, entry_id, bytes, &entry, credit, &mut started) {
            Ok(coverage) => {
                self.ranges.1 = coverage;
                self.next_entry_id += 1;
                Ok(())
            }
            Err(error) => {
                self.ranges.0.pop();
                self.fenced = started;
                Err(error)
            }
        }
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

pub(super) fn checked_raw_cleanup_count(objects: &Objects<'_>, id: [u8; 16]) -> Result<u64> {
    match objects.read_raw_optional(pool_keys_wire::ordinary_intent_head_key(id), 8)? {
        None => Ok(0),
        Some(bytes) => {
            let count = u64::from_le_bytes(bytes.as_slice().try_into().map_err(|_| dirty())?);
            if count > MAX_RANGES as u64 { return Err(dirty()); }
            Ok(count)
        }
    }
}

pub(super) fn raw_cleanup_count(objects: &Objects<'_>, id: [u8; 16]) -> u64 {
    objects.read_raw_optional(pool_keys_wire::ordinary_intent_head_key(id), 8)
        .ok().flatten()
        .and_then(|bytes| bytes.as_slice().try_into().ok().map(u64::from_le_bytes))
        .filter(|&count| count <= MAX_RANGES as u64)
        .unwrap_or(0)
}

pub(super) fn read_head(objects: &Objects<'_>, id: [u8; 16]) -> Result<u64> {
    let Some(head) = objects.read_raw_for_intent(
        id, pool_keys_wire::ordinary_intent_head_key(id), 8,
    )? else {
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

    pub(super) fn has_append(&self) -> bool {
        self.2.is_some()
    }

    pub(super) fn project_attr(&self, inode: u64, mut attr: Attr) -> Attr {
        if let Some(view) = self.2.as_ref().filter(|v| v.inode == inode) {
            attr.set_append(view.eof, view.timestamp);
        }
        attr
    }

    // An uncovered prefix extends the authenticated dense base. A covered
    // prefix must match the installed successor; never project it twice.
    #[inline(never)]
    fn read_append(
        objects: &Objects<'_>, id: [u8; 16], root: &wire::Commit, ns: &Namespace,
        head: u64, first: wire::AppendEntry, coverage: [u8; 32], covered: bool,
    ) -> Result<Self> {
        let (birth, base, timestamp, generation, root_identity) = if covered {
            if !first.precedes(root.transaction, root.generation) {
                return Err(dirty());
            }
            // These identities come from the verified selected interval;
            // check them against the installed inode before using its view.
            (first.inode_birth, first.base, 0, first.generation, first.root)
        } else {
            let (birth, base, timestamp) = ns.append_base(first.inode, first.base_eof)?;
            (birth, base, timestamp, target_generation(root, ns.max_data_version())?, anchor(root))
        };
        let mut prior = wire::AppendPredecessor {
            entry: 0, root: root_identity, inode: first.inode, inode_birth: birth,
            base, generation, base_eof: first.base_eof, eof: first.base_eof, timestamp,
        };
        let mut rows = KVVec::new();
        for entry in 0..head {
            let row = if entry == 0 {
                first
            } else {
                let raw = objects.read_raw_for_intent(id, pool_keys_wire::ordinary_intent_entry_key(id, entry), wire::ORDINARY_APPEND_BYTES)?
                    .ok_or_else(dirty)?;
                wire::AppendEntry::decode(&raw).ok_or_else(dirty)?
            };
            let len = row.end.checked_sub(row.start)
                .filter(|&n| (1..=MAX_BYTES as u64).contains(&n)).ok_or_else(dirty)? as usize;
            prior = row.advance(prior, len).ok_or_else(dirty)?;
            let bytes = objects.read_raw_for_intent(id, pool_keys_wire::ordinary_intent_data_key(id, entry), len)?
                .ok_or_else(dirty)?;
            if bytes.len() != len || record_wire::checksum64(&bytes) != row.payload_digest {
                return Err(dirty());
            }
            rows.push(Range { inode: row.inode, start: row.start, timestamp: row.timestamp, bytes }, GFP_KERNEL)?;
        }
        let ranges = Self(rows, coverage, Some(AppendView { inode: first.inode, eof: prior.eof, timestamp: prior.timestamp }));
        if covered {
            ns.check_append_cover(first, prior.eof, prior.timestamp)?;
            ranges.check_final_bytes(ns)?;
            return Ok(Self::default());
        }
        Ok(ranges)
    }

    pub(super) fn read_selected(
        objects: &Objects<'_>,
        id: [u8; 16],
        root: &wire::Commit,
        ns: &Namespace,
        head: u64,
    ) -> Result<Self> {
        let Some(bound) = objects.intent.filter(|bound| bound.dataset == id) else {
            return if head == 0 { Ok(Self::default()) } else { Err(dirty()) };
        };
        let auth = root.authentication.as_ref().ok_or_else(dirty)?;
        let coverage = bound.coverage_digest();
        let covered_bound = auth.intent_coverage == coverage;
        if head == 0 || (!covered_bound && auth.code != bound.base_root) {
            return Err(dirty());
        }
        if head > MAX_RANGES as u64 {
            return Err(unsupported());
        }
        let root_anchor = anchor(root);
        let pending_generation = if covered_bound { 0 } else {
            target_generation(root, ns.max_data_version())?
        };
        let mut covered_identity = None;
        let mut ranges = KVVec::new();
        for entry in 0..head {
            let raw = objects
                .read_raw_for_intent(
                    id,
                    pool_keys_wire::ordinary_intent_entry_key(id, entry),
                    if entry == 0 { wire::ORDINARY_APPEND_BYTES } else { wire::SYNC_RANGE_INTENT_BYTES },
                )?
                .ok_or_else(dirty)?;
            if entry == 0 && raw.get(wire::INTENT_KIND_OFFSET) == Some(&wire::KIND_ORDINARY_APPEND) {
                let first = wire::AppendEntry::decode(&raw).ok_or_else(dirty)?;
                return Self::read_append(objects, id, root, ns, head, first, coverage, covered_bound);
            }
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
            if covered_bound {
                // A selected successor must cover the old ranges at their
                // installed generation before their bytes can be compared.
                let covered = range.root[0] != 0
                    && range.root[0] < root.transaction
                    && range.root[1] != 0
                    && range.root[1] <= root.generation
                    && range.root[0] >= range.root[1]
                    && range.root[2] != 0
                    && range.base < range.generation
                    && range.generation <= root.generation
                    && ns.covers_range(range.inode, range.offset, len, range.generation)?;
                let identity = (range.root, range.generation);
                if !covered || covered_identity.replace(identity).is_some_and(|prior| prior != identity) {
                    return Err(dirty());
                }
            } else if range.root != root_anchor || range.generation != pending_generation
                || ns.overwrite_base(range.inode, range.offset, len)? != range.base
            {
                return Err(dirty());
            }
            let bytes = objects
                .read_raw_for_intent(id, pool_keys_wire::ordinary_intent_data_key(id, entry), len)?
                .ok_or_else(dirty)?;
            if bytes.len() != len || record_wire::checksum64(&bytes) != range.digest {
                return Err(dirty());
            }
            ranges.push(
                Range { inode: range.inode, start: range.offset, timestamp: range.timestamp, bytes },
                GFP_KERNEL,
            )?;
        }
        let selected = Self(ranges, coverage, None);
        if covered_bound {
            selected.check_final_bytes(ns)?;
            return Ok(Self::default());
        }
        Ok(selected)
    }

    #[inline(never)]
    fn check_final_bytes(&self, ns: &Namespace) -> Result<()> {
        // Both readers stop at their next boundary. Overlapping rows must
        // match the last selected write, not each superseded payload.
        for range in self.0.iter() {
            let mut at = range.start;
            let end = at.checked_add(range.bytes.len() as u64).ok_or_else(dirty)?;
            while at < end {
                let limit = (end - at) as usize;
                let (Some(expected), count) = self.segment(ns, range.inode, at, limit)? else {
                    return Err(dirty());
                };
                let (actual, take) = ns.segment(range.inode, at, count)?;
                if take == 0 || actual != expected.get(..take) {
                    return Err(dirty());
                }
                at += take as u64;
            }
        }
        Ok(())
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
        if self.has_append() {
            return Err(unsupported()); // requires a growth checkpoint, not an overwrite fold
        }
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
                    intent_coverage: self.1,
                }));
            }
        }
        if matches!(checkpoint, Checkpoint::Eligible) && head != MAX_RANGES as u64 {
            return Ok(None);
        }
        let Some((version, old)) = ns.single_checkpoint_extent(last.inode)? else {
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
            intent_coverage: self.1,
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
