// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

pub(super) fn post_init(g: &MmapRegion<()>, base: u16, slots: u16, major: u32, minor: u32) {
    let v = g.as_volatile_slice();
    let mut header = [0; 40];
    header[..4].copy_from_slice(&104u32.to_le_bytes());
    header[4] = 26;
    header[8..16].copy_from_slice(&UNIQUE.to_le_bytes());
    let mut offer = [0; 64];
    offer[..4].copy_from_slice(&major.to_le_bytes());
    offer[4..8].copy_from_slice(&minor.to_le_bytes());
    offer[8..20].fill(0xff);
    for (offset, bytes) in [
        (HDR, header.as_slice()),
        (DAT, offer.as_slice()),
        (OUT, &[0x76; 16]),
        (ENTRY, &[0x92; 64]),
    ] {
        v.write_slice(bytes, offset).unwrap();
    }
    for (i, off, len, f, next) in [
        (2, HDR, 40, 1, 1),
        (1, DAT, 64, 1, 3),
        (3, OUT, 16, 3, 0),
        (0, ENTRY, 64, 2, 65535),
    ] {
        descriptor(g, i, GPA + off as u64, len, f, next);
    }
    v.write_slice(&2u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % slots))
        .unwrap();
    v.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}
#[test]
fn full_init_publishes_only_negotiated_bytes_then_admits_lookup() {
    let (t, node) = fixture();
    let mut f = pending(&t, FileQueueBases::default(), layout());
    // New major invites a retry; too-old minor and major return EPROTO. No
    // proposal/decline discloses bytes outside its reported reply length.
    for (base, major, minor, written, errno) in [
        (0u16, 8u32, 0u32, 24u32, 0i32),
        (1, 7, 37, 16, -71),
        (2, 6, 99, 16, -71),
        (3, 7, 99, 80, 0),
    ] {
        post_init(&f.guest, base, 4, major, minor);
        let mut expected = read::<4096>(&f.guest, 0);
        expected[OUT..OUT + 4].copy_from_slice(&written.to_le_bytes());
        expected[OUT + 4..OUT + 8].copy_from_slice(&errno.to_le_bytes());
        expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
        if written > 16 {
            expected[ENTRY..ENTRY + 8].copy_from_slice(&[7, 0, 0, 0, 41, 0, 0, 0]);
        }
        if written == 80 {
            expected[ENTRY + 8..ENTRY + 64].fill(0);
            expected[ENTRY + 14] = 0x40;
            expected[ENTRY + 28] = 1;
            expected[ENTRY + 21] = 0x10;
            expected[ENTRY + 24] = 1;
        }
        let u = US + 4 + 8 * usize::from(base % 4);
        expected[u..u + 4].copy_from_slice(&2u32.to_le_bytes());
        expected[u + 4..u + 8].copy_from_slice(&written.to_le_bytes());
        expected[US + 2..US + 4].copy_from_slice(&(base + 1).to_le_bytes());
        let turn = f.export.service_turn().unwrap();
        assert_eq!((turn.hiprio, turn.requests.unwrap()), (0, base + 1));
        assert_eq!(read::<4096>(&f.guest, 0), expected);
    }
    lookup(&mut f, 4, b"\xff", OWNER.0, 1, 0, node);
}
#[test]
fn negotiation_gates_both_queues_and_rejects_repeated_init() {
    let (t, node) = fixture();
    for case in 0..5 {
        let mut f = pending(&t, FileQueueBases::default(), layout());
        if case < 2 {
            let empty = f.export.service_turn().unwrap();
            assert_eq!(empty.requests.unwrap(), 0);
        }
        match case {
            0 => post_lookup(&f.guest, 0, b"\xff", OWNER.0, 1),
            1 => post_forget(&f.guest, 0, node, 1, 3000),
            2 => {
                post_init(&f.guest, 0, 4, 7, 41);
                descriptor(&f.guest, 0, GPA + HU as u64, 64, 2, 65535);
            }
            _ => {
                post_init(&f.guest, 0, 4, if case == 3 { 8 } else { 7 }, 41);
                assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
                if case == 3 {
                    post_lookup(&f.guest, 1, b"\xff", OWNER.0, 1);
                } else {
                    post_init(&f.guest, 1, 4, 7, 41);
                }
            }
        }
        let before = read::<4096>(&f.guest, 0);
        let r = f.export.service_turn();
        if case == 1 {
            assert!(r.is_err());
        } else {
            assert!(r.unwrap().requests.is_err());
        }
        assert_eq!(read::<4096>(&f.guest, 0), before);
        assert!(f.export.service_turn().is_err());
    }
}

#[test]
fn accepted_minor_never_exceeds_offer_or_profile_and_keeps_optional_flags_clear() {
    let (t, node) = fixture();
    for offered in [38u32, 39, 40, 41, 42, u32::MAX] {
        let mut f = pending(&t, FileQueueBases::default(), layout());
        post_init(&f.guest, 0, 4, 7, offered);
        assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
        let mut expected = [0u8; 64];
        expected[..4].copy_from_slice(&7u32.to_le_bytes());
        expected[4..8].copy_from_slice(&offered.min(41).to_le_bytes());
        expected[14] = 0x40;
        expected[28] = 1;
        expected[20..24].copy_from_slice(&4096u32.to_le_bytes());
        expected[24..28].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(read::<64>(&f.guest, ENTRY), expected);
        lookup(&mut f, 1, b"\xff", OWNER.0, 1, 0, node);
    }
}

#[test]
fn page_limit_requires_the_low_word_offer_and_does_not_echo_other_flags() {
    let (t, _) = fixture();
    for (low, high, reply) in [
        (0u32, 0u32, 0u16),
        (0, 1 << 22, 0),
        (!(1 << 22), u32::MAX, 0),
        (1 << 22, 0, 1),
    ] {
        let mut f = pending(&t, FileQueueBases::default(), layout());
        post_init(&f.guest, 0, 4, 7, 38);
        let mem = f.guest.as_volatile_slice();
        mem.write_slice(&low.to_le_bytes(), DAT + 12).unwrap();
        mem.write_slice(&high.to_le_bytes(), DAT + 16).unwrap();
        assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
        assert_eq!(
            read::<4>(&f.guest, ENTRY + 12),
            (u32::from(reply) << 22).to_le_bytes()
        );
        assert_eq!(read::<2>(&f.guest, ENTRY + 28), reply.to_le_bytes());
        assert_eq!(read::<4>(&f.guest, ENTRY + 32), [0; 4]);
    }
}
