// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical custody only. The canonical Pool decides which range is readable.

use super::{ObjectKey, Pool, Result, StoreError};
use rustix::fs::{self, AtFlags, CWD, FlockOperation, Mode, OFlags, ResolveFlags};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use tidefs_pool_scan::LinuxPackBacking;

const PAGE: u64 = 4096;
const LIMIT: u64 = 64 * PAGE;
const CUSTODY: &str = ".selected";

#[derive(Debug)]
pub(super) struct Directory {
    path: PathBuf,
    dir: File,
    backing: LinuxPackBacking,
}

/// A held directory before Pool admission. Opening it does not lock the
/// directory, probe verity, change custody, or give it publication authority.
#[must_use]
pub struct NamedPackDirectoryCandidate {
    path: PathBuf,
    dir: File,
    backing: LinuxPackBacking,
}

impl NamedPackDirectoryCandidate {
    /// Resolve without following symlinks, then inspect this held directory's
    /// backing graph. Inspection can issue I/O; do not run it on a ublk queue.
    pub fn inspect(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err(StoreError::InvalidOptions {
                reason: "pack directory must be absolute",
            });
        }
        let dir = Directory::open_path(path).map_err(|error| pack_io(path, error.into()))?;
        let backing = LinuxPackBacking::inspect(&dir).map_err(|error| pack_io(path, error))?;
        Ok(Self { path: path.into(), dir, backing })
    }

    /// The absolute name that a later import must resolve.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Give a precise diagnostic when the serving block disk is observed.
    pub fn depends_on_block_node(&self, node: &Path) -> bool {
        self.backing.contains(node)
    }
}

/// A sealed pack held open from durable preparation through publication.
/// Only the Pool publisher can make its key part of a selected root.
#[must_use]
pub struct PreparedNamedPack {
    key: ObjectKey,
    file: File,
    pool: [u8; 16],
}

impl PreparedNamedPack {
    /// Content key for building a candidate reference; not publication authority.
    pub fn key(&self) -> ObjectKey {
        self.key
    }
}

impl Pool {
    /// Open the physical directory selected by the Pool root. This does not
    /// select a pack, grant retirement, or make an optional copy authoritative.
    pub fn open_named_pack_directory(&mut self, path: &Path) -> Result<()> {
        self.admit_named_pack_directory(NamedPackDirectoryCandidate::inspect(path)?)
    }

    /// Refuse opaque block frontends before locking the inspected directory.
    /// The Pool must still verify its name before selecting it.
    pub fn admit_named_pack_directory(&mut self, candidate: NamedPackDirectoryCandidate) -> Result<()> {
        if self.named_packs.is_some()
            || !self.has_single_raw_checkpoint_inventory()
            || self.locked
            || self.devices.iter().any(|device| device.is_encrypted())
        {
            return Err(StoreError::InvalidOptions {
                reason: "named packs require a plain raw singleton with no other pack directory",
            });
        }
        candidate.backing.verify_independent().map_err(|error| pack_io(candidate.path(), error))?;
        self.named_packs = Some(Directory::admit(candidate, !self.read_only)?);
        Ok(())
    }

    /// Compute the exact destination key without allocating backing space.
    pub fn named_pack_content_key(&self, bytes: &[u8]) -> ObjectKey {
        let mut hash = blake3::Hasher::new();
        hash.update(b"TideFS ordinary volume local pack\0");
        hash.update(&self.pool_guid());
        hash.update(bytes);
        ObjectKey::from_bytes32(*hash.finalize().as_bytes())
    }

    /// Durably prepare one bounded pack without changing placement.
    pub fn prepare_named_pack(&self, bytes: &[u8]) -> Result<PreparedNamedPack> {
        self.ensure_writable("prepare a named pack")?;
        let directory = self.pack_directory()?;
        directory.verify_path()?;
        directory.prepare(self.pool_guid(), self.named_pack_content_key(bytes), bytes)
    }

