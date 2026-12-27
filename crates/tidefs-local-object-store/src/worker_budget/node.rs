// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use rustix::fs::{flock, open, openat, FlockOperation, Mode, OFlags};
use rustix::io::Errno;

use super::WorkerBudget;

#[derive(Debug)]
pub(super) struct SlotSet {
    // Retain the directory (and explicit policy lock, if any) to last use.
    _directory: File,
    slots: Vec<File>,
    // An open description can lock itself again; first claim its local bit.
    held: AtomicU32,
}

impl SlotSet {
    pub(super) fn open(path: &Path) -> io::Result<Option<Self>> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let directory = match open(path, flags | OFlags::DIRECTORY, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let trusted = |file: &File, regular: bool| {
            let meta = file.metadata()?;
            if meta.uid() != 0 || meta.mode() & 0o022 != 0 || (regular && !meta.is_file()) {
                return Err(io::Error::other("expected a root-owned, non-writable policy entry"));
            }
            Ok(meta)
        };
        trusted(&directory, false)?;
        flock(&directory, FlockOperation::NonBlockingLockShared)?;
        let read = |name: &str| openat(&directory, name, flags, Mode::empty()).map(File::from);
        let policy = read("limit")?;
        if trusted(&policy, true)?.len() > 15 {
            return Err(io::Error::other("worker limit exceeds 15 bytes"));
        }
        let mut value = String::new();
        policy.take(16).read_to_string(&mut value)?;
        let count = value.trim().parse::<u8>().ok().filter(|n| *n <= WorkerBudget::MAX_WORKERS)
            .ok_or_else(|| io::Error::other("expected limit in 0..=32"))?;
        let mut slots = Vec::with_capacity(usize::from(count));
        for index in 0..count {
            let slot = read(&format!("slot-{index}"))?;
            if trusted(&slot, true)?.nlink() != 1 {
                return Err(io::Error::other("worker slot must have exactly one name"));
            }
            slots.push(slot);
        }
        Ok(Some(Self { _directory: directory, slots, held: AtomicU32::new(0) }))
    }

    /// Root-only ephemeral worker identities in the provider's private
    /// directory. Never create an administrator policy or take a lock on
    /// the provider's lifetime lock. Unequal CPU views use nested suffixes
    /// of the same names, so their last, non-optional slot always agrees.
    pub(super) fn automatic(path: &Path, count: usize) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let directory = File::from(open(path, flags | OFlags::DIRECTORY, Mode::empty())?);
        let directory_meta = directory.metadata()?;
        if directory_meta.uid() != 0 || directory_meta.mode() & 0o077 != 0 {
            return Err(io::Error::other("untrusted automatic host worker directory"));
        }
        let max = usize::from(WorkerBudget::MAX_WORKERS);
        let mut slots = Vec::with_capacity(count.min(max));
        for index in max.saturating_sub(count)..max {
            let name = format!("worker-{index}");
            let file = File::from(openat(&directory, name.as_str(), flags | OFlags::CREATE,
                Mode::RUSR | Mode::WUSR)?);
            let meta = file.metadata()?;
            if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
                return Err(io::Error::other("untrusted automatic host worker slot"));
            }
            slots.push(file);
        }
        Ok(Self { _directory: directory, slots, held: AtomicU32::new(0) })
    }

    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn try_reserve(&self, count: usize) -> Option<u32> {
        self.try_reserve_in(count, &self.slots)
    }

    pub(super) fn try_reserve_optional(&self, count: usize) -> Option<u32> {
        let (_, optional) = self.slots.split_last()?;
        self.try_reserve_in(count, optional)
    }

    fn try_reserve_in(&self, count: usize, slots: &[File]) -> Option<u32> {
        if count > slots.len() {
            return None;
        }
        let mut mask = 0u32;
        for (index, slot) in slots.iter().enumerate() {
            if mask.count_ones() as usize == count {
                return Some(mask);
            }
            let bit = 1u32 << index;
            if self.held.fetch_or(bit, Ordering::Acquire) & bit != 0 {
                continue;
            }
            match flock(slot, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => mask |= bit,
                Err(Errno::WOULDBLOCK) => {
                    self.held.fetch_and(!bit, Ordering::Release);
                }
                Err(_) => {
                    // Unknown lock outcome: do not reuse this descriptor.
                    self.release(mask);
                    return None;
                }
            }
        }
        if mask.count_ones() as usize == count {
            return Some(mask);
        }
        self.release(mask);
        None
    }

    pub(super) fn release(&self, mut mask: u32) {
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            let bit = 1u32 << index;
            // Never make a slot locally available before its lock is gone.
            if flock(&self.slots[index], FlockOperation::Unlock).is_ok() {
                self.held.fetch_and(!bit, Ordering::Release);
            }
            mask &= !bit;
        }
    }
}
