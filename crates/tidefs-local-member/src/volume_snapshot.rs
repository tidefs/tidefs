// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Immutable snapshots of individual datasets, scoped by (source, snapshot ID).
use super::*;

type Id = ([u8; 16], [u8; 16]);
pub(super) type Snapshots = BTreeMap<Id, (NonZeroU64, Dataset)>;

// 1 is not an admitted volume capacity. Existing volume rows retain their encoding.
const NAMESPACE: u64 = 1;
impl Dataset {
    fn snapshot_edge(&self) -> (u64, FramePlacement) {
        match self {
            Self::Volume(v) => (v.capacity, v.manifest),
            Self::Filesystem(f) => (NAMESPACE, f.manifest),
        }
    }
}
impl Walk<'_> {
    // Dataset edges derived from their exact source and role may
    // share. True means the frame needs its first check in this walk. Every
    // data caller reads it before following another edge; metadata callers
    // still load and interpret their leaves. The same address with any other
    // placement is an error, even when both roots name it.
    pub(super) fn shared_frame(&mut self, p: FramePlacement) -> Result<bool, Error> {
        if self.seen.contains(&p.offset) {
            let prior = self
                .retained
                .places
                .get(&p.offset)
                .ok_or(Error::InvalidAllocation)?;
            return reuse_retained_slot(self.generation, prior, &p);
        }
        self.live(p)
    }

    pub(super) fn snapshots(
        &mut self,
        root: RecoveredRoot,
        catalog: &Catalog,
        prior: Option<&PoolView<'_>>,
        bytes: &[u8],
    ) -> Result<Snapshots, Error> {
        let leaf = root.roots.lifecycle;
        let mut table = Snapshots::new();
        // The genesis lifecycle leaf is empty. Nonempty intents are not snapshots.
        if bytes.get(10..12) == Some(&(Tree::VolumeSnapshots as u16).to_le_bytes()) {
            for row in Tree::VolumeSnapshots.rows(bytes)? {
                let source = DatasetId(row[0..16].try_into().unwrap());
                let id = (source.0, row[16..32].try_into().unwrap());
                let captured = NonZeroU64::new(u64_at(row, 32)).ok_or(Error::InvalidLeaf)?;
                let tag = u64_at(row, 40);
                if captured.get() >= leaf.frame.key.version
                    || table.last_key_value().is_some_and(|(k, _)| *k >= id)
                {
                    return Err(Error::InvalidLeaf);
                }
                let manifest = match catalog.get(&source.0) {
                    Some(Dataset::Filesystem(_)) if tag == NAMESPACE => {
                        decode_ref(&row[48..], self.reader.identity, captured.get(), |v| {
                            namespace::meta_key(source, Tree::FsRoot, v)
                        })?
                    }
                    Some(Dataset::Volume(_)) => {
                        valid_capacity(tag)?;
                        decode_ref(&row[48..], self.reader.identity, captured.get(), |v| {
                            key(source, Kind::Metadata, 0, v)
                        })?
                    }
                    _ => return Err(Error::InvalidLeaf),
                };
                if let Some(view) = prior {
                    let expected = match view.snapshots.get(&id) {
                        Some((g, v)) if include!("existing_capture.in") => v,
                        None if include!("new_capture.in") => {
                            view.catalog.get(&source.0).ok_or(Error::InvalidLeaf)?
                        }
                        _ => return Err(Error::InvalidLeaf),
                    };
                    if expected.snapshot_edge() != (tag, manifest) {
                        return Err(Error::InvalidLeaf);
                    }
                }
                let d = if tag == NAMESPACE {
                    Dataset::Filesystem(self.filesystem(source, manifest)?)
                } else {
                    Dataset::Volume(self.volume(source, tag, manifest)?)
                };
                table.insert(id, (captured, d));
            }
            if table.is_empty() {
                return Err(Error::InvalidLeaf);
            }
        } else if Tree::Lifecycle.rows(bytes)?.next().is_some() {
            return Err(Error::InvalidLeaf);
        }
        // A capture is an isolated successor, not a simultaneous catalog edit.
        if let Some(prior) = prior {
            let added = table
                .keys()
                .filter(|id| !prior.snapshots.contains_key(*id))
                .count();
            let unchanged_catalog = root.roots.catalog == prior.root.roots.catalog;
            if !include!("snapshot_capture.in") {
                return Err(Error::InvalidLeaf);
            }
        }
        // This profile has no snapshot destruction transition.
        if prior.is_some_and(|v| v.snapshots.keys().any(|id| !table.contains_key(id))) {
            return Err(Error::InvalidLeaf);
        }
        Ok(table)
    }
}

