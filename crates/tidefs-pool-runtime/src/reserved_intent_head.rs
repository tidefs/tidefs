// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Append-only storage pilot. No operation replay or retirement is authorized here.
use crate::reserved_intent::{CoveredPrefix, ReservedIntentExtent};
use crate::{DatasetRootKind, DatasetRootRef, DatasetRootUpdate, FilesystemReclaimQueueUpdate, ObjectKey, PoolRuntime, PoolRuntimeError, Result};
use std::sync::Arc;
use tidefs_dataset_catalog::DatasetId;

const SECTOR: usize = 4096;
const HEAD_BYTES: u64 = 2 * SECTOR as u64;
const CHECKSUM: usize = SECTOR - 32;
const HEADER: usize = 92;
const MAX_RECOVERY_BYTES: u64 = 4 << 20;
const RECORD_CAPACITY: usize = CHECKSUM - HEADER;
const HEAD: &[u8; 8] = b"TFSILH02";
const RECORD: &[u8; 8] = b"TFSILR02";
type Sector = [u8; SECTOR];
type Digest = [u8; 32];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Head {
    seq: u64,
    chain: Digest,
}

/// A complete verified snapshot. The private storage prevents a consumer
/// from applying a prefix while its remaining records are still unverified.
#[doc(hidden)]
pub struct VerifiedIntentPrefix {
    dataset: DatasetId,
    sectors: Vec<Sector>,
}

/// The selected semantic base and opaque bytes for one verified record.
#[doc(hidden)]
pub struct VerifiedIntentRecord<'a> {
    pub sequence: u64,
    pub base: DatasetRootRef,
    pub payload: &'a [u8],
}

impl VerifiedIntentPrefix {
    pub fn records(&self) -> impl ExactSizeIterator<Item = VerifiedIntentRecord<'_>> {
        self.sectors.iter().map(|sector| {
            let length = payload_len(sector);
            let base = DatasetRootRef {
                dataset_id: self.dataset,
                kind: DatasetRootKind::Filesystem,
                semantic_generation: u64_at(sector, 20),
                object_key: ObjectKey::from_bytes32(sector[28..60].try_into().unwrap()),
                digest: sector[60..92].try_into().unwrap(),
            };
            VerifiedIntentRecord { sequence: u64_at(sector, 8), base, payload: &sector[HEADER..HEADER + length] }
        })
    }
}

/// Proof that the selected log contained exactly one outstanding record.
/// Only the Pool publisher can turn this into persisted coverage.
#[doc(hidden)]
pub struct ReservedIntentReplay {
    extent: ReservedIntentExtent,
    pool: [u8; 16],
    next: CoveredPrefix,
    base: DatasetRootRef,
}

/// The borrow keeps the existing Pool owner through record and head barriers.
/// Reopen scans the bounded prefix once, not once per append.
#[doc(hidden)]
pub struct ReservedIntentLog<'pool> {
    owner: &'pool mut PoolRuntime,
    extent: ReservedIntentExtent,
    binding: Digest,
    selected: Head,
}

