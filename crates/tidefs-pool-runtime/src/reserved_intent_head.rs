// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Append-only storage pilot. No operation replay or retirement is authorized here.
use crate::reserved_intent::ReservedIntentExtent;
use crate::{PoolRuntime, PoolRuntimeError, Result};
use tidefs_dataset_catalog::DatasetId;

const SECTOR: usize = 4096;
const HEAD_BYTES: u64 = 2 * SECTOR as u64;
const CHECKSUM: usize = SECTOR - 32;
const HEADER: usize = 20;
const RECORD_CAPACITY: usize = CHECKSUM - HEADER;
const HEAD: &[u8; 8] = b"TFSILH01";
const RECORD: &[u8; 8] = b"TFSILR01";
type Sector = [u8; SECTOR];
type Digest = [u8; 32];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Head {
    seq: u64,
    chain: Digest,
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
    /// Open an append-only extent. Two zero head sectors mean no selected
    /// records. A nonzero invalid head is ambiguous and refuses open.
    #[doc(hidden)]
    pub fn open_reserved_intent_log(
        &mut self, id: DatasetId, birth: u64,
    ) -> Result<ReservedIntentLog<'_>> {
        let extent = self.reserved_intent_extent(id, birth).ok_or(
            PoolRuntimeError::InvalidFilesystem("intent log requires an exact selected dataset extent"),
        )?;
        let mut hash = blake3::Hasher::new_derive_key("tidefs:reserved-intent:extent:v1");
        hash.update(&self.pool.pool_guid());
        hash.update(&extent.member_id);
        hash.update(extent.dataset_id.as_bytes());
        hash.update(&extent.creation_txg.to_le_bytes());
        hash.update(&extent.offset.to_le_bytes());
        hash.update(&extent.length.to_le_bytes());
        let binding = *hash.finalize().as_bytes();
        let mut log = ReservedIntentLog { owner: self, extent, binding, selected: Head::default() };
        log.selected = log.recover()?;
        Ok(log)
    }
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
        (self.extent.length - HEAD_BYTES) / SECTOR as u64
    }

    fn read(&self, offset: u64, buf: &mut Sector) -> Result<()> {
        self.owner.read_reserved_intent(self.extent.dataset_id, self.extent.creation_txg, offset, buf)
    }

    fn read_head(&self, offset: u64) -> Result<Option<Head>> {
        let mut sector = [0; SECTOR];
        self.read(offset, &mut sector)?;
        if sector == [0; SECTOR] { return Ok(None); }
        let seq = u64_at(&sector, 8);
        if &sector[..8] != HEAD || seq == 0 || seq > self.capacity() || head_offset(seq) != offset
            || sector[48..CHECKSUM].iter().any(|&byte| byte != 0)
            || sector[CHECKSUM..] != checksum(&self.binding, &[0; 32], &sector)
        {
            return Err(corrupt("invalid reserved intent head; predecessor alone cannot authorize recovery"));
        }
        Ok(Some(Head { seq, chain: sector[16..48].try_into().unwrap() }))
    }

    fn recover(&self) -> Result<Head> {
        let pair = [self.read_head(0)?, self.read_head(SECTOR as u64)?];
        let (prior, selected) = match pair {
            [None, None] => return Ok(Head::default()),
            [Some(head), None] if head.seq == 1 => (None, head),
            [Some(a), Some(b)] if a.seq.abs_diff(b.seq) == 1 => {
                if a.seq < b.seq { (Some(a), b) } else { (Some(b), a) }
            }
            _ => return Err(corrupt("reserved intent heads do not name consecutive cuts")),
        };
        let mut chain = [0; 32];
        let mut sector = [0; SECTOR];
        for seq in 1..=selected.seq {
            self.read(record_offset(seq), &mut sector)?;
            let len = u32::from_le_bytes(sector[16..20].try_into().unwrap()) as usize;
            chain = checksum(&self.binding, &chain, &sector);
            if &sector[..8] != RECORD || u64_at(&sector, 8) != seq
                || !(1..=RECORD_CAPACITY).contains(&len)
                || sector[HEADER + len..CHECKSUM].iter().any(|&byte| byte != 0)
                || sector[CHECKSUM..] != chain
                || prior.is_some_and(|head| head.seq == seq && head.chain != chain)
            {
                return Err(corrupt("selected reserved intent prefix is corrupt"));
            }
        }
        if selected.chain != chain { return Err(corrupt("reserved intent head does not match the selected prefix")); }
        Ok(selected)
    }

    /// The length of the checksum-verified selected prefix.
    #[doc(hidden)]
    pub fn selected_records(&self) -> u64 { self.selected.seq }

    /// Persist an opaque record and then its head. This is not a filesystem
    /// acknowledgment. There is no wrap, overwrite of a selected record, or
    /// skip: once this extent fills, the caller must stop appending.
    #[doc(hidden)]
    pub fn append(&mut self, payload: &[u8]) -> Result<u64> {
        self.owner.ensure_writable_owner("append reserved intent record")?;
        if payload.is_empty() || payload.len() > RECORD_CAPACITY { return Err(PoolRuntimeError::Bounds); }
        if self.selected.seq == self.capacity() { return Err(tidefs_local_object_store::StoreError::NoSpace.into()); }
        let seq = self.selected.seq + 1;
        let mut record = [0; SECTOR];
        record[..8].copy_from_slice(RECORD);
        record[8..16].copy_from_slice(&seq.to_le_bytes());
        record[16..20].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        record[HEADER..HEADER + payload.len()].copy_from_slice(payload);
        let chain = checksum(&self.binding, &self.selected.chain, &record);
        record[CHECKSUM..].copy_from_slice(&chain);
        let mut head = [0; SECTOR];
        head[..8].copy_from_slice(HEAD);
        head[8..16].copy_from_slice(&seq.to_le_bytes());
        head[16..48].copy_from_slice(&chain);
        let digest = checksum(&self.binding, &[0; 32], &head);
        head[CHECKSUM..].copy_from_slice(&digest);
        self.write_verify(record_offset(seq), &record)?;
        self.write_verify(head_offset(seq), &head)?;
        self.selected = Head { seq, chain };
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
        let root_before = pool.generation();
        assert!(pool.open_reserved_intent_log(a_id, a_birth).is_err()); // nonzero, not formatted
        for extent in [a, b] {
            write_at(&mut pool, extent, 0, &[0; SECTOR]);
            write_at(&mut pool, extent, SECTOR as u64, &[0; SECTOR]);
        }
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().selected_records(), 0);
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().append(b"first in a").unwrap(), 1);
        assert_eq!(pool.open_reserved_intent_log(b_id, b_birth).unwrap().append(b"first in b").unwrap(), 1);
        let b_head = read_at(&pool, b, 0);
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().append(b"second in a").unwrap(), 2);
        let newer = read_at(&pool, a, head_offset(2));
        let second = read_at(&pool, a, record_offset(2));
        assert_eq!(&second[HEADER..HEADER + 11], b"second in a");

        // The record is already durable. Model a cut before its head was written.
        write_at(&mut pool, a, head_offset(2), &[0; SECTOR]);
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
        assert_eq!(pool.open_reserved_intent_log(a_id, a_birth).unwrap().selected_records(), 2);
        let mut corrupt_record = second;
        corrupt_record[HEADER] ^= 0x80;
        write_at(&mut pool, a, record_offset(2), &corrupt_record);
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
        println!("head cuts: staged tail ignored; torn head, selected corruption and foreign head refused; {capacity} records full in A while B advances");
    }
}
