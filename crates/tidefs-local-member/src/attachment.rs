// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Dataset-scoped facade for one attached namespace. Pins retain the last
//! verified placement of a detached but still referenced inode.
use super::*;

pub struct AttachedNamespace(State);
enum State {
    Read(ReadOnlyNamespace),
    Edit {
        pool: LocalPool,
        id: DatasetId,
        pins: BTreeMap<NonZeroU64, FileHandle>,
    },
}
impl AttachedNamespace {
    pub const MAX_FILE_BYTES: usize = file_data::MAX_FILE_BYTES;
    pub fn read_only(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        minimum: u64,
    ) -> Result<Self, Error> {
        let v = ReadOnlyNamespace::open(path, identity, id, minimum)?;
        if v.fs.inodes.contains_key(&NonZeroU64::MIN) {
            return Err(Error::InvalidNamespace);
        }
        Ok(Self(State::Read(v)))
    }
    pub fn writable(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        minimum: u64,
    ) -> Result<Self, Error> {
        let mut pool = LocalPool::import_checked(path, identity, minimum, 0, |catalog| {
            let s = fs(catalog, id)?;
            if s.inodes.contains_key(&NonZeroU64::MIN) {
                return Err(Error::InvalidNamespace);
            }
            Ok(())
        })?;
        let names = fs(&pool.catalog, id)?.names.clone();
        let mut pins = BTreeMap::new();
        for (name, n) in names {
            if let std::collections::btree_map::Entry::Vacant(e) = pins.entry(n) {
                e.insert(pool.open_file(id, &name)?);
            }
        }
        Ok(Self(State::Edit { pool, id, pins }))
    }
    pub fn is_writable(&self) -> bool {
        matches!(self.0, State::Edit { .. })
    }
    fn fs(&self) -> Result<&Filesystem, Error> {
        match &self.0 {
            State::Read(v) => Ok(&v.fs),
            State::Edit { pool, id, .. } => {
                pool.member.require_writer()?;
                fs(&pool.catalog, *id)
            }
        }
    }
    pub fn lookup(&self, name: &[u8]) -> Result<NonZeroU64, Error> {
        self.fs()?.lookup(name).map(|(n, _)| n)
    }
    pub fn entries(&self) -> Result<Vec<(Vec<u8>, NonZeroU64)>, Error> {
        Ok(self
            .fs()?
            .names
            .iter()
            .map(|(k, n)| (k.clone(), *n))
            .collect())
    }
    /// Logical bytes, live name count, and reachable file-owned frame bytes.
    pub fn info(&self, n: NonZeroU64) -> Result<(u32, u32, u64), Error> {
        match &self.0 {
            State::Read(v) => v.file_info(n),
            State::Edit { pool, pins, .. } => {
                let s = self.fs()?;
                let h = pins.get(&n).ok_or(Error::NameNotFound)?;
                let p = pool.handles.placement(h)?;
                Ok((
                    p.len() as u32,
                    s.names.values().filter(|v| **v == n).count() as u32,
                    p.allocated_bytes(),
                ))
            }
        }
    }
    /// Find a matching offset in the verified allocation map; None means no such offset.
    /// A displaced open inode keeps its own map, independent of any replacement name.
    pub fn seek(
        &mut self,
        n: NonZeroU64,
        offset: u64,
        region: crate::FileRegion,
    ) -> Result<Option<u64>, Error> {
        match &mut self.0 {
            State::Read(v) => {
                v.fs.inodes
                    .get(&n)
                    .ok_or(Error::NameNotFound)?
                    .seek(&v.reader, v.dataset, n, offset, region)
            }
            State::Edit { pool, id, pins } => {
                pool.member.require_writer()?;
                pool.handles
                    .placement(pins.get(&n).ok_or(Error::NameNotFound)?)?
                    .seek(pool.member.reader(), *id, n, offset, region)
                    .inspect_err(|_| pool.member.fenced = true)
            }
        }
    }
    pub fn read(&mut self, n: NonZeroU64, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        match &mut self.0 {
            State::Read(v) => v.read_at(n, offset, size),
            State::Edit { pool, pins, id } => {
                let h = pins.get(&n).ok_or(Error::NameNotFound)?;
                pool.member.require_writer()?;
                pool.handles
                    .placement(h)?
                    .read(pool.member.reader(), *id, n, offset, size)
                    .inspect_err(|_| pool.member.fenced = true)
            }
        }
    }
    fn linked_writer(
        &mut self,
        n: NonZeroU64,
    ) -> Result<(&mut LocalPool, DatasetId, usize), Error> {
        let State::Edit { pool, id, pins } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        pool.member.require_writer()?;
        let h = pins.get(&n).ok_or(Error::NameNotFound)?;
        if !fs(&pool.catalog, *id)?.inodes.contains_key(&n) {
            return Err(Error::DetachedWrite);
        }
        let len = pool.handles.placement(h)?.len();
        Ok((pool, *id, len))
    }
    pub fn truncate(&mut self, n: NonZeroU64, size: u64) -> Result<(), Error> {
        let (pool, id, old_len) = self.linked_writer(n)?;
        if size > Self::MAX_FILE_BYTES as u64 {
            return Err(Error::FileTooLarge);
        }
        if old_len != size as usize {
            pool.edit_inode(id, n, FileEdit::write(size as usize, 0, &[]))?;
        }
        Ok(())
    }
    pub fn write(&mut self, n: NonZeroU64, offset: u64, data: &[u8]) -> Result<(), Error> {
        let (pool, id, old_len) = self.linked_writer(n)?;
        if data.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|v| *v <= Self::MAX_FILE_BYTES as u64)
            .ok_or(Error::FileTooLarge)? as usize;
        pool.edit_inode(
            id,
            n,
            FileEdit::write(old_len.max(end), offset as usize, data),
        )?;
        Ok(())
    }
    /// Remove mapped chunks and clear partial edges without extending the file.
    pub fn punch_hole(
        &mut self,
        n: NonZeroU64,
        offset: u64,
        length: NonZeroU64,
    ) -> Result<(), Error> {
        let (pool, id, len) = self.linked_writer(n)?;
        let end = offset.saturating_add(length.get()).min(len as u64);
        if offset >= end {
            return Ok(());
        }
        let file = fs(&pool.catalog, id)?
            .inodes
            .get(&n)
            .ok_or(Error::DetachedWrite)?;
        if file
            .seek(pool.member.reader(), id, n, offset, crate::FileRegion::Data)
            .inspect_err(|_| pool.member.fenced = true)?
            .is_some_and(|p| p < end)
        {
            pool.edit_inode(
                id,
                n,
                FileEdit::punch(len, offset as usize, (end - offset) as usize),
            )?;
        }
        Ok(())
    }
    /// Publish an empty file and pin its inode before returning. At the pin limit,
    /// the caller identifies any detached inodes it can still address.
    pub fn create(
        &mut self,
        name: &[u8],
        referenced: impl Fn(NonZeroU64) -> bool,
    ) -> Result<NonZeroU64, Error> {
        let State::Edit { pool, id, pins } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        pool.member.require_writer()?;
        if pins.len() >= OpenFiles::LIMIT {
            let live = fs(&pool.catalog, *id)?;
            include!("pin_sweep.inc");
        }
        let serial = pool.handles.next_serial()?;
        let (stamp, p) = pool.insert_file(*id, name, &[])?;
        pins.insert(
            stamp.generation,
            pool.handles.pin(serial, *id, stamp.generation, p),
        );
        Ok(stamp.generation)
    }
    pub fn rename(&mut self, from: &[u8], to: &[u8], mode: crate::RenameMode) -> Result<(), Error> {
        let State::Edit { pool, id, .. } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        pool.rename_with(*id, from, to, mode)?;
        Ok(())
    }
    pub fn link(&mut self, n: NonZeroU64, name: &[u8]) -> Result<(), Error> {
        let State::Edit { pool, id, .. } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        pool.link_inode(*id, n, name)?;
        Ok(())
    }
    pub fn unlink(&mut self, name: &[u8]) -> Result<(), Error> {
        let State::Edit { pool, id, .. } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        pool.unlink_file(*id, name)?;
        Ok(())
    }
    /// Metadata admission is not a durability barrier (getattr/readdir).
    pub fn check_directory(&self) -> Result<(), Error> {
        self.fs().map(|_| ())
    }
    pub fn barrier(&mut self, node: Option<NonZeroU64>) -> Result<RootStamp, Error> {
        match &mut self.0 {
            State::Read(v) => {
                if let Some(n) = node {
                    v.file_info(n)?;
                }
                Ok(v.stamp())
            }
            State::Edit { pool, id, pins } => match node {
                None => pool.sync_directory(*id),
                Some(n) => pool.sync_file(pins.get(&n).ok_or(Error::NameNotFound)?),
            },
        }
    }
}
