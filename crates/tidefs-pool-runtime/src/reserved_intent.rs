// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Dataset-owned extents in a singleton's reserved raw-member arena.
use super::pool_root_wire::{INTENT_COVERAGE_ROW_BYTES, INTENT_ROW_BYTES, MAX_INTENT_EXTENTS};
use super::{CanonicalPoolRoot, Pool, PoolRuntime, PoolRuntimeError, Result, next_generation};
use std::collections::BTreeMap;
use std::sync::Arc;
use tidefs_dataset_catalog::{DatasetCatalog, DatasetId, DatasetType, LifecycleState};

const ALIGN: u64 = 4096;
// Leave sectors for two future head copies and at least one record sector.
const MIN_EXTENT: u64 = 3 * ALIGN;
// Encode selected activation without colliding with an inactive (zero) row.
const ACTIVATED_EMPTY: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CoveredPrefix {
    pub(super) sequence: u64,
    pub(super) chain: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReservedIntentExtent {
    pub dataset_id: DatasetId,
    pub creation_txg: u64,
    pub member_id: [u8; 16],
    pub offset: u64,
    pub length: u64,
    pub(super) covered: Option<CoveredPrefix>,
}

impl ReservedIntentExtent {
    pub(super) fn permits_successor(&self, next: &Self) -> bool {
        *self == Self { covered: self.covered, ..*next }
            && self.covered.is_none_or(|old| next.covered.is_some_and(|new| {
                new.sequence > old.sequence || new == old
            }))
    }
}

pub(super) type Extents = BTreeMap<DatasetId, ReservedIntentExtent>;

impl PoolRuntime {
    /// Bind one as-yet unused interval to the exact selected filesystem.
    /// Offsets are relative to the admitted arena, not the physical device.
    /// A binding cannot be removed or reassigned until retirement exists.
    #[doc(hidden)]
    pub fn bind_reserved_intent_extent(
        &mut self,
        id: DatasetId,
        creation_txg: u64,
        offset: u64,
        length: u64,
    ) -> Result<ReservedIntentExtent> {
        self.ensure_writable_owner("bind reserved intent extent")?;
        if self.pool.is_read_only() || self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::InvalidFilesystem(
                "intent binding requires a writable Pool and selected catalog",
            ));
        }
        if !is_exact_filesystem(&self.root.catalog, id, creation_txg) {
            return Err(PoolRuntimeError::InvalidFilesystem("intent binding requires the exact active filesystem incarnation"));
        }
        let (member_id, _) = self.pool.reserved_intent_member().ok_or(PoolRuntimeError::InvalidFilesystem(
            "Pool has no reserved intent arena",
        ))?;
        let extent = ReservedIntentExtent { dataset_id: id, creation_txg, member_id, offset, length, covered: None };
        if let Some(old) = self.root.intent_extents.get(&id) {
            return if extent.permits_successor(old) { Ok(*old) } else {
                Err(PoolRuntimeError::InvalidFilesystem("filesystem already owns a different intent extent"))
            };
        }
        let mut next = self.root.clone();
        next.generation = next_generation(next.generation)?;
        Arc::make_mut(&mut next.intent_extents).insert(id, extent);
        self.publish_administrative_root(next)?;
        Ok(extent)
    }

    /// Look up the selected immutable binding, never a staged catalog entry.
    #[doc(hidden)]
    pub fn reserved_intent_extent(&self, id: DatasetId, creation_txg: u64) -> Option<ReservedIntentExtent> {
        self.root.intent_extents.get(&id).copied().filter(|extent| extent.creation_txg == creation_txg)
    }

    /// Read at a dataset-relative offset on the selected retained member.
    #[doc(hidden)]
    pub fn read_reserved_intent(
        &self, id: DatasetId, birth: u64, offset: u64, dst: &mut [u8],
    ) -> Result<()> {
        let (member, position) = self.reserved_intent_position(id, birth, offset, dst.len())?;
        self.pool.read_reserved_intent_arena(member, position, dst)?;
        Ok(())
    }

    /// Stage and sync bytes in the selected extent under the exclusive owner.
    /// This does not select a log head or acknowledge a filesystem operation.
    #[doc(hidden)]
    pub fn write_sync_reserved_intent(
        &mut self, id: DatasetId, birth: u64, offset: u64, bytes: &[u8],
    ) -> Result<()> {
        if self.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        self.ensure_writable_owner("write reserved intent extent")?;
        let (member, position) = self.reserved_intent_position(id, birth, offset, bytes.len())?;
        self.pool.write_sync_reserved_intent_arena(member, position, bytes)?;
        Ok(())
    }

    fn reserved_intent_position(
        &self, id: DatasetId, birth: u64, offset: u64, len: usize,
    ) -> Result<([u8; 16], u64)> {
        self.reserved_intent_extent(id, birth).and_then(|extent| {
            let end = offset.checked_add(len as u64)?;
            (end <= extent.length).then_some((extent.member_id, extent.offset.checked_add(offset)?))
        }).ok_or(PoolRuntimeError::InvalidFilesystem("intent I/O outside the selected dataset extent or incarnation"))
    }
}

