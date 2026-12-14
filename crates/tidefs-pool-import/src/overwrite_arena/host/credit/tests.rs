// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

const A: [u8; 16] = [1; 16];
const B: [u8; 16] = [2; 16];

#[test]
fn rejects_unfunded_or_ambiguous_protected_write_profile() {
    assert!(ProtectedWrite::new(A, B, 4).is_err());
    assert!(ProtectedWrite::new(A, B, 6).is_err());
    assert!(ProtectedWrite::new(A, A, 5).is_err());
    assert!(ProtectedWrite::new(A, [0; 16], 5).is_err());
}

#[test]
fn reserves_whole_width_without_lending_peer_credit() {
    for (leader, peer) in [(A, B), (B, A)] {
        let profile = ProtectedWrite::new(leader, peer, 5).unwrap();
        let leader_cap = profile.cap(leader).unwrap();
        let peer_cap = profile.cap(peer).unwrap();
        let host_cap = ProtectedWrite::HOST;
        assert_eq!(host_cap.jobs, leader_cap.jobs + peer_cap.jobs);
        assert_eq!(host_cap.grains, leader_cap.grains + peer_cap.grains);
        assert!(profile.cap([3; 16]).is_none());
        let mut used = Credit::default();
        assert!(used.fits(2, leader_cap));
        used.charge(2);
        assert!(!used.fits(2, leader_cap));
        assert!(used.fits(1, leader_cap));
        used.charge(1);
        assert!(!used.fits(1, leader_cap));
        assert!(used.fits(2, host_cap));
        assert!(!used.fits(2, Credit { jobs: 3, grains: 4 }));
        let mut peer_used = Credit::default();
        assert!(peer_used.fits(2, peer_cap));
        peer_used.charge(1);
        assert!(!peer_used.fits(1, peer_cap));
        peer_used.release(1);
        assert!(peer_used.fits(2, peer_cap));
    }
}
