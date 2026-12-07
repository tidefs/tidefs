// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustix::event::{eventfd, poll, EventfdFlags, PollFd, PollFlags, Timespec};
use std::{
    fs::File,
    io::{Read, Write},
    thread,
};

pub(super) fn counter(initial: u32) -> File {
    eventfd(initial, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
        .unwrap()
        .into()
}
fn events() -> (FileQueueEvents, FileQueueEvents) {
    let front = FileQueueEvents {
        kick: counter(0),
        call: counter(0),
    };
    let back = FileQueueEvents {
        kick: front.kick.try_clone().unwrap(),
        call: front.call.try_clone().unwrap(),
    };
    (front, back)
}
pub(super) fn signal(mut fd: &File, n: u64) {
    fd.write_all(&n.to_ne_bytes()).unwrap();
}
pub(super) fn take(fd: &mut File) -> u64 {
    let timeout = Timespec {
        tv_sec: 3,
        tv_nsec: 0,
    };
    let mut fds = [PollFd::new(&*fd, PollFlags::IN)];
    assert_eq!(
        poll(&mut fds, Some(&timeout)).unwrap(),
        1,
        "no completion notification"
    );
    let mut bytes = [0; 8];
    fd.read_exact(&mut bytes).unwrap();
    u64::from_ne_bytes(bytes)
}
struct StopOnDrop(File);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.write_all(&1u64.to_ne_bytes());
    }
}

