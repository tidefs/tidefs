// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable raw carrier fixture, not a filesystem format or allocator.

use super::{decode_strict_receipt, placement_receipt_object_key, verify_detached_payload, IoClass, ObjectKey, Pool, PoolRedundancyPolicy, RawCanonicalSelection, ReplacementCommitCredit, ReplacementReadCredit};
use crate::store::{LocalObjectStore, RawReadLease, RawReadSource};
use crate::{DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, PoolConfig, PoolProperties, StoreOptions};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use std::path::Path;

const FANOUT: usize = 32;
const CHUNK: usize = 128 * 1024;
const HEADER: usize = 128;
const ROW: usize = 104;
const PAGE: usize = HEADER + FANOUT * ROW;
const ROOT: usize = HEADER + ROW;
const TAIL: usize = 71;
const EOF: usize = 65 * CHUNK + TAIL;
const BASE: usize = 32;
const RIGHT: usize = 65;
const EDIT: usize = BASE + 1;
const TAG: &[u8; 8] = b"TESTSTBL";
type Checked<T> = Result<T, &'static str>;

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Reference {
    key: ObjectKey,
    digest: [u8; 32],
    receipt_sequence: u64,
    sequence: u64,
    receipt_generation: u64,
    checksum: u64,
    size: u32,
}

impl Reference {
    fn decode(bytes: &[u8]) -> Checked<Self> {
        if bytes[100..].iter().any(|&b| b != 0) { return Err("reference reserved bits"); }
        Ok(Self {
            key: ObjectKey::from_bytes32(bytes[..32].try_into().unwrap()),
            digest: bytes[32..64].try_into().unwrap(),
            receipt_sequence: u64_at(bytes, 64), sequence: u64_at(bytes, 72),
            receipt_generation: u64_at(bytes, 80), checksum: u64_at(bytes, 88), size: u32_at(bytes, 96),
        })
    }

