// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded native edits through the same retained-graph and receipt code as
//! the native volume path. Linux callbacks own the live namespace cache.
use super::{super::namespace_wire, *};

// Data, inode table, manifest, pool catalog, allocator. Unlike a voter,
// this edit leaves the unbound Pool lifecycle leaf unchanged.
const EDIT_FRAMES: u64 = 5;

enum Edit<'a> {
    Overwrite(&'a [u8]),
    Resize(usize),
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
        if !matches!(before.view, View::Filesystem(_)) {
            return Err(GraphError::MissingFilesystem.into());
        }
        let end = bytes - LABEL_AREA_BYTES;
        let mirrored = before.mirrored;
        let room = end - before.frontier >= EDIT_FRAMES * BLOCK;
        if !room {
            return Err(OpenError::NoSpace);
        }
        let mut zero_suffix = true;
        for at in (before.frontier..end).step_by(BLOCK as usize) {
            let buf = &mut work.graph.sectors[0];
            port.read(at, buf)?;
            if buf.iter().any(|b| *b != 0) {
                zero_suffix = false;
                break;
            }
        }
        if !include!("native_clean_takeover.inc") {
            return Err(OpenError::NotClean);
        }
        Ok(Self {
            port,
            request,
            bytes,
            tip: before.tip,
            frontier: before.frontier,
            fenced: false,
        })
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

    /// Replace the bytes of a linked regular file, keeping its inode and all
    /// name aliases. The caller supplies the bounded write result; this path
    /// reauthenticates the old edge and prohibits length changes for now.
    pub fn overwrite(
        &mut self,
        inode: NonZeroU64,
        data: &[u8],
        work: Scratch<'_>,
        candidate: &mut Sector,
        hash: impl Fn(&[u8]) -> [u8; 32],
    ) -> Result<leaf_wire::Edge, OpenError> {
        self.edit(inode, Edit::Overwrite(data), work, candidate, hash)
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
        if self.fenced || !self.port.held() {
            return Err(OpenError::NotExclusive);
        }
        let end = self.bytes - LABEL_AREA_BYTES;
        let old = inspect_namespace(
            self.bytes,
            self.request,
            &mut work,
            |o, b| self.port.read(o, b),
            &hash,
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
        let table = read_payload(&fs.inodes, scratch, &mut |o, b| self.port.read(o, b), &hash)?;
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
            Edit::Overwrite(data) if old_len != data.len() => return Err(OpenError::ShapeChange),
            Edit::Resize(size) if size == old_len => return Ok(edge),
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
        let data = match edit {
            Edit::Overwrite(data) => data,
            Edit::Resize(size) => {
                let old = read_payload(&edge, scratch, &mut |o, b| self.port.read(o, b), &hash)?;
                let prefix = include!("native_resize_prefix.inc");
                resize[..prefix].copy_from_slice(&old[..prefix]);
                resize[prefix..size].fill(0);
                &resize[..size]
            }
        };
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
        let updated = batch.stage(namespace_wire::data_key(dataset, inode, g), data, &hash)?;
        leaf[at..at + 64].copy_from_slice(&leaf_wire::encode_ref(&updated));
        let inodes = batch.stage(
            namespace_wire::meta_key(dataset, Tree::Inodes, g),
            &leaf[..len],
            &hash,
        )?;
        let header = row_err(Tree::FsRoot.header(1))?;
        let h = header.len();
        leaf[..h].copy_from_slice(&header);
        leaf[h..h + 64].copy_from_slice(&leaf_wire::encode_ref(&fs.names));
        leaf[h + 64..h + 128].copy_from_slice(&leaf_wire::encode_ref(&inodes));
        let manifest = batch.stage(
            namespace_wire::meta_key(dataset, Tree::FsRoot, g),
            &leaf[..h + 128],
            &hash,
        )?;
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
            &hash,
        )?;
        batch.port.sync()?;
        let descriptor = root_wire::Descriptor {
            generation: g,
            parent: self.tip.digest,
            refs: [
                reference(catalog, g),
                reference(alloc, g),
                self.tip.descriptor.refs[2],
            ],
        };
        root_wire::encode_into(id, descriptor, candidate, &hash);
        let digest = candidate[root_wire::CHECKSUM..].try_into().unwrap();
        let request = Request {
            root_digest: digest,
            ..self.request
        };
        let primary = root_wire::slot_offset(g.get());
        let exact = |view: &Inspection| {
            view.mirrored
                && view.tip.descriptor == descriptor
                && view.preceding == Some(old.tip)
                && view.frontier == frontier
                && matches!(view.view, View::Filesystem(v) if v.names == fs.names && v.inodes == inodes)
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
            &hash,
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
            &hash,
        )
        .map_err(|_| OpenError::Unverified)?;
        if !exact(&after) {
            return Err(OpenError::Unverified);
        }
        self.request = request;
        self.tip = after.tip;
        self.frontier = frontier;
        self.fenced = false;
        Ok(updated)
    }
}
