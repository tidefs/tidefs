// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::file_control::tests::{ordinary, send_rights, setup};
use file_worker::{counter, signal, take};
use rustix::{
    event::{eventfd, EventfdFlags},
    fs::SealFlags,
};
use std::{
    fs::File,
    io::{Read, Write},
    net::Shutdown,
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    thread,
    time::Duration,
};
use vhost_ram::{addr, backing, state};
use vm_memory::FileOffset;
const OFF: u64 = 65536;
const VA: u64 = 0x7f01_4000_0000;
struct Rig {
    file: File,
    g: MmapRegion<()>,
    events: [File; 4],
}
impl Rig {
    fn new() -> Self {
        let file = backing(OFF + 4096, SealFlags::GROW | SealFlags::SHRINK);
        let g =
            MmapRegion::from_file(FileOffset::new(file.try_clone().unwrap(), OFF), 4096).unwrap();
        post_init(&g, 0, 4, 7, 41);
        Self {
            file,
            g,
            events: std::array::from_fn(|_| counter(0)),
        }
    }
    fn send(&self, tx: &mut UnixStream, slot: usize) {
        if slot == 0 {
            let mut b = [0; 40];
            b[..4].copy_from_slice(&1u32.to_ne_bytes());
            for (o, n) in [(8, GPA), (16, 4096), (24, VA), (32, OFF)] {
                b[o..o + 8].copy_from_slice(&n.to_ne_bytes());
            }
            send_rights(tx, &ordinary(5, &b), &[self.file.as_fd()]);
            return;
        }
        let lane = (slot - 1) / 6;
        let i = lane as u32;
        let n = (slot - 1) % 6;
        match n {
            0 => tx.write_all(&ordinary(8, &state(i, 4))).unwrap(),
            1 => tx
                .write_all(&ordinary(
                    9,
                    &addr(i, if i == 0 { hiprio() } else { layout() }),
                ))
                .unwrap(),
            2 => tx.write_all(&ordinary(10, &state(i, 0))).unwrap(),
            3 | 4 => send_rights(
                tx,
                &ordinary(if n == 3 { 12 } else { 13 }, &u64::from(i).to_ne_bytes()),
                &[self.events[lane * 2 + n - 3].as_fd()],
            ),
            5 => tx.write_all(&ordinary(18, &state(i, 1))).unwrap(),
            _ => unreachable!(),
        }
    }
    fn all_except(&self, tx: &mut UnixStream, except: usize) {
        setup(tx);
        for i in (0..13).rev() {
            if i != except {
                self.send(tx, i);
            }
        }
    }
}
fn serve(peer: UnixStream, file: &File, path: &Path) -> Result<Option<FileQueueBases>> {
    serve_at(peer, file, path, 0, FileAccess::ReadOnly(None))
}
fn serve_at(
    peer: UnixStream,
    file: &File,
    path: &Path,
    minimum: u64,
    access: FileAccess,
) -> Result<Option<FileQueueBases>> {
    serve_with_access(
        peer,
        file,
        FileRamWindow {
            guest_base: GPA,
            len: 4096,
            file_offset: OFF,
        },
        FileExportConfig {
            path,
            member: ID,
            dataset: FS,
            minimum,
            guest_open_abi: crate::GuestOpenAbi::Strict,
            guest_owner: OWNER,
            max_nodes: 1,
        },
        access,
    )
}
fn sockets() -> (UnixStream, UnixStream) {
    let (tx, rx) = UnixStream::pair().unwrap();
    for s in [&tx, &rx] {
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
    }
    (tx, rx)
}
struct Guard(UnixStream);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}
#[test]
fn each_missing_setup_item_leaves_a_posted_init_untouched() {
    let (t, _) = fixture();
    let path = t.path().join("member");
    for missing in 0..13 {
        let rig = Rig::new();
        let before = read::<4096>(&rig.g, 0);
        let (mut tx, rx) = sockets();
        rig.all_except(&mut tx, missing);
        tx.shutdown(Shutdown::Write).unwrap();
        assert!(
            serve(rx, &rig.file, &path).unwrap().is_none(),
            "missing slot {missing}"
        );
        assert_eq!(read::<4096>(&rig.g, 0), before);
    }
}
#[test]
fn last_enable_activates_both_queues_and_disconnect_fences_them() {
    let (t, node) = fixture();
    let path = t.path().join("member");
    let stamp = || {
        tidefs_local_member::MemberReader::open(&path, ID)
            .unwrap()
            .recover_pool(0)
            .unwrap()
            .stamp()
    };
    let old = stamp();
    drop(LocalPool::import(&path, ID, 0).unwrap());
    let tip = stamp();
    let floor = old.generation.get();
    let current = FileAccess::ReadOnly(Some(tip.digest));
    // Complete setup with INIT already posted. A retained predecessor still
    // meets the floor, but must not publish the waiting reply or touch RAM.
    let saved = std::fs::read(&path).unwrap();
    for access in [
        FileAccess::ReadOnly(Some(old.digest)),
        FileAccess::Edit(crate::FileGrants::UNLINK, old.digest),
        FileAccess::Edit(crate::FileGrants::RENAME, old.digest),
        FileAccess::Edit(crate::FileGrants::WRITE, old.digest),
        FileAccess::Edit(crate::FileGrants::LINK, old.digest),
        FileAccess::Edit(crate::FileGrants::RESIZE, old.digest),
        FileAccess::Edit(crate::FileGrants::CREATE, old.digest),
        FileAccess::Edit(
            crate::FileGrants::CREATE.union(crate::FileGrants::WRITE),
            old.digest,
        ),
        FileAccess::Edit(
            crate::FileGrants::RESIZE
                .union(crate::FileGrants::WRITE)
                .union(crate::FileGrants::RENAME),
            old.digest,
        ),
    ] {
        let rig = Rig::new();
        let before = read::<4096>(&rig.g, 0);
        let (mut tx, rx) = sockets();
        rig.all_except(&mut tx, 12);
        rig.send(&mut tx, 12);
        let e = serve_at(rx, &rig.file, &path, floor, access)
            .err()
            .expect("stale digest activated the guest export");
        assert!(
            matches!(
                e.get_ref()
                    .and_then(|e| e.downcast_ref::<tidefs_local_member::Error>()),
                Some(tidefs_local_member::Error::RootDigestMismatch)
            ),
            "{e}"
        );
        assert_eq!(read::<4096>(&rig.g, 0), before);
        assert!(std::fs::read(&path).unwrap() == saved);
    }
    let mut rig = Rig::new();
    let approved = rig.file.try_clone().unwrap();
    let (mut tx, rx) = sockets();
    let before = read::<4096>(&rig.g, 0);
    thread::scope(|scope| {
        let worker = scope.spawn(move || serve_at(rx, &approved, &path, floor, current));
        let _guard = Guard(tx.try_clone().unwrap());
        setup(&mut tx);
        rig.send(&mut tx, 12);
        tx.write_all(&ordinary(18, &state(1, 0))).unwrap();
        for i in (0..12).rev() {
            rig.send(&mut tx, i);
        }
        // This ordered capability reply is a barrier: the backend processed all
        // earlier setup, including the disable, and did not publish the waiting INIT.
        tx.write_all(&ordinary(1, &[])).unwrap();
        let mut reply = [0; 20];
        tx.read_exact(&mut reply).unwrap();
        assert_eq!(u32::from_ne_bytes(reply[..4].try_into().unwrap()), 1);
        assert_eq!(read::<4096>(&rig.g, 0), before);
        rig.send(&mut tx, 12);
        assert_eq!(take(&mut rig.events[3]), 1);
        assert_eq!(read::<4>(&rig.g, OUT), 80u32.to_le_bytes());
        post_lookup(&rig.g, 1, b"\xff", OWNER.0, 1);
        signal(&rig.events[2], 1);
        assert_eq!(take(&mut rig.events[3]), 1);
        assert_eq!(read::<8>(&rig.g, ENTRY), node.to_le_bytes());
        handle_tests::post(&rig.g, 2, node, OWNER, handle_tests::Op::Open(0, 0));
        signal(&rig.events[2], 1);
        assert_eq!(take(&mut rig.events[3]), 1);
        assert_eq!(read::<8>(&rig.g, ENTRY), 1u64.to_le_bytes());
        post_forget(&rig.g, 0, node, 1, HDR);
        signal(&rig.events[0], 1);
        assert_eq!(take(&mut rig.events[1]), 1);
        handle_read::post(&rig.g, 3, handle_read::Query::new(node, 1, 1, 16));
        signal(&rig.events[2], 1);
        assert_eq!(take(&mut rig.events[3]), 1);
        assert_eq!(&read::<4>(&rig.g, ENTRY), b"ello");
        tx.shutdown(Shutdown::Write).unwrap();
        let bases = worker.join().unwrap().unwrap().unwrap();
        assert_eq!((bases.hiprio, bases.requests), (1, 4));
    });
}
#[test]
fn invalid_resources_and_queued_runtime_control_never_start_the_posted_head() {
    let (t, _) = fixture();
    let path = t.path().join("member");
    for case in 0..8 {
        let mut rig = Rig::new();
        let wrong = backing(OFF + 4096, SealFlags::GROW | SealFlags::SHRINK);
        let approved = if case == 0 {
            wrong
        } else {
            rig.file.try_clone().unwrap()
        };
        match case {
            1 => rig.events[3] = rig.events[0].try_clone().unwrap(),
            2 => {
                rig.events[1] = eventfd(0, EventfdFlags::SEMAPHORE | EventfdFlags::NONBLOCK)
                    .unwrap()
                    .into()
            }
            3 => rig.events[0] = eventfd(0, EventfdFlags::CLOEXEC).unwrap().into(),
            4 => rig.events[2] = tempfile::tempfile().unwrap(),
            5 => rig
                .g
                .as_volatile_slice()
                .store(1u16.to_le(), US + 2, Ordering::Release)
                .unwrap(),
            _ => (),
        };
        let before = read::<4096>(&rig.g, 0);
        let (mut tx, rx) = sockets();
        rig.all_except(&mut tx, 12);
        if case == 6 {
            rig.send(&mut tx, 1);
        }
        rig.send(&mut tx, 12);
        if case == 7 {
            tx.write_all(&ordinary(18, &state(1, 1))).unwrap();
        }
        tx.shutdown(Shutdown::Write).unwrap();
        assert!(serve(rx, &approved, &path).is_err(), "case {case}");
        assert_eq!(read::<4096>(&rig.g, 0), before);
    }
}

