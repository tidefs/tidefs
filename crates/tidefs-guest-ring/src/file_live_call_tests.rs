// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

fn replace(tx: &UnixStream, i: u64, f: &File) {
    send_rights(tx, &ordinary(13, &i.to_ne_bytes()), &[f.as_fd()]);
}
fn quiet(f: &mut File) {
    assert_eq!(
        f.read(&mut [0; 8]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
#[test]
fn live_call_delivers_only_to_the_new_counter_and_preserves_cursors() {
    let (t, node) = fixture();
    let mut rig = Rig::new();
    let path = t.path().join("member");
    let approved = rig.file.try_clone().unwrap();
    let (mut tx, rx) = sockets();
    let mut h = counter(0);
    let mut r = counter(0);
    // Queue setup and both swaps ahead of the already posted INIT. The worker
    // must process control first and must not replay old calls on the new fd.
    rig.all_except(&mut tx, 13);
    replace(&tx, 0, &h);
    replace(&tx, 0, &h);
    replace(&tx, 1, &r);
    signal(&rig.events[3], 7);
    thread::scope(|scope| {
        let worker = scope.spawn(move || serve(rx, &approved, &path));
        let _guard = Guard(tx.try_clone().unwrap());
        assert_eq!(take(&mut r), 1);
        assert_eq!(take(&mut rig.events[3]), 7);
        quiet(&mut h);
        post_lookup(&rig.g, 1, b"\xff", OWNER.0, 1);
        signal(&rig.events[2], 1);
        assert_eq!(take(&mut r), 1);
        assert_eq!(read::<8>(&rig.g, ENTRY), node.to_le_bytes());
        post_forget(&rig.g, 0, node, 1, HDR);
        signal(&rig.events[0], 1);
        assert_eq!(take(&mut h), 1);
        quiet(&mut rig.events[1]);
        quiet(&mut rig.events[3]);
        tx.shutdown(Shutdown::Write).unwrap();
        let bases = worker.join().unwrap().unwrap().unwrap();
        assert_eq!((bases.hiprio, bases.requests), (1, 2));
    });
}
#[test]
fn live_call_rejects_non_eventfd_stopped_lanes_and_all_protected_aliases() {
    let (t, _) = fixture();
    for case in 0..10 {
        let rig = Rig::new();
        let h = counter(0);
        let r = counter(0);
        let fresh = counter(0);
        let non_event = tempfile::tempfile().unwrap();
        let (mut tx, rx) = sockets();
        setup(&mut tx);
        for (i, f) in [&h, &r].into_iter().enumerate() {
            send_rights(&tx, &ordinary(14, &(i as u64).to_ne_bytes()), &[f.as_fd()]);
        }
        for j in 0..13 {
            rig.send(&mut tx, j);
        }
        if case == 7 {
            tx.write_all(&ordinary(18, &state(1, 0))).unwrap();
        }
        let i = if case == 8 { 0x101 } else { 1 };
        match case {
            0 => replace(&tx, i, &rig.events[2]),
            1 => replace(&tx, i, &r),
            2 => replace(&tx, i, &rig.events[0]),
            3 => replace(&tx, i, &rig.events[1]),
            4 => replace(&tx, i, &h),
            5 => replace(&tx, i, &non_event),
            6 => replace(
                &tx,
                i,
                &File::from(eventfd(0, EventfdFlags::SEMAPHORE | EventfdFlags::NONBLOCK).unwrap()),
            ),
            7 | 8 => replace(&tx, i, &fresh),
            _ => tx.write_all(&ordinary(13, &i.to_ne_bytes())).unwrap(),
        };
        tx.shutdown(Shutdown::Write).unwrap();
        let before = read::<4096>(&rig.g, 0);
        assert!(
            serve(rx, &rig.file, &t.path().join("member")).is_err(),
            "case {case}"
        );
        assert_eq!(read::<4096>(&rig.g, 0), before);
    }
}
