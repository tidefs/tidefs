// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded native edits through the same retained-graph and receipt code as
//! the native volume path. Linux callbacks own the live namespace cache.
use super::super::Namespace;
use super::{super::namespace_wire, *};
use leaf_wire::Edge;
use namespace_wire::{EditError, EditNames, RenameEffect, RenameMode};

// Data, inode table, manifest, pool catalog, allocator. Unlike a voter,
// this edit leaves the unbound Pool lifecycle leaf unchanged.
const EDIT_FRAMES: u64 = 5;

enum Edit<'a> {
    Write {
        expected_size: usize,
        offset: usize,
        data: &'a [u8],
    },
    Resize(usize),
}

pub struct WriteAt<'a> {
    pub expected_size: usize,
    pub offset: usize,
    pub data: &'a [u8],
}

/// Edits an initialized dense payload in place. The caller chooses whether
/// to publish the result or keep it private to the held inode.
pub struct DensePayload<'a> {
    bytes: &'a mut Sector,
    old_len: usize,
}

impl<'a> DensePayload<'a> {
    pub fn from_verified(bytes: &'a mut Sector, old_len: usize) -> Option<Self> {
        (old_len <= wire::MAX_PAYLOAD).then_some(Self { bytes, old_len })
    }

    pub fn write(self, offset: usize, data: &[u8]) -> Option<usize> {
        let Self { bytes, old_len } = self;
        if data.is_empty() || offset >= wire::MAX_PAYLOAD || data.len() > wire::MAX_PAYLOAD - offset
        {
            return None;
        }
        let end = offset + data.len();
        let size = include!("native_positioned_end.inc");
        if offset > old_len {
            bytes[old_len..offset].fill(0);
        }
        bytes[offset..end].copy_from_slice(data);
        Some(size)
    }

    pub fn resize(self, size: usize) -> Option<usize> {
        if size > wire::MAX_PAYLOAD {
            return None;
        }
        let old = &mut self.bytes[..self.old_len];
        let prefix = include!("native_resize_prefix.inc");
        self.bytes[prefix..size].fill(0);
        Some(size)
    }
}

#[derive(Clone, Copy)]
pub struct Rename<'a> {
    pub from: &'a [u8],
    pub to: &'a [u8],
    pub source: NonZeroU64,
    pub target: Option<NonZeroU64>,
    pub mode: RenameMode,
}

