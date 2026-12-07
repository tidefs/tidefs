// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

// GET and LIST have the same size/padding argument and reply layout. GET
// appends a key to that argument. Snapshot all RAM after constructing it.
fn post_get(f: &Frontend, node: u64, who: (u32, u32), key: &[u8], size: u32) -> u16 {
    let g = &f.guest;
    let base = index(g, US + 2).unwrap();
    let capacity = if size == 0 { 8 } else { size };
    handle_tests::post(
        g,
        base,
        node,
        who,
        handle_tests::Op::ListXattr {
            size,
            capacity,
            padding: 0,
        },
    );
    let len = 8 + u32::try_from(key.len()).unwrap();
    let mem = g.as_volatile_slice();
    mem.write_slice(&(40 + len).to_le_bytes(), HDR).unwrap();
    mem.write_slice(&22u32.to_le_bytes(), HDR + 4).unwrap();
    mem.write_slice(key, DAT + 8).unwrap();
    descriptor(g, 1, GPA + DAT as u64, len, 1, 3);
    base
}
fn expect_error(f: &mut Frontend, node: u64, who: (u32, u32), key: &[u8], size: u32, errno: i32) {
    let base = post_get(f, node, who, key, size);
    let mut expected = read::<4096>(&f.guest, 0);
    expected[OUT..OUT + 4].copy_from_slice(&16u32.to_le_bytes());
    expected[OUT + 4..OUT + 8].copy_from_slice(&(-errno).to_le_bytes());
    expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
    let used = US + 4 + 8 * usize::from(base % 4);
    expected[used..used + 4].copy_from_slice(&2u32.to_le_bytes());
    expected[used + 4..used + 8].copy_from_slice(&16u32.to_le_bytes());
    expected[US + 2..US + 4].copy_from_slice(&base.wrapping_add(1).to_le_bytes());
    assert_eq!(
        f.export.service_turn().unwrap().requests.unwrap(),
        base.wrapping_add(1)
    );
    assert_eq!(read::<4096>(&f.guest, 0), expected);
}

#[test]
fn a_missing_user_key_does_not_return_an_empty_value_or_grant_a_lookup() {
    let (t, node) = fixture();
    let mut f = open(&t);
    let key = b"user.\xff\0";
    expect_error(&mut f, 1, OWNER, key, 0, 61);
    expect_error(&mut f, node, OWNER, key, 31, 116);
    lookup(&mut f, 2, b"\xff", OWNER.0, 1, 0, node);
    expect_error(&mut f, node, OWNER, key, 31, 61);
    expect_error(&mut f, node, (OWNER.0, OWNER.1 ^ 1), key, 0, 13);
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    expect_error(&mut f, node, OWNER, key, 0, 116);
}

#[test]
fn only_well_formed_user_names_report_absence() {
    let (t, _) = fixture();
    let mut f = open(&t);
    for (key, errno) in [
        (b"user.a\0b\0".as_slice(), 22),
        (b"user.a", 22),
        (b"\0", 22),
        (b"user.\0", 22),
        (b"security.label\0", 95),
        (b"trusted.x\0", 95),
    ] {
        expect_error(&mut f, 1, OWNER, key, 8, errno);
    }
    let mut key = [b'x'; 256];
    key[..5].copy_from_slice(b"user.");
    key[255] = 0;
    expect_error(&mut f, 1, OWNER, &key, 0, 61);
    let mut oversized = [b'x'; 257];
    oversized[..5].copy_from_slice(b"user.");
    oversized[256] = 0;
    post_get(&f, 1, OWNER, &oversized, 0);
    let before = read::<4096>(&f.guest, 0);
    assert!(f.export.service_turn().unwrap().requests.is_err());
    assert_eq!(read::<4096>(&f.guest, 0), before);
}
