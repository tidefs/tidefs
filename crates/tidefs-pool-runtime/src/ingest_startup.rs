// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Closed inspection envelope for the singleton trial. No runtime publisher.
use super::{decode_pool_root, encode_pool_root, next_generation, semantic_root_key, take_array, take_u16, take_u64,
    CanonicalPoolRoot, DatasetId, DatasetRootKind, DatasetRootRef,
    IngestStartupRootIdentity, ObjectKey, Pool, PoolRuntimeError, ReplacementReadCredit, Result};
use tidefs_local_object_store::pool::{IngestDependencyIdentity, IngestInstalledPrepare};
use std::{collections::BTreeMap, ops::Range};

const INSPECTION_MAGIC: &[u8; 8] = b"TFSINSP3";
const TERMINAL_MAGIC: &[u8; 8] = b"TFSIFRZ2";
// The pair is inspection evidence, not an ordinary selectable composition.
const PREPARED_MAGIC: &[u8; 8] = b"TFSICMP1";
// Parent receipt, dataset, stream/head identity, and three charged ranges.
const COMPLETION_PREFIX_BYTES: usize = 8 + 32 + 16 + 5 * 8 + 32 + 6 * 8;
const MAX_DEPENDENCIES: usize = 64;
const MAPPING_ROW_BYTES: usize = 88;
const STREAM_ROW_BYTES: usize = MAPPING_ROW_BYTES + 8;
const DEPENDENCY_READ_CREDIT: ReplacementReadCredit = ReplacementReadCredit {
    reads: 4 * MAX_DEPENDENCIES as u64,
    bytes: 8 << 20,
};

/// A read-only filesystem graph input, not a graph verdict. All keys are
/// bound to exact births by the retained assignment. This value owns the
/// remaining startup budget and cannot be cloned or replenished.
pub struct IngestGraphRead<'a> {
    pool: &'a Pool,
    predecessor: DatasetRootRef,
    successor: DatasetRootRef,
    target: IngestStreamTarget,
    closure: IngestFrozenClosure,
    selected_reclaim: bool,
    ordered: Vec<IngestStreamExtent>,
    dependencies: BTreeMap<ObjectKey, IngestDependencyIdentity>,
    checked: BTreeMap<ObjectKey, (Vec<u8>, u64)>,
    budget: ReplacementReadCredit,
}

/// Identity read from the exact selected freeze envelope and terminal.
/// This does not establish signed filesystem coverage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IngestFrozenClosure {
    pub predecessor_root_birth: u64,
    pub predecessor_receipt_birth: u64,
    pub predecessor_receipt_digest: [u8; 32],
    pub stream: u64,
    pub terminal: IngestDependencyIdentity,
}

/// The destination identity and final logical size named by the terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IngestStreamTarget {
    pub inode: u64,
    pub inode_generation: u64,
    pub logical_len: u64,
}

/// One contiguous logical interval and its exact receipted operand.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IngestStreamExtent {
    pub logical_offset: u64,
    pub logical_len: u64,
    pub operand: IngestDependencyIdentity,
}

impl IngestGraphRead<'_> {
    pub fn roots(&self) -> (DatasetRootRef, DatasetRootRef) {
        (self.predecessor, self.successor)
    }

    pub fn closure(&self) -> IngestFrozenClosure {
        self.closure
    }

    /// The terminal's claim, in stream order (including repeated births).
    /// This does not establish that the signed layout matches it.
    pub fn frozen_stream(&self) -> (IngestStreamTarget, &[IngestStreamExtent]) {
        (self.target, &self.ordered)
    }

    /// Identity of a declared dependency, not proof it has been read.
    pub fn assigned_birth(&self, key: ObjectKey) -> Option<&IngestDependencyIdentity> {
        self.dependencies.get(&key)
    }

    /// Refuse selected reclaim or indexed filesystem companion records. No
    /// object reads, replay, or additional budget are available here.
    pub fn require_quiescent_filesystem(&self, companion_keys: &[ObjectKey]) -> Result<()> {
        if self.selected_reclaim {
            return Err(PoolRuntimeError::CorruptRoot("ingest coverage requires no selected filesystem reclaim index"));
        }
        Ok(self.pool.require_ingest_startup_absent(companion_keys)?)
    }

    pub fn read(&mut self, key: ObjectKey) -> Result<(Vec<u8>, u64)> {
        let expected = self.dependencies.get(&key)
            .ok_or(PoolRuntimeError::CorruptRoot("undeclared ingest graph dependency"))?;
        if let Some(checked) = self.checked.remove(&key) {
            return Ok(checked);
        }
        Ok(self.pool.read_ingest_startup_dependency(expected, &mut self.budget)?)
    }
}

pub(super) fn decode_selected(pool: &Pool, identity: IngestStartupRootIdentity, bytes: &[u8]) -> Result<CanonicalPoolRoot> {
    decode(pool, identity, bytes, false).map(|(root, _)| root)
}

