// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustix::{
    io::{fcntl_getfd, FdFlags},
    net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags},
};
use std::{
    io::{IoSlice, Read},
    net::Shutdown,
    os::fd::{AsFd, BorrowedFd},
    time::Duration,
};

fn packet(code: u32, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    for n in [code, flags, body.len() as u32] {
        b.extend(n.to_ne_bytes());
    }
    b.extend(body);
    b
}
pub(crate) fn ordinary(code: u32, body: &[u8]) -> Vec<u8> {
    packet(code, 1, body)
}
fn pair() -> (UnixStream, FileControlStream) {
    let (tx, rx) = UnixStream::pair().unwrap();
    for s in [&tx, &rx] {
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    }
    (tx, FileControlStream::from_authorized_peer(rx))
}
pub(crate) fn setup(tx: &mut UnixStream) {
    for frame in [
        ordinary(3, &[]),
        ordinary(16, &1u64.to_ne_bytes()),
        ordinary(2, &DEVICE.to_ne_bytes()),
    ] {
        tx.write_all(&frame).unwrap();
    }
}
pub(crate) fn send_rights(s: &UnixStream, b: &[u8], fds: &[BorrowedFd<'_>]) {
    let mut buf = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(5))];
    let mut aux = SendAncillaryBuffer::new(&mut buf);
    assert!(aux.push(SendAncillaryMessage::ScmRights(fds)));
    assert_eq!(
        sendmsg(s, &[IoSlice::new(b)], &mut aux, SendFlags::empty()).unwrap(),
        b.len()
    );
}
fn bad(rx: &mut FileControlStream) {
    assert!(rx.next_setup().is_err());
    assert!(rx.next_setup().is_err());
}
fn eof(observer: &mut UnixStream) {
    observer.set_nonblocking(true).unwrap();
    assert_eq!(
        observer.read(&mut [0]).unwrap(),
        0,
        "unexpected retained descriptor"
    );
}
#[test]
fn negotiation_replies_and_consecutive_setup_frames_stop_at_the_boundary() {
    let (mut tx, mut rx) = pair();
    for frame in [
        ordinary(1, &[]),
        ordinary(15, &[]),
        ordinary(16, &1u64.to_ne_bytes()),
        ordinary(17, &[]),
        ordinary(3, &[]),
        ordinary(2, &DEVICE.to_ne_bytes()),
        ordinary(9, &[7; 40]),
        ordinary(10, &[5; 8]),
    ] {
        tx.write_all(&frame).unwrap();
    }
    tx.shutdown(Shutdown::Write).unwrap();
    let Some(FileSetupMessage::Addr(a)) = rx.next_setup().unwrap() else {
        panic!("missing address")
    };
    assert_eq!(a, [7; 40]);
    let Some(FileSetupMessage::Base(b)) = rx.next_setup().unwrap() else {
        panic!("missing base")
    };
    assert_eq!(b, [5; 8]);
    assert!(rx.next_setup().unwrap().is_none());
    for (code, value) in [(1, DEVICE), (15, PROTOCOL), (17, 2)] {
        let mut r = [0; 20];
        tx.read_exact(&mut r).unwrap();
        assert_eq!(r.as_slice(), packet(code, 5, &value.to_ne_bytes()));
    }
}
#[test]
fn first_byte_right_reaches_only_its_frame_at_every_memory_message_split() {
    let bytes = ordinary(5, &[0x97; 40]);
    for split in 1..=bytes.len() {
        let (mut tx, mut rx) = pair();
        setup(&mut tx);
        let (a, mut watch) = UnixStream::pair().unwrap();
        send_rights(&tx, &bytes[..split], &[a.as_fd()]);
        drop(a);
        tx.write_all(&bytes[split..]).unwrap();
        tx.write_all(&ordinary(8, &[9; 8])).unwrap();
        let Some(FileSetupMessage::Memory { body, mut file }) = rx.next_setup().unwrap() else {
            panic!("wrong frame")
        };
        assert_eq!(body, [0x97; 40]);
        assert!(fcntl_getfd(&file).unwrap().contains(FdFlags::CLOEXEC));
        file.write_all(&[split as u8]).unwrap();
        let mut b = [0];
        watch.read_exact(&mut b).unwrap();
        assert_eq!(b, [split as u8]);
        drop(file);
        eof(&mut watch);
        assert!(matches!(
            rx.next_setup().unwrap(),
            Some(FileSetupMessage::Num(_))
        ));
    }
}
#[test]
fn late_extra_truncated_or_misplaced_rights_are_dropped() {
    let bytes = ordinary(5, &[0; 40]);
    for cut in [1, 5, 11, 12, 13, 51] {
        let (mut tx, mut rx) = pair();
        setup(&mut tx);
        let (a, mut w) = UnixStream::pair().unwrap();
        send_rights(&tx, &bytes[..cut], &[a.as_fd()]);
        send_rights(&tx, &bytes[cut..], &[a.as_fd()]);
        drop(a);
        bad(&mut rx);
        eof(&mut w);
    }
    for count in [1, 2, 5] {
        let (mut tx, mut rx) = pair();
        setup(&mut tx);
        let (a, mut w) = UnixStream::pair().unwrap();
        let fds = vec![a.as_fd(); count];
        let frame = if count == 1 {
            ordinary(8, &[0; 8])
        } else {
            bytes.clone()
        };
        send_rights(&tx, &frame, &fds);
        drop(fds);
        drop(a);
        bad(&mut rx);
        eof(&mut w);
    }
}
#[test]
fn partial_eof_is_not_disconnect_and_drops_the_pending_right() {
    let bytes = ordinary(5, &[0; 40]);
    for cut in 1..bytes.len() {
        let (mut tx, mut rx) = pair();
        setup(&mut tx);
        let (a, mut w) = UnixStream::pair().unwrap();
        send_rights(&tx, &bytes[..cut], &[a.as_fd()]);
        drop(a);
        tx.shutdown(Shutdown::Write).unwrap();
        assert_eq!(
            rx.next_setup().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(rx.next_setup().is_err());
        eof(&mut w);
    }
}
#[test]
fn setup_requires_all_three_selections_and_exact_request_shapes() {
    let selects = [
        ordinary(3, &[]),
        ordinary(16, &1u64.to_ne_bytes()),
        ordinary(2, &DEVICE.to_ne_bytes()),
    ];
    for mask in 0..7 {
        let (mut tx, mut rx) = pair();
        for (i, msg) in selects.iter().enumerate() {
            if mask & (1 << i) != 0 {
                tx.write_all(msg).unwrap();
            }
        }
        tx.write_all(&ordinary(9, &[0; 40])).unwrap();
        bad(&mut rx);
    }
    for msg in [
        ordinary(1, &[0; 8]),
        packet(1, 5, &[]),
        packet(1, 9, &[]),
        ordinary(77, &[]),
        ordinary(5, &[0; 40]),
        ordinary(12, &[0; 8]),
        ordinary(3, &[]),
        ordinary(2, &0u64.to_ne_bytes()),
        ordinary(16, &3u64.to_ne_bytes()),
        ordinary(18, &[0xff; 8]),
    ] {
        let (mut tx, mut rx) = pair();
        setup(&mut tx);
        tx.write_all(&msg).unwrap();
        bad(&mut rx);
    }
}
#[test]
fn event_indices_zero_and_one_require_one_owned_right_and_forbid_nofd() {
    for code in [12, 13] {
        for index in [0u64, 1, 2, 256] {
            let (mut tx, mut rx) = pair();
            setup(&mut tx);
            let (a, mut w) = UnixStream::pair().unwrap();
            send_rights(&tx, &ordinary(code, &index.to_ne_bytes()), &[a.as_fd()]);
            drop(a);
            if index > 1 {
                bad(&mut rx);
            } else {
                let (i, file) = match rx.next_setup().unwrap().unwrap() {
                    FileSetupMessage::Kick { index, file } if code == 12 => (index, file),
                    FileSetupMessage::Call { index, file } if code == 13 => (index, file),
                    _ => panic!("wrong event"),
                };
                assert_eq!(u64::from(i), index);
                drop(file);
            }
            eof(&mut w);
        }
    }
}

// Transfer the RAM file through the same receiver used by the socket tests;
// the caller supplies its authorization independently of the memory message.
pub(crate) fn transfer_ram(file: File, body: [u8; 40]) -> (File, [u8; 40]) {
    use std::os::unix::fs::MetadataExt;
    let id = file.metadata().unwrap();
    let (mut front, mut control) = pair();
    setup(&mut front);
    send_rights(&front, &ordinary(5, &body), &[file.as_fd()]);
    drop(file);
    let Some(FileSetupMessage::Memory { body, file }) = control.next_setup().unwrap() else {
        panic!("expected one RAM window");
    };
    let got = file.metadata().unwrap();
    assert_eq!((got.dev(), got.ino()), (id.dev(), id.ino()));
    (file, body)
}
#[test]
fn enable_preserves_index_and_boolean_without_activating_a_worker() {
    let (mut tx, mut rx) = pair();
    setup(&mut tx);
    for i in 0..=1u32 {
        for on in 0..=1u32 {
            let body = [i.to_ne_bytes(), on.to_ne_bytes()].concat();
            tx.write_all(&ordinary(18, &body)).unwrap();
            let Some(FileSetupMessage::Enable { index, enabled }) = rx.next_setup().unwrap() else {
                panic!("expected enable")
            };
            assert_eq!((u32::from(index), enabled), (i, on != 0));
        }
    }
}

#[test]
fn preboot_call_is_inert_until_exact_device_selection() {
    let (mut tx, mut rx) = pair();
    for msg in [ordinary(16, &PROTOCOL.to_ne_bytes()), ordinary(3, &[])] {
        tx.write_all(&msg).unwrap();
    }
    let (a, mut watch) = UnixStream::pair().unwrap();
    send_rights(&tx, &ordinary(13, &1u64.to_ne_bytes()), &[a.as_fd()]);
    drop(a);
    tx.write_all(&ordinary(1, &[])).unwrap();
    tx.write_all(&ordinary(2, &DEVICE.to_ne_bytes())).unwrap();
    let Some(FileSetupMessage::ProvisionalCall { index, mut file }) = rx.next_setup().unwrap()
    else {
        panic!("expected promoted call")
    };
    assert_eq!(index, 1);
    let mut reply = [0; 20];
    tx.read_exact(&mut reply).unwrap();
    assert_eq!(reply.as_slice(), packet(1, 5, &DEVICE.to_ne_bytes()));
    file.write_all(&[0x76]).unwrap();
    let mut b = [0];
    watch.read_exact(&mut b).unwrap();
    assert_eq!(b, [0x76]);
    drop(file);
    eof(&mut watch);
}
#[test]
fn early_call_drops_on_disconnect_duplicate_wrong_lane_or_missing_prerequisite() {
    for case in 0..7 {
        let (mut tx, mut rx) = pair();
        if case != 1 {
            tx.write_all(&ordinary(3, &[])).unwrap();
        }
        if case != 2 {
            tx.write_all(&ordinary(16, &PROTOCOL.to_ne_bytes()))
                .unwrap();
        }
        let (a, mut w) = UnixStream::pair().unwrap();
        let index = if case == 3 { 2u64 } else { 0 };
        let frame = ordinary(
            match case {
                4 => 12,
                5 => 14,
                _ => 13,
            },
            &index.to_ne_bytes(),
        );
        send_rights(&tx, &frame, &[a.as_fd()]);
        if case == 5 {
            send_rights(&tx, &frame, &[a.as_fd()]);
        }
        if case == 6 {
            tx.write_all(&ordinary(2, &0u64.to_ne_bytes())).unwrap();
        }
        drop(a);
        tx.shutdown(Shutdown::Write).unwrap();
        if case == 0 {
            assert!(rx.next_setup().unwrap().is_none());
        } else {
            bad(&mut rx);
        }
        eof(&mut w);
    }
}

#[test]
fn preboot_call_updates_release_old_rights_without_touching_the_peer() {
    let (mut tx, mut rx) = pair();
    tx.write_all(&ordinary(3, &[])).unwrap();
    tx.write_all(&ordinary(16, &PROTOCOL.to_ne_bytes()))
        .unwrap();
    let mut watches = Vec::new();
    for lane in [1u64, 0, 1, 1] {
        let (f, w) = UnixStream::pair().unwrap();
        send_rights(&tx, &ordinary(13, &lane.to_ne_bytes()), &[f.as_fd()]);
        drop(f);
        watches.push(w);
    }
    tx.write_all(&ordinary(2, &DEVICE.to_ne_bytes())).unwrap();
    for (lane, j) in [(0, 1), (1, 3)] {
        let Some(FileSetupMessage::ProvisionalCall { index, mut file }) = rx.next_setup().unwrap()
        else {
            panic!("missing call")
        };
        assert_eq!(index, lane);
        file.write_all(&[0x97]).unwrap();
        let mut b = [0];
        watches[j].read_exact(&mut b).unwrap();
        assert_eq!(b, [0x97]);
    }
    for w in &mut watches {
        eof(w);
    }
}

fn timed_out_at(error: io::Error, expected: &str) {
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(error.to_string(), expected);
}

#[test]
fn setup_timeout_distinguishes_waiting_for_frame_start_from_a_partial_body() {
    for (partial, msg) in [
        (
            false,
            "setup control deadline expired: waiting for frame start",
        ),
        (true, "setup control deadline expired: reading frame body"),
    ] {
        let (mut tx, rx) = UnixStream::pair().unwrap();
        if partial {
            tx.write_all(&ordinary(2, &DEVICE.to_ne_bytes())[..14])
                .unwrap();
        }
        let mut control = FileControlStream::from_authorized_peer_until(
            rx,
            Instant::now() + Duration::from_millis(150),
        );
        timed_out_at(control.next_setup().unwrap_err(), msg);
        assert!(control.next_setup().is_err());
    }
}

#[test]
fn expired_setup_cannot_release_a_negotiated_socket_or_consume_the_next_request() {
    let (mut tx, rx) = UnixStream::pair().unwrap();
    let mut observer = rx.try_clone().unwrap();
    observer
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let end = Instant::now() + Duration::from_millis(200);
    let mut control = FileControlStream::from_authorized_peer_until(rx, end);
    setup(&mut tx);
    tx.write_all(&ordinary(10, &[1; 8])).unwrap();
    assert!(matches!(
        control.next_setup().unwrap(),
        Some(FileSetupMessage::Base(_))
    ));
    // A successfully delivered frame must not give the second one a new
    // budget. The clone observes the queued bytes after the receiver closes.
    let next = ordinary(10, &[2; 8]);
    tx.write_all(&next).unwrap();
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    timed_out_at(
        control.next_setup().unwrap_err(),
        "setup control deadline expired: checking for next setup message",
    );
    let mut bytes = vec![0; next.len()];
    observer.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, next);
    assert!(control.next_setup().is_err());
    let (_tx, rx) = UnixStream::pair().unwrap();
    timed_out_at(
        FileControlStream::from_authorized_peer_until(rx, Instant::now())
            .into_socket()
            .unwrap_err(),
        "setup control deadline expired: releasing negotiated socket",
    );
}

