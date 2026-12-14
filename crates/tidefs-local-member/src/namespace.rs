// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded single-directory filesystem. Names and file identities live in
//! separate leaves, so replacement does not retarget an open description.
use super::*;
use tidefs_canonical_frame::{leaf_wire::Edge, namespace_wire::{self, NamespaceError}};
pub(super) use tidefs_canonical_frame::namespace_wire::meta_key;
use tidefs_canonical_frame::namespace_wire::data_key;
use std::sync::{Arc, Weak};
#[path = "attachment.rs"]
mod attachment;
#[path = "filesystem_usage.rs"]
mod filesystem_usage;
pub use attachment::AttachedNamespace;
/// Region sought in a regular file. Zero bytes in a dense frame are data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileRegion {
    Data,
    Hole,
}
pub use namespace_wire::RenameMode;
use namespace_wire::{EditError, EditNames, RenameEffect};
type Names = BTreeMap<Vec<u8>, NonZeroU64>;
struct NameEdit<'a>(&'a mut Names);
impl EditNames for NameEdit<'_> {
    fn erase(&mut self, name: &[u8]) -> Result<(), EditError> {
        self.0.remove(name).map(|_| ()).ok_or(EditError::Missing)
    }
    fn bind(&mut self, name: &[u8], ino: NonZeroU64) -> Result<Option<NonZeroU64>, EditError> {
        Ok(self.0.insert(name.to_vec(), ino))
    }
}
fn stage_rename(
    names: &mut Names,
    from: &[u8],
    to: &[u8],
    source: NonZeroU64,
    mode: RenameMode,
) -> Result<RenameEffect, Error> {
    let target = names.get(to).copied();
    namespace_wire::rename(&mut NameEdit(names), from, to, source, target, mode).map_err(map_name_edit)
}
fn map_name_edit(e: EditError) -> Error {
    match e {
        EditError::Missing => Error::NameNotFound,
        EditError::Exists => Error::NameExists,
        EditError::Full => Error::NoSpace,
        EditError::Invalid => Error::InvalidNamespace,
    }
}
fn submitted(effect: RenameEffect) -> Option<Option<NonZeroU64>> {
    match effect {
        RenameEffect::Keep => None,
        RenameEffect::Move(displaced) => Some(displaced),
        RenameEffect::Swap => Some(None),
    }
}
type Inodes = BTreeMap<NonZeroU64, FramePlacement>;
fn plan_rename(
    edit: &mut PoolEdit,
    id: DatasetId,
    from: &[u8],
    to: &[u8],
    mode: RenameMode,
) -> Result<RenameEffect, Error> {
    let s = edit.filesystem(id)?;
    let (source, _) = s.lookup(from)?;
    stage_rename(&mut s.names, from, to, source, mode)
}
pub(super) fn bound_rename_frames(changes_inode_table: bool) -> usize {
    5 + usize::from(changes_inode_table)
}