// A private, sorted names leaf in existing heap workspace. No intermediate
// state is visible to the kernel dcache or to another carrier.
struct Names<'a> {
    bytes: &'a mut Sector,
    count: usize,
    rev: u64,
}
impl Names<'_> {
    const STRIDE: usize = Tree::Names.stride();
    const HEADER: usize = 24;

    fn rows(&self) -> impl Iterator<Item = Result<(&[u8], NonZeroU64), EditError>> {
        self.bytes[Self::HEADER..Self::HEADER + self.count * Self::STRIDE]
            .chunks_exact(Self::STRIDE)
            .map(|r| namespace_wire::name_row(r, self.rev).map_err(|_| EditError::Invalid))
    }

    fn lookup(&self, name: &[u8]) -> Result<(usize, Option<NonZeroU64>), EditError> {
        for (i, row) in self.rows().enumerate() {
            let (n, ino) = row?;
            match n.cmp(name) {
                core::cmp::Ordering::Equal => return Ok((i, Some(ino))),
                core::cmp::Ordering::Greater => return Ok((i, None)),
                _ => (),
            }
        }
        Ok((self.count, None))
    }

    fn linked(&self, ino: NonZeroU64) -> Result<bool, EditError> {
        for row in self.rows() {
            if row?.1 == ino {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn payload(&mut self) -> Result<&[u8], GraphError> {
        self.bytes[..Self::HEADER].copy_from_slice(&row_err(Tree::Names.header(self.count))?);
        Ok(&self.bytes[..Self::HEADER + self.count * Self::STRIDE])
    }
}
impl EditNames for Names<'_> {
    fn erase(&mut self, name: &[u8]) -> Result<(), EditError> {
        let (i, found) = self.lookup(name)?;
        found.ok_or(EditError::Missing)?;
        let at = Self::HEADER + i * Self::STRIDE;
        self.bytes.copy_within(
            at + Self::STRIDE..Self::HEADER + self.count * Self::STRIDE,
            at,
        );
        self.count -= 1;
        Ok(())
    }
    fn bind(&mut self, name: &[u8], ino: NonZeroU64) -> Result<Option<NonZeroU64>, EditError> {
        let (i, found) = self.lookup(name)?;
        let at = Self::HEADER + i * Self::STRIDE;
        if found.is_none() {
            if self.count == Tree::Names.limit() {
                return Err(EditError::Invalid);
            }
            self.bytes.copy_within(
                at..Self::HEADER + self.count * Self::STRIDE,
                at + Self::STRIDE,
            );
            self.count += 1;
        }
        let row = namespace_wire::encode_name(name, ino).map_err(|_| EditError::Invalid)?;
        self.bytes[at..at + Self::STRIDE].copy_from_slice(&row);
        Ok(found)
    }
}

fn map_edit(error: EditError) -> OpenError {
    match error {
        EditError::Missing => OpenError::NameMissing,
        EditError::Exists => OpenError::NameExists,
        EditError::Full => OpenError::NoSpace,
        EditError::Invalid => OpenError::Unverified,
    }
}

#[derive(Clone, Copy)]
pub enum DirectoryEdit<'a> {
    Rename(Rename<'a>),
    Link { to: &'a [u8], inode: NonZeroU64 },
    Unlink { name: &'a [u8], inode: NonZeroU64 },
}

#[derive(Clone, Copy)]
pub enum DirectoryEffect {
    Rename(RenameEffect),
    Link,
    Unlink,
}

struct StagedNamespace {
    before: Record,
    g: NonZeroU64,
    names: Edge,
    inodes: Edge,
    catalog: Edge,
    alloc: Edge,
    frontier: u64,
}

struct Birth {
    data: Edge,
    before: Record,
    g: NonZeroU64,
    names: Edge,
    inodes: Edge,
    catalog: Edge,
    alloc: Edge,
    frontier: u64,
}

pub struct NamespaceWriter<P> {
    port: P,
    request: Request,
    bytes: u64,
    tip: Record,
    frontier: u64,
    fenced: bool,
}

#[inline(never)]
fn inspect_namespace(
    member_bytes: u64,
    req: Request,
    work: &mut Scratch<'_>,
    read: impl FnMut(u64, &mut Sector) -> Result<(), GraphError>,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<Inspection, GraphError> {
    work.graph.marks.fill(None);
    inspect_member(
        member_bytes,
        req,
        Workspace {
            sectors: work.graph.sectors,
            marks: work.graph.marks,
        },
        work.map,
        false,
        read,
        hash,
    )
}

impl<P: ExclusiveMember> NamespaceWriter<P> {
    /// A clean mount only acquires custody; it need not publish a new root
    /// until a syscall changes the graph. The selected digest is not a pin to
    /// a predecessor. The lower port must be held until VFS drains this view.
    #[inline(never)]
    pub fn acquire(
        mut port: P,
        bytes: u64,
        request: Request,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        recover: bool,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<Self, OpenError> {
        let held = port.held();
        if !held {
            return Err(OpenError::NotExclusive);
        }
        if bytes > NATIVE_MEMBER_LIMIT || !member_label::valid_capacity(bytes) {
            return Err(GraphError::UnsupportedProfile.into());
        }
        port.sync()?;
        let before = inspect_namespace(bytes, request, &mut work, |o, b| port.read(o, b), &hash)?;
        let View::Filesystem(fs) = before.view else {
            return Err(GraphError::MissingFilesystem.into());
        };
        let end = bytes - LABEL_AREA_BYTES;
        let room = end - before.frontier >= EDIT_FRAMES * BLOCK;
        if !room {
            return Err(OpenError::NoSpace);
        }
        let mut next = before.frontier;
        for at in (before.frontier..end).step_by(BLOCK as usize) {
            let buf = &mut work.graph.sectors[0];
            port.read(at, buf)?;
            let nonzero = buf.iter().any(|b| *b != 0);
            let past = at + BLOCK;
            next = include!("native_suffix_step.inc");
            if nonzero && !recover {
                break;
            }
        }
        let mirrored = before.mirrored;
        let zero_suffix = next == before.frontier;
        let mut owner = Self {
            port,
            request,
            bytes,
            tip: before.tip,
            frontier: before.frontier,
            fenced: false,
        };
        if include!("native_clean_takeover.inc") {
            return Ok(owner);
        }
        if !recover {
            return Err(OpenError::NotClean);
        }
        owner.recover_suffix(&before, fs, next, work, candidate, &hash)?;
        Ok(owner)
    }

    #[inline(never)]
    fn recover_suffix(
        &mut self,
        before: &Inspection,
        fs: Namespace,
        next: u64,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        let end = self.bytes - LABEL_AREA_BYTES;
        let dirty = next != before.frontier;
        let room = end - next >= (EDIT_FRAMES + u64::from(dirty)) * BLOCK;
        let enabled = self.port.held();
        let paired = before.mirrored;
        let (backup_tip, predecessor, primary_safe) = if paired {
            (false, false, false)
        } else {
            self.rotation_witnesses(before, candidate, hash)?
        };
        if !include!("native_recover.inc") {
            return Err(if room {
                OpenError::NotClean
            } else {
                OpenError::NoSpace
            });
        }
        let g = if dirty {
            Some(
                before
                    .tip
                    .descriptor
                    .generation
                    .checked_add(1)
                    .ok_or(OpenError::Clock)?,
            )
        } else {
            None
        };
        self.fenced = true;
        if !paired {
            self.complete_rotation(before, &mut work, candidate, hash)?;
        }
        if let Some(g) = g {
            let [image, readback, scratch] = &mut *work.graph.sectors;
            let frontier = next + BLOCK;
            let free = leaf_wire::append_suffix(
                frontier,
                end,
                (&mut scratch[..leaf_wire::APPEND_SUFFIX_BYTES])
                    .try_into()
                    .unwrap(),
            )
            .ok_or(GraphError::InvalidGraph)?;
            let mut batch = Batch {
                port: &mut self.port,
                next,
                end,
                image,
                readback,
                redo: None,
            };
            let id = self.request.identity;
            let alloc = batch.stage(
                super::super::PoolTree::Allocator.key(id.pool, g),
                free,
                hash,
            )?;
            batch.port.sync()?;
            let catalog = super::super::root_edge(id, &before.tip, 0, super::super::ROLES[0]);
            self.commit_namespace(
                work, candidate, before.tip, g, fs, catalog, alloc, frontier, hash,
            )?;
        } else {
            self.fenced = false;
        }
        Ok(())
    }

    #[inline(never)]
    fn rotation_witnesses(
        &mut self,
        before: &Inspection,
        scratch: &mut Sector,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(bool, bool, bool), OpenError> {
        use super::super::{descriptor, Slot};
        let id = self.request.identity;
        let end = self.bytes - LABEL_AREA_BYTES;
        let tip = before.tip;
        let g = tip.descriptor.generation.get();
        let primary = root_wire::slot_offset(g);
        self.port.read(end + primary, scratch)?;
        let backup_tip =
            matches!(descriptor(scratch, id, g % 2, end, hash)?, Slot::Valid(r) if r == tip);
        self.port.read(primary, scratch)?;
        let primary_safe = match descriptor(scratch, id, g % 2, end, hash)? {
            Slot::Blank | Slot::Damaged => true,
            Slot::Valid(r) => r.descriptor.generation.get().checked_add(2) == Some(g),
        };
        let mut predecessor = false;
        if let Some(prior) = before.preceding {
            let prev = root_wire::slot_offset(g - 1);
            self.port.read(prev, scratch)?;
            if matches!(descriptor(scratch, id, (g - 1) % 2, end, hash)?, Slot::Valid(r) if r == prior)
            {
                self.port.read(end + prev, scratch)?;
                predecessor = matches!(descriptor(scratch, id, (g - 1) % 2, end, hash)?, Slot::Valid(r) if r == prior);
            }
        }
        Ok((backup_tip, predecessor, primary_safe))
    }

    #[inline(never)]
    fn complete_rotation(
        &mut self,
        before: &Inspection,
        work: &mut Scratch<'_>,
        candidate: &mut Sector,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        let primary = root_wire::slot_offset(before.tip.descriptor.generation.get());
        let end = self.bytes - LABEL_AREA_BYTES;
        self.port.read(end + primary, candidate)?;
        let r = super::super::descriptor(
            candidate,
            self.request.identity,
            before.tip.descriptor.generation.get() % 2,
            end,
            hash,
        )?;
        if !matches!(r, super::super::Slot::Valid(r) if r == before.tip) {
            return Err(OpenError::Unverified);
        }
        self.port.put(primary, candidate)?;
        self.port.sync()?;
        let b = &mut work.graph.sectors[0];
        self.port.read(primary, b)?;
        if *candidate != *b {
            return Err(OpenError::Unconfirmed {
                offset: primary,
                backup: false,
            });
        }
        let after = inspect_namespace(
            self.bytes,
            self.request,
            work,
            |o, b| self.port.read(o, b),
            hash,
        )?;
        if !after.mirrored
            || after.tip != before.tip
            || after.preceding != before.preceding
            || after.frontier != before.frontier
        {
            return Err(OpenError::Unverified);
        }
        Ok(())
    }

    /// Admission synced the prior graph. Each edit stays fenced until its
    /// exact receipt, so no successful operation queues future writeback.
    /// Check lower writeback error state under the same exclusive owner.
    pub fn sync_confirmed(
        &mut self,
        check_lower: impl FnOnce(&P) -> bool,
    ) -> Result<(), OpenError> {
        let held = self.port.held();
        let live = !self.fenced;
        let lower_clean = held && live && check_lower(&self.port);
        if include!("native_namespace_sync.inc") {
            Ok(())
        } else {
            self.fenced = true;
            Err(GraphError::Io.into())
        }
    }

    /// Overlay the copied prefix on the verified current linked inode.
    /// Append supplies its serialized EOF as the offset. Refuse any
    /// disagreement with the projected size rather than rebase the write.
    pub fn write_at(
        &mut self,
        inode: NonZeroU64,
        edit: WriteAt<'_>,
        work: Scratch<'_>,
        candidate: &mut Sector,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<Edge, OpenError> {
        let WriteAt {
            expected_size,
            offset,
            data,
        } = edit;
        self.edit(
            inode,
            Edit::Write {
                expected_size,
                offset,
                data,
            },
            work,
            candidate,
            hash,
        )
    }

    /// Change the same linked inode's size. Extension must not resurrect
    /// bytes from an earlier, longer incarnation of the file.
    pub fn resize(
        &mut self,
        inode: NonZeroU64,
        size: usize,
        work: Scratch<'_>,
        candidate: &mut Sector,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<leaf_wire::Edge, OpenError> {
        if size > wire::MAX_PAYLOAD {
            return Err(OpenError::ShapeChange);
        }
        self.edit(inode, Edit::Resize(size), work, candidate, hash)
    }

    #[inline(never)]
    fn edit(
        &mut self,
        inode: NonZeroU64,
        edit: Edit<'_>,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<leaf_wire::Edge, OpenError> {
        let (edge, staged) = self.stage_edit(inode, edit, &mut work, &hash)?;
        if let Some(s) = staged {
            self.finish_staged(work, candidate, s, &hash)?;
        }
        Ok(edge)
    }

    #[inline(never)]
    fn stage_edit(
        &mut self,
        inode: NonZeroU64,
        edit: Edit<'_>,
        work: &mut Scratch<'_>,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(Edge, Option<StagedNamespace>), OpenError> {
        if self.fenced || !self.port.held() {
            return Err(OpenError::NotExclusive);
        }
        let end = self.bytes - LABEL_AREA_BYTES;
        let old = inspect_namespace(
            self.bytes,
            self.request,
            work,
            |o, b| self.port.read(o, b),
            hash,
        )?;
        let View::Filesystem(fs) = old.view else {
            return Err(OpenError::Unverified);
        };
        if !old.mirrored || old.tip != self.tip || old.frontier != self.frontier {
            self.fenced = true;
            return Err(OpenError::Unverified);
        }
        let id = self.request.identity;
        let dataset = self.request.dataset;
        let [image, readback, scratch] = &mut *work.graph.sectors;
        let table = read_payload(&fs.inodes, scratch, &mut |o, b| self.port.read(o, b), hash)?;
        let (row, edge) = row_err(Tree::Inodes.rows(table))?
            .enumerate()
            .find_map(|(i, row)| {
                let (n, edge) =
                    namespace_wire::inode_row(row, dataset, fs.inodes.frame.key.version, None)
                        .ok()?;
                (n == inode).then_some((i, edge))
            })
            .ok_or(OpenError::ShapeChange)?;
        let old_len = edge.frame.payload_len as usize;
        match edit {
            Edit::Resize(size) if size == old_len => return Ok((edge, None)),
            Edit::Write {
                expected_size,
                offset,
                data,
            } if expected_size != old_len
                || offset >= wire::MAX_PAYLOAD
                || data.is_empty()
                || data.len() > wire::MAX_PAYLOAD - offset =>
            {
                return Err(OpenError::Unverified)
            }
            _ => (),
        }
        if end - self.frontier < EDIT_FRAMES * BLOCK {
            return Err(OpenError::NoSpace);
        }
        let g = self
            .tip
            .descriptor
            .generation
            .checked_add(1)
            .ok_or(OpenError::Clock)?;
        let len = table.len();
        let at = len - row_err(Tree::Inodes.rows(table))?.len() * Tree::Inodes.stride()
            + row * Tree::Inodes.stride()
            + 8;
        let [leaf, resize, ..] = &mut *work.map;
        leaf[..len].copy_from_slice(table);
        let old_payload = read_payload(&edge, scratch, &mut |o, b| self.port.read(o, b), hash)?;
        resize[..old_len].copy_from_slice(old_payload);
        let payload = DensePayload::from_verified(resize, old_len).ok_or(OpenError::Unverified)?;
        let size = match edit {
            Edit::Write { offset, data, .. } => payload.write(offset, data),
            Edit::Resize(size) => payload.resize(size),
        }
        .ok_or(OpenError::Unverified)?;
        let data = &resize[..size];
        // No subsequent work on this instance may use the previous view
        // after any write or unconfirmed receipt. Unknown is not success.
        self.fenced = true;
        let mut batch = Batch {
            port: &mut self.port,
            next: self.frontier,
            end,
            image,
            readback,
            redo: None,
        };
        let updated = batch.stage(namespace_wire::data_key(dataset, inode, g), data, hash)?;
        leaf[at..at + 64].copy_from_slice(&leaf_wire::encode_ref(&updated));
        let inodes = batch.stage(
            namespace_wire::meta_key(dataset, Tree::Inodes, g),
            &leaf[..len],
            hash,
        )?;
        let manifest = stage_namespace(&mut batch, leaf, dataset, g, fs.names, inodes, hash)?;
        let (catalog, alloc, frontier) = stage_roots(
            &mut batch,
            work.map,
            scratch,
            (
                dataset,
                super::super::root_edge(id, &old.tip, 0, super::super::ROLES[0]),
            ),
            manifest,
            id,
            g,
            end,
            false,
            hash,
        )?;
        batch.port.sync()?;
        Ok((
            updated,
            Some(StagedNamespace {
                before: old.tip,
                g,
                names: fs.names,
                inodes,
                catalog,
                alloc,
                frontier,
            }),
        ))
    }

    /// Create an empty regular file and publish its name and inode together.
    /// `max_ino` is the carrier's inclusive nameable inode limit.
    #[inline(never)]
    pub fn create(
        &mut self,
        name: &[u8],
        max_ino: u64,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<Edge, OpenError> {
        let birth = self.stage_birth(name, max_ino, &mut work, &hash)?;
        self.commit_namespace(
            work,
            candidate,
            birth.before,
            birth.g,
            Namespace {
                names: birth.names,
                inodes: birth.inodes,
            },
            birth.catalog,
            birth.alloc,
            birth.frontier,
            &hash,
        )?;
        Ok(birth.data)
    }

    // Keep staging temporaries off the live stack of the independent
    // full graph walk during confirmation (including adjacent volumes).
    #[inline(never)]
    fn stage_birth(
        &mut self,
        name: &[u8],
        max_ino: u64,
        work: &mut Scratch<'_>,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<Birth, OpenError> {
        if self.fenced || !self.port.held() {
            return Err(OpenError::NotExclusive);
        }
        namespace_wire::valid_name(name).map_err(|_| OpenError::ShapeChange)?;
        let end = self.bytes - LABEL_AREA_BYTES;
        let old = inspect_namespace(
            self.bytes,
            self.request,
            work,
            |o, b| self.port.read(o, b),
            hash,
        )?;
        let View::Filesystem(fs) = old.view else {
            return Err(OpenError::Unverified);
        };
        if !old.mirrored || old.tip != self.tip || old.frontier != self.frontier {
            self.fenced = true;
            return Err(OpenError::Unverified);
        }
        let g = old
            .tip
            .descriptor
            .generation
            .checked_add(1)
            .filter(|g| g.get() > 1 && g.get() <= max_ino)
            .ok_or(OpenError::Clock)?;
        let [image, readback, scratch] = &mut *work.graph.sectors;
        let [leaf, ino_leaf, ..] = &mut *work.map;
        let verified = read_payload(&fs.names, scratch, &mut |o, b| self.port.read(o, b), hash)?;
        leaf[..verified.len()].copy_from_slice(verified);
        let mut names = Names {
            bytes: leaf,
            count: row_err(Tree::Names.rows(verified))?.len(),
            rev: fs.names.frame.key.version,
        };
        let vacant = names.lookup(name).map_err(map_edit)?.1.is_none();
        if !vacant {
            return Err(OpenError::NameExists);
        }
        let table = read_payload(&fs.inodes, scratch, &mut |o, b| self.port.read(o, b), hash)?;
        let inodes = row_err(Tree::Inodes.rows(table))?.len();
        if !namespace_wire::birth_admitted(
            vacant,
            names.count,
            inodes,
            old.tip.descriptor.generation.get(),
            g.get(),
        ) || end - self.frontier < 6 * BLOCK
        {
            return Err(OpenError::NoSpace);
        }
        let len = table.len();
        ino_leaf[..len].copy_from_slice(table);
        let h = row_err(Tree::Inodes.header(inodes + 1))?;
        ino_leaf[..h.len()].copy_from_slice(&h);
        names.bind(name, g).map_err(map_edit)?;
        let id = self.request.identity;
        let dataset = self.request.dataset;
        self.fenced = true;
        let mut batch = Batch {
            port: &mut self.port,
            next: self.frontier,
            end,
            image,
            readback,
            redo: None,
        };
        let data = batch.stage(namespace_wire::data_key(dataset, g, g), &[], hash)?;
        // Every old inode is at most the verified old leaf's revision.
        // The birth generation is newer, so append the new row in order.
        ino_leaf[len..len + 8].copy_from_slice(&g.get().to_le_bytes());
        ino_leaf[len + 8..len + 72].copy_from_slice(&leaf_wire::encode_ref(&data));
        let inodes = batch.stage(
            namespace_wire::meta_key(dataset, Tree::Inodes, g),
            &ino_leaf[..len + 72],
            hash,
        )?;
        let names = batch.stage(
            namespace_wire::meta_key(dataset, Tree::Names, g),
            names.payload()?,
            hash,
        )?;
        let manifest = stage_namespace(&mut batch, leaf, dataset, g, names, inodes, hash)?;
        let (catalog, alloc, frontier) = stage_roots(
            &mut batch,
            work.map,
            scratch,
            (
                dataset,
                super::super::root_edge(id, &old.tip, 0, super::super::ROLES[0]),
            ),
            manifest,
            id,
            g,
            end,
            false,
            hash,
        )?;
        batch.port.sync()?;
        Ok(Birth {
            data,
            before: old.tip,
            g,
            names,
            inodes,
            catalog,
            alloc,
            frontier,
        })
    }

    /// Apply a verified change to the flat namespace. A last-link removal
    /// retires the inode from the new root, not from held descriptions.
    #[inline(never)]
    pub fn edit_directory(
        &mut self,
        edit: DirectoryEdit<'_>,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<DirectoryEffect, OpenError> {
        let (effect, staged) = self.stage_directory(edit, &mut work, &hash)?;
        if let Some(s) = staged {
            self.finish_staged(work, candidate, s, &hash)?;
        }
        Ok(effect)
    }

    fn finish_staged(
        &mut self,
        work: Scratch<'_>,
        candidate: &mut Sector,
        s: StagedNamespace,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        self.commit_namespace(
            work,
            candidate,
            s.before,
            s.g,
            Namespace {
                names: s.names,
                inodes: s.inodes,
            },
            s.catalog,
            s.alloc,
            s.frontier,
            hash,
        )
    }

    #[inline(never)]
    fn stage_directory(
        &mut self,
        edit: DirectoryEdit<'_>,
        work: &mut Scratch<'_>,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(DirectoryEffect, Option<StagedNamespace>), OpenError> {
        if self.fenced || !self.port.held() {
            return Err(OpenError::NotExclusive);
        }
        let end = self.bytes - LABEL_AREA_BYTES;
        let old = inspect_namespace(
            self.bytes,
            self.request,
            work,
            |o, b| self.port.read(o, b),
            hash,
        )?;
        let View::Filesystem(fs) = old.view else {
            return Err(OpenError::Unverified);
        };
        if !old.mirrored || old.tip != self.tip || old.frontier != self.frontier {
            self.fenced = true;
            return Err(OpenError::Unverified);
        }
        let [image, readback, scratch] = &mut *work.graph.sectors;
        let verified = read_payload(&fs.names, scratch, &mut |o, b| self.port.read(o, b), hash)?;
        let leaf = &mut work.map[0];
        leaf[..verified.len()].copy_from_slice(verified);
        let mut names = Names {
            bytes: leaf,
            count: row_err(Tree::Names.rows(verified))?.len(),
            rev: fs.names.frame.key.version,
        };
        let (effect, displaced) = match edit {
            DirectoryEdit::Rename(Rename {
                from,
                to,
                source,
                target,
                mode,
            }) => {
                if names.lookup(from).map_err(map_edit)?.1 != Some(source)
                    || names.lookup(to).map_err(map_edit)?.1 != target
                {
                    return Err(OpenError::Unverified);
                }
                let effect = namespace_wire::rename(&mut names, from, to, source, target, mode)
                    .map_err(map_edit)?;
                match effect {
                    RenameEffect::Keep => return Ok((DirectoryEffect::Rename(effect), None)),
                    RenameEffect::Move(displaced) => (DirectoryEffect::Rename(effect), displaced),
                    RenameEffect::Swap => (DirectoryEffect::Rename(effect), None),
                }
            }
            DirectoryEdit::Link { to, inode } => {
                let live = names.linked(inode).map_err(map_edit)?;
                let vacant = names.lookup(to).map_err(map_edit)?.1.is_none();
                let room = names.count < Tree::Names.limit();
                namespace_wire::link(&mut names, to, inode, live, vacant, room)
                    .map_err(map_edit)?;
                (DirectoryEffect::Link, None)
            }
            DirectoryEdit::Unlink { name, inode } => {
                if names.lookup(name).map_err(map_edit)?.1 != Some(inode) {
                    return Err(OpenError::Unverified);
                }
                let displaced =
                    namespace_wire::unlink(&mut names, name, inode).map_err(map_edit)?;
                (DirectoryEffect::Unlink, Some(displaced))
            }
        };
        let prune =
            namespace_wire::last_link(displaced, |ino| names.linked(ino)).map_err(map_edit)?;
        let frames = 4 + u64::from(prune.is_some());
        if end - self.frontier < frames * BLOCK {
            return Err(OpenError::NoSpace);
        }
        let g = old
            .tip
            .descriptor
            .generation
            .checked_add(1)
            .ok_or(OpenError::Clock)?;
        let id = self.request.identity;
        let dataset = self.request.dataset;
        self.fenced = true;
        let mut batch = Batch {
            port: &mut self.port,
            next: self.frontier,
            end,
            image,
            readback,
            redo: None,
        };
        let names = batch.stage(
            namespace_wire::meta_key(dataset, Tree::Names, g),
            names.payload()?,
            hash,
        )?;
        let inodes = if let Some(ino) = prune {
            let table = read_payload(&fs.inodes, scratch, &mut |o, b| batch.port.read(o, b), hash)?;
            let rows = row_err(Tree::Inodes.rows(table))?;
            let h = row_err(
                Tree::Inodes.header(rows.len().checked_sub(1).ok_or(GraphError::InvalidGraph)?),
            )?;
            leaf[..h.len()].copy_from_slice(&h);
            let mut used = h.len();
            for row in rows {
                if leaf_wire::u64_at(row, 0) != ino.get() {
                    leaf[used..used + row.len()].copy_from_slice(row);
                    used += row.len();
                }
            }
            if used + Tree::Inodes.stride() != table.len() {
                return Err(OpenError::Unverified);
            }
            batch.stage(
                namespace_wire::meta_key(dataset, Tree::Inodes, g),
                &leaf[..used],
                hash,
            )?
        } else {
            fs.inodes
        };
        let manifest = stage_namespace(&mut batch, leaf, dataset, g, names, inodes, hash)?;
        let (catalog, alloc, frontier) = stage_roots(
            &mut batch,
            work.map,
            scratch,
            (
                dataset,
                super::super::root_edge(id, &old.tip, 0, super::super::ROLES[0]),
            ),
            manifest,
            id,
            g,
            end,
            false,
            hash,
        )?;
        batch.port.sync()?;
        Ok((
            effect,
            Some(StagedNamespace {
                before: old.tip,
                g,
                names,
                inodes,
                catalog,
                alloc,
                frontier,
            }),
        ))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn commit_namespace(
        &mut self,
        mut work: Scratch<'_>,
        candidate: &mut Sector,
        before: Record,
        g: NonZeroU64,
        expected: Namespace,
        catalog: Edge,
        alloc: Edge,
        frontier: u64,
        hash: &impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<(), OpenError> {
        let id = self.request.identity;
        let end = self.bytes - LABEL_AREA_BYTES;
        let descriptor = root_wire::Descriptor {
            generation: g,
            parent: before.digest,
            refs: [
                reference(
                    catalog,
                    NonZeroU64::new(catalog.frame.key.version).ok_or(OpenError::Unverified)?,
                ),
                reference(alloc, g),
                self.tip.descriptor.refs[2],
            ],
        };
        root_wire::encode_into(id, descriptor, candidate, hash);
        let digest = candidate[root_wire::CHECKSUM..].try_into().unwrap();
        let request = Request {
            root_digest: digest,
            ..self.request
        };
        let primary = root_wire::slot_offset(g.get());
        let exact = |view: &Inspection| {
            view.mirrored
                && view.tip.descriptor == descriptor
                && view.preceding == Some(before)
                && view.frontier == frontier
                && matches!(view.view, View::Filesystem(v) if v.names == expected.names && v.inodes == expected.inodes)
        };
        let predicted = inspect_namespace(
            self.bytes,
            request,
            &mut work,
            |o, out| {
                if o == primary || o == end + primary {
                    out.copy_from_slice(candidate);
                    Ok(())
                } else {
                    self.port.read(o, out)
                }
            },
            hash,
        )?;
        if !exact(&predicted) {
            return Err(OpenError::Unverified);
        }
        confirm(
            &mut self.port,
            end,
            primary,
            candidate,
            &mut work.graph.sectors[0],
        )?;
        let after = inspect_namespace(
            self.bytes,
            request,
            &mut work,
            |o, b| self.port.read(o, b),
            hash,
        )
        .map_err(|_| OpenError::Unverified)?;
        if !exact(&after) {
            return Err(OpenError::Unverified);
        }
        self.request = request;
        self.tip = after.tip;
        self.frontier = frontier;
        self.fenced = false;
        Ok(())
    }
}

fn stage_namespace(
    batch: &mut Batch<'_, impl ExclusiveMember>,
    leaf: &mut Sector,
    dataset: wire::DatasetId,
    g: NonZeroU64,
    names: Edge,
    inodes: Edge,
    hash: &impl Fn(&[u8]) -> [u8; 32],
) -> Result<Edge, GraphError> {
    let header = row_err(Tree::FsRoot.header(1))?;
    let h = header.len();
    leaf[..h].copy_from_slice(&header);
    leaf[h..h + 64].copy_from_slice(&leaf_wire::encode_ref(&names));
    leaf[h + 64..h + 128].copy_from_slice(&leaf_wire::encode_ref(&inodes));
    batch.stage(
        namespace_wire::meta_key(dataset, Tree::FsRoot, g),
        &leaf[..h + 128],
        hash,
    )
}
