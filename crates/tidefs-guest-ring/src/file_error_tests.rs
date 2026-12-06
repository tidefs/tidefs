// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
fn send_fd(tx: &UnixStream, i: usize, f: &File) {
    send_rights(tx, &ordinary(14, &(i as u64).to_ne_bytes()), &[f.as_fd()]);
}
fn quiet(f: &mut File) {
    assert_eq!(
        f.read(&mut [0; 8]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
#[test]
fn a_structural_fault_signals_only_its_active_lane_not_a_fuse_errno() {
    let (t, _) = fixture();
    for i in 0..2 {
        let path = t.path().join("member");
        let mut rig = Rig::new();
        let mut err = [counter(0), counter(0)];
        let mut old = counter(0);
        let approved = rig.file.try_clone().unwrap();
        let (mut tx, rx) = sockets();
        thread::scope(|scope| {
            let worker = scope.spawn(move || serve(rx, &approved, &path));
            let _guard = Guard(tx.try_clone().unwrap());
            tx.write_all(&ordinary(3, &[])).unwrap();
            tx.write_all(&ordinary(16, &1u64.to_ne_bytes())).unwrap();
            send_fd(&tx, 0, &err[0]);
            send_fd(&tx, 1, &old);
            tx.write_all(&ordinary(2, &((1u64 << 32) | (1u64 << 30)).to_ne_bytes()))
                .unwrap();
            send_fd(&tx, 1, &err[1]);
            for k in 0..13 {
                rig.send(&mut tx, k);
            }
            assert_eq!(take(&mut rig.events[3]), 1);
            post_lookup(&rig.g, 1, b"missing", OWNER.0, 1);
            signal(&rig.events[2], 1);
            assert_eq!(take(&mut rig.events[3]), 1);
            assert_eq!(read::<4>(&rig.g, OUT + 4), (-2i32).to_le_bytes());
            for e in &mut err {
                quiet(e);
            }
            let used = if i == 0 { HU } else { US };
            let before = index(&rig.g, used + 2).unwrap();
            rig.g
                .as_volatile_slice()
                .store(
                    0x7000u16.to_le(),
                    if i == 0 { HA } else { AV } + 2,
                    Ordering::Release,
                )
                .unwrap();
            signal(&rig.events[2 * i], 1);
            assert!(worker.join().unwrap().is_err());
            assert_eq!(take(&mut err[i]), 1);
            quiet(&mut err[1 - i]);
            quiet(&mut old);
            quiet(&mut rig.events[2 * i + 1]);
            assert_eq!(index(&rig.g, used + 2).unwrap(), before);
        });
    }
}
#[test]
fn saturated_error_counter_preserves_the_original_queue_fault() {
    let (t, _) = fixture();
    let rig = Rig::new();
    for case in 0..2 {
        let mut start = counter(0);
        if case == 1 {
            signal(&start, u64::MAX - 1);
        }
        let (mut tx, rx) = sockets();
        setup(&mut tx);
        send_fd(&tx, 1, &start);
        for i in 0..13 {
            rig.send(&mut tx, i);
        }
        rig.g
            .as_volatile_slice()
            .store(0x7000u16.to_le(), AV + 2, Ordering::Release)
            .unwrap();
        let e = serve(rx, &rig.file, &t.path().join("member"))
            .err()
            .unwrap();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(take(&mut start), if case == 0 { 1 } else { u64::MAX - 1 });
    }
}
#[test]
fn invalid_or_aliased_error_notifiers_never_activate_the_posted_head() {
    let (t, _) = fixture();
    for case in 0..6 {
        let rig = Rig::new();
        let before = read::<4096>(&rig.g, 0);
        let (mut tx, rx) = sockets();
        let err = counter(0);
        setup(&mut tx);
        match case {
            0 => send_fd(&tx, 1, &rig.events[0]),
            1 => {
                send_fd(&tx, 0, &err);
                send_fd(&tx, 1, &err)
            }
            2 => send_fd(&tx, 0, &tempfile::tempfile().unwrap()),
            3 => send_fd(&tx, 2, &err),
            4 => {
                send_fd(&tx, 1, &err);
                send_fd(&tx, 1, &err)
            }
            _ => tx.write_all(&ordinary(14, &1u64.to_ne_bytes())).unwrap(),
        };
        for i in 0..13 {
            rig.send(&mut tx, i);
        }
        tx.shutdown(Shutdown::Write).unwrap();
        assert!(serve(rx, &rig.file, &t.path().join("member")).is_err());
        assert_eq!(read::<4096>(&rig.g, 0), before);
    }
}
