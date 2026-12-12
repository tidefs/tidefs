// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded synchronous in-file overwrites through the existing dataset intent log.
use super::{envelope::metadata_key, namespace::Namespace, wire};
use crate::ordinary::{append::RawAppend, record_wire, unsupported, Member};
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
    ranges: KVVec<Range>,
    fenced: bool,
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
    ) -> Result<Self> {
        let generation = root
            .generation
            .max(max_data_version)
            .checked_add(1)
            .ok_or(code::EOVERFLOW)?;
        Ok(Self {
            cursor,
            id,
            root: [root.transaction, root.generation, root.manifest_checksum],
            generation,
            ranges: KVVec::new(),
            fenced: false,
        })
    }

    pub(super) fn needs_recovery(&self) -> bool {
        self.fenced || !self.ranges.is_empty()
    }

    fn check(&self) -> Result<()> {
        if self.fenced {
            return Err(code::EIO);
        }
        Ok(())
    }

    pub(super) fn sync(&self, datasync: bool) -> Result<()> {
        self.check()?;
        if !datasync && self.needs_recovery() {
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
        if self.ranges.len() == MAX_RANGES {
            return Err(code::ENOSPC);
        }
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(unsupported());
        }
        let base = ns.overwrite_base(inode, start, bytes.len())?;
        let entry_id = self.ranges.len() as u64;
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
        // Allocate and stage before I/O while the caller holds its mount
        // lock. A failed append removes the unpublished in-memory patch.
        let mut saved = KVVec::from_elem(0, bytes.len(), GFP_KERNEL)?;
        saved.as_mut_slice().copy_from_slice(bytes);
        self.ranges.push(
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
            self.ranges.pop();
            self.fenced = started;
        }
        result
    }

    pub(super) fn segment<'a>(
        &'a self,
        ns: &'a Namespace,
        inode: u64,
        at: u64,
        mut len: usize,
    ) -> Result<(Option<&'a [u8]>, usize)> {
        self.check()?;
        // A newer range either supplies the first byte, or sets the end
        // of a read from an older range or from the committed namespace.
        for range in self
            .ranges
            .iter()
            .rev()
            .filter(|range| range.inode == inode)
        {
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