impl PoolView<'_> {
    /// Source ID, source-scoped snapshot ID, captured generation and logical bytes.
    pub fn volume_snapshots(
        &self,
    ) -> impl Iterator<Item = (DatasetId, [u8; 16], NonZeroU64, u64)> + '_ {
        self.snapshots
            .iter()
            .filter_map(|((src, snap), (g, d))| match d {
                Dataset::Volume(v) => Some((DatasetId(*src), *snap, *g, v.capacity)),
                _ => None,
            })
    }
    pub fn filesystem_snapshots(
        &self,
    ) -> impl Iterator<Item = (DatasetId, [u8; 16], NonZeroU64)> + '_ {
        self.snapshots.iter().filter_map(|((src, snap), (g, d))| {
            matches!(d, Dataset::Filesystem(_)).then_some((DatasetId(*src), *snap, *g))
        })
    }
    pub fn read_volume_snapshot(
        &self,
        source: DatasetId,
        snapshot: [u8; 16],
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>, Error> {
        let (_, v) = self
            .snapshots
            .get(&(source.0, snapshot))
            .ok_or(Error::SnapshotNotFound)?;
        let Dataset::Volume(v) = v else {
            return Err(Error::ExpectedVolume);
        };
        let end = range(v.capacity, offset, len)?;
        // A hole must be bound to the captured map, not the current catalog.
        if self.reader.read_frame(&self.root.roots.lifecycle)? != encode_snapshots(&self.snapshots)?
            || !v.verify_map(self.reader, offset, end, None)?
        {
            return Err(Error::InvalidVolume);
        }
        read_data(v.capacity, offset, len, |q, piece, out| {
            append_member_piece(self.reader, v.chunks.get(&q), piece, out)
        })
    }
}

pub(super) fn encode_snapshots(table: &Snapshots) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for ((src, snap), (g, v)) in table {
        rows.extend_from_slice(src);
        rows.extend_from_slice(snap);
        rows.extend_from_slice(&g.get().to_le_bytes());
        let (tag, manifest) = v.snapshot_edge();
        rows.extend_from_slice(&tag.to_le_bytes());
        push_ref(&mut rows, &manifest);
    }
    Tree::VolumeSnapshots.encode(&rows)
}
impl PoolView<'_> {
    fn capture_leaf(
        &self,
        source: DatasetId,
        snapshot: [u8; 16],
        volume_only: bool,
        capture: NonZeroU64,
    ) -> Result<Vec<u8>, Error> {
        let dataset = self.catalog.get(&source.0).ok_or(if volume_only {
            Error::VolumeNotFound
        } else {
            Error::SnapshotSourceNotFound
        })?;
        if volume_only && !matches!(dataset, Dataset::Volume(_)) {
            return Err(Error::ExpectedVolume);
        }
        let id = (source.0, snapshot);
        if self.snapshots.contains_key(&id) {
            return Err(Error::SnapshotExists);
        }
        if self.snapshots.len() >= Tree::VolumeSnapshots.limit() {
            return Err(Error::ProfileLimit);
        }
        let mut table = self.snapshots.clone();
        table.insert(id, (capture, dataset.clone()));
        encode_snapshots(&table)
    }
}
impl LocalPool {
    pub(super) fn held_volume_snapshot(
        &self,
        source: DatasetId,
        snapshot: [u8; 16],
    ) -> Result<(RootStamp, Option<NonZeroU64>), Error> {
        self.member.require_writer()?;
        let (stamp, roots) = self.member.head.ok_or(Error::NoPublishedRoot)?;
        // The admitted writer pins this confirmed root under its lock. Verify
        // the frame named by that root; do not walk payloads, flush pending
        // intents, or interpret a fenced head as recovered state.
        self.member.reader().with_frame(&roots.lifecycle, |bytes| {
            if bytes.get(10..12) != Some(&(Tree::VolumeSnapshots as u16).to_le_bytes()) {
                return if Tree::Lifecycle.rows(bytes)?.next().is_none() {
                    Ok((stamp, None))
                } else {
                    Err(Error::InvalidLeaf)
                };
            }
            let rows = Tree::VolumeSnapshots.rows(bytes)?;
            if rows.len() == 0 {
                return Err(Error::InvalidLeaf);
            }
            for row in rows {
                if row[..16] == source.0 && row[16..32] == snapshot {
                    let captured = NonZeroU64::new(u64_at(row, 32))
                        .filter(|g| g.get() < roots.lifecycle.frame.key.version)
                        .ok_or(Error::InvalidLeaf)?;
                    valid_capacity(u64_at(row, 40))?;
                    return Ok((stamp, Some(captured)));
                }
            }
            Ok((stamp, None))
        })?
    }

