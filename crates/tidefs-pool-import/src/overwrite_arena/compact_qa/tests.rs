// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::overwrite_arena::host::{Lane, Pending, Status, Ticket};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::{
    os::unix::fs::DirBuilderExt,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};
use tidefs_canonical_frame::overwrite_arena::{
    compact::{Allocation, VIEW_SLOT},
    SELECTOR_OFFSETS,
};

const ID: Identity = Identity {
    pool: [11; 16],
    member: [22; 16],
};
const DATASET: DatasetId = DatasetId([33; 16]);
const KEY: [u8; 32] = [44; 32];
const CHILD: &str = "overwrite_arena::compact_qa::tests::child";
const GRAINS: u64 = 8;

fn fixture(dir: &Path) -> Choice {
    for each in ["locks", "sockets"] {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(dir.join(each))
            .unwrap();
    }
    super::fixture::create(&dir.join("member"), ID, DATASET, &KEY, GRAINS, false, false).unwrap()
}

fn owner(dir: &Path) -> Result<Member> {
    admit(&dir.join("member"), &dir.join("locks"), ID)
}

fn submit(dir: &Path, member: &Member, epoch: u64) -> Pending {
    let bytes = vec![b'X'; GRAIN_BYTES as usize];
    let body = host::buffer(Some(&bytes)).unwrap();
    let ticket = Ticket {
        identity: ID,
        serial: 1,
        birth: (epoch, 1),
        grain: 3,
        digest: *blake3::hash(&bytes).as_bytes(),
    };
    let custody = member.guard(FlockOperation::NonBlockingLockShared).unwrap();
    host::submit(
        &dir.join("sockets"),
        Lane::Write,
        ticket,
        &member.file,
        &custody,
        &body,
    )
    .unwrap()
}

fn submit_pair(dir: &Path, member: &Member, epoch: u64) -> Pending {
    let left = vec![b'X'; GRAIN_BYTES as usize];
    let right = vec![b'Y'; GRAIN_BYTES as usize];
    let body = host::pair_buffer([&left, &right]).unwrap();
    let tickets = [left, right]
        .each_ref()
        .map(|bytes| *blake3::hash(bytes).as_bytes());
    let tickets = std::array::from_fn(|i| Ticket {
        identity: ID,
        serial: i as u64 + 1,
        birth: (epoch, i as u64 + 1),
        grain: i as u64 + 3,
        digest: tickets[i],
    });
    let custody = member.guard(FlockOperation::NonBlockingLockShared).unwrap();
    host::submit_pair(&dir.join("sockets"), tickets, &member.file, &custody, &body).unwrap()
}

