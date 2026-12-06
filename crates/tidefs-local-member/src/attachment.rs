// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A namespace attached to one held member and dataset. Open pins may outlive names.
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
// A missing slot is a caller error. A slot naming a different file is a
// session invariant failure: never expose it as the requested inode.
fn writer_pin<'p>(
    pool: &mut LocalPool,
    pins: &'p BTreeMap<NonZeroU64, FileHandle>,
    id: DatasetId,
    n: NonZeroU64,
) -> Result<&'p FileHandle, Error> {
    pool.member.require_writer()?;
    let h = pins.get(&n).ok_or(Error::NameNotFound)?;
    if (h.dataset, h.inode) != (id, n) {
        pool.member.fence();
        return Err(Error::InvalidNamespace);
    }
    Ok(h)
}
// Follow the selected allocator and catalog -> filesystem -> inode-table edges.
// A capacity query does not certify names, lifecycle state, or file contents.
fn held_space(
    reader: &MemberReader,
    root: RecoveredRoot,
    id: DatasetId,
    cursor: u64,
    can_publish: bool,
) -> Result<crate::MountSpace, Error> {
    let next = free_start(reader, root)?;
    if next != cursor {
        return Err(Error::InvalidAllocation);
    }
    let catalog = root.roots.catalog;
    let bytes = reader.read_frame(&catalog)?;
    let row = Tree::Catalog
        .rows(&bytes)?
        .find(|r| r[8..24] == id.0)
        .ok_or(Error::FilesystemNotFound)?;
    if u64_at(row, 0) != 1 || u64_at(row, 24) != 0 {
        return Err(Error::InvalidNamespace);
    }
    let manifest = decode_ref(
        &row[32..],
        reader.identity,
        catalog.frame.key.version,
        |v| meta_key(id, Tree::FsRoot, v),
    )?;
    let (_, table) = filesystem_leaves(reader, id, manifest)?;
    let count = Tree::Inodes.rows(&reader.read_frame(&table)?)?.len();
    Ok(crate::mount_space::report(
        LABEL_AREA_BYTES / BLOCK,
        reader.layout.backup() / BLOCK,
        next / BLOCK,
        Tree::Inodes.limit() as u64,
        count as u64,
        can_publish,
    ))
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
        let mut pool = LocalPool::import_checked(path, identity, minimum, |catalog| {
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
    /// Pool-wide frames, not a byte quota or a reservation for a future write.
    /// Check the held allocator and the dataset's inode table, not file data.
    pub fn space(&mut self) -> Result<crate::MountSpace, Error> {
        match &mut self.0 {
            State::Read(v) => held_space(&v.reader, v.root, v.dataset, v.first_free, false),
            State::Edit { pool, id, .. } => {
                pool.member.require_writer()?;
                let (stamp, roots) = pool.member.head.ok_or(Error::NoPublishedRoot)?;
                held_space(
                    pool.member.reader(),
                    RecoveredRoot { stamp, roots },
                    *id,
                    pool.member.next,
                    stamp.generation.get() != u64::MAX,
                )
                .inspect_err(|_| pool.member.fence())
            }
        }
    }
    // Only storage verification failures reach the writer fence. Invalid input
    // is rejected before the read; an authenticated absence returns Ok(None).
    fn observe_directory<R>(
        &mut self,
        read: impl FnOnce(&Filesystem, &MemberReader, DatasetId) -> Result<R, Error>,
    ) -> Result<R, Error> {
        match &mut self.0 {
            State::Read(v) => read(&v.fs, &v.reader, v.dataset),
            State::Edit { pool, id, .. } => {
                pool.member.require_writer()?;
                read(fs(&pool.catalog, *id)?, pool.member.reader(), *id)
                    .inspect_err(|_| pool.member.fence())
            }
        }
    }
    /// A positive reply includes the sizes and counts observed by the same lookup.
    pub fn lookup_entry(&mut self, name: &[u8]) -> Result<NamedFile, Error> {
        valid_name(name)?;
        self.observe_directory(|s, r, id| s.probe(r, id, name))?
            .ok_or(Error::NameNotFound)
    }
    pub fn lookup(&mut self, name: &[u8]) -> Result<NonZeroU64, Error> {
        Ok(self.lookup_entry(name)?.inode)
    }
    /// Reauthenticate the held manifest and its names table before opening a stream.
    pub fn entries(&mut self) -> Result<DirectoryEntries, Error> {
        self.observe_directory(Filesystem::entries)
    }
    /// Handle admission checks session identity only. It is not a metadata observation.
    pub fn check_file(&self, n: NonZeroU64) -> Result<(), Error> {
        match &self.0 {
            State::Read(v) => v.pinned(n).map(|_| ()),
            State::Edit { pool, pins, .. } => {
                pool.member.require_writer()?;
                let h = pins.get(&n).ok_or(Error::NameNotFound)?;
                pool.handles.placement(h).map(|_| ())
            }
        }
    }
    pub fn info(&mut self, n: NonZeroU64) -> Result<(u32, u32), Error> {
        match &mut self.0 {
            State::Read(v) => v.file_info(n),
            State::Edit { pool, id, pins } => {
                let h = writer_pin(pool, pins, *id, n)?;
                let result = (|| {
                    let pin = pool.handles.placement(h)?;
                    let (stamp, _) = pool.member.head.ok_or(Error::NoPublishedRoot)?;
                    fs(&pool.catalog, *id)?.pin_info(
                        pool.member.reader(),
                        *id,
                        n,
                        pin,
                        Some((stamp.generation, pool.member.next)),
                    )
                })();
                result.inspect_err(|_| pool.member.fence())
            }
        }
    }
    pub fn read(&mut self, n: NonZeroU64, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        match &mut self.0 {
            State::Read(v) => v.read_at(n, offset, size),
            State::Edit { pool, id, pins } => {
                let h = writer_pin(pool, pins, *id, n)?;
                let bytes = pool.read_handle(h)?;
                let start = offset.min(bytes.len() as u64) as usize;
                let end = start.saturating_add(size as usize).min(bytes.len());
                Ok(bytes[start..end].to_vec())
            }
        }
    }
    pub fn write(&mut self, n: NonZeroU64, offset: u64, data: &[u8]) -> Result<(), Error> {
        let State::Edit { pool, id, pins } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        let h = writer_pin(pool, pins, *id, n)?;
        let s = fs(&pool.catalog, *id)?;
        if !s.inodes.contains_key(&n) {
            return Err(Error::DetachedWrite);
        }
        if data.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|v| *v <= MAX_PAYLOAD as u64)
            .ok_or(Error::FileTooLarge)? as usize;
        pool.reserve(5)?;
        let mut bytes = pool.read_handle(h)?;
        bytes.resize(end.max(bytes.len()), 0);
        bytes[offset as usize..end].copy_from_slice(data);
        pool.replace_inode(*id, n, &bytes)?;
        Ok(())
    }
    /// Resize the linked inode, not a name or an open description's offset.
    /// Verify the old frame even for a no-op; never publish discarded bytes.
    pub fn resize(&mut self, n: NonZeroU64, size: u64) -> Result<(), Error> {
        let State::Edit { pool, id, pins } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        let h = writer_pin(pool, pins, *id, n)?;
        if !fs(&pool.catalog, *id)?.inodes.contains_key(&n) {
            return Err(Error::DetachedWrite);
        }
        if size > MAX_PAYLOAD as u64 {
            return Err(Error::FileTooLarge);
        }
        let mut bytes = pool.read_handle(h)?;
        if bytes.len() != size as usize {
            bytes.resize(size as usize, 0);
            pool.replace_inode(*id, n, &bytes)?;
        }
        Ok(())
    }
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
    /// Metadata admission is not a request to flush the medium.
    pub fn check_directory(&self) -> Result<(), Error> {
        self.fs().map(drop)
    }
    pub fn barrier(&mut self, node: Option<NonZeroU64>) -> Result<RootStamp, Error> {
        match &mut self.0 {
            State::Read(v) => {
                if let Some(n) = node {
                    v.pinned(n)?;
                }
                Ok(v.stamp())
            }
            State::Edit { pool, id, pins } => match node {
                None => pool.sync_directory(*id),
                Some(n) => {
                    let h = writer_pin(pool, pins, *id, n)?;
                    pool.sync_file(h)
                }
            },
        }
    }
}
