// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Real host worker, disposable member, independently observed sector cuts.
//! Use the installed tidefs-io service in an isolated Linux test environment.
use super::*;
use crate::{host_io::Lane, ObjectLocation};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{flock, FlockOperation};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;

struct Fixture {
    dir: tempfile::TempDir,
    config: PoolConfig,
    properties: PoolProperties,
    options: StoreOptions,
}

impl Fixture {
    fn new() -> (Self, Pool) {
        let (fixture, mut pool) = Self::without_runway();
        assert!(pool.warm_host_body(2 << 20).unwrap());
        (fixture, pool)
    }

    fn without_runway() -> (Self, Pool) {
        Self::with_members(1)
    }

    fn with_members(count: u8) -> (Self, Pool) {
        let dir = tempfile::tempdir().unwrap();
        let devices = (0..count).map(|i| {
            let member = dir.path().join(format!("member-{i}.img"));
            File::create(&member).unwrap().set_len(64 << 20).unwrap();
            DeviceConfig {
                path: member.clone(), backing: DeviceBacking::RegularFileDev,
                kind: DeviceKind::Block { path: member }, class: DeviceClass::Data,
                media_class: Default::default(), encryption: None, compression: None,
            }
        }).collect();
        let config = PoolConfig {
            name: "hosted-body-physical".into(),
            root_path: dir.path().join("metadata"),
            devices,
        };
        let properties = PoolProperties { redundancy_policy: PoolRedundancyPolicy::replicated(count), ..Default::default() };
        let options = StoreOptions::default();
        let mut pool = Pool::create(config.clone(), properties.clone(), &options).unwrap();
        let payload = b"unchanged canonical root for hosted physical placement tests";
        if count == 1 {
            let mut started = false;
            pool.put_canonical_root_with_dependencies(&[], payload.len(), None, &mut started, |_| payload.to_vec()).unwrap();
            assert!(started);
        } else {
            pool.put_with_receipt(IoClass::Data, Pool::canonical_root_key(), payload).unwrap();
            pool.sync_all().unwrap();
        }
        (Self { dir, config, properties, options }, pool)
    }

    fn host(&self, pool: &Pool) -> HostIo {
        let fence = File::create(self.dir.path().join("fixture-claim")).unwrap();
        flock(&fence, FlockOperation::LockShared).unwrap();
        pool.admit_fixture_host(fence).unwrap();
        pool.join_host_io(Some(1)).unwrap()
    }

    fn member(&self) -> File {
        OpenOptions::new().read(true).write(true).open(&self.config.devices[0].path).unwrap()
    }

    fn reopen(&self) -> Result<Pool> {
        Pool::open_read_only_existing(self.config.clone(), self.properties.clone(), &self.options)
    }
}

#[test]
fn serving_claim_restores_only_the_imported_choice() {
    use crate::store::{RAW_RECEIPT_SELECTOR_LEN, RAW_RECEIPT_SELECTOR_OFFSETS};
    for copies in [1, 2] {
        let (fixture, pool) = Fixture::with_members(copies);
        let import = || Pool::open(fixture.config.clone(), fixture.properties.clone(), &fixture.options).unwrap();
        let admit = |p: &Pool| p.admit_fixture_host(File::create(fixture.dir.path().join("claim")).unwrap()).unwrap();
        let file = fixture.member();
        let slots = || RAW_RECEIPT_SELECTOR_OFFSETS.map(|offset| {
            let mut slot = [0; RAW_RECEIPT_SELECTOR_LEN];
            file.read_exact_at(&mut slot, offset).unwrap();
            slot
        });
        let good = slots();
        assert!(good.iter().all(|s| *s == good[0]));
        drop(pool);
        let damage = |idx: usize| {
            file.write_all_at(&[good[idx][0] ^ 1], RAW_RECEIPT_SELECTOR_OFFSETS[idx]).unwrap();
            file.sync_data().unwrap();
        };
        damage(2);
        let torn = slots();
        {
            let mut reader = fixture.reopen().unwrap();
            admit(&reader);
            reader.prepare_serving_claim(false).unwrap();
            assert!(reader.hosted_selection_pending());
            assert!(reader.hosted_member_source().unwrap().is_none());
            assert_eq!(slots(), torn);
        }
        let mut writer = import();
        let birth = writer.raw_canonical_birth();
        assert!(writer.prepare_serving_claim(true).is_err());
        assert_eq!(slots(), torn);
        admit(&writer);
        writer.prepare_serving_claim(false).unwrap();
        assert_eq!(slots(), torn);
        writer.prepare_serving_claim(true).unwrap();
        assert!(!writer.hosted_selection_pending());
        assert_eq!(slots(), good);
        assert_eq!(writer.raw_canonical_birth(), birth);
        drop(writer);
        damage(2);
        let mut writer = import();
        admit(&writer);
        damage(0);
        let changed = slots();
        assert!(writer.prepare_serving_claim(true).is_err());
        assert!(writer.mutation_requires_reopen());
        assert_eq!(slots(), changed, "startup repaired a different cut");
    }
}

fn await_worker(handle: &PendingHostBody) {
    await_completion(handle.readiness());
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn mirrored_prefix_rejects_foreign_claim_and_retains_barrier_for_both_members() {
    use std::os::fd::AsRawFd;
    let (fixture, mut pool) = Fixture::with_members(2);
    assert!(pool.has_host_mirror_file_layout());
    assert!(pool.warm_host_body(2 << 20).unwrap());
    let (other, other_pool) = Fixture::without_runway();
    let foreign = other.host(&other_pool);
    let parent = key(b"mirrored file lease");
    let original = pool.raw_member_next_records();
    assert!(pool.post_host_file_batch(&foreign, &[], parent, 1 << 20, |_| {
        panic!("a foreign registration must not reach graph encoding")
    }).is_err());
    assert_eq!(pool.raw_member_next_records(), original);

    let host = fixture.host(&pool);
    let mut body = pool.post_host_file_batch(&host, &[], parent, 1 << 20, |_| b"mirrored prefix".to_vec()).unwrap().unwrap();
    let port = body.readiness().as_raw_fd();
    assert!(pool.devices.iter().all(|member| member.store().version_locations(parent).is_empty()));
    await_worker(&body);
    assert!(pool.collect_host_body(&mut body).unwrap().is_none());
    assert!(pool.devices.iter().all(|member| member.store().version_locations(parent).is_empty()));
    assert_eq!(body.readiness().as_raw_fd(), port);
    assert!(host.reserve(Lane::Barrier).unwrap().is_none());
    await_worker(&body);
    let receipt = pool.collect_host_body(&mut body).unwrap().unwrap();
    assert_eq!(receipt.object_key, parent);
    assert!(pool.devices.iter().all(|member| member.store().version_locations(parent).len() == 1));
    assert!(host.reserve(Lane::Barrier).unwrap().is_some());
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, parent).unwrap().unwrap().0.as_slice(), b"mirrored prefix");
}

#[test]
fn mirror_prefix_cancels_only_a_proved_first_leg_refusal() {
    for (fail_at, proved) in [(1, true), (1, false), (2, true)] {
        let (fixture, mut pool) = Fixture::with_members(2);
        assert!(pool.warm_host_body(2 << 20).unwrap());
        let clean = fail_at == 1 && proved;
        let (host, worker) = crate::host_io::prefix_refusal_fixture(if clean { 3 } else { fail_at }, fail_at, proved);
        pool.raw_store_mutation_allowed.bind_test_host(&host);
        let parent = key(b"refused mirror prefix");
        let next = key(b"independent mirror file");
        let before = pool.raw_member_next_records();
        let receipt_generation = pool.next_placement_receipt_generation;
        let mut body = pool.post_host_file_batch(&host, &[], parent, 1 << 20, |_| b"not selected".to_vec()).unwrap().unwrap();
        if fail_at == 2 {
            await_worker(&body);
            assert!(pool.collect_host_body(&mut body).unwrap().is_none());
        }
        await_worker(&body);
        let error = pool.collect_host_body(&mut body).unwrap_err();
        assert!(!body.placement_outstanding());
        assert_eq!(pool.mutation_requires_reopen(), !clean);
        assert_eq!(pool.raw_member_next_records(), before);
        assert_eq!(pool.next_placement_receipt_generation, receipt_generation + 1);
        assert!(pool.devices.iter().all(|member| member.store().version_locations(parent).is_empty()));
        drop(body);
        if clean {
            assert!(matches!(error, StoreError::Io { operation: "write hosted prefix", source, .. }
                if source.kind() == std::io::ErrorKind::Other));
            let mut independent = pool.post_host_file_batch(&host, &[], next, 1 << 20, |_| b"still writable".to_vec()).unwrap().unwrap();
            await_worker(&independent);
            assert!(pool.collect_host_body(&mut independent).unwrap().is_none());
            await_worker(&independent);
            assert_eq!(pool.collect_host_body(&mut independent).unwrap().unwrap().object_key, next);
        } else {
            assert!(pool.post_host_file_batch(&host, &[], next, 1 << 20, |_| panic!("fenced body must not encode")).is_err());
        }
        let _peer = worker.join().unwrap();
        drop(pool);
        let cold = fixture.reopen().unwrap();
        // A written first leg can replay on its own member, but never
        // constitutes a complete receipted mirror or a canonical change.
        assert!(cold.devices[1].store().version_locations(parent).is_empty());
        if clean {
            assert!(cold.devices[0].store().version_locations(parent).is_empty());
            assert_eq!(cold.get_with_current_receipt(IoClass::Data, next).unwrap().unwrap().0.as_slice(), b"still writable");
        }
    }
}