pub(super) fn decode<'a>(pool: &'a Pool, identity: IngestStartupRootIdentity, bytes: &[u8], graph: bool)
    -> Result<(CanonicalPoolRoot, Option<IngestGraphRead<'a>>)>
{
    if !bytes.starts_with(INSPECTION_MAGIC) {
        return Ok((decode_pool_root(bytes)?, None));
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
    let landing_start = take_u64(bytes, &mut at)?;
    let landing_end = take_u64(bytes, &mut at)?;
    let inventory = take_array(bytes, &mut at)?;
    let dataset = DatasetId::from_bytes(take_array(bytes, &mut at)?);
    let stream = take_u64(bytes, &mut at)?;
    let head = IngestDependencyIdentity {
        pool: pool_id, member, topology,
        key: terminal_key(dataset, stream),
        payload_len: take_u64(bytes, &mut at)?,
        payload_birth: take_u64(bytes, &mut at)?,
        receipt_birth: take_u64(bytes, &mut at)?,
        receipt_digest: take_array(bytes, &mut at)?,
    };
    let plan_len = usize::from(take_u16(bytes, &mut at)?);
    let completion = if plan_len == 0 { None } else {
        if plan_len > 4096 { return Err(invalid()); }
        let metadata = take_u64(bytes, &mut at)?..take_u64(bytes, &mut at)?;
        let window = take_u64(bytes, &mut at)?..take_u64(bytes, &mut at)?;
        let birth = take_u64(bytes, &mut at)?;
        let semantic_generation = take_u64(bytes, &mut at)?;
        let digest = take_array(bytes, &mut at)?;
        let kind = DatasetRootKind::Filesystem;
        let key = semantic_root_key(dataset, kind, semantic_generation, digest);
        let reference = DatasetRootRef { dataset_id: dataset, kind, object_key: key, digest, semantic_generation };
        let dependency = IngestDependencyIdentity {
            pool: pool_id, member, topology, key,
            payload_len: take_u64(bytes, &mut at)?,
            payload_birth: take_u64(bytes, &mut at)?,
            receipt_birth: take_u64(bytes, &mut at)?,
            receipt_digest: take_array(bytes, &mut at)?,
        };
        let plan = bytes.get(at..at + plan_len).ok_or_else(invalid)?;
        at += plan_len;
        let count = usize::from(take_u16(bytes, &mut at)?);
        if count >= MAX_DEPENDENCIES { return Err(invalid()); }
        let mut extra = Vec::with_capacity(count);
        for _ in 0..count {
            let dep = IngestDependencyIdentity {
                pool: pool_id, member, topology,
                key: ObjectKey::from_bytes32(take_array(bytes, &mut at)?),
                payload_len: take_u64(bytes, &mut at)?,
                payload_birth: take_u64(bytes, &mut at)?,
                receipt_birth: take_u64(bytes, &mut at)?,
                receipt_digest: take_array(bytes, &mut at)?,
            };
            if dep.key == head.key || dep.payload_len == 0 || dep.payload_birth >= dep.receipt_birth
                || dep.receipt_birth >= root_birth || dep.key == dependency.key
                || extra.last().is_some_and(|prior: &IngestDependencyIdentity| prior.key >= dep.key)
            {
                return Err(invalid());
            }
            extra.push(dep);
        }
        Some((metadata, window, birth, reference, dependency, plan, extra))
    };
    if pool_id != pool.pool_guid() || !identity.matches_position(member, topology, root_birth, receipt_birth)
        || stream == 0 || head.payload_birth >= head.receipt_birth || head.receipt_birth >= root_birth
    {
        return Err(invalid());
    }
    let root = decode_pool_root(&bytes[at..])?;
    if generation != root.generation || generation == 0
        || root.pack_directory.is_some() || root.replicated_volume.is_some()
    {
        return Err(invalid());
    }
    let base = root.dataset_roots.get(&dataset).filter(|base| base.kind == DatasetRootKind::Filesystem)
        .ok_or_else(invalid)?;
    // The dependency reads all share the fixed budget. No map rows come from the envelope.
    let mut budget = DEPENDENCY_READ_CREDIT;
    let bytes = pool.read_ingest_startup_head(&head, &mut budget)?;
    let invalid = || PoolRuntimeError::CorruptRoot("invalid closed ingest terminal record");
    if !bytes.starts_with(TERMINAL_MAGIC) {
        return Err(invalid());
    }
    let mut at = TERMINAL_MAGIC.len();
    if take_array::<16>(&bytes, &mut at)? != *dataset.as_bytes()
        || take_u64(&bytes, &mut at)? != stream
        || take_array::<32>(&bytes, &mut at)? != *base.object_key.as_bytes()
        || take_array::<32>(&bytes, &mut at)? != base.digest
        || take_u64(&bytes, &mut at)? != base.semantic_generation
    {
        return Err(invalid());
    }
    let target = IngestStreamTarget {
        inode: take_u64(&bytes, &mut at)?,
        inode_generation: take_u64(&bytes, &mut at)?,
        logical_len: take_u64(&bytes, &mut at)?,
    };
    let count = usize::from(take_u16(&bytes, &mut at)?);
    if target.inode == 0 || target.inode_generation == 0 || target.logical_len == 0
        || !(1..=MAX_DEPENDENCIES).contains(&count) || at + count * STREAM_ROW_BYTES != bytes.len()
    {
        return Err(invalid());
    }
    let mut ordered = (graph && completion.is_some()).then(|| Vec::with_capacity(count));
    let mut mapped_bytes = 0_u64;
    let mut dependencies = Vec::with_capacity(count);
    for _ in 0..count {
        let logical_len = take_u64(&bytes, &mut at)?;
        let dep = IngestDependencyIdentity {
            pool: pool_id, member, topology,
            key: ObjectKey::from_bytes32(take_array(&bytes, &mut at)?),
            payload_len: take_u64(&bytes, &mut at)?,
            payload_birth: take_u64(&bytes, &mut at)?,
            receipt_birth: take_u64(&bytes, &mut at)?,
            receipt_digest: take_array(&bytes, &mut at)?,
        };
        if dep.key == head.key || dep.payload_birth >= dep.receipt_birth || dep.receipt_birth >= head.payload_birth {
            return Err(invalid());
        }
        let end = mapped_bytes.checked_add(logical_len)
            .filter(|&sum| logical_len != 0 && dep.payload_len != 0 && sum <= target.logical_len)
            .ok_or_else(invalid)?;
        if let Some(ordered) = &mut ordered {
            ordered.push(IngestStreamExtent { logical_offset: mapped_bytes, logical_len, operand: dep });
        }
        mapped_bytes = end;
        dependencies.push(dep);
    }
    if mapped_bytes != target.logical_len {
        return Err(invalid());
    }
    dependencies.sort_unstable_by_key(|dep| dep.key);
    if dependencies.windows(2).any(|pair| pair[0].key == pair[1].key && pair[0] != pair[1]) {
        return Err(invalid());
    }
    dependencies.dedup();
    let invalid = || PoolRuntimeError::CorruptRoot("invalid closed ingest inspection envelope");
    let mut supplied = None;
    if let Some((metadata, window, birth, reference, dependency, plan, extra)) = completion {
        if reference.semantic_generation <= base.semantic_generation || !(1..=8192).contains(&dependency.payload_len)
            || dependency.payload_birth >= dependency.receipt_birth || dependency.receipt_birth >= root_birth
            || birth <= receipt_birth
        {
            return Err(invalid());
        }
        let hold = start..end;
        let landing = landing_start..landing_end;
        let expected = encode_completion(&root, birth, reference, identity.receipt_digest(), &ClosedThrough {
            stream, head, logical_len: target.logical_len, ranges: [&hold, &landing, &metadata],
        })?;
        let installed = pool.verify_ingest_startup_assignment(identity, &IngestInstalledPrepare {
            parent_inventory: inventory, hold, landing, metadata, window,
            root_birth: birth, receipt_birth: birth.checked_add(1).ok_or_else(invalid)?, root: &expected, receipt_plan: plan,
        })?;
        let checked = pool.read_ingest_startup_dependency(&dependency, &mut budget)?;
        if blake3::hash(&checked.0).as_bytes() != &reference.digest { return Err(invalid()); }
        if !installed { ordered = None; }
        supplied = Some((reference, dependency, checked, extra));
    } else {
        pool.verify_ingest_startup_landing(inventory, start..end, landing_start..landing_end)?;
    }
    let mut checked = BTreeMap::new();
    pool.visit_ingest_startup_dependencies(&dependencies, &mut budget, |key, bytes, generation| {
        if ordered.is_some() { checked.insert(key, (bytes, generation)); }
    })?;
    let reader = if let Some((successor, typed, body, extra)) = supplied {
        let mut declared: BTreeMap<_, _> = dependencies.into_iter().map(|dep| (dep.key, dep)).collect();
        for dep in extra.into_iter().chain([typed]) {
            if declared.insert(dep.key, dep).is_some_and(|prior| prior != dep) { return Err(invalid()); }
        }
        if declared.len() > MAX_DEPENDENCIES { return Err(invalid()); }
        ordered.map(|ordered| {
            checked.insert(typed.key, body);
            let closure = IngestFrozenClosure {
                predecessor_root_birth: root_birth,
                predecessor_receipt_birth: receipt_birth,
                predecessor_receipt_digest: identity.receipt_digest(),
                stream,
                terminal: head,
            };
            IngestGraphRead { pool, predecessor: base, successor, target, closure, ordered, dependencies: declared, checked, budget,
                selected_reclaim: root.filesystem_reclaim_indexes.contains_key(&dataset) }
        })
    } else { None };
    Ok((root, reader))
}

struct ClosedThrough<'a> {
    stream: u64,
    head: IngestDependencyIdentity,
    logical_len: u64,
    // Keep the hold, landing and I1 metadata charged. The new append
    // window is not a retired range. Store checks the exact geometry.
    ranges: [&'a Range<u64>; 3],
}

fn encode_completion(
    root: &CanonicalPoolRoot, birth: u64, reference: DatasetRootRef, parent: [u8; 32], closed: &ClosedThrough<'_>,
) -> Result<Vec<u8>> {
    let mut next = root.clone();
    next.generation = next_generation(root.generation)?;
    next.dataset_roots.insert(reference.dataset_id, reference);
    next.member_next_records.insert(closed.head.member, birth);
    let mut bytes = PREPARED_MAGIC.to_vec();
    bytes.extend_from_slice(&parent);
    bytes.extend_from_slice(reference.dataset_id.as_bytes());
    for value in [closed.stream, closed.head.payload_len, closed.head.payload_birth, closed.head.receipt_birth, closed.logical_len] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&closed.head.receipt_digest);
    for range in closed.ranges {
        bytes.extend_from_slice(&range.start.to_le_bytes());
        bytes.extend_from_slice(&range.end.to_le_bytes());
    }
    debug_assert_eq!(bytes.len(), COMPLETION_PREFIX_BYTES);
    bytes.extend_from_slice(&encode_pool_root(&next));
    Ok(bytes)
}

fn terminal_key(dataset: DatasetId, stream: u64) -> ObjectKey {
    let mut name = [0; 32];
    name[..8].copy_from_slice(TERMINAL_MAGIC);
    name[8..24].copy_from_slice(dataset.as_bytes());
    name[24..].copy_from_slice(&stream.to_le_bytes());
    ObjectKey::from_name(name)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{canonical_pool_root_key, encode_pool_root, tests::runtime, DatasetFlags, DatasetRootRef,
        DatasetType, DeviceIoClass, StoreOptions, SyncGuarantee, ROOT_DATASET_ID};
    use std::{fs, io::Read, os::unix::fs::FileExt};
    use tidefs_local_object_store::pool::{AdmittedPoolMember, AdmittedPoolOpen, PoolProperties};
    use tidefs_local_object_store::pool_label::POOL_LABEL_SIZE;

    type MappingRow = (ObjectKey, u64, u64, u64, [u8; 32]);

    #[test]
    fn closed_ingest_uses_only_the_selected_envelope() {
        let scratch = tempfile::tempdir().unwrap();
        let mut owner = if let Some(path) = std::env::var_os("TIDEFS_TEST_INGEST_ENVELOPE_MEMBER") {
            use std::os::unix::fs::FileTypeExt;
            let path = std::path::PathBuf::from(path);
            assert!(path.metadata().unwrap().file_type().is_block_device());
            crate::PoolRuntime::open_block_devices(scratch.path(), &[path], "tank",
                Default::default(), &StoreOptions::default()).unwrap()
        } else {
            runtime(scratch.path())
        };
        let dataset = ROOT_DATASET_ID;
        owner.create_dataset_with_root("root", dataset, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"base filesystem root").unwrap();
        let write_dependency = |pool: &mut Pool, key: ObjectKey, payload: &[u8]| -> (MappingRow, [u8; 16]) {
            let (body, placement) = pool.put_with_receipt(DeviceIoClass::Data, key, payload).unwrap();
            let store = pool.raw_primary_store();
            let location = store.list_keys_including_internal().into_iter()
                .filter(|key| key.as_bytes().starts_with(b"TFSPRCPT"))
                .filter_map(|key| store.location_of(key))
                .find(|receipt| receipt.sequence == body.sequence + 1).unwrap();
            let wire = store.get_at_location(location).unwrap();
            ((key, body.len, body.sequence, location.sequence, *blake3::hash(&wire).as_bytes()),
                placement.targets[0].device_guid)
        };
        let (first, member) = write_dependency(&mut owner.pool, ObjectKey::from_name(b"first"), b"retained dependency");
        let (second, _) = write_dependency(&mut owner.pool, ObjectKey::from_name(b"other"), b"different tail");
        // Encode in mapping order, deliberately not in Pool's key order.
        let (first, second) = if first.0 > second.0 { (first, second) } else { (second, first) };
        let head_bytes = first.1 + second.1;
        let pool_id = owner.pool.pool_guid();
        let topology = owner.pool.placement_epoch();
        let config = owner.pool.config().clone();
        let path = config.devices[0].path.clone();
        let options = StoreOptions::default();
        let open_closed_pool = || {
            let file = fs::File::open(&path).unwrap();
            let mut selected_label = vec![0; POOL_LABEL_SIZE];
            file.read_exact_at(&mut selected_label, 0).unwrap();
            Pool::open_admitted(config.clone(), PoolProperties::default(), &options,
                AdmittedPoolOpen::IngestStartupInspection,
                [(path.clone(), AdmittedPoolMember { file, selected_label })].into())
        };
        let inspect = || open_closed_pool().unwrap();

        let composition = owner.root.clone();
        let base = composition.dataset_roots.get(&dataset).unwrap();
        let canonical = canonical_pool_root_key();
        let inner = encode_pool_root(&composition);

        // Create two large gaps separated by a live record. The selected
        // checkpoint can reuse only one as its exclusive append window.
        let data = vec![0x75; 1 << 20];
        let mut retired = Vec::new();
        let mut at = 0;
        for i in 0..56_u64 {
            let key = ObjectKey::from_name(i.to_le_bytes());
            if i < 32 {
                owner.pool.put_with_receipt(DeviceIoClass::Data, key, &data).unwrap();
                retired.push(key);
            } else {
                owner.pool.raw_primary_store_mut().put(key, &data).unwrap();
            }
            if i == 0 {
                at = owner.pool.raw_primary_store().location_of(key).unwrap().record_offset.next_multiple_of(4096) + (1 << 20);
            }
        }
        owner.pool.sync_all().unwrap();
        assert!(owner.pool.has_raw_checkpoint_work_for_files());
        let (installed, omitted) = owner.pool.checkpoint_one_raw_member_online_with_retirement(
            None, &retired, |_, body| body == data.as_slice(),
        ).unwrap();
        assert!(installed > 0);
        assert_eq!(omitted.len(), retired.len());
        owner.pool.sync_all().unwrap();
        let cold = inspect();
        let tail = 62 << 20;
        let (excluded, appendable) = match (
            cold.verify_ingest_startup_workspace(at..at + 4096).is_ok(),
            cold.verify_ingest_startup_workspace(tail..tail + 4096).is_ok(),
        ) {
            (true, false) => (at, tail),
            (false, true) => (tail, at),
            result => panic!("expected one excluded and one appendable range: {result:?}"),
        };
        drop(cold);
        let image = || {
            let mut file = fs::File::open(&path).unwrap().take(64 << 20);
            let mut digest = blake3::Hasher::new();
            let mut buf = [0; 65536];
            loop {
                let count = file.read(&mut buf).unwrap();
                if count == 0 { break; }
                digest.update(&buf[..count]);
            }
            digest.finalize()
        };
        let hold = excluded..excluded + 2 * 4096;
        let landing = hold.end..hold.end + 2 * 4096;
        let terminal_with = |stream: u64, base: DatasetRootRef, target: IngestStreamTarget,
                             rows: &[MappingRow], logical_len: fn(u64) -> u64| {
            let mut encoded = TERMINAL_MAGIC.to_vec();
            encoded.extend_from_slice(base.dataset_id.as_bytes());
            encoded.extend_from_slice(&stream.to_le_bytes());
            encoded.extend_from_slice(base.object_key.as_bytes());
            encoded.extend_from_slice(&base.digest);
            encoded.extend_from_slice(&base.semantic_generation.to_le_bytes());
            for value in [target.inode, target.inode_generation, target.logical_len] {
                encoded.extend_from_slice(&value.to_le_bytes());
            }
            encoded.extend_from_slice(&(rows.len() as u16).to_le_bytes());
            for &(key, len, birth, receipt_birth, digest) in rows {
                encoded.extend_from_slice(&logical_len(len).to_le_bytes());
                encoded.extend_from_slice(key.as_bytes());
                for value in [len, birth, receipt_birth] {
                    encoded.extend_from_slice(&value.to_le_bytes());
                }
                encoded.extend_from_slice(&digest);
            }
            encoded
        };
        let terminal = |stream, base, width, rows: &[MappingRow]| {
            terminal_with(stream, base, IngestStreamTarget { inode: 7, inode_generation: 3, logical_len: width }, rows, |n| n)
        };
        let write_head = |pool: &mut Pool, stream, base, width, rows: &[MappingRow]| {
            write_dependency(pool, terminal_key(dataset, stream), &terminal(stream, base, width, rows)).0
        };
        let publish_with_assignment = |pool: &mut Pool, wrong_birth: bool, range: std::ops::Range<u64>,
                                       landing: std::ops::Range<u64>, inventory: [u8; 32],
                                       stream: u64, head: MappingRow| {
            let next = pool.raw_member_next_records()[&member];
            let mut encoded = INSPECTION_MAGIC.to_vec();
            encoded.extend_from_slice(&pool_id);
            encoded.extend_from_slice(&member);
            for value in [topology, composition.generation, next - u64::from(wrong_birth), next + 1,
                range.start, range.end, landing.start, landing.end] {
                encoded.extend_from_slice(&value.to_le_bytes());
            }
            encoded.extend_from_slice(&inventory);
            encoded.extend_from_slice(dataset.as_bytes());
            for value in [stream, head.1, head.2, head.3] {
                encoded.extend_from_slice(&value.to_le_bytes());
            }
            encoded.extend_from_slice(&head.4);
            encoded.extend_from_slice(&0_u16.to_le_bytes());
            encoded.extend_from_slice(&inner);
            let root = pool.put(DeviceIoClass::Data, canonical, &encoded).unwrap();
            assert_eq!(root.sequence, next);
            pool.sync_all().unwrap();
        };
        let bad_hold = "must match the installed hold";
        let head = write_head(&mut owner.pool, 1, base, head_bytes, &[first, second]);
        let inventory_identity = |pool: &Pool| pool.raw_primary_store().ingest_inventory_identity_for_test().unwrap();
        let earlier_inventory = inventory_identity(&owner.pool);
        publish_with_assignment(&mut owner.pool, false, hold.clone(), landing.clone(), earlier_inventory, 1, head);
        let before = image();
        let unheld = inspect();
        unheld.verify_ingest_startup_workspace(hold.clone()).unwrap();
        let Err(error) = crate::PoolRuntime::open(unheld) else { panic!("a free range is not a hold"); };
        assert!(error.to_string().contains(bad_hold), "{error}");
        assert_eq!(image(), before);

        // Keep the fixture's later I1 metadata and short append window in
        // the same excluded gap as the landing.
        let excluded_completion = landing.start..landing.end + (128 << 10);
        owner.pool.raw_primary_store_mut().install_ingest_hold_for_test(hold.clone(), Some(excluded_completion)).unwrap();
        let inventory = inventory_identity(&owner.pool);
        assert_ne!(earlier_inventory, inventory);
        let publish = |pool: &mut Pool, wrong_birth, range, stream, head| {
            publish_with_assignment(pool, wrong_birth, range, landing.clone(), inventory, stream, head);
        };
        let bad_envelope = Some("invalid closed ingest inspection envelope");
        let bad_head = Some("invalid closed ingest terminal record");
        let bad_dependency = Some("exact receipted dependency");
        let mut bad_receipt = second;
        bad_receipt.4[0] ^= 1;
        let inflated_first = (first.0, head_bytes, first.2, first.3, first.4);
        let conflicting_first = (first.0, first.1, first.2, first.3, [0; 32]);
        let wrong_base = DatasetRootRef { semantic_generation: base.semantic_generation + 1, ..base };
        let same_bytes_other_birth = (head.0, head.1, head.2 - 1, head.3, head.4);
        for (i, (birth, range, width, rows, error)) in [
            (true, hold.clone(), head_bytes, &[first, second][..], bad_envelope),
            (false, hold.clone(), head_bytes, &[first, bad_receipt], bad_dependency),
            (false, appendable..appendable + 4096, head_bytes, &[first, second], Some(bad_hold)),
            (false, hold.start..hold.end - 4096, head_bytes, &[first, second], Some(bad_hold)),
            (false, hold.start + 4096..hold.end + 4096, head_bytes, &[first, second], Some(bad_hold)),
            (false, hold.clone(), head_bytes, &[first], bad_head),
            (false, hold.clone(), head_bytes, &[inflated_first], bad_dependency),
            (false, hold.clone(), 2 * first.1, &[first, conflicting_first], bad_head),
            (false, hold.clone(), 2 * first.1, &[first, first], None),
            (false, hold.clone(), head_bytes, &[first, second], None),
        ].into_iter().enumerate() {
            let stream = (i + 2) as u64;
            let head = write_head(&mut owner.pool, stream, base, width, rows);
            publish(&mut owner.pool, birth, range, stream, head);
            let before = image();
            let opened = crate::PoolRuntime::open(inspect());
            if let Some(reason) = error {
                let Err(error) = opened else { panic!("accepted {reason}"); };
                assert!(error.to_string().contains(reason), "{error}");
            } else {
                let opened = opened.unwrap();
                assert_eq!(opened.generation(), composition.generation);
                assert!(opened.ingest_startup_root_identity().is_some());
                assert!(opened.raw_canonical_selection.is_none());
                let ordinary = Pool::open_read_only_existing(config.clone(), PoolProperties::default(), &options).unwrap();
                assert!(matches!(crate::PoolRuntime::open(ordinary), Err(PoolRuntimeError::CorruptRoot("bad Pool-root header"))));
            }
            assert_eq!(image(), before);
        }
        let wrong_base_head = write_head(&mut owner.pool, 20, wrong_base, head_bytes, &[first, second]);
        let wrong_stream_head = write_dependency(&mut owner.pool, terminal_key(dataset, 21),
            &terminal(1, base, head_bytes, &[first, second])).0;
        for (stream, head, reason) in [(1, same_bytes_other_birth, bad_dependency),
            (20, wrong_base_head, bad_head), (21, wrong_stream_head, bad_head)] {
            publish(&mut owner.pool, false, hold.clone(), stream, head);
            let before = image();
            let Err(error) = crate::PoolRuntime::open(inspect()) else { panic!("accepted a mismatched terminal record"); };
            assert!(error.to_string().contains(reason.unwrap()), "{error}");
            assert_eq!(image(), before);
        }

        let open_closed = || crate::PoolRuntime::open(open_closed_pool()?);
        let bound_head = write_head(&mut owner.pool, 24, base, head_bytes, &[first, second]);
        let store = owner.pool.raw_primary_store();
        let retained = store.location_of(first.0).unwrap().record_offset / 4096 * 4096;
        let active = store.location_of(bound_head.0).unwrap().record_offset.next_multiple_of(4096);
        let bad_shape = "two disjoint aligned slots";
        let not_excluded = "must be excluded from a settled raw checkpoint";
        for (invalid, reason) in [
            (hold.clone(), bad_shape),
            (landing.start..landing.end - 4096, bad_shape),
            (u64::MAX - 4095..u64::MAX, bad_shape),
            (landing.start + 1..landing.end + 1, not_excluded),
            (retained..retained + 8192, not_excluded),
            (active..active + 8192, not_excluded),
        ] {
            publish_with_assignment(&mut owner.pool, false, hold.clone(), invalid, inventory, 24, bound_head);
            let before = image();
            let Err(error) = open_closed() else { panic!("accepted an invalid landing range"); };
            assert!(error.to_string().contains(reason), "{error}");
            assert_eq!(image(), before);
        }
        // The authenticated root and terminal stay valid. Only the named
        // inventory differs; the hold and the empty landing have not moved.
        publish_with_assignment(&mut owner.pool, false, hold.clone(), landing.clone(), earlier_inventory, 24, bound_head);
        let before = image();
        let Err(error) = open_closed() else { panic!("accepted the former inventory identity"); };
        assert!(error.to_string().contains("successor links to the assigned inventory but is not verified"), "{error}");
        assert_eq!(image(), before);
        publish(&mut owner.pool, false, hold.clone(), 24, bound_head);
        let before = image();
        assert!(open_closed().unwrap().ingest_startup_root_identity().is_some());
        assert_eq!(image(), before);
        let predecessor = write_head(&mut owner.pool, 22, base, head_bytes, &[first, second]);
        publish(&mut owner.pool, false, hold.clone(), 22, predecessor);
        let selected = open_closed().unwrap().ingest_startup_root_identity().unwrap();

        let candidate = write_head(&mut owner.pool, 23, base, head_bytes, &[first, second]);
        let location = owner.pool.raw_primary_store().location_of(candidate.0).unwrap();
        let disk = fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let damage = [
            ("header", location.record_offset),
            ("payload", location.payload_offset),
            ("footer", location.payload_offset + location.payload_len),
        ].map(|(part, offset)| {
            let mut original = [0];
            disk.read_exact_at(&mut original, offset).unwrap();
            (part, offset, original)
        });
        let set_byte = |offset, bytes: [u8; 1]| {
            disk.write_all_at(&bytes, offset).unwrap();
            disk.sync_data().unwrap();
        };

        // A torn ordinary tail is not a clean stop even when the fixed
        // receipt still selects the predecessor. Do not waive that gate.
        let (_, header, original) = damage[0];
        set_byte(header, [original[0] ^ 1]);
        let before = image();
        let Err(error) = open_closed() else { panic!("accepted a torn ordinary stop"); };
        assert!(error.to_string().contains("one exact settled canonical root"), "{error}");
        assert_eq!(image(), before);
        set_byte(header, original);

        // Copy an image containing the whole candidate frame to the held
        // workspace. This simulates retry residue, not publication there.
        let mut staged = [0; 4096];
        assert!(damage[2].1 - location.record_offset + 16 <= staged.len() as u64);
        disk.read_exact_at(&mut staged, location.record_offset).unwrap();
        disk.write_all_at(&staged, hold.start).unwrap();
        disk.sync_data().unwrap();
        for (part, offset, original) in damage {
            let held_offset = hold.start + (offset - location.record_offset);
            set_byte(held_offset, [original[0] ^ 1]);
            let before = image();
            let opened = open_closed().unwrap_or_else(|error| panic!("unselected held {part}: {error}"));
            assert_eq!(opened.ingest_startup_root_identity(), Some(selected));
            assert_eq!(image(), before);
            set_byte(held_offset, original);
        }

        publish(&mut owner.pool, false, hold.clone(), 23, candidate);
        let successor = open_closed().unwrap().ingest_startup_root_identity().unwrap();
        assert_ne!(successor, selected);
        for (part, offset, original) in damage {
            set_byte(offset, [original[0] ^ 1]);
            let before = image();
            let Err(error) = open_closed() else { panic!("accepted selected terminal with damaged {part}"); };
            eprintln!("selected terminal {part}: {error}");
            assert_eq!(image(), before);
            set_byte(offset, original);
            assert_eq!(open_closed().unwrap().ingest_startup_root_identity(), Some(successor));
        }

        // Build I1 from the declaration, not from anything in the slots.
        let reference = crate::PoolRuntime::dataset_root_reference(dataset, DatasetRootKind::Filesystem,
            base.semantic_generation + 1, b"next typed filesystem root");
        let (typed, _) = write_dependency(&mut owner.pool, reference.object_key, b"next typed filesystem root");
        let (extra, _) = write_dependency(&mut owner.pool, ObjectKey::from_name(b"graph metadata"), b"declared metadata");
        let (stale, _) = write_dependency(&mut owner.pool, ObjectKey::from_name(b"stale metadata"), b"same metadata");
        let (reborn, _) = write_dependency(&mut owner.pool, stale.0, b"same metadata");
        assert_ne!(stale.2, reborn.2);
        let target = IngestStreamTarget { inode: 7, inode_generation: 3, logical_len: head_bytes + first.1 - 3 };
        for (stream, bad_target, width) in [
            (26, IngestStreamTarget { inode: 0, ..target }, (|n| n - 1) as fn(u64) -> u64),
            (27, IngestStreamTarget { inode_generation: 0, ..target }, |n| n - 1),
            (28, target, |_| 0),
            (29, IngestStreamTarget { logical_len: u64::MAX, ..target }, |_| u64::MAX),
        ] {
            let body = terminal_with(stream, base, bad_target, &[first, second, first], width);
            let head = write_dependency(&mut owner.pool, terminal_key(dataset, stream), &body).0;
            publish(&mut owner.pool, false, hold.clone(), stream, head);
            let before = image();
            let Err(error) = open_closed() else { panic!("accepted bad logical terminal stream {stream}"); };
            assert!(matches!(error, PoolRuntimeError::CorruptRoot("invalid closed ingest terminal record")), "{error}");
            assert_eq!(image(), before);
        }
        let body = terminal_with(25, base, target, &[first, second, first], |n| n - 1);
        let head = write_dependency(&mut owner.pool, terminal_key(dataset, 25), &body).0;
        let mut next = composition.clone();
        next.generation += 1;
        next.dataset_roots.insert(dataset, reference);
        next.member_next_records.insert(member, 1);
        let plan = owner.pool.ingest_receipt_plan_for_test(COMPLETION_PREFIX_BYTES + encode_pool_root(&next).len()).unwrap();
        let frozen_birth = owner.pool.raw_member_next_records()[&member];
        let birth = frozen_birth + 2;
        let metadata_start = landing.end;
        let metadata_end = metadata_start + owner.pool.raw_primary_store().ingest_inventory_bytes_for_test(4).unwrap();
        let window = metadata_end..metadata_end + 4096;
        let hold = excluded..landing.start;
        let mut frozen = INSPECTION_MAGIC.to_vec();
        frozen.extend_from_slice(&pool_id);
        frozen.extend_from_slice(&member);
        for value in [topology, composition.generation, frozen_birth, frozen_birth + 1, hold.start, hold.end, landing.start, landing.end] {
            frozen.extend_from_slice(&value.to_le_bytes());
        }
        frozen.extend_from_slice(&inventory);
        frozen.extend_from_slice(dataset.as_bytes());
        for value in [25, head.1, head.2, head.3] {
            frozen.extend_from_slice(&value.to_le_bytes());
        }
        frozen.extend_from_slice(&head.4);
        frozen.extend_from_slice(&(plan.len() as u16).to_le_bytes());
        for value in [metadata_start, metadata_end, window.start, window.end, birth, reference.semantic_generation] {
            frozen.extend_from_slice(&value.to_le_bytes());
        }
        frozen.extend_from_slice(&reference.digest);
        for value in [typed.1, typed.2, typed.3] {
            frozen.extend_from_slice(&value.to_le_bytes());
        }
        frozen.extend_from_slice(&typed.4);
        frozen.extend_from_slice(&plan);
        frozen.extend_from_slice(&2_u16.to_le_bytes());
        let mut graph_rows = [extra, stale];
        graph_rows.sort_unstable_by_key(|row| row.0);
        for (key, len, body, receipt, digest) in graph_rows {
            frozen.extend_from_slice(key.as_bytes());
            for value in [len, body, receipt] {
                frozen.extend_from_slice(&value.to_le_bytes());
            }
            frozen.extend_from_slice(&digest);
        }
        frozen.extend_from_slice(&inner);
        // The immediate canonical put already seals and selects the pair.
        // A later generic drain may append deferred accounting records.
        assert_eq!(owner.pool.put(DeviceIoClass::Data, canonical, &frozen).unwrap().sequence, frozen_birth);
        assert_eq!(owner.pool.raw_member_next_records()[&member], birth, "frontier after publishing frozen root");
        assert_eq!(inspect().raw_member_next_records()[&member], birth, "frontier after cold open");
        let before = image();
        let unused = open_closed().unwrap();
        let selected = unused.ingest_startup_root_identity().unwrap();
        assert_eq!(unused.dataset_root(dataset), Some(base));
        drop(unused);
        let result = crate::PoolRuntime::inspect_ingest_graph(inspect(), |_: IngestGraphRead<'_>| -> Result<()> {
            panic!("unused landing must not expose an installed graph")
        }).unwrap();
        assert_eq!(result, None);
        assert_eq!(image(), before);

        let metadata = metadata_start..metadata_end;
        let prepared = encode_completion(&composition, birth, reference, selected.receipt_digest(), &ClosedThrough {
            stream: 25,
            head: IngestDependencyIdentity {
                pool: pool_id, member, topology, key: head.0, payload_len: head.1,
                payload_birth: head.2, receipt_birth: head.3, receipt_digest: head.4,
            },
            logical_len: target.logical_len,
            ranges: [&hold, &landing, &metadata],
        }).unwrap();
        let wire = owner.pool.ingest_bind_receipt_for_test(&prepared, &plan).unwrap();
        owner.pool.raw_primary_store_mut().install_held_ingest_candidate_for_test(&IngestInstalledPrepare {
            parent_inventory: inventory, hold, landing: landing.clone(), metadata,
            window, root_birth: birth, receipt_birth: birth + 1, root: &prepared, receipt_plan: &plan,
        }, &wire).unwrap();
        drop(owner);
        let before = image();
        let installed = open_closed().unwrap();
        assert_eq!(installed.ingest_startup_root_identity(), Some(selected));
        assert_eq!(installed.dataset_root(dataset), Some(base));
        assert_eq!(image(), before);
        drop(installed);
        let result = crate::PoolRuntime::inspect_ingest_graph(inspect(), |mut graph| -> Result<_> {
            assert_eq!(graph.roots(), (base, reference));
            let (frozen_target, rows) = graph.frozen_stream();
            assert_eq!(frozen_target, target);
            assert_eq!(rows.iter().map(|row| (
                row.logical_offset, row.logical_len, row.operand.key, row.operand.payload_len,
            )).collect::<Vec<_>>(), [
                (0, first.1 - 1, first.0, first.1),
                (first.1 - 1, second.1 - 1, second.0, second.1),
                (head_bytes - 2, first.1 - 1, first.0, first.1),
            ]);
            assert_eq!(rows[0].operand, rows[2].operand);
            assert_eq!(graph.assigned_birth(stale.0).unwrap().payload_birth, stale.2);
            assert!(graph.read(stale.0).unwrap_err().to_string().contains("exact receipted dependency"));
            assert!(graph.read(head.0).unwrap_err().to_string().contains("undeclared ingest graph dependency"));
            let before = graph.budget;
            let (bytes, generation) = graph.read(reference.object_key)?;
            assert_eq!(bytes, b"next typed filesystem root");
            assert!(generation > 0);
            assert_eq!(graph.budget, before, "already checked root must not spend credit again");
            assert_eq!(graph.read(extra.0)?.0, b"declared metadata");
            assert!(graph.budget.reads < before.reads && graph.budget.bytes < before.bytes);
            for _ in 0..DEPENDENCY_READ_CREDIT.reads {
                let before = graph.budget;
                match graph.read(extra.0) {
                    Ok(_) => assert!(graph.budget.reads < before.reads),
                    Err(error) => {
                        assert!(error.to_string().contains("read budget is too small"), "{error}");
                        assert_eq!(before, graph.budget);
                        return Ok(());
                    }
                }
            }
            panic!("graph reads replenished their grant");
        }).unwrap();
        assert_eq!(result, Some(()));
        assert_eq!(image(), before);
        let mut original = [0];
        disk.read_exact_at(&mut original, landing.start).unwrap();
        set_byte(landing.start, [original[0] ^ 1]);
        let before = image();
        assert!(open_closed().is_err(), "damaged I1 must not return the predecessor as a clean open");
        assert_eq!(image(), before);
        set_byte(landing.start, original);
        assert_eq!(open_closed().unwrap().ingest_startup_root_identity(), Some(selected));
    }
}
