// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Experimental plain verification units behind a single selected raw placement.

use super::{IoClass, ObjectKey, Pool, PoolRedundancyPolicy, RawReceiptIdentity, Result, StoreError};
use crate::{HostReadClient, INTEGRITY_TRAILER_V2_LEN, RECORD_FOOTER_LEN, RECORD_HEADER_LEN};
use std::sync::Arc;
use std::time::Instant;

pub const HOST_PLAIN_UNIT: usize = 4096;
pub const HOST_PLAIN_GROUP: usize = 128 * 1024;
const UNITS: usize = HOST_PLAIN_GROUP / HOST_PLAIN_UNIT;
const MAGIC: [u8; 8] = *b"TFUNIT01";
const ENVELOPE: usize = RECORD_HEADER_LEN + RECORD_FOOTER_LEN + INTEGRITY_TRAILER_V2_LEN;
const UNIT_DIGESTS: usize = 8 + 16 + 16 + 8 + 32 + 8 * 4 + 32;
const ROOT_LEN: usize = UNIT_DIGESTS + 32 * UNITS;

/// Checked, sealed dependency, still invisible to the selected-unit reader.
#[must_use]
pub struct PreparedHostPlainGroup {
    root: [u8; ROOT_LEN],
    birth: RawReceiptIdentity,
    pool: [u8; 16],
    base: super::RawCanonicalSelection,
}