fn await_completion(fd: std::os::fd::BorrowedFd<'_>) {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    assert_eq!(poll(&mut fds, Some(&Timespec { tv_sec: 5, tv_nsec: 0 })).unwrap(), 1);
    assert!(fds[0].revents().contains(PollFlags::IN));
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn expired_read_retires_waiting_success_and_error_without_revoking_import() {
    for terminal_ok in [true, false] {
        let (fixture, mut pool) = Fixture::new();
        let key = ObjectKey::from_name(b"deadline read custody");
        pool.put_with_receipt(IoClass::Data, key, b"ordinary body").unwrap();
        let source = Arc::new(pool.hosted_member_source().unwrap().unwrap());
        let host = fixture.host(&pool);
        let mut read = source.pin_hosted().unwrap();
        if !terminal_ok {
            // The selected birth is still indexed. Force the provider to
            // return a matching failure on this disposable member instead.
            fixture.member().set_len(0).unwrap();
        }
        assert!(matches!(read.post(&host, key, None).unwrap(), HostedMemberPost::Posted));
        await_completion(read.readiness().unwrap());
        let drained = read.drain_returned();
        if terminal_ok { assert!(matches!(drained, Ok(true))); }
        else { assert!(drained.is_err()); }
        drop(read);
        assert_eq!(host.read_terminals(), (1, 0));
        assert!(!host.lost());
        let offer = host.reserve(crate::host_io::Lane::Read).unwrap().expect("returned original port");
        drop(offer);
        host.retire().unwrap();
    }
}

fn finish(pool: &mut Pool, handle: &mut PendingHostBody) -> PlacementReceipt {
    // INSTALL, prepare, first choice, second choice. A surprise extra or
    // missing completion must not pass by continuing to poll.
    for step in 0..3 {
        if step == 0 && handle.completion_readiness().is_none() {
            assert!(handle.reap_install().unwrap(), "only a previously reaped Install may lack a port");
        } else {
            await_worker(handle);
        }
        assert!(pool.collect_host_body(handle).unwrap().is_none());
    }
    await_worker(handle);
    pool.collect_host_body(handle).unwrap().expect("second choice joins the receipt")
}

fn key(name: &[u8]) -> ObjectKey { ObjectKey::from_name(name) }

fn assert_append_busy<T>(result: Result<T>) {
    assert!(matches!(result, Err(StoreError::Io { source, .. })
        if source.kind() == std::io::ErrorKind::WouldBlock));
}

#[test]
#[ignore = "requires isolated Linux root, ptrace, cc and a disposable production tidefs-io provider"]
fn held_hosted_prefix_refuses_direct_appends_and_tail_writes() {
    use std::{io::{Read, Write}, os::fd::AsFd, path::Path, process::{Child, ChildStdout, Command, Stdio}};

    struct Gate(Child);
    impl Drop for Gate {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn event(output: &mut ChildStdout) -> String {
        let mut bytes = Vec::new();
        while bytes.len() < 128 {
            await_completion(output.as_fd());
            let mut byte = [0];
            output.read_exact(&mut byte).unwrap();
            if byte == [b'\n'] { return String::from_utf8(bytes).unwrap(); }
            bytes.push(byte[0]);
        }
        panic!("oversized gate event");
    }

    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let provider = host.provider_pid().to_string();
    let tids: Vec<_> = std::fs::read_dir(format!("/proc/{provider}/task")).unwrap()
        .flatten().filter(|task| std::fs::read_to_string(task.path().join("comm"))
            .is_ok_and(|name| name.trim_end() == "tidefs-Barrier"))
        .map(|task| task.file_name()).collect();
    assert_eq!(tids.len(), 1, "fixture requires one Barrier worker");
    let bin = fixture.dir.path().join("lane-gate");
    let gate_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../validation/mounted-host-capacity/lane_gate.c");
    assert!(Command::new("cc").args(["-std=c17", "-o"]).arg(&bin).arg(gate_src).status().unwrap().success());
    let mut gate = Gate(Command::new(bin).args(["w", &provider, "1"]).arg(&tids[0])
        .arg(&fixture.config.devices[0].path).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
    let output = gate.0.stdout.as_mut().unwrap();
    assert_eq!(event(output), "READY");

    let held = key(b"held prefix object");
    let outside = key(b"outside held prefix names");
    let start = pool.raw_primary_store().host_prefix_offset(512).unwrap();
    let mut prefix = pool.post_host_file_batch(&host, &[], held, 1 << 20,
        |_| b"original hosted bytes".to_vec()).unwrap().unwrap();
    assert!(matches!(prefix.posted.as_ref().unwrap().placement, Placement::Prefix(_)));
    let line = event(output);
    let fields = line.split_whitespace().collect::<Vec<_>>();
    assert_eq!(fields.len(), 7, "{line}");
    assert_eq!(&fields[..2], &["HELD", "0"]);
    assert_eq!(fields[5].parse::<u64>().unwrap(), start);
    let len = fields[6].parse::<usize>().unwrap();
    assert!((1..=MAX_IMAGE).contains(&len));
    let member = fixture.member();
    let mut before = vec![0; len];
    member.read_exact_at(&mut before, start).unwrap();
    let frontier = pool.raw_member_next_records();
    let selectors = pool.raw_primary_store().test_hosted_span_copies();
    for row in [held, outside] {
        assert_append_busy(pool.raw_primary_store_mut().put_direct(row, b"refuse before writing"));
        assert_append_busy(pool.raw_primary_store_mut().put(row, b"refuse before staging"));
        assert_append_busy(pool.raw_primary_store_mut().delete_direct(row));
    }
    assert_append_busy(pool.raw_primary_store_mut().finish_prepublication_append_batch());
    let mut after = vec![0; len];
    member.read_exact_at(&mut after, start).unwrap();
    assert_eq!(before, after);
    assert_eq!(pool.raw_member_next_records(), frontier);
    assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), selectors);
    assert!(!pool.mutation_requires_reopen());

    gate.0.stdin.as_mut().unwrap().write_all(b"R").unwrap();
    assert_eq!(event(gate.0.stdout.as_mut().unwrap()), "RELEASED");
    assert!(gate.0.wait().unwrap().success());
    await_worker(&prefix);
    let receipt = pool.collect_host_body(&mut prefix).unwrap().unwrap();
    assert_eq!(receipt.object_key, held);
    drop(prefix);
    pool.raw_primary_store_mut().put_direct(outside, b"append after exact join").unwrap();
    drop(pool);
    let cold = fixture.reopen().unwrap();
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, held).unwrap().unwrap(),
        (b"original hosted bytes".to_vec(), receipt));
}

fn invisible(pool: &Pool, expected: &[ObjectLocation]) {
    for row in expected { assert!(pool.raw_primary_store().location_of(row.key).is_none()); }
}

fn locations(handle: &PendingHostBody) -> Vec<ObjectLocation> {
    let super::Placement::Independent { batch, .. } = &handle.posted.as_ref().unwrap().placement else {
        panic!("expected a disjoint install");
    };
    batch.test_frame_locations().collect()
}

