// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

#[test]
fn translated_ranges_match_wide_arithmetic_including_near_u64_max() {
    for base in [0, 5, u64::MAX - 70, u64::MAX - 2] {
        for size in 0..=64 {
            for delta in -1i128..=65 {
                let Ok(addr) = u64::try_from(i128::from(base) + delta) else {
                    continue;
                };
                for span in [0u64, 1, 2, 16, 63, 64, 65, u64::MAX] {
                    let expected = if addr >= base
                        && span > 0
                        && u128::from(addr) + u128::from(span)
                            <= u128::from(base) + u128::from(size)
                    {
                        Some((addr - base) as usize)
                    } else {
                        None
                    };
                    assert_eq!(offset(base, size, addr, span).ok(), expected);
                }
            }
        }
    }
}
struct Wire {
    num: [u8; 8],
    addr: [u8; 40],
    base: [u8; 8],
}
impl Wire {
    fn new(index: u32, off: u64) -> Self {
        let mut w = Self {
            num: [0; 8],
            addr: [0; 40],
            base: [0; 8],
        };
        for dst in [&mut w.num[..], &mut w.addr, &mut w.base] {
            dst[..4].copy_from_slice(&index.to_ne_bytes());
        }
        w.num[4..].copy_from_slice(&4u32.to_ne_bytes());
        w.base[4..].copy_from_slice(&(41 + index).to_ne_bytes());
        for (o, delta) in [(8, 0), (16, 96), (24, 64)] {
            w.addr[o..o + 8].copy_from_slice(&(off + delta).to_ne_bytes());
        }
        w
    }
    fn msg(&self) -> FileVringMessages<'_> {
        FileVringMessages {
            num: &self.num,
            addr: &self.addr,
            base: &self.base,
        }
    }
}
fn region_bytes(w: FileRamWindow, front: u64) -> [u8; 40] {
    let mut m = [0; 40];
    m[..4].copy_from_slice(&1u32.to_ne_bytes());
    for (o, v) in [
        (8, w.guest_base),
        (16, w.len),
        (24, front),
        (32, w.file_offset),
    ] {
        m[o..o + 8].copy_from_slice(&v.to_ne_bytes());
    }
    m
}
const WINDOW: FileRamWindow = FileRamWindow {
    guest_base: 0x10000000,
    len: 4096,
    file_offset: 65536,
};
const FRONT: u64 = 0x5abc_0100_0000;
#[test]
fn complete_distinct_queue_roles_are_independent_of_arrival_order() {
    let m = region_bytes(WINDOW, FRONT);
    let h = Wire::new(0, FRONT + 256);
    let r = Wire::new(1, FRONT);
    for q in [[r.msg(), h.msg()], [h.msg(), r.msg()]] {
        let p = plan(WINDOW, &m, q).unwrap();
        assert_eq!((p.size, p.hiprio.base, p.requests.base), (4096, 41, 42));
        assert_eq!(
            (
                p.hiprio.layout.desc,
                p.hiprio.layout.used,
                p.hiprio.layout.avail
            ),
            (256, 352, 320)
        );
        assert_eq!(
            (
                p.requests.layout.desc,
                p.requests.layout.used,
                p.requests.layout.avail
            ),
            (0, 96, 64)
        );
    }
}
#[test]
fn invalid_extent_shape_or_role_never_creates_a_plan() {
    for case in 0..19 {
        let mut m = region_bytes(WINDOW, FRONT);
        let mut h = Wire::new(0, FRONT + 256);
        let mut r = Wire::new(1, FRONT);
        let mut short_mem = false;
        let mut short_addr = false;
        match case {
            0 => m[..4].copy_from_slice(&2u32.to_ne_bytes()),
            1 => m[4] = 1,
            2 => m[8] ^= 0x10,
            3 => m[16] ^= 2,
            4 => m[32] ^= 1,
            5 => r.addr[8..16].copy_from_slice(&WINDOW.guest_base.to_ne_bytes()),
            6 => r.addr[16..24].copy_from_slice(&(FRONT + WINDOW.len - 4).to_ne_bytes()),
            7 => r.addr[24..32].copy_from_slice(&(FRONT + 255).to_ne_bytes()),
            8 => r.addr[16..24].copy_from_slice(&(FRONT + 256).to_ne_bytes()),
            9 => r.base[4..].copy_from_slice(&65536u32.to_ne_bytes()),
            10 => r.num[..4].fill(0),
            11 => r.addr[4..8].copy_from_slice(&1u32.to_ne_bytes()),
            12 => r.addr[4..8].copy_from_slice(&0x80000000u32.to_ne_bytes()),
            13 => h.num[4..].copy_from_slice(&32u32.to_ne_bytes()),
            14 => r = Wire::new(0, FRONT),
            15 => short_mem = true,
            16 => short_addr = true,
            17 => r.num[4..].copy_from_slice(&3u32.to_ne_bytes()),
            _ => m[24..32].copy_from_slice(&(u64::MAX - 15).to_ne_bytes()),
        };
        let mut q = r.msg();
        if short_addr {
            q.addr = &r.addr[..39];
        }
        assert!(
            plan(WINDOW, if short_mem { &m[..39] } else { &m }, [h.msg(), q]).is_err(),
            "case {case}"
        );
    }
}

#[test]
fn unlogged_address_is_never_an_input_to_the_ring_plan() {
    for index in [0u32, 1] {
        let mut ring = Wire::new(index, FRONT);
        for log in [0, 1, WINDOW.guest_base, FRONT, FRONT + 96, u64::MAX] {
            ring.addr[32..40].copy_from_slice(&log.to_ne_bytes());
            let (i, l, c) = vring(FRONT, WINDOW.len, ring.msg()).unwrap();
            assert_eq!(
                (i, l.desc, l.avail, l.used, l.slots, u32::from(c)),
                (index, 0, 64, 96, 4, 41 + index)
            );
            for flag in [1u32, 2, 1 << 31, u32::MAX] {
                ring.addr[4..8].copy_from_slice(&flag.to_ne_bytes());
                assert!(vring(FRONT, WINDOW.len, ring.msg()).is_err());
            }
            ring.addr[4..8].fill(0);
        }
    }
}