fn prune_last_link(names: &Names, inodes: &mut Inodes, candidate: Option<NonZeroU64>) -> bool {
    let Ok(victim) = namespace_wire::last_link(candidate, |id| {
        Ok::<_, core::convert::Infallible>(names.values().any(|v| *v == id))
    });
    if let Some(id) = victim {
        inodes.remove(&id);
        true
    } else {
        false
    }
}
#[derive(Clone)]
pub(super) struct Filesystem {
    pub(super) manifest: FramePlacement,
    dir: FramePlacement,
    table: FramePlacement,
    names: Names,
    inodes: Inodes,
}
impl Filesystem {
    pub(super) fn voter_live_frames(&self) -> u64 {
        // Catalog, allocator, lifecycle, manifest, names and inode table.
        // Hard links share one data frame per inode, even for empty files.
        6 + self.inodes.len() as u64
    }
    pub(super) fn inventory(&self) -> DatasetInventory {
        filesystem_usage::inventory(self)
    }
    pub(super) fn has_mount_root_collision(&self) -> bool {
        self.inodes.contains_key(&NonZeroU64::MIN)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.names.is_empty() && self.inodes.is_empty()
    }
    fn lookup(&self, name: &[u8]) -> Result<(NonZeroU64, FramePlacement), Error> {
        valid_name(name)?;
        let n = *self.names.get(name).ok_or(Error::NameNotFound)?;
        Ok((n, *self.inodes.get(&n).ok_or(Error::InvalidNamespace)?))
    }
}
fn fs(c: &Catalog, id: DatasetId) -> Result<&Filesystem, Error> {
    match c.get(&id.0) {
        Some(Dataset::Filesystem(s)) => Ok(s),
        _ => Err(Error::FilesystemNotFound),
    }
}
impl PoolEdit {
    fn filesystem(&mut self, id: DatasetId) -> Result<&mut Filesystem, Error> {
        match self.catalog.get_mut(&id.0) {
            Some(Dataset::Filesystem(s)) => Ok(s),
            _ => Err(Error::FilesystemNotFound),
        }
    }
}
impl From<NamespaceError> for Error {
    fn from(error: NamespaceError) -> Self {
        match error {
            NamespaceError::InvalidName => Self::InvalidName,
            NamespaceError::InvalidNamespace => Self::InvalidNamespace,
            NamespaceError::Leaf(e) => e.into(),
        }
    }
}
fn valid_name(name: &[u8]) -> Result<(), Error> {
    Ok(namespace_wire::valid_name(name)?)
}
fn placement(identity: MemberIdentity, edge: Edge) -> FramePlacement {
    FramePlacement { identity, offset: edge.offset, allocation_generation: edge.allocation_generation, frame: edge.frame }
}
fn encode_names(names: &Names) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for (name, inode) in names {
        rows.extend_from_slice(&namespace_wire::encode_name(name, *inode)?);
    }
    Tree::Names.encode(&rows)
}
fn encode_inodes(inodes: &Inodes) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for (ino, p) in inodes {
        rows.extend_from_slice(&ino.get().to_le_bytes());
        push_ref(&mut rows, p);
    }
    Tree::Inodes.encode(&rows)
}
fn encode_fsroot(dir: FramePlacement, table: FramePlacement) -> Result<Vec<u8>, Error> {
    let mut row = Vec::new();
    push_ref(&mut row, &dir);
    push_ref(&mut row, &table);
    Tree::FsRoot.encode(&row)
}
fn filesystem_leaves(
    reader: &MemberReader,
    id: DatasetId,
    manifest: FramePlacement,
) -> Result<(FramePlacement, FramePlacement), Error> {
    let desc = reader.read_frame(&manifest)?;
    let [dir, table] = namespace_wire::filesystem_leaves(id, manifest.frame.key.version, &desc)?;
    Ok((placement(reader.identity, dir), placement(reader.identity, table)))
}
fn read_names(reader: &MemberReader, dir: FramePlacement) -> Result<Names, Error> {
    let mut names = Names::new();
    for row in Tree::Names.rows(&reader.read_frame(&dir)?)? {
        let (name, inode) = namespace_wire::name_row(row, dir.frame.key.version)?;
        if names.last_key_value().is_some_and(|(k, _)| k.as_slice() >= name) {
            return Err(Error::InvalidNamespace);
        }
        names.insert(name.to_vec(), inode);
    }
    Ok(names)
}
// Verify inode metadata and its link back to the names table. Traversal into
// file contents belongs to full recovery or file I/O, not a name lookup.
fn read_inodes(
    reader: &MemberReader,
    id: DatasetId,
    table: FramePlacement,
    names: &Names,
) -> Result<Inodes, Error> {
    let mut linked: BTreeSet<_> = names.values().copied().collect();
    let mut inodes = Inodes::new();
    for r in Tree::Inodes.rows(&reader.read_frame(&table)?)? {
        let n = NonZeroU64::new(u64_at(r, 0)).ok_or(Error::InvalidNamespace)?;
        if !linked.remove(&n) {
            return Err(Error::InvalidNamespace);
        }
        let (_, data) = namespace_wire::inode_row(
            r, id, table.frame.key.version, inodes.last_key_value().map(|(n, _)| *n),
        )?;
        let data = placement(reader.identity, data);
        inodes.insert(n, data);
    }
    if !linked.is_empty() {
        return Err(Error::InvalidNamespace);
    }
    Ok(inodes)
}
// A pin outside the current inode table is usable only by its original writer.
// This profile never reuses a frame. Checking the locator is not a payload read.
#[derive(Clone, Copy, Eq, PartialEq)]
enum PinBinding {
    Linked,
    Detached,
}
fn bind_pin(
    reader: &MemberReader,
    id: DatasetId,
    inode: NonZeroU64,
    pin: FramePlacement,
    current: Option<&FramePlacement>,
    writer: Option<(NonZeroU64, u64)>,
) -> Result<PinBinding, Error> {
    include!("pin_binding.inc")
}
fn detached_pin(
    reader: &MemberReader,
    id: DatasetId,
    inode: NonZeroU64,
    pin: FramePlacement,
    generation: NonZeroU64,
    frontier: u64,
) -> Result<PinBinding, Error> {
    let v = NonZeroU64::new(pin.frame.key.version).ok_or(Error::InvalidNamespace)?;
    if v < inode
        || v > generation
        || pin.frame.key != data_key(id, inode, v)
        || pin.offset >= frontier
        || pin.frame.payload_len as usize > MAX_PAYLOAD
    {
        return Err(Error::InvalidNamespace);
    }
    reader.check_placement(&pin)?;
    Ok(PinBinding::Detached)
}
fn live_links(names: &Names, inode: NonZeroU64) -> u32 {
    names.values().filter(|v| **v == inode).count() as u32
}
// A namespace operation can obtain this value only after checking the inode
// table against the held pin (including the verified-detached case).
struct ObservedPin {
    placement: FramePlacement,
    links: u32,
}
impl ObservedPin {
    fn info(&self) -> (u32, u32) {
        (self.placement.frame.payload_len, self.links)
    }
    fn read_at(&self, reader: &MemberReader, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        let file_bytes = self.placement.frame.payload_len;
        include!("pin_read.inc")
    }
}
/// Metadata needed for a positive lookup, all from one pinned manifest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NamedFile {
    pub inode: NonZeroU64,
    pub size: u32,
    pub links: u32,
}
/// Ordered raw names and inode identities captured by one successful directory open.
pub type DirectoryEntries = Vec<(Vec<u8>, NonZeroU64)>;
impl Filesystem {
    fn directory(
        &self,
        reader: &MemberReader,
        id: DatasetId,
    ) -> Result<(Names, FramePlacement), Error> {
        include!("live_directory.inc")
    }
    fn entries(&self, reader: &MemberReader, id: DatasetId) -> Result<DirectoryEntries, Error> {
        Ok(self.directory(reader, id)?.0.into_iter().collect())
    }
    fn observe_pin(
        &self,
        reader: &MemberReader,
        id: DatasetId,
        inode: NonZeroU64,
        pin: FramePlacement,
        writer: Option<(NonZeroU64, u64)>,
    ) -> Result<ObservedPin, Error> {
        let (names, table) = self.directory(reader, id)?;
        let inodes = read_inodes(reader, id, table, &names)?;
        bind_pin(reader, id, inode, pin, inodes.get(&inode), writer)?;
        Ok(ObservedPin {
            placement: pin,
            links: live_links(&names, inode),
        })
    }
    fn probe(
        &self,
        reader: &MemberReader,
        id: DatasetId,
        name: &[u8],
    ) -> Result<Option<NamedFile>, Error> {
        include!("live_lookup.inc")
    }
}
impl Walk<'_> {
    pub(super) fn filesystem(
        &mut self,
        id: DatasetId,
        manifest: FramePlacement,
    ) -> Result<Filesystem, Error> {
        self.shared_frame(manifest)?;
        let (dir, table) = filesystem_leaves(self.reader, id, manifest)?;
        self.shared_frame(dir)?;
        self.shared_frame(table)?;
        let names = read_names(self.reader, dir)?;
        let inodes = read_inodes(self.reader, id, table, &names)?;
        for data in inodes.values() {
            self.verify_local_data(*data)?;
        }
        Ok(Filesystem {
            manifest,
            dir,
            table,
            names,
            inodes,
        })
    }
}
/// Local session token, not a Linux FD or an on-media identifier.
#[derive(Debug)]
pub struct FileHandle {
    dataset: DatasetId,
    inode: NonZeroU64,
    session: Weak<()>,
    serial: u64,
}
#[derive(Default)]
pub(super) struct OpenFiles {
    session: Arc<()>,
    last: u64,
    pins: BTreeMap<u64, FramePlacement>,
}
impl OpenFiles {
    pub(super) fn pin_serial(&self) -> u64 {
        self.last
    }
    pub(super) fn pinned_offsets(&self) -> impl Iterator<Item = u64> + '_ {
        self.pins.values().map(|p| p.offset)
    }
    const LIMIT: usize = 128;
    fn next_serial(&self) -> Result<u64, Error> {
        include!("handle_serial.inc").ok_or(Error::ProfileLimit)
    }
    fn pin(
        &mut self,
        serial: u64,
        dataset: DatasetId,
        inode: NonZeroU64,
        p: FramePlacement,
    ) -> FileHandle {
        self.last = serial;
        self.pins.insert(serial, p);
        FileHandle {
            dataset,
            inode,
            serial,
            session: Arc::downgrade(&self.session),
        }
    }
    fn placement(&self, h: &FileHandle) -> Result<FramePlacement, Error> {
        if !Weak::ptr_eq(&h.session, &Arc::downgrade(&self.session)) {
            return Err(Error::StaleHandle);
        }
        self.pins.get(&h.serial).copied().ok_or(Error::StaleHandle)
    }
}
/// A recovered read-only filesystem, with the shared member lock held for the
/// entire attachment. Reads always use the authenticated placement, never a path.
pub struct ReadOnlyNamespace {
    snapshot_leaf: Option<Vec<u8>>,
    reader: MemberReader,
    fs: Filesystem,
    dataset: DatasetId,
    root: RecoveredRoot,
    first_free: u64,
}
impl ReadOnlyNamespace {
    pub fn open(
        path: &Path,
        identity: MemberIdentity,
        dataset: DatasetId,
        minimum: u64,
    ) -> Result<Self, Error> {
        Self::open_checked(path, identity, dataset, minimum, None, |_| Ok(()))
    }

