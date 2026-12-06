// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Dataset-scoped facade for one attached namespace. Pins retain the last
//! verified placement of a detached but still referenced inode.
use super::*;
#[path = "edit_extent.rs"]
mod edit_extent;

pub struct AttachedNamespace(State);
enum State {
    Read(ReadOnlyNamespace),
    Edit {
        pool: LocalPool,
        id: DatasetId,
        pins: BTreeMap<NonZeroU64, FileHandle>,
    },
}
// The map key is the requested inode; the token is not itself proof that
// the map placed it under the right key or in the right dataset.
fn attached_pin<'a>(
    pool: &mut LocalPool,
    id: DatasetId,
    pins: &'a BTreeMap<NonZeroU64, FileHandle>,
    n: NonZeroU64,
) -> Result<&'a FileHandle, Error> {
    pool.member.require_writer()?;
    let h = pins.get(&n).ok_or(Error::NameNotFound)?;
    h.check_scope(id, n)
        .inspect_err(|_| pool.member.fenced = true)?;
    Ok(h)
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
        Self::open_writer(path, identity, id, SourceRoot::floor(minimum))
    }
    /// Compare the recovered source digest under the same lock used for takeover.
    pub fn writable_exact(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        minimum: u64,
        digest: [u8; 32],
    ) -> Result<Self, Error> {
        Self::open_writer(
            path,
            identity,
            id,
            SourceRoot {
                minimum,
                digest: Some(digest),
            },
        )
    }
    fn open_writer(
        path: &Path,
        identity: MemberIdentity,
        id: DatasetId,
        source: SourceRoot,
    ) -> Result<Self, Error> {
        let mut pool = LocalPool::import_checked(path, identity, source, 0, |catalog| {
            let s = fs(catalog, id)?;
            if s.inodes.contains_key(&NonZeroU64::MIN) {
                return Err(Error::InvalidNamespace);
            }
            Ok(())
        })?;
        // Import returned the catalog from the verified takeover root. Seed
        // one pin per linked inode, including files with more than one name.
        let mut pins = BTreeMap::new();
        for (&n, file) in &fs(&pool.catalog, id)?.inodes {
            pins.insert(n, pool.handles.open(id, n, file.clone())?);
        }
        Ok(Self(State::Edit { pool, id, pins }))
    }
    /// Root currently held by this attachment. This is not a new durability barrier.
    pub fn stamp(&self) -> Result<RootStamp, Error> {
        match &self.0 {
            State::Read(view) => Ok(view.stamp()),
            State::Edit { pool, .. } => {
                pool.member.require_writer()?;
                pool.member
                    .head
                    .map(|(stamp, _)| stamp)
                    .ok_or(Error::NoPublishedRoot)
            }
        }
    }
    pub fn is_writable(&self) -> bool {
        matches!(self.0, State::Edit { .. })
    }
    pub fn lookup(&mut self, name: &[u8]) -> Result<NonZeroU64, Error> {
        match &mut self.0 {
            State::Read(v) => v.lookup(name),
            State::Edit { pool, id, .. } => {
                pool.member.require_writer()?;
                valid_name(name)?;
                directory_observation::read(pool, *id)?
                    .get(name)
                    .copied()
                    .ok_or(Error::NameNotFound)
            }
        }
    }
    pub fn entries(&mut self) -> Result<Vec<(Vec<u8>, NonZeroU64)>, Error> {
        match &mut self.0 {
            State::Read(v) => v.entries(),
            State::Edit { pool, id, .. } => Ok(directory_observation::read(pool, *id)?
                .into_iter()
                .collect()),
        }
    }
    /// Validate the open identity without loading attributes or file bytes.
    pub fn check_file(&mut self, n: NonZeroU64) -> Result<(), Error> {
        match &mut self.0 {
            State::Read(v) => directory_observation::inode(v, n).map(drop),
            State::Edit { pool, id, pins } => {
                let h = attached_pin(pool, *id, pins, n)?;
                pool.handles.placement(h).map(|_| ())
            }
        }
    }
    /// Logical bytes, live name count, and reachable file-owned frame bytes.
    pub fn info(&mut self, n: NonZeroU64) -> Result<(u32, u32, u64), Error> {
        match &mut self.0 {
            State::Read(v) => v.file_info(n),
            State::Edit { pool, id, pins } => {
                let h = attached_pin(pool, *id, pins, n)?;
                let id = *id;
                pin_observation::observe(pool, id, n, h, |reader, file, links| {
                    file.verify_map(reader, id, n)?;
                    Ok((file.len() as u32, links, file.allocated_bytes()))
                })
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
                let (p, _) = directory_observation::inode(v, n)?;
                p.seek(&v.reader, v.dataset, n, offset, region)
            }
            State::Edit { pool, id, pins } => {
                let h = attached_pin(pool, *id, pins, n)?;
                let id = *id;
                pin_observation::observe(pool, id, n, h, |reader, file, _| {
                    file.seek(reader, id, n, offset, region)
                })
            }
        }
    }
    pub fn read(&mut self, n: NonZeroU64, offset: u64, size: u32) -> Result<Vec<u8>, Error> {
        match &mut self.0 {
            State::Read(v) => v.read_at(n, offset, size),
            State::Edit { pool, pins, id } => {
                let h = attached_pin(pool, *id, pins, n)?;
                let id = *id;
                pin_observation::observe(pool, id, n, h, |reader, file, _| {
                    file.read(reader, id, n, offset, size)
                })
            }
        }
    }
    fn linked_writer(
        &mut self,
        n: NonZeroU64,
    ) -> Result<(&mut LocalPool, DatasetId, FileData), Error> {
        let State::Edit { pool, id, pins } = &mut self.0 else {
            return Err(Error::ReadOnly);
        };
        let h = attached_pin(pool, *id, pins, n)?;
        let file = pin_observation::edit(pool, *id, n, h)?;
        Ok((pool, *id, file))
    }
    pub fn truncate(&mut self, n: NonZeroU64, size: u64) -> Result<(), Error> {
        let (pool, id, file) = self.linked_writer(n)?;
        if let Some(len) = edit_extent::resize(Self::MAX_FILE_BYTES, file.len(), size)? {
            pool.edit_inode(id, n, FileEdit::write(len, 0, &[]))?;
        } else {
            held_file_edit::check(&mut pool.member, id, n, &file)?;
        }
        Ok(())
    }
    pub fn write(&mut self, n: NonZeroU64, offset: u64, data: &[u8]) -> Result<(), Error> {
        let (pool, id, file) = self.linked_writer(n)?;
        if let Some(len) = edit_extent::write(Self::MAX_FILE_BYTES, file.len(), offset, data.len())?
        {
            pool.edit_inode(id, n, FileEdit::write(len, offset as usize, data))?;
        } else {
            held_file_edit::check(&mut pool.member, id, n, &file)?;
        }
        Ok(())
    }
    /// Remove mapped chunks and clear partial edges without extending the file.
    pub fn punch_hole(
        &mut self,
        n: NonZeroU64,
        offset: u64,
        length: NonZeroU64,
    ) -> Result<(), Error> {
        let (pool, id, file) = self.linked_writer(n)?;
        if let Some(end) = file.punch_end(offset, length) {
            pool.edit_inode(
                id,
                n,
                FileEdit::punch(file.len(), offset as usize, (end - offset) as usize),
            )?;
        } else {
            held_file_edit::check(&mut pool.member, id, n, &file)?;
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
        let (stamp, p, (serial, retire)) = pool.insert_file(*id, name, &[], |handles, names| {
            let retire: Vec<_> = if pins.len() >= OpenFiles::LIMIT {
                include!("pin_sweep.inc")
            } else {
                Vec::new()
            };
            // Every retired slot belongs to a distinct current attachment token.
            // FileHandle is not Clone, and the maps stay exclusively borrowed.
            for (n, _) in &retire {
                let h = &pins[n];
                h.check_scope(*id, *n)?;
                // This token came from our own index, not an external caller.
                handles.entry(h).map_err(|_| Error::InvalidNamespace)?;
            }
            let count = handles
                .pins
                .len()
                .checked_sub(retire.len())
                .ok_or(Error::InvalidNamespace)?;
            Ok((handles.next_serial(count)?, retire))
        })?;
        // An unsuccessful or uncertain publication never changes session ownership.
        for (n, h) in retire {
            pins.remove(&n);
            pool.handles.pins.remove(&h);
        }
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
    /// Admit fixed root attributes or a page from an already-open directory.
    /// This does not read current names. Opening a new stream uses `entries`.
    pub fn check_directory(&self) -> Result<(), Error> {
        match &self.0 {
            State::Read(_) => Ok(()),
            State::Edit { pool, id, .. } => {
                pool.member.require_writer()?;
                fs(&pool.catalog, *id).map(|_| ())
            }
        }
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
                Some(n) => {
                    let h = attached_pin(pool, *id, pins, n)?;
                    pool.sync_file(h)
                }
            },
        }
    }
}

