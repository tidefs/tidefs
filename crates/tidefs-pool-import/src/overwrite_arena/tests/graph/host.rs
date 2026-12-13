// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::overwrite_arena::{host::serve_test_lane, writer::{Dispatch, HostOutcome, PendingPlacement,
    PendingRead, ReadAdmission, ReadReply, ReadView, Writer}};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::{os::{fd::BorrowedFd, unix::fs::DirBuilderExt}, path::PathBuf,
    process::{Child, Command}, thread, time::{Duration, Instant}};

const ID_B: Identity = Identity { pool: [0x33; 16], member: [0x22; 16] };
const A: (InodeKey, u64) = (InodeKey(2, 1), 0);
const B: (InodeKey, u64) = (InodeKey(3, 1), 0);

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn await_event(fd: BorrowedFd<'_>) {
    let timeout = Timespec { tv_sec: 4, tv_nsec: 0 };
    assert_eq!(poll(&mut [PollFd::new(&fd, PollFlags::IN)], Some(&timeout)).unwrap(), 1);
}

fn await_path(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !path.exists() {
        assert!(Instant::now() < deadline, "timed out waiting for {path:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn place(writer: &mut Writer, sockets: &Path, key: (InodeKey, u64), fill: u8) -> Option<PendingPlacement> {
    let placement = writer.reserve(key, vec![fill; GRAIN_BYTES as usize].into_boxed_slice()).unwrap().unwrap();
    match placement.submit(sockets) {
        Dispatch::Posted(pending) => Some(pending),
        Dispatch::Unsent(_, error) => panic!("placement was not submitted: {error}"),
    }
}

fn collect(writer: &mut Writer, mut pending: Option<PendingPlacement>) -> Option<Locator> {
    await_event(pending.as_ref().unwrap().readiness());
    match PendingPlacement::poll(&mut pending).unwrap().expect("terminal placement") {
        HostOutcome::Terminal(completion) => Some(writer.collect(completion).unwrap().unwrap()),
        HostOutcome::Busy(completion) => {
            assert!(writer.collect(completion).unwrap().is_none());
            None
        }
    }
}

fn read(writer: &mut Writer, sockets: &Path, key: (InodeKey, u64), expected: u8) {
    let ReadAdmission::Ready(work) = writer.reserve_read(ReadView::Live, key, 5..7).unwrap() else { panic!("read admission refused") };
    let mut pending = match work.submit(sockets) {
        Dispatch::Posted(pending) => Some(pending), Dispatch::Unsent(_, error) => panic!("read submission: {error}"),
    };
    await_event(pending.as_ref().unwrap().readiness());
    let HostOutcome::Terminal(completion) = PendingRead::poll(&mut pending).unwrap().expect("terminal read") else { panic!("read should not wait") };
    let ReadReply::Bytes(reply) = writer.collect_read(completion).unwrap() else { panic!("read returned no bytes") };
    assert_eq!(reply.bytes(), &[expected; 2]);
}

const TEST_NAME: &str = "overwrite_arena::tests::graph::host::child";
fn start(role: &str, directory: &Path) -> Process {
    Process(Command::new(std::env::current_exe().unwrap()).args(["--ignored", "--exact", TEST_NAME, "--nocapture"])
        .env("TIDEFS_TEST_ARENA_ROLE", role).env("TIDEFS_TEST_ARENA_DIR", directory)
        .spawn().unwrap())
}

fn owner(directory: &Path, identity: Identity, file: &str) -> Writer {
    let mut member = Some(admit(&directory.join(file).join("member"), &directory.join("locks"), identity, false).unwrap());
    Writer::start(&mut member, &KEY).unwrap()
}

#[test]
#[ignore = "subprocess for the disposable root-only host handoff test"]
fn child() {
    let Ok(role) = std::env::var("TIDEFS_TEST_ARENA_ROLE") else { return; };
    let directory = PathBuf::from(std::env::var_os("TIDEFS_TEST_ARENA_DIR").unwrap());
    let sockets = directory.join("sockets");
    match role.as_str() {
        "write" => serve_test_lane(&sockets, &directory.join("locks"), ID.pool, &directory).unwrap(),
        "owner" => {
            let mut writer = owner(&directory, ID, "a");
            let stalled = place(&mut writer, &sockets, A, 61);
            await_path(&directory.join("started"));
            // Fixed host and Pool caps: reject a second in the same lane,
            // but another file in the same Pool still reads via READ.
            let second = place(&mut writer, &sockets, B, 62);
            assert!(collect(&mut writer, second).is_none());
            read(&mut writer, &sockets, B, 5);
            File::create(directory.join("owner-ready")).unwrap();
            // Keep the first request posted until the harness kills us.
            assert!(stalled.is_some());
            await_path(&directory.join("unexpected-release"));
        }
        _ => panic!("invalid host test role"),
    }
}

#[test]
#[ignore = "requires disposable Linux root and the exact tidefs-arena-host binary"]
fn two_pool_processes_share_lanes_and_owner_death_keeps_write_custody() {
    assert_eq!(rustix::process::geteuid().as_raw(), 0);
    let binary = std::env::var_os("TIDEFS_TEST_ARENA_HOST_BIN").expect("exact arena host binary");
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let mut private = std::fs::DirBuilder::new();
    private.mode(0o700);
    for subdir in ["locks", "sockets", "a", "b"] { private.create(dir.path().join(subdir)).unwrap(); }
    let (_, member_a) = fixture_as(&dir.path().join("a"), ID);
    install_pair(&member_a);
    let (_, member_b) = fixture_as(&dir.path().join("b"), ID_B);
    install_pair_as(&member_b, ID_B);
    let sockets = dir.path().join("sockets");
    let _read = Process(Command::new(&binary).arg("read").arg(&sockets).arg(dir.path().join("locks"))
        .args(["2", "1"]).spawn().unwrap());
    let mut write = start("write", dir.path());
    await_path(&sockets.join("arena-read.sock"));
    await_path(&sockets.join("arena-write.sock"));
    let mut pool_a = start("owner", dir.path());
    await_path(&dir.path().join("owner-ready"));
    let mut b = owner(dir.path(), ID_B, "b");
    let request = place(&mut b, &sockets, A, 77);
    let written = collect(&mut b, request).expect("a different Pool has independent worker capacity");
    b.select_overwrite(A, written, 1).unwrap();
    read(&mut b, &sockets, A, 77);

    pool_a.0.kill().unwrap();
    assert!(!pool_a.0.wait().unwrap().success());
    let path_a = dir.path().join("a/member");
    let locks = dir.path().join("locks");
    assert!(matches!(admit(&path_a, &locks, ID, false), Err(ImportError::MemberIoInFlight { pool_uuid }) if pool_uuid == ID.pool));
    read(&mut b, &sockets, B, 5);
    File::create(dir.path().join("release")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    let admitted = loop {
        match admit(&path_a, &locks, ID, false) {
            Ok(member) => break member,
            Err(ImportError::MemberIoInFlight { .. }) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Err(error) => panic!("takeover after worker completion refused: {error}"),
        }
    };
    assert_eq!(admitted.inspect_metadata(&KEY).unwrap().state.live.mappings[&A].grain, 0);
    let mut next = Some(admitted);
    let mut a = Writer::start(&mut next, &KEY).unwrap();
    read(&mut a, &sockets, A, 4);
    write.0.kill().unwrap();
    assert!(!write.0.wait().unwrap().success());
    std::fs::remove_file(sockets.join("arena-write.sock")).unwrap();
    let mut ordinary_write = Process(Command::new(&binary).arg("write").arg(&sockets).arg(&locks)
        .args(["2", "1"]).spawn().unwrap());
    await_path(&sockets.join("arena-write.sock"));
    let request = place(&mut a, &sockets, A, 87);
    let written = collect(&mut a, request).expect("ordinary WRITE service should transfer");
    a.select_overwrite(A, written, 2).unwrap();
    read(&mut a, &sockets, A, 87);
    // Lose the WRITE service with a new posted transfer. EOF cannot
    // become a failed placement that silently releases the owner's grant.
    ordinary_write.0.kill().unwrap();
    ordinary_write.0.wait().unwrap();
    std::fs::remove_file(sockets.join("arena-write.sock")).unwrap();
    std::fs::remove_file(dir.path().join("release")).unwrap();
    std::fs::remove_file(dir.path().join("started")).unwrap();
    let mut faulting_write = start("write", dir.path());
    await_path(&sockets.join("arena-write.sock"));
    let mut uncertain = place(&mut a, &sockets, A, 88);
    await_path(&dir.path().join("started"));
    faulting_write.0.kill().unwrap();
    faulting_write.0.wait().unwrap();
    await_event(uncertain.as_ref().unwrap().readiness());
    assert!(PendingPlacement::poll(&mut uncertain).is_err());
    assert!(uncertain.is_some());
    assert!(matches!(a.reserve_read(ReadView::Live, B, 0..1), Err(error) if error.to_string().contains("outcome uncertain")));
    drop(uncertain);
    a.export().unwrap();
    let mut a = owner(dir.path(), ID, "a");
    read(&mut a, &sockets, A, 87);
    a.export().unwrap();
    b.export().unwrap();
}
