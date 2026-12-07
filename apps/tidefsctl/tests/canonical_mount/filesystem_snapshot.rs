// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{collections::BTreeSet, os::unix::fs::FileExt};

#[test]
#[ignore = "requires private Linux FUSE on admitted local storage"]
fn filesystem_snapshot_keeps_unopened_names_and_data_during_live_slot_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let m = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let slots = 96;
    let mut pool =
        LocalPool::create_reclaimable(&m, ID, 2 * LABEL_AREA_BYTES + slots * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"old", &[0xfa; 2048]).unwrap();
    pool.create_file(FS, b"new", &[0xfb; 2048]).unwrap();
    let vol = DatasetId([3; 16]);
    pool.create_volume(vol, 4096).unwrap();
    pool.write_volume(vol, 0, b"volume before").unwrap();
    drop(pool);
    let mut ns = tidefs_local_member::AttachedNamespace::writable(&m, ID, FS, 0).unwrap();
    let old_inode = ns.lookup(b"old").unwrap();
    ns.link(old_inode, b"alias").unwrap();
    drop(ns);
    let target = format!(
        "{}/{}@{}",
        "07".repeat(16),
        "04".repeat(16),
        "09".repeat(16)
    );
    let create = || {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args([
                "snapshot",
                "create",
                &target,
                "--canonical-member",
                &"08".repeat(16),
                "--devices",
            ])
            .arg(&m)
            .output()
            .unwrap()
    };
    let r = create();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let before = fs::read(&m).unwrap();
    assert!(!create().status.success());
    assert_eq!(before, fs::read(&m).unwrap());
    // Same name under another dataset. Encoding a volume pin must preserve the filesystem row.
    let vs = LocalPool::snapshot_volume_offline(&m, ID, 0, vol, [9; 16]).unwrap();
    let mut guard = mount(dir, true, vs.generation.get());
    let root = fs::File::open(&point).unwrap();
    let writer = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(point.join("new"))
        .unwrap();
    // Advance the mount's internal pin as well: old bytes now survive only via
    // the snapshot, not via a detached descriptor or either live name.
    {
        let alias = fs::OpenOptions::new()
            .write(true)
            .open(point.join("alias"))
            .unwrap();
        alias.write_all_at(&[0xec; 2048], 0).unwrap();
        alias.sync_all().unwrap();
    }
    assert_eq!(fs::read(point.join("old")).unwrap(), [0xec; 2048]);
    fs::remove_file(point.join("alias")).unwrap();
    fs::remove_file(point.join("old")).unwrap();
    fs::rename(point.join("new"), point.join("old")).unwrap();
    root.sync_all().unwrap();
    let mut used = BTreeSet::new();
    let mut reused = 0;
    let mut waits = 0;
    for value in 1..=64u8 {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            match writer.write_at(&[value; 2048], 0) {
                Ok(2048) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => {
                    waits += 1;
                    assert!(Instant::now() < until, "stuck at write {value}");
                    thread::sleep(Duration::from_millis(5));
                }
                r => panic!("unexpected write {r:?}"),
            }
        }
        writer.sync_data().unwrap();
        let mut actual = [0; 2048];
        writer.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, [value; 2048]);
        let b = fs::read(&m).unwrap();
        let h = tidefs_canonical_frame::HEADER_BYTES;
        let indices = b[LABEL_AREA_BYTES as usize..b.len() - LABEL_AREA_BYTES as usize]
            .chunks_exact(4096)
            .enumerate()
            .filter(|(_, p)| p[h..h + 2048] == actual)
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        assert_eq!(indices.len(), 1);
        reused += usize::from(!used.insert(indices[0]));
    }
    assert!(reused > 0 && waits > 0);
    assert_eq!(
        fs::metadata(&m).unwrap().len(),
        2 * LABEL_AREA_BYTES + slots * 4096
    );
    assert_eq!(fs::read(point.join("old")).unwrap(), [64; 2048]);
    assert!(!point.join("alias").exists());
    assert!(!point.join("new").exists());
    // Kill only after the live same-FD overwrite evidence; recovery is a separate check.
    guard.child.kill().unwrap();
    guard.child.wait().unwrap();
    drop((root, writer));
    assert!(guard.shutdown(&point));
    let dir = guard.dir.take().unwrap();
    let read = tidefs_local_member::MemberReader::open(&m, ID).unwrap();
    let view = read.recover_pool(0).unwrap();
    assert_eq!(view.read_named_file(FS, b"old").unwrap(), [64; 2048]);
    assert_eq!(
        view.read_volume_snapshot(vol, [9; 16], 0, 13).unwrap(),
        b"volume before"
    );
    assert_eq!(view.filesystem_snapshots().count(), 1);
    assert_eq!(view.volume_snapshots().count(), 1);
    let lifecycle = read.recover_root(0).unwrap().roots.lifecycle;
    drop(view);
    drop(read);
    let mut cmd = mount_command(dir.path(), false, 0, FS, None);
    cmd.args(["--filesystem-snapshot", &"09".repeat(16)]);
    let guard = spawn_mount(dir, cmd);
    assert_eq!(fs::read(point.join("old")).unwrap(), [0xfa; 2048]);
    assert_eq!(fs::read(point.join("alias")).unwrap(), [0xfa; 2048]);
    assert_eq!(fs::read(point.join("new")).unwrap(), [0xfb; 2048]);
    assert_eq!(
        fs::metadata(point.join("alias")).unwrap().ino(),
        fs::metadata(point.join("old")).unwrap().ino()
    );
    assert_eq!(fs::metadata(point.join("alias")).unwrap().nlink(), 2);
    assert!(fs::OpenOptions::new()
        .write(true)
        .open(point.join("old"))
        .is_err());
    // The live directory now has one inode; the captured one has two plus root.
    let space = rustix::fs::statvfs(&point).unwrap();
    assert_eq!(space.f_files - space.f_ffree, 3);
    assert_eq!(space.f_bavail, 0);
    // Damage only the lifecycle edge after admission. The open FD and root
    // lookup may not quietly use their cached namespace. Repair the same byte
    // and repeat without remounting. This is a private corruption fixture.
    let fd = fs::File::open(point.join("old")).unwrap();
    let raw = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&m)
        .unwrap();
    let off = lifecycle.offset + tidefs_canonical_frame::HEADER_BYTES as u64;
    let mut byte = [0];
    raw.read_exact_at(&mut byte, off).unwrap();
    raw.write_all_at(&[byte[0] ^ 1], off).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(
        fd.read_at(&mut [0; 16], 0).unwrap_err().raw_os_error(),
        Some(libc::EIO)
    );
    assert_eq!(
        rustix::fs::statvfs(&point).err(),
        Some(rustix::io::Errno::IO)
    );
    raw.write_all_at(&byte, off).unwrap();
    raw.sync_all().unwrap();
    let mut check = [0; 16];
    fd.read_exact_at(&mut check, 0).unwrap();
    assert_eq!(check, [0xfa; 16]);
    drop(fd);
    let _dir = unmount(guard);
    eprintln!("filesystem snapshot: {reused} data-slot reuses, {waits} foreground waits, captured aliases and bytes survived writer death");
}