#[cfg(test)]
mod barrier_tests {
    use super::*;

    fn full_attachment(path: &Path) -> (AttachedNamespace, Vec<NonZeroU64>) {
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let mut p =
            LocalPool::create_new(path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 2048).unwrap();
        p.create_filesystem(id).unwrap();
        p.create_file(id, b"named", b"initial").unwrap();
        drop(p);
        let mut ns = AttachedNamespace::writable(path, owner, id, 0).unwrap();
        let mut past = Vec::new();
        for _ in 1..OpenFiles::LIMIT {
            let n = ns.create(b"temporary", |_| true).unwrap();
            ns.unlink(b"temporary").unwrap();
            past.push(n);
        }
        (ns, past)
    }

    fn tables(ns: &AttachedNamespace) -> (Vec<(NonZeroU64, u64)>, Vec<u64>) {
        let State::Edit { pool, pins, .. } = &ns.0 else {
            unreachable!()
        };
        (
            pins.iter().map(|(n, h)| (*n, h.serial)).collect::<Vec<_>>(),
            pool.handles.pins.keys().copied().collect::<Vec<_>>(),
        )
    }

    #[test]
    fn corrupt_retirement_candidate_fences_before_either_table_changes() {
        let t = tempfile::tempdir().unwrap();
        for bad_index in [true, false] {
            let path = t.path().join(if bad_index {
                "misindexed"
            } else {
                "unresolvable"
            });
            let (mut ns, past) = full_attachment(&path);
            let State::Edit { pool, pins, .. } = &mut ns.0 else {
                unreachable!()
            };
            // Corrupt a late idle row, after other candidates have been visited.
            let n = *past.last().unwrap();
            if bad_index {
                let h = pins.remove(&n).unwrap();
                pins.insert(NonZeroU64::MAX, h);
            } else {
                pool.handles.pins.remove(&pins[&n].serial).unwrap();
            }
            let last = pool.handles.last;
            let old = tables(&ns);
            let before = std::fs::read(&path).unwrap();
            assert!(matches!(
                ns.create(b"named", |_| panic!("collision must precede planning")),
                Err(Error::NameExists)
            ));
            assert!(matches!(
                ns.create(b"fresh", |_| false),
                Err(Error::InvalidNamespace)
            ));
            assert!(matches!(ns.barrier(None), Err(Error::WriterFenced)));
            assert_eq!(tables(&ns), old);
            let State::Edit { pool, .. } = &ns.0 else {
                unreachable!()
            };
            assert_eq!(pool.handles.last, last);
            assert!(std::fs::read(&path).unwrap() == before);
        }
    }