    fn open_checked(
        path: &Path,
        identity: MemberIdentity,
        dataset: DatasetId,
        expectation: impl Into<RootExpectation>,
        snapshot: Option<[u8; 16]>,
        admit: impl FnOnce(&Catalog) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let reader = MemberReader::open(path, identity)?;
        let (mut recovered, records) = reader.read_verified_catalog(expectation.into())?;
        if let Some(record) = records.get(&dataset.0) {
            return Err(record.refusal(dataset));
        }

        admit(&recovered.catalog)?;
        let snapshot_leaf = snapshot
            .map(|_| volume_snapshot::encode_snapshots(&recovered.snapshots))
            .transpose()?;
        let selected = if let Some(name) = snapshot {
            recovered
                .snapshots
                .remove(&(dataset.0, name))
                .ok_or(Error::SnapshotNotFound)?
                .1
        } else {
            recovered
                .catalog
                .remove(&dataset.0)
                .ok_or(Error::FilesystemNotFound)?
        };
        let Dataset::Filesystem(fs) = selected else {
            return Err(Error::ExpectedFilesystem);
        };
        if snapshot.is_some() && fs.has_mount_root_collision() {
            return Err(Error::InvalidNamespace);
        }
        let (root, first_free) = (recovered.root, recovered.first_free);
        Ok(Self {
            snapshot_leaf,
            reader,
            fs,
            dataset,
            root,
            first_free,
        })
    }
    // Reauthenticate the exact lifecycle leaf used to bind this captured map.
    // Live readers use their ordinary catalog binding instead.
    fn check_snapshot(&self) -> Result<(), Error> {
        if let Some(bytes) = &self.snapshot_leaf {
            if self.reader.read_frame(&self.root.roots.lifecycle)? != *bytes {
                return Err(Error::InvalidLeaf);
            }
        }
        Ok(())
    }
    pub fn stamp(&self) -> RootStamp {
        self.root.stamp
    }
    pub fn entries(&self) -> Result<DirectoryEntries, Error> {
        self.check_snapshot()?;
        self.fs.entries(&self.reader, self.dataset)
    }
    pub fn lookup(&self, name: &[u8]) -> Result<NonZeroU64, Error> {
        valid_name(name)?;
        self.check_snapshot()?;
        Ok(self
            .fs
            .probe(&self.reader, self.dataset, name)?
            .ok_or(Error::NameNotFound)?
            .inode)
    }
    fn pinned(&self, n: NonZeroU64) -> Result<&FramePlacement, Error> {
        self.check_snapshot()?;
        self.fs.inodes.get(&n).ok_or(Error::NameNotFound)
    }
    fn observe_pin(&self, n: NonZeroU64) -> Result<ObservedPin, Error> {
        self.fs
            .observe_pin(&self.reader, self.dataset, n, *self.pinned(n)?, None)
    }
    pub fn file_info(&self, n: NonZeroU64) -> Result<(u32, u32), Error> {
        Ok(self.observe_pin(n)?.info())
    }
    pub fn read_at(&self, n: NonZeroU64, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        self.observe_pin(n)?.read_at(&self.reader, offset, size)
    }
}
impl PoolView<'_> {
    /// Identify an offline canonical filesystem without binding a voter or
    /// translating a local placement receipt into quorum authority.
    pub fn verified_filesystem_seed(&self, id: DatasetId) -> Result<[u8; 32], Error> {
        if !self.reader.format().supports_filesystem_voter()
            || self.missing_root_copies() != Some(0)
            || self.catalog.len() != 1
            || !self.snapshots.is_empty()
        {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "filesystem seed requires a complete append-only or reclaimable Pool with one dataset and no snapshots",
            )));
        }
        self.filesystem_logical_root(id)
    }

    pub(super) fn filesystem_logical_root(&self, id: DatasetId) -> Result<[u8; 32], Error> {
        let fs = fs(&self.catalog, id)?;
        let (names, table) = fs.directory(self.reader, id)?;
        let inodes = read_inodes(self.reader, id, table, &names)?;
        logical_root(self.reader, id, &names, &inodes)
    }

    pub(super) fn rename_root(
        &self, id: DatasetId, from: &[u8], to: &[u8], mode: RenameMode,
    ) -> Result<Option<([u8; 32], u64)>, Error> {
        valid_name(from)?;
        valid_name(to)?;
        let s = fs(&self.catalog, id)?;
        let (source, _) = s.lookup(from)?;
        let mut names = s.names.clone();
        let mut inodes = s.inodes.clone();
        let Some(displaced) = submitted(stage_rename(&mut names, from, to, source, mode)?) else {
            return Ok(None);
        };
        let changed = prune_last_link(&names, &mut inodes, displaced);
        logical_root(self.reader, id, &names, &inodes)
            .map(|root| Some((root, bound_rename_frames(changed) as u64)))
    }

    pub(super) fn plan_file_edit(
        &self,
        id: DatasetId,
        expected: [u8; 32],
        inode: NonZeroU64,
        edit: FileEdit<'_>,
        retained: Retained,
    ) -> Result<([u8; 32], Vec<u8>), Error> {
        let fs = fs(&self.catalog, id)?;
        // Both digests share the prefix before the target. Feed the verified
        // suffix to both, even if the edit leaves the target unchanged.
        let mut plan = Err(Error::DetachedWrite);
        let current = hash_files(
            self.reader,
            id,
            &fs.names,
            &fs.inodes,
            |prefix, n, bytes| {
                if n == inode {
                    plan = edited_bytes(bytes, edit).map(|replacement| {
                        let mut next = prefix.clone();
                        hash_inode(&mut next, n, &replacement);
                        (next, replacement)
                    });
                } else if let Ok((next, _)) = &mut plan {
                    hash_inode(next, n, bytes);
                }
            },
        )?;
        // A bad frame or cursor takes precedence over an invalid edit.
        fs.finish_check(self.reader, retained, current, expected)?;
        let (next, bytes) = plan?;
        Ok((*next.finalize().as_bytes(), bytes))
    }

    pub(super) fn into_voter_entries(mut self, id: DatasetId) -> Result<DirectoryEntries, Error> {
        match self.catalog.remove(&id.0) {
            Some(Dataset::Filesystem(fs)) => Ok(fs.names.into_iter().collect()),
            _ => Err(Error::FilesystemNotFound),
        }
    }

    pub(super) fn voter_name_pair(
        &self,
        id: DatasetId,
        from: &[u8],
        to: &[u8],
    ) -> Result<[Option<NonZeroU64>; 2], Error> {
        valid_name(from)?;
        valid_name(to)?;
        let names = &fs(&self.catalog, id)?.names;
        Ok([names.get(from).copied(), names.get(to).copied()])
    }

    pub(super) fn verify_voter_data(
        &self,
        id: DatasetId,
        expected: [u8; 32],
        query: Option<filesystem_binding::FileQuery<'_>>,
        retained: Retained,
    ) -> Result<Option<(NamedFile, Vec<u8>)>, Error> {
        use filesystem_binding::FileQuery;
        let fs = fs(&self.catalog, id)?;
        // read_inodes checked every name against this table. A lookup
        // needs only metadata, but even a miss must finish the full scan.
        let (wanted, offset, size) = match query {
            None => (None, 0, 0),
            Some(FileQuery::Name(name)) => {
                valid_name(name)?;
                (fs.names.get(name).copied(), 0, 0)
            }
            Some(FileQuery::Range {
                inode,
                offset,
                size,
            }) => (Some(inode), offset, size),
        };
        let mut reply = None;
        let root = hash_files_with_pairs(self.reader, id, &fs.names, &fs.inodes, true, |_, inode, bytes| {
            if Some(inode) == wanted {
                let file = NamedFile {
                    inode,
                    size: bytes.len() as u32,
                    links: live_links(&fs.names, inode),
                };
                let start = offset.min(bytes.len() as u64) as usize;
                let count = (size as usize).min(bytes.len() - start);
                reply = Some((file, bytes[start..start + count].to_vec()));
            }
        })?;
        fs.finish_check(self.reader, retained, root, expected)?;
        Ok(reply)
    }

    pub fn read_named_file(&self, id: DatasetId, name: &[u8]) -> Result<Vec<u8>, Error> {
        let (_, p) = fs(&self.catalog, id)?.lookup(name)?;
        self.reader.read_frame(&p)
    }
}

