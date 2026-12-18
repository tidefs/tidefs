// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use super::*;

/// One committed capture, independent of the current catalog path or export.
pub struct VolumeScrub {
    pin: VolumeReadPin,
    placement: VolumeScrubPlacement,
    geometry: VolumeGeometry,
    pending: Vec<(u8, u64, ImmutableObjectRef)>,
    payloads: Vec<volume_ranges::Span>,
    read_packed_payload: bool,
    report: VolumeScrubReport,
}

/// Counts verified references; the same payload in different leaves can count twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VolumeScrubReport {
    pub snapshot_generation: Option<u64>,
    pub volume_generation: u64,
    pub map_nodes: u64,
    pub span_leaves: u64,
    pub payloads: u64,
}

/// A local rollback keeps the exact current and retained roots it observed.
pub struct VolumeRollbackCheck {
    live: DatasetRootRef,
    retained: CapturedVolumeCheck,
}

/// The exact source and destination admitted before a live clone scan.
pub struct VolumeCloneCheck {
    admission: VolumeCloneAdmission,
    retained: CapturedVolumeCheck,
}

struct CapturedVolumeCheck {
    reference: DatasetRootRef,
    scrub: VolumeScrub,
    complete: bool,
}

impl CapturedVolumeCheck {
    fn step(&mut self, runtime: &PoolRuntime) -> Result<bool> {
        self.complete = false;
        self.complete = self.scrub.step(runtime)?.is_some();
        Ok(self.complete)
    }

    fn require_exact(&self, runtime: &PoolRuntime, reference: DatasetRootRef) -> Result<()> {
        if !self.complete {
            return Err(PoolRuntimeError::InvalidSnapshot("retained snapshot verification is incomplete"));
        }
        self.scrub.verify_owner_and_placement(runtime)?;
        if self.reference != reference {
            return Err(PoolRuntimeError::InvalidSnapshot("snapshot changed during retained data verification"));
        }
        Ok(())
    }
}

impl VolumeRollbackCheck {
    /// Check one bounded scrub turn; completion alone cannot select a root.
    pub fn step(&mut self, runtime: &PoolRuntime) -> Result<bool> {
        self.retained.step(runtime)
    }
}

impl VolumeCloneCheck {
    /// Check one bounded scrub turn; completion alone cannot create a clone.
    pub fn step(&mut self, runtime: &PoolRuntime) -> Result<bool> {
        self.retained.step(runtime)
    }
}

impl PoolRuntime {
    fn capture_volume_check(
        &self, reference: DatasetRootRef, snapshot: &SnapshotRoot, volume: VolumeRoot,
    ) -> Result<CapturedVolumeCheck> {
        Ok(CapturedVolumeCheck {
            reference,
            scrub: self.begin_captured_volume_snapshot_scrub(reference, snapshot, volume)?,
            complete: false,
        })
    }

    /// Capture the exact rollback target without starting a publication.
    pub fn begin_live_volume_rollback(&self, path: &str) -> Result<VolumeRollbackCheck> {
        self.ensure_volume_rollback_publishable()?;
        let roots = self.volume_snapshot_rollback_roots(path)?;
        Ok(VolumeRollbackCheck {
            live: roots.current.committed_reference,
            retained: self.capture_volume_check(
                roots.snapshot_reference, &roots.snapshot_root, roots.captured_root,
            )?,
        })
    }

    /// Select only the complete capture and only if the serving owner,
    /// placement, retained identity and live predecessor still agree.
    pub fn select_live_volume_rollback(
        &mut self, path: &str, check: VolumeRollbackCheck,
    ) -> Result<VolumeSnapshotRestoreResult> {
        let roots = self.checked_live_rollback_roots(path, &check)?;
        self.select_volume_rollback(path, roots, false)
    }

    /// Check that the completed rollback still names the admitted roots before
    /// allowing a mounted owner to retire unrelated history.
    pub fn check_live_volume_rollback(&self, path: &str, check: &VolumeRollbackCheck) -> Result<()> {
        self.checked_live_rollback_roots(path, check).map(|_| ())
    }

