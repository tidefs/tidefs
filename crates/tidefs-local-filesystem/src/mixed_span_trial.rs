// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Offline carrier experiment. No persistent format or selected mixed-map root.

use std::fs::{File, OpenOptions};
use std::ops::Range;
use std::os::unix::fs::FileExt;

use tidefs_local_object_store::pool::ReplacementReadCredit;
use tidefs_local_object_store::{checksum64, DeviceIoClass, ObjectKey, Pool, StoreOptions};
use tidefs_pool_runtime::ROOT_DATASET_ID;
use tidefs_types_vfs_core::InodeId;

use crate::encoding::{chunk_wire_len, decode_content_chunk_frame, encode_content_chunk};
use crate::object_keys::FilesystemObjectKeyspace;
use crate::records::{ContentChunkRef, ContentLayout, SmallMapBirth};
use crate::{ContentCompressionAlgorithm, ContentCompressionPolicy, FileSystemError, LocalFileSystem,
    RecoveryPolicy, Result, RootAuthenticationKey};

const UNIT: usize = 4096;
const UNITS: usize = 32;
const SPAN: usize = UNIT * UNITS;

#[derive(Clone, Copy)]
struct Unit {
    frame: u8,
    source: u8,
}

// A checked table has one row per immutable frame, ordered by first use.
// This carrier covers dense data only. Hole and grant semantics stay out of it.
struct Span {
    frames: Vec<ContentChunkRef>,
    units: [Unit; UNITS],
}

fn invalid(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

impl Span {
    fn new(frames: Vec<ContentChunkRef>, units: [Unit; UNITS], index: u64) -> Result<Self> {
        if !(1..=UNITS).contains(&frames.len()) {
            return Err(invalid("mixed frame table size"));
        }
        for (i, row) in frames.iter().enumerate() {
            if row.chunk_index != index || row.data_version == 0 || row.small_map_birth.is_none()
                || row.placement_receipt_generation == 0 || row.len as usize > SPAN
                || row.len == 0 || row.len as usize % UNIT != 0
                || frames[..i].iter().any(|prior| prior.data_version == row.data_version)
            {
                return Err(invalid("invalid or duplicate mixed frame"));
            }
        }
        let mut next = 0;
        for Unit { frame, source } in units {
            let index = usize::from(frame);
            let row = frames.get(index).ok_or_else(|| invalid("mixed frame index out of bounds"))?;
            if index > next || (usize::from(source) + 1) * UNIT > row.len as usize {
                return Err(invalid("invalid mixed frame order or source offset"));
            }
            next += usize::from(index == next);
        }
        if next != frames.len() {
            return Err(invalid("unused mixed frame"));
        }
        Ok(Self { frames, units })
    }

    fn dependencies(&self, keys: FilesystemObjectKeyspace, inode: InodeId) -> impl Iterator<Item = ObjectKey> + '_ {
        self.frames.iter().map(move |row| keys.content_chunk(inode, row.data_version, row.chunk_index))
    }

    fn read_units(&self, pool: &Pool, keys: FilesystemObjectKeyspace, inode: InodeId,
        range: Range<usize>, credit: &mut ReplacementReadCredit,
    ) -> Result<Vec<u8>> {
        let units = self.units.get(range).ok_or_else(|| invalid("mixed read exceeds one span"))?;
        let mut needed = [false; UNITS];
        for unit in units {
            needed[usize::from(unit.frame)] = true;
        }
        let mut quotes = Vec::new();
        let (mut reads, mut bytes) = (0_u64, 0_u64);
        for (i, key) in self.dependencies(keys, inode).enumerate() {
            if !needed[i] { continue; }
            let row = &self.frames[i];
            let birth = row.small_map_birth.expect("checked span");
            let coordinates = (birth.member, birth.topology, birth.payload_sequence, birth.receipt_sequence);
            if birth.pool != pool.pool_guid() || pool.raw_receipt_identity(DeviceIoClass::Data, key)
                .map(|pair| pair.stable_coordinates()) != Some(coordinates)
            {
                return Err(invalid("mixed frame birth changed"));
            }
            let len = chunk_wire_len(u64::from(row.len));
            let quote = pool.quote_raw_dependency_read(key, len).filter(|quote| quote.payload_len() == len)
                .ok_or_else(|| invalid("mixed frame length or raw pair unavailable"))?;
            reads = reads.checked_add(quote.credit().reads).ok_or_else(|| invalid("mixed read count overflow"))?;
            bytes = bytes.checked_add(quote.credit().bytes).ok_or_else(|| invalid("mixed read bytes overflow"))?;
            quotes.push((i, quote));
        }
        if credit.reads < reads || credit.bytes < bytes {
            return Err(invalid("mixed read exceeds admitted credit"));
        }
        let mut output = vec![0; units.len() * UNIT];
        for (i, quote) in quotes {
            let row = &self.frames[i];
            let (wire, receipt) = pool.read_quoted_raw_dependency(&quote, credit)?
                .ok_or_else(|| invalid("cannot verify mixed raw frame"))?;
            let birth = row.small_map_birth.expect("checked span");
            if receipt.generation != row.placement_receipt_generation || receipt.payload_digest != birth.digest
                || checksum64(&wire) != row.checksum
            {
                return Err(invalid("mixed frame receipt or digest changed"));
            }
            let checked = decode_content_chunk_frame(&wire)?;
            if checked.algorithm != ContentCompressionAlgorithm::None || checked.inode_id != inode
                || checked.data_version != row.data_version || checked.chunk_index != row.chunk_index
                || checked.payload.len() != row.len as usize
            {
                return Err(invalid("mixed content frame disagrees with map"));
            }
            for (dst, unit) in output.chunks_exact_mut(UNIT).zip(units) {
                if usize::from(unit.frame) == i {
                    let start = usize::from(unit.source) * UNIT;
                    dst.copy_from_slice(&checked.payload[start..start + UNIT]);
                }
            }
        }
        // Never expose the output before all requested frames verify.
        Ok(output)
    }
}