fn encode_witnesses(rows: impl IntoIterator<Item = (u64, u64)>) -> Vec<u8> {
    rows.into_iter().flat_map(|(birth, checksum)| {
        birth.to_le_bytes().into_iter().chain(checksum.to_le_bytes())
    }).collect()
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn detached_file_follower_of_prefix_stays_held_across_later_volume_cut() {
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let a = key(b"A: ordinary file prefix");
    let b = key(b"B: detached file follower");
    let c = key(b"C: unrelated volume dependency");
    let successor = b"C canonical successor";
    let mut prefix = pool.post_host_file_batch(&host, &[], a, 1 << 20,
        |_| b"prefix file manifest".to_vec()).unwrap().unwrap();
    assert!(matches!(prefix.posted.as_ref().unwrap().placement, Placement::Prefix(_)));
    assert!(!host.transactions().checkpoint_active() && pool.host_selector_busy());
    let mut file = pool.post_host_file_batch(&host, &[], b, 1 << 20,
        |_| b"held file manifest".to_vec()).unwrap().unwrap();
    let held = locations(&file);
    await_worker(&file);
    assert!(file.waiting_on_selector());
    invisible(&pool, &held);
    await_worker(&prefix);
    assert_eq!(pool.collect_host_body(&mut prefix).unwrap().unwrap().object_key, a);
    assert!(pool.try_host_checkpoint(&host, None).is_none(), "A has not returned its install turn");
    drop(prefix);
    let before = pool.raw_member_next_records();
    let generation = pool.next_placement_receipt_generation;
    let selectors = pool.raw_primary_store().test_hosted_span_copies();

    let refuse = pool.try_host_checkpoint(&host, None).expect("sole live prior WRITE");
    assert!(!refuse.belongs_to(&host), "a prior file cut is not guarded fallback authority");
    for (dependency, floor) in [(b, 0), (c, u64::MAX)] {
        let entries = [(dependency, &b"volume map"[..])];
        let funded = pool.fund_checkpoint(&entries, successor.len(), CheckpointBudget::Combined(floor)).unwrap();
        if floor == 0 {
            assert!(funded.expect("held name fits, but cannot be installed")
                .post_host_checkpoint::<Vec<u8>>(&refuse, CheckpointProtection::Selected,
                    |_| panic!("a held name must refuse before staging")).unwrap().is_none());
        } else {
            assert!(funded.is_none(), "a protected sibling's floor cannot be spent");
        }
        assert_eq!(pool.raw_member_next_records(), before);
        assert_eq!(pool.next_placement_receipt_generation, generation);
        assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), selectors);
        assert!(!pool.mutation_requires_reopen());
        assert!(!file.drain().unwrap(), "even a refused reverse cut still owns HELD");
    }
    drop(refuse);
    assert!(!host.transactions().checkpoint_active() && host.transactions().installing());
    assert!(host.transactions().try_checkpoint().is_none());

    let turn = pool.try_host_checkpoint(&host, None).expect("refusal did not consume B");
    let (mut checkpoint, _) = pool.fund_checkpoint(&[(c, b"volume map")], successor.len(), crate::pool::CheckpointBudget::Combined(1 << 20))
        .unwrap().expect("funded raw checkpoint").post_host_checkpoint(&turn, crate::pool::CheckpointProtection::Selected,
            |_| successor.to_vec()).unwrap().unwrap();
    let paid = pool.raw_member_next_records();
    assert_ne!(before, paid);
    assert_eq!(pool.next_placement_receipt_generation, generation + 2);
    for joined in [false, true] {
        await_completion(checkpoint.readiness());
        assert!(file.waiting_on_selector());
        assert!(!file.drain().unwrap());
        assert!(pool.collect_host_body(&mut file).unwrap().is_none());
        invisible(&pool, &held);
        assert!(pool.post_host_file_batch(&host, &[], key(b"would be a third install"), 1 << 20,
            |_| panic!("a reverse cut cannot admit a second independent WRITE")).unwrap().is_none());
        assert_eq!(pool.collect_host_checkpoint(&mut checkpoint).unwrap(), joined);
        assert_eq!(pool.raw_member_next_records(), paid);
        assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), selectors);
    }
    assert!(pool.try_reuse_hosted_full_sync(&mut checkpoint).unwrap());
    assert!(!pool.try_reuse_hosted_full_sync(&mut checkpoint).unwrap(), "one terminal witness");
    assert!(!file.drain().unwrap(), "canonical completion alone does not return HELD");
    drop(turn);
    assert!(host.transactions().installing() && !host.transactions().checkpoint_active());
    invisible(&pool, &held);
    let file_receipt = finish(&mut pool, &mut file);
    assert_eq!(file_receipt.object_key, b);
    assert!(file_receipt.generation < generation);
    assert_eq!(pool.raw_member_next_records(), paid);
    drop(file);
    let cold = fixture.reopen().unwrap();
    assert_eq!(cold.get_with_current_receipt(IoClass::Metadata, Pool::canonical_root_key()).unwrap().unwrap().0.as_slice(), successor);
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, c).unwrap().unwrap().0, b"volume map");
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, b).unwrap().unwrap().1, file_receipt);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn canonical_follower_receipts_are_charged_once_and_next_cut_keeps_original_write() {
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let a = key(b"first canonical dependency");
    let b = key(b"file manifest during canonical prepare");
    let c = key(b"next canonical dependency");
    let before = pool.next_placement_receipt_generation;
    let turn = host.transactions().try_checkpoint().unwrap();
    let (mut checkpoint, _) = pool.fund_checkpoint(&[(a, b"map A")], 6, crate::pool::CheckpointBudget::Combined(1 << 20))
        .unwrap().expect("funded raw checkpoint").post_host_checkpoint(&turn, crate::pool::CheckpointProtection::Selected,
            |_| b"root A".to_vec()).unwrap().unwrap();
    let mut file = pool.post_host_file_batch(&host, &[], b, 1 << 20,
        |_| b"detached file".to_vec()).unwrap().unwrap();
    let held = locations(&file);
    assert_eq!(pool.next_placement_receipt_generation, before + 3);
    await_worker(&file);
    assert!(file.install_readiness().is_some());
    assert!(file.reap_install().unwrap());
    assert!(file.reap_install().unwrap(), "reaping is idempotent and must not pop a second status");
    assert!(file.completion_readiness().is_none());
    assert!(host.transactions().installing());
    assert!(!file.drain().unwrap(), "the older checkpoint may still rely on the exact grant");
    let write = host.reserve(crate::host_io::Lane::Write).unwrap().expect("returned original WRITE port");
    drop(write);
    assert!(pool.post_host_file_batch(&host, &[], key(b"refused second checkpoint follower"), 1 << 20,
        |_| b"not admitted".to_vec()).unwrap().is_none());
    assert_eq!(pool.next_placement_receipt_generation, before + 3);
    for joined in [false, true] {
        await_completion(checkpoint.readiness());
        assert!(pool.collect_host_body(&mut file).unwrap().is_none());
        invisible(&pool, &held);
        assert_eq!(pool.collect_host_checkpoint(&mut checkpoint).unwrap(), joined);
    }
    drop(turn);
    let turn = pool.try_host_checkpoint(&host, None).expect("generation charge is not a second live install");
    assert!(pool.try_reuse_hosted_full_sync(&mut checkpoint).is_err(), "earlier terminal cannot cover a later turn");
    let (mut checkpoint, _) = pool.fund_checkpoint(&[(c, b"map C")], 6, crate::pool::CheckpointBudget::Combined(1 << 20))
        .unwrap().expect("funded raw checkpoint").post_host_checkpoint(&turn, crate::pool::CheckpointProtection::Selected,
            |_| b"root C".to_vec()).unwrap().unwrap();
    assert_eq!(pool.next_placement_receipt_generation, before + 5);
    for joined in [false, true] {
        await_completion(checkpoint.readiness());
        assert!(pool.collect_host_body(&mut file).unwrap().is_none());
        invisible(&pool, &held);
        assert_eq!(pool.collect_host_checkpoint(&mut checkpoint).unwrap(), joined);
    }
    drop(turn);
    assert_eq!(finish(&mut pool, &mut file).generation, before + 2);
    drop(file);
    let cold = fixture.reopen().unwrap();
    assert_eq!(cold.get_with_current_receipt(IoClass::Metadata, Pool::canonical_root_key()).unwrap().unwrap().0, b"root C");
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, b).unwrap().unwrap().0, b"detached file");
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn physical_graph_joins_exact_receipts_while_independent_write_passes_parked_selector() {
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let leaf = [key(b"leaf A"), key(b"leaf B")];
    let payload = [&b"leaf A bytes"[..], &b"leaf B bytes"[..]];
    let parent = key(b"parent manifest");
    let sibling = key(b"independent sibling");
    let store = pool.raw_primary_store();
    let window = store.test_hosted_replay_window();
    let old = store.test_hosted_span_copies();
    let before = pool.raw_member_next_records();
    let canonical = pool.placement_receipt_for_key(IoClass::Metadata, Pool::canonical_root_key()).unwrap();
    let mut batch = pool.post_host_body_with_parent(&host, &[(leaf[0], payload[0]), (leaf[1], payload[1])], parent,
        |rows| encode_witnesses(rows.iter().map(|row| (row.generation, row.checksum.get())))).unwrap().unwrap();
    let rows = locations(&batch);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows.iter().map(|row| row.key).collect::<Vec<_>>(), [leaf[0], placement_receipt_object_key(leaf[0]),
        leaf[1], placement_receipt_object_key(leaf[1]), parent, placement_receipt_object_key(parent)]);
    assert!(rows.windows(2).all(|p| p[0].sequence + 1 == p[1].sequence && p[0].record_offset < p[1].record_offset));
    assert!(rows.iter().all(|row| !window.contains(&row.record_offset) && row.record_offset % 4096 == 0));
    await_worker(&batch);
    invisible(&pool, &rows);
    let mut direct = [0; 12];
    fixture.member().read_exact_at(&mut direct, rows[0].payload_offset).unwrap();
    assert_eq!(&direct, payload[0]);
    assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), old);
    assert!(pool.collect_host_body(&mut batch).unwrap().is_none());
    assert!(pool.host_selector_busy());
    let mut independent = pool.post_host_body(&host, IoClass::Data, sibling, b"independent bytes").unwrap().unwrap();
    let peer = locations(&independent);
    assert!(peer[1].record_offset < rows[0].record_offset || rows[5].record_offset < peer[0].record_offset);
    await_worker(&independent); // The only WRITE port is independent of the parked BARRIER.
    assert!(independent.waiting_on_selector());
    assert!(pool.collect_host_body(&mut independent).unwrap().is_none());
    assert!(independent.reap_install().unwrap());
    assert!(independent.completion_readiness().is_none());
    let later_key = key(b"reuses the reaped WRITE port");
    let mut later = pool.post_host_body(&host, IoClass::Data, later_key, b"later disjoint bytes").unwrap().unwrap();
    let later_rows = locations(&later);
    await_worker(&later);
    assert!(later.reap_install().unwrap());
    assert!(pool.collect_host_body(&mut later).unwrap().is_none());
    for changed in [0, 1, 2] {
        await_worker(&batch);
        let now = pool.raw_primary_store().test_hosted_span_copies();
        assert_eq!(now.iter().zip(old).filter(|(left, right)| **left != *right).count(), changed);
        invisible(&pool, &rows);
        invisible(&pool, &peer);
        invisible(&pool, &later_rows);
        let result = pool.collect_host_body(&mut batch).unwrap();
        if changed != 2 { assert!(result.is_none()); }
        else { assert_eq!(result.unwrap().object_key, parent); }
    }
    assert_eq!(finish(&mut pool, &mut independent).object_key, sibling);
    invisible(&pool, &later_rows);
    assert_eq!(finish(&mut pool, &mut later).object_key, later_key);
    assert_eq!(pool.raw_member_next_records(), before);
    assert_eq!(pool.placement_receipt_for_key(IoClass::Metadata, Pool::canonical_root_key()).unwrap(), canonical);
    drop(pool);
    let cold = fixture.reopen().unwrap();
    let mut expected = Vec::new();
    for (&key, &bytes) in leaf.iter().zip(&payload) {
        let (actual, receipt, checksum) = cold.get_with_current_receipt_and_stored_checksum(IoClass::Data, key).unwrap().unwrap();
        assert_eq!(actual, bytes);
        assert_eq!(receipt.payload_digest, *blake3::hash(bytes).as_bytes());
        expected.push((receipt.generation, checksum.unwrap().get()));
    }
    assert_ne!(expected[0].0, expected[1].0);
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, parent).unwrap().unwrap().0, encode_witnesses(expected));
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, sibling).unwrap().unwrap().0, b"independent bytes");
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, later_key).unwrap().unwrap().0, b"later disjoint bytes");
    for row in rows.into_iter().chain(peer).chain(later_rows) { assert_eq!(cold.raw_primary_store().location_of(row.key), Some(row)); }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn physical_cut_before_and_after_each_provider_barrier_has_exact_cold_visibility() {
    for phase in 0usize..4 {
        let (fixture, mut pool) = Fixture::new();
        let host = fixture.host(&pool);
        let expected = key(b"cut body");
        let mut body = pool.post_host_body(&host, IoClass::Data, expected, b"cut payload").unwrap().unwrap();
        let rows = locations(&body);
        let before = pool.raw_primary_store().test_hosted_span_copies();
        for _ in 0..phase {
            await_worker(&body);
            assert!(pool.collect_host_body(&mut body).unwrap().is_none());
        }
        await_worker(&body);
        let after = pool.raw_primary_store().test_hosted_span_copies();
        assert_eq!(after.iter().zip(before).filter(|(left, right)| **left != *right).count(), phase.saturating_sub(1));
        invisible(&pool, &rows);
        drop(body); // Simulate losing the owner before it consumes this exact reply.
        assert!(host.lost() && pool.mutation_requires_reopen());
        drop(pool);
        let cold = fixture.reopen().unwrap();
        let selected = cold.get_with_current_receipt(IoClass::Data, expected).unwrap();
        assert_eq!(selected.map(|row| row.0), (phase >= 2).then(|| b"cut payload".to_vec()));
        assert_eq!(cold.raw_primary_store().test_hosted_span_copies(), after, "read-only recovery rewrote a selector");
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn physical_body_mismatch_refuses_prepared_barrier_and_selected_corruption_refuses_reopen() {
    for selected in [false, true] {
        let (fixture, mut pool) = Fixture::new();
        let host = fixture.host(&pool);
        let object = key(b"damaged placement");
        let mut body = pool.post_host_body(&host, IoClass::Data, object, b"original bytes").unwrap().unwrap();
        let rows = locations(&body);
        let before = pool.raw_primary_store().test_hosted_span_copies();
        if selected { assert_eq!(finish(&mut pool, &mut body).object_key, object); }
        else { await_worker(&body); }
        let file = fixture.member();
        // Damage the actual receipt frame, not the application payload.
        file.write_all_at(b"!", rows[1].payload_offset).unwrap();
        file.sync_data().unwrap();
        if !selected {
            assert!(pool.collect_host_body(&mut body).unwrap().is_none());
            await_worker(&body);
            assert!(pool.collect_host_body(&mut body).is_err());
            assert!(pool.mutation_requires_reopen());
            assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), before);
            invisible(&pool, &rows);
        }
        drop(body);
        drop(pool);
        if selected { assert!(fixture.reopen().is_err()); }
        else { assert!(fixture.reopen().unwrap().get_with_current_receipt(IoClass::Data, object).unwrap().is_none()); }
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn physical_drain_ends_custody_and_reuses_space_with_new_births() {
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let dropped = key(b"drained physical reservation");
    let mut first = pool.post_host_body(&host, IoClass::Data, dropped, b"01234567").unwrap().unwrap();
    let abandoned = locations(&first);
    let selectors = pool.raw_primary_store().test_hosted_span_copies();
    await_worker(&first);
    assert!(first.drain().unwrap());
    drop(first);
    assert!(!host.lost() && !pool.mutation_requires_reopen());
    assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), selectors);
    invisible(&pool, &abandoned);
    let kept = key(b"reissued physical reservation");
    let mut second = pool.post_host_body(&host, IoClass::Data, kept, b"76543210").unwrap().unwrap();
    let successor = locations(&second);
    for (old, new) in abandoned.iter().zip(&successor) {
        assert_eq!(old.record_offset, new.record_offset);
        assert!(new.sequence > old.sequence);
    }
    assert_eq!(finish(&mut pool, &mut second).object_key, kept);
    drop(pool);
    let cold = fixture.reopen().unwrap();
    invisible(&cold, &abandoned);
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, kept).unwrap().unwrap().0, b"76543210");
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn physical_chain_saturates_without_foreground_fold_then_warm_recovers_credit() {
    for (bytes, limit) in [(16, Some(128)), (500 * 1024, None)] {
        let (fixture, mut pool) = Fixture::new();
        let host = fixture.host(&pool);
        let frame = vec![0x4c; bytes];
        let before = pool.raw_member_next_records();
        let window = pool.raw_primary_store().test_hosted_replay_window();
        let mut written = 0u64;
        loop {
            let object = key(&written.to_le_bytes());
            let prior = pool.raw_primary_store().test_hosted_span_copies();
            let Some(mut pending) = pool.post_host_body(&host, IoClass::Data, object, &frame).unwrap() else {
                assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), prior);
                assert!(pool.raw_primary_store().location_of(object).is_none());
                break;
            };
            assert_eq!(finish(&mut pool, &mut pending).object_key, object);
            written += 1;
            assert!(written <= 128);
        }
        if let Some(limit) = limit { assert_eq!(written, limit); }
        else { assert!((25..40).contains(&written)); }
        assert_eq!(pool.raw_primary_store().test_hosted_replay_window(), window);
        // Pool receipt high-water can append ordinary records independently,
        // but the detached reservations cannot change the active Store span.
        let after = pool.raw_member_next_records();
        assert_eq!(before.len(), 1);
        assert_eq!(after.len(), before.len());
        for (member, birth) in before { assert!(after[&member] >= birth); }
        assert!(pool.host_body_refill_due(2 << 20));
        let cold = fixture.reopen().unwrap();
        for birth in 0..written {
            assert_eq!(cold.get_with_current_receipt(IoClass::Data, key(&birth.to_le_bytes())).unwrap().unwrap().0, frame);
        }
        drop(cold);
        let previous = pool.raw_primary_store().test_hosted_span_copies();
        assert!(pool.warm_host_body(2 << 20).unwrap());
        assert_ne!(pool.raw_primary_store().test_hosted_span_copies(), previous);
        let fresh = key(b"after maintenance");
        let mut pending = pool.post_host_body(&host, IoClass::Data, fresh, b"new tranche").unwrap().unwrap();
        assert_eq!(finish(&mut pool, &mut pending).object_key, fresh);
        drop(pool);
        assert_eq!(fixture.reopen().unwrap().get_with_current_receipt(IoClass::Data, fresh).unwrap().unwrap().0, b"new tranche");
    }
}

