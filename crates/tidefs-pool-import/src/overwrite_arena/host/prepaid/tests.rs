// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustix::net::{socketpair, AddressFamily, SocketFlags, SocketType};

#[test]
fn replacement_needs_both_closed_control_and_a_different_import_inode() {
    let old = tempfile::tempfile().unwrap();
    let new = tempfile::tempfile().unwrap();
    let (broker, mount) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None).unwrap();
    let pid = Pid::from_raw(42).unwrap();
    let registered = Registered::answer(broker, pid, old.try_clone().unwrap(),
                                        Credit { jobs: 1, grains: 2 }).unwrap();
    let mut bytes = [0; 10];
    let response = recvmsg(&mount, &mut [IoSliceMut::new(&mut bytes)],
                           &mut RecvAncillaryBuffer::default(), RecvFlags::DONTWAIT).unwrap();
    assert_eq!(response.bytes, bytes.len());
    assert_eq!(&bytes, b"TIDARPA1\x01\x02");
    assert!(!registered.retired_before(&new).unwrap());
    // A live writer's unexpected control data does not mark its grant drained.
    assert_eq!(send(&mount, b"X", SendFlags::NOSIGNAL).unwrap(), 1);
    assert!(!registered.retired_before(&new).unwrap());
    drop(mount);
    assert!(!registered.retired_before(&old).unwrap());
    assert!(registered.retired_before(&new).unwrap());
}

#[test]
#[ignore = "requires root on a named disposable Linux guest"]
fn full_listener_never_makes_a_stale_grant_retryable() {
    use rustix::net::{accept_with, bind, listen, socket_with, SocketAddrUnix};
    use std::{fs::DirBuilder, os::unix::fs::DirBuilderExt};

    let dir = tempfile::tempdir().unwrap();
    let sockets = dir.path().join("sockets");
    DirBuilder::new().mode(0o700).create(&sockets).unwrap();
    let flags = super::super::flags();
    let listener = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None).unwrap();
    let address = SocketAddrUnix::new(sockets.join(Lane::Write.name())).unwrap();
    bind(&listener, &address).unwrap();
    listen(&listener, 0).unwrap();
    let (occupant, broker) = open_connection(&sockets, Lane::Write).unwrap();
    let (control, counterpart) =
        socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None).unwrap();
    let grant = Grant { control, broker, cap: Credit { jobs: 1, grains: 2 } };
    assert!(grant.connect(&sockets).unwrap().is_none());

    drop(accept_with(&listener, flags).unwrap());
    drop(occupant);
    let connection = grant.connect(&sockets).unwrap().expect("drained listener");
    assert!(try_open_connection(&sockets, Lane::Write).unwrap().is_none());
    drop(counterpart);
    let error = grant.connect(&sockets).unwrap_err();
    assert!(error.to_string().contains("startup grant belongs to a stopped broker"));
    drop(connection);
}
