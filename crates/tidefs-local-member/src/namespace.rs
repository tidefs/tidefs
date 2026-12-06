// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded single-directory filesystem. Names and file identities live in
//! separate leaves, so replacement does not retarget an open description.
use super::*;
use std::sync::{Arc, Weak};
#[path = "attachment.rs"]
mod attachment;
pub use attachment::AttachedNamespace;
#[path = "directory_observation.rs"]
mod directory_observation;
#[path = "exchange.rs"]
mod exchange;
#[path = "file_birth.rs"]
mod file_birth;
#[path = "file_data.rs"]
mod file_data;
use file_data::{FileData, FileEdit};
#[path = "file_edit_receipt.rs"]
mod file_edit_receipt;
#[path = "file_edit_scope.rs"]
mod file_edit_scope;
#[path = "hard_link.rs"]
mod hard_link;
#[path = "held_file_edit.rs"]
mod held_file_edit;
#[path = "move_receipt.rs"]
mod move_receipt;
#[path = "name_publication.rs"]
mod name_publication;
#[path = "namespace_barrier.rs"]
mod namespace_barrier;
#[path = "pin_observation.rs"]
mod pin_observation;
#[path = "rename_keep.rs"]
mod rename_keep;
#[path = "rename_refusal.rs"]
mod rename_refusal;
#[path = "unlink.rs"]
mod unlink;
// The pure selector comes from the Rocq rename model; see proofs/local-namespace.
enum Action {
    Missing,
    Exists,
    Keep,
    Move,
    Swap,
}
fn rename_action(
    mode: crate::RenameMode,
    source: NonZeroU64,
    target: Option<NonZeroU64>,
) -> Action {
    use crate::RenameMode;
    include!("rename_policy.inc")
}
type Names = BTreeMap<Vec<u8>, NonZeroU64>;
enum RenameEffect {
    Keep,
    Publish(Option<NonZeroU64>),
}
// Only the private directory clone is mutable here. The emitted edit program
// returns a last-link candidate, never permission to erase a still-linked inode.
fn stage_rename(
    names: &mut Names,
    from: &[u8],
    to: &[u8],
    source: NonZeroU64,
    mode: crate::RenameMode,
) -> Result<RenameEffect, Error> {
    let target = names.get(to).copied();
    include!("rename_edits.inc")
}
type Inodes = BTreeMap<NonZeroU64, FileData>;
// Restricted to the private filesystem clone: a name edit must never retarget
// a live open handle. A true result requires a replacement inode-table frame.
fn prune_last_link(names: &Names, inodes: &mut Inodes, candidate: Option<NonZeroU64>) -> bool {
    include!("last_link.inc")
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
    fn lookup(&self, name: &[u8]) -> Result<(NonZeroU64, &FileData), Error> {
        valid_name(name)?;
        let n = *self.names.get(name).ok_or(Error::NameNotFound)?;
        Ok((n, self.inodes.get(&n).ok_or(Error::InvalidNamespace)?))
    }
}
fn fs(c: &Catalog, id: DatasetId) -> Result<&Filesystem, Error> {
    match c.get(&id.0) {
        Some(Dataset::Filesystem(s)) => Ok(s),
        _ => Err(Error::FilesystemNotFound),
    }
}
#[path = "directory_names.rs"]
mod directory_names;
use directory_names::{encode_names, valid_name};
#[path = "namespace_path.rs"]
mod path;
pub(super) use path::meta_key;
use path::table_refs;
fn encode_linked_inodes(
    member: MemberIdentity,
    id: DatasetId,
    parent: NonZeroU64,
    names: &Names,
    inodes: &Inodes,
) -> Result<Vec<u8>, Error> {
    include!("linked_inode_write.inc")
}
// Only for constructing invalid on-media tables in recovery tests.
#[cfg(test)]
fn encode_inodes(inodes: &Inodes) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for (ino, p) in inodes {
        rows.extend_from_slice(&ino.get().to_le_bytes());
        push_ref(&mut rows, &p.root);
    }
    Tree::Inodes.encode(&rows)
}
impl Walk<'_> {
    pub(super) fn filesystem(
        &mut self,
        id: DatasetId,
        manifest: FramePlacement,
    ) -> Result<Filesystem, Error> {
        include!("filesystem_walk.inc")
    }
    fn inode_rows(
        &mut self,
        id: DatasetId,
        table: FramePlacement,
        bytes: &[u8],
        linked: BTreeSet<NonZeroU64>,
    ) -> Result<Inodes, Error> {
        include!("linked_inode_scan.inc")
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
impl FileHandle {
    fn check_scope(&self, id: DatasetId, n: NonZeroU64) -> Result<(), Error> {
        if include!("handle_scope.inc") {
            Ok(())
        } else {
            Err(Error::InvalidNamespace)
        }
    }
}
// A seal is issued only from the confirmed last-link callback. Store it in
// the serial's entry so close and sweep retire both pieces together.
struct OpenPin {
    file: FileData,
    seal: Option<(RootStamp, FramePlacement)>,
}
impl OpenPin {
    fn check(&self, linked: bool, head: RootStamp) -> Result<(), Error> {
        include!("detached_gate.inc")
    }
}
#[derive(Default)]
pub(super) struct OpenFiles {
    session: Arc<()>,
    last: u64,
    pins: BTreeMap<u64, OpenPin>,
}
// A plan is consumed at most once; a failed create may drop it without
// charging a serial. Plan and installation run under exclusive pool access.
struct PlannedSerial(u64);
impl OpenFiles {
    const LIMIT: usize = 128;
    fn next_serial(&self, count: usize) -> Result<PlannedSerial, Error> {
        include!("handle_serial.inc")
            .map(PlannedSerial)
            .ok_or(Error::ProfileLimit)
    }
    fn open(
        &mut self,
        dataset: DatasetId,
        inode: NonZeroU64,
        file: FileData,
    ) -> Result<FileHandle, Error> {
        let serial = self.next_serial(self.pins.len())?;
        Ok(self.pin(serial, dataset, inode, file))
    }
    fn pin(
        &mut self,
        PlannedSerial(serial): PlannedSerial,
        dataset: DatasetId,
        inode: NonZeroU64,
        p: FileData,
    ) -> FileHandle {
        self.last = serial;
        self.pins.insert(
            serial,
            OpenPin {
                file: p,
                seal: None,
            },
        );
        FileHandle {
            dataset,
            inode,
            serial,
            session: Arc::downgrade(&self.session),
        }
    }
    fn refresh(
        &mut self,
        publication: Result<RootStamp, Error>,
        old_root: FramePlacement,
        fresh: FileData,
    ) -> Result<RootStamp, Error> {
        include!("pin_refresh.inc")
    }
    fn same_session(&self, h: &FileHandle) -> bool {
        Weak::ptr_eq(&h.session, &Arc::downgrade(&self.session))
    }
    fn entry(&self, h: &FileHandle) -> Result<&OpenPin, Error> {
        include!("handle_inspect.inc").ok_or(Error::StaleHandle)
    }
    fn placement(&self, h: &FileHandle) -> Result<&FileData, Error> {
        Ok(&self.entry(h)?.file)
    }
    fn seal_removed(&mut self, stamp: RootStamp, cut: Option<FramePlacement>) {
        include!("detached_install.inc")
    }
    fn unpin(&mut self, h: &FileHandle) -> Result<(), Error> {
        include!("handle_close.inc")
            .map(|_| ())
            .ok_or(Error::StaleHandle)
    }
}
/// A recovered read-only filesystem, with the shared member lock held for the
/// entire attachment. Reads always use the authenticated placement, never a path.
pub struct ReadOnlyNamespace {
    dataset: DatasetId,
    reader: MemberReader,
    fs: Filesystem,
    stamp: RootStamp,
    catalog_root: FramePlacement,
}
impl ReadOnlyNamespace {
    pub fn open(
        path: &Path,
        identity: MemberIdentity,
        dataset: DatasetId,
        minimum: u64,
    ) -> Result<Self, Error> {
        let reader = MemberReader::open(path, identity)?;
        let mut recovered = reader.recover_pool(minimum)?;
        let Some(Dataset::Filesystem(fs)) = recovered.catalog.remove(&dataset.0) else {
            return Err(Error::FilesystemNotFound);
        };
        let root = recovered.root;
        Ok(Self {
            reader,
            fs,
            stamp: root.stamp,
            catalog_root: root.roots.catalog,
            dataset,
        })
    }
    pub fn stamp(&self) -> RootStamp {
        self.stamp
    }
    /// A complete listing verified against the root selected by `open`.
    pub fn entries(&self) -> Result<Vec<(Vec<u8>, NonZeroU64)>, Error> {
        Ok(directory_observation::snapshot(self)?.into_iter().collect())
    }
    pub fn lookup(&self, name: &[u8]) -> Result<NonZeroU64, Error> {
        valid_name(name)?;
        directory_observation::snapshot(self)?
            .get(name)
            .copied()
            .ok_or(Error::NameNotFound)
    }
    /// Logical bytes, live name count, and reachable file-owned frame bytes.
    pub fn file_info(&self, n: NonZeroU64) -> Result<(u32, u32, u64), Error> {
        let (p, links) = directory_observation::inode(self, n)?;
        p.verify_map(&self.reader, self.dataset, n)?;
        Ok((p.len() as u32, links, p.allocated_bytes()))
    }
    pub fn read_at(&self, n: NonZeroU64, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        let (p, _) = directory_observation::inode(self, n)?;
        p.read(&self.reader, self.dataset, n, offset, size)
    }
}
impl PoolView<'_> {
    pub fn read_named_file(&self, id: DatasetId, name: &[u8]) -> Result<Vec<u8>, Error> {
        let (n, p) = fs(&self.catalog, id)?.lookup(name)?;
        p.read(self.reader, id, n, 0, u32::MAX)
    }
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
    fn stage_manifest(
        &mut self,
        id: DatasetId,
        generation: NonZeroU64,
        dir: FramePlacement,
        table: FramePlacement,
    ) -> Result<FramePlacement, Error> {
        let member = self.member.member.identity;
        let layout = self.member.member.layout;
        let next = self.member.next;
        let bytes = include!("manifest_append.inc")?;
        self.stage_fs(id, generation, Tree::FsRoot, &bytes)
    }
    #[cfg(test)]
    fn finish_fs(
        &mut self,
        id: DatasetId,
        s: Filesystem,
        g: NonZeroU64,
    ) -> Result<RootStamp, Error> {
        self.finish_fs_using(id, s, g, FreshMember::publish_root)
    }
    fn finish_fs_using(
        &mut self,
        id: DatasetId,
        mut s: Filesystem,
        g: NonZeroU64,
        publish: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        s.manifest = self.stage_manifest(id, g, s.dir, s.table)?;
        let mut catalog = self.catalog.clone();
        catalog.insert(id.0, Dataset::Filesystem(s));
        self.commit_using(catalog, g, None, FreshMember::persist_frame, publish)
    }
    pub fn create_filesystem(&mut self, id: DatasetId) -> Result<RootStamp, Error> {
        let g = self.revision()?;
        DatasetSpec::Filesystem.admit(&self.catalog, self.member.member.identity.pool, id)?;
        self.reserve(DatasetSpec::Filesystem.creation_frames())?;
        let dir = self.stage_fs(id, g, Tree::Names, &Tree::Names.encode(&[])?)?;
        let table = self.stage_fs(id, g, Tree::Inodes, &Tree::Inodes.encode(&[])?)?;
        let manifest = self.stage_manifest(id, g, dir, table)?;
        let mut catalog = self.catalog.clone();
        catalog.insert(
            id.0,
            Dataset::Filesystem(Filesystem {
                manifest,
                dir,
                table,
                names: Names::new(),
                inodes: Inodes::new(),
            }),
        );
        self.commit(catalog, g)
    }
    /// Create a regular file. Names are raw bytes, not UTF-8 paths. One birth per transaction.
    pub fn create_file(
        &mut self,
        id: DatasetId,
        name: &[u8],
        bytes: &[u8],
    ) -> Result<RootStamp, Error> {
        self.insert_file(id, name, bytes, |_, _| Ok(()))
            .map(|(stamp, _, ())| stamp)
    }
    // Direct and attached creation use the same verified name decision. A session
    // may plan a handle here but must not change its pin tables until publication.
    fn insert_file<P>(
        &mut self,
        id: DatasetId,
        name: &[u8],
        bytes: &[u8],
        plan: impl FnOnce(&OpenFiles, &Names) -> Result<P, Error>,
    ) -> Result<(RootStamp, FileData, P), Error> {
        let g = self.revision()?;
        valid_name(name)?;
        fs(&self.catalog, id)?; // An unknown dataset is a caller error, not a damaged held filesystem.
        let names = directory_observation::read(self, id)?;
        file_birth::admit(&names, name)?;
        // Refusing a full table is normal. An inconsistent attachment index is not.
        let resources = plan(&self.handles, &names).inspect_err(|e| {
            if matches!(e, Error::InvalidNamespace) {
                self.member.fenced = true;
            }
        })?;
        let s = fs(&self.catalog, id)?.clone();
        let p = self.stage_file_data(id, g, g, None, FileEdit::write(bytes.len(), 0, bytes))?;
        let (stamp, file) =
            self.finish_birth(id, name, bytes, g, p, s, FreshMember::publish_root)?;
        Ok((stamp, file, resources))
    }
    fn finish_birth(
        &mut self,
        id: DatasetId,
        name: &[u8],
        bytes: &[u8],
        g: NonZeroU64,
        p: FileData,
        mut s: Filesystem,
        publish: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<(RootStamp, FileData), Error> {
        s.names.insert(name.to_vec(), g);
        s.inodes.insert(g, p.clone());
        let stamp = include!("birth_publication.inc")?;
        Ok((stamp, p))
    }
    /// Replace the bytes of a linked regular file, retaining its object identity.
    pub fn set_file_contents(
        &mut self,
        id: DatasetId,
        name: &[u8],
        bytes: &[u8],
    ) -> Result<RootStamp, Error> {
        let n = directory_observation::with_named_file(self, id, name, |_, n, _| Ok(n))?;
        self.edit_inode(id, n, FileEdit::write(bytes.len(), 0, bytes))
    }
    fn edit_inode(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        edit: FileEdit<'_>,
    ) -> Result<RootStamp, Error> {
        self.edit_inode_using(id, n, edit, FreshMember::publish_root)
    }
    fn edit_inode_using(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        edit: FileEdit<'_>,
        publish: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let g = self.revision()?;
        let old = fs(&self.catalog, id)?
            .inodes
            .get(&n)
            .ok_or(Error::DetachedWrite)?
            .clone();
        let p = self.stage_file_data(id, n, g, Some(&old), edit)?;
        self.finish_edit(id, n, g, p, edit, publish)
    }
    fn finish_edit(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        g: NonZeroU64,
        p: FileData,
        edit: FileEdit<'_>,
        publish: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let mut s = fs(&self.catalog, id)?.clone();
        let old = s.inodes.get(&n).ok_or(Error::DetachedWrite)?.clone();
        s.inodes.insert(n, p.clone());
        let publication: Result<RootStamp, Error> = include!("edit_publication.inc");
        self.handles.refresh(publication, old.root, p)
    }
    pub fn rename_file(
        &mut self,
        id: DatasetId,
        from: &[u8],
        to: &[u8],
    ) -> Result<RootStamp, Error> {
        self.rename_with(id, from, to, crate::RenameMode::Replace)
    }
    fn rename_with(
        &mut self,
        id: DatasetId,
        from: &[u8],
        to: &[u8],
        mode: crate::RenameMode,
    ) -> Result<RootStamp, Error> {
        self.member.require_writer()?;
        let before = fs(&self.catalog, id)?;
        use rename_refusal::Reason;
        let mut deny = |why| rename_refusal::check(&mut self.member, id, [from, to], mode, why);
        let (source, cached) = match before.lookup(from) {
            Err(Error::NameNotFound) => return deny(Reason::NoSource),
            other => other?,
        };
        valid_name(to)?;
        let mut s = before.clone();
        let effect = match stage_rename(&mut s.names, from, to, source, mode) {
            Err(Error::NameExists) => {
                let target = before
                    .names
                    .get(to)
                    .copied()
                    .ok_or(Error::InvalidNamespace)?;
                return deny(Reason::Occupied(source, target));
            }
            Err(Error::NameNotFound) => return deny(Reason::NoTarget(source)),
            other => other?,
        };
        include!("rename_generation.inc")
    }
    fn finish_move(
        &mut self,
        id: DatasetId,
        s: Filesystem,
        g: NonZeroU64,
        request: ([&[u8]; 2], crate::RenameMode, Option<NonZeroU64>),
        labels: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let (names, mode, displaced) = request;
        let before = fs(&self.catalog, id)?;
        let identity = |name: &[u8]| before.lookup(name).map(|(n, f)| (n, f.clone()));
        let source = identity(names[0])?;
        let victim = match identity(names[1]) {
            Ok(v) => Some(v),
            Err(Error::NameNotFound) => None,
            Err(e) => return Err(e),
        };
        let request = move_receipt::Move {
            id,
            names,
            mode,
            source,
            victim,
        };
        let mut cut = None;
        let stamp = self.publish_names(id, s, g, displaced, |w, r| {
            request.publish(w, r, &mut cut, labels)
        })?;
        self.handles.seal_removed(stamp, cut);
        Ok(stamp)
    }
    fn finish_exchange(
        &mut self,
        id: DatasetId,
        s: Filesystem,
        g: NonZeroU64,
        names: [&[u8]; 2],
        labels: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let before = fs(&self.catalog, id)?;
        let identity = |name: &[u8]| before.lookup(name).map(|(n, f)| (n, f.clone()));
        let request = exchange::Exchange {
            id,
            names,
            files: [identity(names[0])?, identity(names[1])?],
        };
        self.publish_names(id, s, g, None, |writer, roots| {
            request.publish(writer, roots, labels)
        })
    }
    fn link_inode(
        &mut self,
        id: DatasetId,
        n: NonZeroU64,
        name: &[u8],
    ) -> Result<RootStamp, Error> {
        let g = self.revision()?;
        valid_name(name)?;
        hard_link::admit(self, id, n, name)?;
        let mut s = fs(&self.catalog, id)?.clone();
        s.names.insert(name.to_vec(), n);
        self.finish_link(id, s, g, n, name, FreshMember::publish_root)
    }
    fn finish_link(
        &mut self,
        id: DatasetId,
        mut s: Filesystem,
        g: NonZeroU64,
        n: NonZeroU64,
        name: &[u8],
        publish: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let file = fs(&self.catalog, id)?
            .inodes
            .get(&n)
            .ok_or(Error::NameNotFound)?
            .clone();
        let link = hard_link::Link {
            id,
            inode: n,
            name,
            file: &file,
        };
        self.reserve(4)?;
        s.dir = self.stage_fs(id, g, Tree::Names, &encode_names(&s.names, g)?)?;
        self.finish_fs_using(id, s, g, |writer, roots| {
            link.publish(writer, roots, publish)
        })
    }
    fn unlink_file(&mut self, id: DatasetId, name: &[u8]) -> Result<RootStamp, Error> {
        let g = self.revision()?;
        let old = unlink::admit(self, id, name)?;
        let mut s = fs(&self.catalog, id)?.clone();
        s.names.remove(name);
        self.finish_unlink(id, s, g, old, name, FreshMember::publish_root)
    }
    fn finish_unlink(
        &mut self,
        id: DatasetId,
        s: Filesystem,
        g: NonZeroU64,
        n: NonZeroU64,
        name: &[u8],
        labels: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let file = fs(&self.catalog, id)?
            .inodes
            .get(&n)
            .ok_or(Error::NameNotFound)?
            .clone();
        let removal = unlink::Removal {
            id,
            inode: n,
            name,
            file: &file,
        };
        let mut cut = None;
        let stamp = self.publish_names(id, s, g, Some(n), |w, r| {
            removal.publish(w, r, &mut cut, labels)
        })?;
        self.handles.seal_removed(stamp, cut);
        Ok(stamp)
    }
    fn publish_names(
        &mut self,
        id: DatasetId,
        mut s: Filesystem,
        g: NonZeroU64,
        displaced: Option<NonZeroU64>,
        publish: impl FnOnce(&mut FreshMember, RootSet) -> Result<RootStamp, Error>,
    ) -> Result<RootStamp, Error> {
        let table_changed = prune_last_link(&s.names, &mut s.inodes, displaced);
        self.reserve(if table_changed { 5 } else { 4 })?;
        s.dir = self.stage_fs(id, g, Tree::Names, &encode_names(&s.names, g)?)?;
        if table_changed {
            s.table = self.stage_fs(
                id,
                g,
                Tree::Inodes,
                &encode_linked_inodes(self.member.member.identity, id, g, &s.names, &s.inodes)?,
            )?;
        }
        self.finish_fs_using(id, s, g, publish)
    }
    pub fn open_file(&mut self, id: DatasetId, name: &[u8]) -> Result<FileHandle, Error> {
        let (n, file) = directory_observation::with_named_file(self, id, name, |_, n, file| {
            Ok((n, file.clone()))
        })?;
        self.handles.open(id, n, file)
    }
    pub fn read_handle(&mut self, h: &FileHandle) -> Result<Vec<u8>, Error> {
        self.member.require_writer()?;
        pin_observation::observe(self, h.dataset, h.inode, h, |reader, file, _| {
            file.read(reader, h.dataset, h.inode, 0, u32::MAX)
        })
    }
    pub fn close_file(&mut self, h: FileHandle) -> Result<(), Error> {
        self.member.require_writer()?;
        self.handles.unpin(&h)
    }
    pub fn sync_file(&mut self, h: &FileHandle) -> Result<RootStamp, Error> {
        self.member.require_writer()?;
        let p = self.handles.entry(h)?;
        namespace_barrier::sync(
            &mut self.member,
            h.dataset,
            Some((h.inode, p)),
            std::fs::File::sync_all,
        )
    }
    pub fn sync_directory(&mut self, id: DatasetId) -> Result<RootStamp, Error> {
        self.member.require_writer()?;
        fs(&self.catalog, id)?;
        namespace_barrier::sync(&mut self.member, id, None, std::fs::File::sync_all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_cannot_report_absence_from_an_unreadable_directory() {
        use std::os::unix::fs::FileExt;
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
        p.create_filesystem(id).unwrap();
        p.create_file(id, b"keep", b"original bytes").unwrap();
        assert!(matches!(
            p.set_file_contents(id, b"missing", b"new"),
            Err(Error::NameNotFound)
        ));
        let tip = p.set_file_contents(id, b"keep", b"short").unwrap();
        let at =
            fs(&p.catalog, id).unwrap().dir.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
        let raw = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut byte = [0];
        raw.read_exact_at(&mut byte, at).unwrap();
        raw.write_all_at(&[byte[0] ^ 1], at).unwrap();
        let damaged = std::fs::read(&path).unwrap();
        let result = p.set_file_contents(id, b"missing", b"new");
        assert!(
            matches!(
                result,
                Err(Error::Frame(
                    tidefs_canonical_frame::FrameError::DigestMismatch
                ))
            ),
            "{result:?}"
        );
        assert!(std::fs::read(&path).unwrap() == damaged);
        raw.write_all_at(&byte, at).unwrap();
        assert!(matches!(
            p.set_file_contents(id, b"missing", b"new"),
            Err(Error::WriterFenced)
        ));
        drop(p);
        let reader = MemberReader::open(&path, owner).unwrap();
        let view = reader.recover_pool(tip.generation.get()).unwrap();
        assert_eq!(view.stamp(), tip);
        assert_eq!(view.read_named_file(id, b"keep").unwrap(), b"short");
    }
    #[test]
    fn open_requires_a_verified_binding_before_issuing_a_serial() {
        use std::os::unix::fs::FileExt;
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for (i, request) in [b"present".as_slice(), b"missing"].into_iter().enumerate() {
            let path = t.path().join(i.to_string());
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"present", b"bytes").unwrap();
            assert!(matches!(
                p.open_file(id, b"missing"),
                Err(Error::NameNotFound)
            ));
            let h = p.open_file(id, b"present").unwrap();
            assert_eq!(h.serial, 1);
            p.close_file(h).unwrap();
            let at = fs(&p.catalog, id).unwrap().table.offset
                + tidefs_canonical_frame::HEADER_BYTES as u64;
            let raw = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let mut byte = [0];
            raw.read_exact_at(&mut byte, at).unwrap();
            raw.write_all_at(&[byte[0] ^ 1], at).unwrap();
            let result = p.open_file(id, request);
            assert!(
                matches!(
                    result,
                    Err(Error::Frame(
                        tidefs_canonical_frame::FrameError::DigestMismatch
                    ))
                ),
                "{result:?}"
            );
            assert_eq!(p.handles.last, 1);
            assert!(p.handles.pins.is_empty());
            raw.write_all_at(&byte, at).unwrap();
            assert!(matches!(
                p.open_file(id, b"present"),
                Err(Error::WriterFenced)
            ));
        }
    }
    #[test]
    fn rename_refusals_do_not_certify_stale_names_or_the_wrong_occupied_inode() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let base = t.path().join("base");
        let mut p = LocalPool::create_new(&base, owner, 2 * LABEL_AREA_BYTES + BLOCK * 64).unwrap();
        p.create_filesystem(id).unwrap();
        p.create_file(id, b"a", b"A").unwrap();
        let b = p.create_file(id, b"b", b"B").unwrap().generation;
        let stamp = p.create_file(id, b"c", b"C").unwrap();
        drop(p);
        for fault in [
            "source missing",
            "target missing",
            "target occupied",
            "occupied by another inode",
            "wrong source inode",
        ] {
            let path = t.path().join(fault);
            std::fs::copy(&base, &path).unwrap();
            let mut p = LocalPool::import(&path, owner, stamp.generation.get()).unwrap();
            // A writable import publishes its own takeover. Measure only the refusals.
            let held = p.sync_directory(id).unwrap();
            let before = std::fs::read(&path).unwrap();
            let cursor = p.member.next;
            assert!(matches!(
                p.rename_with(id, b"absent", b"b", crate::RenameMode::Replace),
                Err(Error::NameNotFound)
            ));
            assert!(matches!(
                p.rename_with(id, b"a", b"absent", crate::RenameMode::Exchange),
                Err(Error::NameNotFound)
            ));
            assert!(matches!(
                p.rename_with(id, b"a", b"b", crate::RenameMode::NoReplace),
                Err(Error::NameExists)
            ));
            assert_eq!(p.sync_directory(id).unwrap(), held);
            let Dataset::Filesystem(s) = p.catalog.get_mut(&id.0).unwrap() else {
                unreachable!()
            };
            let (to, mode) = match fault {
                "source missing" => {
                    s.names.remove(b"a".as_slice());
                    (b"b".as_slice(), crate::RenameMode::Replace)
                }
                "target missing" => {
                    s.names.remove(b"b".as_slice());
                    (b"b".as_slice(), crate::RenameMode::Exchange)
                }
                "target occupied" => {
                    s.names.insert(b"absent".to_vec(), b);
                    (b"absent".as_slice(), crate::RenameMode::NoReplace)
                }
                "occupied by another inode" => {
                    s.names.insert(b"b".to_vec(), stamp.generation);
                    (b"b".as_slice(), crate::RenameMode::NoReplace)
                }
                _ => {
                    s.names.insert(b"a".to_vec(), b);
                    (b"absent".as_slice(), crate::RenameMode::Exchange)
                }
            };
            let r = p.rename_with(id, b"a", to, mode);
            assert!(
                matches!(r, Err(Error::InvalidNamespace)),
                "unverified rename refusal for {fault}: {r:?}"
            );
            assert!(matches!(p.sync_directory(id), Err(Error::WriterFenced)));
            assert_eq!(p.member.next, cursor);
            drop(p);
            assert!(std::fs::read(&path).unwrap() == before);
            let m = MemberReader::open(&path, owner).unwrap();
            assert_eq!(m.recover_pool(held.generation.get()).unwrap().stamp(), held);
        }
    }

    #[test]
    fn link_refusals_validate_the_inode_table_but_do_not_read_unneeded_payload() {
        use std::os::unix::fs::FileExt;
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p =
            LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 160 * BLOCK).unwrap();
        p.create_filesystem(id).unwrap();
        p.create_file(id, b"source", b"original bytes").unwrap();
        let n = fs(&p.catalog, id).unwrap().lookup(b"source").unwrap().0;
        for k in 1..Tree::Names.limit() {
            p.link_inode(id, n, format!("alias-{k}").as_bytes())
                .unwrap();
        }
        let tip = p.sync_directory(id).unwrap();
        let s = fs(&p.catalog, id).unwrap();
        let file = s.lookup(b"source").unwrap().1.root.offset;
        let table = s.table.offset;
        let raw = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        for off in [file, table] {
            let at = off + tidefs_canonical_frame::HEADER_BYTES as u64;
            let mut byte = [0];
            raw.read_exact_at(&mut byte, at).unwrap();
            raw.write_all_at(&[byte[0] ^ 1], at).unwrap();
            let before = std::fs::read(&path).unwrap();
            let collision = p.link_inode(id, n, b"alias-1");
            if off == file {
                assert!(matches!(collision, Err(Error::NameExists)));
                assert!(matches!(p.link_inode(id, n, b"free"), Err(Error::NoSpace)));
                assert!(!p.member.fenced);
            } else {
                assert!(matches!(collision, Err(Error::Frame(_))));
                assert!(matches!(
                    p.link_inode(id, n, b"free"),
                    Err(Error::WriterFenced)
                ));
            }
            assert!(std::fs::read(&path).unwrap() == before);
            raw.write_all_at(&byte, at).unwrap();
        }
        drop(p);
        let reader = MemberReader::open(&path, owner).unwrap();
        let view = reader.recover_pool(tip.generation.get()).unwrap();
        assert_eq!(view.stamp(), tip);
        assert_eq!(
            view.read_named_file(id, b"alias-1").unwrap(),
            b"original bytes"
        );
        assert!(matches!(
            view.read_named_file(id, b"free"),
            Err(Error::NameNotFound)
        ));
    }

    #[test]
    fn create_checks_held_metadata_before_reporting_a_cached_collision() {
        use std::os::unix::fs::FileExt;
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + 48 * BLOCK).unwrap();
        p.create_filesystem(id).unwrap();
        let tip = p.create_file(id, b"taken", b"original").unwrap();
        assert!(matches!(
            p.create_file(DatasetId([9; 16]), b"taken", b""),
            Err(Error::FilesystemNotFound)
        ));
        let off =
            fs(&p.catalog, id).unwrap().table.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
        let raw = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut saved = [0];
        raw.read_exact_at(&mut saved, off).unwrap();
        raw.write_all_at(&[saved[0] ^ 1], off).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            p.create_file(id, b"taken", b"replacement"),
            Err(Error::Frame(_))
        ));
        assert!(matches!(p.sync_directory(id), Err(Error::WriterFenced)));
        assert!(std::fs::read(&path).unwrap() == before);
        drop(p);
        raw.write_all_at(&saved, off).unwrap();
        let reader = MemberReader::open(&path, owner).unwrap();
        let view = reader.recover_pool(tip.generation.get()).unwrap();
        assert_eq!(view.stamp(), tip);
        assert_eq!(view.read_named_file(id, b"taken").unwrap(), b"original");
    }

    #[test]
    fn unlink_distinguishes_an_absent_name_from_an_unreadable_inode_table() {
        use std::os::unix::fs::FileExt;
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for bad_table in [false, true] {
            let path = t
                .path()
                .join(if bad_table { "table" } else { "unrelated-file" });
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_filesystem(id).unwrap();
            let tip = p.create_file(id, b"other", b"keep me").unwrap();
            let s = fs(&p.catalog, id).unwrap();
            let target = if bad_table {
                s.table
            } else {
                s.lookup(b"other").unwrap().1.root
            };
            let off = target.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
            let raw = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            let mut saved = [0];
            raw.read_exact_at(&mut saved, off).unwrap();
            raw.write_all_at(&[saved[0] ^ 1], off).unwrap();
            let before = std::fs::read(&path).unwrap();
            let answer = p.unlink_file(id, b"missing");
            if bad_table {
                assert!(matches!(answer, Err(Error::Frame(_))));
            } else {
                assert!(matches!(answer, Err(Error::NameNotFound)));
            }
            assert_eq!(p.member.fenced, bad_table);
            assert!(std::fs::read(&path).unwrap() == before);
            raw.write_all_at(&saved, off).unwrap();
            drop(p);
            let reader = MemberReader::open(&path, owner).unwrap();
            let view = reader.recover_pool(tip.generation.get()).unwrap();
            assert_eq!(view.stamp(), tip);
            assert_eq!(view.read_named_file(id, b"other").unwrap(), b"keep me");
        }
    }

    #[test]
    fn occupied_rename_target_does_not_hide_an_unreadable_directory() {
        use std::os::unix::fs::FileExt;
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
        p.create_filesystem(id).unwrap();
        p.create_file(id, b"a", b"A").unwrap();
        let tip = p.create_file(id, b"b", b"B").unwrap();
        let offset =
            fs(&p.catalog, id).unwrap().dir.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
        let raw = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut original = [0];
        raw.read_exact_at(&mut original, offset).unwrap();
        raw.write_all_at(&[original[0] ^ 1], offset).unwrap();
        raw.sync_all().unwrap();
        let before = std::fs::read(&path).unwrap();
        let r = p.rename_with(id, b"a", b"b", crate::RenameMode::NoReplace);
        assert!(
            matches!(r, Err(Error::Frame(_))),
            "expected a directory frame error, got {r:?}"
        );
        assert!(matches!(p.sync_directory(id), Err(Error::WriterFenced)));
        drop(p);
        assert!(std::fs::read(&path).unwrap() == before);
        raw.write_all_at(&original, offset).unwrap();
        raw.sync_all().unwrap();
        drop(raw);
        let m = MemberReader::open(&path, owner).unwrap();
        assert_eq!(m.recover_pool(tip.generation.get()).unwrap().stamp(), tip);
    }

    #[test]
    fn uncertain_host_sync_cannot_return_a_cached_namespace_stamp() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 24).unwrap();
        p.create_filesystem(id).unwrap();
        let stamp = p.create_file(id, b"file", b"bytes").unwrap();
        let h = p.open_file(id, b"file").unwrap();
        assert_eq!(p.sync_file(&h).unwrap(), stamp);
        let before = std::fs::read(&path).unwrap();
        let result = namespace_barrier::sync(&mut p.member, id, None, |_| {
            Err(std::io::Error::other("uncertain sync"))
        });
        assert!(matches!(result, Err(Error::Io(_))));
        assert!(matches!(p.sync_file(&h), Err(Error::WriterFenced)));
        assert!(matches!(
            p.create_file(id, b"refused", b""),
            Err(Error::WriterFenced)
        ));
        drop(p);
        assert!(std::fs::read(&path).unwrap() == before);
        let m = MemberReader::open(&path, owner).unwrap();
        assert_eq!(
            m.recover_pool(stamp.generation.get()).unwrap().stamp(),
            stamp
        );
    }

    #[test]
    fn reimport_rejects_stale_close_even_when_new_file_has_same_serial() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut pool =
            LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
        pool.create_filesystem(id).unwrap();
        pool.create_file(id, b"old", b"A").unwrap();
        let floor = pool
            .create_file(id, b"current", b"B")
            .unwrap()
            .generation
            .get();
        let old = pool.open_file(id, b"old").unwrap();
        drop(pool);
        let mut again = LocalPool::import(&path, owner, floor).unwrap();
        let current = again.open_file(id, b"current").unwrap();
        assert_eq!(current.serial, old.serial);
        assert!(matches!(again.read_handle(&old), Err(Error::StaleHandle)));
        assert!(matches!(again.sync_file(&old), Err(Error::StaleHandle)));
        assert!(matches!(again.close_file(old), Err(Error::StaleHandle)));
        assert_eq!(again.read_handle(&current).unwrap(), b"B");
        again.close_file(current).unwrap();
    }
    #[test]
    fn closing_a_handle_frees_capacity_but_never_recycles_its_serial() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut pool = LocalPool::create_new(
            &t.path().join("member"),
            owner,
            2 * LABEL_AREA_BYTES + BLOCK * 48,
        )
        .unwrap();
        pool.create_filesystem(id).unwrap();
        pool.create_file(id, b"a", b"A").unwrap();
        pool.create_file(id, b"b", b"B").unwrap();
        // Seed the high-water mark; all issuance, close and resolution below
        // use the ordinary member entrypoints at the actual u64 boundary.
        pool.handles.last = u64::MAX - OpenFiles::LIMIT as u64 - 1;
        let mut held = (0..OpenFiles::LIMIT)
            .map(|_| pool.open_file(id, b"a").unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(pool.open_file(id, b"b"), Err(Error::ProfileLimit)));
        let old = held.pop().unwrap();
        let stale = FileHandle {
            dataset: old.dataset,
            inode: old.inode,
            session: old.session.clone(),
            serial: old.serial,
        };
        pool.close_file(old).unwrap();
        let last = pool.open_file(id, b"b").unwrap();
        assert_eq!(last.serial, u64::MAX);
        assert!(matches!(pool.read_handle(&stale), Err(Error::StaleHandle)));
        assert_eq!(pool.read_handle(&last).unwrap(), b"B");
        pool.close_file(last).unwrap();
        assert!(matches!(pool.open_file(id, b"b"), Err(Error::ProfileLimit)));
        assert_eq!(pool.read_handle(&held[0]).unwrap(), b"A");
    }
    #[test]
    fn recovery_refuses_a_verified_file_frame_bound_to_a_different_owner() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for wrong_dataset in [false, true] {
            let path = t
                .path()
                .join(if wrong_dataset { "dataset" } else { "inode" });
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 48).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"target", b"identical").unwrap();
            p.create_file(id, b"other", b"identical").unwrap();
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let (n, original) = s.lookup(b"target").unwrap();
            let g = p.revision().unwrap();
            let mut key = original.root.frame.key;
            key.version = g.get();
            if wrong_dataset {
                key.dataset = DatasetId([5; 16]);
            } else {
                key.object = s.lookup(b"other").unwrap().1.root.frame.key.object;
            }
            // Valid under its own key, in a fresh slot, and with an identical payload.
            let foreign = p.member.persist_frame(key, b"identical").unwrap();
            assert_eq!(
                p.member.reader().read_frame(&foreign).unwrap(),
                b"identical"
            );
            s.inodes.get_mut(&n).unwrap().root = foreign;
            s.table = p
                .stage_fs(id, g, Tree::Inodes, &encode_inodes(&s.inodes).unwrap())
                .unwrap();
            p.finish_fs(id, s, g).unwrap();
            drop(p);
            let reader = MemberReader::open(&path, owner).unwrap();
            reader.recover_root(g.get()).unwrap();
            assert!(matches!(
                reader.recover_pool(g.get()),
                Err(Error::Frame(
                    tidefs_canonical_frame::FrameError::HeaderMismatch
                ))
            ));
            drop(reader);
            assert!(matches!(
                LocalPool::import(&path, owner, g.get()),
                Err(Error::Frame(
                    tidefs_canonical_frame::FrameError::HeaderMismatch
                ))
            ));
        }
    }
    #[test]
    fn import_refuses_an_authentic_inode_table_under_the_directory_frame_key() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p = LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 32).unwrap();
        p.create_filesystem(id).unwrap();
        let previous = p.create_file(id, b"kept", b"old").unwrap();
        let g = p.revision().unwrap();
        let mut s = fs(&p.catalog, id).unwrap().clone();
        let payload = encode_inodes(&s.inodes).unwrap();
        // Both the address and digest in the manifest are correct. The leaf
        // payload is also an inode table: only the frame's object is wrong.
        let wrong = p.stage_fs(id, g, Tree::Names, &payload).unwrap();
        s.table = wrong;
        // The normal writer must not describe a directory frame as an inode
        // table. Bypass it only to test recovery of that same malformed graph.
        let next = p.member.next;
        assert!(matches!(
            p.finish_fs(id, s.clone(), g),
            Err(Error::InvalidNamespace)
        ));
        assert_eq!(p.member.next, next);
        let mut row = Vec::new();
        push_ref(&mut row, &s.dir);
        push_ref(&mut row, &s.table);
        s.manifest = p
            .stage_fs(id, g, Tree::FsRoot, &Tree::FsRoot.encode(&row).unwrap())
            .unwrap();
        let mut catalog = p.catalog.clone();
        catalog.insert(id.0, Dataset::Filesystem(s));
        let tip = p.commit(catalog, g).unwrap();
        drop(p);
        let r = MemberReader::open(&path, owner).unwrap();
        assert_eq!(
            r.recover_root(previous.generation.get()).unwrap().stamp,
            tip
        );
        assert_eq!(r.read_frame(&wrong).unwrap(), payload);
        assert_eq!(Tree::Inodes.rows(&payload).unwrap().len(), 1);
        drop(r);
        let unchanged = std::fs::read(&path).unwrap();
        assert!(matches!(
            LocalPool::import(&path, owner, previous.generation.get()),
            Err(Error::Frame(
                tidefs_canonical_frame::FrameError::HeaderMismatch
            ))
        ));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            unchanged,
            "failed import published a takeover"
        );
    }
    #[test]
    fn rename_refuses_misbound_manifest_children_without_committing_the_new_name() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in [
            "same-child",
            "self-reference",
            "unaligned",
            "label-slot",
            "dataset",
            "member",
            "future",
        ] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 36).unwrap();
            p.create_filesystem(id).unwrap();
            let old = p.create_file(id, b"old", b"kept bytes").unwrap();
            let next = p.member.next;
            let Some(Dataset::Filesystem(s)) = p.catalog.get_mut(&id.0) else {
                unreachable!()
            };
            // Rename writes its directory to `next`, then the manifest to
            // `next + BLOCK`. Its *unchanged* table must fit neither slot.
            match fault {
                "same-child" => s.table.offset = next,
                "self-reference" => s.table.offset = next + BLOCK,
                "unaligned" => s.table.offset += 1,
                "label-slot" => s.table.offset = 0,
                "dataset" => s.table.frame.key.dataset = DatasetId([9; 16]),
                "member" => s.table.identity.member[0] ^= 1,
                "future" => s.table.frame.key.version = old.generation.get() + 2,
                _ => unreachable!(),
            }
            assert!(
                matches!(
                    p.rename_file(id, b"old", b"new"),
                    Err(Error::InvalidNamespace)
                ),
                "{fault}"
            );
            assert_eq!(
                p.member.next,
                next + BLOCK,
                "{fault} staged the rejected manifest"
            );
            drop(p);
            let r = MemberReader::open(&path, owner).unwrap();
            let v = r.recover_pool(old.generation.get()).unwrap();
            assert_eq!(v.stamp(), old);
            assert_eq!(v.read_named_file(id, b"old").unwrap(), b"kept bytes");
            assert!(matches!(
                v.read_named_file(id, b"new"),
                Err(Error::NameNotFound)
            ));
        }
    }

    #[test]
    fn import_accepts_fresh_bytes_but_not_the_dropped_placement_they_match() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for stale in [false, true] {
            let path = t.path().join(if stale { "stale" } else { "fresh" });
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 42).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"kept", b"original bytes").unwrap();
            let (n, original) = fs(&p.catalog, id).unwrap().lookup(b"kept").unwrap();
            let original = original.clone();
            let old = p.set_file_contents(id, b"kept", b"intermediate").unwrap();
            let next = if stale {
                // The old frame is authentic and belongs to THIS inode. Only
                // its absence from the preceding generation makes it invalid.
                let mut s = fs(&p.catalog, id).unwrap().clone();
                let g = p.revision().unwrap();
                s.inodes.insert(n, original.clone());
                s.table = p
                    .stage_fs(id, g, Tree::Inodes, &encode_inodes(&s.inodes).unwrap())
                    .unwrap();
                p.finish_fs(id, s, g).unwrap()
            } else {
                let tip = p.set_file_contents(id, b"kept", b"original bytes").unwrap();
                assert_ne!(
                    fs(&p.catalog, id)
                        .unwrap()
                        .lookup(b"kept")
                        .unwrap()
                        .1
                        .root
                        .offset,
                    original.root.offset
                );
                tip
            };
            drop(p);
            let r = MemberReader::open(&path, owner).unwrap();
            assert_eq!(r.recover_root(old.generation.get()).unwrap().stamp, next);
            assert_eq!(r.read_frame(&original.root).unwrap(), b"original bytes");
            drop(r);
            let before = std::fs::read(&path).unwrap();
            let imported = LocalPool::import(&path, owner, old.generation.get());
            if stale {
                assert!(matches!(imported, Err(Error::InvalidAllocation)));
                assert_eq!(std::fs::read(&path).unwrap(), before);
            } else {
                assert_eq!(
                    imported
                        .unwrap()
                        .view()
                        .unwrap()
                        .read_named_file(id, b"kept")
                        .unwrap(),
                    b"original bytes"
                );
            }
        }
    }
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
            let mut s = fs(&p.catalog, id).unwrap().clone();
            let g = p.revision().unwrap();
            if dangling {
                s.inodes.clear();
                s.table = p
                    .stage_fs(id, g, Tree::Inodes, &encode_inodes(&s.inodes).unwrap())
                    .unwrap();
            } else {
                s.names.clear();
                s.dir = p
                    .stage_fs(id, g, Tree::Names, &encode_names(&s.names, g).unwrap())
                    .unwrap();
            }
            assert!(
                matches!(
                    encode_linked_inodes(owner, id, g, &s.names, &s.inodes),
                    Err(Error::InvalidNamespace)
                ),
                "the writer accepted mismatched name and inode tables"
            );
            // Bypass the checked writer to exercise recovery of valid frames
            // containing inconsistent tables, not a checksum failure.
            p.finish_fs(id, s, g).unwrap();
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
