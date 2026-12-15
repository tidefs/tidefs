// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

#[derive(Clone, Copy)]
pub(super) enum Op {
    Open(u32, u32),
    OpenDir(u32, u32),
    ReleaseDir(u64),
    ListXattr {
        size: u32,
        capacity: u32,
        padding: u32,
    },
    Seek {
        fh: u64,
        offset: u64,
        whence: u32,
        padding: u32,
    },
    Release(u64, u32),
    ReleaseFlags(u64, u32),
    SyncFs(u64),
    FsyncDir {
        fh: u64,
        flags: u32,
        padding: u32,
    },
    Fsync {
        fh: u64,
        flags: u32,
        padding: u32,
    },
    Flush {
        fh: u64,
        reserved: u64,
        lock_owner: u64,
    },
}
pub(super) fn post(g: &MmapRegion<()>, base: u16, node: u64, who: (u32, u32), op: Op) {
    let mut body = [0; 24];
    let (opcode, len) = match op {
        Op::SyncFs(padding) => {
            body[..8].copy_from_slice(&padding.to_le_bytes());
            (50, 8)
        }
        Op::Flush {
            fh,
            reserved,
            lock_owner,
        } => {
            body[..8].copy_from_slice(&fh.to_le_bytes());
            body[8..16].copy_from_slice(&reserved.to_le_bytes());
            body[16..].copy_from_slice(&lock_owner.to_le_bytes());
            (25, 24)
        }
        Op::Seek {
            fh,
            offset,
            whence,
            padding,
        } => {
            body[..8].copy_from_slice(&fh.to_le_bytes());
            body[8..16].copy_from_slice(&offset.to_le_bytes());
            body[16..20].copy_from_slice(&whence.to_le_bytes());
            body[20..24].copy_from_slice(&padding.to_le_bytes());
            (46, 24)
        }
        Op::Fsync { fh, flags, padding } | Op::FsyncDir { fh, flags, padding } => {
            body[..8].copy_from_slice(&fh.to_le_bytes());
            body[8..12].copy_from_slice(&flags.to_le_bytes());
            body[12..16].copy_from_slice(&padding.to_le_bytes());
            (
                if matches!(op, Op::FsyncDir { .. }) {
                    30
                } else {
                    20
                },
                16,
            )
        }
        Op::ListXattr { size, padding, .. } => {
            body[..4].copy_from_slice(&size.to_le_bytes());
            body[4..8].copy_from_slice(&padding.to_le_bytes());
            (23, 8)
        }
        Op::Open(f, e) | Op::OpenDir(f, e) => {
            body[..4].copy_from_slice(&f.to_le_bytes());
            body[4..8].copy_from_slice(&e.to_le_bytes());
            (
                if matches!(op, Op::OpenDir(..)) {
                    27u32
                } else {
                    14u32
                },
                8u32,
            )
        }
        Op::ReleaseDir(h) => {
            body[..8].copy_from_slice(&h.to_le_bytes());
            (29, 24)
        }
        Op::ReleaseFlags(h, flags) => {
            body[..8].copy_from_slice(&h.to_le_bytes());
            body[8..12].copy_from_slice(&flags.to_le_bytes());
            (18, 24)
        }
        Op::Release(h, f) => {
            body[..8].copy_from_slice(&h.to_le_bytes());
            body[12..16].copy_from_slice(&f.to_le_bytes());
            (18, 24)
        }
    };
    let mut h = [0; 40];
    h[..4].copy_from_slice(&(40 + len).to_le_bytes());
    h[4..8].copy_from_slice(&opcode.to_le_bytes());
    h[8..16].copy_from_slice(&UNIQUE.to_le_bytes());
    h[16..24].copy_from_slice(&node.to_le_bytes());
    h[24..28].copy_from_slice(&who.0.to_le_bytes());
    h[28..32].copy_from_slice(&who.1.to_le_bytes());
    let v = g.as_volatile_slice();
    for (off, slice) in [
        (HDR, h.as_slice()),
        (DAT, &body[..len as usize]),
        (OUT, &[0x76; 16]),
        (ENTRY, &[0xb4; 16]),
    ] {
        v.write_slice(slice, off).unwrap();
    }
    descriptor(g, 2, GPA + HDR as u64, 40, 1, 1);
    descriptor(g, 1, GPA + DAT as u64, len, 1, 3);
    let capacity = match op {
        Op::Open(..) | Op::OpenDir(..) => 16,
        Op::Seek { .. } => 8,
        Op::ListXattr { capacity, .. } => capacity,
        _ => 0,
    };
    descriptor(
        g,
        3,
        GPA + OUT as u64,
        16,
        if capacity != 0 { 3 } else { 2 },
        0,
    );
    if capacity != 0 {
        descriptor(g, 0, GPA + ENTRY as u64, capacity, 2, 65535);
    }
    v.write_slice(&2u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % 4))
        .unwrap();
    v.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}
