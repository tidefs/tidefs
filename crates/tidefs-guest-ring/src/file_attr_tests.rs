// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

// Compare all of shared RAM, not just the published status and length. In
// particular, an error must preserve the frontend's complete attr sentinel.
fn stat(
    f: &mut Frontend,
    base: u16,
    id: u64,
    flags: u32,
    who: (u32, u32),
    answer: std::result::Result<&[u8; 88], i32>,
) {
    stat_target(f, base, id, (flags, u64::MAX), who, answer);
}
fn stat_target(
    f: &mut Frontend,
    base: u16,
    id: u64,
    (flags, fh): (u32, u64),
    who: (u32, u32),
    answer: std::result::Result<&[u8; 88], i32>,
) {
    root_attr::post(&f.guest, base, id, flags, who);
    f.guest
        .as_volatile_slice()
        .write_slice(&fh.to_le_bytes(), DAT + 8)
        .unwrap();
    let mut expected = read::<4096>(&f.guest, 0);
    let (len, errno) = match answer {
        Ok(attr) => {
            expected[ENTRY..ENTRY + 16].fill(0);
            expected[ENTRY + 16..ENTRY + 104].copy_from_slice(attr);
            (120u32, 0i32)
        }
        Err(e) => (16, e),
    };
    expected[OUT..OUT + 4].copy_from_slice(&len.to_le_bytes());
    expected[OUT + 4..OUT + 8].copy_from_slice(&(-errno).to_le_bytes());
    expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
    let used = US + 4 + 8 * usize::from(base % 4);
    expected[used..used + 4].fill(0);
    expected[used + 4..used + 8].copy_from_slice(&len.to_le_bytes());
    expected[US + 2..US + 4].copy_from_slice(&base.wrapping_add(1).to_le_bytes());
    assert_eq!(
        f.export.service_turn().unwrap().requests.unwrap(),
        base.wrapping_add(1)
    );
    assert_eq!(read::<4096>(&f.guest, 0), expected);
}
#[test]
fn exact_file_attributes_survive_a_partial_forget_but_not_the_last() {
    let (t, node) = fixture();
    let mut a = open(&t);
    let mut b = open(&t);
    lookup(&mut a, 0, b"\xff", OWNER.0, 1, 0, node);
    let wire = read::<88>(&a.guest, ENTRY + 40);
    lookup(&mut a, 1, b"\xff", OWNER.0, 1, 0, node);
    stat(&mut a, 2, node, 0, OWNER, Ok(&wire));
    stat(&mut b, 0, node, 0, OWNER, Err(116));
    lookup(&mut b, 1, b"\xff", OWNER.0, 1, 0, node);
    assert_eq!(forget(&mut a, 0, node, 1).unwrap(), 1);
    stat(&mut a, 3, node, 0, OWNER, Ok(&wire));
    stat(&mut a, 4, node, 0, (OWNER.0, OWNER.1 ^ 1), Err(13));
    stat(&mut a, 5, node, 3, OWNER, Err(95));
    assert_eq!(forget(&mut a, 1, node, 1).unwrap(), 2);
    stat(&mut a, 6, node, 0, OWNER, Err(116));
    stat(&mut a, 7, node, 0, (OWNER.0 ^ 1, OWNER.1), Err(13));
    stat(&mut a, 8, 0, 0, OWNER, Err(116));
    stat(&mut b, 2, node, 0, OWNER, Ok(&wire));
    // Dropping the lookup reference retires only that attachment's node id,
    // never the file. A fresh lookup can advertise it again.
    lookup(&mut a, 9, b"\xff", OWNER.0, 1, 0, node);
    stat(&mut a, 10, node, 0, OWNER, Ok(&wire));
}
#[test]
fn file_size_and_rounded_block_count_match_lookup_at_sector_boundaries() {
    for (n, blocks) in [(0usize, 0u64), (512, 1), (513, 2)] {
        let (t, node) = fixture_with_data(&vec![9; n]);
        let mut f = open(&t);
        post_lookup(&f.guest, 0, b"\xff", OWNER.0, 1);
        assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
        assert_eq!(read::<4>(&f.guest, OUT), 144u32.to_le_bytes());
        let wire = read::<88>(&f.guest, ENTRY + 40);
        assert_eq!(&wire[..8], &node.to_le_bytes());
        assert_eq!(&wire[8..16], &(n as u64).to_le_bytes());
        assert_eq!(&wire[16..24], &blocks.to_le_bytes());
        assert_eq!(&wire[60..64], &0o100400u32.to_le_bytes());
        stat(&mut f, 1, node, 0, OWNER, Ok(&wire));
    }
}

#[test]
fn descriptor_stat_survives_forget_but_not_release() {
    use handle_tests::{check, Op};
    let (t, node) = fixture();
    let mut a = open(&t);
    let mut b = open(&t);
    lookup(&mut a, 0, b"\xff", OWNER.0, 1, 0, node);
    let attr = read::<88>(&a.guest, ENTRY + 40);
    check(&mut a, node, OWNER, Op::Open(0, 0), Ok(1));
    lookup(&mut b, 0, b"\xff", OWNER.0, 1, 0, node);
    stat_target(&mut b, 1, node, (1, 1), OWNER, Err(9));
    assert_eq!(forget(&mut a, 0, node, 1).unwrap(), 1);
    stat_target(&mut a, 2, node, (1, 1), OWNER, Ok(&attr));
    stat_target(&mut a, 3, node, (0, 1), OWNER, Err(116));
    stat_target(&mut a, 4, node + 1, (1, 1), OWNER, Err(9));
    stat_target(&mut a, 5, node, (1, 0), (OWNER.0 ^ 1, OWNER.1), Err(13));
    stat_target(&mut a, 6, node, (3, 1), OWNER, Err(95));
    check(&mut a, node, OWNER, Op::Release(1, 0), Ok(0));
    lookup(&mut a, 8, b"\xff", OWNER.0, 1, 0, node);
    stat_target(&mut a, 9, node, (1, 1), OWNER, Err(9));
    stat_target(&mut a, 10, node, (0, 1), OWNER, Ok(&attr));
}

#[test]
fn issued_node_and_open_handle_require_verified_metadata() {
    use handle_tests::{check, Op};
    use std::{fs, os::unix::fs::FileExt};
    let (t, node) = fixture();
    let member = t.path().join("member");
    let image = fs::read(&member).unwrap();
    let mut f = open(&t);
    lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
    let attr = read::<88>(&f.guest, ENTRY + 40);
    check(&mut f, node, OWNER, Op::Open(0, 0), Ok(1));
    let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
    for (i, role) in [5, 6, 7].into_iter().enumerate() {
        let at = last_leaf_payload(&image, role);
        let base = 2 + 3 * i as u16;
        raw.write_all_at(&[image[at] ^ 1], at as u64).unwrap();
        stat(&mut f, base, node, 0, OWNER, Err(5));
        stat_target(&mut f, base + 1, node, (1, 1), OWNER, Err(5));
        raw.write_all_at(&image[at..=at], at as u64).unwrap();
        stat_target(&mut f, base + 2, node, (1, 1), OWNER, Ok(&attr));
    }
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    check(&mut f, node, OWNER, Op::Release(1, 0), Ok(0));
    assert!(fs::read(&member).unwrap() == image);
}