impl PoolRuntime {
    /// Open an initialized append-only extent. Missing or invalid heads
    /// refuse open; only the two sealed genesis heads denote an empty log.
    #[doc(hidden)]
    pub fn open_reserved_intent_log(
        &mut self, id: DatasetId, birth: u64,
    ) -> Result<ReservedIntentLog<'_>> {
        let extent = self.reserved_intent_extent(id, birth).ok_or(
            PoolRuntimeError::InvalidFilesystem("intent log requires an exact selected dataset extent"),
        )?;
        if extent.covered.is_none() {
            return Err(PoolRuntimeError::InvalidFilesystem("reserved intent log has no selected activation"));
        }
        let binding = binding(self.pool.pool_guid(), extent);
        let mut log = ReservedIntentLog { owner: self, extent, binding, selected: Head::default() };
        let (prior, selected) = log.read_heads()?;
        log.verify_prefix(prior, selected, |_| {})?;
        log.selected = selected;
        Ok(log)
    }

    /// Admit a mounted filesystem only when the exact active log is covered.
    /// An inactive reservation needs only the bounded genesis and first-record check.
    pub fn require_reserved_intent_covered_for_mount(&mut self, id: DatasetId) -> Result<()> {
        let Some(extent) = self.root.intent_extents.get(&id).copied() else { return Ok(()); };
        let Some(covered) = extent.covered else {
            // A selector restored from before activation can still point to
            // this reservation. Do not ignore evidence of later log writes.
            self.check_unactivated_intent_slots(extent)?;
            return Ok(());
        };
        let log = self.open_reserved_intent_log(id, extent.creation_txg)?;
        if log.selected.seq != covered.sequence {
            return Err(PoolRuntimeError::InvalidFilesystem("reserved intent log requires explicit replay before mount"));
        }
        Ok(())
    }

    /// Private activation pilot. The mounted owner never calls this path.
    #[cfg(any(test, feature = "root-sync-fault"))]
    #[doc(hidden)]
    pub fn activate_reserved_intent_for_test(&mut self, id: DatasetId, birth: u64) -> Result<()> {
        self.ensure_writable_owner("activate reserved intent log")?;
        let extent = self.reserved_intent_extent(id, birth).ok_or(corrupt("activation has no exact intent extent"))?;
        if extent.covered.is_some() || self.pending_metadata.is_some() {
            return Err(corrupt("activation requires an inactive reserved extent"));
        }
        let mut next = self.root.clone();
        next.generation = crate::next_generation(next.generation)?;
        self.check_unactivated_intent_slots(extent)?;
        let binding = binding(self.pool.pool_guid(), extent);
        let mut observed = [0; SECTOR];
        // Even a complete prior write could have returned before a barrier.
        for offset in [0, SECTOR as u64] {
            let genesis = encode_head(&binding, offset, Head::default());
            self.write_sync_reserved_intent(id, birth, offset, &genesis)?;
            self.read_reserved_intent(id, birth, offset, &mut observed)?;
            if observed != genesis { return Err(corrupt("activation genesis readback changed")); }
        }
        Arc::make_mut(&mut next.intent_extents).insert(id, ReservedIntentExtent {
            covered: Some(CoveredPrefix { sequence: 0, chain: [0; 32] }), ..extent
        });
        self.publish_administrative_root(next)
    }

    fn check_unactivated_intent_slots(&self, extent: ReservedIntentExtent) -> Result<()> {
        let id = extent.dataset_id;
        let birth = extent.creation_txg;
        let binding = binding(self.pool.pool_guid(), extent);
        let mut observed = [0; SECTOR];
        // An interrupted genesis write can leave a prefix over a zero suffix.
        for offset in [0, SECTOR as u64] {
            self.read_reserved_intent(id, birth, offset, &mut observed)?;
            let genesis = encode_head(&binding, offset, Head::default());
            let end = observed.iter().rposition(|&byte| byte != 0).map_or(0, |i| i + 1);
            if observed[..end] != genesis[..end] {
                return Err(corrupt("inactive reserved extent contains log activity or invalid head bytes"));
            }
        }
        // Appends start here and never erase or reuse a record slot.
        self.read_reserved_intent(id, birth, HEAD_BYTES, &mut observed)?;
        if observed != [0; SECTOR] {
            return Err(corrupt("inactive reserved extent contains log activity or a nonempty first record slot"));
        }
        Ok(())
    }

    /// Select the replayed semantic root and coverage in the same publication.
    #[doc(hidden)]
    pub fn publish_reserved_intent_replay(
        &mut self, replay: ReservedIntentReplay, updates: &[DatasetRootUpdate<'_>],
        reclaim: Option<FilesystemReclaimQueueUpdate<'_>>,
    ) -> Result<()> {
        let id = replay.extent.dataset_id;
        let [update] = updates else { return Err(corrupt("reserved replay requires one filesystem update")); };
        if self.pool.pool_guid() != replay.pool || self.pending_metadata.is_some()
            || self.dataset_root(id) != Some(&replay.base)
            || self.reserved_intent_extent(id, replay.extent.creation_txg) != Some(replay.extent)
            || update.dataset_id != id || update.kind != DatasetRootKind::Filesystem
            || update.semantic_generation <= replay.base.semantic_generation
        {
            return Err(corrupt("reserved replay lost its exact filesystem predecessor"));
        }
        let log = self.open_reserved_intent_log(id, replay.extent.creation_txg)?;
        if log.selected.seq != replay.next.sequence || log.selected.chain != replay.next.chain {
            return Err(corrupt("reserved replay lost its exact selected log cut"));
        }
        let (mut next, entries) = self.next_metadata_with_roots_and_reclaim(updates, reclaim)?;
        let mut extent = replay.extent;
        extent.covered = Some(replay.next);
        Arc::make_mut(&mut next.intent_extents).insert(id, extent);
        self.validate_root_publication(&next)?;
        let floor = next.file_reservations.total.max(self.root.file_reservations.total);
        let protected = self.held_payload_with_grants(floor)?;
        self.publish_root_with_required_dependencies(next, &entries, Some(protected))
    }
}

