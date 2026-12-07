// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

pub(super) fn post(g: &MmapRegion<()>, base: u16) {
    let v = g.as_volatile_slice();
    let mut h = [0; 40];
    h[..4].copy_from_slice(&40u32.to_le_bytes());
    h[4] = 38;
    h[8..16].copy_from_slice(&UNIQUE.to_le_bytes());
    v.write_slice(&h, HDR).unwrap();
    v.write_slice(&[0x76; 16], OUT).unwrap();
    descriptor(g, 2, GPA + HDR as u64, 40, 1, 1);
    descriptor(g, 1, GPA + OUT as u64, 16, 2, 65535);
    v.write_slice(&2u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % 4))
        .unwrap();
    v.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}

#[test]
fn destroy_replies_once_keeps_idle_cursors_and_rejects_later_work() {
    let (t, n) = fixture();
    for op in 0..4 {
        let mut f = open(&t);
        lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, n);
        handle_tests::check(&mut f, n, OWNER, handle_tests::Op::Open(0, 0), Ok(1));
        let g = &f.guest;
        post(g, 2);
        let mut expected = read::<4096>(g, 0);
        expected[OUT..OUT + 4].copy_from_slice(&16u32.to_le_bytes());
        expected[OUT + 4..OUT + 8].fill(0);
        expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
        let u = US + 4 + 8 * 2;
        expected[u..u + 4].copy_from_slice(&2u32.to_le_bytes());
        expected[u + 4..u + 8].copy_from_slice(&16u32.to_le_bytes());
        expected[US + 2..US + 4].copy_from_slice(&3u16.to_le_bytes());
        for _ in 0..3 {
            let turn = f.export.service_turn().unwrap();
            assert_eq!((turn.hiprio, turn.requests.unwrap()), (0, 3));
            assert_eq!(read::<4096>(g, 0), expected);
        }
        match op {
            0 => post(g, 3),
            1 => post_init(g, 3, 4, 7, 41),
            2 => post_lookup(g, 3, b"other", OWNER.0, 1),
            _ => post_forget(g, 0, n, 1, 3000),
        }
        let before = read::<4096>(g, 0);
        let r = f.export.service_turn();
        if op == 3 {
            assert!(r.is_err())
        } else {
            assert!(r.unwrap().requests.is_err())
        }
        assert_eq!(read::<4096>(g, 0), before);
        assert!(f.export.service_turn().is_err());
    }
}

#[test]
fn destroy_checks_phase_header_shape_and_both_queue_boundaries_before_writing() {
    let (t, _) = fixture();
    for bad in 0..15 {
        let mut f = if bad == 0 {
            pending(&t, FileQueueBases::default(), layout())
        } else {
            open(&t)
        };
        let g = &f.guest;
        post(g, 0);
        let v = g.as_volatile_slice();
        match bad {
            0 => (),
            1 => v.write_slice(&1u32.to_le_bytes(), HDR + 4).unwrap(),
            2 => v.write_slice(&41u32.to_le_bytes(), HDR).unwrap(),
            3 => v.write_slice(&[1], HDR + 16).unwrap(),
            4 => v.write_slice(&0u64.to_le_bytes(), HDR + 8).unwrap(),
            5 => v.write_slice(&(1u64 << 63).to_le_bytes(), HDR + 8).unwrap(),
            6 => v.write_slice(&[1], HDR + 36).unwrap(),
            7 => descriptor(g, 1, GPA + HD as u64, 16, 2, 0),
            8 => descriptor(g, 1, GPA + US as u64, 16, 2, 0),
            9 => descriptor(g, 1, GPA + HDR as u64, 16, 2, 0),
            10 => descriptor(g, 1, GPA + 4090, 16, 2, 0),
            11 => descriptor(g, 1, GPA + OUT as u64, 15, 2, 0),
            12 => descriptor(g, 1, GPA + OUT as u64, 16, 3, 0),
            13 => descriptor(g, 2, GPA + HDR as u64, 40, 1, 2),
            _ => {
                handle_tests::post(g, 0, 0, OWNER, handle_tests::Op::Release(1, 0));
                v.write_slice(&38u32.to_le_bytes(), HDR + 4).unwrap();
            }
        }
        let before = read::<4096>(g, 0);
        assert!(
            f.export.service_turn().unwrap().requests.is_err(),
            "case {bad}"
        );
        assert_eq!(read::<4096>(g, 0), before);
        assert!(f.export.service_turn().is_err());
    }
}