pub(super) fn check(
    f: &mut Frontend,
    node: u64,
    who: (u32, u32),
    op: Op,
    result: std::result::Result<u64, i32>,
) {
    let g = &f.guest;
    let base = index(g, US + 2).unwrap();
    post(g, base, node, who, op);
    let mut expected = read::<4096>(g, 0);
    let mut len = 16u32;
    if let (Op::Open(..) | Op::OpenDir(..), Ok(fh)) = (op, result) {
        len = 32;
        expected[ENTRY..ENTRY + 16].fill(0);
        expected[ENTRY..ENTRY + 8].copy_from_slice(&fh.to_le_bytes());
        expected[ENTRY + 8] = u8::from(matches!(op, Op::Open(..)));
    }
    if let (Op::Seek { .. }, Ok(offset)) = (op, result) {
        len = 24;
        expected[ENTRY..ENTRY + 8].copy_from_slice(&offset.to_le_bytes());
    }
    if let (Op::ListXattr { size: 0, .. }, Ok(0)) = (op, result) {
        len = 24;
        expected[ENTRY..ENTRY + 8].fill(0);
    }
    let errno = result.err().unwrap_or(0);
    expected[OUT..OUT + 4].copy_from_slice(&len.to_le_bytes());
    expected[OUT + 4..OUT + 8].copy_from_slice(&(-errno).to_le_bytes());
    expected[OUT + 8..OUT + 16].copy_from_slice(&UNIQUE.to_le_bytes());
    let u = US + 4 + 8 * usize::from(base % 4);
    expected[u..u + 4].copy_from_slice(&2u32.to_le_bytes());
    expected[u + 4..u + 8].copy_from_slice(&len.to_le_bytes());
    expected[US + 2..US + 4].copy_from_slice(&base.wrapping_add(1).to_le_bytes());
    assert_eq!(
        f.export.service_turn().unwrap().requests.unwrap(),
        base.wrapping_add(1)
    );
    assert_eq!(read::<4096>(g, 0), expected);
}
#[test]
fn release_after_forget_does_not_depend_on_lookup_credits() {
    let (t, node) = fixture();
    let mut a = open(&t);
    let mut b = open(&t);
    lookup(&mut a, 0, b"\xff", OWNER.0, 1, 0, node);
    check(&mut a, node, OWNER, Op::Open(0, 0), Ok(1));
    check(&mut a, node, OWNER, Op::Open(0, 0), Ok(2));
    check(&mut b, node, OWNER, Op::Release(1, 0), Err(9));
    check(&mut b, node, OWNER, Op::Open(0, 0), Err(116));
    assert_eq!(forget(&mut a, 0, node, 1).unwrap(), 1);
    check(&mut a, node, OWNER, Op::Open(0, 0), Err(116));
    check(&mut a, node + 1, OWNER, Op::Release(1, 0), Err(9));
    check(&mut a, node, OWNER, Op::Release(1, 1), Err(95));
    check(&mut a, node, (0, 0), Op::Release(1, 0), Ok(0));
    check(&mut a, node, OWNER, Op::Release(1, 0), Err(9));
    check(&mut a, node, OWNER, Op::Release(2, 0), Ok(0));
    let base = index(&a.guest, US + 2).unwrap();
    lookup(&mut a, base, b"\xff", OWNER.0, 1, 0, node);
    check(&mut a, node, OWNER, Op::Open(0, 0), Ok(3));
}
#[test]
fn rejected_opens_and_full_table_do_not_burn_or_recycle_handle_ids() {
    let (t, node) = fixture();
    let mut f = open(&t);
    lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
    for (id, who, flags, extra, errno) in [
        (node, (0, 0), 0, 0, 13),
        (1, OWNER, 0, 0, 21),
        (node, OWNER, 2, 0, 30),
        (node, OWNER, 512, 0, 30),
        (node, OWNER, 0, 1, 95),
        (node, OWNER, 0x80000000, 0, 95),
        (node + 1, OWNER, 0, 0, 116),
    ] {
        check(&mut f, id, who, Op::Open(flags, extra), Err(errno));
    }
    for h in 1..=128 {
        check(&mut f, node, OWNER, Op::Open(0, 0), Ok(h));
    }
    check(&mut f, node, OWNER, Op::Open(0, 0), Err(24));
    check(&mut f, node, OWNER, Op::Release(91, 0), Ok(0));
    check(&mut f, node, OWNER, Op::Open(0, 0), Ok(129));
    check(&mut f, node, OWNER, Op::Release(91, 0), Err(9));
}
#[test]
fn header_only_release_shape_is_not_an_open_destination() {
    let (t, node) = fixture();
    let mut f = open(&t);
    lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
    post(&f.guest, 1, node, OWNER, Op::Open(0, 0));
    descriptor(&f.guest, 3, GPA + OUT as u64, 16, 2, 65535);
    let before = read::<4096>(&f.guest, 0);
    assert!(f.export.service_turn().unwrap().requests.is_err());
    assert_eq!(read::<4096>(&f.guest, 0), before);
    assert!(f.export.service_turn().is_err());
}

