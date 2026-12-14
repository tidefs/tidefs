// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Closed inspection envelope for the singleton trial. No runtime publisher.
use super::{decode_pool_root, take_array, take_u16, take_u32, take_u64, CanonicalPoolRoot,
    IngestStartupRootIdentity, ObjectKey, Pool, PoolRuntimeError, ReplacementReadCredit, Result};
use tidefs_local_object_store::pool::IngestDependencyIdentity;

const INSPECTION_MAGIC: &[u8; 8] = b"TFSINSP1";
const MAX_DEPENDENCIES: usize = 64;
const DEPENDENCY_BYTES: usize = 80;
const DEPENDENCY_READ_CREDIT: ReplacementReadCredit = ReplacementReadCredit {
    reads: 4 * MAX_DEPENDENCIES as u64,
    bytes: 8 << 20,
};

pub(super) fn decode_selected(pool: &Pool, identity: IngestStartupRootIdentity, bytes: &[u8]) -> Result<CanonicalPoolRoot> {
    if !bytes.starts_with(INSPECTION_MAGIC) {
        return decode_pool_root(bytes);
    }
    let invalid = || PoolRuntimeError::CorruptRoot("invalid closed ingest inspection envelope");
    let mut at = INSPECTION_MAGIC.len();
    let pool_id = take_array(bytes, &mut at)?;
    let member = take_array(bytes, &mut at)?;
    let topology = take_u64(bytes, &mut at)?;
    let generation = take_u64(bytes, &mut at)?;
    let root_birth = take_u64(bytes, &mut at)?;
    let receipt_birth = take_u64(bytes, &mut at)?;
    let start = take_u64(bytes, &mut at)?;
    let end = take_u64(bytes, &mut at)?;
    let count = usize::from(take_u16(bytes, &mut at)?);
    let composition_len = take_u32(bytes, &mut at)? as usize;
    if pool_id != pool.pool_guid() || !identity.matches_position(member, topology, root_birth, receipt_birth)
        || !(1..=MAX_DEPENDENCIES).contains(&count)
    {
        return Err(invalid());
    }
    let composition_at = at + count * DEPENDENCY_BYTES;
    if composition_at.checked_add(composition_len) != Some(bytes.len()) {
        return Err(invalid());
    }
    let root = decode_pool_root(&bytes[composition_at..])?;
    if generation != root.generation || generation == 0
        || root.pack_directory.is_some() || root.replicated_volume.is_some()
    {
        return Err(invalid());
    }
    let mut dependencies = Vec::with_capacity(count);
    for _ in 0..count {
        dependencies.push(IngestDependencyIdentity {
            pool: pool_id, member, topology,
            key: ObjectKey::from_bytes32(take_array(bytes, &mut at)?),
            payload_birth: take_u64(bytes, &mut at)?,
            receipt_birth: take_u64(bytes, &mut at)?,
            receipt_digest: take_array(bytes, &mut at)?,
        });
    }
    pool.verify_ingest_startup_workspace(start..end)?;
    // The descriptor does not get to set its own verification budget.
    let mut budget = DEPENDENCY_READ_CREDIT;
    pool.verify_ingest_startup_dependencies(&dependencies, &mut budget)?;
    Ok(root)
}