#[test]
fn incomplete_setup_drops_parked_and_partial_rights_at_the_same_deadline() {
    let (mut tx, rx) = UnixStream::pair().unwrap();
    tx.write_all(&ordinary(3, &[])).unwrap();
    tx.write_all(&ordinary(16, &PROTOCOL.to_ne_bytes()))
        .unwrap();
    let (parked, mut p) = UnixStream::pair().unwrap();
    let (partial, mut q) = UnixStream::pair().unwrap();
    send_rights(&tx, &ordinary(13, &0u64.to_ne_bytes()), &[parked.as_fd()]);
    send_rights(
        &tx,
        &ordinary(14, &1u64.to_ne_bytes())[..1],
        &[partial.as_fd()],
    );
    drop((parked, partial));
    // No peer shutdown. A stalled header must time out, not return clean EOF.
    rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    rx.set_write_timeout(Some(Duration::from_millis(80)))
        .unwrap();
    let mut control = FileControlStream::from_authorized_peer(rx);
    timed_out_at(
        control.next_setup().unwrap_err(),
        "setup control deadline expired: reading frame header",
    );
    assert!(control.next_setup().is_err());
    eof(&mut p);
    eof(&mut q);
}

#[test]
fn setup_reply_obeys_deadline_even_if_the_peer_does_not_read() {
    use rustix::net::{send, SendFlags};
    let (mut tx, rx) = UnixStream::pair().unwrap();
    // Fill only the reply direction before handing the receiver to setup.
    loop {
        match send(&rx, &[0; 4096], SendFlags::DONTWAIT | SendFlags::NOSIGNAL) {
            Ok(n) => assert!(n > 0),
            Err(rustix::io::Errno::AGAIN) => break,
            Err(e) => panic!("fill: {e}"),
        }
    }
    tx.write_all(&ordinary(1, &[])).unwrap();
    tx.shutdown(Shutdown::Write).unwrap(); // After a successful reply the next read would be EOF.
    rx.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut control = FileControlStream::from_authorized_peer_until(
        rx,
        Instant::now() + Duration::from_millis(80),
    );
    timed_out_at(
        control.next_setup().unwrap_err(),
        "setup control deadline expired: writing reply",
    );
    assert!(control.next_setup().is_err());
}
