// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::handle_tests::{check as handle, Op};
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Query {
    opcode: u8,
    pub(super) node: u64,
    pub(super) fh: u64,
    pub(super) offset: u64,
    pub(super) size: u32,
    who: (u32, u32),
    read_flags: u32,
    lock_owner: u64,
    flags: u32,
}
impl Query {
    pub(super) fn new(node: u64, fh: u64, offset: u64, size: u32) -> Self {
        Self {
            opcode: 15,
            node,
            fh,
            offset,
            size,
            who: OWNER,
            read_flags: 0,
            lock_owner: 0,
            flags: 0,
        }
    }
}
impl Query {
    pub(super) fn dir(mut self) -> Self {
        self.opcode = 28;
        self
    }
}
pub(super) fn post(g: &MmapRegion<()>, base: u16, q: Query) {
    let mut h = [0; 40];
    h[..4].copy_from_slice(&80u32.to_le_bytes());
    h[4] = q.opcode;
    h[8..16].copy_from_slice(&UNIQUE.to_le_bytes());
    h[16..24].copy_from_slice(&q.node.to_le_bytes());
    h[24..28].copy_from_slice(&q.who.0.to_le_bytes());
    h[28..32].copy_from_slice(&q.who.1.to_le_bytes());
    let mut arg = [0; 40];
    arg[..8].copy_from_slice(&q.fh.to_le_bytes());
    arg[8..16].copy_from_slice(&q.offset.to_le_bytes());
    arg[16..20].copy_from_slice(&q.size.to_le_bytes());
    arg[20..24].copy_from_slice(&q.read_flags.to_le_bytes());
    arg[24..32].copy_from_slice(&q.lock_owner.to_le_bytes());
    arg[32..36].copy_from_slice(&q.flags.to_le_bytes());
    let v = g.as_volatile_slice();
    for (off, bytes) in [
        (HDR, h.as_slice()),
        (DAT, arg.as_slice()),
        (OUT, &[0x76; 16]),
        (ENTRY, &[0xc6; 128]),
    ] {
        v.write_slice(bytes, off).unwrap();
    }
    descriptor(g, 1, GPA + HDR as u64, 40, 1, 2);
    descriptor(g, 2, GPA + DAT as u64, 40, 1, 0);
    descriptor(
        g,
        0,
        GPA + OUT as u64,
        16,
        if q.size == 0 { 2 } else { 3 },
        3,
    );
    if q.size != 0 {
        descriptor(g, 3, GPA + ENTRY as u64, q.size, 2, 65535);
    }
    v.write_slice(&1u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % 4))
        .unwrap();
    v.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}
