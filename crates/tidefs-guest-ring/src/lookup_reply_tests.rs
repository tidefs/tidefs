// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};

const ID: MemberIdentity = MemberIdentity {
    pool: [17; 16],
    member: [18; 16],
};
const FS: DatasetId = DatasetId([19; 16]);
const OWNER: (u32, u32) = (1033, 2949);
const UNIQUE: u64 = 0x0123_4567_89ab_cdef;
const OUT: usize = 2048;
const ENTRY: usize = 2200;

fn fixture() -> (tempfile::TempDir, u64) {
    fixture_with_data(b"hello")
}
fn fixture_with_data(data: &[u8]) -> (tempfile::TempDir, u64) {
    let t = tempfile::tempdir().unwrap();
    let mut p = LocalPool::create_new(
        &t.path().join("member"),
        ID,
        2 * LABEL_AREA_BYTES + 1024 * 1024,
    )
    .unwrap();
    p.create_filesystem(FS).unwrap();
    let node = p.create_file(FS, b"\xff", data).unwrap().generation.get();
    p.create_file(FS, b"other", b"second").unwrap();
    (t, node)
}
const HD: usize = 128;
const HA: usize = 352;
const HU: usize = 624;
fn hiprio() -> Layout {
    Layout {
        slots: 4,
        desc: HD,
        avail: HA,
        used: HU,
    }
}
struct Frontend {
    export: ReadOnlyFileExport,
    guest: MmapRegion<()>,
}
fn open(t: &tempfile::TempDir) -> Frontend {
    open_at(t, FileQueueBases::default())
}
fn open_at(t: &tempfile::TempDir, bases: FileQueueBases) -> Frontend {
    open_with_requests(t, bases, layout())
}
fn open_with_requests(t: &tempfile::TempDir, bases: FileQueueBases, requests: Layout) -> Frontend {
    let base = bases.requests.wrapping_sub(1);
    let mut f = pending(
        t,
        FileQueueBases {
            requests: base,
            hiprio: bases.hiprio,
        },
        requests,
    );
    post_init(&f.guest, base, requests.slots, 7, 41);
    assert_eq!(
        f.export.service_turn().unwrap().requests.unwrap(),
        bases.requests
    );
    f
}
fn pending(t: &tempfile::TempDir, bases: FileQueueBases, requests: Layout) -> Frontend {
    let (b, g) = pair();
    for (offset, base) in [
        (AV, bases.requests),
        (US, bases.requests),
        (HA, bases.hiprio),
        (HU, bases.hiprio),
    ] {
        g.as_volatile_slice()
            .store(base.to_le(), offset + 2, Ordering::Relaxed)
            .unwrap();
    }
    let m = FileQueueMemory::new(b, GPA, requests, hiprio(), bases).unwrap();
    let export =
        ReadOnlyFileExport::open(&t.path().join("member"), ID, FS, 0, OWNER, 1, m).unwrap();
    Frontend { export, guest: g }
}
fn post_lookup(m: &MmapRegion<()>, base: u16, name: &[u8], uid: u32, parent: u64) {
    let v = m.as_volatile_slice();
    let mut h = [0; 40];
    h[..4].copy_from_slice(&(41 + name.len() as u32).to_le_bytes());
    h[4..8].copy_from_slice(&1u32.to_le_bytes());
    h[8..16].copy_from_slice(&UNIQUE.to_le_bytes());
    h[16..24].copy_from_slice(&parent.to_le_bytes());
    h[24..28].copy_from_slice(&uid.to_le_bytes());
    h[28..32].copy_from_slice(&OWNER.1.to_le_bytes());
    v.write_slice(&h, HDR).unwrap();
    v.write_slice(name, DAT).unwrap();
    v.write_slice(&[0], DAT + name.len()).unwrap();
    v.write_slice(&[0xa6; 16], OUT).unwrap();
    v.write_slice(&[0xbb; 128], ENTRY).unwrap();
    // Nonconsecutive descriptor indices force the backend to follow next.
    for (i, off, len, f, next) in [
        (2, HDR, 40, 1, 1),
        (1, DAT, 1 + name.len(), 1, 3),
        (3, OUT, 16, 3, 0),
        (0, ENTRY, 128, 2, 65535),
    ] {
        descriptor(m, i, GPA + off as u64, len as u32, f, next);
    }
    v.write_slice(&2u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % 4))
        .unwrap();
    v.store(base.to_le(), US + 2, Ordering::Relaxed).unwrap();
    v.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}
