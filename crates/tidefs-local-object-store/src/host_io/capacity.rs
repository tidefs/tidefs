// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Capacity is an open-description loan at registration, never a request
//! to the provider while the owner holds a Pool or dataset lock.
use super::{invalid, MAX_IMAGE, MAX_PORTS, MAX_RELOCATION, MAX_WIDE_READ_IMAGE};
use rustix::fs::{flock, openat, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;

const UNIT: usize = 64;
const DEFAULT_MIB: usize = 2048;
const FLAGS: OFlags = OFlags::RDONLY.union(OFlags::CLOEXEC).union(OFlags::NOFOLLOW).union(OFlags::NONBLOCK);

// 16 MiB scratch base, 16 MiB for ordinary compute results, one wide
// replica pair, full relocation source + return, and maintenance/barrier
// images. The width term covers additional scratch, input transit
// (including a second image), detached mirror results, and read/write
// ports. Retained dirty bytes stay on the Pool's independent dirty ledger.
const _: () = {
    const MIB: usize = 1 << 20;
    assert!(32 * MIB + 2 * MAX_WIDE_READ_IMAGE + 2 * MAX_RELOCATION + 16 * MAX_IMAGE <= 64 * MIB);
    // Each ASSEMBLE uses the same backing in both directions. Even a
    // full-sized projection fits the transfer grant. The import charges
    // the excess over a regular result to its own scratch before issue.
    assert!(4 * MIB + (3 * 2 + 2 * 2 + 2 * 2) * MAX_IMAGE
        + (super::projection::MAX_ASSEMBLY - MAX_IMAGE) <= 12 * MIB);
};
const _: () = assert!(units(MAX_PORTS) <= 3);

pub(super) const fn units(width: usize) -> usize { (64 + 12 * width).div_ceil(UNIT) }

/// Keep the same directory as the listener's lifetime lock. Each unit
/// uses a distinct open description; never explicitly unlock a shared
/// description on either end of the service connection.
pub(super) struct Capacity {
    root: File,
    slots: usize,
    uid: u32,
}

fn trusted(file: &File, uid: u32) -> io::Result<std::fs::Metadata> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(invalid("untrusted capacity entry"));
    }
    Ok(meta)
}

// Read both startup limits through the same directory and file policy.
// A missing setting selects the default. Never silently replace a bad one.
fn read_mib(root: &File, uid: u32, name: &str) -> io::Result<Option<u64>> {
    let file = match openat(root, name, FLAGS, Mode::empty()) {
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(policy) => File::from(policy),
    };
    if trusted(&file, uid)?.len() > 15 { return Err(invalid("capacity policy is too long")); }
    let mut value = String::new();
    file.take(16).read_to_string(&mut value)?;
    if value.len() > 15 { return Err(invalid("capacity policy is too long")); }
    value.trim().parse::<u64>().map(Some).map_err(|_| invalid("expected an unsigned MiB limit"))
}

/// The Pool owner, not the provider, applies this per-import ceiling.
pub fn import_dirty_mib() -> io::Result<Option<u64>> {
    read_mib(&File::open(super::worker_directory()?)?, 0, "dirty-mib")
}

impl Capacity {
    pub(super) fn open(root: File) -> io::Result<Self> {
        let uid = root.metadata()?.uid();
        let mib = match read_mib(&root, uid, "transient-mib")? {
            None => DEFAULT_MIB,
            Some(n @ 128..=24576) if n as usize % UNIT == 0 => n as usize,
            Some(_) => return Err(invalid("expected transient-mib in 128..=24576 in 64 MiB units")),
        };
        Ok(Self { root, slots: mib / UNIT, uid })
    }

    pub(super) fn take(&self, width: usize) -> io::Result<Option<Vec<File>>> {
        let need = units(width);
        let mut grant = Vec::with_capacity(need);
        for n in 0..self.slots {
            let name = format!("return-{n}");
            let file = File::from(openat(&self.root, name.as_str(), FLAGS | OFlags::CREATE, Mode::RUSR | Mode::WUSR)?);
            let meta = trusted(&file, self.uid)?;
            if meta.len() != 0 { return Err(invalid("capacity lock is not empty")); }
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => grant.push(file),
                Err(Errno::WOULDBLOCK) => continue,
                Err(error) => return Err(error.into()),
            }
            if grant.len() == need { return Ok(Some(grant)); }
        }
        Ok(None)
    }
}

pub(super) fn accept(files: &[File], width: usize, uid: u32) -> io::Result<()> {
    if files.len() != units(width) { return Err(invalid("missing import capacity")); }
    let mut keys = [(0, 0); 3];
    for (i, file) in files.iter().enumerate() {
        let meta = trusted(file, uid)?;
        let identity = (meta.dev(), meta.ino());
        if meta.len() != 0 || keys[..i].contains(&identity) { return Err(invalid("invalid capacity set")); }
        keys[i] = identity;
    }
    Ok(())
}

#[test]
fn partial_admission_and_either_surviving_end_keep_exact_units() {
    let path = tempfile::tempdir().unwrap();
    let bank = || Capacity { root: File::open(path.path()).unwrap(), slots: 3,
        uid: path.path().metadata().unwrap().uid() };
    let owner = bank().take(1).unwrap().unwrap();
    let provider: Vec<_> = owner.iter().map(|f| f.try_clone().unwrap()).collect();
    assert!(bank().take(1).unwrap().is_none());
    drop(provider);
    assert!(bank().take(1).unwrap().is_none());
    drop(owner);
    let provider = bank().take(8).unwrap().unwrap();
    assert_eq!(provider.len(), 3);
    assert!(accept(&provider, 8, bank().uid).is_ok());
    assert!(accept(&provider, 1, bank().uid).is_err());
    let owner: Vec<_> = provider.iter().map(|f| f.try_clone().unwrap()).collect();
    drop(owner);
    assert!(bank().take(1).unwrap().is_none());
    drop(provider);
    assert_eq!(bank().take(8).unwrap().unwrap().len(), 3);
}
