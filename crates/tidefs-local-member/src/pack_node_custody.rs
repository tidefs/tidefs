// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Each byte of the sparse, operator-owned policy file represents one pack
//! page. A separate open description per pack holds its exclusive range.
use crate::{BLOCK, Error};
use rustix::fs::{AtFlags, FlockOperation, Mode, OFlags, RenameFlags, ResolveFlags, flock, fstatfs, mkdirat, open, openat2, renameat_with, unlinkat};
use std::{fs::{File, Metadata}, io, os::unix::fs::MetadataExt, sync::Arc};
use tidefs_linux_fsverity::ofd_range::{Reservation, try_reserve};

const PATH: &str = "/run/tidefs/cache-pack-pages";
const NAME: &str = "cache-pack-pages";
const FLAGS: OFlags = OFlags::CLOEXEC.union(OFlags::NOFOLLOW).union(OFlags::NONBLOCK);
const DIRECTORY: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY);
const MAX_PROBES: usize = 64;

pub(super) struct Budget {
    run: Arc<File>,
    policy: Option<(File, Metadata)>,
}

#[derive(Debug)]
pub(super) struct Lease {
    // Close the range before releasing the guard against policy changes.
    _range: Option<File>,
    _run: Arc<File>,
}

impl Budget {
    pub(super) fn open() -> Result<Self, Error> {
        let run = lock_run(FlockOperation::NonBlockingLockShared).map_err(policy_error)?;
        let policy = open_policy(&run, FlockOperation::NonBlockingLockShared)
            .and_then(|file| file.map(|file| file.metadata().map(|meta| (file, meta))).transpose())
            .map_err(policy_error)?;
        Ok(Self { run: Arc::new(run), policy })
    }

    pub(super) fn configured(&self) -> bool {
        self.policy.is_some()
    }

    pub(super) fn reserve(&self, bytes: u64) -> Result<Lease, Error> {
        let Some((policy, admitted)) = &self.policy else { return Ok(self.lease(None)) };
        let pages = bytes / BLOCK;
        debug_assert!(pages != 0 && bytes % BLOCK == 0);
        let limit = admitted.len();
        let Some(file) = open_policy(&self.run, FlockOperation::NonBlockingLockShared).map_err(policy_error)? else {
            return Err(policy_error(io::Error::other("policy disappeared during attachment")).into());
        };
        let current = file.metadata().map_err(policy_error)?;
        let held = policy.metadata().map_err(policy_error)?;
        if identity(&current) != identity(admitted) || identity(&held) != identity(admitted) {
            return Err(policy_error(io::Error::other("policy inode or limit changed during attachment")).into());
        }
        let mut start = 0;
        for _ in 0..MAX_PROBES {
            if !include!("pack_node_custody_fits.in") {
                break;
            }
            match try_reserve(&file, start, pages).map_err(policy_error)? {
                Reservation::Held => return Ok(self.lease(Some(file))),
                Reservation::Retry => (),
                Reservation::After(after) => start = after,
                Reservation::Blocked => break,
            }
        }
        // Fragmentation or a racing owner can conservatively cause a bypass.
        Err(Error::NodePackCustodyFull)
    }

    fn lease(&self, range: Option<File>) -> Lease {
        Lease { _range: range, _run: Arc::clone(&self.run) }
    }
}

fn lock_run(op: FlockOperation) -> io::Result<File> {
    let run = File::from(open("/run", DIRECTORY | FLAGS, Mode::empty())?);
    trusted(&run.metadata()?, false)?;
    if fstatfs(&run)?.f_type as libc::c_long != libc::TMPFS_MAGIC {
        return Err(io::Error::other("expected a shared local tmpfs policy"));
    }
    lock(&run, op)?;
    Ok(run)
}

fn runtime(run: &File) -> io::Result<Option<File>> {
    let Some(dir) = open_entry(run, "tidefs", DIRECTORY)? else { return Ok(None) };
    trusted(&dir.metadata()?, false)?;
    Ok(Some(dir))
}