    fn checked_live_rollback_roots(&self, path: &str, check: &VolumeRollbackCheck) -> Result<VolumeRollbackRoots> {
        self.ensure_volume_rollback_publishable()?;
        let roots = self.volume_snapshot_rollback_roots(path)?;
        check.retained.require_exact(self, roots.snapshot_reference)?;
        if roots.current.committed_reference != check.live {
            return Err(PoolRuntimeError::InvalidSnapshot("live predecessor changed during snapshot verification; retry rollback"));
        }
        Ok(roots)
    }

    /// Pin the exact source graph before yielding between live clone turns.
    pub fn begin_live_volume_clone(&self, clone: &str, source: &str) -> Result<VolumeCloneCheck> {
        self.ensure_volume_clone_publishable()?;
        let roots = self.volume_clone_roots(clone, source)?;
        Ok(VolumeCloneCheck {
            admission: roots.admission,
            retained: self.capture_volume_check(
                roots.admission.snapshot_reference, &roots.snapshot, roots.captured,
            )?,
        })
    }

    /// Recheck the complete source capture and destination before writing
    /// any administrative history checkpoint.
    pub fn check_live_volume_clone(&self, clone: &str, source: &str, check: &VolumeCloneCheck) -> Result<()> {
        let prepared = self.prepare_checked_live_volume_clone(clone, source, check)?;
        self.validate_root_candidate(&prepared.next)
    }

    /// Create only from the verified graph and the currently admitted parent.
    pub fn select_live_volume_clone(
        &mut self, clone: &str, source: &str, check: VolumeCloneCheck,
    ) -> Result<VolumeCloneSummary> {
        let prepared = self.prepare_checked_live_volume_clone(clone, source, &check)?;
        self.publish_volume_clone(prepared)
    }

    fn prepare_checked_live_volume_clone(
        &self, clone: &str, source: &str, check: &VolumeCloneCheck,
    ) -> Result<PreparedVolumeClone> {
        self.ensure_volume_clone_publishable()?;
        let roots = self.volume_clone_roots(clone, source)?;
        check.retained.require_exact(self, roots.admission.snapshot_reference)?;
        check.admission.require_exact(roots.admission)?;
        self.prepare_volume_clone(clone, source, roots)
    }

    /// Check every current placement target of a captured immutable root.
    pub fn verify_scrub_root(&self, reference: DatasetRootRef) -> Result<()> {
        if self.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        VolumeScrubPlacement::capture(&self.pool).verify_root(&self.pool, reference)
    }

    /// Resolve and pin a committed snapshot by its exact path. `None` means
    /// the named source is a filesystem and its engine owns verification.
    pub fn begin_volume_snapshot_scrub(&self, path: &str) -> Result<Option<VolumeScrub>> {
        if self.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        let source = volume_snapshot_source_path(path)?;
        let id = self.root.catalog.lookup(source)?;
        if self
            .root
            .catalog
            .get_by_id(&id)
            .is_some_and(|entry| entry.2 == DatasetType::Filesystem)
        {
            return Ok(None);
        }
        let (_, reference, snapshot) = self.open_volume_snapshot(path)?;
        let (_, volume) = self.validate_volume_snapshot(path, reference, &snapshot)?;
        self.begin_captured_volume_snapshot_scrub(reference, &snapshot, volume)
            .map(Some)
    }

    pub(super) fn verify_complete_volume_snapshot(
        &self,
        reference: DatasetRootRef,
        snapshot: &SnapshotRoot,
        volume: VolumeRoot,
    ) -> Result<()> {
        let mut scrub = self.begin_captured_volume_snapshot_scrub(reference, snapshot, volume)?;
        while scrub.step(self)?.is_none() {}
        Ok(())
    }

    fn begin_captured_volume_snapshot_scrub(
        &self,
        reference: DatasetRootRef,
        snapshot: &SnapshotRoot,
        volume: VolumeRoot,
    ) -> Result<VolumeScrub> {
        let placement = VolumeScrubPlacement::capture(&self.pool);
        placement.verify_root(&self.pool, reference)?;
        placement.verify_root(&self.pool, snapshot.source_reference)?;
        let pin = VolumeReadPin::new(&self.volume_read_pins, snapshot.source_reference)?;
        Ok(VolumeScrub::new(pin, placement, volume, Some(snapshot.snapshot_generation)))
    }