fn is_exact_filesystem(catalog: &DatasetCatalog, id: DatasetId, birth: u64) -> bool {
    catalog.get_by_id(&id).is_some_and(|(_, _, kind, creation_txg, _, state)| {
        kind == DatasetType::Filesystem && birth == creation_txg && state == LifecycleState::Active
    })
}

pub(super) fn validate(pool: &Pool, root: &CanonicalPoolRoot) -> Result<()> {
    if root.intent_extents.is_empty() { return Ok(()); }
    let (member, capacity) = pool.reserved_intent_member().ok_or(PoolRuntimeError::CorruptRoot(
        "intent extents have no reserved member arena",
    ))?;
    if root.intent_extents.len() > MAX_INTENT_EXTENTS {
        return Err(PoolRuntimeError::CorruptRoot("too many reserved intent extents"));
    }
    let mut live_births = BTreeMap::new();
    for (_, id, kind, creation_txg, _, state) in root.catalog.list_all() {
        if !root.intent_extents.contains_key(&id) { continue; }
        if kind != DatasetType::Filesystem || state != LifecycleState::Active
            || live_births.insert(id, creation_txg).is_some()
        {
            return Err(PoolRuntimeError::CorruptRoot("intent extent does not have one active filesystem"));
        }
    }
    let mut ranges: Vec<_> = root.intent_extents.values().collect();
    ranges.sort_unstable_by_key(|extent| extent.offset);
    let mut previous_end = 0;
    for extent in ranges {
        if extent.member_id != member || live_births.get(&extent.dataset_id) != Some(&extent.creation_txg) {
            return Err(PoolRuntimeError::CorruptRoot("intent extent does not match the selected member and filesystem incarnation"));
        }
        let end = extent.offset.checked_add(extent.length);
        if extent.offset < previous_end || extent.offset % ALIGN != 0
            || extent.length < MIN_EXTENT || extent.length % ALIGN != 0
            || extent.covered.is_some_and(|cut| cut.sequence > extent.length / ALIGN - 2)
            || end.is_none_or(|end| end > capacity)
        {
            return Err(PoolRuntimeError::CorruptRoot("intent extents overlap or exceed the reserved member arena"));
        }
        previous_end = end.unwrap();
    }
    Ok(())
}

pub(super) fn encode(extents: &Extents, has_coverage: bool, bytes: &mut Vec<u8>) {
    for extent in extents.values() {
        bytes.extend_from_slice(extent.dataset_id.as_bytes());
        bytes.extend_from_slice(&extent.creation_txg.to_le_bytes());
        bytes.extend_from_slice(&extent.member_id);
        bytes.extend_from_slice(&extent.offset.to_le_bytes());
        bytes.extend_from_slice(&extent.length.to_le_bytes());
        if has_coverage {
            let (wire_sequence, chain) = match extent.covered {
                None => (0, [0; 32]),
                Some(CoveredPrefix { sequence: 0, chain }) => (ACTIVATED_EMPTY, chain),
                Some(cut) => (cut.sequence, cut.chain),
            };
            bytes.extend_from_slice(&wire_sequence.to_le_bytes());
            bytes.extend_from_slice(&chain);
        }
    }
}

