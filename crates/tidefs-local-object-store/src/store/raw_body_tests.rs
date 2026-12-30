// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical recovery checks with no provider daemon, label, or test-only reader.
use super::*;
use crate::{DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, DeviceIoClass as IoClass};
use crate::pool::{Pool, PoolConfig, PoolProperties, PoolRedundancyPolicy};

const HOSTED_ROOT: &[u8] = b"canonical predecessor";

fn hosted_store_fixture() -> (tempfile::TempDir, PoolConfig, PoolProperties, StoreOptions, Pool) {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let config = PoolConfig {
        name: "host-append-detached-placement".into(), root_path: dir.path().join("metadata"),
        devices: vec![DeviceConfig {
            path: member.clone(), backing: DeviceBacking::RegularFileDev,
            kind: DeviceKind::Block { path: member }, class: DeviceClass::Data,
            media_class: Default::default(), encryption: None, compression: None,
        }],
    };
    let properties = PoolProperties { redundancy_policy: PoolRedundancyPolicy::replicated(1), ..Default::default() };
    let options = StoreOptions::default();
    let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
    let mut started = false;
    pool.put_canonical_root_with_dependencies(&[], HOSTED_ROOT.len(), None, &mut started,
        |_| HOSTED_ROOT.to_vec()).unwrap();
    assert!(started);
    assert!(pool.warm_host_body(2 << 20).unwrap());
    (dir, config, properties, options, pool)
}

#[test]
fn recovered_stop_rejects_both_a_different_header_and_late_frame_completion() {
    for complete in [false, true] {
        let (_dir, config, properties, options, mut pool) = hosted_store_fixture();
        let store = pool.raw_primary_store_mut();
        let at = store.current_offset;
        let file = store.current_file.try_clone().unwrap();
        let key = ObjectKey::from_name(b"delayed raw frame");
        let body = b"must not be lost after the preceding scan";
        store.put(key, body).unwrap();
        let record = store.location_of(key).unwrap();
        assert_eq!(record.record_offset, at);
        let mut frame = vec![0; (store.current_offset - at) as usize];
        file.read_exact_at(&mut frame, at).unwrap();
        drop(pool);
        // Stop after a complete header. A later write can change that
        // header, or finish the frame without changing the header at all.
        file.write_all_at(&vec![0; frame.len() - RECORD_HEADER_LEN], at + RECORD_HEADER_LEN_U64).unwrap();
        file.sync_all().unwrap();
        let mut reopened = Pool::open(config, properties, &options).unwrap();
        let store = reopened.raw_primary_store_mut();
        let active = store.raw_span.unwrap();
        let expected = store.recovered_header(active).expect("writable import captured the stopped header");
        assert_eq!(&expected[..], &frame[..RECORD_HEADER_LEN]);
        assert!(!store.contains_key(key));
        assert!(RawBodyRefill::check_recovered_header(&file, &store.root, at, Some(expected)).unwrap());
        store.verify_raw_checkpoint_predecessor(active, true, true).unwrap();
        let selectors = store.test_hosted_span_copies();
        if complete {
            file.write_all_at(&frame, at).unwrap();
        } else {
            file.write_all_at(&[expected[0] ^ 1], at).unwrap();
        }
        file.sync_all().unwrap();
        let verify = RawBodyRefill::check_recovered_header(&file, &store.root, at, Some(expected));
        if complete {
            assert!(verify.unwrap());
            assert!(store.verify_raw_checkpoint_predecessor(active, true, true).is_err());
        } else {
            assert!(verify.is_err());
        }
        assert_eq!(store.test_hosted_span_copies(), selectors);
    }
}

#[test]
fn root_orphan_abort_requires_exact_unpublished_suffix() {
    let key = ObjectKey::from_name(crate::FILESYSTEM_ORPHAN_INDEX_OBJECT_NAME);
    let other = ObjectKey::from_name(b"not an orphan appendix");
    let body = b"specific unpublished log";
    for case in ["different key", "different bytes", "later append", "receipt", "exact"] {
        let (_dir, _, _, _, mut pool) = hosted_store_fixture();
        // Fixture setup has already folded the stream and reserved new
        // receipt generations. Publish *after* that, immediately before
        // the orphan body, exactly like the hosted rename.
        let next = b"selected root before orphan appendix";
        let mut started = false;
        pool.put_canonical_root_with_dependencies(&[], next.len(), None, &mut started,
            |_| next.to_vec()).unwrap();
        assert!(started);
        let store = pool.raw_primary_store_mut();
        let subject = if case == "different key" { other } else { key };
        store.put(subject, body).unwrap();
        let birth = store.location_of(subject);
        if case == "later append" {
            store.put(other, b"next").unwrap();
        } else if case == "receipt" {
            store.put_pool_internal(crate::pool::placement_receipt_object_key(key), b"not a valid receipt").unwrap();
        }
        let selected = pool.raw_canonical_selection().unwrap();
        let mut expected = body.to_vec();
        if case == "different bytes" { expected[0] ^= 1; }
        let removed = pool.abort_unpublished_root_orphan(&expected).unwrap();
        assert_eq!(removed, case == "exact", "{case}");
        assert_eq!(pool.raw_primary_store().location_of(subject), if removed { None } else { birth });
        assert_eq!(pool.raw_canonical_selection(), Some(selected));
    }
}