#[test]
fn retaining_inventory_rollover_cannot_donate_an_unsettled_range() {
    let (_fixture, mut pool) = Fixture::new();
    pool.put_with_receipt(IoClass::Data, key(b"open ordinary group"), b"open").unwrap();
    let store = pool.raw_primary_store_mut();
    assert!(!store.hosted_runway_quiescent());
    let objects = [(key(b"detached"), b"body".as_slice(), b"receipt".as_slice())];
    drop(store.reserve_raw_body_batch(&objects).unwrap().unwrap());
    let old_span = store.test_hosted_span_copies();
    let plan = store.plan_raw_checkpoint(&[], true, &[], &[], None, false).unwrap().unwrap();
    assert!(store.install_raw_checkpoint(plan, &mut Vec::new(), None).unwrap().0 != 0);
    assert_ne!(store.test_hosted_span_copies(), old_span);
    // The old gap is stale. No suffix was donated to the new inventory.
    assert!(!store.raw_hosted_runway_ready(2 << 20));
    assert!(store.reserve_raw_body_batch(&objects).unwrap().is_none());
}

#[test]
fn retaining_inventory_rollover_reuses_paid_births_without_another_fold() {
    let (fixture, mut pool) = Fixture::new();
    let data = key(b"retained ordinary object");
    pool.put_with_receipt(IoClass::Data, data, b"retained").unwrap();
    pool.sync_all().unwrap();
    let store = pool.raw_primary_store_mut();
    assert!(store.hosted_runway_quiescent());
    let held = key(b"burned prior birth");
    let batch = store.reserve_raw_body_batch(&[(held, b"body", b"receipt")]).unwrap().unwrap();
    let burned = batch.test_frame_locations().last().unwrap().sequence;
    assert!(!store.hosted_runway_quiescent());
    drop(batch);
    assert!(store.hosted_runway_quiescent());
    let old_span = store.test_hosted_span_copies();
    let (_, old_append) = store.pool_member_append_capacity().unwrap();
    let ceiling = store.raw_member_next_record().unwrap();
    let plan = store.plan_raw_checkpoint(&[], true, &[], &[], None, false).unwrap().unwrap();
    assert!(store.install_raw_checkpoint(plan, &mut Vec::new(), None).unwrap().0 != 0);
    assert_eq!(store.raw_member_next_record(), Some(ceiling));
    assert_ne!(store.test_hosted_span_copies(), old_span);
    assert!(store.pool_member_append_capacity().unwrap().1 >= old_append);
    assert!(store.raw_hosted_runway_ready(2 << 20));
    let folded = store.test_hosted_span_copies();
    let next = key(b"reserved directly after rollover");
    let batch = store.reserve_raw_body_batch(&[(next, b"body", b"receipt")]).unwrap().unwrap();
    assert!(batch.test_frame_locations().all(|loc| burned < loc.sequence && loc.sequence < ceiling));
    assert_eq!(store.test_hosted_span_copies(), folded);
    drop(batch);
    drop(pool);
    assert_eq!(fixture.reopen().unwrap().get_with_current_receipt(IoClass::Data, data).unwrap().unwrap().0, b"retained");
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn pressure_reserves_one_turn_after_the_last_install_and_relinquishes_it_on_stop() {
    use std::sync::{Arc, Condvar, Mutex};
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let watch = host.transactions().watch_refills(Arc::new((Mutex::new(()), Condvar::new()))).unwrap();
    let mut folds = 0;
    for number in 0u64..140 {
        let object = key(&number.to_le_bytes());
        let mut pending = pool.post_host_body(&host, IoClass::Data, object, &number.to_le_bytes()).unwrap().unwrap();
        assert_eq!(finish(&mut pool, &mut pending).object_key, object);
        if host.transactions().refill_notified() {
            // The final receipt has arrived but the caller has not yet
            // released the physical turn. Nothing may cut over it.
            assert!(host.transactions().try_refill().is_none());
            drop(pending);
            host.transactions().request_refill(); // coalesced with the outstanding notice
            assert!(host.transactions().refill_notified() && host.transactions().refill_pending());
            let cut = host.transactions().try_refill().unwrap();
            assert!(host.transactions().refill_pending());
            assert!(host.transactions().try_refill().is_none());
            assert!(host.transactions().begin_install(crate::pool::transactions::Placement::Independent).is_none());
            let previous = pool.raw_primary_store().test_hosted_span_copies();
            let frontier = pool.raw_member_next_records();
            let canonical = pool.raw_canonical_selection().unwrap();
            let receipt_cursor = pool.next_placement_receipt_generation;
            let before = pool.raw_primary_store().location_of(object).unwrap();
            let source = pool.raw_primary_store().raw_read_source().unwrap().unwrap();
            let pin = source.pin_shared().unwrap();
            assert!(pool.host_body_pressure(2 << 20) && pool.host_body_refill_due(2 << 20));
            assert!(!pool.warm_host_body(2 << 20).unwrap(), "inline warm must not consume a read pin");
            drop(cut);
            host.transactions().defer_refill();
            assert!(host.transactions().try_checkpoint().is_some());
            assert!(!host.transactions().refill_notified() && host.transactions().refill_pending());
            watch.retry_deferred();
            assert!(host.transactions().refill_notified());
            let cut = host.transactions().try_refill().unwrap();
            if folds == 0 {
                // Pre-transfer no-fit is a typed result, not a lost I/O
                // completion. Re-price only after a real floor change.
                let unfunded = u64::MAX / 2;
                let mut declined = pool.prepare_host_body_refill(unfunded, &cut).unwrap().unwrap();
                declined.run().unwrap();
                pool.join_host_body_refill(declined).unwrap();
                assert!(!pool.host_selector_busy());
                assert!(pool.prepare_host_body_refill(unfunded, &cut).unwrap().is_none());
                assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), previous);
                assert_eq!(pool.raw_member_next_records(), frontier);
                assert_eq!(pool.next_placement_receipt_generation, receipt_cursor);
                assert_eq!(pin.read_plain_frame_once(before).unwrap().unwrap(), number.to_le_bytes());
            }
            let mut work = pool.prepare_host_body_refill(2 << 20, &cut).unwrap().expect("retaining inventory turn");
            assert!(pool.host_selector_busy());
            assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), previous);
            assert_eq!(pool.raw_member_next_records(), frontier);
            assert!(source.pin_shared().is_none(), "a saved source cannot start another old-generation pin");
            assert_eq!(pin.read_plain_frame_once(before).unwrap().unwrap(), number.to_le_bytes());
            assert!(pool.put_with_receipt(IoClass::Data, key(b"refill must exclude a writer"), b"absent").is_err());
            let hidden = key(b"retaining refill excludes a direct internal append");
            assert!(matches!(pool.raw_primary_store_mut().put_direct(hidden, b"absent"),
                Err(StoreError::Io { source, .. }) if source.kind() == std::io::ErrorKind::WouldBlock));
            assert!(pool.raw_primary_store().location_of(hidden).is_none());
            assert_eq!(pool.raw_member_next_records(), frontier);
            let activity = host.activity().collect::<Vec<_>>();
            work.run().unwrap();
            assert_eq!(host.activity().collect::<Vec<_>>(), activity, "management run must not borrow a provider lane");
            assert_ne!(pool.raw_primary_store().test_hosted_span_copies(), previous);
            assert!(pool.host_selector_busy());
            assert_eq!(pool.raw_member_next_records(), frontier, "media selection alone must not publish the new cursor");
            assert_eq!(pin.read_plain_frame_once(before).unwrap().unwrap(), number.to_le_bytes());
            pool.join_host_body_refill(work).unwrap();
            assert!(!pool.host_selector_busy());
            assert_ne!(pool.raw_member_next_records(), frontier);
            assert_eq!(pool.raw_primary_store().location_of(object), Some(before));
            assert_eq!(pool.raw_canonical_selection(), Some(canonical));
            assert_eq!(pool.next_placement_receipt_generation, receipt_cursor);
            assert_eq!(pin.read_plain_frame_once(before).unwrap().unwrap(), number.to_le_bytes());
            drop(pin);
            let selected = pool.raw_primary_store().test_hosted_span_copies();
            assert!(pool.prepare_host_body_refill(2 << 20, &cut).unwrap().is_none(), "the steady state needs no second fold");
            pool.warm_host_body_without_refill(2 << 20, &cut).unwrap();
            cut.acknowledge_refill();
            assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), selected);
            folds += 1;
            drop(cut);
            assert!(host.transactions().try_checkpoint().is_some());
        }
    }
    assert_eq!(folds, 1);
    host.transactions().request_refill();
    assert!(host.transactions().refill_pending());
    drop(watch);
    host.transactions().request_refill();
    assert!(host.transactions().try_checkpoint().is_some());
    assert!(!host.transactions().refill_requested() && !host.transactions().refill_pending());
    drop(pool);
    let cold = fixture.reopen().unwrap();
    for number in 0u64..140 {
        let object = key(&number.to_le_bytes());
        assert_eq!(cold.get_with_current_receipt(IoClass::Data, object).unwrap().unwrap().0, number.to_le_bytes());
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn selected_retirement_reuses_detached_pair_address_only_with_fresh_births() {
    // This is the Pool side of filesystem retirement. The test owns its
    // nominations; a mounted snapshot/protection walk belongs in F, not here.
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let retired = key(b"first detached lifetime");
    let retained = key(b"still-reachable detached lifetime");
    let replacement = key(b"new detached lifetime");
    let first = [0x11; 96];
    let live = [0x22; 96];
    let next = [0x33; 96];
    // Two adjacent pairs are unreachable. The first grant can pay for
    // rounding up the next serial window and strictly growing it. The
    // retained pair beyond them must stay at its original address.
    pool.put(IoClass::Data, key(b"advance ordinary stop"), b"ordinary data").unwrap();
    let guard = key(b"retired before first lifetime");
    let padding = [0x39; 96];
    let mut spare = pool.post_host_body(&host, IoClass::Data, guard, &padding).unwrap().unwrap();
    finish(&mut pool, &mut spare);
    drop(spare);
    let mut a = pool.post_host_body(&host, IoClass::Data, retired, &first).unwrap().unwrap();
    let old = locations(&a);
    let first_receipt = finish(&mut pool, &mut a);
    drop(a);
    let mut b = pool.post_host_body(&host, IoClass::Data, retained, &live).unwrap().unwrap();
    let still_live = locations(&b);
    finish(&mut pool, &mut b);
    drop(b);

    pool.sync_all().unwrap();
    assert!(pool.raw_primary_store().hosted_runway_quiescent());
    let turn = host.transactions().try_checkpoint().unwrap();
    let mut released = Vec::new();
    let store = pool.raw_primary_store();
    let selector = store.test_hosted_span_copies();
    let names = [(retired, placement_receipt_object_key(retired))];
    // Exact retained ranges outrank the nomination; a partial omission of
    // either body or receipt must not donate the old address.
    let pinned = store.plan_raw_checkpoint_projection(None, &old, true, &[], &names, None, false,
        store.raw_mirror_omissions().clone(), &std::collections::BTreeMap::new(), None, &[], None, true).unwrap();
    assert!(pinned.is_none_or(|plan| plan.omitted_keys().is_empty()));
    let refused = pool.plan_raw_checkpoint_retirement(None, &std::collections::BTreeSet::new(), None,
        &[retired], |_, _| false, None).unwrap();
    assert!(refused.is_none_or(|(plan, _)| plan.omitted_keys().is_empty()));
    assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), selector);
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, retired).unwrap().unwrap().1, first_receipt);

    let named = std::collections::BTreeSet::from([retained]);
    let file_keys = [guard, retired];
    let impossible = crate::store::RawCheckpointFloor {
        data: u64::MAX,
        allow_first_inventory_debit: false,
        discard_rescue: false,
        serial_discard_rescue: false,
    };
    assert!(pool.plan_raw_checkpoint_retirement(None, &named, None, &file_keys,
        |_, _| panic!("a no-fit named or file quote must not verify omissions"),
        Some(impossible)).unwrap().is_none());

    // Reserve the named key as the live auxiliary root. The combined
    // quote cannot honor that nomination and must not read the file
    // witnesses until its independent fallback has passed the fit gate.
    let mut verified = std::collections::BTreeSet::new();
    let (fallback, named_batch) = pool.plan_raw_checkpoint_retirement(None, &named, Some(retained), &file_keys,
        |key, bytes| {
            assert!(verified.insert(key), "each file witness is read once");
            (key == guard && bytes == padding) || (key == retired && bytes == first)
        }, None).unwrap().expect("funded file-only fallback");
    assert!(!named_batch);
    let expected = std::collections::BTreeSet::from(file_keys);
    assert_eq!(verified, expected);
    assert!(fallback.omitted_keys().iter().copied().eq(expected.iter().copied()));
    assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), selector);

    // Install the same receipt-verifying plan used by the bounded caller.
    // Skip only the pressure gate so this fixture does not need unrelated debt.
    let (plan, _) = pool.plan_raw_checkpoint_retirement(None, &std::collections::BTreeSet::new(), None,
        &[retired, guard], |key, bytes| (key == retired && bytes == first.as_slice())
            || (key == guard && bytes == padding.as_slice()), None).unwrap().unwrap();
    let mut omitted = [retired, guard];
    omitted.sort();
    assert_eq!(plan.omitted_keys(), &omitted);
    assert!(plan.has_no_relocations());
    assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), selector);
    assert!(pool.raw_primary_store_mut().install_raw_checkpoint(plan, &mut released, None).unwrap().0 > 0);
    assert_eq!(released.as_slice(), &omitted);
    assert_ne!(pool.raw_primary_store().test_hosted_span_copies(), selector);
    assert!(pool.raw_retirement_slots_empty(retired));
    drop(turn);

    // Advance the new empty serial stop just as the first arm did. No
    // additional checkpoint may donate or replace the retired region.
    let chosen = pool.raw_primary_store().test_hosted_span_copies();
    pool.put(IoClass::Data, key(b"advance new ordinary stop"), b"ordinary data").unwrap();
    assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), chosen);
    let mut c = pool.post_host_body(&host, IoClass::Data, replacement, &next).unwrap().unwrap();
    let new = locations(&c);
    assert_eq!(new.len(), old.len());
    for (prior, successor) in old.iter().zip(&new) {
        assert_eq!(prior.record_offset, successor.record_offset);
        assert!(prior.sequence < successor.sequence);
    }
    invisible(&pool, &new);
    let new_receipt = finish(&mut pool, &mut c);
    assert!(first_receipt.generation < new_receipt.generation);
    drop(c);
    for loc in still_live { assert_eq!(pool.raw_primary_store().location_of(loc.key), Some(loc)); }
    assert_eq!(pool.get_with_current_receipt(IoClass::Data, retained).unwrap().unwrap().0, live);
    drop(pool);
    let recovered = fixture.reopen().unwrap();
    assert!(recovered.get_with_current_receipt(IoClass::Data, retired).unwrap().is_none());
    assert_eq!(recovered.get_with_current_receipt(IoClass::Data, retained).unwrap().unwrap().0, live);
    assert_eq!(recovered.get_with_current_receipt(IoClass::Data, replacement).unwrap().unwrap().0, next);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn canonical_derivative_has_two_protected_appends_and_keeps_paid_follower() {
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let dep = key(b"derivative canonical dependency");
    let marker = key(b"fresh selected marker");
    let follower = key(b"paid file during canonical prepare");
    let payload = b"exact one-row marker fixture";
    let next_root = b"canonical successor with a fresh derivative";
    let turn = host.transactions().try_checkpoint().unwrap();
    let room = pool.quote_hosted_post_selection_pair(marker, payload.len() as u64, 1).unwrap().unwrap();
    let (mut job, _) = pool.fund_checkpoint(&[(dep, b"map")], next_root.len(), crate::pool::CheckpointBudget::Combined(1 << 20))
        .unwrap().expect("funded raw checkpoint").post_host_checkpoint(&turn, crate::pool::CheckpointProtection::WithDerivative { key: marker, bytes: payload.len() as u64 },
            |_| next_root.to_vec()).unwrap().unwrap();
    let barrier_fd = std::os::fd::AsRawFd::as_raw_fd(&job.readiness());
    assert_eq!(job.protected_tail(), room);
    assert!(pool.post_host_file_batch(&host, &[], marker, 1 << 20, |_| b"alias".to_vec()).unwrap().is_none());
    let mut file = pool.post_host_file_batch(&host, &[], follower, 1 << 20, |_| b"held file".to_vec()).unwrap().unwrap();
    let held = locations(&file);
    let frontier = pool.raw_member_next_records();
    assert_append_busy(pool.raw_primary_store_mut().put_direct(dep, b"cannot replace staged dependency"));
    assert_append_busy(pool.raw_primary_store_mut().put_direct(
        key(b"outside canonical prefix"), b"cannot cross staged canonical frontier"));
    assert_eq!(pool.raw_member_next_records(), frontier);
    await_worker(&file);
    for joined in [false, true] {
        await_completion(job.readiness());
        assert_eq!(pool.collect_host_checkpoint(&mut job).unwrap(), joined);
        assert!(host.reserve(Lane::Barrier).unwrap().is_none());
        assert_eq!(host.retire().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(!host.lost());
        assert!(pool.raw_retirement_slots_empty(marker));
        invisible(&pool, &held);
    }
    let canonical = pool.raw_canonical_selection().unwrap();
    let before = pool.raw_member_next_records();
    let member = *before.keys().next().unwrap();
    pool.post_hosted_derivative(&mut job, marker, payload).unwrap();
    assert_eq!(std::os::fd::AsRawFd::as_raw_fd(&job.readiness()), barrier_fd);
    assert_append_busy(pool.raw_primary_store_mut().put_direct(marker, b"cannot replace marker"));
    assert!(file.waiting_on_selector() && !file.drain().unwrap());
    assert!(pool.post_host_file_batch(&host, &[], key(b"no new follower"), 1 << 20,
        |_| panic!("a tail never admits another file")).unwrap().is_none());
    await_completion(job.readiness());
    assert!(pool.raw_retirement_slots_empty(marker), "provider readiness is not owner join");
    assert!(!pool.collect_hosted_derivative(&mut job).unwrap());
    assert_eq!(std::os::fd::AsRawFd::as_raw_fd(&job.readiness()), barrier_fd);
    assert_append_busy(pool.raw_primary_store_mut().put_direct(
        placement_receipt_object_key(marker), b"cannot replace derivative receipt"));
    assert!(file.waiting_on_selector());
    let frame = pool.raw_primary_store().location_of(marker).unwrap();
    assert_eq!(frame.sequence, before[&member]);
    assert!(pool.raw_primary_store().location_of(placement_receipt_object_key(marker)).is_none());
    await_completion(job.readiness());
    assert!(pool.collect_hosted_derivative(&mut job).unwrap());
    assert!(host.reserve(Lane::Barrier).unwrap().is_some());
    let mate = pool.raw_primary_store().location_of(placement_receipt_object_key(marker)).unwrap();
    assert_eq!(mate.sequence, frame.sequence + 1);
    assert_eq!(mate.record_offset, frame.record_offset + LocalObjectStore::checked_record_total_len_u64(frame.payload_len));
    assert_eq!(pool.raw_member_next_records()[&member], before[&member] + 2);
    assert_eq!(pool.raw_canonical_selection(), Some(canonical));
    assert!(pool.try_reuse_hosted_full_sync(&mut job).unwrap());
    assert!(!pool.try_reuse_hosted_full_sync(&mut job).unwrap());
    invisible(&pool, &held);
    drop(turn);
    let follower_receipt = finish(&mut pool, &mut file);
    let (data, derivative) = pool.get_with_current_receipt(IoClass::Data, marker).unwrap().unwrap();
    assert_eq!(data.as_slice(), payload);
    assert!(follower_receipt.generation < derivative.generation);
    drop(file);
    drop(pool);
    let cold = fixture.reopen().unwrap();
    assert_eq!(cold.get_with_current_receipt(IoClass::Data, marker).unwrap().unwrap().1, derivative);
    assert_eq!(cold.get_with_current_receipt(IoClass::Metadata, Pool::canonical_root_key()).unwrap().unwrap().0.as_slice(), next_root);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn wrong_tail_after_canonical_selection_fences_without_writing_a_marker() {
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let marker = key(b"promised marker");
    let other = key(b"not the promised marker");
    let root = b"selected despite a refused derivative";
    let turn = host.transactions().try_checkpoint().unwrap();
    let (mut job, _) = pool.fund_checkpoint(&[(key(b"dependency"), b"row")], root.len(), crate::pool::CheckpointBudget::Combined(1 << 20))
        .unwrap().expect("funded raw checkpoint").post_host_checkpoint(&turn, crate::pool::CheckpointProtection::WithDerivative { key: marker, bytes: 1 },
            |_| root.to_vec()).unwrap().unwrap();
    for joined in [false, true] {
        await_completion(job.readiness());
        assert_eq!(pool.collect_host_checkpoint(&mut job).unwrap(), joined);
    }
    let frontier = pool.raw_member_next_records();
    assert!(pool.post_hosted_derivative(&mut job, other, b"x").is_err());
    assert!(host.lost() && pool.mutation_requires_reopen());
    assert_eq!(pool.raw_member_next_records(), frontier);
    assert!(pool.raw_retirement_slots_empty(marker) && pool.raw_retirement_slots_empty(other));
    drop(turn);
    drop(job);
    drop(pool);
    let cold = fixture.reopen().unwrap();
    assert_eq!(cold.get_with_current_receipt(IoClass::Metadata, Pool::canonical_root_key()).unwrap().unwrap().0.as_slice(), root);
    assert!(cold.get_with_current_receipt(IoClass::Data, marker).unwrap().is_none());
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn explicit_abort_revokes_prepare_or_unpaid_derivative_before_releasing_work() {
    for selected in [false, true] {
        let (fixture, mut pool) = Fixture::new();
        let host = fixture.host(&pool);
        let marker = key(b"abandoned derivative");
        let root = b"selected root before derivative abandonment";
        let turn = host.transactions().try_checkpoint().unwrap();
        let (mut job, _) = pool.fund_checkpoint(&[(key(b"dependency before abort"), b"row")], root.len(), crate::pool::CheckpointBudget::Combined(1 << 20))
            .unwrap().expect("funded raw checkpoint").post_host_checkpoint(&turn, crate::pool::CheckpointProtection::WithDerivative { key: marker, bytes: 1 },
                |_| root.to_vec()).unwrap().unwrap();
        if selected {
            for joined in [false, true] {
                await_completion(job.readiness());
                assert_eq!(pool.collect_host_checkpoint(&mut job).unwrap(), joined);
            }
        }
        job.abort();
        assert!(host.lost() && pool.mutation_requires_reopen());
        assert!(host.transactions().checkpoint_active(), "aborting WORK cannot release the caller's turn");
        job.abort();
        assert!(pool.collect_host_checkpoint(&mut job).is_err());
        drop(turn);
        assert!(!host.transactions().checkpoint_active());
        drop(pool);
        if selected {
            let cold = fixture.reopen().unwrap();
            assert_eq!(cold.get_with_current_receipt(IoClass::Metadata, Pool::canonical_root_key()).unwrap().unwrap().0.as_slice(), root);
            assert!(cold.get_with_current_receipt(IoClass::Data, marker).unwrap().is_none());
        }
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn retaining_refill_rejects_lost_activation_and_drop_fences_the_original_owner() {
    use std::sync::{Arc, Condvar, Mutex};
    for (corrupt, revoke) in [(false, false), (true, false), (false, true)] {
        let (fixture, mut pool) = Fixture::without_runway();
        let host = fixture.host(&pool);
        let _watch = host.transactions().watch_refills(Arc::new((Mutex::new(()), Condvar::new()))).unwrap();
        let cut = host.transactions().try_refill().unwrap();
        let before = pool.raw_member_next_records();
        let mut work = pool.prepare_host_body_refill(2 << 20, &cut).unwrap().unwrap();
        if corrupt {
            work.run().unwrap();
            let [(offset, bytes), _] = pool.raw_primary_store().span_slots_for_test();
            let file = fixture.member();
            file.write_all_at(&[bytes[0] ^ 1], offset).unwrap();
            file.sync_data().unwrap();
            assert!(pool.join_host_body_refill(work).is_err());
            file.write_all_at(&bytes, offset).unwrap();
            file.sync_data().unwrap();
        } else if revoke {
            let copies = pool.raw_primary_store().test_hosted_span_copies();
            host.disconnect();
            assert!(work.run().is_err());
            assert_eq!(pool.raw_primary_store().test_hosted_span_copies(), copies);
            drop(work);
        } else {
            drop(work);
        }
        assert!(pool.mutation_requires_reopen());
        assert_eq!(pool.raw_member_next_records(), before);
        assert!(pool.put_with_receipt(IoClass::Data, key(b"fenced after lost refill"), b"absent").is_err());
        drop(pool);
        let cold = fixture.reopen().unwrap();
        assert_eq!(cold.get_with_current_receipt(IoClass::Metadata, Pool::canonical_root_key()).unwrap().unwrap().0,
            b"unchanged canonical root for hosted physical placement tests");
    }
}

#[test]
fn price_a_full_host_graph_once_and_preserve_every_receipt_boundary() {
    let (_fixture, pool) = Fixture::new();
    let leaf = [0x9a; 512];
    let leaves = std::array::from_fn::<_, { Pool::HOST_FILE_LEAVES }, _>(|i| {
        (key(&[0x01, i as u8]), &leaf[..1 + i])
    });
    let parents = std::array::from_fn::<_, GRAPH_PARENTS, _>(|i| {
        PrepublicationParent { key: key(&[0x02, i as u8]), leaves: i..i + 1 }
    });
    assert!(pool.fresh_graph_names(&leaves, &parents, &[0]));
    let mut alias = leaves;
    alias[7].0 = parents[0].key;
    assert!(!pool.fresh_graph_names(&alias, &parents, &[0]));
    let first = pool.next_placement_receipt_generation;
    let credit = pool.batch_member_credit_at(IoClass::Data, &[0], GRAPH_OBJECTS, false, true).unwrap();
    let (receipts, graph) = pool.plan_host_graph(IoClass::Data, &[0], credit, &leaves, &parents, |i, rows| {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].generation, first + i as u64);
        assert_eq!(rows[0].checksum, crate::store::checksum64(leaves[i].1));
        rows[0].generation.to_le_bytes().to_vec()
    }).unwrap().unwrap();
    let mut slots = [(ObjectKey::default(), &[][..], &[][..]); GRAPH_OBJECTS];
    let rows = graph.rows(&receipts, &leaves, &mut slots);
    assert_eq!(rows.len(), GRAPH_OBJECTS);
    for (i, &(name, payload, wire)) in rows.iter().enumerate() {
        assert_eq!(receipts[i].object_key, name);
        assert_eq!(receipts[i].generation, first + i as u64);
        assert_eq!(receipts[i].encode().unwrap().as_slice(), wire);
        assert_eq!(PlacementReceipt::decode(wire).unwrap(), receipts[i]);
        if i < leaves.len() {
            assert_eq!((name, payload), leaves[i]);
        } else {
            let at = i - leaves.len();
            assert_eq!(name, parents[at].key);
            assert_eq!(payload, &(first + at as u64).to_le_bytes());
        }
        assert!(pool.raw_primary_store().location_of(name).is_none());
    }
    assert_eq!(pool.next_placement_receipt_generation, first);
}

#[test]
fn strict_prefix_declines_duplicate_names_without_staging_on_either_side_of_inline_size() {
    let (fixture, mut pool) = Fixture::new();
    pool.put_with_receipt(IoClass::Data, key(b"advance ordinary stop"), b"occupied").unwrap();
    // Settle the ordinary setup write. An open group would refuse the
    // hosted frontier before the Store could check any duplicate names.
    pool.sync_all().unwrap();
    let mut keys = Vec::new();
    for i in 0..4_u64 { keys.push(key(&i.to_le_bytes())); }
    let bodies: &[u8] = b"body";
    let wire: &[u8] = b"wire";
    for count in [1, 3] {
        let mut rows: Vec<_> = keys[..count].iter().map(|&name| (name, bodies, wire)).collect();
        rows.push((keys[0], bodies, wire));
        let bytes = (rows.len() * 2) as u64 * LocalObjectStore::checked_record_total_len_u64(4);
        let store = pool.raw_primary_store_mut();
        let first = store.raw_member_next_record().unwrap();
        let start = store.host_prefix_offset(bytes).unwrap();
        let selected = store.test_hosted_span_copies();
        for &(name, _, _) in &rows {
            assert_ne!(name, Pool::canonical_root_key());
            assert!(!crate::is_pool_placement_scan_internal_key(name));
            assert!(store.raw_body_slots_available(name, placement_receipt_object_key(name)));
        }
        assert!(store.stage_host_prefix(start, bytes, first, &rows).is_err());
        assert_eq!(store.raw_member_next_record(), Some(first));
        assert_eq!(store.host_prefix_offset(bytes), Some(start));
        assert_eq!(store.test_hosted_span_copies(), selected);
        assert!(rows.iter().all(|&(key, _, _)| store.location_of(key).is_none()
            && store.location_of(placement_receipt_object_key(key)).is_none()));
        let mut zero = [0xff; crate::record_wire::RECORD_HEADER_LEN];
        fixture.member().read_exact_at(&mut zero, start).unwrap();
        assert_eq!(zero, [0; crate::record_wire::RECORD_HEADER_LEN]);
    }
    assert!(!pool.mutation_requires_reopen());
    pool.put_with_receipt(IoClass::Data, keys[0], b"still writable").unwrap();
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn disjoint_install_closes_admission_not_a_bound_read() {
    use crate::store::{HostedPair, HostedWitness};
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let name = key(b"first immutable body");
    let sibling = key(b"sibling independent install");
    let bytes = b"selected before sibling";
    let mut first = pool.post_host_body(&host, IoClass::Data, name, bytes).unwrap().unwrap();
    finish(&mut pool, &mut first);
    drop(first);
    let source = Arc::new(pool.hosted_member_source().unwrap().unwrap());
    let raw = &source.raw;
    let pair = raw.receipt_pair(name, placement_receipt_object_key(name)).unwrap();
    let mut read = source.pin_hosted().unwrap();
    assert!(matches!(read.post(&host, name, None).unwrap(), HostedMemberPost::Posted));
    await_completion(read.readiness().unwrap());
    // Leave the provider result uncollected until the second selector
    // is durable. Waiting on another READ here would deadlock at width one.
    let mut next = pool.post_host_body(&host, IoClass::Data, sibling, b"other").unwrap().unwrap();
    finish(&mut pool, &mut next);
    drop(next);
    assert!(!source.hosted_generation_current());
    assert!(source.pin_hosted().is_none());
    assert!(matches!(raw.hosted_pair(sibling, placement_receipt_object_key(sibling)).unwrap(), HostedPair::Pending));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let result = loop {
        assert!(std::time::Instant::now() < deadline);
        if let Some(record) = read.collect().unwrap() { break record; }
        if let Some(fd) = read.readiness() { await_completion(fd); }
    };
    assert_eq!(result.bytes(), bytes);
    assert!(matches!(read.post(&host, sibling, None).unwrap(), HostedMemberPost::Busy));
    drop(read);
    assert!(source.hosted_matches(result.stamp()).unwrap());
    assert_eq!(host.read_terminals(), (1, 0));
    let mut changed = pair;
    changed.1.sequence += 1;
    assert!(matches!(raw.confirm_hosted(changed, None).unwrap(), HostedWitness::Changed));
    let now = pool.hosted_member_source().unwrap().unwrap();
    assert!(!now.hosted_matches(result.stamp()).unwrap());
    assert!(now.raw.pin_shared().is_some());
    drop(result);
    host.retire().unwrap();
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn volume_retains_the_exact_member_response_until_consumption() {
    use std::time::Instant;
    for copies in [1, 2] {
        let (fixture, mut pool) = Fixture::with_members(copies);
        let key = key(b"volume read custody");
        let bytes = [0x73; 4096];
        let (_, receipt) = pool.put_with_receipt(IoClass::Data, key, &bytes).unwrap();
        pool.sync_all().unwrap();
        let host = fixture.host(&pool);
        for valid in [true, false, true] {
            let mut digest = receipt.payload_digest;
            if !valid { digest[0] ^= 1; }
            let input = pool.bind_hosted_volume_payloads(copies == 2,
                &[(key, digest, bytes.len() as u64)]).unwrap().unwrap();
            // Leave no image slot: the last port now owns the frame
            // throughout scatter, even on a single-worker mirror.
            let mut held = Vec::new();
            while let Some(grant) = host.reserve_read_result() { held.push(grant); }
            let before = host.read_terminals().0;
            let mut delivered = false;
            let result = input.read(&host, Instant::now() + Duration::from_secs(10), |index, payload| {
                assert!(valid && !delivered);
                assert_eq!(index, 0);
                assert_eq!(payload, bytes);
                assert!(host.reserve(Lane::Read).unwrap().is_none());
                delivered = true;
                Ok::<_, StoreError>(())
            });
            assert_eq!(result.is_ok(), valid);
            assert_eq!(delivered, valid);
            assert_eq!(host.read_terminals().0 - before, if valid { u64::from(copies) } else { 1 });
            assert!(host.reserve(Lane::Read).unwrap().is_some());
            assert!(!host.lost());
        }
        host.retire().unwrap();
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn adjacent_read_checks_every_frame_and_the_manifest_generation() {
    for separate in [false, true] { check_joined_read(separate); }
}

fn check_joined_read(separate: bool) {
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let leaf = key(b"one leaf");
    let parent = key(b"one manifest");
    let payload = b"verified one-leaf bytes";
    let generation = if separate {
        let (_, receipt) = pool.put_with_receipt(IoClass::Data, leaf, payload).unwrap();
        // Larger than a short image. No transfer can span this gap.
        let gap = vec![0x42; crate::host_io::MAX_IMAGE];
        pool.put_with_receipt(IoClass::Data, key(b"other file"), &gap).unwrap();
        pool.put_with_receipt(IoClass::Data, parent, &receipt.generation.to_le_bytes()).unwrap();
        let first = pool.raw_primary_store().location_of(leaf).unwrap();
        let last = pool.raw_primary_store().location_of(parent).unwrap();
        assert!(last.payload_offset.abs_diff(first.payload_offset) > gap.len() as u64);
        receipt.generation
    } else {
        let mut body = pool.post_host_file_batch(&host, &[(leaf, payload.as_slice())], parent, 1 << 20,
            |rows| rows[0].generation.to_le_bytes().to_vec()).unwrap().unwrap();
        await_worker(&body);
        let receipts = pool.collect_host_graph(&mut body).unwrap().unwrap();
        assert_eq!(receipts.len(), 2);
        receipts[0].generation
    };
    let size = payload.len() as u64;
    let keys = [leaf, placement_receipt_object_key(leaf), parent, placement_receipt_object_key(parent)];
    let offsets = keys.map(|key| pool.raw_primary_store().location_of(key).unwrap().payload_offset);
    let source = Arc::new(pool.hosted_member_source().unwrap().unwrap());
    let file = fixture.member();
    for corrupt in [None, Some(0), Some(1), Some(2), Some(3), None] {
        let mut original = [0];
        if let Some(slot) = corrupt {
            file.read_exact_at(&mut original, offsets[slot]).unwrap();
            file.write_all_at(&[original[0] ^ 1], offsets[slot]).unwrap();
        }
        let mut read = source.pin_hosted().unwrap();
        let space = host.reserve_read_result().unwrap();
        let before = host.read_terminals();
        assert!(matches!(read.post_parent(&host, parent, 8, leaf, size, &space).unwrap(), HostedMemberPost::Posted));
        let mut slot = Some(space);
        let result = loop {
            if let Some(fd) = read.readiness() { await_completion(fd); }
            match read.collect_paid(&mut slot) {
                Ok(None) => continue,
                result => break result,
            }
        };
        assert_eq!(host.read_terminals(), (before.0 + 1, before.1));
        if matches!(corrupt, Some(2 | 3)) {
            assert!(result.is_err(), "damaged parent exposed");
        } else {
            let mut record = result.unwrap().unwrap();
            assert_eq!(record.bytes(), generation.to_le_bytes());
            assert_eq!(record.leaf_hint(), Some(leaf));
            assert!(record.observed_identity().is_none());
            assert!(read.select_leaf(&mut record, parent, (generation, size)).is_err());
            assert!(read.select_leaf(&mut record, leaf, (generation + 1, size)).is_err());
            assert_eq!(record.bytes(), generation.to_le_bytes());
            let selected = read.select_leaf(&mut record, leaf, (generation, size));
            if corrupt.is_some() {
                assert!(selected.is_err(), "damaged leaf exposed");
                assert_eq!(record.bytes(), generation.to_le_bytes());
            } else {
                selected.unwrap();
                assert_eq!(record.bytes(), payload);
                assert!(source.hosted_matches(record.stamp()).unwrap());
                struct Joined(HostedMemberRecord);
                impl crate::host_io::ReadBacking for Joined {
                    fn window(&self) -> std::io::Result<crate::host_io::ReadWindow<'_>> {
                        self.0.payload_window()?.restrict(3..8)
                    }
                }
                assert!(record.payload_window().unwrap().restrict(0..payload.len() + 1).is_err());
                let mut window = host.project(Joined(record)).unwrap().unwrap();
                await_completion(window.readiness());
                let bytes = window.poll().unwrap().expect("lost window");
                assert_eq!(bytes.bytes(), &payload[3..8]);
                assert_eq!(host.read_terminals(), (before.0 + 1, before.1 + 1));
            }
        }
        if let Some(slot) = corrupt { file.write_all_at(&original, offsets[slot]).unwrap(); }
    }
    host.retire().unwrap();
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn funded_group_returns_write_port_while_barrier_is_unavailable() {
    for abandon in [false, true] {
        let (fixture, mut pool) = Fixture::new();
        let host = fixture.host(&pool);
        let barrier = host.reserve(Lane::Barrier).unwrap().unwrap();
        assert!(host.reserve(Lane::Barrier).unwrap().is_none());
        let leaf = key(b"group A leaf");
        let a = key(b"group A manifest");
        let b = key(b"group B sparse manifest");
        let leaves = [(leaf, &b"group leaf"[..])];
        let parents = [PrepublicationParent { key: a, leaves: 0..1 }, PrepublicationParent { key: b, leaves: 1..1 }];
        let encode = |i: usize, rows: &[PrepublicationLeaf]| {
            assert_eq!(rows.len(), usize::from(i == 0));
            vec![i as u8; 32]
        };
        let start = pool.raw_member_next_records();
        let next = pool.next_placement_receipt_generation;
        let write = host.write_terminals();
        assert!(pool.post_host_file_group(&host, &leaves, &parents, &[2 << 20, 0], encode).unwrap().is_none());
        assert!(pool.post_host_file_group(&host, &leaves, &parents, &[0, 2 << 20], encode).unwrap().is_none());
        let too_wide = [(leaf, &b"group leaf"[..]), (key(b"group B leaf"), &b"second leaf"[..])];
        let too_many = [PrepublicationParent { key: a, leaves: 0..1 }, PrepublicationParent { key: b, leaves: 1..2 }];
        let Err(error) = pool.post_host_file_group(&host, &too_wide, &too_many, &[1 << 20; 2],
            |_, _| vec![0; 32]) else { panic!("a prefix-only group must wait for BARRIER"); };
        let prefix_wait = FileBodyWait::from_error(&error).expect("not a geometry decline");
        assert!(!prefix_wait.ready(&host).unwrap(), "idle WRITE cannot carry the oversized delta");
        assert_eq!(pool.next_placement_receipt_generation, next);
        assert_eq!(host.write_terminals(), write);
        let mut group = pool.post_host_file_group(&host, &leaves, &parents, &[1 << 20; 2], encode).unwrap().unwrap();
        let rows = locations(&group);
        assert_eq!(rows.len(), 6);
        await_completion(group.install_readiness().unwrap());
        assert!(pool.collect_host_graph(&mut group).unwrap().is_none());
        assert!(group.completion_readiness().is_none());
        assert_eq!(host.write_terminals(), (write.0, write.1 + 1));
        let write_port = host.reserve(Lane::Write).unwrap().expect("returned original WRITE port");
        drop(write_port);
        assert!(host.transactions().installing());
        assert!(pool.try_host_checkpoint(&host, None).is_none());
        invisible(&pool, &rows);
        assert_eq!(pool.raw_member_next_records(), start);
        drop(barrier);
        if abandon {
            drop(group);
            assert!(pool.mutation_requires_reopen());
            invisible(&pool, &rows);
        } else {
            assert!(pool.collect_host_graph(&mut group).unwrap().is_none());
            for choice in [false, false, true] {
                await_worker(&group);
                let joined = pool.collect_host_graph(&mut group).unwrap();
                assert_eq!(joined.is_some(), choice);
                if let Some(joined) = joined {
                    assert_eq!(joined.iter().map(|r| r.object_key).collect::<Vec<_>>(), [leaf, a, b]);
                } else {
                    invisible(&pool, &rows);
                }
            }
            drop(group);
            assert_eq!(host.write_terminals(), (write.0, write.1 + 1));
            drop(pool);
            let cold = fixture.reopen().unwrap();
            assert_eq!(cold.get_with_current_receipt(IoClass::Data, a).unwrap().unwrap().0, vec![0; 32]);
            assert_eq!(cold.get_with_current_receipt(IoClass::Data, b).unwrap().unwrap().0, vec![1; 32]);
        }
    }
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn file_port_refusal_changes_neither_frontier_nor_provider_custody() {
    let (fixture, mut pool) = Fixture::new();
    let host = fixture.host(&pool);
    let barrier = host.reserve(Lane::Barrier).unwrap().unwrap();
    let write = host.reserve(Lane::Write).unwrap().unwrap();
    let before = pool.raw_member_next_records();
    let generation = pool.next_placement_receipt_generation;
    let parent = key(b"port wait solo manifest");
    assert!(pool.post_host_file_batch(&host, &[], parent, 0, |_| vec![1; 32]).unwrap().is_none());
    let Err(error) = pool.post_host_file_batch(&host, &[], parent, 1 << 20, |_| vec![1; 32]) else {
        panic!("a fitting solo prefix must return its blocked port");
    };
    let solo = FileBodyWait::from_error(&error).unwrap();
    let parents = [PrepublicationParent { key: parent, leaves: 0..0 },
        PrepublicationParent { key: key(b"port wait sibling manifest"), leaves: 0..0 }];
    let Err(error) = pool.post_host_file_group(&host, &[], &parents, &[1 << 20; 2], |_, _| vec![2; 32]) else {
        panic!("both group routes must report a port wait");
    };
    let group = FileBodyWait::from_error(&error).unwrap();
    assert!(!solo.ready(&host).unwrap() && !group.ready(&host).unwrap());
    assert_eq!(pool.raw_member_next_records(), before);
    assert_eq!(pool.next_placement_receipt_generation, generation);
    assert!(!host.transactions().installing());
    drop(write);
    assert!(!solo.ready(&host).unwrap() && group.ready(&host).unwrap());
    drop(barrier);
    assert!(solo.ready(&host).unwrap());
    let mut body = pool.post_host_file_batch(&host, &[], parent, 1 << 20, |_| vec![1; 32]).unwrap().unwrap();
    await_worker(&body);
    assert_eq!(pool.collect_host_body(&mut body).unwrap().unwrap().object_key, parent);
}

#[test]
#[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
fn canonical_reuse_must_observe_each_copy_before_first_choice() {
    use std::os::fd::AsRawFd;
    for (count, damage) in [(1u8, false), (2, false), (1, true), (2, true)] {
        let (fixture, mut pool) = Fixture::with_members(count);
        assert!(pool.warm_host_body(2 << 20).unwrap());
        let host = fixture.host(&pool);
        let dep = key(b"immutable dependency of two successive roots");
        let data = b"shared row";
        let mut prefix = pool.post_host_file_batch(&host, &[], dep, 1 << 20, |_| data.to_vec()).unwrap().unwrap();
        let receipt = loop {
            await_worker(&prefix);
            if let Some(result) = pool.collect_host_body(&mut prefix).unwrap() { break result; }
        };
        drop(prefix);
        let canonical = Pool::canonical_root_key();
        let prior = pool.get_with_current_receipt(IoClass::Metadata, canonical).unwrap().unwrap();
        let next = b"next root using the existing immutable pair";
        let protection = if count == 1 { crate::pool::CheckpointProtection::Selected }
            else { crate::pool::CheckpointProtection::MirrorInventory { predecessor: prior.1.payload_digest } };
        let turn = host.transactions().try_checkpoint().unwrap();
        let price = pool.data_object_append_cost(next.len() as u64).unwrap();
        let draw = price + pool.data_object_append_cost(data.len() as u64).unwrap();
        let calls = ROOT_PLACEMENTS.get();
        let entries = [(dep, data.as_slice())];
        let funded = pool.fund_checkpoint(&entries, next.len(), CheckpointBudget::Combined(1 << 20))
            .unwrap().expect("funded raw checkpoint");
        let (mut job, charge) = funded.post_host_checkpoint(&turn, protection, |_| next.to_vec()).unwrap().unwrap();
        assert_eq!(charge, (count == 1).then_some(CheckpointCharge { all_new: draw, next_root: price }));
        assert_eq!(ROOT_PLACEMENTS.get() - calls, 1);
        let fd = job.readiness().as_raw_fd();
        // Both normal work lanes may be full. No resubmission or work
        // from the foreground accounts is required to complete the cut.
        let read = host.reserve(Lane::Read).unwrap().unwrap();
        let write = host.reserve(Lane::Write).unwrap().unwrap();
        let last = usize::from(count - 1);
        let file = OpenOptions::new().read(true).write(true).open(&fixture.config.devices[last].path).unwrap();
        let offset = pool.devices[last].store().location_of(placement_receipt_object_key(dep)).unwrap().payload_offset;
        let mut saved = [0u8];
        file.read_exact_at(&mut saved, offset).unwrap();
        if damage {
            // Corrupt only the final member *after* initial validation,
            // before collecting prepare. The first choice is still withheld.
            file.write_all_at(&[saved[0] ^ 1], offset).unwrap();
            file.sync_data().unwrap();
        }
        for _ in 0..(2 * count - 1) {
            await_completion(job.readiness());
            assert!(!pool.collect_host_checkpoint(&mut job).unwrap());
            assert_eq!(job.readiness().as_raw_fd(), fd);
            assert!(host.reserve(Lane::Barrier).unwrap().is_none());
        }
        await_completion(job.readiness());
        if damage {
            assert!(pool.collect_host_checkpoint(&mut job).is_err());
            assert!(pool.mutation_requires_reopen() && host.lost());
            // Restore just the damaged prior byte for the cold selector check.
            file.write_all_at(&saved, offset).unwrap();
            file.sync_data().unwrap();
        } else {
            assert!(!pool.collect_host_checkpoint(&mut job).unwrap());
            for i in 1..=count {
                assert_eq!(job.readiness().as_raw_fd(), fd);
                await_completion(job.readiness());
                assert_eq!(pool.collect_host_checkpoint(&mut job).unwrap(), i == count);
            }
        }
        drop((job, turn, read, write, host, pool));
        let cold = fixture.reopen().unwrap();
        let selected = cold.get_with_current_receipt(IoClass::Metadata, canonical).unwrap().unwrap();
        if damage { assert_eq!(selected, prior); }
        else { assert_eq!(selected.0.as_slice(), next); }
        assert_eq!(cold.get_with_current_receipt(IoClass::Data, dep).unwrap().unwrap(), (data.to_vec(), receipt));
    }
}