fn open_policy(run: &File, op: FlockOperation) -> io::Result<Option<File>> {
    let Some(dir) = runtime(run)? else { return Ok(None) };
    let Some(file) = open_entry(&dir, NAME, OFlags::RDWR)? else { return Ok(None) };
    lock(&file, op)?;
    trusted(&file.metadata()?, true)?;
    Ok(Some(file))
}

fn lock(file: &File, op: FlockOperation) -> io::Result<()> {
    match flock(file, op) {
        Err(rustix::io::Errno::WOULDBLOCK) => Err(io::Error::new(io::ErrorKind::WouldBlock,
            "node custody policy is held by an attachment, pack lease, or policy update")),
        result => Ok(result?),
    }
}

/// Configure the shared policy before starting followers, or resize it in
/// place after they and any outstanding pack custody have drained.
pub fn configure_node_pack_pages(pages: u64, initialize: bool) -> io::Result<Option<u64>> {
    configure(pages, initialize).map_err(policy_error)
}

fn configure(pages: u64, initialize: bool) -> io::Result<Option<u64>> {
    if !rustix::process::geteuid().is_root() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "node custody policy changes require root"));
    }
    if pages > libc::off_t::MAX as u64 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "page limit exceeds Linux file offsets"));
    }
    let op = FlockOperation::NonBlockingLockExclusive;
    let run = lock_run(op)?;
    if let Some(file) = open_policy(&run, op)? {
        if initialize {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "a node custody policy already exists"));
        }
        let old = file.metadata()?.len();
        if old != pages {
            file.set_len(pages)?;
            file.sync_all().map_err(|error| io::Error::other(format!("policy length changed but sync failed: {error}")))?;
        }
        return Ok(Some(old));
    }
    if !initialize {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no node custody policy; initialize it first"));
    }
    match mkdirat(&run, "tidefs", Mode::from_bits_truncate(0o755)) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => (),
        Err(error) => return Err(error.into()),
    }
    let dir = runtime(&run)?.ok_or_else(|| io::Error::other("node custody policy directory disappeared"))?;
    // Nothing opens a staging name for admission, even after an interrupted initializer.
    let stage = format!(".cache-pack-pages-{}", std::process::id());
    let file = File::from(openat2(&dir, stage.as_str(), FLAGS | OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
        Mode::from_bits_truncate(0o600), ResolveFlags::NO_XDEV)?);
    let publish = (|| -> io::Result<()> {
        trusted(&file.metadata()?, true)?;
        file.set_len(pages)?;
        file.sync_all()?;
        renameat_with(&dir, stage.as_str(), &dir, NAME, RenameFlags::NOREPLACE)?;
        Ok(())
    })();
    if publish.is_err() {
        let _ = unlinkat(&dir, stage.as_str(), AtFlags::empty());
    }
    publish?;
    dir.sync_all().and_then(|()| run.sync_all())
        .map_err(|error| io::Error::other(format!("policy published but sync failed: {error}")))?;
    Ok(None)
}

fn open_entry(parent: &File, name: &str, flags: OFlags) -> io::Result<Option<File>> {
    match openat2(parent, name, flags | FLAGS, Mode::empty(), ResolveFlags::NO_XDEV) {
        Ok(fd) => Ok(Some(File::from(fd))),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn trusted(meta: &Metadata, file: bool) -> io::Result<()> {
    if meta.uid() != 0 || meta.mode() & 0o022 != 0
        || (file && (!meta.is_file() || meta.nlink() != 1 || meta.len() > libc::off_t::MAX as u64))
    {
        return Err(io::Error::other("expected a root-owned policy without writable aliases"));
    }
    Ok(())
}

fn identity(meta: &Metadata) -> (u64, u64, u64) {
    (meta.dev(), meta.ino(), meta.len())
}

fn policy_error(error: io::Error) -> io::Error {
    io::Error::other(format!("auxiliary node custody {PATH}: {error}"))
}
