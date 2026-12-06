// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::net::Shutdown;
use tidefs_local_member::{LocalPool, LABEL_AREA_BYTES};

fn volume() -> (tempfile::TempDir, ReadOnlyExport) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let volume = DatasetId([4; 16]);
    let mut pool = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    pool.create_volume(volume, 8192).unwrap();
    drop(pool);
    (
        dir,
        ReadOnlyExport::open(&path, id, volume, 0, false).unwrap(),
    )
}
fn frame(code: u32, flags: u32, bytes: &[u8]) -> Vec<u8> {
    [
        code.to_le_bytes().as_slice(),
        &flags.to_le_bytes(),
        &(bytes.len() as u32).to_le_bytes(),
        bytes,
    ]
    .concat()
}

#[test]
fn stop_before_binding_replies_and_can_configure_a_fresh_base() {
    let (_dir, disk) = volume();
    let (sock, mut peer) = UnixStream::pair().unwrap();
    peer.write_all(&frame(3, 1, &[])).unwrap();
    let mut expected = Vec::new();
    for n in [65535u32, 7] {
        let state = [0u32.to_le_bytes(), n.to_le_bytes()].concat();
        peer.write_all(&frame(10, 1, &state)).unwrap();
        peer.write_all(&frame(11, 1, &[0; 8])).unwrap();
        expected.extend(frame(11, 5, &state));
    }
    peer.shutdown(Shutdown::Write).unwrap();
    let outcome = run(sock, Disk::Pinned(disk));
    assert!(
        outcome.is_ok(),
        "setup stop closed the control connection: {outcome:?}"
    );
    let mut got = Vec::new();
    peer.read_to_end(&mut got).unwrap();
    assert_eq!(got, expected);
}

#[test]
fn a_second_stop_without_a_new_base_cannot_repeat_the_cursor() {
    let (_dir, disk) = volume();
    let (sock, mut peer) = UnixStream::pair().unwrap();
    let state = [0u32.to_le_bytes(), 513u32.to_le_bytes()].concat();
    for (code, b) in [
        (3, &[][..]),
        (10, &state[..]),
        (11, &[0; 8][..]),
        (11, &[0; 8][..]),
    ] {
        peer.write_all(&frame(code, 1, b)).unwrap();
    }
    peer.shutdown(Shutdown::Write).unwrap();
    assert!(run(sock, Disk::Pinned(disk))
        .unwrap_err()
        .to_string()
        .contains("without base"));
    let mut replies = Vec::new();
    peer.read_to_end(&mut replies).unwrap();
    assert_eq!(replies, frame(11, 5, &state));
}

#[test]
fn rebind_after_setup_stop_returns_the_consumed_cursor_when_paused() {
    use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    use std::{
        io::IoSlice,
        mem::MaybeUninit,
        os::{fd::AsFd, unix::fs::FileExt},
        time::Duration,
    };
    fn send_fd(sock: &mut UnixStream, code: u32, b: &[u8], fd: &impl AsFd) {
        let packet = frame(code, 1, b);
        let fds = [fd.as_fd()];
        let mut bytes = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut aux = SendAncillaryBuffer::new(&mut bytes);
        assert!(aux.push(SendAncillaryMessage::ScmRights(&fds)));
        let n = sendmsg(
            &*sock,
            &[IoSlice::new(&packet)],
            &mut aux,
            SendFlags::empty(),
        )
        .unwrap();
        assert!(n > 0);
        sock.write_all(&packet[n..]).unwrap();
    }
    let (_dir, disk) = volume();
    let (sock, mut peer) = UnixStream::pair().unwrap();
    let worker = std::thread::spawn(move || run(sock, Disk::Pinned(disk)));
    let ram = tempfile::tempfile().unwrap();
    ram.set_len(4096).unwrap();
    let desc = |at: u64, n: u32, flags: u16, next: u16| {
        [
            at.to_le_bytes().as_slice(),
            &n.to_le_bytes(),
            &flags.to_le_bytes(),
            &next.to_le_bytes(),
        ]
        .concat()
    };
    ram.write_all_at(&desc(768, 16, 1, 1), 0).unwrap();
    ram.write_all_at(&desc(1024, 1, 2, 0), 16).unwrap();
    ram.write_all_at(&4u32.to_le_bytes(), 768).unwrap(); // FLUSH, sector zero
    ram.write_all_at(&[0xff], 1024).unwrap();
    ram.write_all_at(&u16::MAX.to_le_bytes(), 514).unwrap();
    // Zero-filled avail.idx = 0: one head after the configured 65535.
    let words = |v: &[u64]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>();
    let state = |n: u32| [0u32.to_le_bytes(), n.to_le_bytes()].concat();
    for (code, b) in [(3, vec![]), (2, words(&[FEATURES])), (16, words(&[CONFIG]))] {
        peer.write_all(&frame(code, 1, &b)).unwrap();
    }
    send_fd(&mut peer, 5, &words(&[1, 0, 4096, 0, 0]), &ram);
    // Abort the first configuration without a kick FD. Its *configured* index
    // must be returned without mapping RAM: it differs from used.idx=65535.
    let (old_call, mut old_call_peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    for (code, b) in [
        (8, state(4)),
        (9, words(&[0, 0, 512, 256, 0])),
        (10, state(513)),
        (18, state(1)),
    ] {
        peer.write_all(&frame(code, 1, &b)).unwrap();
    }
    send_fd(&mut peer, 13, &words(&[0]), &old_call);
    drop(old_call);
    peer.write_all(&frame(11, 1, &state(0))).unwrap();
    let expected = frame(11, 5, &state(513));
    let mut got = vec![0; expected.len()];
    peer.read_exact(&mut got).unwrap();
    assert_eq!(got, expected);
    old_call_peer.set_nonblocking(true).unwrap();
    assert_eq!(old_call_peer.read(&mut [0]).unwrap(), 0);
    let mut sentinel = [0; 1];
    ram.read_exact_at(&mut sentinel, 1024).unwrap();
    assert_eq!(sentinel, [0xff]);
    // Reuse device-wide negotiation and memory, but supply all queue fields anew.
    for (code, b) in [
        (8, state(4)),
        (9, words(&[0, 0, 512, 256, 0])),
        (10, state(65535)),
    ] {
        peer.write_all(&frame(code, 1, &b)).unwrap();
    }
    let (kick, _kick_peer) = UnixStream::pair().unwrap();
    let (call, mut call_peer) = UnixStream::pair().unwrap();
    send_fd(&mut peer, 12, &words(&[0]), &kick);
    send_fd(&mut peer, 13, &words(&[0]), &call);
    peer.write_all(&frame(18, 1, &state(1))).unwrap();
    let mut tick = [0; 8];
    call_peer
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    call_peer.read_exact(&mut tick).unwrap();
    assert_eq!(u64::from_ne_bytes(tick), 1);
    let mut status = [0xff];
    ram.read_exact_at(&mut status, 1024).unwrap();
    assert_eq!(status, [0]);
    peer.write_all(&frame(18, 1, &state(0))).unwrap();
    peer.write_all(&frame(11, 1, &state(0))).unwrap();
    peer.shutdown(Shutdown::Write).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut reply = Vec::new();
    peer.read_to_end(&mut reply).unwrap();
    worker.join().unwrap().unwrap();
    assert_eq!(reply, frame(11, 5, &state(0)));
}