    /// Give the exact sealed inode a durable name in the Pool's private
    /// namespace before publication. The staging name is not authoritative.
    pub fn secure_prepared_named_pack(&self, prepared: &PreparedNamedPack) -> Result<()> {
        if prepared.pool != self.pool_guid() {
            return Err(StoreError::InvalidOptions { reason: "prepared pack belongs to a different Pool" });
        }
        let directory = self.pack_directory()?;
        directory.verify_path()?;
        let err = |error| pack_io(&directory.path, error);
        let held = prepared.file.metadata().map_err(err)?;
        let name = prepared.key.to_string();
        let custody = directory.custody(true).map_err(err)?;
        // A missing custody link must come from the still-admitted staging
        // entry. This check is not the binding: link the held descriptor
        // below, never the name that an external writer could replace.
        match Directory::existing(&custody, &name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let named = Directory::existing(&directory.dir, &name).map_err(err)?.metadata().map_err(err)?;
                if !include!("named_pack_same_inode.inc") {
                    return Err(err(io::Error::other("pack path no longer names the prepared inode")));
                }
            }
            Ok(_) => {}
            Err(error) => return Err(err(error)),
        }
        let proc_fd = format!("/proc/self/fd/{}", prepared.file.as_raw_fd());
        match fs::linkat(CWD, proc_fd, &custody, name.as_str(), AtFlags::SYMLINK_FOLLOW) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(err(error.into())),
        }
        let named = Directory::existing(&custody, &name).map_err(err)?.metadata().map_err(err)?;
        if !include!("named_pack_same_inode.inc") {
            return Err(err(io::Error::other("pack custody name no longer names the prepared inode")));
        }
        prepared.file.sync_all().map_err(err)?;
        custody.sync_all().map_err(err)?;
        directory.dir.sync_all().map_err(err)?;
        directory.verify_path()?;
        let named = directory.open_sealed(prepared.key)?.metadata().map_err(err)?;
        if !include!("named_pack_same_inode.inc") {
            return Err(err(io::Error::other("cold pack custody does not name the prepared inode")));
        }
        Ok(())
    }

    /// Release one sealed backing inode after the Runtime has excluded it from
    /// all selected and held graphs. Recheck the exact raw selection before
    /// changing the backing namespace. An indexed, newer unselected append
    /// may shadow the selected payload. Use only its exact receipt predecessor
    /// birth in that case, never a search for a different root that verifies.
    pub fn retire_unreferenced_named_pack(
        &mut self, current_digest: [u8; 32], key: ObjectKey,
    ) -> Result<bool> {
        self.ensure_writable("retire a named pack")?;
        let unverified = || StoreError::InvalidOptions {
            reason: "cannot verify the selected raw Pool root for pack retirement",
        };
        // A writable cold import may have resolved a partially written
        // selector without repairing its copies. Let the existing Pool sync
        // settle that member, never bypass the exact root check below.
        let project = super::LocalObjectStore::raw_pack_retirement_locations;
        if self.raw_canonical_selection_from(project).is_none()
            && self.pending_deletions.is_empty()
            && self.has_single_raw_checkpoint_inventory()
            && self.has_complete_raw_canonical_roster(
                super::IoClass::Data, Self::canonical_root_key(), &[0],
            )
            && self.devices[0].is_online_direct_member()
            && !self.mutation_requires_reopen()
            && self.raw_primary_store().raw_pack_selection_needs_barrier()
        {
            self.sync_data()?;
        }
        let selected = self.raw_canonical_selection_from(project).ok_or_else(unverified)?;
        // Price the entire selector, receipt, root and generation readback.
        // Retirement does not stage a fast replacement; its existing framed
        // read budget is the limit, not the replacement path's root size.
        let mut credit = include!("named_pack_retire_credit.inc");
        let receipt = self.verify_raw_canonical_selection_frames(selected, &mut credit)?
            .ok_or_else(unverified)?;
        if !include!("named_pack_retire_root.inc") {
            return Err(unverified());
        }
        let directory = self.pack_directory()?;
        directory.verify_path()?;
        directory.retire(key, |bytes| self.named_pack_content_key(bytes) == key)
    }

    /// Test the kernel's write-to-verity path before selecting this
    /// directory. The one-page probe has no name, key, or placement reference.
    pub fn probe_named_pack_directory(&self) -> Result<()> {
        self.ensure_writable("probe a named pack directory")?;
        let directory = self.pack_directory()?;
        let err = |error| pack_io(&directory.path, error);
        let expected = [0x73; PAGE as usize];
        let file = directory.staged_file(&expected).map_err(err)?;
        tidefs_linux_fsverity::enable(&file).map_err(err)?;
        file.sync_all().map_err(err)?;
        let mut bytes = [0; PAGE as usize];
        file.read_exact_at(&mut bytes, 0).map_err(err)?;
        if bytes != expected || !tidefs_linux_fsverity::enforced(&file).map_err(err)? {
            return Err(err(io::Error::other("named pack directory probe readback differs")));
        }
        Ok(())
    }

    /// Check that a fresh import resolves the directory this owner locked.
    /// The private directory and its ancestors are under operator custody:
    /// this check detects replacement, not concurrent out-of-band mutation.
    pub fn verify_named_pack_directory(&self) -> Result<()> {
        self.pack_directory()?.verify_path()
    }

    /// Read the entire exact allocation named by an authenticated span.
    pub fn read_named_pack_allocation(
        &self, key: ObjectKey, page: u16, blocks: u16, digest: [u8; 32],
    ) -> Result<Vec<u8>> {
        self.pack_directory()?.read(key, page, blocks, digest)
    }

    /// Read adjacent selected allocations from one sealed inode. Each length
    /// and digest is for a whole allocation, not the caller's visible slice.
    pub fn read_contiguous_named_pack_allocations(
        &self, key: ObjectKey, page: u16, allocations: &[(u16, [u8; 32])],
    ) -> Result<Vec<u8>> {
        let directory = self.pack_directory()?;
        let file = directory.open_sealed(key)?;
        read_contiguous_allocations(&directory.path, &file, page, allocations)
    }

    /// Read and authenticate one complete, bounded source pack. The key must
    /// bind the exact contents in this Pool, not just match the file name.
    pub fn read_complete_named_pack(&self, key: ObjectKey) -> Result<Vec<u8>> {
        let directory = self.pack_directory()?;
        let file = directory.open_sealed(key)?;
        let err = |error| pack_io(&directory.path, error);
        let mut bytes = vec![0; file.metadata().map_err(err)?.len() as usize];
        file.read_exact_at(&mut bytes, 0).map_err(err)?;
        if self.named_pack_content_key(&bytes) != key {
            return Err(err(io::Error::other("named pack key does not bind this Pool and inode bytes")));
        }
        Ok(bytes)
    }

    /// Authenticate each exact range, reusing an open sealed inode for
    /// adjacent entries with the same key. The semantic owner holds the
    /// selected graph and separately checks the cold directory binding.
    pub fn verify_named_pack_allocations<'a>(
        &self,
        ranges: impl IntoIterator<Item = &'a (ObjectKey, u16, u16, [u8; 32])>,
    ) -> Result<()> {
        let mut ranges = ranges.into_iter().peekable();
        let Some(_) = ranges.peek() else { return Ok(()); };
        let directory = self.pack_directory()?;
        let mut file = None;
        let mut bytes = Vec::new();
        for &(key, page, blocks, digest) in ranges {
            if include!("named_pack_reopen.inc") {
                file = Some((key, directory.open_sealed(key)?));
            }
            let (_, opened) = file.as_ref().expect("observed exact pack key");
            directory.read_range(opened, page, blocks, digest, &mut bytes)?;
        }
        Ok(())
    }

    /// Abort a failed pre-publication configuration. The semantic owner
    /// must keep the directory open once configuration could be selected.
    pub fn close_unselected_named_pack_directory(&mut self) {
        self.named_packs = None;
    }

    fn pack_directory(&self) -> Result<&Directory> {
        self.named_packs.as_ref().ok_or(StoreError::InvalidOptions {
            reason: "selected named pack directory is not open",
        })
    }
}