    pub fn snapshot_volume_offline(
        path: &Path,
        member: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        source: DatasetId,
        snapshot: [u8; 16],
    ) -> Result<RootStamp, Error> {
        Self::capture(path, member, expectation.into(), source, snapshot, true)
    }
    pub fn snapshot_dataset_offline(
        path: &Path,
        member: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        source: DatasetId,
        snapshot: [u8; 16],
    ) -> Result<RootStamp, Error> {
        Self::capture(path, member, expectation.into(), source, snapshot, false)
    }
    fn capture(
        path: &Path,
        member: MemberIdentity,
        expectation: RootExpectation,
        source: DatasetId,
        snapshot: [u8; 16],
        volume_only: bool,
    ) -> Result<RootStamp, Error> {
        let (mut owner, bytes) = Self::import_using(
            path,
            member,
            expectation,
            2,
            |view| {
                // The takeover publishes this same source as our immediate predecessor.
                let capture = view
                    .stamp()
                    .generation
                    .checked_add(1)
                    .ok_or(Error::RootGenerationExhausted)?;
                view.capture_leaf(source, snapshot, volume_only, capture)
            },
            Ok,
            JoinedMember::new,
            JoinedMember::publish_root,
        )?;
        let g = owner.revision()?;
        owner.publish_capture(&bytes, g)
    }
    pub(super) fn capture_attached(
        &mut self,
        source: DatasetId,
        snapshot: [u8; 16],
        expected: NonZeroU64,
    ) -> Result<RootStamp, Error> {
        // A caller pins the held checkpoint. Under the same exclusive owner,
        // reject stale callers before draining, then capture the checkpoint
        // that includes the owner's acknowledged writes.
        let current = self.member.head.ok_or(Error::NoPublishedRoot)?.0.generation;
        if !include!("capture_generation.in") {
            return Err(Error::RootStampMismatch);
        }
        if self.intent.is_some() {
            self.recover_held()?
                .capture_leaf(source, snapshot, true, current)?;
        }
        let (bytes, g, retained) = self.inspect_edit(|view| {
            view.capture_leaf(source, snapshot, true, view.stamp().generation)
        })?;
        let bytes = bytes?;
        self.reserve_marked(2, retained)?;
        self.publish_capture(&bytes, g)
    }
    fn publish_capture(&mut self, bytes: &[u8], g: NonZeroU64) -> Result<RootStamp, Error> {
        let catalog = self.member.head.ok_or(Error::NoPublishedRoot)?.1.catalog;
        let pool = self.member.member.identity.pool;
        let lifecycle = self
            .member
            .persist_frame(PoolTree::Lifecycle.key(pool, g), bytes)?;
        let stamp = self.publish_trees(catalog, lifecycle, g)?;
        self.confirm_snapshot_publication(stamp)
    }

    pub fn rollback_volume_offline(
        path: &Path,
        member: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        source: DatasetId,
        snapshot: [u8; 16],
    ) -> Result<RootStamp, Error> {
        let (mut owner, volume) = Self::import_using(
            path,
            member,
            expectation,
            2,
            |view| {
                view.snapshots
                    .get(&(source.0, snapshot))
                    .ok_or(Error::SnapshotNotFound)
                    .and_then(|(_, d)| match d {
                        Dataset::Volume(v) => Ok(v.clone()),
                        _ => Err(Error::ExpectedVolume),
                    })
            },
            Ok,
            JoinedMember::new,
            JoinedMember::publish_root,
        )?;
        let mut edit = owner.begin_edit()?;
        edit.catalog.insert(source.0, Dataset::Volume(volume));
        let stamp = owner.commit(edit)?;
        owner.confirm_snapshot_publication(stamp)
    }
    fn confirm_snapshot_publication(&mut self, stamp: RootStamp) -> Result<RootStamp, Error> {
        self.recover_held()
            .map(|view| view.stamp())
            .inspect_err(|_| self.member.fence())
            .map_err(|cause| Error::SnapshotUnconfirmed {
                published: stamp,
                cause: Box::new(cause),
            })
    }
}

#[cfg(test)]
mod intent_capture_tests {
    use super::*;

    #[test]
    fn capture_from_the_held_checkpoint_includes_acknowledged_intents() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("member");
        let id = MemberIdentity {
            pool: [1; 16],
            member: [2; 16],
        };
        let dataset = DatasetId([3; 16]);
        let snapshot = [4; 16];
        let mut pool = LocalPool::create_replayable(&path, id, 4 << 20).unwrap();
        pool.create_volume(dataset, 32768).unwrap();
        pool.write_volume(dataset, 0, &[0x21; 4096]).unwrap();
        let expected = pool.view().unwrap().stamp().generation;
        pool.log_volume_write(dataset, 0, &[0xb1; 4096]).unwrap();
        assert!(matches!(
            pool.capture_attached(dataset, snapshot, expected.checked_add(1).unwrap()),
            Err(Error::RootStampMismatch)
        ));
        assert!(pool.intent.is_some());
        let stamp = pool.capture_attached(dataset, snapshot, expected).unwrap();
        pool.write_volume(dataset, 0, &[0x54; 4096]).unwrap();
        drop(pool);
        let reader = MemberReader::open(&path, id).unwrap();
        let view = reader.recover_pool(stamp.generation.get()).unwrap();
        assert_eq!(
            view.read_volume_snapshot(dataset, snapshot, 0, 4096)
                .unwrap(),
            [0xb1; 4096]
        );
        assert_eq!(view.read_volume(dataset, 0, 4096).unwrap(), [0x54; 4096]);
    }
}