fn wait_path(path: &Path) {
    let end = Instant::now() + Duration::from_secs(3);
    while !path.exists() {
        assert!(
            Instant::now() < end,
            "missing disposable test event {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn child_process(role: &str, dir: &Path) -> Process {
    Process(
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", CHILD, "--nocapture"])
            .env("TIDEFS_TEST_COMPACT_ROLE", role)
            .env("TIDEFS_TEST_COMPACT_DIR", dir)
            .spawn()
            .unwrap(),
    )
}

#[test]
#[ignore = "subprocess for disposable compact custody tests"]
fn child() {
    let Ok(role) = std::env::var("TIDEFS_TEST_COMPACT_ROLE") else {
        return;
    };
    let dir = PathBuf::from(std::env::var_os("TIDEFS_TEST_COMPACT_DIR").unwrap());
    let sockets = &dir.join("sockets");
    let locks = &dir.join("locks");
    match role.as_str() {
        "compact-worker" => host::serve_compact_test_lane(sockets, locks, &dir).unwrap(),
        "ordinary-worker" => host::serve(sockets, locks, Lane::Write, 2, 1).unwrap(),
        "owner" => {
            let mut member = owner(&dir).unwrap();
            let head = member.begin_epoch(&KEY).unwrap();
            assert_eq!(head.root.epoch, 2);
            let posted = submit_pair(&dir, &member, head.root.epoch);
            wait_path(&dir.join("started"));
            drop(posted);
            File::create(dir.join("abandoned")).unwrap();
            wait_path(&dir.join("unexpected-release"));
        }
        _ => panic!("unknown disposable test role"),
    }
}

fn snapshot(file: &File) -> Vec<[u8; FRAME_BYTES]> {
    SELECTOR_OFFSETS
        .into_iter()
        .chain((0..VIEW_SLOT).map(|slot| Geometry::page_offset(slot).unwrap()))
        .map(|offset| {
            let mut frame = [0; FRAME_BYTES];
            file.read_exact_at(&mut frame, offset).unwrap();
            frame
        })
        .collect()
}

fn assert_body(file: &File, grain: u64, byte: u8) {
    let mut body = vec![0; GRAIN_BYTES as usize];
    file.read_exact_at(&mut body, DATA_START + grain * GRAIN_BYTES)
        .unwrap();
    assert!(body.iter().all(|&b| b == byte), "grain {grain}");
}

#[test]
#[ignore = "requires root on a named disposable Linux guest"]
fn owner_death_cannot_replace_claim_while_abandoned_pair_holds_provider() {
    assert_eq!(rustix::process::geteuid().as_raw(), 0);
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    fixture(dir);
    let _worker = child_process("compact-worker", dir);
    wait_path(&dir.join("sockets/arena-write.sock"));
    let mut old = child_process("owner", dir);
    wait_path(&dir.join("abandoned"));
    let path = dir.join("member");
    let file = File::open(&path).unwrap();
    let record = dir.join("locks").join(hex_uuid(&ID.pool));
    let old_inode = record.metadata().unwrap().ino();
    let before = snapshot(&file);
    assert_body(&file, 3, 0);
    assert_body(&file, 4, 0);
    assert!(
        matches!(owner(dir), Err(ImportError::AlreadyImported { pool_uuid }) if pool_uuid == ID.pool)
    );
    old.0.kill().unwrap();
    assert!(!old.0.wait().unwrap().success());
    assert!(
        matches!(owner(dir), Err(ImportError::MemberIoInFlight { pool_uuid }) if pool_uuid == ID.pool)
    );
    assert_eq!(record.metadata().unwrap().ino(), old_inode);
    assert_eq!(snapshot(&file), before);
    assert_body(&file, 3, 0);
    assert_body(&file, 4, 0);
    File::create(dir.join("release")).unwrap();
    let limit = Instant::now() + Duration::from_secs(3);
    let mut fresh = loop {
        match owner(dir) {
            Ok(owner) => break owner,
            Err(ImportError::MemberIoInFlight { .. }) if Instant::now() < limit => {
                thread::sleep(Duration::from_millis(5))
            }
            Err(error) => panic!("compact takeover after worker exit: {error}"),
        }
    };
    assert_ne!(record.metadata().unwrap().ino(), old_inode);
    assert_body(&file, 3, b'X');
    assert_body(&file, 4, b'Y');
    let (selected, state, retained) = fresh.recover(&KEY).unwrap();
    assert_eq!(selected.winner.choice().root.epoch, 2);
    assert_eq!(selected.winner.choice().root.slot, BANK_PAGES as u64);
    assert_eq!(state.allocations[3..5], [Allocation::default(); 2]);
    assert_eq!(state.mappings, retained.mappings);
    let next = fresh.begin_epoch(&KEY).unwrap();
    assert_eq!(
        (next.generation, next.root.epoch, next.root.slot),
        (4, 3, 0)
    );
    let (reopened, live, view) = fresh.recover(&KEY).unwrap();
    assert_eq!(
        (reopened.winner.choice(), reopened.repair_mask, live, view),
        (next, 0, state, retained)
    );
    for (grain, byte) in (0..3).zip(*b"ABC") {
        assert_body(&file, grain, byte);
    }
    assert_body(&file, 3, b'X');
    assert_body(&file, 4, b'Y');
    fresh.finish().unwrap();
    assert!(!record.exists());
}

#[test]
#[ignore = "requires root on a named disposable Linux guest"]
fn ordinary_import_and_host_lane_refuse_private_compact_stamp() {
    assert_eq!(rustix::process::geteuid().as_raw(), 0);
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let old = fixture(dir);
    let path = dir.join("member");
    let locks = dir.join("locks");
    let file = File::open(&path).unwrap();
    let before = snapshot(&file);
    for read_only in [true, false] {
        assert!(crate::overwrite_arena::admit(&path, &locks, ID, read_only).is_err());
        assert!(
            crate::pool_import_owned_for_filesystem_mount(&[path.clone()], &locks, read_only)
                .is_err()
        );
    }
    assert!(!locks.join(hex_uuid(&ID.pool)).exists());
    let _worker = child_process("ordinary-worker", dir);
    wait_path(&dir.join("sockets/arena-write.sock"));
    let mut member = owner(dir).unwrap();
    let pending = submit(dir, &member, old.root.epoch);
    let readiness = pending.readiness();
    let mut events = [PollFd::new(&readiness, PollFlags::IN)];
    assert_eq!(
        poll(
            &mut events,
            Some(&Timespec {
                tv_sec: 3,
                tv_nsec: 0
            })
        )
        .unwrap(),
        1
    );
    assert!(matches!(pending.poll().unwrap(), Some(Status::Failed(_))));
    assert_body(&file, 3, 0);
    assert_eq!(snapshot(&file), before);
    let retained = member.guard(FlockOperation::NonBlockingLockShared).unwrap();
    assert!(
        matches!(member.begin_epoch(&KEY), Err(ImportError::MemberIoInFlight { pool_uuid }) if pool_uuid == ID.pool)
    );
    assert_eq!(snapshot(&file), before);
    drop(retained);
    assert_eq!(member.begin_epoch(&KEY).unwrap().root.epoch, 2);
    member.finish().unwrap();
}

#[cfg(feature = "compact-arena-qa")]
#[test]
fn census_checks_selected_delta_without_repairing_media() {
    let scratch = tempfile::tempdir().unwrap();
    let base = scratch.path().join("base");
    let delta = scratch.path().join("delta");
    super::fixture::create(&base, ID, DATASET, &KEY, GRAINS, false, false).unwrap();
    let tip = super::fixture::create(&delta, ID, DATASET, &KEY, GRAINS, true, false).unwrap();
    assert_eq!(census(&base, ID, DATASET, &KEY).unwrap(), [2, 8, 3, 5, 0, 0, 1, 1]);
    let delta_file = OpenOptions::new().read(true).write(true).open(&delta).unwrap();
    let exact = snapshot(&delta_file);
    assert_eq!(census(&delta, ID, DATASET, &KEY).unwrap(), [3, 8, 3, 4, 1, 1, 2, 1]);
    assert_eq!(snapshot(&delta_file), exact);
    assert!(census(&delta, ID, DATASET, &[0; 32]).is_err());

    let before = snapshot(&File::open(base).unwrap());
    delta_file.write_all_at(&before[2], SELECTOR_OFFSETS[2]).unwrap();
    assert!(census(&delta, ID, DATASET, &KEY).is_err());
    assert_eq!(snapshot(&delta_file)[2], before[2]);
    delta_file.write_all_at(&exact[2], SELECTOR_OFFSETS[2]).unwrap();

    let slot = Geometry::page_offset(tip.root.slot).unwrap();
    delta_file.write_all_at(&[0], slot).unwrap();
    assert!(census(&delta, ID, DATASET, &KEY).is_err());
    assert_eq!(&snapshot(&delta_file)[..3], &exact[..3]);
}
