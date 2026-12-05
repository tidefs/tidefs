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
    pub fn info(&self, n: NonZeroU64) -> Result<(u32, u32), Error> {
        match &self.0 {
            State::Read(v) => v.file_info(n),
            State::Edit { pool, pins, .. } => {
                let s = self.fs()?;
                let h = pins.get(&n).ok_or(Error::NameNotFound)?;
                Ok((
                    pool.handles.placement(h)?.frame.payload_len,
                    s.names.values().filter(|v| **v == n).count() as u32,
                ))
            }
        }
    }
    pub fn read(&mut self, n: NonZeroU64, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        match &mut self.0 {
            State::Read(v) => v.read_at(n, offset, size),
            State::Edit { pool, pins, .. } => {
                let h = pins.get(&n).ok_or(Error::NameNotFound)?;
                let bytes = pool
                    .read_handle(h)
                    .inspect_err(|_| pool.member.fenced = true)?;
                let start = offset.min(bytes.len() as u64) as usize;
                let end = start.saturating_add(size as usize).min(bytes.len());
                Ok(bytes[start..end].to_vec())
            }
        }
    }
    fn linked_writer(
        &mut self,
        n: NonZeroU64,
    ) -> Result<(&mut LocalPool, DatasetId, &FileHandle), Error> {
        let State::Edit { pool, id, pins } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        pool.member.require_writer()?;
        let h = pins.get(&n).ok_or(Error::NameNotFound)?;
        if !fs(&pool.catalog, *id)?.inodes.contains_key(&n) {
            return Err(Error::DetachedWrite);
        }
        Ok((pool, *id, h))
    }
    pub fn truncate(&mut self, n: NonZeroU64, size: u64) -> Result<(), Error> {
        let (pool, id, h) = self.linked_writer(n)?;
        if size > MAX_PAYLOAD as u64 {
            return Err(Error::FileTooLarge);
        }
        let mut bytes = pool
            .read_handle(h)
            .inspect_err(|_| pool.member.fenced = true)?;
        if bytes.len() == size as usize {
            return Ok(());
        }
        bytes.resize(size as usize, 0);
        pool.replace_inode(id, n, &bytes)?;
        Ok(())
    }
    pub fn write(&mut self, n: NonZeroU64, offset: u64, data: &[u8]) -> Result<(), Error> {
        let (pool, id, h) = self.linked_writer(n)?;
        if data.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|v| *v <= MAX_PAYLOAD as u64)
            .ok_or(Error::FileTooLarge)? as usize;
        pool.reserve(5)?;
        let mut bytes = pool
            .read_handle(h)
            .inspect_err(|_| pool.member.fenced = true)?;
        bytes.resize(end.max(bytes.len()), 0);
        bytes[offset as usize..end].copy_from_slice(data);
        pool.replace_inode(id, n, &bytes)?;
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
        if pins.len() >= 128 {
            let live = fs(&pool.catalog, *id)?;
            pins.retain(|n, h| {
                if live.inodes.contains_key(n) || referenced(*n) {
                    return true;
                }
                pool.handles.pins.remove(&h.serial);
                false
            });
        }
        let serial = pool.handles.next_serial()?;
        let (stamp, p) = pool.insert_file(*id, name, &[])?;
        pins.insert(stamp.generation, pool.handles.pin(serial, p));
        Ok(stamp.generation)
    }
    pub fn rename(&mut self, from: &[u8], to: &[u8], noreplace: bool) -> Result<(), Error> {
        let State::Edit { pool, id, .. } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        pool.member.require_writer()?;
        let s = fs(&pool.catalog, *id)?;
        s.lookup(from)?;
        valid_name(to)?;
        if noreplace && s.names.contains_key(to) {
            return Err(Error::NameExists);
        }
        pool.rename_file(*id, from, to)?;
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
    pub fn barrier(&self, node: Option<NonZeroU64>) -> Result<RootStamp, Error> {
        match &self.0 {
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
