// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Immutable snapshots of individual volumes, scoped by (source, snapshot ID).
use super::*;

type Id = ([u8; 16], [u8; 16]);
pub(super) type Snapshots = BTreeMap<Id, (NonZeroU64, Volume)>;

impl Walk<'_> {
    // Only volume edges, derived from the source ID and logical ordinal, may
    // share. A matching address alone is not evidence of a shared frame.
    pub(super) fn volume_frame(&mut self, p: FramePlacement) -> Result<bool, Error> {
        if self.seen.contains(&p.offset) {
            return if self.retained.places.get(&p.offset) == Some(&p) {
                Ok(false)
            } else {
                Err(Error::InvalidAllocation)
            };
        }
        self.live(p)?;
        Ok(true)
    }

    pub(super) fn snapshots(
        &mut self,
        root: RecoveredRoot,
        catalog: &Catalog,
        prior: Option<&PoolView<'_>>,
    ) -> Result<Snapshots, Error> {
        let leaf = root.roots.lifecycle;
        let bytes = self.reader.read_frame(&leaf)?;
        let mut table = Snapshots::new();
        // The genesis lifecycle leaf is empty. Nonempty intents are not snapshots.
        if bytes.get(10..12) == Some(&(Tree::VolumeSnapshots as u16).to_le_bytes()) {
            for row in Tree::VolumeSnapshots.rows(&bytes)? {
                let source = DatasetId(row[0..16].try_into().unwrap());
                let id = (source.0, row[16..32].try_into().unwrap());
                let captured = NonZeroU64::new(u64_at(row, 32)).ok_or(Error::InvalidLeaf)?;
                let capacity = u64_at(row, 40);
                valid_capacity(capacity)?;
                if captured.get() >= leaf.frame.key.version
                    || table.last_key_value().is_some_and(|(k, _)| *k >= id)
                    || !matches!(catalog.get(&source.0), Some(Dataset::Volume(_)))
                {
                    return Err(Error::InvalidLeaf);
                }
                let manifest = decode_ref(&row[48..], self.reader.identity, captured.get(), |v| {
                    key(source, Kind::Metadata, 0, v)
                })?;
                if let Some(view) = prior {
                    let expected = match view.snapshots.get(&id) {
                        Some((g, v)) if *g == captured => v,
                        None if captured == view.root.stamp.generation => {
                            match view.catalog.get(&source.0) {
                                Some(Dataset::Volume(v)) => v,
                                _ => return Err(Error::InvalidLeaf),
                            }
                        }
                        _ => return Err(Error::InvalidLeaf),
                    };
                    if expected.capacity != capacity || expected.manifest != manifest {
                        return Err(Error::InvalidLeaf);
                    }
                }
                table.insert(id, (captured, self.volume(source, capacity, manifest)?));
            }
            if table.is_empty() {
                return Err(Error::InvalidLeaf);
            }
        } else if Tree::Lifecycle.rows(&bytes)?.next().is_some() {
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
    ) -> impl ExactSizeIterator<Item = (DatasetId, [u8; 16], NonZeroU64, u64)> + '_ {
        self.snapshots
            .iter()
            .map(|((src, snap), (g, v))| (DatasetId(*src), *snap, *g, v.capacity))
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
        range(v.capacity, offset, len)?;
        // A hole must be bound to the captured map, not the current catalog.
        if self.reader.read_frame(&self.root.roots.lifecycle)? != encode_snapshots(&self.snapshots)?
            || self.reader.read_frame(&v.manifest)? != encode_map(&v.chunks)?
        {
            return Err(Error::InvalidVolume);
        }
        read_data(v.capacity, offset, len, |q| {
            v.chunks
                .get(&q)
                .map(|p| self.reader.read_frame(p))
                .transpose()
        })
    }
}

fn encode_snapshots(table: &Snapshots) -> Result<Vec<u8>, Error> {
    let mut rows = Vec::new();
    for ((src, snap), (g, v)) in table {
        rows.extend_from_slice(src);
        rows.extend_from_slice(snap);
        rows.extend_from_slice(&g.get().to_le_bytes());
        rows.extend_from_slice(&v.capacity.to_le_bytes());
        push_ref(&mut rows, &v.manifest);
    }
    Tree::VolumeSnapshots.encode(&rows)
}
impl LocalPool {
    pub fn snapshot_volume_offline(
        path: &Path,
        member: MemberIdentity,
        expectation: impl Into<RootExpectation>,
        source: DatasetId,
        snapshot: [u8; 16],
    ) -> Result<RootStamp, Error> {
        let (mut owner, bytes) = Self::import_using(
            path,
            member,
            expectation,
            2,
            |view| {
                let Some(Dataset::Volume(volume)) = view.catalog.get(&source.0) else {
                    return Err(Error::VolumeNotFound);
                };
                let id = (source.0, snapshot);
                if view.snapshots.contains_key(&id) {
                    return Err(Error::SnapshotExists);
                }
                if view.snapshots.len() >= Tree::VolumeSnapshots.limit() {
                    return Err(Error::ProfileLimit);
                }
                // The takeover publishes this same source as our immediate predecessor.
                let capture = view
                    .stamp()
                    .generation
                    .checked_add(1)
                    .ok_or(Error::RootGenerationExhausted)?;
                let mut table = view.snapshots.clone();
                table.insert(id, (capture, volume.clone()));
                encode_snapshots(&table)
            },
            Ok,
            JoinedMember::new,
            JoinedMember::publish_root,
        )?;
        let g = owner.revision()?;
        let catalog = owner.member.head.ok_or(Error::NoPublishedRoot)?.1.catalog;
        let lifecycle = owner
            .member
            .persist_frame(PoolTree::Lifecycle.key(member.pool, g), &bytes)?;
        let stamp = owner.publish_trees(catalog, lifecycle, g)?;
        owner.confirm_snapshot_publication(stamp)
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
                    .map(|(_, v)| v.clone())
                    .ok_or(Error::SnapshotNotFound)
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
        let view = self
            .recover_held()
            .map_err(|cause| Error::SnapshotUnconfirmed {
                published: stamp,
                cause: Box::new(cause),
            })?;
        Ok(view.stamp())
    }
}
