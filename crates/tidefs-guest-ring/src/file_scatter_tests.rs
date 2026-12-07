// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use vm_memory::FileOffset;

// 64 direct descriptors let the frontend post both 32 and 33 body buffers.
// First construct the common headers in scratch, then publish to the real ring.
const D: usize = 3072;
pub(super) const A: usize = 2400;
const U: usize = 2544;
fn stage(f: &Frontend, base: u16) {
    let g = &f.guest;
    let v = g.as_volatile_slice();
    v.write_slice(&read::<64>(g, 0), D).unwrap();
    v.write_slice(
        &read::<2>(g, AV + 4 + 2 * usize::from(base % 4)),
        A + 4 + 2 * usize::from(base % 64),
    )
    .unwrap();
}
fn submit(f: &mut Frontend, base: u16) -> Result<u16> {
    f.guest
        .as_volatile_slice()
        .store(base.wrapping_add(1).to_le(), A + 2, Ordering::Release)
        .unwrap();
    f.export.service_turn()?.requests
}
pub(super) fn frontend(t: &tempfile::TempDir, node: u64, size: usize) -> Frontend {
    let file = tempfile::tempfile().unwrap();
    file.set_len(size as u64).unwrap();
    let map =
        || MmapRegion::from_file(FileOffset::new(file.try_clone().unwrap(), 0), size).unwrap();
    let memory = FileQueueMemory::new(
        map(),
        GPA,
        Layout {
            slots: 64,
            desc: D,
            avail: A,
            used: U,
        },
        hiprio(),
        FileQueueBases::default(),
    )
    .unwrap();
    let export =
        ReadOnlyFileExport::open(&t.path().join("member"), ID, FS, 0, OWNER, 1, memory).unwrap();
    let mut f = Frontend {
        export,
        guest: map(),
    };
    post_init(&f.guest, 0, 4, 7, 41);
    stage(&f, 0);
    assert_eq!(submit(&mut f, 0).unwrap(), 1);
    post_lookup(&f.guest, 1, b"\xff", OWNER.0, 1);
    stage(&f, 1);
    assert_eq!(submit(&mut f, 1).unwrap(), 2);
    assert_eq!(read::<8>(&f.guest, ENTRY), node.to_le_bytes());
    handle_tests::post(&f.guest, 2, node, OWNER, handle_tests::Op::Open(0, 0));
    stage(&f, 2);
    assert_eq!(submit(&mut f, 2).unwrap(), 3);
    assert_eq!(read::<8>(&f.guest, ENTRY), 1u64.to_le_bytes());
    f
}
fn desc(g: &MmapRegion<()>, i: u16, off: usize, len: u32, flags: u16, next: u16) {
    let mut raw = [0; 16];
    raw[..8].copy_from_slice(&(GPA + off as u64).to_le_bytes());
    raw[8..12].copy_from_slice(&len.to_le_bytes());
    raw[12..14].copy_from_slice(&flags.to_le_bytes());
    raw[14..].copy_from_slice(&next.to_le_bytes());
    g.as_volatile_slice()
        .write_slice(&raw, D + usize::from(i) * 16)
        .unwrap();
}
pub(super) fn post(f: &Frontend, node: u64, offset: u64, areas: &[(usize, u32)]) -> u16 {
    let g = &f.guest;
    let base = index(g, U + 2).unwrap();
    let size = areas.iter().map(|(_, n)| n).sum();
    handle_read::post(g, base, handle_read::Query::new(node, 1, offset, size));
    stage(f, base);
    for (i, &(off, len)) in areas.iter().enumerate() {
        let k = 3 + i as u16;
        desc(
            g,
            k,
            off,
            len,
            if i + 1 == areas.len() { 2 } else { 3 },
            k + 1,
        );
    }
    base
}
fn image(g: &MmapRegion<()>) -> Vec<u8> {
    let mut out = vec![0; g.size()];
    g.as_volatile_slice().read_slice(&mut out, 0).unwrap();
    out
}
fn check(f: &mut Frontend, base: u16, areas: &[(usize, u32)], bytes: &[u8]) {
    let mut expected = image(&f.guest);
    let mut rest = bytes;
    for &(off, len) in areas {
        let n = rest.len().min(len as usize);
        expected[off..off + n].copy_from_slice(&rest[..n]);
        rest = &rest[n..];
    }
    assert!(rest.is_empty());
    let written = 16 + bytes.len() as u32;
    expected[OUT..OUT + 4].copy_from_slice(&written.to_le_bytes());
    expected[OUT + 4..OUT + 8].fill(0);
    expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
    let u = U + 4 + 8 * usize::from(base % 64);
    expected[u..u + 4].copy_from_slice(&1u32.to_le_bytes());
    expected[u + 4..u + 8].copy_from_slice(&written.to_le_bytes());
    for x in [A, U] {
        expected[x + 2..x + 4].copy_from_slice(&base.wrapping_add(1).to_le_bytes());
    }
    assert_eq!(submit(f, base).unwrap(), base.wrapping_add(1));
    assert_eq!(image(&f.guest), expected);
}
fn rejects(f: &mut Frontend, base: u16) {
    let mut before = image(&f.guest);
    before[A + 2..A + 4].copy_from_slice(&base.wrapping_add(1).to_le_bytes());
    assert!(submit(f, base).is_err());
    assert!(image(&f.guest) == before);
    assert!(f.export.service_turn().is_err());
}
#[test]
fn split_data_follow_descriptor_order_across_every_eof_cut() {
    let data = b"0123456789ab";
    let (t, node) = fixture_with_data(data);
    let mut f = frontend(&t, node, 4096);
    let areas = [(1904, 3), (1173, 4), (1722, 5)];
    for at in 0..=data.len() {
        for (off, n) in areas {
            f.guest
                .as_volatile_slice()
                .write_slice(&vec![0xb2; n as usize], off)
                .unwrap();
        }
        let base = post(&f, node, at as u64, &areas);
        check(&mut f, base, &areas, &data[at..]);
    }
}
#[test]
fn late_invalid_area_after_eof_fences_before_any_body_or_ring_store() {
    let (t, node) = fixture();
    for case in 0..6 {
        let mut f = frontend(&t, node, 4096);
        let areas = [(1170, 5), (1180, 5), (1190, 5)];
        let b = post(&f, node, 4, &areas);
        let (off, len, flags, next) = match case {
            0 => (1174, 5, 2, 0),
            1 => (HU + 2, 5, 2, 0),
            2 => (4095, 5, 2, 0),
            3 => (1190, 5, 3, 3),
            4 => (1190, 5, 0, 0),
            _ => (1190, 0, 2, 0),
        };
        desc(&f.guest, 5, off, len, flags, next);
        rejects(&mut f, b);
    }
}
#[test]
fn byte_and_segment_limits_apply_to_the_whole_read() {
    let data: Vec<_> = (1..=64u8).collect();
    let (t, node) = fixture_with_data(&data);
    let mut f = frontend(&t, node, 4096);
    let mut areas: Vec<_> = (0..32).map(|i| (1160 + 4 * (32 - i), 2)).collect();
    let b = post(&f, node, 0, &areas);
    check(&mut f, b, &areas, &data);
    areas.push((1160, 1));
    let b = post(&f, node, 0, &areas);
    rejects(&mut f, b);
    let limit = MAX_DATA_BYTES;
    let mut f = frontend(&t, node, 4096 + limit as usize + 4);
    let mut two = [(4096, limit / 2), (4096 + (limit / 2) as usize, limit / 2)];
    let b = post(&f, node, 0, &two);
    check(&mut f, b, &two, &data);
    two[1].1 += 1;
    let b = post(&f, node, 0, &two);
    rejects(&mut f, b);
}

#[test]
fn a_split_metadata_reply_does_not_enter_the_read_path() {
    let (t, node) = fixture();
    let mut f = frontend(&t, node, 4096);
    let base = index(&f.guest, U + 2).unwrap();
    root_attr::post(&f.guest, base, 1, 0, OWNER);
    stage(&f, base);
    desc(&f.guest, 3, 1180, 52, 3, 4);
    desc(&f.guest, 4, 1260, 52, 2, 65535);
    rejects(&mut f, base);
}
