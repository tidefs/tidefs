// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Experimental plain verification units behind a single selected raw placement.

use super::{decode_strict_receipt, verify_detached_payload, IoClass, ObjectKey, Pool,
    PoolRedundancyPolicy, RawCanonicalSelection, RawReceiptIdentity, Result, StoreError};
use crate::{HostReadClient, INTEGRITY_TRAILER_V2_LEN, RECORD_FOOTER_LEN, RECORD_HEADER_LEN};
use std::sync::Arc;
use std::time::Instant;

pub const HOST_PLAIN_UNIT: usize = 4096;
pub const HOST_PLAIN_GROUP: usize = 128 * 1024;
const UNITS: usize = HOST_PLAIN_GROUP / HOST_PLAIN_UNIT;
const MAGIC: [u8; 8] = *b"TFUNIT02";
const ENVELOPE: usize = RECORD_HEADER_LEN + RECORD_FOOTER_LEN + INTEGRITY_TRAILER_V2_LEN;
const IDENTITY_LEN: usize = 8 + 16 + 16 + 8 + 32 + 8 * 4;
const ENVELOPE_DIGEST: usize = IDENTITY_LEN + 32;
const UNIT_DIGESTS: usize = ENVELOPE_DIGEST + 32;
const ROOT_LEN: usize = UNIT_DIGESTS + 32 * UNITS;

/// Checked, sealed dependency, still invisible to the selected-unit reader.
#[must_use]
pub struct PreparedHostPlainGroup {
    root: [u8; ROOT_LEN],
    birth: RawReceiptIdentity,
    pool: [u8; 16],
    base: super::RawCanonicalSelection,
}

/// Single bounded, owner-local mapping. Holds no files, physical pin or data.
#[derive(Debug)]
pub(super) struct SelectedPlainMapping {
    root: [u8; ROOT_LEN],
    selected: RawCanonicalSelection,
    birth: RawReceiptIdentity,
}

impl SelectedPlainMapping {
    fn current(&self, pool: &Pool) -> bool {
        pool.raw_canonical_selection() == Some(self.selected)
            && pool.raw_receipt_identity(IoClass::Data, self.birth.payload.key) == Some(self.birth)
    }
}

