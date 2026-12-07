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
// The held root authenticates a catalog frame, not an arbitrary dataset ID.
fn filesystem_manifest(
    reader: &MemberReader,
    catalog: FramePlacement,
    id: DatasetId,
) -> Result<FramePlacement, Error> {
    let bytes = reader.read_frame(&catalog)?;
    let row = Tree::Catalog
        .rows(&bytes)?
        .find(|r| r[8..24] == id.0)
        .ok_or(Error::FilesystemNotFound)?;
    if u64_at(row, 0) != 1 || u64_at(row, 24) != 0 {
        return Err(Error::InvalidNamespace);
    }
    decode_ref(
        &row[32..],
        reader.identity,
        catalog.frame.key.version,
        |v| meta_key(id, Tree::FsRoot, v),
    )
}
fn held_filesystem(
    reader: &MemberReader,
    root: RecoveredRoot,
    id: DatasetId,
) -> Result<(FramePlacement, FramePlacement), Error> {
    include!("held_filesystem.inc")
}
fn selected_leaves(
    reader: &MemberReader,
    root: RecoveredRoot,
    id: DatasetId,
    manifest: Option<FramePlacement>,
) -> Result<(FramePlacement, FramePlacement), Error> {
    match manifest {
        Some(p) => filesystem_leaves(reader, id, p),
        None => held_filesystem(reader, root, id),
    }
}
// Follow the selected allocator and catalog -> filesystem -> inode-table edges.
// A capacity query does not certify names, lifecycle state, or file contents.
fn held_space(
    reader: &MemberReader,
    root: RecoveredRoot,
    id: DatasetId,
    cursor: u64,
    granted: u64,
    can_publish: bool,
    manifest: Option<FramePlacement>,
) -> Result<crate::MountSpace, Error> {
    let next = free_start(reader, root)?;
    if next != cursor {
        return Err(Error::InvalidAllocation);
    }
    let (_, table) = selected_leaves(reader, root, id, manifest)?;
    let count = Tree::Inodes.rows(&reader.read_frame(&table)?)?.len();
    Ok(crate::mount_space::report(
        LABEL_AREA_BYTES / BLOCK,
        reader.layout.backup() / BLOCK,
        next / BLOCK,
        granted,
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
        expectation: impl Into<RootExpectation>,
    ) -> Result<Self, Error> {
        Self::read_view(path, identity, id, expectation, None)
    }
    pub fn read_view(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
        snapshot: Option<[u8; 16]>,
    ) -> Result<Self, Error> {
        let v = ReadOnlyNamespace::open_checked(
            path,
            identity,
            id,
            expectation,
            snapshot,
            |catalog| mount_selection::filesystem(catalog, id).map(|_| ()),
        )?;
        Ok(Self(State::Read(v)))
    }
    pub fn writable(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
    ) -> Result<Self, Error> {
        Self::open_writer(
            path,
            identity,
            id,
            expectation,
            |_| Ok(()),
            JoinedMember::new,
            |_| Ok(()),
        )
        .map(|(ns, ())| ns)
    }
    /// Attach the supervisor-selected filesystem and root to a private synchronous
    /// file port. Check both under the exclusive member lock before arming it.
    /// A clean takeover can reuse existing frames; subsequent edits use this port.
    pub fn writable_exact_with_file_port(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        root: RootStamp,
        port: Box<dyn crate::FileJoinPort>,
    ) -> Result<Self, Error> {
        Self::open_writer(
            path,
            identity,
            id,
            root.generation.get(),
            |stamp| root.confirm_exact(stamp),
            |writer| JoinedMember::with_port(writer, port),
            |_| Ok(()),
        )
        .map(|(ns, ())| ns)
    }
    pub(in crate::pool) fn open_writer<T>(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        expectation: impl Into<RootExpectation>,
        check_root: impl FnOnce(RootStamp) -> Result<(), Error>,
        join: impl FnOnce(FreshMember) -> Result<JoinedMember, Error>,
        reserve: impl FnOnce(crate::MemberFormat) -> Result<T, Error>,
    ) -> Result<(Self, T), Error> {
        let (mut pool, (names, resource)) = LocalPool::import_using(
            path,
            identity,
            expectation,
            0,
            |view| {
                check_root(view.stamp())?;
                Ok((
                    mount_selection::filesystem(&view.catalog, id)?
                        .names
                        .clone(),
                    view.reader.format(),
                ))
            },
            |(names, format)| Ok((names, reserve(format)?)),
            join,
            JoinedMember::publish_root,
        )?;
        let mut pins = BTreeMap::new();
        for (name, n) in names {
            if let std::collections::btree_map::Entry::Vacant(e) = pins.entry(n) {
                e.insert(pool.open_file(id, &name)?);
            }
        }
        Ok((Self(State::Edit { pool, id, pins }), resource))
    }
    /// Authorize an edit only at the supervisor's exact root, under exclusive custody.
    pub fn writable_exact(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        minimum: u64,
        digest: [u8; 32],
    ) -> Result<Self, Error> {
        Self::writable(
            path,
            identity,
            id,
            RootExpectation {
                minimum_generation: minimum,
                expected_digest: Some(digest),
            },
        )
    }
    pub(in crate::pool) fn writer_pool(&mut self) -> Result<&mut LocalPool, Error> {
        match &mut self.0 {
            State::Edit { pool, .. } => Ok(pool),
            State::Read(_) => Err(Error::ReadOnly),
        }
    }
    pub fn is_writable(&self) -> bool {
        matches!(self.0, State::Edit { .. })
    }
    fn fs(&self) -> Result<&Filesystem, Error> {
        match &self.0 {
            State::Read(v) => {
                v.check_snapshot()?;
                Ok(&v.fs)
            }
            State::Edit { pool, id, .. } => {
                pool.member.require_writer()?;
                fs(&pool.catalog, *id)
            }
        }
    }
    // Use this attachment's held root, never a new election. A failed storage
    // observation fences only a writer, not a read-only attachment.
    fn observe_root<R>(
        &mut self,
        read: impl FnOnce(
            &MemberReader,
            RecoveredRoot,
            DatasetId,
            u64,
            bool,
            Option<FramePlacement>,
        ) -> Result<R, Error>,
    ) -> Result<R, Error> {
        match &mut self.0 {
            State::Read(v) => {
                v.check_snapshot()?;
                read(
                    &v.reader,
                    v.root,
                    v.dataset,
                    v.first_free,
                    false,
                    v.snapshot_leaf.as_ref().map(|_| v.fs.manifest),
                )
            }
            State::Edit { pool, id, .. } => {
                pool.member.require_writer()?;
                let (stamp, roots) = pool.member.head.ok_or(Error::NoPublishedRoot)?;
                read(
                    pool.member.reader(),
                    RecoveredRoot { stamp, roots },
                    *id,
                    pool.member.next,
                    stamp.generation.get() != u64::MAX,
                    None,
                )
                .inspect_err(|_| pool.member.fence())
            }
        }
    }
    /// Check the catalog binding and filesystem manifest, but not their children.
    pub fn check_root(&mut self) -> Result<(), Error> {
        self.observe_root(|reader, root, id, _, _, manifest| {
            selected_leaves(reader, root, id, manifest).map(drop)
        })
    }
    /// Pool-wide frames, not a byte quota or a reservation for a future write.
    pub fn space(&mut self) -> Result<crate::MountSpace, Error> {
        let granted = match &self.0 {
            State::Read(_) => 0,
            State::Edit { pool, .. } => pool.member.recycled.len() as u64,
        };
        self.observe_root(|reader, root, id, cursor, writable, manifest| {
            held_space(reader, root, id, cursor, granted, writable, manifest)
        })
    }
    // Only storage verification failures reach the writer fence. Invalid input
    // is rejected before the read; an authenticated absence returns Ok(None).
    fn observe_directory<R>(
        &mut self,
        read: impl FnOnce(&Filesystem, &MemberReader, DatasetId) -> Result<R, Error>,
    ) -> Result<R, Error> {
        match &mut self.0 {
            State::Read(v) => {
                v.check_snapshot()?;
                read(&v.fs, &v.reader, v.dataset)
            }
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
                pool.with_pin(h, |pin, _| Ok(pin.info()))
            }
        }
    }
    /// The caller owns its file offset. Verify the pinned inode length but do
    /// not read its payload, mutate the file, or publish a root.
    pub fn seek(
        &mut self,
        n: NonZeroU64,
        offset: u64,
        region: FileRegion,
    ) -> Result<Option<u64>, Error> {
        let size = u64::from(self.info(n)?.0);
        Ok(include!("dense_seek.inc"))
    }
    pub fn read(&mut self, n: NonZeroU64, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        match &mut self.0 {
            State::Read(v) => v.read_at(n, offset, size),
            State::Edit { pool, id, pins } => {
                let h = writer_pin(pool, pins, *id, n)?;
                pool.with_pin(h, |pin, reader| pin.read_at(reader, offset, size))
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
        // An unscheduled writer can cheaply refuse here. Scheduled writers use
        // replace_in_edit's verified mark and exact preflight before persistence.
        if pool.pressure.is_none() {
            pool.reserve(5)?;
        }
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
        let size = size as usize; // bounded by MAX_PAYLOAD above
        if include!("resize_verified.inc") {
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
    pub fn rename(&mut self, from: &[u8], to: &[u8], mode: RenameMode) -> Result<(), Error> {
        let State::Edit { pool, id, .. } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        pool.rename_file_with(*id, from, to, mode)?;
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
                v.check_snapshot()?;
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