fn credit() -> ReplacementReadCredit { ReplacementReadCredit { reads: 32, bytes: 512 << 10 } }

#[test]
fn mixed_span_resolves_exact_raw_frame_slices() {
    let tmp = tempfile::tempdir().unwrap();
    let member = tmp.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let devices = [member.clone()];
    let open = |policy| {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(tmp.path(), &devices,
            "tidefs", Default::default(), StoreOptions::default(), RootAuthenticationKey::demo_key(), policy).unwrap();
        fs.stop_background_scheduler();
        fs
    };
    let mut fs = open(RecoveryPolicy::default());
    let mut original = vec![0; SPAN * 2];
    for (i, page) in original.chunks_exact_mut(UNIT).enumerate() { page.fill(i as u8 + 1); }
    fs.create_file("/data", 0o640).unwrap();
    fs.write_file("/data", 0, &original).unwrap();
    fs.sync_all().unwrap();
    fs.create_snapshot("before").unwrap();
    fs.sync_all().unwrap();

    let selected = *fs.store.dataset_root(ROOT_DATASET_ID).unwrap();
    let keys = fs.object_keyspace();
    let mut record = fs.stat("/data").unwrap();
    let inode = record.inode_id;
    let reader = fs.mounted_content_reader();
    let ContentLayout::Chunked(mapping) = reader.read_layout(inode, &record).unwrap() else { panic!("expected dense chunks"); };
    assert_eq!(mapping.chunk_size as usize, SPAN);
    let mut a = mapping.chunks[1].clone();
    a.small_map_birth = Some(reader.small_map_birth(inode, &a, true).unwrap());
    let a_key = keys.content_chunk(inode, a.data_version, a.chunk_index);

    // This writes a real receipted short frame without changing the selected file.
    record.data_version += 1;
    let replacement = vec![0xd6; UNIT];
    let wire = encode_content_chunk(&record, a.chunk_index, &replacement, &ContentCompressionPolicy::off()).unwrap();
    let b_key = keys.content_chunk(inode, record.data_version, a.chunk_index);
    let pool = fs.store.pool_mut();
    let (_, receipt) = pool.put_with_receipt(DeviceIoClass::Data, b_key, &wire).unwrap();
    pool.sync_all().unwrap();
    let (device, topology, payload_sequence, receipt_sequence) = pool.raw_receipt_identity(DeviceIoClass::Data, b_key).unwrap().stable_coordinates();
    let b = ContentChunkRef { chunk_index: a.chunk_index, data_version: record.data_version,
        len: UNIT as u32, checksum: checksum64(&wire), placement_receipt_generation: receipt.generation,
        small_map_birth: Some(SmallMapBirth { pool: pool.pool_guid(), member: device, topology,
            payload_sequence, receipt_sequence, digest: receipt.payload_digest }) };
    let mut units = std::array::from_fn(|i| Unit { frame: 0, source: i as u8 });
    units[1] = Unit { frame: 1, source: 0 };
    let span = Span::new(vec![a.clone(), b.clone()], units, a.chunk_index).unwrap();
    assert_eq!(span.dependencies(keys, inode).collect::<Vec<_>>(), [a_key, b_key]);
    let mut expected = original[SPAN..].to_vec();
    expected[UNIT..2 * UNIT].copy_from_slice(&replacement);
    let qa = pool.quote_raw_dependency_read(a_key, chunk_wire_len(SPAN as u64)).unwrap().credit();
    let qb = pool.quote_raw_dependency_read(b_key, chunk_wire_len(UNIT as u64)).unwrap().credit();
    let exact = ReplacementReadCredit { reads: qa.reads + qb.reads, bytes: qa.bytes + qb.bytes };
    let mut budget = exact;
    assert_eq!(span.read_units(pool, keys, inode, 0..UNITS, &mut budget).unwrap(), expected);
    assert_eq!((budget.reads, budget.bytes), (0, 0));
    let mut too_short = ReplacementReadCredit { bytes: exact.bytes - 1, ..exact };
    assert!(span.read_units(pool, keys, inode, 0..UNITS, &mut too_short).is_err());
    assert_eq!(too_short.bytes, exact.bytes - 1);
    let mut budget = qb;
    assert_eq!(span.read_units(pool, keys, inode, 1..2, &mut budget).unwrap(), replacement);
    assert_eq!((budget.reads, budget.bytes), (0, 0));
    let mut budget = qa;
    assert_eq!(span.read_units(pool, keys, inode, 2..3, &mut budget).unwrap(), original[SPAN + 2 * UNIT..SPAN + 3 * UNIT]);
    assert_eq!((budget.reads, budget.bytes), (0, 0));
    eprintln!("quoted reads/bytes: whole span {}/{}, replacement-only {}/{}, retained-only {}/{}",
        exact.reads, exact.bytes, qb.reads, qb.bytes, qa.reads, qa.bytes);

    let mut invalid_units = units;
    invalid_units[0] = Unit { frame: 1, source: 0 };
    assert!(Span::new(vec![a.clone(), b.clone()], invalid_units, a.chunk_index).is_err());
    invalid_units = units;
    invalid_units[1].source = 1;
    assert!(Span::new(vec![a.clone(), b.clone()], invalid_units, a.chunk_index).is_err());
    let mut conflict = a.clone();
    conflict.small_map_birth.as_mut().unwrap().payload_sequence += 1;
    assert!(Span::new(vec![a.clone(), conflict.clone()], units, a.chunk_index).is_err());
    let changed = Span::new(vec![conflict, b.clone()], units, a.chunk_index).unwrap();
    let mut unchanged_credit = exact;
    assert!(changed.read_units(pool, keys, inode, 0..UNITS, &mut unchanged_credit).is_err());
    assert_eq!(unchanged_credit.bytes, exact.bytes);

    let file = OpenOptions::new().read(true).write(true).open(member).unwrap();
    let location = pool.raw_primary_store().location_of(a_key).unwrap();
    // Damage an untouched byte in the retained right slice. A patch-only
    // read may still succeed; a whole-span or either A slice must fail.
    let at = location.payload_offset + chunk_wire_len(0) + (2 * UNIT) as u64;
    let mut saved = [0];
    file.read_exact_at(&mut saved, at).unwrap();
    file.write_all_at(&[saved[0] ^ 1], at).unwrap();
    file.sync_data().unwrap();
    assert!(span.read_units(pool, keys, inode, 0..UNITS, &mut credit()).is_err());
    assert!(span.read_units(pool, keys, inode, 0..1, &mut credit()).is_err());
    assert_eq!(span.read_units(pool, keys, inode, 1..2, &mut credit()).unwrap(), replacement);
    file.write_all_at(&saved, at).unwrap();
    file.sync_data().unwrap();
    assert_eq!(span.read_units(pool, keys, inode, 0..UNITS, &mut credit()).unwrap(), expected);
    drop(file);
    assert_eq!(fs.store.dataset_root(ROOT_DATASET_ID), Some(&selected));
    assert_eq!(fs.read_file("/data").unwrap(), original);
    drop(fs);

    let mut reopened = open(RecoveryPolicy::ReadOnly);
    assert_eq!(reopened.store.dataset_root(ROOT_DATASET_ID), Some(&selected));
    assert_eq!(reopened.read_file("/data").unwrap(), original);
    assert_eq!(reopened.extract_snapshot_file_from_open_pool("before", "/data").unwrap(), original);
}
