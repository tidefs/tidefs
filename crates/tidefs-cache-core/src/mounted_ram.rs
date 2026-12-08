// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use rustix::fs::{flock, open, openat, FlockOperation, Mode, OFlags};
use rustix::io::Errno;

pub(super) enum Admission {
    Unconfigured,
    Full,
    Reserved(Reservation),
}

/// A separate open-file description per owner. The kernel drops both locks
/// on loss of the owner; clones of its governor keep them alive during drain.
pub(super) struct Reservation {
    _slot: File,
    _policy: File,
}

pub(super) fn reserve(parent: &Path) -> io::Result<Admission> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let parent = match open(parent, flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(Admission::Unconfigured),
        Err(error) => return Err(error.into()),
    };
    let trusted = |file: &File, regular: bool| {
        let meta = file.metadata()?;
        if meta.uid() != 0 || meta.mode() & 0o022 != 0 || (regular && !meta.is_file()) {
            return Err(io::Error::other(
                "expected a root-owned cache policy entry not writable by group or others",
            ));
        }
        Ok(meta)
    };
    trusted(&parent, false)?;
    let policy = match openat(&parent, "cache-ram", flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(Admission::Unconfigured),
        Err(error) => return Err(error.into()),
    };
    trusted(&policy, false)?;
    flock(&policy, FlockOperation::NonBlockingLockShared)?;
    let read = |name: &str| openat(&policy, name, flags, Mode::empty()).map(File::from);
    let limit = read("limit")?;
    if trusted(&limit, true)?.len() > 15 {
        return Err(io::Error::other("cache RAM limit exceeds 15 bytes"));
    }
    let mut value = String::new();
    limit.take(16).read_to_string(&mut value)?;
    let count = value
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|n| *n <= 32)
        .ok_or_else(|| io::Error::other("expected cache RAM reservation count in 0..=32"))?;

    // Validate the entire roster even when the first slot is free.
    let mut slots = Vec::with_capacity(usize::from(count));
    for i in 0..count {
        let slot = read(&format!("slot-{i}"))?;
        if trusted(&slot, true)?.nlink() != 1 {
            return Err(io::Error::other("cache RAM slot must have exactly one name"));
        }
        slots.push(slot);
    }
    for slot in slots {
        match flock(&slot, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {
                return Ok(Admission::Reserved(Reservation {
                    _slot: slot,
                    _policy: policy,
                }));
            }
            Err(Errno::WOULDBLOCK) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Admission::Full)
}
