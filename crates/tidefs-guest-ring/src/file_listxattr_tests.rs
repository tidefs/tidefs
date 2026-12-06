// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

#[test]
fn listxattr_does_not_grant_credit_or_fill_an_empty_list_buffer() {
    use handle_tests::{check, Op::ListXattr};
    let (t, node) = fixture();
    let mut f = open(&t);
    let count = ListXattr {
        size: 0,
        capacity: 8,
        padding: 0,
    };
    let list = ListXattr {
        size: 31,
        capacity: 31,
        padding: 0,
    };
    check(&mut f, 1, OWNER, count, Ok(0));
    check(&mut f, 1, OWNER, list, Ok(0));
    check(&mut f, node, OWNER, count, Err(116));
    check(&mut f, node, (OWNER.0, OWNER.1 ^ 1), list, Err(13));
    check(
        &mut f,
        1,
        OWNER,
        ListXattr {
            size: 0,
            capacity: 8,
            padding: 1,
        },
        Err(95),
    );
    lookup(&mut f, 5, b"\xff", OWNER.0, 1, 0, node);
    check(&mut f, node, OWNER, count, Ok(0));
    check(&mut f, node, OWNER, list, Ok(0));
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    check(&mut f, node, OWNER, list, Err(116));
}

#[test]
fn listxattr_capacity_mismatch_does_not_publish_a_reply() {
    use handle_tests::{post, Op::ListXattr};
    let (t, _) = fixture();
    for (size, capacity) in [(0, 7), (0, 9), (8, 7), (1, 0)] {
        let mut f = open(&t);
        post(
            &f.guest,
            0,
            1,
            OWNER,
            ListXattr {
                size,
                capacity,
                padding: 0,
            },
        );
        let before = read::<4096>(&f.guest, 0);
        assert!(f.export.service_turn().unwrap().requests.is_err());
        assert_eq!(read::<4096>(&f.guest, 0), before);
    }
}

#[test]
fn split_listxattr_buffers_publish_only_the_size_or_an_empty_header() {
    use handle_tests::{post, Op::ListXattr};
    let (t, _) = fixture();
    let mut f = open_with_requests(
        &t,
        FileQueueBases::default(),
        Layout {
            slots: 8,
            ..layout()
        },
    );
    for (base, size, capacity, written) in [(0u16, 0, 8, 24u32), (1, 23, 23, 16)] {
        post(
            &f.guest,
            base,
            1,
            OWNER,
            ListXattr {
                size,
                capacity,
                padding: 0,
            },
        );
        descriptor(&f.guest, 0, GPA + ENTRY as u64, 3, 3, 4);
        descriptor(&f.guest, 4, GPA + ENTRY as u64 + 64, capacity - 3, 2, 0);
        f.guest
            .as_volatile_slice()
            .write_slice(&[0x76; 32], ENTRY + 64)
            .unwrap();
        let mut expected = read::<4096>(&f.guest, 0);
        if size == 0 {
            expected[ENTRY..ENTRY + 3].fill(0);
            expected[ENTRY + 64..ENTRY + 69].fill(0);
        }
        expected[OUT..OUT + 4].copy_from_slice(&written.to_le_bytes());
        expected[OUT + 4..OUT + 8].fill(0);
        expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
        let used = US + 4 + 8 * usize::from(base);
        expected[used..used + 4].copy_from_slice(&2u32.to_le_bytes());
        expected[used + 4..used + 8].copy_from_slice(&written.to_le_bytes());
        expected[US + 2..US + 4].copy_from_slice(&(base + 1).to_le_bytes());
        assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), base + 1);
        assert_eq!(read::<4096>(&f.guest, 0), expected);
    }
}