    #[test]
    fn refused_create_keeps_both_pin_tables_until_a_birth_is_acknowledged() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let (mut ns, past) = full_attachment(&path);
        let stamp = ns.barrier(None).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            ns.create(b"named", |_| panic!(
                "a verified collision must not start a sweep"
            )),
            Err(Error::NameExists)
        ));
        assert!(matches!(
            ns.create(b"fresh", |_| true),
            Err(Error::ProfileLimit)
        ));
        let old = tables(&ns);
        assert_eq!(old.0.len(), OpenFiles::LIMIT);
        assert_eq!(old.1.len(), OpenFiles::LIMIT);
        let State::Edit { pool, .. } = &mut ns.0 else {
            unreachable!()
        };
        let last = pool.handles.last;
        pool.handles.last = u64::MAX;
        assert!(matches!(
            ns.create(b"fresh", |n| n == past[0]),
            Err(Error::ProfileLimit)
        ));
        assert_eq!(tables(&ns), old);
        assert!(std::fs::read(&path).unwrap() == before);
        assert_eq!(ns.barrier(None).unwrap(), stamp);
        let State::Edit { pool, .. } = &mut ns.0 else {
            unreachable!()
        };
        assert_eq!(pool.handles.last, u64::MAX);
        pool.handles.last = last;
        let fresh = ns.create(b"fresh", |n| n == past[0]).unwrap();
        assert_eq!(ns.lookup(b"fresh").unwrap(), fresh);
        ns.check_file(past[0]).unwrap();
        assert!(matches!(ns.check_file(past[1]), Err(Error::NameNotFound)));
        let after = tables(&ns);
        assert_eq!(after.0.len(), 3);
        assert_eq!(after.1.len(), 3);
        assert_eq!(after.1.last(), Some(&(last + 1)));
    }

    #[test]
    fn a_stale_version_cannot_answer_a_linked_inode_even_when_both_caches_agree() {
        for op in ["truncate", "write", "read", "seek"] {
            let t = tempfile::tempdir().unwrap();
            let path = t.path().join("member");
            let owner = MemberIdentity {
                pool: [7; 16],
                member: [8; 16],
            };
            let id = DatasetId([4; 16]);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 64).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"file", b"old").unwrap();
            drop(p);
            let mut ns = AttachedNamespace::writable(&path, owner, id, 0).unwrap();
            let n = ns.lookup(b"file").unwrap();
            let old = match &ns.0 {
                State::Edit { pool, pins, .. } => pool
                    .handles
                    .placement(pins.get(&n).unwrap())
                    .unwrap()
                    .clone(),
                _ => unreachable!(),
            };
            ns.write(n, 3, b"-longer").unwrap();
            let stamp = ns.barrier(Some(n)).unwrap();
            let before = std::fs::read(&path).unwrap();
            // Both in-memory rows describe the same real, shorter version. Merely
            // comparing the two, or reading the old frames, cannot detect this.
            let State::Edit { pool, pins, .. } = &mut ns.0 else {
                unreachable!()
            };
            let Dataset::Filesystem(s) = pool.catalog.get_mut(&id.0).unwrap() else {
                unreachable!()
            };
            s.inodes.insert(n, old.clone());
            pool.handles.pins.get_mut(&pins[&n].serial).unwrap().file = old;
            let answer = match op {
                "truncate" => ns.truncate(n, 3),
                "write" => ns.write(n, 1, b"new"),
                "read" => ns.read(n, 0, 9).map(drop),
                _ => ns.seek(n, 3, crate::FileRegion::Data).map(drop),
            };
            assert!(
                matches!(answer, Err(Error::InvalidNamespace)),
                "stale version answered {op}: {answer:?}"
            );
            assert!(matches!(ns.barrier(None), Err(Error::WriterFenced)));
            drop(ns);
            assert!(std::fs::read(&path).unwrap() == before);
            let rd = MemberReader::open(&path, owner).unwrap();
            let view = rd.recover_pool(stamp.generation.get()).unwrap();
            assert_eq!(view.stamp(), stamp);
            assert_eq!(view.read_named_file(id, b"file").unwrap(), b"old-longer");
        }
    }

    #[test]
    fn directory_observations_cannot_lose_or_retarget_a_published_name() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for fault in ["missing", "retargeted", "listing"] {
            let path = t.path().join(fault);
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 52).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_file(id, b"a", b"A").unwrap();
            p.create_file(id, b"b", b"B").unwrap();
            drop(p);
            let mut ns = AttachedNamespace::writable(&path, owner, id, 0).unwrap();
            let n = ns.lookup(b"b").unwrap();
            let tip = ns.barrier(None).unwrap();
            let before = std::fs::read(&path).unwrap();
            assert!(matches!(ns.lookup(b"missing"), Err(Error::NameNotFound)));
            assert_eq!(ns.entries().unwrap().len(), 2);
            let State::Edit { pool, .. } = &mut ns.0 else {
                unreachable!()
            };
            let Dataset::Filesystem(s) = pool.catalog.get_mut(&id.0).unwrap() else {
                unreachable!()
            };
            if fault == "retargeted" {
                s.names.insert(b"a".to_vec(), n);
            } else {
                s.names.remove(b"a".as_slice());
            }
            let r = if fault == "listing" {
                ns.entries().map(drop)
            } else {
                ns.lookup(b"a").map(drop)
            };
            assert!(
                matches!(r, Err(Error::InvalidNamespace)),
                "unverified directory answer {fault}: {r:?}"
            );
            assert!(matches!(ns.barrier(None), Err(Error::WriterFenced)));
            drop(ns);
            assert!(std::fs::read(&path).unwrap() == before);
            let reader = MemberReader::open(&path, owner).unwrap();
            assert_eq!(
                reader.recover_pool(tip.generation.get()).unwrap().stamp(),
                tip
            );
        }
    }

    #[test]
    fn a_detached_handle_cannot_return_an_earlier_version_of_the_same_inode() {
        let t = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        for replace in [false, true] {
            for op in ["sync", "read", "punch"] {
                let path = t.path().join(format!("member-{replace}-{op}"));
                let mut p =
                    LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 80).unwrap();
                p.create_filesystem(id).unwrap();
                p.create_file(id, b"victim", b"earlier").unwrap();
                p.create_file(id, b"source", b"replacement").unwrap();
                drop(p);
                let mut ns = AttachedNamespace::writable(&path, owner, id, 0).unwrap();
                let n = ns.lookup(b"victim").unwrap();
                let old = match &ns.0 {
                    State::Edit { pool, pins, .. } => {
                        pool.handles.placement(&pins[&n]).unwrap().clone()
                    }
                    _ => unreachable!(),
                };
                ns.write(n, 0, b"current").unwrap();
                ns.link(n, b"alias").unwrap();
                ns.unlink(b"alias").unwrap();
                ns.barrier(Some(n)).unwrap();
                if replace {
                    ns.rename(b"source", b"victim", crate::RenameMode::Replace)
                        .unwrap()
                } else {
                    ns.unlink(b"victim").unwrap()
                };
                ns.create(b"advance", |_| true).unwrap();
                assert_eq!(ns.read(n, 0, 9).unwrap(), b"current");
                let stamp = ns.barrier(Some(n)).unwrap();
                let before = std::fs::read(&path).unwrap();
                // Corrupt only the cached placement: same dataset/inode, genuine older
                // bytes, and the inode is genuinely absent at this head.
                let State::Edit { pool, pins, .. } = &mut ns.0 else {
                    unreachable!()
                };
                pool.handles.pins.get_mut(&pins[&n].serial).unwrap().file = old;
                let r = match op {
                    "sync" => ns.barrier(Some(n)).map(drop),
                    "punch" => ns.punch_hole(n, 0, NonZeroU64::MIN),
                    _ => ns.read(n, 0, 9).map(drop),
                };
                assert!(
                    matches!(r, Err(Error::InvalidNamespace)),
                    "detached stale placement answered replace={replace}, op={op}: {r:?}"
                );
                assert!(matches!(ns.barrier(None), Err(Error::WriterFenced)));
                drop(ns);
                assert!(std::fs::read(&path).unwrap() == before);
                let m = MemberReader::open(&path, owner).unwrap();
                assert_eq!(
                    m.recover_pool(stamp.generation.get()).unwrap().stamp(),
                    stamp
                );
            }
        }
    }

    #[test]
    fn file_sync_does_not_certify_another_live_pin_in_a_misindexed_slot() {
        let dir = tempfile::tempdir().unwrap();
        let owner = MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        };
        let id = DatasetId([4; 16]);
        let peer = DatasetId([5; 16]);
        for wrong_dataset in [false, true] {
            let path = dir
                .path()
                .join(if wrong_dataset { "dataset" } else { "inode" });
            let mut p =
                LocalPool::create_new(&path, owner, 2 * LABEL_AREA_BYTES + BLOCK * 80).unwrap();
            p.create_filesystem(id).unwrap();
            p.create_filesystem(peer).unwrap();
            p.create_file(id, b"a", b"identical").unwrap();
            p.create_file(id, b"b", b"identical").unwrap();
            p.create_file(peer, b"b", b"identical").unwrap();
            drop(p);
            let mut ns = AttachedNamespace::writable(&path, owner, id, 0).unwrap();
            let a = ns.lookup(b"a").unwrap();
            let b = ns.lookup(b"b").unwrap();
            assert!(matches!(
                ns.barrier(Some(NonZeroU64::MIN)),
                Err(Error::NameNotFound)
            ));
            let stamp = ns.barrier(Some(a)).unwrap();
            let State::Edit { pool, pins, .. } = &mut ns.0 else {
                unreachable!()
            };
            // Corrupt ONLY the attachment index. Both tokens are real, current
            // and independently syncable. Neither the serial table nor the
            // bytes on disk can distinguish which file the request intended.
            let (request, h) = if wrong_dataset {
                let h = pool.open_file(peer, b"b").unwrap();
                (h.inode, h)
            } else {
                (a, pins.remove(&b).unwrap())
            };
            assert_eq!(pool.sync_file(&h).unwrap(), stamp);
            pins.insert(request, h);
            let before = std::fs::read(&path).unwrap();
            let r = ns.barrier(Some(request));
            assert!(matches!(r,Err(Error::InvalidNamespace)),"sync accepted the wrong pin or returned the wrong error (wrong_dataset={wrong_dataset}): {r:?}");
            assert!(matches!(ns.barrier(None), Err(Error::WriterFenced)));
            drop(ns);
            assert!(std::fs::read(&path).unwrap() == before);
            let reader = MemberReader::open(&path, owner).unwrap();
            assert_eq!(
                reader.recover_pool(stamp.generation.get()).unwrap().stamp(),
                stamp
            );
        }
    }
}
