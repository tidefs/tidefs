// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

fn post(f: &Frontend, base: u16, node: u64, who: (u32, u32)) {
    let g = &f.guest;
    let mut hdr = [0; 40];
    hdr[..4].copy_from_slice(&40u32.to_le_bytes());
    hdr[4..8].copy_from_slice(&17u32.to_le_bytes());
    hdr[8..16].copy_from_slice(&UNIQUE.to_le_bytes());
    hdr[16..24].copy_from_slice(&node.to_le_bytes());
    hdr[24..28].copy_from_slice(&who.0.to_le_bytes());
    hdr[28..32].copy_from_slice(&who.1.to_le_bytes());
    let mem = g.as_volatile_slice();
    mem.write_slice(&hdr, HDR).unwrap();
    mem.write_slice(&[0x76; 16], OUT).unwrap();
    mem.write_slice(&[0xa6; 80], ENTRY).unwrap();
    descriptor(g, 0, GPA + HDR as u64, 40, 1, 1);
    descriptor(g, 1, GPA + OUT as u64, 16, 3, 2);
    descriptor(g, 2, GPA + ENTRY as u64, 80, 2, u16::MAX);
    mem.write_slice(&0u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % 4))
        .unwrap();
    mem.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}

#[test]
fn statfs_reports_the_pinned_pool_and_counts_distinct_inodes() {
    let (t, node) = fixture();
    let free = {
        let reader = tidefs_local_member::MemberReader::open(&t.path().join("member"), ID).unwrap();
        reader.recover_pool(0).unwrap().remaining_append_bytes() / 4096
    };
    let mut f = open(&t);
    let check = |f: &mut Frontend, node, who, errno: i32| {
        let base = index(&f.guest, US + 2).unwrap();
        post(f, base, node, who);
        let mut expected = read::<4096>(&f.guest, 0);
        let written = if errno == 0 {
            expected[ENTRY..ENTRY + 80].fill(0);
            for (i, n) in [256u64, free, 0, 56, 53].iter().enumerate() {
                expected[ENTRY + 8 * i..ENTRY + 8 * i + 8].copy_from_slice(&n.to_le_bytes());
            }
            for (i, n) in [4096u32, 255, 4096].iter().enumerate() {
                expected[ENTRY + 40 + 4 * i..ENTRY + 44 + 4 * i].copy_from_slice(&n.to_le_bytes());
            }
            96u32
        } else {
            16
        };
        expected[OUT..OUT + 4].copy_from_slice(&written.to_le_bytes());
        expected[OUT + 4..OUT + 8].copy_from_slice(&(-errno).to_le_bytes());
        expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
        let used = US + 4 + 8 * usize::from(base % 4);
        expected[used..used + 4].fill(0);
        expected[used + 4..used + 8].copy_from_slice(&written.to_le_bytes());
        expected[US + 2..US + 4].copy_from_slice(&base.wrapping_add(1).to_le_bytes());
        assert_eq!(
            f.export.service_turn().unwrap().requests.unwrap(),
            base.wrapping_add(1)
        );
        assert_eq!(read::<4096>(&f.guest, 0), expected);
    };
    check(&mut f, 1, OWNER, 0);
    check(&mut f, node, OWNER, 116);
    check(&mut f, node, (OWNER.0 ^ 1, OWNER.1), 13);
    lookup(&mut f, 3, b"\xff", OWNER.0, 1, 0, node);
    check(&mut f, node, OWNER, 0);
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    check(&mut f, node, OWNER, 116);
}

#[test]
fn header_only_statfs_does_not_alias_init_or_destroy() {
    let (t, _) = fixture();
    // INIT without an argument, a DESTROY with a body, a short statfs body,
    // and a body overlapping its own header must not publish guest bytes.
    for (opcode, size, capacity, offset) in [
        (26u32, 104u32, 64, ENTRY),
        (38, 40, 80, ENTRY),
        (17, 40, 79, ENTRY),
        (17, 40, 80, OUT),
    ] {
        let mut f = if opcode == 26 {
            pending(&t, FileQueueBases::default(), layout())
        } else {
            open(&t)
        };
        post(&f, 0, 1, OWNER);
        let mem = f.guest.as_volatile_slice();
        mem.write_slice(&size.to_le_bytes(), HDR).unwrap();
        mem.write_slice(&opcode.to_le_bytes(), HDR + 4).unwrap();
        if opcode != 17 {
            mem.write_slice(&0u64.to_le_bytes(), HDR + 16).unwrap();
        }
        descriptor(&f.guest, 2, GPA + offset as u64, capacity, 2, u16::MAX);
        let before = read::<4096>(&f.guest, 0);
        assert!(f.export.service_turn().unwrap().requests.is_err());
        assert_eq!(read::<4096>(&f.guest, 0), before);
    }
}