#[path = "file_queue_stop_tests.rs"]
mod queue_stop;

#[test]
fn provisional_call_is_used_only_after_activation_and_can_be_replaced_once() {
    let (t, _) = fixture();
    for replace in [false, true] {
        let path = t.path().join("member");
        let mut rig = Rig::new();
        let mut early = counter(0);
        let approved = rig.file.try_clone().unwrap();
        let (mut tx, rx) = sockets();
        thread::scope(|scope| {
            let worker = scope.spawn(move || serve(rx, &approved, &path));
            let _guard = Guard(tx.try_clone().unwrap());
            tx.write_all(&ordinary(3, &[])).unwrap();
            tx.write_all(&ordinary(16, &1u64.to_ne_bytes())).unwrap();
            send_rights(&tx, &ordinary(13, &1u64.to_ne_bytes()), &[early.as_fd()]);
            tx.write_all(&ordinary(2, &((1u64 << 32) | (1u64 << 30)).to_ne_bytes()))
                .unwrap();
            for i in 0..13 {
                if i != 11 || replace {
                    rig.send(&mut tx, i);
                }
            }
            let (used, unused) = if replace {
                (&mut rig.events[3], &mut early)
            } else {
                (&mut early, &mut rig.events[3])
            };
            assert_eq!(take(used), 1);
            assert_eq!(
                unused.read(&mut [0; 8]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            tx.shutdown(Shutdown::Write).unwrap();
            assert_eq!(worker.join().unwrap().unwrap().unwrap().requests, 1);
        });
    }
}

#[test]
fn a_second_selected_call_cannot_overwrite_a_promoted_slot() {
    let (t, _) = fixture();
    let rig = Rig::new();
    let (mut tx, rx) = sockets();
    let before = read::<4096>(&rig.g, 0);
    tx.write_all(&ordinary(3, &[])).unwrap();
    tx.write_all(&ordinary(16, &1u64.to_ne_bytes())).unwrap();
    rig.send(&mut tx, 11);
    tx.write_all(&ordinary(2, &((1u64 << 32) | (1u64 << 30)).to_ne_bytes()))
        .unwrap();
    rig.send(&mut tx, 11);
    rig.send(&mut tx, 11);
    tx.shutdown(Shutdown::Write).unwrap();
    assert!(serve(rx, &rig.file, &t.path().join("member")).is_err());
    assert_eq!(read::<4096>(&rig.g, 0), before);
}

#[path = "file_error_tests.rs"]
mod error_notifiers;

#[path = "file_live_call_tests.rs"]
mod live_call;