#[test]
fn recall_between_lookup_and_publication_leaves_guest_ram_and_used_index_intact() {
    use std::{cell::Cell, num::NonZeroU64 as Nz, rc::Rc};
    use tidefs_local_member::{
        DirectoryEntries, Error, FileRegion, MountSpace, NamedFile, RenameMode,
    };

    #[derive(Clone)]
    struct Gate(Rc<Cell<bool>>);
    impl FilePublication for Gate {
        fn publish(&self, store: impl FnOnce() -> Result<()>) -> Result<()> {
            if self.0.get() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            store()
        }
    }
    struct View(Gate);
    impl FileNamespace for View {
        type Publication = Gate;
        fn publication(&self) -> Gate {
            self.0.clone()
        }
        fn lookup_entry(&mut self, _: &[u8]) -> std::result::Result<NamedFile, Error> {
            self.0 .0.set(true); // The result was verified; recall wins before publication.
            Ok(NamedFile {
                inode: Nz::new(2).unwrap(),
                size: 3,
                links: 1,
            })
        }
        fn is_writable(&self) -> bool {
            false
        }
        fn check_root(&mut self) -> std::result::Result<(), Error> {
            unreachable!()
        }
        fn check_directory(&mut self) -> std::result::Result<(), Error> {
            unreachable!()
        }
        fn check_file(&mut self, _: Nz) -> std::result::Result<(), Error> {
            unreachable!()
        }
        fn space(&mut self) -> std::result::Result<MountSpace, Error> {
            unreachable!()
        }
        fn entries(&mut self) -> std::result::Result<DirectoryEntries, Error> {
            unreachable!()
        }
        fn info(&mut self, _: Nz) -> std::result::Result<(u32, u32), Error> {
            unreachable!()
        }
        fn seek(
            &mut self,
            _: Nz,
            _: u64,
            _: FileRegion,
        ) -> std::result::Result<Option<u64>, Error> {
            unreachable!()
        }
        fn read(&mut self, _: Nz, _: u64, _: u32) -> std::result::Result<Vec<u8>, Error> {
            unreachable!()
        }
        fn write(&mut self, _: Nz, _: u64, _: &[u8]) -> std::result::Result<(), Error> {
            unreachable!()
        }
        fn resize(&mut self, _: Nz, _: u64) -> std::result::Result<(), Error> {
            unreachable!()
        }
        fn rename(&mut self, _: &[u8], _: &[u8], _: RenameMode) -> std::result::Result<(), Error> {
            unreachable!()
        }
        fn barrier(&mut self, _: Option<Nz>) -> std::result::Result<(), Error> {
            unreachable!()
        }
    }

    let (b, g) = pair();
    let memory =
        FileQueueMemory::new(b, GPA, layout(), hiprio(), FileQueueBases::default()).unwrap();
    let retired = Rc::new(Cell::new(false));
    let mut export = FileExport::from_namespace(
        View(Gate(retired.clone())),
        OWNER,
        FileGrants::WRITE,
        1,
        memory,
    );
    post_init(&g, 0, layout().slots, 7, 41);
    assert_eq!(export.service_turn().unwrap().requests.unwrap(), 1);
    post_lookup(&g, 1, b"other", OWNER.0, 1);
    let before = read::<4096>(&g, 0);
    assert_eq!(
        export.service_turn().unwrap().requests.unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(retired.get());
    assert_eq!(read::<4096>(&g, 0), before);
    retired.set(false);
    // Even a reopened gate cannot make an errored queue resume the head.
    assert!(export.service_turn().is_err());
    assert_eq!(read::<4096>(&g, 0), before);
}

fn lookup(e: &mut Frontend, base: u16, name: &[u8], uid: u32, parent: u64, errno: i32, node: u64) {
    let g = &e.guest;
    post_lookup(g, base, name, uid, parent);
    let mut expected = read::<4096>(g, 0);
    let written = if errno == 0 { 144u32 } else { 16u32 };
    if errno == 0 {
        let entry = &mut expected[ENTRY..ENTRY + 128];
        entry.fill(0);
        entry[..8].copy_from_slice(&node.to_le_bytes());
        entry[8] = 1;
        entry[40..48].copy_from_slice(&node.to_le_bytes());
        entry[48] = if name == b"other" { 6 } else { 5 };
        entry[56] = 1;
        entry[100..104].copy_from_slice(&0o100400u32.to_le_bytes());
        entry[104] = 1;
        entry[108..112].copy_from_slice(&OWNER.0.to_le_bytes());
        entry[112..116].copy_from_slice(&OWNER.1.to_le_bytes());
        entry[120..124].copy_from_slice(&4096u32.to_le_bytes());
    }
    expected[OUT..OUT + 4].copy_from_slice(&written.to_le_bytes());
    expected[OUT + 4..OUT + 8].copy_from_slice(&(-errno).to_le_bytes());
    expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
    let used = US + 4 + 8 * usize::from(base % 4);
    expected[used..used + 4].copy_from_slice(&2u32.to_le_bytes());
    expected[used + 4..used + 8].copy_from_slice(&written.to_le_bytes());
    expected[US + 2..US + 4].copy_from_slice(&base.wrapping_add(1).to_le_bytes());
    assert_eq!(
        e.export.service_turn().unwrap().requests.unwrap(),
        base.wrapping_add(1)
    );
    assert_eq!(read::<4096>(g, 0), expected);
}
fn post_forget(g: &MmapRegion<()>, base: u16, node: u64, count: u64, addr: usize) {
    let v = g.as_volatile_slice();
    let mut req = [0; 48];
    req[..4].copy_from_slice(&48u32.to_le_bytes());
    req[4] = 2;
    req[16..24].copy_from_slice(&node.to_le_bytes());
    req[40..].copy_from_slice(&count.to_le_bytes());
    v.write_slice(&req, addr).unwrap();
    let mut desc = [0; 16];
    desc[..8].copy_from_slice(&(GPA + addr as u64).to_le_bytes());
    desc[8] = 48;
    v.write_slice(&desc, HD).unwrap();
    v.write_slice(&0u16.to_le_bytes(), HA + 4 + 2 * usize::from(base % 4))
        .unwrap();
    v.store(base.to_le(), HU + 2, Ordering::Relaxed).unwrap();
    v.store(base.wrapping_add(1).to_le(), HA + 2, Ordering::Release)
        .unwrap();
}
fn forget(e: &mut Frontend, base: u16, node: u64, count: u64) -> Result<u16> {
    let g = &e.guest;
    post_forget(g, base, node, count, HDR);
    let r = e.export.service_turn().map(|turn| turn.hiprio);
    assert_eq!(
        index(g, HU + 2).unwrap(),
        if r.is_ok() {
            base.wrapping_add(1)
        } else {
            base
        }
    );
    r
}
#[test]
fn published_entry_is_backed_by_its_own_exact_forget_budget() {
    let (t, node) = fixture();
    let mut e = open_at(
        &t,
        FileQueueBases {
            requests: u16::MAX,
            hiprio: 0,
        },
    );
    let mut other = open(&t);
    lookup(&mut e, 65535, b"\xff", OWNER.0, 1, 0, node);
    lookup(&mut e, 0, b"\xff", OWNER.0, 1, 0, node);
    lookup(&mut e, 1, b"other", OWNER.0, 1, 12, 0);
    assert!(forget(&mut other, 0, node, 1).is_err());
    assert_eq!(forget(&mut e, 0, node, 1).unwrap(), 1);
    lookup(&mut e, 2, b"other", OWNER.0, 1, 12, 0);
    assert_eq!(forget(&mut e, 1, node, 1).unwrap(), 2);
    lookup(&mut e, 3, b"other", OWNER.0, 1, 0, node + 1);
}
#[test]
fn lookup_errors_only_write_a_header_and_never_grant_a_reference() {
    let (t, node) = fixture();
    let mut e = open(&t);
    for (base, (name, uid, parent, errno)) in [
        (b"gone".as_slice(), OWNER.0, 1, 2),
        (b"/", OWNER.0, 1, 22),
        (b"\xff", 0, 1, 13),
        (b"\xff", OWNER.0, node, 20),
    ]
    .into_iter()
    .enumerate()
    {
        lookup(&mut e, base as u16, name, uid, parent, errno, 0);
    }
    assert!(forget(&mut e, 0, node, 1).is_err());
}
// The member fixture appends whole verified frames. Its file payloads never
// contain the leaf signature; the last leaf of this role is the current one.
fn last_leaf_payload(image: &[u8], role: u8) -> usize {
    image
        .windows(12)
        .rposition(|b| b.starts_with(b"TIDELEAF") && b[10..12] == [role, 0])
        .unwrap()
}
#[test]
fn lookup_damage_never_grants_a_reference_or_fabricates_absence() {
    use std::{fs, os::unix::fs::FileExt};
    let (t, node) = fixture();
    let member = t.path().join("member");
    let before = fs::read(&member).unwrap();
    for (role, missing_errno) in [(5u8, 5), (6, 5), (7, 2)] {
        let mut f = open(&t);
        let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
        let at = last_leaf_payload(&before, role);
        raw.write_all_at(&[before[at] ^ 1], at as u64).unwrap();
        lookup(&mut f, 0, b"gone", OWNER.0, 1, missing_errno, 0);
        lookup(&mut f, 1, b"\xff", OWNER.0, 1, 5, 0);
        raw.write_all_at(&before[at..=at], at as u64).unwrap();
        lookup(&mut f, 2, b"\xff", OWNER.0, 1, 0, node);
        assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
        assert!(forget(&mut f, 1, node, 1).is_err());
    }
    assert!(fs::read(&member).unwrap() == before);
}
#[test]
fn invalid_reply_destination_fences_prior_credits_without_touching_ram() {
    let (t, node) = fixture();
    for (address, len, flags) in [
        (GPA + US as u64, 128, 2),
        (GPA + OUT as u64 + 15, 128, 2),
        (GPA + 4096 - 127, 128, 2),
        (GPA + ENTRY as u64, 127, 2),
        (GPA + ENTRY as u64, 128, 0),
    ] {
        let mut e = open(&t);
        lookup(&mut e, 0, b"\xff", OWNER.0, 1, 0, node);
        let g = &e.guest;
        post_lookup(g, 1, b"\xff", OWNER.0, 1);
        descriptor(g, 0, address, len, flags, 65535);
        let before = read::<4096>(g, 0);
        assert!(e.export.service_turn().unwrap().requests.is_err());
        assert_eq!(read::<4096>(g, 0), before);
        assert!(forget(&mut e, 0, node, 1).is_err());
    }
}

#[test]
fn stale_queue_images_do_not_change_either_cursor_or_consume_lookup_credits() {
    let (t, node) = fixture();
    let mut e = open_at(
        &t,
        FileQueueBases {
            requests: 41,
            hiprio: u16::MAX,
        },
    );
    lookup(&mut e, 41, b"\xff", OWNER.0, 1, 0, node);
    lookup(&mut e, 42, b"\xff", OWNER.0, 1, 0, node);
    assert_eq!(forget(&mut e, u16::MAX, node, 1).unwrap(), 0);

    // Both prior used indices are stale. A bind error must not acquire the
    // ledger or mistake the old image for another completed request.
    let g = &e.guest;
    post_lookup(g, 42, b"\xff", OWNER.0, 1);
    let before = read::<4096>(g, 0);
    assert!(e.export.service_turn().unwrap().requests.is_err());
    assert_eq!(read::<4096>(g, 0), before);
    assert!(forget(&mut e, u16::MAX, node, 1).is_err());
    let g = &e.guest;
    let v = g.as_volatile_slice();
    v.store(43u16.to_le(), US + 2, Ordering::Relaxed).unwrap();
    v.store(43u16.to_le(), AV + 2, Ordering::Release).unwrap();
    // Restore the last acknowledged hiprio position before the next turn.
    v.store(0u16, HU + 2, Ordering::Relaxed).unwrap();
    v.store(0u16, HA + 2, Ordering::Release).unwrap();
    let empty = read::<4096>(g, 0);
    assert_eq!(e.export.service_turn().unwrap().requests.unwrap(), 43);
    assert_eq!(read::<4096>(g, 0), empty);
    // One credit left, not zero (duplicate debit) or two (duplicate grant).
    lookup(&mut e, 43, b"other", OWNER.0, 1, 12, 0);
    assert_eq!(forget(&mut e, 0, node, 1).unwrap(), 1);
    lookup(&mut e, 44, b"other", OWNER.0, 1, 0, node + 1);
}

#[test]
fn setup_rejects_all_cross_queue_table_collisions_but_allows_adjacency() {
    for start in [0, AV, US] {
        for part in 0..3 {
            let (backend, guest) = pair();
            let mut h = hiprio();
            match part {
                0 => h.desc = start,
                1 => h.avail = start,
                _ => h.used = start,
            };
            let before = read::<4096>(&guest, 0);
            assert!(
                FileQueueMemory::new(backend, GPA, layout(), h, FileQueueBases::default()).is_err()
            );
            assert_eq!(read::<4096>(&guest, 0), before);
        }
    }
    let (b, _) = pair();
    let h = Layout {
        desc: 64,
        ..hiprio()
    };
    assert!(FileQueueMemory::new(b, GPA, layout(), h, FileQueueBases::default()).is_ok());
}

#[test]
fn ordinary_reply_cannot_write_into_hiprio_tables() {
    let (t, _) = fixture();
    for offset in [HD, HA, HU] {
        let mut f = open(&t);
        post_lookup(&f.guest, 0, b"\xff", OWNER.0, 1);
        descriptor(&f.guest, 0, GPA + offset as u64, 128, 2, 65535);
        let before = read::<4096>(&f.guest, 0);
        assert!(f.export.service_turn().unwrap().requests.is_err());
        assert_eq!(read::<4096>(&f.guest, 0), before);
        assert!(f.export.service_turn().is_err());
    }
}

#[test]
fn hiprio_payload_cannot_borrow_ordinary_table_bytes() {
    let (t, node) = fixture();
    for addr in [0, AV, US] {
        let mut f = open(&t);
        lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
        post_forget(&f.guest, 0, node, 1, addr);
        let before = read::<4096>(&f.guest, 0);
        assert!(f.export.service_turn().is_err());
        assert_eq!(read::<4096>(&f.guest, 0), before);
    }
}

#[test]
fn full_ordinary_table_does_not_delay_a_credit_releasing_forget() {
    let (t, node) = fixture();
    let mut f = open_with_requests(
        &t,
        FileQueueBases::default(),
        Layout {
            slots: 8,
            ..layout()
        },
    );
    lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
    let g = &f.guest;
    let v = g.as_volatile_slice();
    // All eight ordinary descriptors are occupied by two complete LOOKUPs.
    // The second has separate buffers so writes can be observed independently.
    post_lookup(g, 1, b"other", OWNER.0, 1);
    let mut second = read::<40>(g, HDR);
    second[8..16].copy_from_slice(&(UNIQUE + 1).to_le_bytes());
    const DELTA: usize = 512;
    v.write_slice(&second, HDR + DELTA).unwrap();
    v.write_slice(b"other\0", DAT + DELTA).unwrap();
    v.write_slice(&[0xa6; 16], OUT + DELTA).unwrap();
    v.write_slice(&[0xbb; 128], ENTRY + DELTA).unwrap();
    for (i, offset, len, flags, next) in [
        (4, HDR, 40, 1, 5),
        (5, DAT, 6, 1, 6),
        (6, OUT, 16, 3, 7),
        (7, ENTRY, 128, 2, 65535),
    ] {
        descriptor(g, i, GPA + (offset + DELTA) as u64, len, flags, next);
    }
    v.write_slice(&4u16.to_le_bytes(), AV + 4 + 4).unwrap();
    v.store(3u16.to_le(), AV + 2, Ordering::Release).unwrap();
    post_forget(g, 0, node, 1, 3000);
    let first = f.export.service_turn().unwrap();
    assert_eq!((first.hiprio, first.requests.unwrap()), (1, 2));
    assert_eq!(read::<4>(g, OUT + 4), [0; 4]);
    assert_eq!(read::<8>(g, ENTRY), (node + 1).to_le_bytes());
    assert_eq!(read::<16>(g, OUT + DELTA), [0xa6; 16]);
    assert_eq!(read::<128>(g, ENTRY + DELTA), [0xbb; 128]);
    // Both queues run again; the stale ordinary backlog did not steal this turn.
    post_forget(g, 1, node + 1, 1, 3000);
    let next = f.export.service_turn().unwrap();
    assert_eq!((next.hiprio, next.requests.unwrap()), (2, 3));
    assert_eq!(read::<4>(g, OUT + DELTA + 4), [0; 4]);
    assert_eq!(read::<8>(g, OUT + DELTA + 8), (UNIQUE + 1).to_le_bytes());
    assert_eq!(read::<8>(g, ENTRY + DELTA), (node + 1).to_le_bytes());
}

#[test]
fn turn_errors_distinguish_skipped_ordinary_work_from_a_published_forget() {
    let (t, node) = fixture();
    for hiprio_fails in [false, true] {
        let mut f = open(&t);
        lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
        let g = &f.guest;
        post_lookup(g, 1, b"other", OWNER.0, 1);
        post_forget(g, 0, node, if hiprio_fails { 2 } else { 1 }, 3000);
        if !hiprio_fails {
            descriptor(g, 0, GPA + ENTRY as u64, 127, 2, 65535);
        }
        let mut expected = read::<4096>(g, 0);
        let result = f.export.service_turn();
        if hiprio_fails {
            assert!(result.is_err());
        } else {
            let turn = result.unwrap();
            assert_eq!(turn.hiprio, 1);
            assert!(turn.requests.is_err());
            expected[HU + 2..HU + 4].copy_from_slice(&1u16.to_le_bytes());
            expected[HU + 4..HU + 12].fill(0);
        }
        assert_eq!(read::<4096>(g, 0), expected);
    }
}

#[cfg(target_os = "linux")]
#[path = "file_worker_tests.rs"]
mod file_worker;

#[path = "file_init_tests.rs"]
mod init_tests;
use init_tests::post_init;

#[path = "root_getattr_tests.rs"]
mod root_attr;

#[path = "file_attr_tests.rs"]
mod file_stat;

#[path = "file_handle_tests.rs"]
mod handle_tests;

#[path = "file_read_tests.rs"]
mod handle_read;

#[path = "file_scatter_tests.rs"]
mod scatter_read;

#[cfg(target_os = "linux")]
#[path = "file_vhost_ring_tests.rs"]
mod vhost_ram;

#[cfg(target_os = "linux")]
#[path = "file_activation_tests.rs"]
mod activation;

#[path = "file_destroy_tests.rs"]
mod destroy_tests;

#[path = "file_listxattr_tests.rs"]
mod listxattr;

#[path = "file_getxattr_tests.rs"]
mod getxattr;

#[path = "file_statfs_tests.rs"]
mod statfs;

#[path = "file_directory_tests.rs"]
mod directory_tests;

#[path = "file_write_ring_tests.rs"]
mod write_ring;
