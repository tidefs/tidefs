// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use super::*;

/// One committed capture, independent of the current catalog path or export.
pub struct VolumeSnapshotScrub {
    pin: VolumeReadPin,
    geometry: VolumeGeometry,
    pending: Vec<(u8, u64, ImmutableObjectRef)>,
    payloads: Vec<volume_ranges::Span>,
    report: VolumeSnapshotScrubReport,
}

/// Counts verified references; the same payload in different leaves can count twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VolumeSnapshotScrubReport {
    pub snapshot_generation: u64,
    pub volume_generation: u64,
    pub map_nodes: u64,
    pub span_leaves: u64,
    pub payloads: u64,
}

impl PoolRuntime {
    /// Resolve and pin a committed snapshot by its exact path. `None` means
    /// the named source is a filesystem and its engine owns verification.
    pub fn begin_volume_snapshot_scrub(&self, path: &str) -> Result<Option<VolumeSnapshotScrub>> {
        if self.publication_requires_reopen {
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
        let level = volume.geometry.map_level() + 1;
        Ok(Some(VolumeSnapshotScrub {
            pin: VolumeReadPin::new(&self.volume_read_pins, snapshot.source_reference)?,
            geometry: volume.geometry,
            pending: volume
                .map_root
                .into_iter()
                .map(|root| (level, 0, root))
                .collect(),
            payloads: Vec::new(),
            report: VolumeSnapshotScrubReport {
                snapshot_generation: snapshot.snapshot_generation,
                volume_generation: volume.generation,
                ..VolumeSnapshotScrubReport::default()
            },
        }))
    }
}

impl VolumeSnapshotScrub {
    /// Check one metadata object or at most eight payloads per owner turn.
    /// A failed turn is terminal: the failing reference is not consumed.
    pub fn step(&mut self, runtime: &PoolRuntime) -> Result<Option<VolumeSnapshotScrubReport>> {
        if !Arc::ptr_eq(&self.pin.owner, &runtime.volume_read_pins) {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "scrub belongs to a different Pool owner",
            ));
        }
        if runtime.publication_requires_reopen {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        if !self.payloads.is_empty() {
            for _ in 0..8 {
                let Some(&span) = self.payloads.last() else {
                    break;
                };
                load_volume_span(&runtime.pool, span)?;
                self.payloads.pop();
                self.report.payloads += 1;
            }
        } else if let Some(&(level, index, reference)) = self.pending.last() {
            if level == 0 {
                let spans = volume_leaf_spans(&runtime.pool, reference)?;
                let base = index * u64::from(volume_ranges::BLOCKS);
                if spans
                    .iter()
                    .any(|span| base + u64::from(span.end()) > self.geometry.block_count())
                {
                    return Err(PoolRuntimeError::InvalidSnapshot(
                        "retained span exceeds volume capacity",
                    ));
                }
                self.pending.pop();
                self.payloads = distinct_volume_payloads(spans).collect();
                self.report.span_leaves += 1;
            } else {
                let map_level = level - 1;
                let node = load_volume_map_node(&runtime.pool, reference, map_level)?;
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
                    return Err(PoolRuntimeError::InvalidSnapshot(
                        "retained map exceeds volume capacity",
                    ));
                }
                self.pending.pop();
                self.pending.extend(children);
                self.report.map_nodes += 1;
            }
        }
        Ok((self.pending.is_empty() && self.payloads.is_empty()).then_some(self.report))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(report.snapshot_generation, old.snapshot_generation);
        assert_eq!(report.volume_generation, old.source_generation);
        assert_eq!(
            (report.map_nodes, report.span_leaves, report.payloads),
            (3, 2, 2)
        );
        assert_eq!(volume.read_blocks(&owner, tail, 1).unwrap(), new_page);
    }
}