#[test]
fn flush_is_repeatable_without_credits_and_release_invalidates_it() {
    let (t, node) = fixture();
    let mut f = open(&t);
    lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
    check(&mut f, node, OWNER, Op::Open(0, 0), Ok(1));
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    let flush = |reserved, lock_owner| Op::Flush {
        fh: 1,
        reserved,
        lock_owner,
    };
    check(&mut f, node + 1, OWNER, flush(0, 0), Err(9));
    for reserved in [1, 1 << 32] {
        check(&mut f, node, OWNER, flush(reserved, 0), Err(95));
    }
    for token in [0, u64::MAX, 123] {
        check(&mut f, node, OWNER, flush(0, token), Ok(0));
    }
    check(&mut f, node, OWNER, Op::Release(1, 0), Ok(0));
    check(&mut f, node, OWNER, flush(0, 0), Err(9));
}

#[test]
fn dense_seek_uses_the_live_handle_and_pinned_size_not_lookup_credit_or_contents() {
    for payload in [&b"\0\0\0\0\0"[..], &b""[..]] {
        let (t, node) = fixture_with_data(payload);
        let mut f = open(&t);
        post_lookup(&f.guest, 0, b"\xff", OWNER.0, 1);
        assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
        assert_eq!(read::<8>(&f.guest, ENTRY), node.to_le_bytes());
        check(&mut f, node, OWNER, Op::Open(0, 0), Ok(1));
        assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
        let size = payload.len() as u64;
        let seek = |whence, offset| Op::Seek {
            fh: 1,
            offset,
            whence,
            padding: 0,
        };
        if size != 0 {
            for offset in [0, size - 1] {
                check(&mut f, node, OWNER, seek(3, offset), Ok(offset));
                check(&mut f, node, OWNER, seek(4, offset), Ok(size));
            }
        }
        for w in [3, 4] {
            for offset in [size, size + 1, i64::MAX as u64] {
                check(&mut f, node, OWNER, seek(w, offset), Err(6));
            }
        }
        // A missing extent and unreadable metadata are different wire replies.
        // After repair, repeat with the same handle (and still no lookup credit).
        let member = t.path().join("member");
        let image = std::fs::read(&member).unwrap();
        let at = last_leaf_payload(&image, 7);
        let raw = std::fs::OpenOptions::new()
            .write(true)
            .open(member)
            .unwrap();
        use std::os::unix::fs::FileExt;
        raw.write_all_at(&[image[at] ^ 1], at as u64).unwrap();
        check(&mut f, node, OWNER, seek(3, size), Err(5));
        check(&mut f, node, OWNER, seek(4, 0), Err(5));
        raw.write_all_at(&image[at..=at], at as u64).unwrap();
        check(
            &mut f,
            node,
            OWNER,
            seek(4, 0),
            if size == 0 { Err(6) } else { Ok(size) },
        );
        check(&mut f, node, (0, 0), seek(3, 0), Err(13));
        check(&mut f, node + 1, OWNER, seek(3, 0), Err(9));
        check(&mut f, node, OWNER, seek(1, 0), Err(22));
        check(&mut f, node, OWNER, seek(4, u64::MAX), Err(22));
        check(
            &mut f,
            node,
            OWNER,
            Op::Seek {
                fh: 1,
                offset: 0,
                whence: 3,
                padding: 1,
            },
            Err(22),
        );
        check(&mut f, node, OWNER, Op::Release(1, 0), Ok(0));
        check(&mut f, node, OWNER, seek(3, 0), Err(9));
    }
}