impl Directory {
    fn open_path(path: &Path) -> rustix::io::Result<File> {
        fs::openat2(CWD, path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(), ResolveFlags::NO_SYMLINKS).map(File::from)
    }

    fn admit(candidate: NamedPackDirectoryCandidate, write: bool) -> Result<Self> {
        let NamedPackDirectoryCandidate { path, dir, backing } = candidate;
        let err = |error| pack_io(&path, error);
        let meta = dir.metadata().map_err(err)?;
        let kind = fs::fstatfs(&dir).map_err(|error| err(error.into()))?.f_type as u32;
        if !private(&meta) || !matches!(kind, 0xef53 | 0x58465342 | 0x9123683e) {
            return Err(StoreError::InvalidOptions {
                reason: "pack directory must be private, owned and on a local filesystem",
            });
        }
        let lock = if write { FlockOperation::NonBlockingLockExclusive }
            else { FlockOperation::NonBlockingLockShared };
        fs::flock(&dir, lock).map_err(|error| err(error.into()))?;
        Ok(Self { path, dir, backing })
    }

    fn verify_path(&self) -> Result<()> {
        let err = |error| pack_io(&self.path, error);
        let current = Self::open_path(&self.path).map_err(|error| err(error.into()))?;
        let locked = self.dir.metadata().map_err(err)?;
        let current = current.metadata().map_err(err)?;
        if !private(&current) || (current.dev(), current.ino()) != (locked.dev(), locked.ino()) {
            return Err(err(io::Error::other("configured path no longer names the locked pack directory")));
        }
        self.backing.verify_custody_policy().map_err(err)
    }