fn binding(pool: [u8; 16], extent: ReservedIntentExtent) -> Digest {
    let mut hash = blake3::Hasher::new_derive_key("tidefs:reserved-intent:extent:v2");
    hash.update(&pool);
    hash.update(&extent.member_id);
    hash.update(extent.dataset_id.as_bytes());
    hash.update(&extent.creation_txg.to_le_bytes());
    hash.update(&extent.offset.to_le_bytes());
    hash.update(&extent.length.to_le_bytes());
    *hash.finalize().as_bytes()
}

fn payload_len(sector: &Sector) -> usize {
    u32::from_le_bytes(sector[16..20].try_into().unwrap()) as usize
}

fn encode_head(binding: &Digest, offset: u64, head: Head) -> Sector {
    let mut sector = [0; SECTOR];
    sector[..8].copy_from_slice(HEAD);
    sector[8..16].copy_from_slice(&head.seq.to_le_bytes());
    sector[16..48].copy_from_slice(&head.chain);
    sector[48..56].copy_from_slice(&offset.to_le_bytes());
    let digest = checksum(binding, &[0; 32], &sector);
    sector[CHECKSUM..].copy_from_slice(&digest);
    sector
}

fn u64_at(bytes: &Sector, offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn checksum(binding: &Digest, parent: &Digest, sector: &Sector) -> Digest {
    let mut hash = blake3::Hasher::new_keyed(binding);
    hash.update(parent);
    hash.update(&sector[..CHECKSUM]);
    *hash.finalize().as_bytes()
}

fn head_offset(seq: u64) -> u64 {
    ((seq - 1) & 1) * SECTOR as u64
}

fn record_offset(seq: u64) -> u64 {
    // All callers bound seq to the number of sectors in the extent first.
    HEAD_BYTES + (seq - 1) * SECTOR as u64
}

fn corrupt(reason: &'static str) -> PoolRuntimeError {
    PoolRuntimeError::CorruptRoot(reason)
}

impl ReservedIntentLog<'_> {
    fn capacity(&self) -> u64 {
        ((self.extent.length - HEAD_BYTES) / SECTOR as u64).min(MAX_RECOVERY_BYTES / SECTOR as u64)
    }

    fn read(&self, offset: u64, buf: &mut Sector) -> Result<()> {
        self.owner.read_reserved_intent(self.extent.dataset_id, self.extent.creation_txg, offset, buf)
    }

    fn read_head(&self, offset: u64) -> Result<Head> {
        let mut sector = [0; SECTOR];
        self.read(offset, &mut sector)?;
        let seq = u64_at(&sector, 8);
        let chain = sector[16..48].try_into().unwrap();
        if &sector[..8] != HEAD || seq > self.capacity() || u64_at(&sector, 48) != offset
            || (seq == 0 && chain != [0; 32]) || (seq != 0 && head_offset(seq) != offset)
            || sector[56..CHECKSUM].iter().any(|&byte| byte != 0)
            || sector[CHECKSUM..] != checksum(&self.binding, &[0; 32], &sector)
        {
            return Err(corrupt("invalid reserved intent head; predecessor alone cannot authorize recovery"));
        }
        Ok(Head { seq, chain })
    }

    fn read_heads(&self) -> Result<(Head, Head)> {
        let a = self.read_head(0)?;
        let b = self.read_head(SECTOR as u64)?;
        if a.seq == 0 && b.seq == 0 {
            return Ok((a, b));
        }
        let (prior, selected) = if a.seq < b.seq { (a, b) } else { (b, a) };
        if selected.seq - prior.seq != 1 || (prior.seq == 0 && a.seq != 1) {
            return Err(corrupt("reserved intent heads do not name consecutive cuts"));
        }
        Ok((prior, selected))
    }

    fn verify_prefix(&self, prior: Head, selected: Head, mut capture: impl FnMut(&Sector)) -> Result<()> {
        if selected.seq > MAX_RECOVERY_BYTES / SECTOR as u64 {
            return Err(PoolRuntimeError::Bounds);
        }
        let covered = self.extent.covered;
        if covered.is_some_and(|cut| cut.sequence > selected.seq) {
            return Err(corrupt("reserved intent heads precede selected Pool coverage"));
        }
        let mut chain = [0; 32];
        let mut sector = [0; SECTOR];
        for seq in 1..=selected.seq {
            self.read(record_offset(seq), &mut sector)?;
            let len = payload_len(&sector);
            chain = checksum(&self.binding, &chain, &sector);
            if &sector[..8] != RECORD || u64_at(&sector, 8) != seq
                || !(1..=RECORD_CAPACITY).contains(&len)
                || sector[HEADER + len..CHECKSUM].iter().any(|&byte| byte != 0)
                || sector[CHECKSUM..] != chain
                || (prior.seq == seq && prior.chain != chain)
                || covered.is_some_and(|cut| cut.sequence == seq && cut.chain != chain)
            {
                return Err(corrupt("selected reserved intent prefix is corrupt"));
            }
            capture(&sector);
        }
        if selected.chain != chain { return Err(corrupt("reserved intent head does not match the selected prefix")); }
        Ok(())
    }

    /// The length of the checksum-verified selected prefix.
    #[doc(hidden)]
    pub fn selected_records(&self) -> u64 { self.selected.seq }

    /// Return the entire selected prefix or no records. Limit memory to the
    /// caller's sector budget and the pilot's maximum, even on corrupt media.
    #[doc(hidden)]
    pub fn read_verified_prefix(&self, byte_budget: u64) -> Result<VerifiedIntentPrefix> {
        let (prior, selected) = self.read_heads()?;
        if selected != self.selected {
            return Err(corrupt("reserved intent selection changed during recovery"));
        }
        if selected.seq > byte_budget.min(MAX_RECOVERY_BYTES) / SECTOR as u64 {
            return Err(PoolRuntimeError::Bounds);
        }
        let mut sectors = Vec::with_capacity(selected.seq as usize);
        self.verify_prefix(prior, selected, |sector| sectors.push(*sector))?;
        Ok(VerifiedIntentPrefix { dataset: self.extent.dataset_id, sectors })
    }

    /// Hand off one outstanding record only after checking the whole chain.
    /// A covered record is never inferred from names or sequence alone.
    #[doc(hidden)]
    pub fn prepare_single_replay(&self) -> Result<Option<(ReservedIntentReplay, Vec<u8>)>> {
        let covered = self.extent.covered.map_or(0, |cut| cut.sequence);
        if self.selected.seq == covered { return Ok(None); }
        if self.selected.seq != covered + 1 {
            return Err(corrupt("reserved replay pilot requires exactly one uncovered record"));
        }
        let prefix = self.read_verified_prefix(MAX_RECOVERY_BYTES)?;
        let record = prefix.records().last().unwrap();
        if self.owner.dataset_root(self.extent.dataset_id) != Some(&record.base) {
            return Err(corrupt("reserved replay record does not name the selected filesystem base"));
        }
        let replay = ReservedIntentReplay {
            extent: self.extent,
            pool: self.owner.pool.pool_guid(),
            next: CoveredPrefix { sequence: self.selected.seq, chain: self.selected.chain },
            base: record.base,
        };
        Ok(Some((replay, record.payload.to_vec())))
    }

    /// Persist an opaque record and then its head. This is not a filesystem
    /// acknowledgment. There is no wrap, overwrite of a selected record, or
    /// skip: once this extent fills, the caller must stop appending.
    #[doc(hidden)]
    pub fn append(&mut self, payload: &[u8]) -> Result<u64> {
        self.owner.ensure_writable_owner("append reserved intent record")?;
        if payload.is_empty() || payload.len() > RECORD_CAPACITY { return Err(PoolRuntimeError::Bounds); }
        if self.selected.seq == self.capacity() { return Err(tidefs_local_object_store::StoreError::NoSpace.into()); }
        let base = self.owner.dataset_root(self.extent.dataset_id).filter(|base| base.kind == DatasetRootKind::Filesystem)
            .ok_or(corrupt("reserved intent record has no selected filesystem base"))?;
        let seq = self.selected.seq + 1;
        let mut record = [0; SECTOR];
        record[..8].copy_from_slice(RECORD);
        record[8..16].copy_from_slice(&seq.to_le_bytes());
        record[16..20].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        record[20..28].copy_from_slice(&base.semantic_generation.to_le_bytes());
        record[28..60].copy_from_slice(base.object_key.as_bytes());
        record[60..HEADER].copy_from_slice(&base.digest);
        record[HEADER..HEADER + payload.len()].copy_from_slice(payload);
        let chain = checksum(&self.binding, &self.selected.chain, &record);
        record[CHECKSUM..].copy_from_slice(&chain);
        let next = Head { seq, chain };
        let head = encode_head(&self.binding, head_offset(seq), next);
        self.write_verify(record_offset(seq), &record)?;
        self.write_verify(head_offset(seq), &head)?;
        self.selected = next;
        Ok(seq)
    }

    fn write_verify(&mut self, offset: u64, bytes: &Sector) -> Result<()> {
        self.owner.write_sync_reserved_intent(self.extent.dataset_id, self.extent.creation_txg, offset, bytes)?;
        let mut observed = [0; SECTOR];
        let result = self.read(offset, &mut observed).and_then(|()| {
            if &observed == bytes { Ok(()) } else { Err(corrupt("reserved intent transfer readback differs")) }
        });
        if result.is_err() { self.owner.publication_requires_reopen = true; }
        result
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{PoolRedundancyPolicy, StoreOptions};
    use std::{fs, path::PathBuf};

    #[test]
    #[ignore = "fixture for reserved-geometry.py; takes only the scratch image it created"]
    fn head_cut_fixture() {
        let root = PathBuf::from(std::env::var_os("TIDEFS_QA_INTENT_MEDIA").unwrap());
        let member = root.join("member.img");
        assert_eq!(member.canonicalize().unwrap(), member);
        assert!(member.metadata().unwrap().is_file());
        assert_ne!(fs::read_link("/proc/self/ns/mnt").unwrap(), fs::read_link("/proc/1/ns/mnt").unwrap());
        let name = std::env::var("TIDEFS_QA_INTENT_POOL").unwrap();
        assert!(name.starts_with("qaintent"));
        let devices = std::slice::from_ref(&member);
        let metadata = root.join("extent-metadata");
        let opts = StoreOptions::default();
        let policy = PoolRedundancyPolicy::replicated(1);
        let open = || PoolRuntime::open_block_devices(&metadata, devices, &name, policy, &opts).unwrap();
        let mut pool = open();
        let mut extents: Vec<_> = pool.root.intent_extents.values().copied().collect();
        extents.sort_by_key(|extent| extent.offset);
        let [a, b]: [ReservedIntentExtent; 2] = extents.try_into().unwrap();
        let (a_id, a_birth) = (a.dataset_id, a.creation_txg);
        let (b_id, b_birth) = (b.dataset_id, b.creation_txg);
        let write_at = |pool: &mut PoolRuntime, extent: ReservedIntentExtent, offset, bytes: &Sector| {
            pool.write_sync_reserved_intent(extent.dataset_id, extent.creation_txg, offset, bytes).unwrap();
        };
        let read_at = |pool: &PoolRuntime, extent: ReservedIntentExtent, offset| {
            let mut bytes = [0; SECTOR];
            pool.read_reserved_intent(extent.dataset_id, extent.creation_txg, offset, &mut bytes).unwrap();
            bytes
        };
        assert!(pool.open_reserved_intent_log(a_id, a_birth).is_err());
        let pool_id = pool.pool.pool_guid();
        let genesis = encode_head(&binding(pool_id, a), SECTOR as u64, Head::default());
        for extent in [a, b] {
            for offset in [0, SECTOR as u64, HEAD_BYTES] {
                write_at(&mut pool, extent, offset, &[0; SECTOR]);
            }
            pool.activate_reserved_intent_for_test(extent.dataset_id, extent.creation_txg).unwrap();
        }
        let root_before = pool.generation();
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().selected_records(), 0);
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().append(b"first in a").unwrap(), 1);
        assert_eq!(pool.open_reserved_intent_log(b_id, b_birth).unwrap().append(b"first in b").unwrap(), 1);
        let b_head = read_at(&pool, b, 0);
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().append(b"second in a").unwrap(), 2);
        let newer = read_at(&pool, a, head_offset(2));
        let second = read_at(&pool, a, record_offset(2));
        assert_eq!(&second[HEADER..HEADER + 11], b"second in a");

        // The record is already durable. Model a cut before its head was written.
        write_at(&mut pool, a, head_offset(2), &genesis);
        drop(pool);
        let mut pool = open();
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().selected_records(), 1);
        assert_eq!(pool.open_reserved_intent_log(b_id, b_birth).unwrap().selected_records(), 1);
        assert_eq!(read_at(&pool, a, record_offset(2)), second);

        let mut torn = [0; SECTOR];
        torn[..1024].copy_from_slice(&newer[..1024]);
        write_at(&mut pool, a, head_offset(2), &torn);
        drop(pool);
        let mut pool = open();
        assert!(matches!(pool.open_reserved_intent_log(a_id, a_birth), Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(pool.open_reserved_intent_log(b_id, b_birth).unwrap().selected_records(), 1);
        write_at(&mut pool, a, head_offset(2), &newer);
        drop(pool);
        let mut pool = open();
        let first = read_at(&pool, a, 0);
        for offset in [0, SECTOR as u64] {
            write_at(&mut pool, a, offset, &[0; SECTOR]);
        }
        drop(pool);
        let mut pool = open();
        assert!(matches!(pool.open_reserved_intent_log(a_id, a_birth), Err(PoolRuntimeError::CorruptRoot(_))));
        write_at(&mut pool, a, 0, &first);
        write_at(&mut pool, a, head_offset(2), &newer);
        let wanted = *pool.dataset_root(a_id).unwrap();
        let log = pool.open_reserved_intent_log(a_id, a_birth).unwrap();
        assert!(matches!(log.read_verified_prefix(2 * SECTOR as u64 - 1), Err(PoolRuntimeError::Bounds)));
        let verified = log.read_verified_prefix(2 * SECTOR as u64).unwrap();
        let rows: Vec<_> = verified.records().map(|record| (record.sequence, record.base, record.payload)).collect();
        assert_eq!(rows, [(1, wanted, b"first in a".as_slice()), (2, wanted, b"second in a".as_slice())]);
        let mut corrupt_record = second;
        corrupt_record[HEADER] ^= 0x80;
        // Change the final record after opening. The snapshot must not
        // release even record 1. Its previously verified owned copy stays exact.
        write_at(log.owner, a, record_offset(2), &corrupt_record);
        assert!(matches!(log.read_verified_prefix(2 * SECTOR as u64), Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(verified.records().last().unwrap().payload, b"second in a");
        drop(pool);
        let mut pool = open();
        assert!(matches!(pool.open_reserved_intent_log(a_id, a_birth), Err(PoolRuntimeError::CorruptRoot(_))));
        write_at(&mut pool, a, record_offset(2), &second);
        let first = read_at(&pool, a, 0);
        write_at(&mut pool, a, 0, &b_head);
        drop(pool);
        let mut pool = open();
        assert!(pool.open_reserved_intent_log(a_id, a_birth).is_err());
        write_at(&mut pool, a, 0, &first);
        assert!(pool.open_reserved_intent_log(a_id, a_birth + 1).is_err());

        let mut log = pool.open_reserved_intent_log(a_id, a_birth).unwrap();
        let capacity = log.capacity();
        for seq in 3..=capacity {
            assert_eq!(log.append(&seq.to_le_bytes()).unwrap(), seq);
        }
        let before = fs::read(&member).unwrap();
        assert!(matches!(log.append(b"does not fit"), Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::NoSpace))));
        assert_eq!(fs::read(&member).unwrap(), before);
        assert_eq!(read_at(&pool, b, 0), b_head);
        assert_eq!(pool.open_reserved_intent_log(b_id, b_birth).unwrap().append(b"still writable in b").unwrap(), 2);
        drop(pool);
        let mut pool = PoolRuntime::open_block_devices_read_only(&metadata, devices, &name, policy, &opts).unwrap();
        assert_eq!(pool.generation(), root_before);
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().selected_records(), capacity);
        let mut log = pool.open_reserved_intent_log(b_id, b_birth).unwrap();
        assert_eq!(log.selected_records(), 2);
        assert!(matches!(log.append(b"read-only"), Err(PoolRuntimeError::Store(tidefs_local_object_store::StoreError::ReadOnly { .. }))));
        println!("verified snapshot: exact base refs and records; budget refusal, no partial delivery, erased heads refused");
        println!("head cuts: staged tail ignored; torn head, selected corruption and foreign head refused; {capacity} records full in A while B advances");
    }
}