#[test]
fn seek_requires_exactly_one_eight_byte_reply_body() {
    let (t, node) = fixture();
    for capacity in [7, 9] {
        let mut f = open(&t);
        post(
            &f.guest,
            0,
            node,
            OWNER,
            Op::Seek {
                fh: 1,
                offset: 0,
                whence: 3,
                padding: 0,
            },
        );
        descriptor(&f.guest, 0, GPA + ENTRY as u64, capacity, 2, 65535);
        let before = read::<4096>(&f.guest, 0);
        assert!(f.export.service_turn().unwrap().requests.is_err());
        assert_eq!(read::<4096>(&f.guest, 0), before);
    }
}

#[test]
fn fsync_and_fdatasync_complete_only_on_live_owned_file_handles() {
    let (t, node) = fixture();
    let member = t.path().join("member");
    let before = std::fs::read(&member).unwrap();
    let mut f = open(&t);
    let mut other = open(&t);
    lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
    check(&mut f, node, OWNER, Op::Open(0, 0), Ok(1));
    assert_eq!(forget(&mut f, 0, node, 1).unwrap(), 1);
    let sync = |flags, padding| Op::Fsync {
        fh: 1,
        flags,
        padding,
    };
    for flag in [0, 1, 0] {
        check(&mut f, node, OWNER, sync(flag, 0), Ok(0));
    }
    check(&mut f, node, (0, 0), sync(0, 0), Err(13));
    check(&mut f, node + 1, OWNER, sync(0, 0), Err(9));
    check(&mut other, node, OWNER, sync(0, 0), Err(9));
    check(&mut f, node, OWNER, sync(2, 0), Err(22));
    check(&mut f, node, OWNER, sync(1, 1), Err(22));
    check(&mut f, node, OWNER, Op::Release(1, 0), Ok(0));
    check(&mut f, node, OWNER, sync(1, 0), Err(9));
    drop((f, other));
    assert!(
        before == std::fs::read(&member).unwrap(),
        "read-only sync changed member bytes"
    );
}