#[test]
fn preferred_retirement_suffix_never_uses_an_unproven_window_or_append_floor() {
    let page = raw_span::ALIGN;
    let base = 8 << 20;
    let end = base + 1024 * page;
    let floor = 1020 * page;
    let exact = end - 4 * page..end;
    for rejected in [end - 5 * page..end - page, end - 3 * page..end + page] {
        let mut window = base..end;
        assert!(LocalObjectStore::choose_hosted_runway(&mut window, floor, &[rejected], |_| Some(0..0)).is_none());
        assert_eq!(window, base..end);
    }
    let mut window = base..end;
    assert_eq!(LocalObjectStore::choose_hosted_runway(&mut window, floor, &[exact.clone()], |_| panic!("retirement has priority")), Some(exact.clone()));
    assert_eq!(window, base..exact.start);
}

#[test]
fn root_refill_leaves_append_room_without_losing_a_tight_grant() {
    let grant = LocalObjectStore::max_hosted_grant();
    let cap = raw_span_wire::MAX_DELTA_RECOVERY_BYTES;
    for share in [true, false] {
        assert_eq!(runway_bytes(grant - 1, grant, share), None);
        assert_eq!(runway_bytes(grant, grant, share), Some(grant));
        assert_eq!(runway_bytes(u64::MAX, grant, share), Some(cap));
    }
    assert_eq!(runway_bytes(2 * grant - 1, grant, true), Some(grant));
    let spare = 2 * grant + 2 * raw_span::ALIGN - 1;
    assert_eq!(runway_bytes(spare, grant, true), Some(grant));
    assert_eq!(runway_bytes(spare, grant, false), Some(2 * grant + raw_span::ALIGN));
    let spare = 11_120_640;
    assert_eq!(runway_bytes(spare, grant, false), Some(spare));
    let detached = runway_bytes(spare, grant, true).unwrap();
    assert!(detached >= grant && detached <= spare / 2);
    assert!(523_652 + (spare - detached) >= 529_332);
}

#[test]
fn tight_runway_preserves_the_ordinary_floor_without_repeating_the_fold() {
    let (_dir, _, _, _, mut pool) = hosted_store_fixture();
    let store = pool.raw_primary_store_mut();
    // Spend the old birth tranche without selecting any new names. This
    // leaves drop-released ranges and a predictable retaining inventory.
    let objects = [b"one", b"two", b"six"].map(|name| (ObjectKey::from_name(name), &b"b"[..], &b"r"[..]));
    for _ in 0..raw_span_wire::MAX_DELTAS {
        drop(store.reserve_raw_body_batch(&objects).unwrap().unwrap());
    }
    let active = store.raw_span.unwrap();
    let limit = store.capacity_bytes();
    let capacity = limit - raw_span::DATA_START;
    let occupied = store.raw_checkpoint_locations(&store.history.read().unwrap()).unwrap();
    let staging = active.checkpoint_staging_gaps(store.current_offset, limit, occupied.clone()).unwrap();
    let payload = raw_inventory::Layout::for_member(limit)
        .encoded_len(&store.history.read().unwrap(), &store.raw_mirror_omissions).unwrap();
    let (_, window) = raw_span::Active::plan_direct_checkpoint(limit, payload as u64, &staging, occupied).unwrap();
    let grant = LocalObjectStore::max_hosted_grant();
    let floor = data_append_credit(capacity, window.end - window.start - RECORD_HEADER_LEN_U64)
        - raw_span::ACTIVATION_DATA_FLOOR - 2 * grant;
    assert!(store.hosted_runway_due(floor));
    assert!(store.prepare_raw_hosted_runway(crate::host_io::MAX_IMAGE, floor).unwrap());
    assert!(store.raw_bodies.tight_runway);
    assert!(store.raw_hosted_runway_ready(floor));
    let (capacity, free) = store.pool_member_append_capacity().unwrap();
    assert!(data_append_credit(capacity, free) >= floor + raw_span::ACTIVATION_DATA_FLOOR);
    let selected = store.test_hosted_span_copies();
    assert!(!store.hosted_runway_due(floor));
    assert!(store.prepare_raw_hosted_runway(crate::host_io::MAX_IMAGE, floor).unwrap());
    assert_eq!(store.test_hosted_span_copies(), selected);
    assert!(store.reserve_raw_body_batch(&objects).unwrap().is_some());
}

#[test]
fn serial_deferred_append_debits_physical_space_only_on_write() {
    let (_dir, _, _, _, mut pool) = hosted_store_fixture();
    let store = pool.raw_primary_store_mut();
    let key = ObjectKey::from_name(b"serial deferred physical stage");
    let payload = b"deferred frame";
    store.begin_prepublication_append_batch();
    store.put_prepublication_pool_internal_with_checksum(key, payload, checksum64(payload)).unwrap();
    let draft = store.location_of(key).unwrap();
    assert!(!store.raw_bodies.selected.as_ref().unwrap().contains(draft));
    store.finish_prepublication_append_batch().unwrap();
    assert!(store.raw_bodies.selected.as_ref().unwrap().contains(draft));
}