fn refusal(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

fn identity(pool: [u8; 16], key: ObjectKey, birth: RawReceiptIdentity) -> [u8; IDENTITY_LEN] {
    // These are wire fields for this trial, not a serialized live receipt.
    let mut bytes = [0; IDENTITY_LEN];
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
        root[..IDENTITY_LEN].copy_from_slice(&identity(pool, key, birth));
        root[IDENTITY_LEN..ENVELOPE_DIGEST].copy_from_slice(blake3::hash(&envelope[..RECORD_HEADER_LEN]).as_bytes());
        root[ENVELOPE_DIGEST..UNIT_DIGESTS].copy_from_slice(blake3::hash(&envelope).as_bytes());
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

    fn load_host_plain_mapping(&self, selected: RawCanonicalSelection) -> Result<SelectedPlainMapping> {
        let store = self.raw_primary_store();
        store.verify_raw_receipt_selector()?;
        let wire = store.read_raw_replacement_receipt_once(selected.records.receipt)?;
        let receipt = decode_strict_receipt(&wire, Self::canonical_root_key())?;
        if !self.raw_replacement_predecessor_matches_roster(&receipt) {
            return Err(refusal("invalid selected plain mapping receipt"));
        }
        let root = store.read_raw_plain_frame_once(selected.records.payload)?
            .ok_or_else(|| refusal("selected plain mapping needs a plain root"))?;
        verify_detached_payload(&root, &receipt)?;
        let root: [u8; ROOT_LEN] = root.try_into().map_err(|_| refusal("no selected plain group"))?;
        let key = ObjectKey::from_bytes32(root[48..80].try_into().expect("encoded key width"));
        let birth = self.raw_receipt_identity(IoClass::Data, key)
            .filter(|birth| birth.payload.payload_len == HOST_PLAIN_GROUP as u64)
            .ok_or_else(|| refusal("selected plain group placement missing"))?;
        if root[..IDENTITY_LEN] != identity(self.pool_guid(), key, birth) {
            return Err(refusal("selected plain group placement changed"));
        }
        Ok(SelectedPlainMapping { root, selected, birth })
    }

    /// Verified unit with a fresh full body-envelope check. Used as a
    /// control for the narrower header-and-unit check below.
    #[doc(hidden)]
    pub fn read_host_plain_unit(&mut self, client: &HostReadClient, ordinal: usize) -> Result<Vec<u8>> {
        if ordinal >= UNITS { return Err(refusal("plain unit ordinal out of range")); }
        let selected = self.raw_canonical_selection().ok_or_else(|| refusal("no settled plain group root"))?;
        let mapping = self.load_host_plain_mapping(selected)?;
        self.read_host_plain_unit_from(client, ordinal, &mapping, true)
    }

    /// Check only the selected unit and its exact header. A good result does
    /// not certify frame tails, receipt bytes or siblings. Publication and
    /// full-object verification keep those checks. No opt-in on mounted paths.
    #[doc(hidden)]
    pub fn read_host_plain_unit_cached(&mut self, client: &HostReadClient, ordinal: usize) -> Result<Vec<u8>> {
        if ordinal >= UNITS { return Err(refusal("plain unit ordinal out of range")); }
        let mapping = match self.host_plain_mapping.take() {
            Some(mapping) if mapping.current(self) => mapping,
            _ => {
                let selected = self.raw_canonical_selection().ok_or_else(|| refusal("no settled plain group root"))?;
                Box::new(self.load_host_plain_mapping(selected)?)
            }
        };
        let result = self.read_host_plain_unit_from(client, ordinal, &mapping, false);
        if result.is_ok() { self.host_plain_mapping = Some(mapping); }
        result
    }

    fn read_host_plain_unit_from(
        &mut self, client: &HostReadClient, ordinal: usize, mapping: &SelectedPlainMapping,
        full_envelope: bool,
    ) -> Result<Vec<u8>> {
        let reader = Arc::new(self.detached_member_source()?.ok_or_else(|| refusal("no raw source"))?)
            .pin().ok_or_else(|| refusal("raw generation not available"))?;
        let birth = mapping.birth;
        let pos = birth.payload;
        if reader.metadata_locations(pos.key) != Some((pos, birth.receipt))
            || pos.record_offset.checked_add(RECORD_HEADER_LEN as u64) != Some(pos.payload_offset)
        {
            return Err(refusal("plain unit lost its pinned records"));
        }
        let unit = pos.payload_offset.checked_add((ordinal * HOST_PLAIN_UNIT) as u64)
            .ok_or_else(|| refusal("plain unit offset overflow"))?;
        let header_range = (pos.record_offset, RECORD_HEADER_LEN);
        let unit_range = (unit, HOST_PLAIN_UNIT);
        let (mut request, frame_len, digest_index) = if full_envelope {
            let tail = pos.payload_offset.checked_add(HOST_PLAIN_GROUP as u64)
                .ok_or_else(|| refusal("plain unit tail overflow"))?;
            (reader.lease.post_read_ranges(client, [header_range, (tail, ENVELOPE - RECORD_HEADER_LEN), unit_range])?,
                ENVELOPE, ENVELOPE_DIGEST)
        } else {
            (reader.lease.post_read_ranges(client, [header_range, unit_range])?, RECORD_HEADER_LEN, IDENTITY_LEN)
        };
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
        let (frame, unit) = bytes.split_at(frame_len);
        let root = &mapping.root;
        let digest = UNIT_DIGESTS + ordinal * 32;
        if blake3::hash(frame).as_bytes() != &root[digest_index..digest_index + 32]
            || unit.len() != HOST_PLAIN_UNIT || unit_digest(ordinal, unit).as_bytes() != &root[digest..digest + 32]
            || !mapping.current(self)
        {
            return Err(refusal("selected plain unit disagrees with its root"));
        }
        bytes.drain(..frame_len);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, PoolConfig, PoolProperties, StoreOptions};

    #[test]
    fn cached_plain_mapping_must_match_root_and_body_after_raw_relocation() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("member.img");
        std::fs::File::create(&image).unwrap().set_len(64 << 20).unwrap();
        let config = PoolConfig {
            name: "relocated-plain-unit".into(),
            root_path: dir.path().join("metadata"),
            devices: vec![DeviceConfig {
                path: image.clone(), backing: DeviceBacking::RegularFileDev, class: DeviceClass::Data,
                kind: DeviceKind::Block { path: image }, encryption: None, compression: None,
                media_class: Default::default(),
            }],
        };
        let properties = PoolProperties::default();
        let options = StoreOptions::default();
        let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
        let root_key = Pool::canonical_root_key();
        pool.put(IoClass::Data, root_key, b"predecessor").unwrap();
        pool.sync_all().unwrap();
        let key = ObjectKey::from_name(b"physical relocation invalidates cached placement");
        let body = vec![47; HOST_PLAIN_GROUP];
        let group = pool.prepare_host_plain_group(key, &body).unwrap();
        pool.select_host_plain_group(group).unwrap();
        let first = pool.load_host_plain_mapping(pool.raw_canonical_selection().unwrap()).unwrap();
        assert!(first.current(&pool));
        let moved_root = pool.raw_primary_store_mut().relocate_indexed_root_for_test(root_key);
        assert_ne!(moved_root.record_offset, first.selected.records.payload.record_offset);
        assert_eq!(moved_root.sequence, first.selected.records.payload.sequence);
        assert!(!first.current(&pool));
        let selected = pool.raw_canonical_selection().unwrap();
        assert_eq!(first.selected.selection_digest, selected.selection_digest);
        let second = pool.load_host_plain_mapping(selected).unwrap();
        assert_eq!(first.root, second.root);
        assert!(second.current(&pool));
        let moved_body = pool.raw_primary_store_mut().relocate_indexed_root_for_test(key);
        assert_ne!(moved_body.record_offset, second.birth.payload.record_offset);
        assert_eq!(moved_body.sequence, second.birth.payload.sequence);
        assert_eq!(pool.raw_canonical_selection(), Some(selected));
        assert!(!second.current(&pool));
        assert!(matches!(pool.load_host_plain_mapping(selected),
            Err(StoreError::InvalidOptions { reason: "selected plain group placement changed" })));
        assert_eq!(pool.get_with_current_receipt(IoClass::Data, key).unwrap().unwrap().0, body);
        drop(pool);
        let pool = Pool::open_read_only_existing(config, properties, &options).unwrap();
        assert!(pool.host_plain_mapping.is_none());
        let selected = pool.raw_canonical_selection().unwrap();
        assert!(matches!(pool.load_host_plain_mapping(selected),
            Err(StoreError::InvalidOptions { reason: "selected plain group placement changed" })));
        assert_eq!(pool.get_with_current_receipt(IoClass::Data, key).unwrap().unwrap().0, body);
    }
}
