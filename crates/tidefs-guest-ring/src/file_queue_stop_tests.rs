// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

fn report(tx: &mut UnixStream, i: u32, expected: u16) {
    tx.write_all(&ordinary(11, &state(i, 0xdeadbeef))).unwrap();
    let mut reply = [0; 20];
    tx.read_exact(&mut reply).unwrap();
    let want = [11, 5, 8, i, u32::from(expected)]
        .map(u32::to_ne_bytes)
        .concat();
    assert_eq!(reply.as_slice(), want);
}
fn quiet(fd: &mut File) {
    assert_eq!(
        fd.read(&mut [0; 8]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
#[test]
fn ordinary_stop_reports_wrapped_cursor_while_hiprio_still_completes() {
    let (t, node) = fixture();
    let path = t.path().join("member");
    let mut rig = Rig::new();
    let approved = rig.file.try_clone().unwrap();
    rig.g
        .as_volatile_slice()
        .store(u16::MAX.to_le(), US + 2, Ordering::Release)
        .unwrap();
    post_init(&rig.g, u16::MAX, 4, 7, 41);
    let (mut tx, rx) = sockets();
    thread::scope(|scope| {
        let worker = scope.spawn(move || serve(rx, &approved, &path));
        let _guard = Guard(tx.try_clone().unwrap());
        rig.all_except(&mut tx, 9);
        tx.write_all(&ordinary(10, &state(1, u32::from(u16::MAX))))
            .unwrap();
        assert_eq!(take(&mut rig.events[3]), 1);
        assert_eq!(index(&rig.g, US + 2).unwrap(), 0);
        post_lookup(&rig.g, 0, b"\xff", OWNER.0, 1);
        signal(&rig.events[2], 1);
        assert_eq!(take(&mut rig.events[3]), 1);
        assert_eq!(read::<8>(&rig.g, ENTRY), node.to_le_bytes());
        report(&mut tx, 1, 1);
        // Make the stopped ring unusable and kick it. Its independent peer must
        // still publish FORGET; the stopped kick must remain unread.
        rig.g
            .as_volatile_slice()
            .store(0x7000u16.to_le(), AV + 2, Ordering::Release)
            .unwrap();
        signal(&rig.events[2], 5);
        post_forget(&rig.g, 0, node, 1, HDR);
        signal(&rig.events[0], 1);
        assert_eq!(take(&mut rig.events[1]), 1);
        quiet(&mut rig.events[3]);
        report(&mut tx, 0, 1);
        let bases = worker.join().unwrap().unwrap().unwrap();
        assert_eq!((bases.hiprio, bases.requests), (1, 1));
        assert_eq!(index(&rig.g, US + 2).unwrap(), 1);
        assert_eq!(take(&mut rig.events[2]), 5);
    });
}
#[test]
fn disabled_hiprio_freezes_before_get_and_does_not_block_lookup() {
    let (t, node) = fixture();
    let path = t.path().join("member");
    let mut rig = Rig::new();
    let approved = rig.file.try_clone().unwrap();
    let (mut tx, rx) = sockets();
    // Stage stop before the worker starts the already-posted INIT. Completion
    // is the barrier proving disable was consumed; disable has no wire reply.
    rig.all_except(&mut tx, 13);
    tx.write_all(&ordinary(18, &state(0, 0))).unwrap();
    thread::scope(|scope| {
        let worker = scope.spawn(move || serve(rx, &approved, &path));
        let _guard = Guard(tx.try_clone().unwrap());
        assert_eq!(take(&mut rig.events[3]), 1);
        rig.g
            .as_volatile_slice()
            .store(0x7000u16.to_le(), HA + 2, Ordering::Release)
            .unwrap();
        rig.g
            .as_volatile_slice()
            .store(0x1234u16.to_le(), HU + 2, Ordering::Release)
            .unwrap();
        signal(&rig.events[0], 7);
        post_lookup(&rig.g, 1, b"\xff", OWNER.0, 1);
        signal(&rig.events[2], 1);
        assert_eq!(take(&mut rig.events[3]), 1);
        assert_eq!(read::<8>(&rig.g, ENTRY), node.to_le_bytes());
        report(&mut tx, 0, 0);
        handle_tests::post(&rig.g, 2, node, OWNER, handle_tests::Op::Open(0, 0));
        signal(&rig.events[2], 1);
        assert_eq!(take(&mut rig.events[3]), 1);
        report(&mut tx, 1, 3);
        let bases = worker.join().unwrap().unwrap().unwrap();
        assert_eq!((bases.hiprio, bases.requests), (0, 3));
        assert_eq!(take(&mut rig.events[0]), 7);
        quiet(&mut rig.events[1]);
    });
}
#[test]
fn queued_stop_precedes_posted_init_and_does_not_trust_guest_cursor() {
    let (t, _) = fixture();
    let path = t.path().join("member");
    let rig = Rig::new();
    let (mut tx, rx) = sockets();
    let before = read::<4096>(&rig.g, 0);
    rig.all_except(&mut tx, 13);
    for i in [1, 0] {
        tx.write_all(&ordinary(11, &state(i, 0x87654321))).unwrap();
    }
    let bases = serve(rx, &rig.file, &path).unwrap().unwrap();
    assert_eq!((bases.hiprio, bases.requests), (0, 0));
    assert_eq!(read::<4096>(&rig.g, 0), before);
    let mut replies = Vec::new();
    tx.read_to_end(&mut replies).unwrap();
    assert_eq!(
        replies,
        [11u32, 5, 8, 1, 0, 11, 5, 8, 0, 0]
            .map(u32::to_ne_bytes)
            .concat()
    );
}
#[test]
fn malformed_or_duplicate_runtime_stop_fences_without_an_extra_reply() {
    let (t, _) = fixture();
    let path = t.path().join("member");
    for case in 0..5 {
        let rig = Rig::new();
        let (mut tx, rx) = sockets();
        rig.all_except(&mut tx, 13);
        tx.write_all(&ordinary(11, &state(0, 0))).unwrap();
        let msg = match case {
            0 => ordinary(11, &state(0, 0)),
            1 => ordinary(11, &state(2, 0)),
            2 => ordinary(18, &state(1, 1)),
            _ => ordinary(11, &state(1, 0)),
        };
        if case == 3 {
            send_rights(&tx, &msg, &[rig.file.as_fd()]);
        } else if case == 4 {
            tx.write_all(&msg[..17]).unwrap();
        } else {
            tx.write_all(&msg).unwrap();
        }
        tx.shutdown(Shutdown::Write).unwrap();
        let before = read::<4096>(&rig.g, 0);
        assert!(serve(rx, &rig.file, &path).is_err());
        assert_eq!(read::<4096>(&rig.g, 0), before);
        let mut r = [0; 20];
        tx.read_exact(&mut r).unwrap();
        assert_eq!(
            r.as_slice(),
            [11u32, 5, 8, 0, 0].map(u32::to_ne_bytes).concat()
        );
        match tx.read(&mut [0]) {
            Ok(0) => (),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => (),
            r => panic!("unexpected reply: {r:?}"),
        };
    }
}

#[test]
fn terminal_notifiers_leave_guest_memory_cursors_and_counters_untouched() {
    let (t, _) = fixture();
    for first in [0u64, 1] {
        let path = t.path().join("member");
        let mut rig = Rig::new();
        let approved = rig.file.try_clone().unwrap();
        let (mut tx, rx) = sockets();
        rig.all_except(&mut tx, 13);
        thread::scope(|scope| {
            let worker = scope.spawn(move || serve(rx, &approved, &path));
            let _guard = Guard(tx.try_clone().unwrap());
            assert_eq!(take(&mut rig.events[3]), 1);
            destroy_tests::post(&rig.g, 1);
            signal(&rig.events[2], 1);
            assert_eq!(take(&mut rig.events[3]), 1);
            report(&mut tx, first as u32, if first == 1 { 2 } else { 0 });
            report(&mut tx, 1 - first as u32, if first == 0 { 2 } else { 0 });
            // After both replies even a new head and both kicks must be inert.
            post_lookup(&rig.g, 2, b"other", OWNER.0, 1);
            let before = read::<4096>(&rig.g, 0);
            signal(&rig.events[0], 3);
            signal(&rig.events[2], 5);
            let mut counter_file = counter(0);
            signal(&counter_file, 7);
            for i in [first, 1 - first] {
                send_rights(
                    &tx,
                    &ordinary(13, &i.to_ne_bytes()),
                    &[counter_file.as_fd()],
                );
            }
            // Keep the socket open. Two distinct queue indices suffice; no EOF is required.
            let b = worker.join().unwrap().unwrap().unwrap();
            assert_eq!((b.hiprio, b.requests), (0, 2));
            assert_eq!(before, read::<4096>(&rig.g, 0));
            assert_eq!(take(&mut rig.events[0]), 3);
            assert_eq!(take(&mut rig.events[2]), 5);
            assert_eq!(take(&mut counter_file), 7);
            quiet(&mut rig.events[1]);
            quiet(&mut rig.events[3]);
            assert_eq!(tx.read(&mut [0]).unwrap(), 0);
        });
    }
}

#[test]
fn optional_terminal_calls_distinguish_silence_from_a_partial_or_invalid_frame() {
    use crate::file_control::retired_calls;
    let ready = counter(0);
    let call = ordinary(13, &0u64.to_ne_bytes());
    for case in 0..11 {
        let (mut tx, rx) = sockets();
        rx.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        match case {
            0 => (),
            1 => {
                send_rights(&tx, &call, &[ready.as_fd()]);
                tx.shutdown(Shutdown::Write).unwrap();
            }
            2 => tx.shutdown(Shutdown::Write).unwrap(),
            3 => send_rights(&tx, &call[..1], &[ready.as_fd()]),
            4 => {
                send_rights(&tx, &call[..15], &[ready.as_fd()]);
                tx.shutdown(Shutdown::Write).unwrap();
            }
            5 => {
                for _ in 0..2 {
                    send_rights(&tx, &call, &[ready.as_fd()]);
                }
            }
            6 => send_rights(&tx, &call, &[tempfile::tempfile().unwrap().as_fd()]),
            7 => tx.write_all(&ordinary(18, &state(0, 0))).unwrap(),
            8 => send_rights(&tx, &ordinary(13, &2u64.to_ne_bytes()), &[ready.as_fd()]),
            9 => tx.write_all(&call).unwrap(),
            _ => tx.write_all(&ordinary(1, &[])).unwrap(),
        }
        let result = retired_calls(&rx);
        match case {
            0..=2 => result.unwrap(),
            3 => {
                let error = result.unwrap_err();
                assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
                assert_eq!(
                    error.to_string(),
                    "retirement control deadline expired: reading frame header"
                );
            }
            4 => assert_eq!(
                result.unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            ),
            _ => assert!(result.is_err(), "case {case}"),
        };
    }
}

#[test]
fn device_offer_is_the_same_before_activation_and_on_a_live_queue() {
    fn features(tx: &mut UnixStream) -> [u8; 20] {
        tx.write_all(&ordinary(1, &[])).unwrap();
        let mut reply = [0; 20];
        tx.read_exact(&mut reply).unwrap();
        reply
    }
    let (t, node) = fixture();
    let path = t.path().join("member");
    let mut rig = Rig::new();
    let approved = rig.file.try_clone().unwrap();
    let (mut tx, rx) = sockets();
    thread::scope(|scope| {
        let worker = scope.spawn(move || serve(rx, &approved, &path));
        let _guard = Guard(tx.try_clone().unwrap());
        let initial = features(&mut tx);
        assert_eq!(&initial[..12], &[1u32, 5, 8].map(u32::to_ne_bytes).concat());
        assert_eq!(&initial[12..], &((1u64 << 32) | (1 << 30)).to_ne_bytes());
        rig.all_except(&mut tx, 13);
        assert_eq!(take(&mut rig.events[3]), 1);
        let ram = read::<4096>(&rig.g, 0);
        assert_eq!(features(&mut tx), initial);
        assert_eq!(features(&mut tx), initial);
        assert_eq!(read::<4096>(&rig.g, 0), ram);
        post_lookup(&rig.g, 1, b"\xff", OWNER.0, 1);
        signal(&rig.events[2], 1);
        assert_eq!(take(&mut rig.events[3]), 1);
        assert_eq!(read::<8>(&rig.g, ENTRY), node.to_le_bytes());
        // Reading the offer is not authority to change the selection.
        tx.write_all(&ordinary(2, &initial[12..])).unwrap();
        assert!(worker.join().unwrap().is_err());
    });
}