#[test]
fn eventfds_wake_both_queues_and_one_kick_can_return_two_buffers() {
    let (t, node) = fixture();
    let Frontend { export, guest: g } = pending(
        &t,
        FileQueueBases {
            requests: u16::MAX,
            hiprio: 0,
        },
        layout(),
    );
    let (mut h, hb) = events();
    let (mut r, rb) = events();
    let stop = counter(0);
    let stopback = stop.try_clone().unwrap();
    // The first worker visit negotiates INIT without a startup kick.
    post_init(&g, u16::MAX, 4, 7, 41);
    thread::scope(|scope| {
        let worker = scope.spawn(move || export.run_until_stop(hb, rb, stopback));
        let stop = StopOnDrop(stop);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(index(&g, US + 2).unwrap(), 0);
        assert_eq!(read::<4>(&g, OUT), 80u32.to_le_bytes());
        post_lookup(&g, 0, b"\xff", OWNER.0, 1);
        signal(&r.kick, 1);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(index(&g, US + 2).unwrap(), 1);
        assert_eq!(read::<8>(&g, ENTRY), node.to_le_bytes());
        post_lookup(&g, 1, b"\xff", OWNER.0, 1);
        signal(&r.kick, 7);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(index(&g, US + 2).unwrap(), 2);
        let wire = read::<88>(&g, ENTRY + 40);
        root_attr::post(&g, 2, node, 0, OWNER);
        signal(&r.kick, 1);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(read::<88>(&g, ENTRY + 16), wire);
        handle_tests::post(&g, 3, node, OWNER, handle_tests::Op::Open(0, 0));
        signal(&r.kick, 1);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(read::<8>(&g, ENTRY), 1u64.to_le_bytes());
        // Publish both hiprio heads with one release, then write one kick.
        let v = g.as_volatile_slice();
        let mut req = [0; 48];
        req[..4].copy_from_slice(&48u32.to_le_bytes());
        req[4] = 2;
        req[16..24].copy_from_slice(&node.to_le_bytes());
        req[40] = 1;
        for (i, off) in [3000usize, 3100].into_iter().enumerate() {
            v.write_slice(&req, off).unwrap();
            let mut d = [0; 16];
            d[..8].copy_from_slice(&(GPA + off as u64).to_le_bytes());
            d[8] = 48;
            v.write_slice(&d, HD + 16 * i).unwrap();
            v.write_slice(&(i as u16).to_le_bytes(), HA + 4 + 2 * i)
                .unwrap();
        }
        v.store(2u16.to_le(), HA + 2, Ordering::Release).unwrap();
        signal(&h.kick, 1);
        let calls = take(&mut h.call);
        if calls == 1 {
            assert_eq!(take(&mut h.call), 1);
        } else {
            assert_eq!(calls, 2);
        }
        assert_eq!(index(&g, HU + 2).unwrap(), 2);
        let q = handle_read::Query::new(node, 1, 1, 16);
        handle_read::post(&g, 4, q);
        signal(&r.kick, 1);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(read::<4>(&g, OUT), 20u32.to_le_bytes());
        assert_eq!(&read::<4>(&g, ENTRY), b"ello");
        handle_tests::post(&g, 5, node, OWNER, handle_tests::Op::Release(1, 0));
        signal(&r.kick, 1);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(read::<4>(&g, OUT + 4), [0; 4]);
        handle_read::post(&g, 6, q);
        signal(&r.kick, 1);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(read::<4>(&g, OUT + 4), (-9i32).to_le_bytes());
        assert_eq!(read::<16>(&g, ENTRY), [0xc6; 16]);
        root_attr::post(&g, 7, 1, 0, OWNER);
        signal(&r.kick, 1);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(read::<4>(&g, OUT), 120u32.to_le_bytes());
        assert_eq!(read::<4>(&g, ENTRY + 76), 0o40500u32.to_le_bytes());
        drop(stop);
        let bases = worker.join().unwrap().unwrap();
        assert_eq!((bases.hiprio, bases.requests), (2, 8));
    });
}
#[test]
fn readable_stop_wins_before_initial_or_kicked_work() {
    let (t, _) = fixture();
    let Frontend { export, guest: g } = open(&t);
    let (_h, hb) = events();
    let (r, rb) = events();
    post_lookup(&g, 0, b"\xff", OWNER.0, 1);
    signal(&r.kick, 1);
    let before = read::<4096>(&g, 0);
    let bases = export.run_until_stop(hb, rb, counter(1)).unwrap();
    assert_eq!((bases.hiprio, bases.requests), (0, 0));
    assert_eq!(read::<4096>(&g, 0), before);
}
#[test]
fn worker_notifies_completed_forget_even_if_lookup_fails() {
    let (t, node) = fixture();
    let mut f = open(&t);
    lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
    post_forget(&f.guest, 0, node, 1, 3000);
    post_lookup(&f.guest, 1, b"other", OWNER.0, 1);
    descriptor(&f.guest, 0, GPA + ENTRY as u64, 127, 2, 65535);
    let (mut h, hb) = events();
    let (mut r, rb) = events();
    assert!(f.export.run_until_stop(hb, rb, counter(0)).is_err());
    assert_eq!(take(&mut h.call), 1);
    assert_eq!(
        r.call.read(&mut [0; 8]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(index(&f.guest, HU + 2).unwrap(), 1);
    assert_eq!(index(&f.guest, US + 2).unwrap(), 1);
}

#[test]
fn worker_refuses_preexisting_kick_suppression_on_either_queue() {
    let (t, _) = fixture();
    for used in [HU, US] {
        let Frontend { export, guest: g } = open(&t);
        post_lookup(&g, 0, b"\xff", OWNER.0, 1);
        g.as_volatile_slice()
            .store(1u16.to_le(), used, Ordering::Release)
            .unwrap();
        let before = read::<4096>(&g, 0);
        let (_, hb) = events();
        let (_, rb) = events();
        // A latched stop bounds the test even if setup erroneously accepts this ring.
        let e = export
            .run_until_stop(hb, rb, counter(1))
            .err()
            .expect("accepted suppressed kicks");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(read::<4096>(&g, 0), before);
    }
}

#[test]
fn one_used_element_and_call_for_a_scattered_eof_reply() {
    let (t, node) = fixture();
    let f = scatter_read::frontend(&t, node, 4096);
    let areas = [(1904, 2), (1173, 3), (1722, 4)];
    let base = scatter_read::post(&f, node, 1, &areas);
    let Frontend { guest: g, export } = f;
    let (_h, hb) = events();
    let (mut r, rb) = events();
    let stop = counter(0);
    let stopback = stop.try_clone().unwrap();
    thread::scope(|scope| {
        let worker = scope.spawn(move || export.run_until_stop(hb, rb, stopback));
        let stop = StopOnDrop(stop);
        g.as_volatile_slice()
            .store(
                base.wrapping_add(1).to_le(),
                scatter_read::A + 2,
                Ordering::Release,
            )
            .unwrap();
        signal(&r.kick, 1);
        assert_eq!(take(&mut r.call), 1);
        assert_eq!(read::<4>(&g, OUT), 20u32.to_le_bytes());
        assert_eq!(read::<2>(&g, 1904), *b"el");
        assert_eq!(read::<3>(&g, 1173), [b'l', b'o', 0]);
        assert_eq!(read::<4>(&g, 1722), [0; 4]);
        drop(stop);
        let bases = worker.join().unwrap().unwrap();
        assert_eq!(bases.requests, base + 1);
    });
}