fn refusal(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

fn identity(pool: [u8; 16], key: ObjectKey, birth: RawReceiptIdentity) -> [u8; UNIT_DIGESTS - 32] {
    // These are wire fields for this trial, not a serialized live receipt.
    let mut bytes = [0; UNIT_DIGESTS - 32];
    bytes[..8].copy_from_slice(&MAGIC);
    bytes[8..24].copy_from_slice(&pool);
    bytes[24..40].copy_from_slice(&birth.member);
    bytes[40..48].copy_from_slice(&birth.topology.to_le_bytes());
    bytes[48..80].copy_from_slice(key.as_bytes());
    for (row, value) in bytes[80..].chunks_exact_mut(8).zip([
        birth.payload.record_offset, birth.payload.sequence,
        birth.receipt.record_offset, birth.receipt.sequence,
    ]) {
        row.copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn unit_digest(ordinal: usize, bytes: &[u8]) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(b"TideFS selected plain verification unit\0");
    hash.update(&(ordinal as u32).to_le_bytes());
    hash.update(bytes);
    hash.finalize()
}

impl Pool {
    /// Seal one complete large body, read it back through the strict Pool
    /// path, then prepare a bounded mapping for its fixed small units.
    /// Experimental root payload, not a mounted filesystem encoding.
    #[doc(hidden)]
    pub fn prepare_host_plain_group(&mut self, key: ObjectKey, body: &[u8]) -> Result<PreparedHostPlainGroup> {
        let base = self.raw_canonical_selection().ok_or_else(|| refusal("selected plain group needs a settled singleton"))?;
        if body.len() != HOST_PLAIN_GROUP || key == Self::canonical_root_key()
            || crate::is_pool_placement_scan_internal_key(key)
            || self.devices[0].is_encrypted()
            || self.raw_primary_store().location_of(key).is_some()
        {
            return Err(refusal("selected plain group requires a fresh key and one complete body"));
        }
        let pool = self.pool_guid();
        self.prepare_canonical_root_dependencies(&[(key, body)])?;
        let (readback, receipt) = self.get_with_current_receipt(IoClass::Data, key)?
            .ok_or_else(|| refusal("selected plain group did not read back"))?;
        let birth = self.raw_receipt_identity(IoClass::Data, key)
            .filter(|birth| birth.payload.payload_len == HOST_PLAIN_GROUP as u64)
            .ok_or_else(|| refusal("selected plain group needs an exact raw birth"))?;
        if readback != body || receipt.epoch != birth.topology
            || receipt.policy != (PoolRedundancyPolicy::Replicated { copies: 1 })
            || !matches!(receipt.targets.as_slice(), [target] if target.device_guid == birth.member)
        {
            return Err(refusal("sealed plain group differs from its member placement"));
        }
        let reader = Arc::new(self.detached_member_source()?.ok_or_else(|| refusal("no raw source"))?)
            .pin().ok_or_else(|| refusal("raw generation not available"))?;
        let envelope = reader.lease.checked_plain_envelope(birth.payload, &readback)?;
        let mut root = [0; ROOT_LEN];
        root[..UNIT_DIGESTS - 32].copy_from_slice(&identity(pool, key, birth));
        root[UNIT_DIGESTS - 32..UNIT_DIGESTS].copy_from_slice(blake3::hash(&envelope).as_bytes());
        for (ordinal, (digest, unit)) in root[UNIT_DIGESTS..].chunks_exact_mut(32)
            .zip(readback.chunks_exact(HOST_PLAIN_UNIT)).enumerate()
        {
            digest.copy_from_slice(unit_digest(ordinal, unit).as_bytes());
        }
        Ok(PreparedHostPlainGroup { root, birth, pool, base })
    }

    /// Select only the checked dependency while the parent and birth agree.
    #[doc(hidden)]
    pub fn select_host_plain_group(&mut self, group: PreparedHostPlainGroup) -> Result<()> {
        let key = group.birth.payload.key;
        if self.pool_guid() != group.pool || self.raw_canonical_selection() != Some(group.base)
            || self.raw_receipt_identity(IoClass::Data, key) != Some(group.birth)
        {
            return Err(refusal("plain group lost the exact parent or placement"));
        }
        let mut started = false;
        self.put_canonical_root_with_dependencies(&[], ROOT_LEN, None, &mut started, |_| group.root.to_vec())?;
        Ok(())
    }

    /// Closed experimental consumer. Never release an unconfirmed pin on an
    /// error until the local mutation gate is fenced. The delegated file
    /// descriptions also retain the import claim through media I/O.
    #[doc(hidden)]
    pub fn read_host_plain_unit(&mut self, client: &HostReadClient, ordinal: usize) -> Result<Vec<u8>> {
        if ordinal >= UNITS { return Err(refusal("plain unit ordinal out of range")); }
        let selected = self.raw_canonical_selection().ok_or_else(|| refusal("no settled plain group root"))?;
        let (root, pending) = self.read_canonical_root_for_open()?;
        let root = root.filter(|root| root.len() == ROOT_LEN && root[..8] == MAGIC && pending.is_none())
            .ok_or_else(|| refusal("no selected plain group"))?;
        let key = ObjectKey::from_bytes32(root[48..80].try_into().expect("encoded key width"));
        let birth = self.raw_receipt_identity(IoClass::Data, key)
            .filter(|birth| birth.payload.payload_len == HOST_PLAIN_GROUP as u64)
            .ok_or_else(|| refusal("selected plain group placement missing"))?;
        if root[..UNIT_DIGESTS - 32] != identity(self.pool_guid(), key, birth) {
            return Err(refusal("selected plain group placement changed"));
        }
        let reader = Arc::new(self.detached_member_source()?.ok_or_else(|| refusal("no raw source"))?)
            .pin().ok_or_else(|| refusal("raw generation not available"))?;
        let pos = birth.payload;
        if reader.metadata_locations(key) != Some((pos, birth.receipt))
            || pos.record_offset.checked_add(RECORD_HEADER_LEN as u64) != Some(pos.payload_offset)
        {
            return Err(refusal("plain unit lost its pinned records"));
        }
        let unit = pos.payload_offset.checked_add((ordinal * HOST_PLAIN_UNIT) as u64)
            .ok_or_else(|| refusal("plain unit offset overflow"))?;
        let tail = pos.payload_offset.checked_add(HOST_PLAIN_GROUP as u64)
            .ok_or_else(|| refusal("plain unit tail overflow"))?;
        let ranges = [(pos.record_offset, RECORD_HEADER_LEN), (tail, ENVELOPE - RECORD_HEADER_LEN),
            (unit, HOST_PLAIN_UNIT)];
        let mut request = reader.lease.post_read_ranges(client, ranges)?;
        let result = loop {
            let (fd, deadline) = request.completion();
            if Instant::now() >= deadline { break Err(std::io::ErrorKind::TimedOut.into()); }
            if let Err(error) = crate::store::wait_host_read(fd, deadline) { break Err(error); }
            match request.collect() {
                Ok(None) => continue,
                result => break result,
            }
        };
        if !request.terminal() { self.fence_unconfirmed_host_read(); }
        let mut bytes = result.map_err(|error| crate::store::io_error("collect selected host unit", self.root_path(), error))?
            .ok_or_else(|| refusal("host unit has no terminal result"))?;
        let (envelope, unit) = bytes.split_at(ENVELOPE);
        let digest = UNIT_DIGESTS + ordinal * 32;
        if blake3::hash(envelope).as_bytes() != &root[UNIT_DIGESTS - 32..UNIT_DIGESTS]
            || unit.len() != HOST_PLAIN_UNIT || unit_digest(ordinal, unit).as_bytes() != &root[digest..digest + 32]
            || self.raw_canonical_selection() != Some(selected)
            || self.raw_receipt_identity(IoClass::Data, key) != Some(birth)
        {
            return Err(refusal("selected plain unit disagrees with its root"));
        }
        bytes.drain(..ENVELOPE);
        Ok(bytes)
    }
}