pub(super) fn check(f: &mut Frontend, q: Query, result: std::result::Result<&[u8], i32>) {
    let g = &f.guest;
    let base = index(g, US + 2).unwrap();
    post(g, base, q);
    let mut expected = read::<4096>(g, 0);
    let bytes = result.unwrap_or(&[]);
    let errno = result.err().unwrap_or(0);
    let written = 16 + bytes.len() as u32;
    expected[ENTRY..ENTRY + bytes.len()].copy_from_slice(bytes);
    expected[OUT..OUT + 4].copy_from_slice(&written.to_le_bytes());
    expected[OUT + 4..OUT + 8].copy_from_slice(&(-errno).to_le_bytes());
    expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
    let u = US + 4 + 8 * usize::from(base % 4);
    expected[u..u + 4].copy_from_slice(&1u32.to_le_bytes());
    expected[u + 4..u + 8].copy_from_slice(&written.to_le_bytes());
    expected[US + 2..US + 4].copy_from_slice(&base.wrapping_add(1).to_le_bytes());
    assert_eq!(
        f.export.service_turn().unwrap().requests.unwrap(),
        base.wrapping_add(1)
    );
    assert_eq!(read::<4096>(g, 0), expected);
}
fn open_file(t: &tempfile::TempDir, node: u64) -> Frontend {
    let mut f = open(t);
    post_lookup(&f.guest, 0, b"\xff", OWNER.0, 1);
    assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
    assert_eq!(read::<8>(&f.guest, ENTRY), node.to_le_bytes());
    handle(&mut f, node, OWNER, Op::Open(0, 0), Ok(1));
    f
}
#[test]
fn exact_slices_and_eof_after_forget_stop_at_release() {
    let data: Vec<u8> = (0..769).map(|i| (i % 251) as u8).collect();
    let (t, node) = fixture_with_data(&data);
    let mut f = open_file(&t, node);
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    for (offset, n) in [
        (0u64, 128u32),
        (500, 64),
        (765, 64),
        (769, 1),
        (u64::MAX, 37),
        (12, 0),
    ] {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(data.len());
        check(
            &mut f,
            Query::new(node, 1, offset, n),
            Ok(&data[start..(start + n as usize).min(data.len())]),
        );
    }
    let q = Query::new(node, 1, 1, 16);
    check(
        &mut f,
        Query {
            node: node + 1,
            ..q
        },
        Err(9),
    );
    check(&mut f, Query { fh: 2, ..q }, Err(9));
    check(&mut f, Query { who: (0, 0), ..q }, Err(13));
    check(&mut f, Query { read_flags: 3, ..q }, Err(95));
    check(&mut f, Query { flags: 1, ..q }, Err(95));
    let mut other = open(&t);
    check(&mut other, q, Err(9));
    handle(&mut f, node, OWNER, Op::Release(1, 0), Ok(0));
    check(&mut f, q, Err(9));
}
#[test]
fn inconsistent_read_capacity_is_not_a_short_read() {
    let (t, node) = fixture();
    for cap in [3u32, 5] {
        let mut f = open_file(&t, node);
        let base = index(&f.guest, US + 2).unwrap();
        post(&f.guest, base, Query::new(node, 1, 0, 4));
        descriptor(&f.guest, 3, GPA + ENTRY as u64, cap, 2, 65535);
        let before = read::<4096>(&f.guest, 0);
        assert!(f.export.service_turn().unwrap().requests.is_err());
        assert_eq!(read::<4096>(&f.guest, 0), before);
        assert!(f.export.service_turn().is_err());
    }
}
#[test]
fn damaged_test_member_returns_eio_without_publishing_file_data() {
    use std::{fs, os::unix::fs::FileExt};
    let marker = b"a distinct payload in this disposable member, not the namespace";
    let (t, node) = fixture_with_data(marker);
    let mut f = open_file(&t, node);
    let q = Query::new(node, 1, 0, 10);
    check(&mut f, q, Ok(&marker[..10]));
    // Fault injection touches exactly one byte of this test's newly created
    // member, after a known-good read. Check the marker is unique first.
    let path = t.path().join("member");
    let image = fs::read(&path).unwrap();
    let offsets: Vec<_> = image
        .windows(marker.len())
        .enumerate()
        .filter(|(_, x)| *x == marker)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(offsets.len(), 1);
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    let past = Query::new(node, 1, u64::MAX, 10);
    let zero = Query::new(node, 1, 0, 0);
    for (at, metadata) in [(offsets[0], false), (last_leaf_payload(&image, 7), true)] {
        file.write_all_at(&[image[at] ^ 1], at as u64).unwrap();
        check(&mut f, q, Err(5));
        let empty: std::result::Result<&[u8], i32> = if metadata { Err(5) } else { Ok(&[]) };
        check(&mut f, past, empty);
        check(&mut f, zero, empty);
        file.write_all_at(&image[at..=at], at as u64).unwrap();
        check(&mut f, q, Ok(&marker[..10]));
    }
}

