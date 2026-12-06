// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::handle_read::{check as read_page, Query};
use super::handle_tests::{check as handle, Op};
use super::*;

// All four names in this fixture fit in a 32-byte Linux fuse_dirent.
fn record(id: u64, cookie: u64, kind: u32, name: &[u8]) -> [u8; 32] {
    let mut r = [0; 32];
    r[..8].copy_from_slice(&id.to_le_bytes());
    r[8..16].copy_from_slice(&cookie.to_le_bytes());
    r[16..20].copy_from_slice(&(name.len() as u32).to_le_bytes());
    r[20..24].copy_from_slice(&kind.to_le_bytes());
    r[24..24 + name.len()].copy_from_slice(name);
    r
}
#[test]
fn directory_cookies_resume_complete_raw_names_without_lookup_credits() {
    let (t, node) = fixture();
    let other =
        tidefs_local_member::AttachedNamespace::read_only(&t.path().join("member"), ID, FS, 0)
            .unwrap()
            .lookup(b"other")
            .unwrap()
            .get();
    let mut f = open(&t);
    handle(&mut f, 1, OWNER, Op::OpenDir(0, 0), Ok(1));
    let page = |off, n| Query::new(1, 1, off, n).dir();
    let rows = [
        record(1, 1, 4, b"."),
        record(1, 2, 4, b".."),
        record(other, 3, 8, b"other"),
        record(node, 4, 8, b"\xff"),
    ];
    read_page(&mut f, page(0, 31), Err(22));
    read_page(&mut f, page(0, 63), Ok(&rows[0]));
    read_page(&mut f, page(1, 64), Ok(&rows[1..3].concat()));
    read_page(&mut f, page(3, 128), Ok(&rows[3]));
    read_page(&mut f, page(4, 32), Ok(&[]));
    read_page(&mut f, page(u64::MAX, 32), Err(22));
    read_page(&mut f, page(0, 128), Ok(&rows.concat()));
    handle(&mut f, node, OWNER, Op::Open(0, 0), Err(116));
    handle(&mut f, 1, OWNER, Op::ReleaseDir(1), Ok(0));
    read_page(&mut f, page(0, 64), Err(9));
}
#[test]
fn directory_and_file_handles_cannot_read_or_close_each_other() {
    let (t, node) = fixture();
    let mut f = open(&t);
    handle(&mut f, node, OWNER, Op::OpenDir(0, 0), Err(20));
    handle(
        &mut f,
        1,
        (OWNER.0 ^ 1, OWNER.1),
        Op::OpenDir(0, 0),
        Err(13),
    );
    handle(&mut f, 1, OWNER, Op::OpenDir(1, 0), Err(21));
    handle(&mut f, 1, OWNER, Op::OpenDir(0, 1), Err(95));
    handle(&mut f, 1, OWNER, Op::OpenDir(0, 0), Ok(1));
    lookup(&mut f, 5, b"\xff", OWNER.0, 1, 0, node);
    handle(&mut f, node, OWNER, Op::Open(0, 0), Ok(2));
    handle(&mut f, 1, OWNER, Op::Release(1, 0), Err(9));
    handle(&mut f, 1, OWNER, Op::ReleaseDir(2), Err(9));
    read_page(&mut f, Query::new(1, 2, 0, 32).dir(), Err(9));
    read_page(&mut f, Query::new(node, 1, 0, 1), Err(9));
    read_page(&mut f, Query::new(node, 2, 0, 1), Ok(b"h"));
    read_page(
        &mut f,
        Query::new(1, 1, 0, 32).dir(),
        Ok(&record(1, 1, 4, b".")),
    );
    handle(
        &mut f,
        1,
        (OWNER.0, OWNER.1 ^ 1),
        Op::ReleaseDir(1),
        Err(13),
    );
    handle(&mut f, 1, OWNER, Op::ReleaseDir(1), Ok(0));
    handle(&mut f, node, OWNER, Op::Release(2, 0), Ok(0));
}

#[test]
fn sync_keeps_the_directory_open_but_cannot_sync_a_file_or_released_handle() {
    let (t, node) = fixture();
    let member = t.path().join("member");
    let before = std::fs::read(&member).unwrap();
    let mut f = open(&t);
    let mut another = open(&t);
    let sync = |fh, flags, padding| Op::FsyncDir { fh, flags, padding };
    handle(&mut f, 1, OWNER, Op::OpenDir(0, 0), Ok(1));
    lookup(&mut f, 1, b"\xff", OWNER.0, 1, 0, node);
    handle(&mut f, node, OWNER, Op::Open(0, 0), Ok(2));
    for flag in [0, 1, 0] {
        handle(&mut f, 1, OWNER, sync(1, flag, 0), Ok(0));
    }
    handle(
        &mut f,
        1,
        OWNER,
        Op::Fsync {
            fh: 1,
            flags: 0,
            padding: 0,
        },
        Err(9),
    );
    handle(&mut f, 1, OWNER, sync(2, 0, 0), Err(9));
    handle(&mut f, node, OWNER, sync(1, 0, 0), Err(9));
    handle(&mut another, 1, OWNER, sync(1, 0, 0), Err(9));
    handle(&mut f, 1, (OWNER.0, OWNER.1 ^ 1), sync(1, 0, 0), Err(13));
    handle(&mut f, 1, OWNER, sync(1, 2, 0), Err(22));
    handle(&mut f, 1, OWNER, sync(1, 1, 1), Err(22));
    read_page(
        &mut f,
        Query::new(1, 1, 1, 32).dir(),
        Ok(&record(1, 2, 4, b"..")),
    );
    handle(&mut f, 1, OWNER, Op::ReleaseDir(1), Ok(0));
    handle(&mut f, 1, OWNER, sync(1, 0, 0), Err(9));
    handle(&mut f, node, OWNER, Op::Release(2, 0), Ok(0));
    drop((f, another));
    assert!(
        before == std::fs::read(&member).unwrap(),
        "read-only directory sync changed the member"
    );
}