    /// Capture one authenticated committed local volume root, independent of
    /// any active export and its uncommitted ranges.
    pub fn begin_volume_scrub(&self, path: &str) -> Result<VolumeScrub> {
        if self.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        let volume = self.open_volume(path)?;
        if self.external_mutation_deadline.is_some()
            || self.root.replicated_volume.is_some_and(|binding| binding.dataset == volume.dataset_id)
        {
            return Err(PoolRuntimeError::InvalidVolume("scrub requires a local volume owner"));
        }
        let placement = VolumeScrubPlacement::capture(&self.pool);
        placement.verify_root(&self.pool, volume.committed_reference)?;
        Ok(VolumeScrub::new(volume.read_pin, placement, volume.root, None))
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum VolumeScrubPlacement {
    Singleton(u64),
    Mirror(u64),
    MultiReplica(u64, PoolRedundancyPolicy),
    Erasure(u64, PoolRedundancyPolicy),
}

impl VolumeScrubPlacement {
    fn capture(pool: &Pool) -> Self {
        match pool.redundancy_policy() {
            PoolRedundancyPolicy::Replicated { copies: 1 } => Self::Singleton(pool.placement_epoch()),
            PoolRedundancyPolicy::Replicated { copies: 2 } => Self::Mirror(pool.placement_epoch()),
            policy @ PoolRedundancyPolicy::Replicated { .. } => Self::MultiReplica(pool.placement_epoch(), policy),
            policy @ PoolRedundancyPolicy::Erasure { .. } => Self::Erasure(pool.placement_epoch(), policy),
        }
    }

    fn verify_root(self, pool: &Pool, reference: DatasetRootRef) -> Result<()> {
        self.load(pool, ImmutableObjectRef {
            object_key: reference.object_key,
            digest: reference.digest,
        })?;
        Ok(())
    }

    fn load(self, pool: &Pool, reference: ImmutableObjectRef) -> Result<Vec<u8>> {
        match self {
            Self::Singleton(_) => {
                let (payload, receipt) = pool
                    .get_with_current_receipt(DeviceIoClass::Data, reference.object_key)?
                    .ok_or(PoolRuntimeError::CorruptRoot("scrub found no current placement receipt"))?;
                if receipt.policy != (PoolRedundancyPolicy::Replicated { copies: 1 })
                    || receipt.payload_digest != reference.digest
                {
                    return Err(PoolRuntimeError::CorruptRoot(
                        "scrub placement receipt does not match the captured object's digest and layout",
                    ));
                }
                Ok(payload)
            }
            Self::Mirror(_) => Ok(pool.read_verified_mirror_payload(reference.object_key, reference.digest)?),
            Self::MultiReplica(..) => Ok(pool.read_verified_multi_replica_payload(reference.object_key, reference.digest)?),
            Self::Erasure(..) => Ok(pool.read_verified_erasure_payload(reference.object_key, reference.digest)?),
        }
    }
}

impl VolumeScrub {
    fn new(
        pin: VolumeReadPin,
        placement: VolumeScrubPlacement,
        volume: VolumeRoot,
        snapshot_generation: Option<u64>,
    ) -> Self {
        let level = volume.geometry.map_level() + 1;
        Self {
            pin,
            placement,
            geometry: volume.geometry,
            pending: volume.map_root.into_iter().map(|root| (level, 0, root)).collect(),
            payloads: Vec::new(),
            read_packed_payload: false,
            report: VolumeScrubReport {
                snapshot_generation,
                volume_generation: volume.generation,
                ..VolumeScrubReport::default()
            },
        }
    }

    fn verify_owner_and_placement(&self, runtime: &PoolRuntime) -> Result<()> {
        if !Arc::ptr_eq(&self.pin.owner, &runtime.volume_read_pins) {
            return Err(PoolRuntimeError::InvalidVolume(
                "scrub belongs to a different Pool owner",
            ));
        }
        if runtime.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        if VolumeScrubPlacement::capture(&runtime.pool) != self.placement {
            return Err(PoolRuntimeError::InvalidVolume(
                "placement changed during volume scrub; retry the scrub",
            ));
        }
        Ok(())
    }

    /// Check one metadata object or at most eight payloads per owner turn.
    /// A failed turn is terminal: the failing reference is not consumed.
    pub fn step(&mut self, runtime: &PoolRuntime) -> Result<Option<VolumeScrubReport>> {
        self.verify_owner_and_placement(runtime)?;
        let load = |reference| self.placement.load(&runtime.pool, reference);
        if !self.payloads.is_empty() {
            for _ in 0..8 {
                let Some(&span) = self.payloads.last() else {
                    break;
                };
                if span.pack_page.is_some() {
                    load_volume_span(&runtime.pool, span)?;
                    self.read_packed_payload = true;
                } else {
                    check_volume_span_length(span, load(span.reference)?)?;
                }
                self.payloads.pop();
                self.report.payloads += 1;
            }
        } else if let Some(&(level, index, reference)) = self.pending.last() {
            if level == 0 {
                let spans = volume_ranges::decode(&load(reference)?)?;
                let base = index * u64::from(volume_ranges::BLOCKS);
                if spans
                    .iter()
                    .any(|span| base + u64::from(span.end()) > self.geometry.block_count())
                {
                    return Err(PoolRuntimeError::InvalidVolume(
                        "scrub span exceeds volume capacity",
                    ));
                }
                self.pending.pop();
                self.payloads = distinct_volume_payloads(spans).collect();
                self.report.span_leaves += 1;
            } else {
                let map_level = level - 1;
                let node = decode_volume_map_at_level(&load(reference)?, map_level)?;
                let children = node.children.iter().rev().map(|(&digit, &child)| {
                    (
                        map_level,
                        index | (u64::from(digit) << (u32::from(map_level) * 8)),
                        child,
                    )
                });
                if children
                    .clone()
                    .any(|(_, index, _)| index >= self.geometry.chunk_count())
                {
                    return Err(PoolRuntimeError::InvalidVolume(
                        "scrub map exceeds volume capacity",
                    ));
                }
                self.pending.pop();
                self.pending.extend(children);
                self.report.map_nodes += 1;
            }
        }
        if !self.pending.is_empty() || !self.payloads.is_empty() {
            return Ok(None);
        }
        if self.read_packed_payload {
            #[cfg(target_os = "linux")]
            runtime.pool.verify_named_pack_directory()?;
        }
        Ok(Some(self.report))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_scrub_pins_one_root_across_dirty_ranges_and_a_later_commit() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut owner, "vol", 42);
        let mut volume = owner.open_volume_export("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x47; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let captured = volume.root.generation;
        let tail = u64::from(volume_ranges::BLOCKS);
        volume.write_blocks(&owner, tail, &[0x58; 4096]).unwrap();
        let mut scrub = owner.begin_volume_scrub("vol").unwrap();
        assert_eq!(scrub.step(&owner).unwrap(), None);
        volume.flush(&mut owner).unwrap();
        assert!(volume.root.generation > captured);
        let report = loop {
            if let Some(report) = scrub.step(&owner).unwrap() {
                break report;
            }
        };
        assert_eq!(report.snapshot_generation, None);
        assert_eq!(report.volume_generation, captured);
        assert_eq!((report.span_leaves, report.payloads), (1, 1));
        assert_eq!(volume.read_blocks(&owner, tail, 1).unwrap(), [0x58; 4096]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn offline_rollback_rechecks_payload_after_successful_preflight() {
        use std::{fs::OpenOptions, os::unix::fs::FileExt};

        let dir = tempfile::tempdir().unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        let id = crate::tests::create_volume(&mut owner, "vol", 42);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x47; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let leaf = lookup_volume_map(&owner.pool, volume.root.map_root, volume.geometry().map_level(), 0)
            .unwrap().unwrap();
        let key = volume_leaf_spans(&owner.pool, leaf).unwrap()[0].reference.object_key;
        let offset = owner.pool.raw_primary_store().location_of(key).unwrap().payload_offset;
        drop(volume);
        owner.create_volume_snapshot("vol@saved").unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x58; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        drop(volume);
        owner.check_volume_snapshot_rollback("vol@saved").unwrap();

        let generation = owner.generation();
        let current = *owner.dataset_root(id).unwrap();
        let frontier = owner.pool.raw_member_next_records();
        let file = OpenOptions::new().read(true).write(true).open(dir.path().join("device.img")).unwrap();
        let mut original = [0];
        file.read_exact_at(&mut original, offset).unwrap();
        file.write_all_at(&[original[0] ^ 1], offset).unwrap();
        file.sync_all().unwrap();
        let result = owner.restore_offline_volume_snapshot("vol@saved");
        file.write_all_at(&original, offset).unwrap();
        file.sync_all().unwrap();

        assert!(result.is_err(), "offline rollback selected a damaged payload");
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.dataset_root(id), Some(&current));
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert!(!owner.publication_requires_reopen());
        owner.restore_offline_volume_snapshot("vol@saved").unwrap();
        assert_eq!(owner.open_volume("vol").unwrap().read_blocks(&owner, 0, 1).unwrap(), [0x47; 4096]);
    }

    #[test]
    fn live_rollback_rejects_an_incomplete_scan_and_a_changed_predecessor() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        let id = crate::tests::create_volume(&mut owner, "vol", 42);
        let write = |owner: &mut PoolRuntime, byte| {
            let mut volume = owner.open_volume("vol").unwrap();
            volume.write_blocks(owner, 0, &[byte; 4096]).unwrap();
            volume.flush(owner).unwrap();
        };
        let path = "vol@saved";
        write(&mut owner, 0x47);
        owner.create_volume_snapshot(path).unwrap();
        write(&mut owner, 0x58);

        let mut check = owner.begin_live_volume_rollback(path).unwrap();
        assert!(!check.step(&owner).unwrap());
        let before = *owner.dataset_root(id).unwrap();
        let frontier = owner.pool.raw_member_next_records();
        assert!(owner.select_live_volume_rollback(path, check).is_err());
        assert_eq!(owner.dataset_root(id), Some(&before));
        assert_eq!(owner.pool.raw_member_next_records(), frontier);

        let mut check = owner.begin_live_volume_rollback(path).unwrap();
        while !check.step(&owner).unwrap() {}
        write(&mut owner, 0x69);
        let before = *owner.dataset_root(id).unwrap();
        let frontier = owner.pool.raw_member_next_records();
        assert!(owner.select_live_volume_rollback(path, check).is_err());
        assert_eq!(owner.dataset_root(id), Some(&before));
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert_eq!(owner.open_volume("vol").unwrap().read_blocks(&owner, 0, 1).unwrap(), [0x69; 4096]);

        owner.restore_volume_snapshot(path).unwrap();
        assert_eq!(owner.open_volume("vol").unwrap().read_blocks(&owner, 0, 1).unwrap(), [0x47; 4096]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn admitted_clone_rechecks_payload_before_publication() {
        use std::{fs::OpenOptions, os::unix::fs::FileExt};

        let dir = tempfile::tempdir().unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut owner, "vol", 42);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x47; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let leaf = lookup_volume_map(&owner.pool, volume.root.map_root, volume.geometry().map_level(), 0)
            .unwrap().unwrap();
        let key = volume_leaf_spans(&owner.pool, leaf).unwrap()[0].reference.object_key;
        let offset = owner.pool.raw_primary_store().location_of(key).unwrap().payload_offset;
        drop(volume);
        owner.create_volume_snapshot("vol@saved").unwrap();
        let admitted = owner.check_volume_clone_creation("copy", "vol@saved").unwrap();

        let generation = owner.generation();
        let frontier = owner.pool.raw_member_next_records();
        let file = OpenOptions::new().read(true).write(true).open(dir.path().join("device.img")).unwrap();
        let mut original = [0];
        file.read_exact_at(&mut original, offset).unwrap();
        file.write_all_at(&[original[0] ^ 1], offset).unwrap();
        file.sync_all().unwrap();
        let refused = owner.create_admitted_volume_clone("copy", "vol@saved", admitted);
        file.write_all_at(&original, offset).unwrap();
        file.sync_all().unwrap();
        assert!(refused.is_err());
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert!(!owner.dataset_catalog().contains("copy"));
        owner.create_admitted_volume_clone("copy", "vol@saved", admitted).unwrap();
        assert_eq!(owner.open_volume("copy").unwrap().read_blocks(&owner, 0, 1).unwrap(), [0x47; 4096]);
    }

    #[test]
    fn live_clone_requires_the_complete_capture_and_the_same_snapshot_and_parent() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut owner, "vol", 42);
        let parent = |owner: &mut PoolRuntime, byte| {
            owner.create_dataset_with_root(
                "parent", DatasetId::from_bytes([byte; 16]), DatasetType::Filesystem, Vec::new(),
                DatasetFlags::NONE, SyncGuarantee::Local, 1, b"filesystem-root",
            ).unwrap();
        };
        let write = |owner: &mut PoolRuntime, byte| {
            let mut volume = owner.open_volume("vol").unwrap();
            volume.write_blocks(owner, 0, &[byte; 4096]).unwrap();
            volume.flush(owner).unwrap();
        };
        let (snapshot, clone) = ("vol@saved", "parent/copy");
        let refused = |owner: &mut PoolRuntime, check| {
            let generation = owner.generation();
            let frontier = owner.pool.raw_member_next_records();
            assert!(owner.select_live_volume_clone(clone, snapshot, check).is_err());
            assert_eq!(owner.generation(), generation);
            assert_eq!(owner.pool.raw_member_next_records(), frontier);
            assert!(!owner.dataset_catalog().contains(clone));
        };
        parent(&mut owner, 43);
        write(&mut owner, 0x47);
        owner.create_volume_snapshot(snapshot).unwrap();
        let mut check = owner.begin_live_volume_clone(clone, snapshot).unwrap();
        assert!(!check.step(&owner).unwrap());
        refused(&mut owner, check);

        let mut check = owner.begin_live_volume_clone(clone, snapshot).unwrap();
        while !check.step(&owner).unwrap() {}
        owner.destroy_volume_snapshot(snapshot).unwrap();
        write(&mut owner, 0x58);
        owner.create_volume_snapshot(snapshot).unwrap();
        refused(&mut owner, check);

        let mut check = owner.begin_live_volume_clone(clone, snapshot).unwrap();
        while !check.step(&owner).unwrap() {}
        owner.rename_dataset("parent", "old-parent").unwrap();
        parent(&mut owner, 44);
        refused(&mut owner, check);

        let mut check = owner.begin_live_volume_clone(clone, snapshot).unwrap();
        while !check.step(&owner).unwrap() {}
        write(&mut owner, 0x69);
        owner.select_live_volume_clone(clone, snapshot, check).unwrap();
        assert_eq!(owner.open_volume(clone).unwrap().read_blocks(&owner, 0, 1).unwrap(), [0x58; 4096]);
    }

    #[test]
    fn deleted_snapshot_scrub_finishes_the_exact_pinned_tree() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = crate::tests::runtime(dir.path());
        crate::tests::create_volume(&mut owner, "vol", 42);
        owner
            .resize_volume("vol", 257 * VOLUME_CHUNK_SIZE as u64)
            .unwrap();
        let tail = 256 * u64::from(volume_ranges::BLOCKS);
        let mut volume = owner.open_volume("vol").unwrap();
        let old_page = vec![0x47; 4096];
        volume.write_blocks(&owner, 0, &old_page).unwrap();
        volume.write_blocks(&owner, tail, &old_page).unwrap();
        volume.flush(&mut owner).unwrap();
        drop(volume);
        let old = owner.create_volume_snapshot("vol@old").unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        let new_page = vec![0x58; 4096];
        volume.write_blocks(&owner, 0, &new_page).unwrap();
        volume.write_blocks(&owner, tail, &new_page).unwrap();
        volume.flush(&mut owner).unwrap();

        let mut scrub = owner
            .begin_volume_snapshot_scrub("vol@old")
            .unwrap()
            .unwrap();
        assert_eq!(scrub.step(&owner).unwrap(), None);
        owner.destroy_volume_snapshot("vol@old").unwrap();
        assert!(owner.begin_volume_snapshot_scrub("vol@old").is_err());
        let report = loop {
            if let Some(report) = scrub.step(&owner).unwrap() {
                break report;
            }
        };
        assert_eq!(report.snapshot_generation, Some(old.snapshot_generation));
        assert_eq!(report.volume_generation, old.source_generation);
        assert_eq!(
            (report.map_nodes, report.span_leaves, report.payloads),
            (3, 2, 2)
        );
        assert_eq!(volume.read_blocks(&owner, tail, 1).unwrap(), new_page);
    }
}