impl Filesystem {
    fn finish_check(
        &self,
        reader: &MemberReader,
        mut retained: Retained,
        root: [u8; 32],
        expected: [u8; 32],
    ) -> Result<(), Error> {
        if root != expected {
            return Err(Error::FilesystemBindingMismatch);
        }
        // The hash verified exactly these placements. A preceding root
        // can still name a different data frame for the same inode.
        for p in self.inodes.values() {
            if retained.places.remove(&p.offset) != Some(*p) {
                return Err(Error::InvalidAllocation);
            }
        }
        for p in retained.places.values() {
            if p.frame.key.kind == Kind::Data {
                reader.verify_frame(p)?;
            }
        }
        Ok(())
    }
}

fn edited_bytes(old: &[u8], edit: FileEdit<'_>) -> Result<Vec<u8>, Error> {
    let bounded = |size| {
        usize::try_from(size)
            .ok()
            .filter(|n| *n <= MAX_PAYLOAD)
            .ok_or(Error::ProfileLimit)
    };
    let (size, patch) = match edit {
        FileEdit::Write { offset, bytes } => {
            let start = bounded(offset)?;
            let end = start
                .checked_add(bytes.len())
                .filter(|n| *n <= MAX_PAYLOAD && !bytes.is_empty())
                .ok_or(Error::ProfileLimit)?;
            (old.len().max(end), Some((start..end, bytes)))
        }
        FileEdit::Resize { size } => (bounded(size)?, None),
    };
    let mut result = Vec::with_capacity(size);
    result.extend_from_slice(&old[..size.min(old.len())]);
    result.resize(size, 0);
    if let Some((range, bytes)) = patch {
        result[range].copy_from_slice(bytes);
    }
    Ok(result)
}

