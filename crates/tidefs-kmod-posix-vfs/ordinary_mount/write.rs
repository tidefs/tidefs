// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One synchronous in-file overwrite through the existing dataset intent log.
use super::{envelope::metadata_key, namespace::Namespace, wire};
use crate::ordinary::{append::RawAppend, record_wire, Member};
use kernel::{error::code, prelude::*};

pub(super) const MAX_BYTES: usize = 4096;

pub(super) struct Writer {
    cursor: RawAppend,
    id: [u8; 16],
    root: [u64; 3],
    state: WriteState,
}

enum WriteState {
    Ready,
    Published {
        inode: u64,
        start: u64,
        bytes: KVVec<u8>,
    },
    Fenced,
}

impl Writer {
    pub(super) fn new(cursor: RawAppend, id: [u8; 16], root: &wire::Commit) -> Self {
        Self {
            cursor,
            id,
            root: [root.transaction, root.generation, root.manifest_checksum],
            state: WriteState::Ready,
        }
    }

    pub(super) fn needs_recovery(&self) -> bool {
        !matches!(self.state, WriteState::Ready)
    }

    pub(super) fn check(&self) -> Result<()> {
        if matches!(self.state, WriteState::Fenced) {
            return Err(code::EIO);
        }
        Ok(())
    }

    pub(super) fn sync(&self, datasync: bool) -> Result<()> {
        self.check()?;
        if !datasync && self.needs_recovery() {
            // This range intent does not carry file timestamp metadata.
            return Err(crate::ordinary::unsupported());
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
        if !matches!(self.state, WriteState::Ready) {
            return Err(code::ENOSPC);
        }
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(crate::ordinary::unsupported());
        }
        let base = ns.overwrite_base(inode, start, bytes.len())?;
        let version = self.root[1]
            .max(base)
            .checked_add(1)
            .ok_or(code::EOVERFLOW)?;
        let entry = wire::sync_range_intent(
            0,
            timestamp,
            self.root,
            [
                inode,
                start,
                bytes.len() as u64,
                record_wire::checksum64(bytes),
            ],
            [base, version],
        );
        let mut saved = KVVec::from_elem(0, bytes.len(), GFP_KERNEL)?;
        saved.as_mut_slice().copy_from_slice(bytes);
        let head = 1u64.to_le_bytes();
        let mut started = false;
        let result = self.cursor.publish_one(
            member,
            [
                (metadata_key(self.id, &wire::intent_data_name(0)), bytes),
                (metadata_key(self.id, &wire::intent_entry_name(0)), &entry),
                (metadata_key(self.id, wire::INTENT_HEAD_NAME), &head),
            ],
            &mut started,
        );
        match result {
            Ok(()) => {
                self.state = WriteState::Published {
                    inode,
                    start,
                    bytes: saved,
                }
            }
            Err(_) if started => self.state = WriteState::Fenced,
            Err(_) => (),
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
        if let WriteState::Published {
            inode: n,
            start,
            bytes,
        } = &self.state
        {
            if inode == *n {
                if at < *start {
                    len = len.min((*start - at) as usize);
                } else if at - start < bytes.len() as u64 {
                    let from = (at - start) as usize;
                    let n = len.min(bytes.len() - from);
                    return Ok((Some(&bytes[from..from + n]), n));
                }
            }
        }
        ns.segment(inode, at, len)
    }
}
