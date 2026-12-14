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