pub(super) fn decode(bytes: &[u8], has_coverage: bool) -> Result<Extents> {
    let width = if has_coverage { INTENT_COVERAGE_ROW_BYTES } else { INTENT_ROW_BYTES };
    let mut extents = BTreeMap::new();
    let mut previous = None;
    for row in bytes.chunks_exact(width) {
        let id = DatasetId::from_bytes(row[..16].try_into().unwrap());
        if previous.is_some_and(|last| last >= id) {
            return Err(PoolRuntimeError::CorruptRoot("intent extents are not in canonical dataset order"));
        }
        previous = Some(id);
        let mut covered = None;
        if has_coverage {
            let sequence = u64::from_le_bytes(row[56..64].try_into().unwrap());
            let chain = row[64..96].try_into().unwrap();
            if matches!(sequence, 0 | ACTIVATED_EMPTY) && chain != [0; 32] {
                return Err(PoolRuntimeError::CorruptRoot("empty covered intent cut has a checksum"));
            }
            covered = match sequence {
                0 => None,
                ACTIVATED_EMPTY => Some(CoveredPrefix { sequence: 0, chain }),
                _ => Some(CoveredPrefix { sequence, chain }),
            };
        }
        extents.insert(id, ReservedIntentExtent {
            dataset_id: id,
            creation_txg: u64::from_le_bytes(row[16..24].try_into().unwrap()),
            member_id: row[24..40].try_into().unwrap(),
            offset: u64::from_le_bytes(row[40..48].try_into().unwrap()),
            length: u64::from_le_bytes(row[48..56].try_into().unwrap()),
            covered,
        });
    }
    if has_coverage && extents.values().all(|extent| extent.covered.is_none()) {
        return Err(PoolRuntimeError::CorruptRoot("intent coverage root has no covered cut"));
    }
    Ok(extents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extent_table_refuses_duplicate_and_unsorted_identities() {
        for ids in [[2, 1], [1, 1]] {
            let mut rows = [0; 2 * INTENT_ROW_BYTES];
            rows[0] = ids[0];
            rows[INTENT_ROW_BYTES] = ids[1];
            assert!(matches!(decode(&rows, false), Err(PoolRuntimeError::CorruptRoot(_))));
        }
    }

    #[test]
    #[ignore = "fixture for reserved-geometry.py; takes only the scratch image it created"]
    #[cfg(target_os = "linux")]
    fn selected_extent_fixture() {
        use crate::{PoolRedundancyPolicy, StoreOptions, pool_root_wire, encode_pool_root};
        use std::{fs, path::PathBuf};
        let root = PathBuf::from(std::env::var_os("TIDEFS_QA_INTENT_MEDIA").unwrap());
        let member = root.join("member.img");
        assert_eq!(member.canonicalize().unwrap(), member);
        assert!(member.metadata().unwrap().is_file());
        assert_ne!(fs::read_link("/proc/self/ns/mnt").unwrap(), fs::read_link("/proc/1/ns/mnt").unwrap());
        let name = std::env::var("TIDEFS_QA_INTENT_POOL").unwrap();
        assert!(name.starts_with("qaintent"));
        let metadata = root.join("extent-metadata");
        fs::create_dir_all(&metadata).unwrap();
        let opts = StoreOptions::default();
        let policy = PoolRedundancyPolicy::replicated(1);
        let devices = std::slice::from_ref(&member);
        let identity = |owner: &PoolRuntime, path: &str| {
            let id = owner.root.catalog.lookup(path).unwrap();
            let (_, _, kind, birth, _, _) = owner.root.catalog.get_by_id(&id).unwrap();
            assert_eq!(kind, DatasetType::Filesystem);
            (id, birth)
        };
        if let Ok(fault) = std::env::var("TIDEFS_QA_INTENT_FAULT") {
            let mut owner = PoolRuntime::open_block_devices(&metadata, devices, &name, policy, &opts).unwrap();
            let generation = owner.generation();
            let (id, birth, extent) = owner.root.intent_extents.values()
                .find(|extent| extent.offset == 0)
                .map(|&extent| (extent.dataset_id, extent.creation_txg, extent)).unwrap();
            let arm = PathBuf::from(std::env::var_os("TIDEFS_QA_INTENT_ARM").unwrap());
            assert_eq!(arm, root.join("transfer.armed"));
            fs::File::create_new(&arm).unwrap();
            let (operation, kind) = match fault.as_str() {
                "short" => ("write reserved intent extent", std::io::ErrorKind::WriteZero),
                "barrier" => ("sync reserved intent extent", std::io::ErrorKind::Other),
                _ => panic!("unknown reserved transfer fault"),
            };
            let bytes = [0x61; ALIGN as usize];
            use tidefs_local_object_store::StoreError;
            assert!(matches!(owner.write_sync_reserved_intent(id, birth, 0, &bytes),
                Err(PoolRuntimeError::Store(StoreError::Io { operation: actual, source, .. }))
                if actual == operation && if fault == "short" { source.kind() == kind }
                    else { source.raw_os_error() == Some(5) }));
            assert!(!arm.exists());
            let after = fs::read(&member).unwrap();
            assert!(owner.publication_requires_reopen());
            assert!(matches!(owner.write_sync_reserved_intent(id, birth, 0, &bytes),
                Err(PoolRuntimeError::PublicationRequiresReopen)));
            assert!(matches!(owner.replace_pool_properties(owner.pool_properties().clone()),
                Err(PoolRuntimeError::PublicationRequiresReopen)));
            assert!(owner.finish_local_carrier_sync().is_err());
            assert_eq!(fs::read(&member).unwrap(), after);
            drop(owner);
            let cold = PoolRuntime::open_block_devices_read_only(&metadata, devices, &name, policy, &opts).unwrap();
            assert_eq!(cold.generation(), generation);
            assert_eq!(cold.reserved_intent_extent(id, birth), Some(extent));
            let mut control = [0; ALIGN as usize];
            cold.read_reserved_intent(id, birth, extent.length - ALIGN, &mut control).unwrap();
            assert_eq!(control, [0x53; ALIGN as usize]);
            println!("{fault}: failed transfer fenced the owner; cold reopen selected the exact prior Pool root");
            return;
        }
        if std::env::var_os("TIDEFS_QA_INTENT_CHECK_RECREATED").is_some() {
            let owner = PoolRuntime::open_block_devices_read_only(&metadata, devices, &name, policy, &opts).unwrap();
            let find = |leaf| owner.root.catalog.list_all().into_iter().find(|(path, ..)| {
                path == leaf || path == &format!("{name}/{leaf}")
            }).unwrap();
            let (_, old, _, birth, _, _) = find("renamed");
            let (_, replacement, _, replacement_birth, _, _) = find("alpha");
            assert_ne!(replacement, old);
            assert_ne!(replacement_birth, birth);
            assert_eq!(owner.reserved_intent_extent(old, birth).unwrap().offset, 0);
            assert!(owner.reserved_intent_extent(replacement, replacement_birth).is_none());
            println!("recreated name has a new durable identity and no extent");
            return;
        }
        let mut owner = PoolRuntime::open_block_devices(&metadata, devices, &name, policy, &opts).unwrap();
        let (_, capacity) = owner.pool.reserved_intent_member().unwrap();
        let paths = ["alpha", "beta", "extra"].map(|leaf| format!("{name}/{leaf}"));
        // Mounted named datasets may be keyed by the leaf, not the Pool name.
        let paths = paths.map(|path| if owner.root.catalog.contains(&path) {
            path
        } else {
            path.split_once('/').unwrap().1.to_string()
        });
        let [(a, birth_a), (b, birth_b), (c, birth_c)] = paths.each_ref().map(|path| identity(&owner, path));
        let half = capacity / 2;
        let one = owner.bind_reserved_intent_extent(a, birth_a, 0, half).unwrap();
        {
            let image = fs::read(&member).unwrap();
            let generation = owner.generation();
            for (id, birth, at, length) in [
                (b, birth_b, half - ALIGN, half),
                (b, birth_b + 1, half, half),
                (b, birth_b, u64::MAX - ALIGN + 1, half),
                (a, birth_a, half, half),
                (b, birth_b, half + 1, ALIGN * 3),
            ] {
                assert!(owner.bind_reserved_intent_extent(id, birth, at, length).is_err());
            }
            assert_eq!(owner.generation(), generation);
            assert_eq!(fs::read(&member).unwrap(), image);
        }
        let two = owner.bind_reserved_intent_extent(b, birth_b, half, half).unwrap();
        let marker_a = [0x53; ALIGN as usize];
        let marker_b = [0x9c; ALIGN as usize];
        let before = fs::read(&member).unwrap();
        let rejected = |result| assert!(matches!(result, Err(PoolRuntimeError::InvalidFilesystem(_))));
        rejected(owner.write_sync_reserved_intent(a, birth_a, half - 1, &marker_a));
        rejected(owner.write_sync_reserved_intent(a, birth_a + 1, 0, &marker_a));
        rejected(owner.write_sync_reserved_intent(b, birth_b, u64::MAX, &marker_b));
        rejected(owner.write_sync_reserved_intent(c, birth_c, 0, &marker_a));
        let mut readback = [0; ALIGN as usize];
        rejected(owner.read_reserved_intent(a, birth_a, half - 1, &mut readback));
        assert_eq!(fs::read(&member).unwrap(), before);
        assert!(!owner.publication_requires_reopen());

        let held = root.join("held-member.img");
        fs::rename(&member, &held).unwrap();
        fs::copy(&held, &member).unwrap();
        let mut changed = before.clone();
        let arena = before.len() - (256 << 10) - capacity as usize;
        let join = arena + half as usize;
        changed[join - ALIGN as usize..join].copy_from_slice(&marker_a);
        changed[join..join + ALIGN as usize].copy_from_slice(&marker_b);
        owner.write_sync_reserved_intent(a, birth_a, half - ALIGN, &marker_a).unwrap();
        owner.write_sync_reserved_intent(b, birth_b, 0, &marker_b).unwrap();
        assert_eq!(fs::read(&held).unwrap(), changed);
        assert_eq!(fs::read(&member).unwrap(), before);
        fs::rename(&held, &member).unwrap();
        drop((before, changed));
        let v4 = encode_pool_root(&owner.root);
        assert_eq!(pool_root_wire::Root::decode(&v4).err(), Some("unsupported Pool-root version"));
        let image = fs::read(&member).unwrap();
        let generation = owner.generation();
        assert!(owner.bind_reserved_intent_extent(c, birth_c, capacity, MIN_EXTENT).is_err());
        assert!(owner.destroy_filesystem(&paths[0]).is_err());
        owner.dataset_catalog_mut().unwrap().destroy(&paths[1]).unwrap();
        assert!(owner.publish_metadata().is_err());
        owner.discard_metadata_candidate();
        assert_eq!(owner.generation(), generation);
        assert_eq!(fs::read(&member).unwrap(), image);
        drop(image);

        let renamed = paths[0].strip_suffix("alpha").unwrap().to_string() + "renamed";
        assert_eq!(owner.rename_dataset(&paths[0], &renamed).unwrap(), a);
        drop(owner);
        let mut owner = PoolRuntime::open_block_devices_read_only(&metadata, devices, &name, policy, &opts).unwrap();
        owner.read_reserved_intent(a, birth_a, half - ALIGN, &mut readback).unwrap();
        assert_eq!(readback, marker_a);
        owner.read_reserved_intent(b, birth_b, 0, &mut readback).unwrap();
        assert_eq!(readback, marker_b);
        assert!(matches!(owner.write_sync_reserved_intent(a, birth_a, 0, &marker_a),
            Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::ReadOnly { .. }))));
        assert_eq!(identity(&owner, &renamed), (a, birth_a));
        assert_eq!(owner.reserved_intent_extent(a, birth_a), Some(one));
        assert_eq!(owner.reserved_intent_extent(b, birth_b), Some(two));
        assert!(owner.reserved_intent_extent(a, birth_a + 1).is_none());
        assert!(owner.reserved_intent_extent(c, birth_c).is_none());
        println!("selected two exact dataset bindings; rejected stale, overlap, full and destroy before writes");
        println!("extent I/O used retained inode; only two adjacent sectors changed and reopened exactly");
    }
}
