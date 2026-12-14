// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! No directory enumeration or pathname-based adoption. Only the last strong
//! pin on an object created in this process can enqueue its owned inode.
use super::*;
use rustix::fs::{statat, unlinkat, AtFlags};
use std::{
    collections::VecDeque,
    os::unix::fs::MetadataExt,
    sync::{Arc, Mutex, Weak},
};
#[derive(Debug)]
pub(super) struct Candidate {
    id: PackId,
    file: File,
    bytes: u64,
    unlinked: bool,
    // Drop after `file`. Moving this candidate to retirement does not
    // return custody credit, including when a directory sync is uncertain.
    #[cfg(target_os = "linux")]
    _charge: Option<node_custody::Lease>,
}
#[derive(Debug, Default)]
pub(super) struct Pending(Mutex<VecDeque<Candidate>>);
#[derive(Debug)]
pub(super) struct PackPin {
    candidate: Option<Candidate>,
    identity: (u64, u64),
    queue: Weak<Pending>,
    pid: u32,
}
impl PackPin {
    #[cfg(target_os = "linux")]
    pub(super) fn file(&self) -> &File {
        &self.candidate.as_ref().expect("live pack pin").file
    }

    pub(super) fn body_frames(&self) -> usize {
        // The seal path supplies the size of the complete object, including
        // its header, before creating any placements that hold this pin.
        let bytes = self.candidate.as_ref().expect("live pack pin").bytes;
        (bytes / BLOCK - 1) as usize
    }

    /// The original descriptor remains live, so its inode cannot be reused.
    pub(super) fn same_inode(&self, other: &std::fs::Metadata) -> bool {
        self.identity == (other.dev(), other.ino())
    }
}
impl Drop for PackPin {
    fn drop(&mut self) {
        if self.pid != std::process::id() {
            return;
        }
        if let (Some(q), Some(c)) = (self.queue.upgrade(), self.candidate.take()) {
            if let Ok(mut pending) = q.0.lock() {
                pending.push_back(c);
            }
        }
    }
}
#[derive(Debug, Eq, PartialEq)]
pub enum Retirement {
    Idle,
    Unlinked { bytes: u64 },
    Missing,
    Refused,
}
impl PackDirectory {
    pub(super) fn pin(
        &self, id: PackId, file: File, bytes: u64, identity: (u64, u64),
        #[cfg(target_os = "linux")] charge: Option<node_custody::Lease>,
    ) -> Arc<PackPin> {
        Arc::new(PackPin {
            candidate: Some(Candidate {
                id,
                file,
                bytes,
                unlinked: false,
                #[cfg(target_os = "linux")]
                _charge: charge,
            }),
            identity,
            queue: Arc::downgrade(&self.pending),
            pid: self.pid,
        })
    }
    pub(super) fn owns_pin(&self, pin: &PackPin) -> bool {
        self.pid == std::process::id() && pin.queue.ptr_eq(&Arc::downgrade(&self.pending))
    }
    pub(crate) fn pending_retirements(&self) -> Result<usize, Error> {
        Ok(self.pending.0.lock().map_err(|_| Error::WriterFenced)?.len())
    }
    /// Consider at most one object. No foreground lock is held for inspection,
    /// unlink or directory sync. Retry after an uncertain sync never unlinks
    /// again. A conflicting name is left intact and no free-space credit issued.
    pub fn retire_one(&self) -> Result<Retirement, Error> {
        if self.pid != std::process::id() {
            return Err(Error::WriterFenced);
        }
        let _only = self.reaper.lock().map_err(|_| Error::WriterFenced)?;
        let Some(mut c) = self
            .pending
            .0
            .lock()
            .map_err(|_| Error::WriterFenced)?
            .pop_front()
        else {
            return Ok(Retirement::Idle);
        };
        let result = self.retire(&mut c);
        if result.is_err() {
            let mut queue = self.pending.0.lock().map_err(|_| Error::WriterFenced)?;
            // Neither the live worker nor detach can pass a failed head.
            // Keep the same inode and its unlink state for the next attempt.
            queue.push_front(c);
        }
        result
    }
    fn retire(&self, c: &mut Candidate) -> Result<Retirement, Error> {
        if !c.unlinked {
            let name = c.id.name();
            let found = match statat(&self.dir, &name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(m) => m,
                Err(rustix::io::Errno::NOENT) => return Ok(Retirement::Missing),
                Err(e) => return Err(io::Error::from(e).into()),
            };
            // Holding the create-time inode prevents reuse of its inode number.
            // The exclusive directory lock serializes cooperating mutators;
            // noncooperating directory mutation is outside local admission.
            let own = c.file.metadata()?;
            let same = own.dev() == found.st_dev as u64 && own.ino() == found.st_ino as u64;
            let sole = own.nlink() == 1 && found.st_nlink == 1;
            let exact = own.len() == c.bytes;
            let header_ok = || -> Result<bool, Error> {
                let mut h = [0; FRAME_BYTES];
                c.file.read_exact_at(&mut h, 0).map_err(Error::PackRetirementHeader)?;
                Ok(blake3::hash(&h).as_bytes() == &c.id.0)
            };
            if !include!("pack_unlink.in") {
                return Ok(Retirement::Refused);
            }
            // A new unlink must still belong to the admitted quota owner.
            // After unlink, retry only the directory sync.
            #[cfg(target_os = "linux")]
            {
                self.check_directory_owner()?;
                if let Some(expected) = self.quota {
                    expected.check(&c.file, false)?;
                }
            }
            unlinkat(&self.dir, name, AtFlags::empty()).map_err(|error| match error {
                rustix::io::Errno::ROFS => Error::ReadOnlyPackUnlink(error.into()),
                _ => io::Error::from(error).into(),
            })?;
            c.unlinked = true;
        }
        self.dir.sync_all().map_err(Error::PackRetirementSync)?;
        Ok(Retirement::Unlinked { bytes: c.bytes })
    }
}
