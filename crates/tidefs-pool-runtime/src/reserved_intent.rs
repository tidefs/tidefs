// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Dataset-owned extents in a singleton's reserved raw-member arena.
use super::pool_root_wire::{INTENT_ROW_BYTES, MAX_INTENT_EXTENTS};
use super::{CanonicalPoolRoot, Pool, PoolRuntime, PoolRuntimeError, Result, next_generation};
use std::collections::BTreeMap;
use std::sync::Arc;
use tidefs_dataset_catalog::{DatasetCatalog, DatasetId, DatasetType, LifecycleState};

const ALIGN: u64 = 4096;
// Leave sectors for two future head copies and at least one record sector.
const MIN_EXTENT: u64 = 3 * ALIGN;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReservedIntentExtent {
    pub dataset_id: DatasetId,
    pub creation_txg: u64,
    pub member_id: [u8; 16],
    pub offset: u64,
    pub length: u64,
}

pub(super) type Extents = BTreeMap<DatasetId, ReservedIntentExtent>;

impl PoolRuntime {
    /// Bind one as-yet unused interval to the exact selected filesystem.
    /// Offsets are relative to the admitted arena, not the physical device.
    /// There is no removal or raw write operation until retirement exists.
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
        let extent = ReservedIntentExtent { dataset_id: id, creation_txg, member_id, offset, length };
        if let Some(old) = self.root.intent_extents.get(&id) {
            return if *old == extent { Ok(*old) } else {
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
    let mut ranges: Vec<_> = root.intent_extents.values().collect();
    ranges.sort_unstable_by_key(|extent| extent.offset);
    let mut previous_end = 0;
    for extent in ranges {
        if extent.member_id != member || !is_exact_filesystem(&root.catalog, extent.dataset_id, extent.creation_txg) {
            return Err(PoolRuntimeError::CorruptRoot("intent extent does not match the selected member and filesystem incarnation"));
        }
        let end = extent.offset.checked_add(extent.length);
        if extent.offset < previous_end || extent.offset % ALIGN != 0
            || extent.length < MIN_EXTENT || extent.length % ALIGN != 0
            || end.is_none_or(|end| end > capacity)
        {
            return Err(PoolRuntimeError::CorruptRoot("intent extents overlap or exceed the reserved member arena"));
        }
        previous_end = end.unwrap();
    }
    Ok(())
}

pub(super) fn encode(extents: &Extents, bytes: &mut Vec<u8>) {
    for extent in extents.values() {
        bytes.extend_from_slice(extent.dataset_id.as_bytes());
        bytes.extend_from_slice(&extent.creation_txg.to_le_bytes());
        bytes.extend_from_slice(&extent.member_id);
        bytes.extend_from_slice(&extent.offset.to_le_bytes());
        bytes.extend_from_slice(&extent.length.to_le_bytes());
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<Extents> {
    let mut extents = BTreeMap::new();
    let mut previous = None;
    for row in bytes.chunks_exact(INTENT_ROW_BYTES) {
        let id = DatasetId::from_bytes(row[..16].try_into().unwrap());
        if previous.is_some_and(|last| last >= id) {
            return Err(PoolRuntimeError::CorruptRoot("intent extents are not in canonical dataset order"));
        }
        previous = Some(id);
        extents.insert(id, ReservedIntentExtent {
            dataset_id: id,
            creation_txg: u64::from_le_bytes(row[16..24].try_into().unwrap()),
            member_id: row[24..40].try_into().unwrap(),
            offset: u64::from_le_bytes(row[40..48].try_into().unwrap()),
            length: u64::from_le_bytes(row[48..56].try_into().unwrap()),
        });
    }
    Ok(extents)
}