fn hash_inode(h: &mut blake3::Hasher, inode: NonZeroU64, bytes: &[u8]) {
    h.update(&inode.get().to_le_bytes());
    h.update(&(bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

fn logical_root(
    reader: &MemberReader,
    id: DatasetId,
    names: &Names,
    inodes: &Inodes,
) -> Result<[u8; 32], Error> {
    hash_files(reader, id, names, inodes, |_, _, _| {})
}

fn hash_files(
    reader: &MemberReader,
    id: DatasetId,
    names: &Names,
    inodes: &Inodes,
    observe: impl FnMut(&blake3::Hasher, NonZeroU64, &[u8]),
) -> Result<[u8; 32], Error> {
    hash_files_with_pairs(reader, id, names, inodes, false, observe)
}

fn hash_files_with_pairs(
    reader: &MemberReader,
    id: DatasetId,
    names: &Names,
    inodes: &Inodes,
    pair: bool,
    mut observe: impl FnMut(&blake3::Hasher, NonZeroU64, &[u8]),
) -> Result<[u8; 32], Error> {
    if inodes.contains_key(&NonZeroU64::MIN) {
        return Err(Error::InvalidNamespace);
    }
    // BTreeMap traversal gives exact name and inode order. Hash content,
    // not a FrameRef: that ref also binds a voter-local frame revision.
    let mut h = blake3::Hasher::new_derive_key("TideFS canonical filesystem logical root");
    h.update(&reader.identity.pool);
    h.update(&id.0);
    h.update(&(names.len() as u64).to_le_bytes());
    for (name, inode) in names {
        h.update(&(name.len() as u64).to_le_bytes());
        h.update(name);
        h.update(&inode.get().to_le_bytes());
    }
    h.update(&(inodes.len() as u64).to_le_bytes());
    let mut visit = |inode, bytes: &[u8]| {
        observe(&h, inode, bytes);
        hash_inode(&mut h, inode, bytes);
    };
    let mut rows = inodes.iter().peekable();
    let mut scratch = [0; 2 * FRAME_BYTES];
    while let Some((&inode, placement)) = rows.next() {
        let next_pair = if pair { rows.peek() } else { None }.and_then(|&(&next, other)| {
            reader.read_adjacent_append_frames(placement, other, &mut scratch)
                .map(|(first, second)| (next, first, second))
        });
        if let Some((next, first, second)) = next_pair {
            visit(inode, first);
            visit(next, second);
            rows.next();
            continue;
        }
        reader.with_frame(placement, |bytes| visit(inode, bytes))?;
    }
    Ok(*h.finalize().as_bytes())
}
impl LocalPool {
    fn stage_fs(
        &mut self,
        id: DatasetId,
        g: NonZeroU64,
        tree: Tree,
        payload: &[u8],
    ) -> Result<FramePlacement, Error> {
        self.member.persist_frame(meta_key(id, tree, g), payload)
    }
    fn finish_fs(&mut self, id: DatasetId, mut edit: PoolEdit) -> Result<RootStamp, Error> {
        let g = edit.generation;
        let s = edit.filesystem(id)?;
        s.manifest = self.stage_fs(id, g, Tree::FsRoot, &encode_fsroot(s.dir, s.table)?)?;
        self.commit(edit)
    }
    pub fn create_filesystem(&mut self, id: DatasetId) -> Result<RootStamp, Error> {
        let mut edit = self.begin_edit()?;
        let new = DatasetSpec::Filesystem;
        new.admit(&edit.catalog, self.member.member.identity.pool, id)?;
        self.reserve(new.creation_frames())?;
        let g = edit.generation;
        let dir = self.stage_fs(id, g, Tree::Names, &Tree::Names.encode(&[])?)?;
        let table = self.stage_fs(id, g, Tree::Inodes, &Tree::Inodes.encode(&[])?)?;
        let manifest = self.stage_fs(id, g, Tree::FsRoot, &encode_fsroot(dir, table)?)?;
        edit.catalog.insert(
            id.0,
            Dataset::Filesystem(Filesystem {
                manifest,
                dir,
                table,
                names: Names::new(),
                inodes: Inodes::new(),
            }),
        );
        self.commit(edit)
    }
    /// Create a regular file. Names are raw bytes, not UTF-8 paths. One birth per transaction.
    pub fn create_file(
        &mut self,
        id: DatasetId,
        name: &[u8],
        bytes: &[u8],
    ) -> Result<RootStamp, Error> {
        self.insert_file(id, name, bytes).map(|(stamp, _)| stamp)
    }
    fn insert_file(
        &mut self,
        id: DatasetId,
        name: &[u8],
        bytes: &[u8],
    ) -> Result<(RootStamp, FramePlacement), Error> {
        valid_name(name)?;
        let mut edit = self.begin_edit()?;
        let g = edit.generation;
        let old = self.member.head.ok_or(Error::NoPublishedRoot)?.0.generation;
        let retained = edit.retained.take();
        let s = edit.filesystem(id)?;
        let vacant = !s.names.contains_key(name);
        if !vacant {
            return Err(Error::NameExists);
        }
        if bytes.len() > MAX_PAYLOAD || !namespace_wire::birth_admitted(
            vacant, s.names.len(), s.inodes.len(), old.get(), g.get(),
        ) {
            return Err(Error::ProfileLimit);
        }
        self.reserve_marked(6, retained)?;
        let p = self.member.persist_frame(data_key(id, g, g), bytes)?;
        s.names.insert(name.to_vec(), g);
        s.inodes.insert(g, p);
        s.dir = self.stage_fs(id, g, Tree::Names, &encode_names(&s.names)?)?;
        s.table = self.stage_fs(id, g, Tree::Inodes, &encode_inodes(&s.inodes)?)?;
        Ok((self.finish_fs(id, edit)?, p))
    }
    /// Replace the bytes of a linked regular file, retaining its object identity.
    pub fn set_file_contents(
        &mut self,
        id: DatasetId,
        name: &[u8],
        bytes: &[u8],
    ) -> Result<RootStamp, Error> {
        valid_name(name)?;
        let mut edit = self.begin_edit()?;
        let (n, _) = edit.filesystem(id)?.lookup(name)?;
        self.replace_in_edit(edit, id, n, bytes)
    }
    fn replace_inode(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        bytes: &[u8],
    ) -> Result<RootStamp, Error> {
        let edit = self.begin_edit()?;
        self.replace_in_edit(edit, id, n, bytes)
    }
    fn replace_in_edit(
        &mut self,
        mut edit: PoolEdit,
        id: DatasetId,
        n: NonZeroU64,
        bytes: &[u8],
    ) -> Result<RootStamp, Error> {
        let g = edit.generation;
        let retained = edit.retained.take();
        let s = edit.filesystem(id)?;
        let old = *s.inodes.get(&n).ok_or(Error::DetachedWrite)?;
        if bytes.len() > MAX_PAYLOAD {
            return Err(Error::ProfileLimit);
        }
        self.reserve_marked(5, retained)?;
        let p = self.member.persist_frame(data_key(id, n, g), bytes)?;
        s.inodes.insert(n, p);
        s.table = self.stage_fs(id, g, Tree::Inodes, &encode_inodes(&s.inodes)?)?;
        include!("pin_advance.inc")
    }
    pub fn rename_file(
        &mut self,
        id: DatasetId,
        from: &[u8],
        to: &[u8],
    ) -> Result<RootStamp, Error> {
        self.rename_file_with(id, from, to, RenameMode::Replace)
    }
    pub fn rename_file_with(
        &mut self,
        id: DatasetId,
        from: &[u8],
        to: &[u8],
        mode: RenameMode,
    ) -> Result<RootStamp, Error> {
        valid_name(from)?;
        valid_name(to)?;
        let mut edit = self.begin_edit()?;
        match plan_rename(&mut edit, id, from, to, mode)? {
            RenameEffect::Keep => Ok(self.member.head.ok_or(Error::NoPublishedRoot)?.0),
            RenameEffect::Move(displaced) => self.publish_names(id, edit, displaced),
            RenameEffect::Swap => self.publish_names(id, edit, None),
        }
    }
    fn link_inode(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        name: &[u8],
    ) -> Result<RootStamp, Error> {
        valid_name(name)?;
        let mut edit = self.begin_edit()?;
        let s = edit.filesystem(id)?;
        // A detached pin cannot supply a new directory binding.
        let live = s.inodes.contains_key(&n);
        let vacant = !s.names.contains_key(name);
        let room = s.names.len() < Tree::Names.limit();
        namespace_wire::link(&mut NameEdit(&mut s.names), name, n, live, vacant, room)
            .map_err(map_name_edit)?;
        self.publish_names(id, edit, None)
    }
    fn unlink_file(&mut self, id: DatasetId, name: &[u8]) -> Result<RootStamp, Error> {
        valid_name(name)?;
        let mut edit = self.begin_edit()?;
        let s = edit.filesystem(id)?;
        let (ino, _) = s.lookup(name)?;
        let old = namespace_wire::unlink(&mut NameEdit(&mut s.names), name, ino).map_err(map_name_edit)?;
        self.publish_names(id, edit, Some(old))
    }
    fn publish_names(
        &mut self,
        id: DatasetId,
        mut edit: PoolEdit,
        displaced: Option<NonZeroU64>,
    ) -> Result<RootStamp, Error> {
        let s = edit.filesystem(id)?;
        let changed = prune_last_link(&s.names, &mut s.inodes, displaced);
        let g = edit.generation;
        let retained = edit.retained.take();
        let s = edit.filesystem(id)?;
        let names = encode_names(&s.names)?;
        let inodes = changed.then(|| encode_inodes(&s.inodes)).transpose()?;
        self.reserve_marked(4 + u64::from(changed), retained)?;
        s.dir = self.stage_fs(id, g, Tree::Names, &names)?;
        if let Some(inodes) = inodes {
            s.table = self.stage_fs(id, g, Tree::Inodes, &inodes)?;
        }
        self.finish_fs(id, edit)
    }

    fn begin_bound_filesystem_edit(&self, current: Enrollment) -> Result<PoolEdit, Error> {
        let view = current.checked_view(self.member.reader())?;
        let (held, roots) = self.member.head.ok_or(Error::NoPublishedRoot)?;
        if view.root != (RecoveredRoot { stamp: held, roots })
            || self.member.next != view.first_free
            || !crate::root::may_rotate(held.generation, &view.pairs)
        {
            return Err(Error::AmbiguousRoots);
        }
        Ok(PoolEdit {
            catalog: view.catalog,
            generation: self.revision()?,
            retained: None,
        })
    }

    pub(super) const BOUND_BYTE_EDIT_FRAMES: usize = 6;

    pub(super) fn publish_file_edit(
        &mut self, current: Enrollment, stamp: FilesystemRenameStamp,
        inode: NonZeroU64, bytes: &[u8],
    ) -> Result<RootStamp, Error> {
        let mut edit = self.begin_bound_filesystem_edit(current)?;
        let id = current.binding.dataset;
        let generation = edit.generation;
        let dataset = edit.filesystem(id)?;
        if !dataset.inodes.contains_key(&inode) {
            return Err(Error::DetachedWrite);
        }
        // Data and inode table, plus the four shared dependency leaves.
        let leaf = current.advance(stamp)?.encode()?;
        self.publish_bound_filesystem_batch(
            id, edit, &leaf, Self::BOUND_BYTE_EDIT_FRAMES, |dataset, batch| {
                let data = batch.stage(data_key(id, inode, generation), bytes)?;
                dataset.inodes.insert(inode, data);
                dataset.table = batch.stage(
                    meta_key(id, Tree::Inodes, generation), &encode_inodes(&dataset.inodes)?,
                )?;
                Ok(())
            },
        )
    }

    pub(super) fn publish_committed_rename(
        &mut self,
        current: Enrollment,
        stamp: FilesystemRenameStamp,
        from: &[u8],
        to: &[u8],
        mode: RenameMode,
    ) -> Result<RootStamp, Error> {
        valid_name(from)?;
        valid_name(to)?;
        let id = current.binding.dataset;
        let mut edit = self.begin_bound_filesystem_edit(current)?;
        let Some(displaced) = submitted(plan_rename(&mut edit, id, from, to, mode)?) else {
            return Err(Error::FilesystemBindingMismatch);
        };
        let s = edit.filesystem(id)?;
        let changed = prune_last_link(&s.names, &mut s.inodes, displaced);
        if logical_root(self.member.reader(), id, &s.names, &s.inodes)? != stamp.after {
            return Err(Error::FilesystemBindingMismatch);
        }
        let names = encode_names(&s.names)?;
        let inodes = changed.then(|| encode_inodes(&s.inodes)).transpose()?;
        let leaf = current.advance(stamp)?.encode()?;
        let g = edit.generation;
        self.publish_bound_filesystem_batch(
            id, edit, &leaf, bound_rename_frames(changed), |s, batch| {
                s.dir = batch.stage(meta_key(id, Tree::Names, g), &names)?;
                if let Some(inodes) = inodes {
                    s.table = batch.stage(meta_key(id, Tree::Inodes, g), &inodes)?;
                }
                Ok(())
            },
        )
    }

    // Both edit kinds stage their changed leaves plus a manifest, lifecycle
    // cursor, catalog, and allocator. Only the completed batch publishes.
    fn publish_bound_filesystem_batch(
        &mut self,
        id: DatasetId,
        mut edit: PoolEdit,
        leaf: &[u8],
        frames: usize,
        stage: impl FnOnce(&mut Filesystem, &mut crate::receipt::SoftwareBatch<'_>) -> Result<(), Error>,
    ) -> Result<RootStamp, Error> {
        if matches!(self.reserve(frames as u64), Err(Error::NoSpace))
            && self.member.reader().format() == crate::MemberFormat::Reclaimable
        {
            let reader = self.member.reader();
            let mut retained = Retained::default();
            let roots = reader.retained_roots(0)?;
            let (view, _) = reader.walk_marked(&roots, CatalogUse::VerifyFilesystemBinding, &mut retained)?;
            let (stamp, set) = self.member.head.ok_or(Error::NoPublishedRoot)?;
            if view.root != (RecoveredRoot { stamp, roots: set }) || view.first_free != self.member.next {
                return Err(Error::FilesystemBindingMismatch);
            }
            let mut scan = super::slot_pressure::SlotScan::capture(self, Arc::new(retained), frames)?;
            scan.fill_from_gaps();
            scan.install(self)?;
        }
        self.reserve(frames as u64)?;
        if !self.member.can_batch(frames) {
            return Err(Error::ReceiptSlotsFull);
        }
        let pool = self.member.member.identity.pool;
        let layout = self.member.member.layout;
        let g = edit.generation;
        let mut batch = self.member.filesystem_batch(frames)?;
        let s = edit.filesystem(id)?;
        stage(s, &mut batch)?;
        let lifecycle = batch.stage(PoolTree::Lifecycle.key(pool, g), leaf)?;
        s.manifest = batch.stage(meta_key(id, Tree::FsRoot, g), &encode_fsroot(s.dir, s.table)?)?;
        let catalog = batch.stage(PoolTree::Catalog.key(pool, g), &encode_catalog(&edit.catalog)?)?;
        let free = encode_allocator(batch.allocator_frontier(), layout)?;
        let allocator = batch.stage(PoolTree::Allocator.key(pool, g), &free)?;
        let result = batch.publish(RootSet {
            catalog,
            allocator,
            lifecycle,
        })?;
        self.catalog = edit.catalog;
        Ok(result)
    }
    pub fn open_file(&mut self, id: DatasetId, name: &[u8]) -> Result<FileHandle, Error> {
        self.member.require_writer()?;
        let (inode, p) = fs(&self.catalog, id)?.lookup(name)?;
        let serial = self.handles.next_serial()?;
        Ok(self.handles.pin(serial, id, inode, p))
    }
    fn with_pin<T>(
        &mut self,
        h: &FileHandle,
        use_pin: impl FnOnce(ObservedPin, &MemberReader) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.member.require_writer()?;
        // Bad caller tokens do not fence the writer. Errors verifying the
        // namespace or fetching bytes from the selected placement do.
        let p = self.handles.placement(h)?;
        let result = (|| {
            let (stamp, _) = self.member.head.ok_or(Error::NoPublishedRoot)?;
            let reader = self.member.reader();
            let observed = fs(&self.catalog, h.dataset)?.observe_pin(
                reader,
                h.dataset,
                h.inode,
                p,
                Some((stamp.generation, self.member.next)),
            )?;
            use_pin(observed, reader)
        })();
        result.inspect_err(|_| self.member.fence())
    }
    pub fn read_handle(&mut self, h: &FileHandle) -> Result<Vec<u8>, Error> {
        // Callers replacing or truncating a file need the entire prior frame
        // authenticated, even for an empty file. This is not a range read.
        self.with_pin(h, |p, r| r.read_frame(&p.placement))
    }
    pub fn close_file(&mut self, h: FileHandle) -> Result<(), Error> {
        self.member.require_writer()?;
        self.handles.placement(&h)?;
        self.handles.pins.remove(&h.serial);
        Ok(())
    }
    pub fn sync_file(&mut self, h: &FileHandle) -> Result<RootStamp, Error> {
        self.member.require_writer()?;
        let p = self.handles.placement(h)?; // reject a stale caller token without fencing
        self.sync_namespace(h.dataset, Some((h.inode, p)))
    }
    pub fn sync_directory(&mut self, id: DatasetId) -> Result<RootStamp, Error> {
        self.member.require_writer()?;
        fs(&self.catalog, id)?;
        self.sync_namespace(id, None)
    }
    fn sync_namespace(
        &mut self,
        id: DatasetId,
        pin: Option<(NonZeroU64, FramePlacement)>,
    ) -> Result<RootStamp, Error> {
        self.member.sync_held(|view| {
            let dataset = fs(&view.catalog, id)?;
            if let Some((inode, p)) = pin {
                // The walk has already checked linked file contents. A detached
                // open may be older than *both* retained namespace roots.
                let writer = Some((view.stamp().generation, view.first_free));
                if bind_pin(
                    view.reader,
                    id,
                    inode,
                    p,
                    dataset.inodes.get(&inode),
                    writer,
                )? == PinBinding::Detached
                {
                    view.reader.read_frame(&p)?;
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matching_digests_do_not_make_a_dangling_name_or_an_orphan_inode_valid() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for dangling in [false, true] {
            let path = t.path().join(if dangling { "dangling" } else { "orphan" });
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 30).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"file", b"bytes").unwrap();
            let mut edit = p.begin_edit().unwrap();
            let g = edit.generation;
            let s = edit.filesystem(id).unwrap();
            if dangling {
                s.inodes.clear();
                s.table = p
                    .stage_fs(id, g, Tree::Inodes, &encode_inodes(&s.inodes).unwrap())
                    .unwrap();
            } else {
                s.names.clear();
                s.dir = p
                    .stage_fs(id, g, Tree::Names, &encode_names(&s.names).unwrap())
                    .unwrap();
            }
            p.finish_fs(id, edit).unwrap();
            drop(p);
            let reader = MemberReader::open(&path, owner).unwrap();
            assert!(reader.recover_root(g.get()).is_ok());
            assert!(matches!(
                reader.recover_pool(g.get()),
                Err(Error::InvalidNamespace)
            ));
            drop(reader);
            assert!(matches!(
                LocalPool::import(&path, owner, g.get()),
                Err(Error::InvalidNamespace)
            ));
        }
    }
}