#[test]
fn unsent_detached_tail_returns_exact_births_and_range() {
    let (_dir, _, _, _, mut pool) = hosted_store_fixture();
    let store = pool.raw_primary_store_mut();
    let key = ObjectKey::from_name(b"unsubmitted physical tail");
    let objects: &[(ObjectKey, &[u8], &[u8])] = &[(key, b"body", b"receipt")];
    let first = store.reserve_raw_body_batch(objects).unwrap().unwrap();
    let expected = first.test_frame_locations().collect::<Vec<_>>();
    store.cancel_unsent_raw_body(first).unwrap();
    let again = store.reserve_raw_body_batch(objects).unwrap().unwrap();
    assert_eq!(again.test_frame_locations().collect::<Vec<_>>(), expected);
    let _exposed = again.prior_key();
    assert!(store.cancel_unsent_raw_body(again).is_err());
}

#[test]
fn funded_checkpoint_requires_exact_live_prior_write_and_cannot_rebind() {
    let (_dir, _, _, _, mut pool) = hosted_store_fixture();
    let (_other_dir, _, _, _, other_pool) = hosted_store_fixture();
    let store = pool.raw_primary_store_mut();
    let root_copy = store.location_of(crate::pool::canonical_root_receipt_key()).unwrap();
    let root_wire = store.get_at_location(root_copy).unwrap();
    let subject = ObjectKey::from_name(b"already-held A");
    let copy = crate::pool::placement_receipt_object_key(subject);
    let next_subject = ObjectKey::from_name(b"unrelated C");
    let objects: &[(ObjectKey, &[u8], &[u8])] = &[(subject, b"body", b"receipt")];
    let grant = store.reserve_raw_body_batch(objects).unwrap().unwrap();
    let witness = grant.parts(objects).iter().flat_map(|part| part.iter().copied()).collect::<Vec<_>>();
    let key = grant.prior_key();
    assert!(other_pool.raw_primary_store().certify_prior_body(&key).is_none());
    let extra = store.reserve_raw_body_batch(&[(next_subject, b"other", b"receipt")]).unwrap().unwrap();
    assert!(store.certify_prior_body(&key).is_none());
    let expired = extra.prior_key();
    // Publishing the key exposes the range to a potential writer. Only
    // the original INSTALL terminal permits this second grant to retire.
    extra.acknowledge_install_terminal();
    assert!(store.certify_prior_body(&key).is_none());
    drop(extra);
    assert!(store.certify_prior_body(&expired).is_none());

    let base = store.payload_append_cost(HOSTED_ROOT.len() as u64) + store.payload_append_cost(root_wire.len() as u64);
    assert!(store.hosted_checkpoint_offset(base).is_none());
    let prior = store.certify_prior_body(&key).unwrap();
    let start = store.hosted_checkpoint_offset_with_prior(base, Some(&prior)).unwrap();
    let first = store.next_sequence;
    let selectors = store.test_hosted_span_copies();
    assert!(grant.test_frame_locations().all(|loc| loc.sequence < first));
    let end = start + base + RECORD_HEADER_LEN_U64;
    assert!(end <= grant.hold.range.start || grant.hold.range.end <= start);

    // Collision with A's receipt alone must refuse before binding and
    // charge neither B's physical append nor A's one-shot grant.
    let conflict_bytes = base + 2 * store.payload_append_cost(1);
    assert!(store.stage_host_checkpoint_with_prior(start, conflict_bytes, first,
        &[(copy, b"x", b"y")], HOSTED_ROOT, &root_wire, Some(prior)).is_err());
    assert_eq!((store.current_offset, store.next_sequence), (start, first));
    let prior = store.certify_prior_body(&key).unwrap();
    let unused_copy = store.certify_prior_body(&key).unwrap();
    let checkpoint = store.stage_host_checkpoint_with_prior(start, base, first, &[],
        HOSTED_ROOT, &root_wire, Some(prior)).unwrap();
    assert_eq!((store.current_offset, store.next_sequence), (start + base, first + 2));
    assert_eq!(store.test_hosted_span_copies(), selectors);
    assert!(store.location_of(subject).is_none());
    assert!(store.stage_raw_body_batch(&grant, &witness).is_err());
    drop(checkpoint);
    assert!(store.certify_prior_body(&key).is_none());
    assert!(store.hosted_checkpoint_offset_with_prior(base, Some(&unused_copy)).is_none());
    assert!(store.stage_raw_body_batch(&grant, &witness).is_err());
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn prior_detached_write_survives_exact_canonical_join_without_becoming_visible() {
    use crate::host_io::{Completion, Image, Lane};
    use rustix::fs::{flock, FlockOperation};

    let (dir, _, _, _, mut pool) = hosted_store_fixture();
    let fence = File::create(dir.path().join("provider-claim")).unwrap();
    flock(&fence, FlockOperation::LockShared).unwrap();
    pool.admit_fixture_host(fence).unwrap();
    let host = pool.join_host_io(Some(1)).unwrap();
    let store = pool.raw_primary_store_mut();
    let subject = ObjectKey::from_name(b"prior detached WRITE");
    let objects: &[(ObjectKey, &[u8], &[u8])] = &[(subject, b"body", b"Store framing witness")];
    let grant = store.reserve_raw_body_batch(objects).unwrap().unwrap();
    let key = grant.prior_key();
    let parts = grant.parts(objects);
    let witness = parts.iter().flat_map(|part| part.iter().copied()).collect::<Vec<_>>();
    let mut write = grant.post_install(host.reserve(Lane::Write).unwrap().unwrap(), Image::from_slices(&parts).unwrap()).unwrap();
    let _turn = host.transactions().try_checkpoint().unwrap(); // Exercise Store certification, not Pool install accounting.

    // Reuse the current receipt bytes only in this Store fixture. The
    // receipt selector must still join the exact new physical birth.
    let root_copy = store.location_of(crate::pool::canonical_root_receipt_key()).unwrap();
    let root_wire = store.get_at_location(root_copy).unwrap();
    let bytes = store.payload_append_cost(HOSTED_ROOT.len() as u64) + store.payload_append_cost(root_wire.len() as u64);
    let prior = store.certify_prior_body(&key).unwrap();
    let start = store.hosted_checkpoint_offset_with_prior(bytes, Some(&prior)).unwrap();
    let first = store.next_sequence;
    let mut job = store.stage_host_checkpoint_with_prior(start, bytes, first, &[],
        HOSTED_ROOT, &root_wire, Some(prior)).unwrap();
    let receipt_key = crate::pool::canonical_root_receipt_key();
    assert_eq!(store.location_of(receipt_key), Some(root_copy));
    assert!(store.version_locations(receipt_key).iter().all(|loc| loc.sequence != job.birth()));
    let owner = Arc::clone(store.pool_raw_mutation_allowed.as_ref().unwrap());
    assert!(owner.begin_host_selection());
    for prepare in [true, false] {
        let offer = host.reserve(Lane::Barrier).unwrap().unwrap();
        let mut pending = job.post(job.barrier(prepare, !prepare, &store.root).unwrap(), offer, &store.root).unwrap();
        wait_host_ready(pending.readiness());
        assert!(matches!(pending.poll().unwrap(), Some(Completion::Done)));
        store.recheck_host_checkpoint(&job, true).unwrap();
        if prepare {
            store.finish_host_checkpoint_prepare(&mut job).unwrap();
            assert_eq!(store.version_locations(receipt_key).last().unwrap().sequence, job.birth());
            assert_eq!(store.location_of(receipt_key), Some(root_copy));
        }
        assert!(store.stage_raw_body_batch(&grant, &witness).is_err());
        assert!(store.location_of(subject).is_none());
    }
    store.finish_host_checkpoint(&job).unwrap();
    assert_eq!(store.location_of(receipt_key).unwrap().sequence, job.birth());
    owner.finish_host_selection();
    assert_eq!((store.current_offset, store.next_sequence), (start + bytes, first + 2));
    assert!(store.selector_covers_final_barrier(job.birth()));
    assert!(store.certify_prior_body(&key).is_none());
    wait_host_ready(write.readiness());
    assert!(matches!(write.poll().unwrap(), Some(Completion::Done)));
    assert!(owner.begin_host_selection());
    assert!(store.stage_raw_body_batch(&grant, &witness).is_ok());
    owner.finish_host_selection();
    assert!(store.location_of(subject).is_none());
}

fn wait_host_ready(fd: std::os::fd::BorrowedFd<'_>) {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    assert_eq!(poll(&mut fds, Some(&Timespec { tv_sec: 5, tv_nsec: 0 })).unwrap(), 1);
    assert!(fds[0].revents().contains(PollFlags::IN));
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn canonical_append_allows_one_disjoint_write_but_no_detached_selection_before_join() {
    use crate::host_io::{Completion, Image, Lane};
    use rustix::fs::{flock, FlockOperation};

    for join in [true, false] {
        let (dir, config, properties, options, mut pool) = hosted_store_fixture();
        let after = &b"canonical successor"[..];
        let fence = File::create(dir.path().join("provider-claim")).unwrap();
        flock(&fence, FlockOperation::LockShared).unwrap();
        pool.admit_fixture_host(fence).unwrap();
        let host = pool.join_host_io(Some(1)).unwrap();
        let turn = host.transactions().try_checkpoint().unwrap();
        let dep = ObjectKey::from_name(b"canonical dependency");
        let key = ObjectKey::from_name(b"detached peer");
        let other = ObjectKey::from_name(b"a second detached peer");
        let original = pool.raw_primary_store().pool_member_append_capacity().unwrap();
        let (mut checkpoint, _) = pool.fund_checkpoint(&[(dep, b"dependency")], after.len(), crate::pool::CheckpointBudget::Combined(0))
            .unwrap().expect("funded raw checkpoint").post_host_checkpoint(&turn, crate::pool::CheckpointProtection::Selected,
                |_| after.to_vec()).unwrap().unwrap();
        // Drive the real positioned WRITE on the follower lane, but keep
        // the synthetic Store framing witness out of Pool receipt issuance.
        let follower = host.transactions().begin_install(crate::pool::transactions::Placement::Follower).unwrap();

        let store = pool.raw_primary_store_mut();
        let held = store.hosted_prior_exclusion().unwrap();
        let first = held.births.start;
        let frontier = (held.replay.end - RECORD_HEADER_LEN_U64, held.births.end);
        let span = store.test_hosted_span_copies();
        let paid = store.pool_member_append_capacity().unwrap();
        assert!(paid.1 < original.1);
        assert_eq!((store.current_offset, store.next_sequence), frontier);
        assert!(!store.raw_body_slots_available(dep, crate::pool::placement_receipt_object_key(dep)));
        assert!(store.reserve_raw_body_batch(&[(dep, b"conflict", b"receipt")]).unwrap().is_none());
        let objects: &[(ObjectKey, &[u8], &[u8])] = &[(key, b"payload", b"Store framing witness")];
        let grant = store.reserve_raw_body_batch(objects).unwrap().unwrap();
        let window = store.test_hosted_replay_window();
        assert!(grant.hold.range.end <= window.start || window.end <= grant.hold.range.start);
        assert!(grant.test_frame_locations().all(|loc| loc.sequence < first));
        assert!(store.reserve_raw_body_batch(&[(other, b"another body", b"receipt")]).unwrap().is_none());
        assert_eq!((store.current_offset, store.next_sequence), frontier);
        assert_eq!(store.pool_member_append_capacity(), Some(paid));
        let parts = grant.parts(objects);
        let witness = parts.iter().flat_map(|part| part.iter().copied()).collect::<Vec<_>>();
        let mut write = grant.post_install(host.reserve(Lane::Write).unwrap().unwrap(), Image::from_slices(&parts).unwrap()).unwrap();
        wait_host_ready(write.readiness());
        assert!(matches!(write.poll().unwrap(), Some(Completion::Done)));
        drop(write);
        assert!(store.stage_raw_body_batch(&grant, &witness).is_err());
        assert_eq!(store.test_hosted_span_copies(), span);
        assert!(grant.test_frame_locations().all(|loc| store.location_of(loc.key).is_none()));

        wait_host_ready(checkpoint.readiness());
        if join {
            for _ in 0..3 {
                assert!(!pool.collect_host_checkpoint(&mut checkpoint).unwrap());
                wait_host_ready(checkpoint.readiness());
            }
            assert!(pool.collect_host_checkpoint(&mut checkpoint).unwrap());
            let store = pool.raw_primary_store_mut();
            assert_eq!((store.current_offset, store.next_sequence), frontier);
            assert_eq!(store.pool_member_append_capacity(), Some(paid));
            assert!(store.selector_covers_final_barrier(frontier.1 - 1));
            let owner = Arc::clone(store.pool_raw_mutation_allowed.as_ref().unwrap());
            assert!(owner.begin_host_selection());
            assert!(store.stage_raw_body_batch(&grant, &witness).is_ok());
            owner.finish_host_selection();
            assert_eq!(store.test_hosted_span_copies(), span);
        } else {
            drop(checkpoint);
            let store = pool.raw_primary_store_mut();
            assert!(store.stage_raw_body_batch(&grant, &witness).is_err());
            assert!(matches!(store.reserve_raw_body_batch(&[(other, b"retry", b"receipt")]),
                Err(StoreError::InvalidOptions { reason: "parked raw write requires reopening the Pool member" })));
        }
        drop(grant);
        drop(follower);
        drop(turn);
        drop(pool);
        let cold = Pool::open_read_only_existing(config, properties, &options).unwrap();
        assert!(cold.raw_primary_store().location_of(key).is_none());
        let root = cold.get_with_current_receipt(IoClass::Metadata, Pool::canonical_root_key()).unwrap().unwrap().0;
        assert_eq!(root.as_slice(), if join { after } else { HOSTED_ROOT });
    }
}

const LIMIT: u64 = 32 << 20;
const NEXT: u64 = 50_000;

struct Media {
    _dir: tempfile::TempDir,
    file: File,
    path: PathBuf,
    id: BlockStoreIdentity,
    active: raw_span::Active,
}

impl Media {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member.img");
        let file = OpenOptions::new().create_new(true).read(true).write(true).open(&path).unwrap();
        file.set_len(LIMIT).unwrap();
        let id = BlockStoreIdentity { pool_guid: [2; 16], device_guid: [3; 16] };
        raw_span::Active::initialize(&file, &path, id).unwrap();
        let (active, _, _) = raw_span::Active::recover(&file, &path, id, LIMIT).unwrap();
        let payload = raw_inventory::Layout::for_member(LIMIT).header(NEXT, 0).to_vec();
        let base = active.checkpoint_transition(1 << 20, (2 << 20)..(4 << 20), payload, LIMIT).unwrap();
        base.stage(&file, &path, RawPositionedIo::SingleAttempt).unwrap();
        file.sync_data().unwrap();
        let active = base.publish(&file, &path, RawPositionedIo::SingleAttempt).unwrap();
        Self { _dir: dir, file, path, id, active }
    }

    fn pair(&self, n: u64, at: u64, body: &[u8]) -> (u64, StoreIndex) {
        let subject = ObjectKey::from_name(&n.to_le_bytes());
        let copy = crate::pool::placement_receipt_object_key(subject);
        // This exercises Store framing, not semantic receipt authentication;
        // the Pool tests use the actual planner's encoded receipts.
        let mut start = at;
        let mut index = BTreeMap::new();
        for (i, (key, bytes)) in [(subject, body), (copy, &b"test receipt frame"[..])].into_iter().enumerate() {
            let frame = BodyFrame::new(key, 2 * n + i as u64 + 1, start, bytes);
            let mut cursor = start;
            for part in frame.parts(bytes) {
                self.file.write_all_at(&part, cursor).unwrap();
                cursor += part.len() as u64;
            }
            index.insert(key, frame.install.destination);
            start = cursor.next_multiple_of(raw_span::ALIGN);
        }
        (start, index)
    }

    fn stage(&self, at: u64, rows: &StoreIndex) -> raw_span::Transition {
        let payload = raw_inventory::encode_delta(raw_inventory::Layout::for_member(LIMIT), NEXT, rows).unwrap();
        let transition = self.active.delta_transition(at, payload, LIMIT).unwrap();
        transition.stage(&self.file, &self.path, RawPositionedIo::SingleAttempt).unwrap();
        self.file.sync_data().unwrap();
        transition
    }

    fn recover(&self) -> Result<BlockIndexScan> {
        let (active, sealed, checkpoint) = raw_span::Active::recover(&self.file, &self.path, self.id, LIMIT)?;
        LocalObjectStore::scan_block_device_for_index(&self.file, &self.path, sealed, active, LIMIT,
            checkpoint, true, None, false, None, RawPositionedIo::Recovery)
    }
}

#[test]
fn hosted_inventory_checks_the_stop_before_and_after_selection() {
    use super::raw_receipt_selection::Selection;
    for (same_epoch, authorized) in [(true, true), (false, false), (false, true)] {
        let media = Media::new();
        let (file, path) = (&media.file, media.path.as_path());
        Selection::initialize(file, path, media.id).unwrap();
        let receipt = Selection::recover(file, path, media.id).unwrap();
        let start = 6 << 20;
        let payload = raw_inventory::Layout::for_member(LIMIT).header(NEXT, 0).to_vec();
        let transition = media.active.checkpoint_transition(5 << 20, start..(8 << 20), payload, LIMIT).unwrap();
        let next = transition.next;
        let mut stale = [0x6a; RECORD_HEADER_LEN];
        if same_epoch {
            // Even a torn header naming the proposed epoch is unsafe.
            stale[88..96].copy_from_slice(&next.epoch().to_le_bytes());
        }
        file.write_all_at(&stale, start).unwrap();
        transition.stage(file, path, RawPositionedIo::SingleAttempt).unwrap();
        file.sync_data().unwrap();
        let result = transition.publish_hosted_base(file, path, receipt, None, &|| {
            let mut observed = [0; RECORD_HEADER_LEN];
            file.read_exact_at(&mut observed, start).unwrap();
            assert_eq!(observed, stale, "predecessor bytes changed before selection");
            authorized
        });
        let success = authorized && !same_epoch;
        assert_eq!(result.is_ok(), success);
        let (cold, _, _) = raw_span::Active::recover(file, path, media.id, LIMIT).unwrap();
        assert_eq!(cold.selector(), if success { next } else { media.active }.selector());
        let mut observed = [0xff; RECORD_HEADER_LEN];
        file.read_exact_at(&mut observed, start).unwrap();
        assert_eq!(observed, if success { [0; RECORD_HEADER_LEN] } else { stale });
    }
}

#[test]
fn unselected_bytes_are_ignored_and_a_split_chooses_whole_exact_pairs() {
    let mut media = Media::new();
    let (meta, expected) = media.pair(2, 8 << 20, b"detached body");
    let transition = media.stage(meta, &expected);
    let (cold, _, _, next, stop, _, _, _) = media.recover().unwrap();
    assert!(cold.is_empty());
    assert_eq!((next, stop), (NEXT, media.active.start));
    let first = transition.next.selector().first_copy_offset();
    let chosen = transition.next.selector().encode(media.id);
    media.file.write_all_at(&chosen, first).unwrap();
    media.file.sync_data().unwrap();
    let (mut split, _, _) = raw_span::Active::recover(&media.file, &media.path, media.id, LIMIT).unwrap();
    assert!(split.needs_repair());
    let (cold, _, _, next, stop, _, _, _) = media.recover().unwrap();
    assert_eq!(cold, expected);
    assert_eq!((next, stop), (NEXT, media.active.start));
    // A changed but invalid mate cannot be silently overwritten by this
    // already issued repair ticket. A fresh cold inspection may adopt it.
    let mate = [raw_span::SELECTOR, raw_span::SELECTOR + raw_span::ALIGN].into_iter().find(|&at| at != first).unwrap();
    media.file.write_all_at(b"!", mate).unwrap();
    assert!(split.repair_if_needed(&media.file, &media.path).is_err());
    let (mut recovered, _, _) = raw_span::Active::recover(&media.file, &media.path, media.id, LIMIT).unwrap();
    recovered.repair_if_needed(&media.file, &media.path).unwrap();
    assert!(!recovered.needs_repair());
    media.active = recovered;
    assert_eq!(media.recover().unwrap().0, expected);
    for loc in expected.values() {
        let mut byte = [0];
        media.file.read_exact_at(&mut byte, loc.payload_offset).unwrap();
        media.file.write_all_at(&[byte[0] ^ 1], loc.payload_offset).unwrap();
        assert!(media.recover().is_err(), "selected damaged frame is not a cache miss");
        media.file.write_all_at(&byte, loc.payload_offset).unwrap();
    }
}

#[test]
fn length_limit_applies_to_recovery_as_well_as_live_transition() {
    let mut media = Media::new();
    let mut at = 8 << 20;
    for n in 0..raw_span_wire::MAX_DELTAS as u64 {
        let (meta, rows) = media.pair(n, at, b"tiny image");
        media.active = media.stage(meta, &rows)
            .publish(&media.file, &media.path, RawPositionedIo::SingleAttempt).unwrap();
        at = meta + 2 * raw_span::ALIGN;
    }
    let recovered = media.recover().unwrap();
    assert_eq!(recovered.0.len(), 2 * raw_span_wire::MAX_DELTAS);
    assert_eq!(recovered.3, NEXT);
    let (meta, rows) = media.pair(raw_span_wire::MAX_DELTAS as u64, at, b"one beyond the limit");
    let payload = raw_inventory::encode_delta(raw_inventory::Layout::for_member(LIMIT), NEXT, &rows).unwrap();
    assert!(media.active.delta_transition(meta, payload.clone(), LIMIT).is_err());
    // Manufacture an otherwise well-formed 129th selector to exercise cold
    // admission, independently of the live writer's own guard.
    let (too_long, descriptor) = media.active.selector().following_delta(media.id, meta,
        media.active.start, media.active.end, &payload).unwrap();
    media.file.write_all_at(&payload, meta + raw_span::ALIGN).unwrap();
    media.file.write_all_at(&descriptor, meta).unwrap();
    for at in [raw_span::SELECTOR, raw_span::SELECTOR + raw_span::ALIGN] {
        media.file.write_all_at(&too_long.encode(media.id), at).unwrap();
    }
    media.file.sync_data().unwrap();
    assert!(media.recover().is_err());
}

#[test]
fn recovery_byte_limit_refuses_before_descriptor_count_limit() {
    let mut media = Media::new();
    let mut at = 8 << 20;
    let body = vec![0x65; 500 * 1024];
    for count in 0..raw_span_wire::MAX_DELTAS as u64 {
        let (meta, rows) = media.pair(count, at, &body);
        let payload = raw_inventory::encode_delta(raw_inventory::Layout::for_member(LIMIT), NEXT, &rows).unwrap();
        if let Ok(transition) = media.active.delta_transition(meta, payload.clone(), LIMIT) {
            transition.stage(&media.file, &media.path, RawPositionedIo::SingleAttempt).unwrap();
            media.file.sync_data().unwrap();
            media.active = transition.publish(&media.file, &media.path, RawPositionedIo::SingleAttempt).unwrap();
            at = meta + 2 * raw_span::ALIGN;
            continue;
        }
        let charge = meta + 2 * raw_span::ALIGN - at;
        let used = media.active.delta_recovery_bytes();
        assert!(used <= raw_span_wire::MAX_DELTA_RECOVERY_BYTES && used + charge > raw_span_wire::MAX_DELTA_RECOVERY_BYTES);
        let (_, _, verified) = raw_span::Active::recover(&media.file, &media.path, media.id, LIMIT).unwrap();
        assert_eq!(verified.unwrap().deltas.len(), count as usize);
        let (selector, descriptor) = media.active.selector().following_delta(media.id, meta,
            media.active.start, media.active.end, &payload).unwrap();
        media.file.write_all_at(&payload, meta + raw_span::ALIGN).unwrap();
        media.file.write_all_at(&descriptor, meta).unwrap();
        for at in [raw_span::SELECTOR, raw_span::SELECTOR + raw_span::ALIGN] {
            media.file.write_all_at(&selector.encode(media.id), at).unwrap();
        }
        media.file.sync_data().unwrap();
        assert!(raw_span::Active::recover(&media.file, &media.path, media.id, LIMIT).is_err());
        return;
    }
    panic!("the byte cap never stopped the chain");
}

#[test]
fn valid_detached_row_frames_cannot_substitute_an_independent_receipt() {
    let mut media = Media::new();
    let (first_meta, first) = media.pair(10, 8 << 20, b"first independent payload");
    let (second_meta, mut second) = media.pair(11, first_meta + 2 * raw_span::ALIGN, b"other independent payload");
    let old = ObjectKey::from_name(&11u64.to_le_bytes());
    let original_receipt = crate::pool::placement_receipt_object_key(old);
    let former = second.remove(&original_receipt).unwrap();
    // Same physical address and sequence, a valid frame for the wrong subject.
    let replacement = crate::pool::placement_receipt_object_key(ObjectKey::from_name(&10u64.to_le_bytes()));
    let contents = b"test receipt frame";
    let frame = BodyFrame::new(replacement, former.sequence, former.record_offset, contents);
    let mut at = former.record_offset;
    for slice in frame.parts(contents) {
        media.file.write_all_at(&slice, at).unwrap();
        at += slice.len() as u64;
    }
    second.insert(replacement, frame.install.destination);
    let payload = raw_inventory::encode_delta(raw_inventory::Layout::for_member(LIMIT), NEXT, &second).unwrap();
    assert!(media.active.delta_transition(second_meta, payload, LIMIT).is_err());
    media.active = media.stage(first_meta, &first)
        .publish(&media.file, &media.path, RawPositionedIo::SingleAttempt).unwrap();
    assert_eq!(media.recover().unwrap().0, first);
}

#[test]
fn arena_never_extends_a_donation_or_unmasks_a_new_selected_record() {
    let p = raw_span::ALIGN;
    let outside = 8 * p..9 * p;
    let preferred = 9 * p..12 * p;
    let mut vacant = Space::free(4 * p..16 * p);
    vacant.take(outside.clone());
    let mut arena = Arena { available: vacant.clone(), excluded: Space::free(4 * p..16 * p), preferred: preferred.clone() };
    arena.release(outside.clone());
    // The returned range touches the donation but cannot move its bounds.
    let first = arena.find(p).unwrap();
    assert_eq!(first, 9 * p..10 * p);
    arena.take(first.clone());
    arena.exclude(first.start + 1..first.start + 2);
    arena.release(first.clone());
    assert!(!arena.available.contains_free(&first));
    assert_eq!(arena.find(p), Some(10 * p..11 * p));
    arena.take(10 * p..12 * p);
    assert_eq!(arena.find(2 * p), Some(4 * p..6 * p));
    assert_eq!(arena.preferred, preferred);
}

#[test]
fn unconfirmed_return_stays_excluded_but_install_acknowledgement_releases() {
    let (_dir, _, _, _, mut pool) = hosted_store_fixture();
    let store = pool.raw_primary_store_mut();
    let unknown = ObjectKey::from_name(b"unconfirmed detached grant");
    let confirmed = ObjectKey::from_name(b"terminal detached install");
    let a: &[(ObjectKey, &[u8], &[u8])] = &[(unknown, b"body", b"receipt")];
    let b: &[(ObjectKey, &[u8], &[u8])] = &[(confirmed, b"body", b"receipt")];
    let unconfirmed = store.reserve_raw_body_batch(a).unwrap().unwrap();
    let unknown_range = unconfirmed.hold.range.clone();
    unconfirmed.prior_key();
    drop(unconfirmed);
    store.raw_bodies.reap();
    assert!(store.raw_bodies.ranges().any(|r| r == unknown_range));
    assert!(!store.raw_body_slots_available(unknown, crate::pool::placement_receipt_object_key(unknown)));
    let batch = store.reserve_raw_body_batch(b).unwrap().unwrap();
    let confirmed_range = batch.hold.range.clone();
    assert!(unknown_range.end <= confirmed_range.start || confirmed_range.end <= unknown_range.start);
    batch.prior_key();
    batch.acknowledge_install_terminal();
    drop(batch);
    assert!(store.raw_body_slots_available(confirmed, crate::pool::placement_receipt_object_key(confirmed)));
    store.raw_bodies.reap();
    assert!(store.raw_bodies.arena.as_ref().unwrap().available.contains_free(&confirmed_range));
    assert!(!store.raw_bodies.arena.as_ref().unwrap().available.contains_free(&unknown_range));
}

#[test]
fn old_epoch_terminal_cannot_open_an_interval_in_the_successor() {
    let (_dir, _, _, _, mut pool) = hosted_store_fixture();
    let store = pool.raw_primary_store_mut();
    let key = ObjectKey::from_name(b"previous arena hold");
    let objects: &[(ObjectKey, &[u8], &[u8])] = &[(key, b"body", b"receipt")];
    let old = store.reserve_raw_body_batch(objects).unwrap().unwrap();
    let range = old.hold.range.clone();
    // Simulate moving to a rebuilt map after its live holds were masked.
    store.raw_bodies.gap_epoch += 1;
    assert!(!store.raw_bodies.owns(&old.hold));
    drop(old);
    store.raw_bodies.reap();
    assert!(!store.raw_bodies.arena.as_ref().unwrap().available.contains_free(&range));
}

#[test]
fn cold_map_has_no_lending_tranche_and_recovers_deltas_in_disjoint_arenas() {
    let (_dir, config, properties, options, pool) = hosted_store_fixture();
    drop(pool);
    let mut cold = Pool::open(config, properties, &options).unwrap();
    let store = cold.raw_primary_store_mut();
    let key = ObjectKey::from_name(b"cold detached grant");
    let objects: &[(ObjectKey, &[u8], &[u8])] = &[(key, b"body", b"receipt")];
    assert!(store.raw_bodies.arena.is_none());
    assert!(store.reserve_raw_body_batch(objects).unwrap().is_none());

    let mut media = Media::new();
    let mut selected = Selected::empty(LIMIT);
    let epoch = media.active.epoch();
    let mut expected = BTreeMap::new();
    let mut occupied = Vec::new();
    // Write higher first so replay cannot assume physical or append order.
    for (birth, at) in [(7, 12 << 20), (8, 8 << 20)] {
        let (meta, index) = media.pair(birth, at, b"detached body");
        let delta = media.stage(meta, &index);
        media.active = delta.publish(&media.file, &media.path, RawPositionedIo::SingleAttempt).unwrap();
        occupied.push(at..meta + 2 * raw_span::ALIGN);
        expected.extend(index);
    }
    let (observed, _, _, _, _, _, _, _) = media.recover().unwrap();
    assert_eq!(observed, expected);
    let (active, _, _) = raw_span::Active::recover(&media.file, &media.path, media.id, LIMIT).unwrap();
    assert_eq!(active.epoch(), epoch);
    for &birth in observed.values() { selected.insert(birth).unwrap(); }
    let mut space = selected.space().clone();
    assert!(active.mask_detached(&mut space));
    // Even the unused suffix of the old append window stays excluded.
    occupied.push(active.end - raw_span::ALIGN..active.end);
    occupied.push((1 << 20)..(1 << 20) + raw_span::ALIGN);
    for taken in occupied {
        for at in (taken.start..taken.end).step_by(raw_span::ALIGN as usize) {
            assert!(!space.contains_free(&(at..at + raw_span::ALIGN)));
        }
    }
    assert!(space.contains_free(&((6 << 20)..(7 << 20))));
}
