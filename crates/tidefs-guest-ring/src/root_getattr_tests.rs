// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

pub(super) fn post(g: &MmapRegion<()>, base: u16, node: u64, flags: u32, who: (u32, u32)) {
    let mut h = [0; 40];
    h[..4].copy_from_slice(&56u32.to_le_bytes());
    h[4] = 3;
    h[8..16].copy_from_slice(&UNIQUE.to_le_bytes());
    h[16..24].copy_from_slice(&node.to_le_bytes());
    h[24..28].copy_from_slice(&who.0.to_le_bytes());
    h[28..32].copy_from_slice(&who.1.to_le_bytes());
    let v = g.as_volatile_slice();
    let mut arg = [0; 16];
    arg[..4].copy_from_slice(&flags.to_le_bytes());
    arg[8..].copy_from_slice(&u64::MAX.to_le_bytes()); // ignored unless a handle was requested
    for (off, slice) in [
        (HDR, h.as_slice()),
        (DAT, arg.as_slice()),
        (OUT, &[0x76; 16]),
        (ENTRY, &[0xa6; 104]),
    ] {
        v.write_slice(slice, off).unwrap();
    }
    for (i, off, len, f, next) in [
        (0, HDR, 40, 1, 2),
        (2, DAT, 16, 1, 1),
        (1, OUT, 16, 3, 3),
        (3, ENTRY, 104, 2, 65535),
    ] {
        descriptor(g, i, GPA + off as u64, len, f, next);
    }
    v.write_slice(&0u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % 4))
        .unwrap();
    v.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}
fn check(f: &mut Frontend, base: u16, id: u64, flags: u32, who: (u32, u32), errno: i32) {
    post(&f.guest, base, id, flags, who);
    let mut expected = read::<4096>(&f.guest, 0);
    let len = if errno == 0 { 120u32 } else { 16 };
    expected[OUT..OUT + 4].copy_from_slice(&len.to_le_bytes());
    expected[OUT + 4..OUT + 8].copy_from_slice(&(-errno).to_le_bytes());
    expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
    if errno == 0 {
        let a = &mut expected[ENTRY..ENTRY + 104];
        a.fill(0);
        a[16..24].copy_from_slice(&1u64.to_le_bytes());
        for (off, val) in [
            (76, 0o40500),
            (80, 2),
            (84, OWNER.0),
            (88, OWNER.1),
            (96, 4096),
        ] {
            a[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
    }
    expected[US + 2..US + 4].copy_from_slice(&(base + 1).to_le_bytes());
    let u = US + 4 + 8 * usize::from(base % 4);
    expected[u..u + 4].fill(0);
    expected[u + 4..u + 8].copy_from_slice(&len.to_le_bytes());
    let turn = f.export.service_turn().unwrap();
    assert_eq!((turn.hiprio, turn.requests.unwrap()), (0, base + 1));
    assert_eq!(read::<4096>(&f.guest, 0), expected);
}
#[test]
fn root_stat_checks_identity_before_publishing_the_attribute_body() {
    use std::{fs, os::unix::fs::FileExt};
    let (t, _) = fixture();
    let path = t.path().join("member");
    let image = fs::read(&path).unwrap();
    for (role, needed) in [(1, true), (5, true), (2, false), (6, false), (7, false)] {
        let mut f = open(&t);
        let at = last_leaf_payload(&image, role);
        let raw = fs::OpenOptions::new().write(true).open(&path).unwrap();
        raw.write_all_at(&[image[at] ^ 1], at as u64).unwrap();
        check(&mut f, 0, 1, 0, (OWNER.0 ^ 1, OWNER.1), 13);
        check(&mut f, 1, 1, 1, OWNER, 95);
        check(&mut f, 2, 1, 0, OWNER, if needed { 5 } else { 0 });
        raw.write_all_at(&image[at..=at], at as u64).unwrap();
        check(&mut f, 3, 1, 0, OWNER, 0);
    }
    assert!(fs::read(path).unwrap() == image);
}
#[test]
fn root_stat_matches_read_only_export_and_neither_spends_nor_grants_a_credit() {
    let (t, node) = fixture();
    let mut f = open(&t);
    for (base, (id, flags, who, errno)) in [
        (1, 0, OWNER, 0i32),
        (1, 1, OWNER, 95),
        (node, 0, OWNER, 116),
        (1, 0, (OWNER.0 ^ 1, OWNER.1), 13),
        (node, 1, (OWNER.0, OWNER.1 ^ 1), 13),
    ]
    .into_iter()
    .enumerate()
    {
        let base = base as u16;
        check(&mut f, base, id, flags, who, errno);
    }
    // The limit is one distinct node. A spurious root grant would fill it.
    lookup(&mut f, 5, b"\xff", OWNER.0, 1, 0, node);
    post(&f.guest, 6, 1, 0, OWNER);
    assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 7);
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    lookup(&mut f, 7, b"other", OWNER.0, 1, 0, node + 1);
}
#[test]
fn premature_or_mismatched_getattr_never_publishes_attributes() {
    let (t, _) = fixture();
    for case in 0..4 {
        let mut f = if case == 0 {
            pending(&t, FileQueueBases::default(), layout())
        } else {
            open(&t)
        };
        post(&f.guest, 0, 1, 0, OWNER);
        match case {
            1 => descriptor(&f.guest, 3, GPA + ENTRY as u64, 128, 2, 65535),
            2 => descriptor(&f.guest, 3, GPA + HU as u64, 104, 2, 65535),
            3 => {
                f.guest
                    .as_volatile_slice()
                    .write_slice(&1u32.to_le_bytes(), HDR + 4)
                    .unwrap();
            }
            _ => (),
        }
        let before = read::<4096>(&f.guest, 0);
        assert!(f.export.service_turn().unwrap().requests.is_err());
        assert_eq!(read::<4096>(&f.guest, 0), before);
        assert!(f.export.service_turn().is_err());
    }
}