#[test]
fn syncfs_checks_root_and_reports_a_failed_namespace_barrier() {
    use std::{fs, os::unix::fs::FileExt};
    use tidefs_local_member::{AttachedNamespace, MemberReader};

    let (t, node) = fixture();
    let mut f = open(&t);
    check(&mut f, 1, OWNER, Op::SyncFs(0), Ok(0));
    check(&mut f, 1, (0, 0), Op::SyncFs(0), Err(13));
    check(&mut f, node, OWNER, Op::SyncFs(0), Err(22));
    check(&mut f, 1, OWNER, Op::SyncFs(1 << 56), Err(22));
    drop(f);

    let path = t.path().join("member");
    let root = MemberReader::open(&path, ID)
        .unwrap()
        .recover_root(0)
        .unwrap()
        .stamp;
    let view = AttachedNamespace::writable_exact(&path, ID, FS, 0, root.digest).unwrap();
    let (b, g) = pair();
    let memory =
        FileQueueMemory::new(b, GPA, layout(), hiprio(), FileQueueBases::default()).unwrap();
    let mut f = Frontend {
        export: FileExport::from_namespace(view, OWNER, FileGrants::WRITE, 1, memory),
        guest: g,
    };
    post_init(&f.guest, 0, layout().slots, 7, 41);
    assert_eq!(f.export.service_turn().unwrap().requests.unwrap(), 1);
    check(&mut f, 1, OWNER, Op::SyncFs(0), Ok(0));
    let before = fs::read(&path).unwrap();
    let at = last_leaf_payload(&before, 5);
    let raw = fs::OpenOptions::new().write(true).open(path).unwrap();
    raw.write_all_at(&[before[at] ^ 1], at as u64).unwrap();
    check(&mut f, 1, OWNER, Op::SyncFs(0), Err(5));
}

#[test]
fn x86_largefile_does_not_admit_other_flags() {
    let (t, node) = fixture();
    let mut f = open(&t);
    lookup(&mut f, 0, b"\xff", OWNER.0, 1, 0, node);
    check(&mut f, node, OWNER, Op::Open(0x8000, 0), Err(95));
    f.export = f
        .export
        .with_guest_open_abi(crate::GuestOpenAbi::LinuxX86_64);
    check(&mut f, node, OWNER, Op::Open(0x8000, 0), Ok(1));
    check(&mut f, node, OWNER, Op::ReleaseFlags(1, 0x8000), Ok(0));
    for (flags, errno) in [(0x8002, 30), (0x8200, 30), (0x8400, 95), (0x20000, 95)] {
        check(&mut f, node, OWNER, Op::Open(flags, 0), Err(errno));
    }
}

#[test]
fn x86_root_directory_accepts_only_directory_and_largefile_flags() {
    let (t, _) = fixture();
    let mut f = open(&t);
    check(&mut f, 1, OWNER, Op::OpenDir(0x18000, 0), Err(95));
    f.export = f
        .export
        .with_guest_open_abi(crate::GuestOpenAbi::LinuxX86_64);
    for flags in [0x18400, 0x18200, 0x38000] {
        check(&mut f, 1, OWNER, Op::OpenDir(flags, 0), Err(95));
    }
    check(&mut f, 1, OWNER, Op::OpenDir(0x18000, 1), Err(95));
    check(&mut f, 1, OWNER, Op::OpenDir(0x18001, 0), Err(21));
    check(&mut f, 1, OWNER, Op::OpenDir(0x18000, 0), Ok(1));
    check(&mut f, 1, OWNER, Op::ReleaseDir(1), Ok(0));
}

#[test]
fn sync_opcodes_refuse_a_reply_body() {
    let (t, node) = fixture();
    for op in [
        Op::Fsync {
            fh: 1,
            flags: 0,
            padding: 0,
        },
        Op::FsyncDir {
            fh: 1,
            flags: 0,
            padding: 0,
        },
        Op::SyncFs(0),
    ] {
        let mut f = open(&t);
        let g = &f.guest;
        post(g, 0, node, OWNER, op);
        descriptor(g, 3, GPA + OUT as u64, 16, 3, 0);
        descriptor(g, 0, GPA + ENTRY as u64, 8, 2, 65535);
        let before = read::<4096>(g, 0);
        assert!(f.export.service_turn().unwrap().requests.is_err());
        assert_eq!(read::<4096>(g, 0), before);
    }
}