#[test]
fn one_segment_limit_accepts_128_kib_and_rejects_one_byte_more() {
    use vm_memory::FileOffset;
    let (t, node) = fixture();
    let max = MAX_DATA_BYTES as usize;
    let total = ENTRY + max + 16;
    let file = tempfile::tempfile().unwrap();
    file.set_len(total as u64).unwrap();
    let map =
        || MmapRegion::from_file(FileOffset::new(file.try_clone().unwrap(), 0), total).unwrap();
    let g = map();
    let mem =
        FileQueueMemory::new(map(), GPA, layout(), hiprio(), FileQueueBases::default()).unwrap();
    let export =
        ReadOnlyFileExport::open(&t.path().join("member"), ID, FS, 0, OWNER, 1, mem).unwrap();
    let mut f = Frontend { export, guest: g };
    post_init(&f.guest, 0, 4, 7, 41);
    assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
    lookup(&mut f, 1, b"\xff", OWNER.0, 1, 0, node);
    handle(&mut f, node, OWNER, Op::Open(0, 0), Ok(1));
    for (base, size) in [(3u16, MAX_DATA_BYTES), (4, MAX_DATA_BYTES + 1)] {
        post(&f.guest, base, Query::new(node, 1, 0, size));
        let mut expected = vec![0x92; max + 16];
        f.guest
            .as_volatile_slice()
            .write_slice(&expected, ENTRY)
            .unwrap();
        let turn = f.export.service_turn().unwrap();
        if size == MAX_DATA_BYTES {
            assert_eq!(turn.requests.unwrap(), 4);
            assert_eq!(read::<4>(&f.guest, OUT), 21u32.to_le_bytes());
            expected[..5].copy_from_slice(b"hello");
        } else {
            assert!(turn.requests.is_err());
            assert_eq!(index(&f.guest, US + 2).unwrap(), 4);
            assert_eq!(read::<16>(&f.guest, OUT), [0x76; 16]);
        }
        let mut actual = vec![0; max + 16];
        f.guest
            .as_volatile_slice()
            .read_slice(&mut actual, ENTRY)
            .unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn arm64_regular_status_words_are_read_only_on_open_read_and_release() {
    let (t, node) = fixture();
    let large = 0x20000;
    let nonblock = 0x800;
    let nofollow = 0x8000;
    let words = [
        large,
        nonblock,
        large | nonblock,
        nofollow,
        large | nofollow,
        nonblock | nofollow,
        large | nonblock | nofollow,
    ];
    for (arm, word) in [false, true]
        .into_iter()
        .flat_map(|arm| words.map(|word| (arm, word)))
    {
        let mut f = open(&t);
        if arm {
            f.export = f
                .export
                .with_guest_open_abi(crate::GuestOpenAbi::LinuxArm64);
        }
        lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
        for (flags, err) in [
            (word | 1, 30),
            (word | 2, 30),
            (word | 512, 30),
            (word | 0x10, 95),
            (word | 0x4000, 95), // O_DIRECTORY is not a regular-file status flag.
        ] {
            handle(&mut f, node, OWNER, Op::Open(flags, 0), Err(err));
        }
        handle(&mut f, node, OWNER, Op::Open(word, 1), Err(95));
        if !arm {
            handle(&mut f, node, OWNER, Op::Open(word, 0), Err(95));
        }
        handle(
            &mut f,
            node,
            OWNER,
            Op::Open(if arm { word } else { 0 }, 0),
            Ok(1),
        );
        let mut q = Query::new(node, 1, 0, 5);
        q.flags = word;
        check(&mut f, q, if arm { Ok(b"hello") } else { Err(95) });
        q.flags |= 1;
        check(&mut f, q, Err(95));
        handle(&mut f, node, OWNER, Op::ReleaseFlags(1, word | 1), Err(95));
        if !arm {
            handle(&mut f, node, OWNER, Op::ReleaseFlags(1, word), Err(95));
        }
        handle(
            &mut f,
            node,
            OWNER,
            Op::ReleaseFlags(1, if arm { word } else { 0 }),
            Ok(0),
        );
        handle(&mut f, node, OWNER, Op::Release(1, 0), Err(9));
    }
}

#[test]
fn read_lockowner_is_metadata_not_permission() {
    let (t, n) = fixture();
    let mut f = open_file(&t, n);
    let q = Query {
        read_flags: 2,
        ..Query::new(n, 1, 1, 3)
    };
    for token in [0, 1, u64::MAX] {
        check(
            &mut f,
            Query {
                lock_owner: token,
                ..q
            },
            Ok(b"ell"),
        );
    }
    check(&mut f, Query { who: (0, 0), ..q }, Err(13));
    check(&mut f, Query { node: n + 1, ..q }, Err(9));
    check(&mut f, Query { flags: 1, ..q }, Err(95));
    for bits in [1, 3, 4, u32::MAX] {
        check(
            &mut f,
            Query {
                read_flags: bits,
                ..q
            },
            Err(95),
        );
    }
    handle(&mut f, n, OWNER, Op::Release(1, 0), Ok(0));
    check(&mut f, q, Err(9));
}