    fn custody(&self, create: bool) -> io::Result<File> {
        if create {
            match fs::mkdirat(&self.dir, CUSTODY, Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let dir = File::from(fs::openat2(
            &self.dir, CUSTODY, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(), ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )?);
        if !private(&dir.metadata()?) {
            return Err(io::Error::other("pack custody directory must be private and owned"));
        }
        Ok(dir)
    }

    fn existing(dir: &File, name: &str) -> io::Result<File> {
        let file = File::from(fs::openat2(
            dir, name, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(), ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )?);
        let meta = file.metadata()?;
        if !private(&meta) || !meta.is_file() || !(1..=2).contains(&meta.nlink())
            || meta.len() == 0 || meta.len() > LIMIT || meta.len() % PAGE != 0
        {
            return Err(io::Error::other("invalid named pack inode"));
        }
        Ok(file)
    }

    // Hold the unnamed inode through a read-only descriptor, then close the
    // last writer before the caller tries to enable verity.
    fn staged_file(&self, bytes: &[u8]) -> io::Result<File> {
        let writer = File::from(fs::openat(
            &self.dir, ".", OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        writer.write_all_at(bytes, 0)?;
        writer.sync_all()?;
        let reader = File::open(format!("/proc/self/fd/{}", writer.as_raw_fd()))?;
        drop(writer);
        Ok(reader)
    }

    fn prepare(&self, pool: [u8; 16], key: ObjectKey, bytes: &[u8]) -> Result<PreparedNamedPack> {
        let len = bytes.len() as u64;
        if len == 0 || len > LIMIT || len % PAGE != 0 {
            return Err(StoreError::InvalidOptions { reason: "invalid sealed pack length" });
        }
        let name = key.to_string();
        let err = |error| pack_io(&self.path, error);
        let selected = self.custody(false).and_then(|dir| Self::existing(&dir, &name));
        let candidate = match selected {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::existing(&self.dir, &name),
            other => other,
        };
        // Space or quota refusal here drops only our unnamed inode. Never
        // offer that retry after linkat or for an existing staging inode.
        let unnamed_err = |source: io::Error| {
            if include!("named_pack_unnamed_capacity.inc") {
                StoreError::UnnamedPackCapacity { path: self.path.clone(), source }
            } else {
                err(source)
            }
        };
        let (file, unnamed) = match candidate {
            Ok(file) => (file, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound =>
                (self.staged_file(bytes).map_err(unnamed_err)?, true),
            Err(error) => return Err(err(error)),
        };
        let mut check = vec![0; bytes.len()];
        if file.metadata().map_err(err)?.len() != len {
            return Err(err(io::Error::other("sealed pack length differs")));
        }
        if !tidefs_linux_fsverity::enforced(&file).map_err(err)? {
            // Older owners could leave a complete but unsealed staging
            // inode. Verify it before sealing; never repair or replace bytes.
            if !unnamed {
                file.read_exact_at(&mut check, 0).map_err(err)?;
                if check != bytes {
                    return Err(err(io::Error::other("unsealed pack candidate differs")));
                }
            }
            tidefs_linux_fsverity::enable(&file)
                .map_err(|error| if unnamed { unnamed_err(error) } else { err(error) })?;
        }
        file.sync_all()
            .map_err(|error| if unnamed { unnamed_err(error) } else { err(error) })?;
        file.read_exact_at(&mut check, 0).map_err(err)?;
        if check != bytes || !tidefs_linux_fsverity::enforced(&file).map_err(err)? {
            return Err(err(io::Error::other("sealed pack readback differs")));
        }
        // A failed seal or verification must not leave a staging name that
        // neither the Pool nor retirement can trust.
        if unnamed {
            let proc_fd = format!("/proc/self/fd/{}", file.as_raw_fd());
            fs::linkat(CWD, proc_fd, &self.dir, name.as_str(), AtFlags::SYMLINK_FOLLOW)
                .map_err(|error| err(error.into()))?;
        }
        self.dir.sync_all().map_err(err)?;
        Ok(PreparedNamedPack { key, file, pool })
    }

    fn retire(&self, key: ObjectKey, owns_bytes: impl FnOnce(&[u8]) -> bool) -> Result<bool> {
        let err = |error| pack_io(&self.path, error);
        let custody = match self.custody(false) {
            Ok(custody) => Some(custody),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(err(error)),
        };
        let name = key.to_string();
        let selected = match custody.as_ref().map(|dir| Self::existing(dir, &name)).transpose() {
            Ok(selected) => selected,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(err(error)),
        };
        let (file, bound) = match selected {
            Some(file) => (file, true),
            None => match Self::existing(&self.dir, &name) {
                Ok(file) => (file, false),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // A retry must confirm either kind of unlink after a
                    // directory sync failure, even when both names are gone.
                    self.dir.sync_all().map_err(err)?;
                    if let Some(custody) = custody {
                        custody.sync_all().map_err(err)?;
                    }
                    return Ok(false);
                }
                Err(error) => return Err(err(error)),
            },
        };
        let held = file.metadata().map_err(err)?;
        if !tidefs_linux_fsverity::enforced(&file).map_err(err)? {
            return Err(err(io::Error::other("named pack retirement requires a sealed inode")));
        }
        let mut bytes = vec![0; held.len() as usize];
        file.read_exact_at(&mut bytes, 0).map_err(err)?;
        if !owns_bytes(&bytes) {
            return Err(err(io::Error::other("named pack key does not bind this Pool and inode bytes")));
        }
        if !bound {
            // A failed move can leave a sealed staging entry without ever
            // securing custody. Do not remove a staging alias to another inode.
            if held.nlink() != 1 {
                return Err(err(io::Error::other("unbound named pack does not have a sole staging link")));
            }
            fs::unlinkat(&self.dir, name.as_str(), AtFlags::empty())
                .map_err(|error| err(error.into()))?;
            self.dir.sync_all().map_err(err)?;
            return Ok(true);
        }
        let custody = custody.expect("bound pack has a custody directory");
        // Both mutations are below the held private, exclusively locked
        // directory. The operator must not change its namespace out of band.
        match Self::existing(&self.dir, &name) {
            Ok(staging) => {
                let named = staging.metadata().map_err(err)?;
                if !include!("named_pack_same_inode.inc") || held.nlink() != 2 {
                    return Err(err(io::Error::other("unexpected staging link for named pack")));
                }
                fs::unlinkat(&self.dir, name.as_str(), AtFlags::empty())
                    .map_err(|error| err(error.into()))?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && held.nlink() == 1 => {}
            Err(error) => return Err(err(error)),
        }
        // Keep the exact custody entry until there can be no alias after
        // recovery. A cut before its final sync can only repeat retirement.
        self.dir.sync_all().map_err(err)?;
        fs::unlinkat(&custody, name.as_str(), AtFlags::empty())
            .map_err(|error| err(error.into()))?;
        custody.sync_all().map_err(err)?;
        Ok(true)
    }

    fn open_sealed(&self, key: ObjectKey) -> Result<File> {
        let err = |error| pack_io(&self.path, error);
        let dir = self.custody(false).map_err(err)?;
        let file = Self::existing(&dir, &key.to_string()).map_err(err)?;
        if !tidefs_linux_fsverity::enforced(&file).map_err(err)? {
            return Err(err(io::Error::other("selected named pack is unsealed")));
        }
        Ok(file)
    }

    fn read_range(
        &self, file: &File, page: u16, blocks: u16, digest: [u8; 32], bytes: &mut Vec<u8>,
    ) -> Result<()> {
        let at = u64::from(page) * PAGE;
        let len = u64::from(blocks) * PAGE;
        if len == 0 || at + len > LIMIT {
            return Err(StoreError::InvalidOptions { reason: "selected named pack range is out of bounds" });
        }
        bytes.resize(len as usize, 0);
        let err = |error| pack_io(&self.path, error);
        file.read_exact_at(bytes, at).map_err(err)?;
        if blake3::hash(bytes).as_bytes() != &digest {
            return Err(err(io::Error::other("named pack allocation digest differs")));
        }
        Ok(())
    }

    fn read(&self, key: ObjectKey, page: u16, blocks: u16, digest: [u8; 32]) -> Result<Vec<u8>> {
        let file = self.open_sealed(key)?;
        let mut bytes = Vec::new();
        self.read_range(&file, page, blocks, digest, &mut bytes)?;
        Ok(bytes)
    }
}

fn read_contiguous_allocations(
    path: &Path, file: &File, page: u16, allocations: &[(u16, [u8; 32])],
) -> Result<Vec<u8>> {
    let at = u64::from(page) * PAGE;
    let end = allocations.iter().try_fold(at, |offset, (blocks, _)| {
        let end = offset + u64::from(*blocks) * PAGE;
        (*blocks != 0 && end <= LIMIT).then_some(end)
    }).filter(|&end| end > at).ok_or(StoreError::InvalidOptions {
        reason: "selected named pack range is out of bounds",
    })?;
    let mut bytes = vec![0; (end - at) as usize];
    let err = |error| pack_io(path, error);
    file.read_exact_at(&mut bytes, at).map_err(err)?;
    let mut tail = bytes.as_slice();
    for (blocks, digest) in allocations {
        let (payload, rest) = tail.split_at(usize::from(*blocks) * PAGE as usize);
        if blake3::hash(payload).as_bytes() != digest {
            return Err(err(io::Error::other("named pack allocation digest differs")));
        }
        tail = rest;
    }
    Ok(bytes)
}

#[cfg(test)]
mod gather_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn gathered_bytes_require_every_digest_and_the_complete_extent() {
        let mut file = tempfile::tempfile().unwrap();
        let a = vec![0x31; PAGE as usize];
        let b = vec![0x62; PAGE as usize];
        for page in [&b, &a, &b] {
            file.write_all(page).unwrap();
        }
        let path = Path::new("pack");
        let mut selected = [(1, *blake3::hash(&a).as_bytes()), (1, *blake3::hash(&b).as_bytes())];
        let exact = read_contiguous_allocations(path, &file, 1, &selected).unwrap();
        assert_eq!(exact, [a, b].concat());
        selected[1].1[0] ^= 1;
        assert!(read_contiguous_allocations(path, &file, 1, &selected).is_err());
        assert!(read_contiguous_allocations(path, &file, 2, &selected).is_err());
        assert!(read_contiguous_allocations(path, &file, 63, &selected).is_err());
    }
}

fn private(meta: &std::fs::Metadata) -> bool {
    meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0
}

fn pack_io(path: &Path, source: io::Error) -> StoreError {
    StoreError::Io { operation: "named pack I/O", path: path.to_owned(), source }
}