    fn write(self, bytes: &mut [u8]) {
        bytes[..32].copy_from_slice(self.key.as_bytes());
        bytes[32..64].copy_from_slice(&self.digest);
        for (i, bits) in [self.receipt_sequence, self.sequence, self.receipt_generation, self.checksum].into_iter().enumerate() {
            bytes[64 + 8 * i..72 + 8 * i].copy_from_slice(&bits.to_le_bytes());
        }
        bytes[96..100].copy_from_slice(&self.size.to_le_bytes());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Domain {
    pool: [u8; 16],
    member: [u8; 16],
    topology: u64,
}

impl Domain {
    fn current(pool: &Pool) -> Checked<Self> {
        // This is a carrier identity, not selection authority. Reopen obtains
        // that separately from read_canonical_root_for_open.
        if !pool.has_single_raw_checkpoint_inventory() {
            return Err("no exact singleton carrier");
        }
        Ok(Self { pool: pool.pool_guid(), member: pool.device_guids[0], topology: pool.placement_epoch })
    }

    fn header(self, bytes: &mut [u8], level: u8, base: usize, mask: u32) {
        bytes[..8].copy_from_slice(TAG);
        bytes[8..24].copy_from_slice(&self.pool);
        bytes[24..40].copy_from_slice(&self.member);
        bytes[40..48].copy_from_slice(&self.topology.to_le_bytes());
        // Fixed fixture dataset, inode, incarnation and geometry.
        bytes[48..64].copy_from_slice(b"fixed dataset id");
        bytes[64..72].copy_from_slice(&9_u64.to_le_bytes());
        bytes[72..80].copy_from_slice(&17_u64.to_le_bytes());
        bytes[80..88].copy_from_slice(&(base as u64).to_le_bytes());
        bytes[88..92].copy_from_slice(&(CHUNK as u32).to_le_bytes());
        bytes[92..96].copy_from_slice(&mask.to_le_bytes());
        bytes[96] = level;
    }

    fn check(self, bytes: &[u8], level: u8, base: usize) -> Checked<u32> {
        if bytes.len() < HEADER { return Err("short header"); }
        let mask = u32_at(bytes, 92);
        let mut expected = [0; HEADER];
        self.header(&mut expected, level, base, mask);
        // Only the root uses the final 16 bytes for file version and size.
        let end = if level == 2 { 112 } else { HEADER };
        if bytes[..end] != expected[..end] { return Err("page identity or range"); }
        Ok(mask)
    }
}

fn page(domain: Domain, level: u8, base: usize, rows: &[(usize, Reference)]) -> [u8; PAGE] {
    let mut bytes = [0; PAGE];
    let mut mask = 0;
    for &(slot, reference) in rows {
        assert!(slot < FANOUT && mask & (1 << slot) == 0);
        mask |= 1 << slot;
        let start = HEADER + slot * ROW;
        reference.write(&mut bytes[start..start + ROW]);
    }
    domain.header(&mut bytes, level, base, mask);
    bytes
}

fn entry(domain: Domain, bytes: &[u8], level: u8, base: usize, slot: usize) -> Checked<Option<Reference>> {
    if bytes.len() != PAGE || slot >= FANOUT { return Err("page size or slot"); }
    let mask = domain.check(bytes, level, base)?;
    let start = HEADER + slot * ROW;
    let row = &bytes[start..start + ROW];
    if mask & (1 << slot) != 0 { return Reference::decode(row).map(Some); }
    if row.iter().any(|&b| b != 0) { return Err("absent slot has a row"); }
    Ok(None)
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Visits { // Single-attempt positioned frame bounds; selector readback is separate.
    objects: Vec<ObjectKey>,
    bytes: u64,
    ranges: u64,
}

fn pin(pool: &Pool) -> Checked<(RawReadSource, RawReadLease)> {
    let source = pool.raw_primary_store().raw_read_source().map_err(|_| "open raw source")?
        .ok_or("raw source unavailable")?;
    let lease = source.pin_shared().ok_or("raw generation not available")?;
    Ok((source, lease))
}

fn load(pool: &Pool, pinned: &(RawReadSource, RawReadLease), domain: Domain, row: Reference, size: usize,
    visits: &mut Visits,
) -> Checked<Vec<u8>> {
    if row.size as usize != size { return Err("wrong framed payload length"); }
    let birth = pool.raw_receipt_identity(IoClass::Data, row.key).ok_or("selected birth missing")?;
    if birth.member != domain.member || birth.topology != domain.topology
        || birth.receipt.sequence != row.receipt_sequence || birth.payload.sequence != row.sequence
        || birth.payload.payload_checksum.0 != row.checksum || birth.payload.payload_len != size as u64
        || birth.receipt.payload_len > 4096
    { return Err("selected birth changed"); }
    let (source, lease) = pinned;
    if source.receipt_pair(row.key, placement_receipt_object_key(row.key)) != Some((birth.payload, birth.receipt)) {
        return Err("pinned inventory changed");
    }
    for location in [birth.receipt, birth.payload] {
        let (ranges, bytes) = lease.frame_read_bound(location);
        visits.ranges += ranges;
        visits.bytes += bytes;
    }
    visits.objects.push(row.key);
    let receipt_bytes = lease.read_plain_frame_once(birth.receipt).map_err(|_| "receipt frame")?
        .ok_or("encoded receipt")?;
    let receipt = decode_strict_receipt(&receipt_bytes, row.key).map_err(|_| "receipt identity")?;
    if receipt.generation != row.receipt_generation || receipt.payload_digest != row.digest
        || receipt.epoch != domain.topology || receipt.policy != (PoolRedundancyPolicy::Replicated { copies: 1 })
        || !matches!(receipt.targets.as_slice(), [t] if t.device_guid == domain.member && t.stored_digest == row.digest)
    { return Err("selected receipt changed"); }
    let bytes = lease.read_plain_frame_once(birth.payload).map_err(|_| "selected payload frame")?
        .ok_or("encoded payload")?;
    verify_detached_payload(&bytes, &receipt).map_err(|_| "selected payload digest")?;
    Ok(bytes)
}

fn selected_root(pool: &Pool) -> Checked<Vec<u8>> {
    let (bytes, pending) = pool.read_canonical_root_for_open().map_err(|_| "selected root I/O")?;
    if pending.is_some() { return Err("pending selector"); }
    bytes.ok_or("absent selected root")
}

fn root(domain: Domain, version: u64, parent: Reference) -> [u8; ROOT] {
    let mut bytes = [0; ROOT];
    domain.header(&mut bytes, 2, 0, 1);
    bytes[112..120].copy_from_slice(&version.to_le_bytes());
    bytes[120..128].copy_from_slice(&(EOF as u64).to_le_bytes());
    parent.write(&mut bytes[HEADER..]);
    bytes
}

fn read(pool: &Pool, root: &[u8], chunk: usize, visits: &mut Visits) -> Checked<Vec<u8>> {
    let domain = Domain::current(pool)?;
    if root.len() != ROOT || domain.check(root, 2, 0)? != 1 || u64_at(root, 112) == 0 {
        return Err("file root");
    }
    let size = usize::try_from(u64_at(root, 120)).map_err(|_| "file size")?;
    if size > FANOUT * FANOUT * CHUNK { return Err("file geometry"); }
    let start = chunk.checked_mul(CHUNK).ok_or("offset overflow")?;
    let len = size.saturating_sub(start).min(CHUNK);
    if len == 0 { return Ok(Vec::new()); }
    let pinned = pin(pool)?;
    let leaf_no = chunk / FANOUT;
    let parent = load(pool, &pinned, domain, Reference::decode(&root[HEADER..])?, PAGE, visits)?;
    let Some(leaf) = entry(domain, &parent, 1, 0, leaf_no)? else { return Ok(vec![0; len]); };
    let bytes = load(pool, &pinned, domain, leaf, PAGE, visits)?;
    let Some(data) = entry(domain, &bytes, 0, leaf_no * FANOUT, chunk % FANOUT)? else { return Ok(vec![0; len]); };
    load(pool, &pinned, domain, data, len, visits)
}

fn config(dir: &Path) -> PoolConfig {
    let image = dir.join("member");
    PoolConfig {
        name: "fixed-mapping-cow".into(), root_path: dir.join("metadata"),
        devices: vec![DeviceConfig {
            path: image.clone(), backing: DeviceBacking::RegularFileDev, class: DeviceClass::Data,
            kind: DeviceKind::Block { path: image }, encryption: None, compression: None, media_class: Default::default(),
        }],
    }
}

fn key(name: &str) -> ObjectKey { ObjectKey::from_name(name.as_bytes()) }

fn stage(pool: &mut Pool, objects: &[(ObjectKey, &[u8])]) -> Vec<Reference> {
    for &(key, _) in objects { assert!(pool.absent_data_has_no_raw_retirement(key)); }
    pool.prepare_canonical_root_dependencies(objects).unwrap();
    objects.iter().map(|&(key, expected)| {
        let (actual, receipt) = pool.get_with_current_receipt(IoClass::Data, key).unwrap().unwrap();
        assert_eq!(actual, expected);
        let birth = pool.raw_receipt_identity(IoClass::Data, key).unwrap();
        let row = Reference { key, digest: receipt.payload_digest, receipt_sequence: birth.receipt.sequence,
            sequence: birth.payload.sequence, receipt_generation: receipt.generation,
            checksum: birth.payload.payload_checksum.0, size: u32::try_from(expected.len()).unwrap() };
        assert_eq!(load(pool, &pin(pool).unwrap(), Domain::current(pool).unwrap(), row, expected.len(), &mut Visits::default()).unwrap(), expected);
        row
    }).collect()
}

// Keep the admission comparison and the actual seal on the same owner.
// This quote is physical positioned I/O, not mounted logical claim units.
fn funded_stage(pool: &mut Pool, selected: RawCanonicalSelection, key: ObjectKey, payload: &[u8],
    protected: u64, check_short: bool,
) -> (Reference, u64) {
    let prefix = pool.raw_primary_store().payload_append_cost(payload.len() as u64)
        + pool.placement_receipt_record_bytes().unwrap();
    let write_bytes = LocalObjectStore::replacement_stage_bytes(prefix);
    let full = ReplacementCommitCredit {
        read: ReplacementReadCredit { reads: 32, bytes: 256 << 10 },
        writes: 1, write_bytes, data_barriers: 1,
    };
    if check_short {
        let mut short = ReplacementCommitCredit { write_bytes: write_bytes - 1, ..full };
        let frontier = pool.raw_member_next_records();
        let generation = pool.next_placement_receipt_generation;
        let writes = pool.stats().total_write_ops;
        assert!(pool.stage_canonical_mapping_dependency(selected, (key, payload), protected, &mut short)
            .unwrap().is_none());
        assert_eq!(pool.raw_member_next_records(), frontier);
        assert_eq!(pool.next_placement_receipt_generation, generation);
        assert_eq!(pool.stats().total_write_ops, writes);
        assert!(pool.absent_data_has_no_raw_retirement(key));
        assert_eq!((short.writes, short.write_bytes, short.data_barriers), (1, write_bytes - 1, 1));
    }
    let mut exact = full;
    let sealed = pool.stage_canonical_mapping_dependency(selected, (key, payload), protected, &mut exact)
        .unwrap().expect("funded raw mapping stage");
    assert_eq!((exact.writes, exact.write_bytes, exact.data_barriers), (0, 0, 0));
    assert_eq!(pool.raw_canonical_selection(), Some(selected));
    let domain = Domain::current(pool).unwrap();
    assert_eq!((sealed.member, sealed.topology), (domain.member, domain.topology));
    let row = Reference { key: sealed.key, digest: sealed.payload_digest, receipt_sequence: sealed.receipt_sequence,
        sequence: sealed.payload_sequence, receipt_generation: sealed.receipt_generation,
        checksum: sealed.payload_checksum.0, size: u32::try_from(sealed.payload_len).unwrap() };
    if check_short {
        assert_eq!(load(pool, &pin(pool).unwrap(), domain, row, payload.len(), &mut Visits::default()).unwrap(), payload);
        let mut retry = ReplacementCommitCredit { writes: 0, write_bytes: 0, ..full };
        let frontier = pool.raw_member_next_records();
        assert_eq!(pool.stage_canonical_mapping_dependency(selected, (key, payload), protected, &mut retry)
            .unwrap(), Some(sealed));
        assert_eq!(pool.raw_member_next_records(), frontier);
        assert_eq!(retry.data_barriers, 0);
        let mut wrong = payload.to_vec();
        wrong[0] ^= 0x80;
        let mut conflict = full;
        assert!(matches!(pool.stage_canonical_mapping_dependency(selected, (key, &wrong), protected, &mut conflict),
            Err(crate::StoreError::ImmutableKeyOccupied { .. })));
        assert_eq!(pool.raw_member_next_records(), frontier);
    }
    (row, write_bytes)
}

fn select(pool: &mut Pool, parent: super::RawCanonicalSelection, encoded: &[u8]) {
    assert_eq!(pool.raw_canonical_selection(), Some(parent));
    publish(pool, encoded);
}

fn publish(pool: &mut Pool, encoded: &[u8]) {
    let mut started = false;
    let sealed = pool.put_canonical_root_with_dependencies(&[], encoded.len(), None, &mut started, |_| encoded.to_vec()).unwrap();
    assert!(started);
    if !sealed { pool.sync_all().unwrap(); }
}

fn expect(pool: &Pool, root: &[u8], chunk: usize, expected: &[u8], keys: &[ObjectKey]) -> Visits {
    let mut visits = Visits::default();
    assert_eq!(read(pool, root, chunk, &mut visits).unwrap(), expected);
    assert_eq!(visits.objects, keys);
    visits
}

#[test]
fn raw_cow_keeps_other_leaves_and_reopens_only_selected_root() {
    exercise(None);
}

#[test]
#[ignore = "requires the Linux selector cut shim on disposable scratch"]
fn raw_cow_selector_process_cuts() {
    assert!(std::env::var_os("TIDEFS_TEST_COW_SHIM").is_some());
    for copies in 0..=2 { exercise(Some(copies)); }
}

#[test]
#[ignore = "child of raw_cow_selector_process_cuts only"]
fn raw_cow_select_child() {
    let dir = std::env::var_os("TIDEFS_TEST_COW_DIR").unwrap();
    let dir = Path::new(&dir);
    let mut pool = Pool::open(config(dir), PoolProperties::default(), &StoreOptions::default()).unwrap();
    let root = std::fs::read(dir.join("candidate")).unwrap();
    let before = std::fs::read(dir.join("predecessor")).unwrap();
    assert_eq!(selected_root(&pool).unwrap(), before);
    let base = pool.raw_canonical_selection().unwrap();
    select(&mut pool, base, &root);
    panic!("cut shim did not intercept selector publication");
}

struct CutWriter(Child);
impl Drop for CutWriter {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cut_writer(dir: &Path, old: &[u8], new: &[u8], copies: usize) {
    use crate::store::{RAW_RECEIPT_SELECTOR_LEN as LEN, RAW_RECEIPT_SELECTOR_OFFSETS as SLOTS};
    let image = dir.join("member");
    let media = File::open(&image).unwrap();
    let selectors = || SLOTS.map(|offset| {
        let mut bytes = [0; LEN];
        media.read_exact_at(&mut bytes, offset).unwrap();
        bytes
    });
    let before = selectors();
    assert_eq!(before, [before[0]; 3]);
    std::fs::write(dir.join("predecessor"), old).unwrap();
    std::fs::write(dir.join("candidate"), new).unwrap();
    let marker = dir.join("cut-ready");
    let mut child = CutWriter(Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "pool::fixed_mapping_cow_test::raw_cow_select_child", "--ignored", "--nocapture"])
        .env("LD_PRELOAD", std::env::var_os("TIDEFS_TEST_COW_SHIM").unwrap())
        .env("TIDEFS_TEST_COW_DIR", dir).env("TIDEFS_TEST_COW_MEMBER", image)
        .env("TIDEFS_TEST_COW_CUT", copies.to_string()).env("TIDEFS_TEST_COW_READY", &marker)
        .spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.is_file() {
        assert!(Instant::now() < deadline && child.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(5));
    }
    let seen = selectors();
    assert_ne!(seen[2], before[2]);
    assert_eq!(seen[..2].iter().filter(|slot| **slot == seen[2]).count(), copies);
    assert!(seen[..2].iter().all(|slot| *slot == before[0] || *slot == seen[2]));
    child.0.kill().unwrap();
    assert_eq!(child.0.wait().unwrap().signal(), Some(9));
}

fn exercise(cut: Option<usize>) {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("member");
    File::create(&image).unwrap().set_len(64 << 20).unwrap();
    let cfg = config(dir.path());
    let props = PoolProperties::default();
    let opts = StoreOptions::default();
    let open = || Pool::open(cfg.clone(), props.clone(), &opts).unwrap();
    let read_only = || Pool::open_read_only_existing(cfg.clone(), props.clone(), &opts).unwrap();
    let mut pool = Pool::create(cfg.clone(), props.clone(), &opts).unwrap();
    pool.put(IoClass::Data, Pool::canonical_root_key(), b"initial fixture root").unwrap();
    pool.sync_all().unwrap();
    let domain = Domain::current(&pool).unwrap();

    let old_data = vec![0x31; CHUNK];
    let neighbor = vec![0x42; CHUNK];
    let tail = [0x53; TAIL];
    let data = stage(&mut pool, &[(key("old"), &old_data), (key("neighbor"), &neighbor), (key("tail"), &tail)]);
    let old_leaf = page(domain, 0, BASE, &[(0, data[1]), (1, data[0])]);
    let right_leaf = page(domain, 0, 64, &[(1, data[2])]);
    let pages = stage(&mut pool, &[(key("left leaf"), &old_leaf), (key("right leaf"), &right_leaf)]);
    let old_parent = page(domain, 1, 0, &[(1, pages[0]), (2, pages[1])]);
    let old_top = stage(&mut pool, &[(key("old parent"), &old_parent)])[0];
    let old_root = root(domain, 1, old_top);
    let base = pool.raw_canonical_selection().unwrap();
    select(&mut pool, base, &old_root);
    let selected = pool.raw_canonical_selection().unwrap();

    let mut new_data = old_data.clone();
    new_data[4096..8192].fill(0x64);
    // Reserve all three dependencies and the final canonical record through
    // the same authority. The selected predecessor is still the old file.
    let (receipts, append) = pool.quote_cold_replacement_append([CHUNK, PAGE], &[PAGE], ROOT)
        .unwrap().expect("raw successor quote");
    assert_eq!(receipts, 4);
    let protected = 1 << 20;
    let mut marker = ReplacementCommitCredit {
        read: ReplacementReadCredit { reads: 32, bytes: 64 << 10 },
        writes: 1, write_bytes: 4096, data_barriers: 1,
    };
    assert!(pool.reserve_cold_replacement_receipts(selected, receipts, append, protected, &mut marker).unwrap());
    let (newest, data_io) = funded_stage(&mut pool, selected, key("new"), &new_data, protected, true);
    let new_leaf = page(domain, 0, BASE, &[(0, data[1]), (1, newest)]);
    let (left, leaf_io) = funded_stage(&mut pool, selected, key("new left"), &new_leaf, protected, true);
    let new_parent = page(domain, 1, 0, &[(1, left), (2, pages[1])]);
    let (replacement, parent_io) = funded_stage(&mut pool, selected, key("new parent"), &new_parent, protected, true);
    let new_root = root(domain, 2, replacement);
    let disk_cost = pool.raw_primary_store().payload_append_cost(ROOT as u64) + pool.placement_receipt_record_bytes().unwrap();
    let padding = LocalObjectStore::replacement_stage_bytes(0);
    assert_eq!(append, data_io + leaf_io + parent_io - 3 * padding + disk_cost);
    eprintln!("funded immutable tiers {data_io}/{leaf_io}/{parent_io} write bytes; future canonical append {disk_cost}; exact predecessor still selected");
    assert_eq!(pool.raw_canonical_selection(), Some(selected));
    drop(pool);
    let pool = read_only();
    assert_eq!(selected_root(&pool).unwrap(), old_root);
    expect(&pool, &old_root, EDIT, &old_data, &[old_top.key, pages[0].key, data[0].key]);
    drop(pool);

    if let Some(copies) = cut {
        cut_writer(dir.path(), &old_root, &new_root, copies);
        let expected = if copies == 0 { &old_root } else { &new_root };
        let cold = read_only();
        let root = selected_root(&cold).unwrap();
        assert_eq!(&root, expected);
        if copies == 0 {
            expect(&cold, &root, EDIT, &old_data, &[old_top.key, pages[0].key, data[0].key]);
        } else {
            expect(&cold, &root, EDIT, &new_data, &[replacement.key, left.key, newest.key]);
        }
        let top = if copies == 0 { old_top.key } else { replacement.key };
        expect(&cold, &root, RIGHT, &tail, &[top, pages[1].key, data[2].key]);
        expect(&cold, &root, 0, &vec![0; CHUNK], &[top]);
        expect(&cold, &root, RIGHT + 1, &[], &[]);
        drop(cold);
        let mut recovered = open();
        assert_eq!(&selected_root(&recovered).unwrap(), expected);
        recovered.sync_all().unwrap();
        assert_eq!(&selected_root(&recovered).unwrap(), expected);
        if copies == 0 {
            // The chosen predecessor can be inspected without the stronger
            // settled adjacent-pair evidence required by fast staging. Use
            // the ordinary publication authority for this explicit retry.
            publish(&mut recovered, &new_root);
        }
        eprintln!("SIGKILL with {copies} normal copies visible: exact {}", if copies == 0 { "predecessor" } else { "successor" });
    } else {
        let mut pool = open();
        select(&mut pool, selected, &new_root);
    }
    let pool = read_only();
    let root = selected_root(&pool).unwrap();
    assert_eq!(root, new_root);
    let v = expect(&pool, &root, EDIT, &new_data, &[replacement.key, left.key, newest.key]);
    let t = expect(&pool, &root, RIGHT, &tail, &[replacement.key, pages[1].key, data[2].key]);
    eprintln!("changed path {} objects, {} ranges, {} bytes; short tail {} objects, {} ranges, {} bytes; excludes root reopen",
        v.objects.len(), v.ranges, v.bytes, t.objects.len(), t.ranges, t.bytes);
    expect(&pool, &root, BASE, &neighbor, &[replacement.key, left.key, data[1].key]);
    expect(&pool, &root, 0, &vec![0; CHUNK], &[replacement.key]);
    expect(&pool, &root, BASE + 2, &vec![0; CHUNK], &[replacement.key, left.key]);
    expect(&pool, &root, RIGHT + 1, &[], &[]);
    // Even a receipt-valid leaf cannot serve another ordinal's range.
    let mut wrong_slot = Visits::default();
    let same_leaf = load(&pool, &pin(&pool).unwrap(), domain, pages[1], PAGE, &mut wrong_slot).unwrap();
    assert_eq!(entry(domain, &same_leaf, 0, BASE, 1), Err("page identity or range"));
    // An explicitly retained old file root still has its exact data path.
    expect(&pool, &old_root, EDIT, &old_data, &[old_top.key, pages[0].key, data[0].key]);

    let media = OpenOptions::new().read(true).write(true).open(&image).unwrap();
    let physical = pool.raw_primary_store().location_of(left.key).unwrap().payload_offset;
    let mut byte = [0];
    media.read_exact_at(&mut byte, physical).unwrap();
    media.write_all_at(&[byte[0] ^ 1], physical).unwrap();
    media.sync_data().unwrap();
    assert!(read(&pool, &root, EDIT, &mut Visits::default()).is_err());
    expect(&pool, &root, RIGHT, &tail, &[replacement.key, pages[1].key, data[2].key]);
    media.write_all_at(&byte, physical).unwrap();
    media.sync_data().unwrap();
    expect(&pool, &root, EDIT, &new_data, &[replacement.key, left.key, newest.key]);
    drop(pool);
    let mut pool = open();
    let stale = key("unselected late dependency");
    let frontier = pool.raw_member_next_records();
    let generation = pool.next_placement_receipt_generation;
    let mut stale_credit = ReplacementCommitCredit {
        read: ReplacementReadCredit { reads: 32, bytes: 256 << 10 },
        writes: 1, write_bytes: 4096, data_barriers: 1,
    };
    let before = stale_credit;
    assert!(pool.stage_canonical_mapping_dependency(selected, (stale, b"old selection"), protected, &mut stale_credit)
        .unwrap().is_none());
    assert_eq!(stale_credit, before);
    assert_eq!(pool.raw_member_next_records(), frontier);
    assert_eq!(pool.next_placement_receipt_generation, generation);
    assert!(pool.absent_data_has_no_raw_retirement(stale));
    assert_eq!(selected_root(&pool).unwrap(), new_root);
    eprintln!("old selector cannot stage a late dependency or spend credit");
    let noise = key("unrelated retiree");
    stage(&mut pool, &[(noise, b"not reachable by either file root")]);
    assert!(pool.delete_unreachable_data(noise).unwrap());
    pool.sync_all().unwrap();
    drop(pool);
    let pool = read_only();
    assert_eq!(selected_root(&pool).unwrap(), new_root);
    expect(&pool, &new_root, RIGHT, &tail, &[replacement.key, pages[1].key, data[2].key]);
    if cut.is_none() {
        expect(&pool, &new_root, EDIT, &new_data, &[replacement.key, left.key, newest.key]);
        drop(pool);
        let mut pool = open();
        let previous = pool.raw_primary_store().location_of(left.key).unwrap();
        let before = pool.raw_primary_store().span_slots_for_test();
        let (source, lease) = pin(&pool).unwrap();
        assert_eq!(pool.raw_primary_store_mut().try_relocate_indexed_record_for_test(left.key), None);
        assert_eq!(pool.raw_primary_store().span_slots_for_test(), before);
        assert_eq!(pool.raw_primary_store().location_of(left.key), Some(previous));
        drop(lease);
        let moved = pool.raw_primary_store_mut().relocate_indexed_root_for_test(left.key);
        let after = pool.raw_primary_store().span_slots_for_test();
        assert_eq!(moved.sequence, previous.sequence);
        assert_ne!(moved.record_offset, previous.record_offset);
        assert_ne!(before, after);
        assert!(source.pin_shared().is_none());
        eprintln!("a live raw pin refuses relocation; a prior source cannot repin after relocation");
        drop(source);
        drop(pool);

        let restore = |slots: &crate::store::TestRawSpanSlots| {
            for (at, bytes) in slots { media.write_all_at(bytes, *at).unwrap(); }
            media.sync_data().unwrap();
        };
        let check_replay = |want_offset| {
            let pool = read_only();
            assert_eq!(selected_root(&pool).unwrap(), new_root);
            let indexed = pool.raw_primary_store().location_of(left.key).unwrap();
            assert_eq!(indexed.record_offset, want_offset);
            assert_eq!(indexed.sequence, left.sequence);
            let visits = expect(&pool, &new_root, EDIT, &new_data, &[replacement.key, left.key, newest.key]);
            assert_eq!(visits, v);
            expect(&pool, &new_root, RIGHT, &tail, &[replacement.key, pages[1].key, data[2].key]);
        };
        check_replay(moved.record_offset);
        eprintln!("selected inventory resolves the same stable leaf at its new offset with identical read bounds");
        restore(&before);
        check_replay(previous.record_offset);
        eprintln!("unselected relocated copy is not followed");
        let mut torn = after;
        assert_eq!(after[0].1, after[1].1);
        torn[0].1[torn[0].1.len() / 2] ^= 0x80;
        restore(&torn);
        check_replay(moved.record_offset);
        eprintln!("one torn inventory selector: follow the authenticated mate");
        torn[1].1[torn[1].1.len() / 2] ^= 0x80;
        restore(&torn);
        assert!(Pool::open_read_only_existing(cfg.clone(), props.clone(), &opts).is_err());
        restore(&after);
        eprintln!("two torn inventory selectors: import refuses");

        let pool = read_only();
        let mut byte = [0];
        media.read_exact_at(&mut byte, moved.payload_offset).unwrap();
        media.write_all_at(&[byte[0] ^ 1], moved.payload_offset).unwrap();
        media.sync_data().unwrap();
        assert_eq!(read(&pool, &new_root, EDIT, &mut Visits::default()), Err("selected payload frame"));
        expect(&pool, &new_root, RIGHT, &tail, &[replacement.key, pages[1].key, data[2].key]);
        media.write_all_at(&byte, moved.payload_offset).unwrap();
        media.sync_data().unwrap();
        drop(pool);

        // The raw receipt is a separate immutable frame. Neither frame's
        // old offset is an input to the selected file reference.
        let mut pool = open();
        let receipt_key = placement_receipt_object_key(left.key);
        let receipt_before = pool.raw_primary_store().location_of(receipt_key).unwrap();
        let receipt_after = pool.raw_primary_store_mut().relocate_indexed_root_for_test(receipt_key);
        assert_eq!(receipt_before.sequence, receipt_after.sequence);
        assert_ne!(receipt_before.record_offset, receipt_after.record_offset);
        drop(pool);
        check_replay(moved.record_offset);
        let pool = read_only();
        assert_eq!(pool.raw_primary_store().location_of(receipt_key), Some(receipt_after));
        let mut wrong_digest = left;
        wrong_digest.digest[0] ^= 0x80;
        assert_eq!(load(&pool, &pin(&pool).unwrap(), domain, wrong_digest, PAGE, &mut Visits::default()),
            Err("selected receipt changed"));
        drop(pool);
        eprintln!("independent receipt move preserves exact reads; mismatched expected digest is refused");

        let mut pool = open();
        pool.put(IoClass::Data, left.key, &new_leaf).unwrap();
        pool.sync_all().unwrap();
        let birth = pool.raw_receipt_identity(IoClass::Data, left.key).unwrap();
        let (identical, receipt) = pool.get_with_current_receipt(IoClass::Data, left.key).unwrap().unwrap();
        assert_eq!(identical, new_leaf);
        assert_eq!(receipt.payload_digest, left.digest);
        assert_ne!(birth.payload.sequence, left.sequence);
        assert_ne!(birth.receipt.sequence, left.receipt_sequence);
        assert_ne!(receipt.generation, left.receipt_generation);
        drop(pool);
        let pool = read_only();
        assert_eq!(selected_root(&pool).unwrap(), new_root);
        assert_eq!(read(&pool, &new_root, EDIT, &mut Visits::default()), Err("selected birth changed"));
        expect(&pool, &new_root, RIGHT, &tail, &[replacement.key, pages[1].key, data[2].key]);
        // Isolate the generation check from the changed raw frame births.
        let row = Reference { sequence: birth.payload.sequence, receipt_sequence: birth.receipt.sequence, ..left };
        assert_eq!(load(&pool, &pin(&pool).unwrap(), domain, row, PAGE, &mut Visits::default()), Err("selected receipt changed"));
        eprintln!("relocated damage, same-key same-bytes rewrite, and isolated stale receipt generation all rejected");
    }
}
