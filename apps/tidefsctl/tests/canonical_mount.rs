// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};

// Only unmount this test's fresh private directory. On failed cleanup retain
// the directory rather than allowing TempDir to descend through a live mount.
struct MountGuard {
    child: Child,
    dir: Option<tempfile::TempDir>,
}
impl MountGuard {
    fn shutdown(&mut self, point: &Path) -> bool {
        for helper in ["fusermount3", "fusermount"] {
            if Command::new(helper)
                .arg("-u")
                .arg("--")
                .arg(point)
                .status()
                .is_ok_and(|s| s.success())
            {
                return true;
            }
        }
        false
    }
}
impl Drop for MountGuard {
    fn drop(&mut self) {
        let Some(dir) = self.dir.take() else { return };
        let point = dir.path().join("mounted");
        let _ = self.child.kill();
        let _ = self.child.wait();
        if self.shutdown(&point) {
            drop(dir)
        } else {
            eprintln!("mount cleanup uncertain; retained {}", dir.keep().display());
        }
    }
}
const ID: MemberIdentity = MemberIdentity {
    pool: [7; 16],
    member: [8; 16],
};
const FS: DatasetId = DatasetId([4; 16]);
fn mount(dir: tempfile::TempDir, edit: bool, floor: u64) -> MountGuard {
    mount_dataset(dir, edit, floor, FS, None)
}
fn mount_dataset(
    dir: tempfile::TempDir,
    edit: bool,
    floor: u64,
    dataset: DatasetId,
    digest: Option<&str>,
) -> MountGuard {
    let cmd = mount_command(dir.path(), edit, floor, dataset, digest);
    spawn_mount(dir, cmd)
}
fn spawn_mount(dir: tempfile::TempDir, mut cmd: Command) -> MountGuard {
    let point = dir.path().join("mounted");
    let before_mount_dev = fs::metadata(&point).unwrap().dev();
    let child = cmd.spawn().unwrap();
    let mut guard = MountGuard {
        child,
        dir: Some(dir),
    };
    let wait = Instant::now() + Duration::from_secs(10);
    while fs::metadata(&point).unwrap().dev() == before_mount_dev {
        assert!(
            guard.child.try_wait().unwrap().is_none(),
            "mount exited before attachment"
        );
        assert!(Instant::now() < wait, "mount readiness timeout");
        thread::sleep(Duration::from_millis(25));
    }
    guard
}
fn mount_command(
    dir: &Path,
    edit: bool,
    floor: u64,
    dataset: DatasetId,
    digest: Option<&str>,
) -> Command {
    let dataset = format!("{:032x}", u128::from_be_bytes(dataset.0));
    let point = dir.join("mounted");
    let member = dir.join("member");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    cmd.args(["filesystem", "probe-canonical-fuse", &"07".repeat(16)])
        .arg(&point)
        .args([
            "--canonical-member",
            &"08".repeat(16),
            "--filesystem",
            &dataset,
            "--minimum-generation",
            &floor.to_string(),
            if edit {
                "--canonical-edit"
            } else {
                "--read-only"
            },
            "--devices",
        ])
        .arg(&member);
    if let Some(digest) = digest {
        cmd.arg("--expected-root-digest").arg(digest);
    }
    cmd
}
fn unmount(mut guard: MountGuard) -> tempfile::TempDir {
    let point = guard.dir.as_ref().unwrap().path().join("mounted");
    assert!(guard.shutdown(&point));
    let wait = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = guard.child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < wait, "session did not exit");
        thread::sleep(Duration::from_millis(25));
    }
    guard.dir.take().unwrap()
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_replace_preserves_open_inodes_and_reopens_through_read_only_mount() {
    use rustix::fs::{statvfs, StatVfsMountFlags as Flags};
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"old", b"before").unwrap();
    let initial = p.create_file(FS, b"tmp", b"B0").unwrap();
    drop(p);
    let assert_mount_flags = |read_only| {
        let flags = statvfs(&point).unwrap().f_flag;
        assert!(
            flags.contains(Flags::NOATIME | Flags::NODEV | Flags::NOSUID | Flags::NOEXEC),
            "{flags:?}"
        );
        assert_eq!(flags.contains(Flags::RDONLY), read_only);
    };
    let guard = mount(dir, true, initial.generation.get());
    assert_mount_flags(false);
    let a = fs::File::open(point.join("old")).unwrap();
    let b = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(point.join("tmp"))
        .unwrap();
    b.write_all_at(b"1", 1).unwrap();
    b.sync_data().unwrap();
    fs::rename(point.join("tmp"), point.join("old")).unwrap();
    fs::File::open(&point).unwrap().sync_all().unwrap();
    let mut old = [0; 6];
    a.read_exact_at(&mut old, 0).unwrap();
    assert_eq!(&old, b"before");
    assert_eq!(a.metadata().unwrap().nlink(), 0);
    assert_ne!(a.metadata().unwrap().ino(), b.metadata().unwrap().ino());
    assert_eq!(
        fs::metadata(point.join("old")).unwrap().ino(),
        b.metadata().unwrap().ino()
    );
    assert_eq!(fs::read(point.join("old")).unwrap(), b"B1");
    assert!(matches!(
        LocalPool::import(&member, ID, 0),
        Err(tidefs_local_member::Error::MemberBusy)
    ));
    drop(a);
    drop(b);
    let dir = unmount(guard);
    let stamp = tidefs_local_member::MemberReader::open(&member, ID)
        .unwrap()
        .recover_root(initial.generation.get() + 3)
        .unwrap()
        .stamp;
    let guard = mount(dir, false, stamp.generation.get());
    assert_mount_flags(true);
    assert_eq!(fs::read(point.join("old")).unwrap(), b"B1");
    let names = fs::read_dir(&point)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(names, ["old"]);
    assert_eq!(
        fs::metadata(point.join("tmp")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    for err in [
        fs::OpenOptions::new()
            .write(true)
            .open(point.join("old"))
            .unwrap_err(),
        fs::rename(point.join("old"), point.join("new")).unwrap_err(),
    ] {
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::PermissionDenied
            ),
            "unexpected refusal: {err}"
        );
    }
    let dir = unmount(guard);
    assert_eq!(
        tidefs_local_member::MemberReader::open(&member, ID)
            .unwrap()
            .recover_root(0)
            .unwrap()
            .stamp,
        stamp
    );
    drop(dir);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_truncating_open_changes_the_pinned_inode_only_after_handle_admission() {
    use rustix::fs::{seek, tell, SeekFrom};
    use rustix::io::Errno;
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 24 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    let initial = pool.create_file(FS, b"old", b"old secret tail").unwrap();
    drop(pool);
    let name = point.join("old");
    let guard = mount(dir, true, initial.generation.get());
    let old = fs::File::open(&name).unwrap();
    let ino = old.metadata().unwrap().ino();
    let trunc = || {
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&name)
    };
    // Use up the mount's 128 file/dir handles, not the process fd limit.
    let mut pins: Vec<_> = (1..128).map(|_| fs::File::open(&name).unwrap()).collect();
    assert_eq!(trunc().unwrap_err().raw_os_error(), Some(24)); // EMFILE
    let mut before = [0; 15];
    old.read_exact_at(&mut before, 0).unwrap();
    assert_eq!(&before, b"old secret tail");
    pins.clear();
    assert_eq!(seek(&old, SeekFrom::Data(1)).unwrap(), 1);
    let writer = trunc().unwrap();
    for origin in [SeekFrom::Hole(0), SeekFrom::Data(0)] {
        assert_eq!(seek(&old, origin), Err(Errno::NXIO));
        assert_eq!(tell(&old).unwrap(), 1);
    }
    assert_eq!(writer.metadata().unwrap().ino(), ino);
    assert_eq!(old.metadata().unwrap().size(), 0);
    assert_eq!(old.read_at(&mut before, 0).unwrap(), 0);
    writer.write_all_at(b"x", 2).unwrap();
    writer.sync_all().unwrap();
    // Extending a dense frame materializes zeros; it does not create an extent hole.
    assert_eq!(seek(&old, SeekFrom::Data(0)).unwrap(), 0);
    assert_eq!(seek(&old, SeekFrom::Hole(0)).unwrap(), 3);
    assert_eq!(seek(&old, SeekFrom::Data(4)), Err(Errno::NXIO));
    assert_eq!(tell(&old).unwrap(), 3);
    let mut bytes = [0; 4];
    assert_eq!(old.read_at(&mut bytes, 0).unwrap(), 3);
    assert_eq!(&bytes[..3], b"\0\0x");
    // After these two inode updates there is no space for a third. The
    // failed open must not issue its handle and preserve the bytes.
    assert_eq!(trunc().unwrap_err().raw_os_error(), Some(28)); // ENOSPC
    let missing = point.join("no-space");
    let create = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&missing);
    assert_eq!(create.unwrap_err().raw_os_error(), Some(libc::ENOSPC));
    assert!(!missing.try_exists().unwrap());
    assert_eq!(fs::read(&name).unwrap(), b"\0\0x");
    drop(writer);
    drop(old);
    let dir = unmount(guard);
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    let selected = reader.recover_pool(0).unwrap();
    // Exactly takeover + truncate + write. None of the refused operations published anything.
    assert_eq!(
        selected.stamp().generation.get(),
        initial.generation.get() + 3
    );
    assert_eq!(selected.read_named_file(FS, b"old").unwrap(), b"\0\0x");
    drop(reader);
    drop(dir);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_resize_keeps_the_inode_and_does_not_restore_discarded_bytes() {
    use std::{
        ffi::CString,
        io::{Seek, SeekFrom},
        os::unix::ffi::OsStrExt,
    };
    use tidefs_canonical_frame::MAX_PAYLOAD;
    fn truncate(path: &Path, length: i64) -> io::Result<()> {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: name is a live NUL-terminated path. Call the path syscall,
        // not an open(O_TRUNC) or an open followed by ftruncate.
        if unsafe { libc::truncate(name.as_ptr(), length as libc::off_t) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 35 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"old", b"replaced inode").unwrap();
    let initial = pool.create_file(FS, b"source", b"abSECRET").unwrap();
    drop(pool);
    let guard = mount(dir, true, initial.generation.get());
    let name = point.join("old");
    let source = point.join("source");
    let rw = |name| {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
            .unwrap()
    };
    let displaced = rw(&name);
    let mut writer = rw(&source);
    writer.seek(SeekFrom::Start(7)).unwrap();
    truncate(&source, 2).unwrap();
    assert_eq!(writer.metadata().unwrap().len(), 2);
    fs::rename(&source, &name).unwrap();
    assert_eq!(
        displaced.set_len(1).unwrap_err().raw_os_error(),
        Some(libc::EOPNOTSUPP)
    );
    assert_eq!(displaced.metadata().unwrap().len(), 14);
    let mut expected = vec![0; MAX_PAYLOAD];
    expected[..2].copy_from_slice(b"ab");
    writer.set_len(MAX_PAYLOAD as u64).unwrap();
    assert_eq!(writer.stream_position().unwrap(), 7);
    assert_eq!(fs::read(&name).unwrap(), expected);
    writer.set_len(MAX_PAYLOAD as u64).unwrap(); // no additional allocation
    assert_eq!(
        writer.set_len(1).unwrap_err().raw_os_error(),
        Some(libc::ENOSPC)
    );
    assert_eq!(
        truncate(&name, MAX_PAYLOAD as i64 + 1)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EFBIG)
    );
    writer.sync_all().unwrap();
    drop(writer);
    drop(displaced);
    let dir = unmount(guard);
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    let recovered = reader.recover_pool(0).unwrap();
    assert_eq!(
        recovered.stamp().generation.get(),
        initial.generation.get() + 4
    );
    assert_eq!(recovered.read_named_file(FS, b"old").unwrap(), expected);
    drop(reader);
    drop(dir);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_corruption_returns_eio_and_fences_writable_barriers() {
    // Each operation must detect corruption without an earlier failed read.
    for op in [
        FirstAccess::Read,
        FirstAccess::DataSync,
        FirstAccess::Truncate,
        FirstAccess::Unlink,
    ] {
        corrupt_then_refuse(op);
    }
}

enum FirstAccess {
    Read,
    DataSync,
    Truncate,
    Unlink,
}

fn corrupt_then_refuse(op: FirstAccess) {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    const DATA: &[u8] = b"private-test-corruption-marker";
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 20 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    let baseline = p.create_file(FS, b"old", b"initial").unwrap();
    drop(p);
    let guard = mount(dir, true, baseline.generation.get());
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(point.join("old"))
        .unwrap();
    let mut b = [0; 1];
    f.write_all_at(DATA, 0).unwrap();
    if !matches!(op, FirstAccess::DataSync) {
        f.read_exact_at(&mut b, 0).unwrap();
        assert_eq!(b, [DATA[0]]);
    }
    // Fault injection goes through the *test-owned backing file*, not the mount.
    // Search only this tiny image and require exactly one matching data frame.
    let raw = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&member)
        .unwrap();
    let mut image = [0; FRAME_BYTES];
    let mut locations = Vec::new();
    for i in 0..20 {
        let start = LABEL_AREA_BYTES + i * FRAME_BYTES as u64;
        raw.read_exact_at(&mut image, start).unwrap();
        if &image[..8] == b"TIDEFRM\0"
            && image[10..12] == [1, 0]
            && image[HEADER_BYTES..].starts_with(DATA)
        {
            locations.push(start + HEADER_BYTES as u64);
        }
    }
    assert_eq!(locations.len(), 1);
    raw.write_all_at(b"!", locations[0] + 5).unwrap();
    raw.sync_all().unwrap();
    drop(raw);
    // The requested byte itself is unchanged: accepting it from a cache or
    // validating only that range would conceal the damaged frame.
    let first_error = match op {
        FirstAccess::DataSync => f
            .sync_data()
            .expect_err("fdatasync acknowledged a corrupt just-written frame"),
        FirstAccess::Read => f.read_at(&mut b, 0).unwrap_err(),
        FirstAccess::Truncate => fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(point.join("old"))
            .unwrap_err(),
        FirstAccess::Unlink => fs::remove_file(point.join("old")).unwrap_err(),
    };
    for err in [
        first_error,
        f.sync_all().unwrap_err(),
        fs::rename(point.join("old"), point.join("new")).unwrap_err(),
    ] {
        assert_eq!(err.raw_os_error(), Some(5), "expected Linux EIO, got {err}");
    }
    drop(f);
    let dir = unmount(guard);
    let m = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(
        m.recover_root(0).unwrap().stamp.generation.get(),
        baseline.generation.get() + 2
    );
    assert!(matches!(
        m.recover_pool(0),
        Err(tidefs_local_member::Error::Frame(_))
    ));
    drop(m);
    drop(dir);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_hard_links_reopen_as_one_inode_and_last_unlink_preserves_an_open_reader() {
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 38 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"old", b"keep").unwrap();
    let floor = p.create_file(FS, b"a", b"hello").unwrap().generation.get();
    drop(p);
    let run_status = |path: &Path, json: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args([
            "pool",
            "status",
            &"07".repeat(16),
            "--canonical-member",
            &"08".repeat(16),
            "--devices",
        ])
        .arg(path);
        if json {
            cmd.arg("--json");
        }
        cmd.output().unwrap()
    };
    let status = |names: u64, files: u64, bytes: u64| {
        let before = fs::read(&member).unwrap();
        let run = |json| {
            let out = run_status(&member, json);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        let report: serde_json::Value = serde_json::from_slice(&run(true)).unwrap();
        let row = &report["datasets"][0];
        assert_eq!(
            row["filesystem_names"], names,
            "missing or incorrect linked-name count"
        );
        assert_eq!(row["filesystem_files"], files);
        assert_eq!(row["filesystem_logical_bytes"], bytes);
        assert!(String::from_utf8(run(false)).unwrap().contains(&format!(
            "names: {names}, regular files: {files}, logical bytes: {bytes}"
        )));
        assert!(before == fs::read(&member).unwrap());
    };
    let a = point.join("a");
    let b = point.join("b");
    let guard = mount(dir, true, floor);
    let ino = fs::metadata(&a).unwrap().ino();
    fs::hard_link(&a, &b).unwrap();
    assert_eq!(
        fs::hard_link(&a, &b).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    fs::rename(&a, &b).unwrap(); // Same inode: neither name is removed.
    let writer = fs::OpenOptions::new().write(true).open(&b).unwrap();
    writer.write_all_at(b"!", 4).unwrap();
    writer.sync_data().unwrap();
    drop(writer);
    assert_eq!(fs::read(&a).unwrap(), b"hell!");
    fs::File::open(&point).unwrap().sync_all().unwrap();
    let dir = unmount(guard);

    status(3, 2, 9); // a and b each name the same five-byte file.
    let guard = mount(dir, true, floor + 3);
    let reader = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&b)
        .unwrap();
    for path in [&a, &b] {
        let attr = fs::metadata(path).unwrap();
        assert_eq!((attr.ino(), attr.nlink()), (ino, 2));
    }
    fs::remove_file(&b).unwrap();
    assert_eq!(reader.metadata().unwrap().nlink(), 1);
    assert_eq!(fs::read(&a).unwrap(), b"hell!");
    fs::remove_file(&a).unwrap();
    assert_eq!(reader.metadata().unwrap().nlink(), 0);
    let mut bytes = [0; 5];
    reader.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(&bytes, b"hell!");
    assert_eq!(
        reader.write_at(b"x", 0).unwrap_err().raw_os_error(),
        Some(libc::EOPNOTSUPP)
    );
    // The append frontier is exhausted. Removing another last name needs
    // metadata even though it removes a file; keep its name and bytes intact.
    assert_eq!(
        fs::remove_file(point.join("old"))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ENOSPC)
    );
    fs::File::open(&point).unwrap().sync_all().unwrap();
    drop(reader);
    let dir = unmount(guard);

    status(1, 1, 4); // Both aliases are gone; only old remains.
                     // The removed file no longer counts, but the preceding root still names it.
                     // Damage only that frame in a separate image: no partial current-only report.
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    let mut image = fs::read(&member).unwrap();
    let mut matches = image.chunks_exact_mut(FRAME_BYTES).filter(|frame| {
        &frame[..8] == b"TIDEFRM\0"
            && frame[10..12] == [1, 0]
            && frame[48..64] == FS.0
            && &frame[HEADER_BYTES..HEADER_BYTES + 5] == b"hell!"
    });
    matches.next().unwrap()[HEADER_BYTES] ^= 1;
    assert!(matches.next().is_none());
    let cut = dir.path().join("damaged-predecessor");
    fs::write(&cut, &image).unwrap();
    for json in [true, false] {
        let out = run_status(&cut, json);
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("DigestMismatch"));
    }
    assert!(image == fs::read(&cut).unwrap());
    let guard = mount(dir, false, floor + 6);
    for path in [&a, &b] {
        assert_eq!(
            fs::metadata(path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
    assert_eq!(fs::read(point.join("old")).unwrap(), b"keep");
    let dir = unmount(guard);
    let recovered = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(
        recovered.recover_pool(0).unwrap().stamp().generation.get(),
        floor + 6
    );
    drop(recovered);
    drop(dir);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_create_on_an_empty_filesystem_and_recover_its_first_file() {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    // Start at the operator surface: no library-created fixtures or implicit formatting.
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(args)
            .arg("--canonical-member")
            .arg("08".repeat(16))
            .arg("--devices")
            .arg(&member)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let pool = "07".repeat(16);
    let size = (2 * LABEL_AREA_BYTES + 1600 * 4096).to_string();
    let created = run(&[
        "pool",
        "create",
        &pool,
        "--file-devices",
        "--member-bytes",
        &size,
    ]);
    assert_eq!(created["generation"], 1);
    let filesystem = run(&[
        "filesystem",
        "create",
        &format!("{pool}/{}", "04".repeat(16)),
        "--minimum-generation",
        "1",
    ]);
    let floor = filesystem["generation"].as_u64().unwrap();
    assert_eq!(floor, 3);
    let guard = mount(dir, true, floor);
    let new = |name: &str, mode| {
        fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(mode)
            .open(point.join(name))
    };
    let err = new("refused", 0o400).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    assert!(!point.join("refused").try_exists().unwrap());
    let file = new("first", 0o600).unwrap();
    let ino = file.metadata().unwrap().ino();
    assert_eq!(file.metadata().unwrap().mode() & 0o7777, 0o600);
    file.write_all_at(b"first bytes", 0).unwrap();
    file.sync_all().unwrap();
    assert_eq!(
        new("first", 0o600).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );

    // CREATE must acquire an open handle before it publishes a directory entry.
    let held = (1..128)
        .map(|_| fs::File::open(point.join("first")).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        new("no-handle", 0o600).unwrap_err().raw_os_error(),
        Some(24)
    ); // EMFILE
    assert!(!point.join("no-handle").try_exists().unwrap());
    drop(held);
    drop(file);

    // Cross the session pin limit with the same pathname. Retire only old
    // identities the kernel no longer needs, not the still-open displaced one.
    let old = new("temp", 0o600).unwrap();
    old.write_all_at(b"pinned", 0).unwrap();
    fs::remove_file(point.join("temp")).unwrap();
    const REUSES: u64 = 130;
    for _ in 0..REUSES {
        drop(new("temp", 0o600).unwrap());
        fs::remove_file(point.join("temp")).unwrap();
    }
    let mut buf = [0; 6];
    old.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"pinned");
    drop(old);
    fs::File::open(&point).unwrap().sync_all().unwrap();
    let dir = unmount(guard);
    // Takeover, first create/write, old temp create/write/unlink, then
    // exactly two mutations for each reuse. Refusals did not publish a root.
    let expected = floor + 6 + 2 * REUSES;
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(
        reader.recover_pool(0).unwrap().stamp().generation.get(),
        expected
    );
    drop(reader);
    let guard = mount(dir, false, expected);
    assert_eq!(
        new("read-only", 0o600).unwrap_err().raw_os_error(),
        Some(libc::EROFS)
    );
    assert_eq!(fs::metadata(point.join("first")).unwrap().ino(), ino);
    assert_eq!(fs::read(point.join("first")).unwrap(), b"first bytes");
    assert_eq!(
        fs::read_dir(&point)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>(),
        ["first"]
    );
    drop(unmount(guard));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_statfs_tracks_pool_frames_and_live_inodes() {
    use rustix::fs::statvfs;
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use tidefs_local_member::MemberReader;
    let dir = tempfile::tempdir().unwrap();
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let member = dir.path().join("member");
    const BLOCK: u64 = 4096;
    const FRAMES: u64 = 96;
    let mut pool =
        LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + FRAMES * BLOCK).unwrap();
    pool.create_filesystem(FS).unwrap();
    let initial = pool.create_file(FS, b"a", b"bytes").unwrap();
    drop(pool);
    let committed_free = || {
        MemberReader::open(&member, ID)
            .unwrap()
            .recover_pool(0)
            .unwrap()
            .remaining_append_bytes()
            / BLOCK
    };
    let before = committed_free();
    let guard = mount(dir, true, initial.generation.get());
    let start = statvfs(&point).unwrap();
    assert_eq!(
        (start.f_blocks, start.f_bfree, start.f_bavail),
        (FRAMES, before, before)
    );
    assert_eq!(
        (start.f_bsize, start.f_frsize, start.f_namemax),
        (BLOCK, BLOCK, 255)
    );
    assert_eq!(start.f_files - start.f_ffree, 2); // root and a
    fs::hard_link(point.join("a"), point.join("b")).unwrap();
    let link = statvfs(point.join("b")).unwrap();
    assert_eq!(before - link.f_bfree, 4); // copy-on-write metadata, no new inode
    assert_eq!((link.f_files, link.f_ffree), (start.f_files, start.f_ffree));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(point.join("c"))
        .unwrap();
    let create = statvfs(&point).unwrap();
    assert_eq!(link.f_bfree - create.f_bfree, 6);
    assert_eq!(create.f_ffree + 1, start.f_ffree);
    fs::remove_file(point.join("c")).unwrap();
    let end = statvfs(&point).unwrap();
    assert_eq!(end.f_ffree, start.f_ffree);
    assert_eq!(end.f_bavail, end.f_bfree);
    assert_eq!(create.f_bfree - end.f_bfree, 5); // last unlink stages metadata, not reclamation
    let dir = unmount(guard);
    let free = committed_free();
    assert_eq!(end.f_bfree, free);
    // Simulate an abandoned partial frame two frames into the committed free
    // suffix. No mount or storage writer is active while preparing the image.
    assert!(free >= 4);
    let frontier = LABEL_AREA_BYTES + (FRAMES - free) * BLOCK;
    let image = fs::OpenOptions::new().write(true).open(&member).unwrap();
    image.write_all_at(b"x", frontier + 2 * BLOCK + 7).unwrap();
    image.sync_all().unwrap();
    drop(image);
    let guard = mount(dir, false, initial.generation.get());
    let ro = statvfs(&point).unwrap();
    assert_eq!((ro.f_blocks, ro.f_bfree, ro.f_bavail), (FRAMES, free, 0));
    assert_eq!((ro.f_files, ro.f_ffree), (end.f_files, end.f_ffree));
    let dir = unmount(guard);
    let guard = mount(dir, true, initial.generation.get());
    let recovered = statvfs(&point).unwrap();
    // Three skipped frames plus the new allocator frame for this takeover.
    assert_eq!(
        (recovered.f_bfree, recovered.f_bavail),
        (free - 4, free - 4)
    );
    let dir = unmount(guard);
    assert_eq!(committed_free(), recovered.f_bfree);
    drop(dir);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn root_stat_and_statfs_verify_only_the_records_they_report() {
    use rustix::fs::statvfs;
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    let mut t = tempfile::tempdir().unwrap();
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let member = t.path().join("member");
    let template = t.path().join("template");
    let mut p = LocalPool::create_new(
        &template,
        ID,
        2 * LABEL_AREA_BYTES + 80 * FRAME_BYTES as u64,
    )
    .unwrap();
    p.create_filesystem(FS).unwrap();
    let payload = b"file-contents-not-needed-by-statfs";
    let g = p.create_file(FS, b"file", payload).unwrap();
    drop(p);
    let mut wrong = Vec::new();
    for rw in [false, true] {
        for root_stat in [false, true] {
            // Catalog + filesystem manifest identify this directory. Only statfs
            // also needs the allocator cursor and the inode table's row count.
            for role in [1u16, 2, 5, 7, 6, 3, 0] {
                let needed = match role {
                    1 | 5 => true,
                    2 | 7 => !root_stat,
                    _ => false,
                };
                fs::copy(&template, &member).unwrap();
                let guard = mount(t, rw, g.generation.get());
                let observe = || {
                    if root_stat {
                        fs::metadata(&point)
                            .map(|m| (m.ino(), m.nlink(), u64::from(m.mode()), m.len(), m.blocks()))
                            .map_err(|e| e.raw_os_error().unwrap())
                    } else {
                        statvfs(&point)
                            .map(|s| (s.f_blocks, s.f_bfree, s.f_bavail, s.f_files, s.f_ffree))
                            .map_err(|e| e.raw_os_error())
                    }
                };
                let good = observe().unwrap();
                if root_stat {
                    assert_eq!(good, (1, 2, if rw { 0o40700 } else { 0o40500 }, 0, 0));
                } else {
                    assert_eq!(good.0, 80);
                    assert_eq!(good.3 - good.4, 2);
                    assert_eq!(good.2, if rw { good.1 } else { 0 });
                }
                let before = fs::read(&member).unwrap();
                let at = before
                    .chunks_exact(FRAME_BYTES)
                    .enumerate()
                    .filter(|(_, b)| {
                        let bytes = &b[HEADER_BYTES..];
                        b.starts_with(b"TIDEFRM\0")
                            && if role == 0 {
                                bytes.starts_with(payload)
                            } else {
                                bytes.starts_with(b"TIDELEAF")
                                    && bytes[10..12] == role.to_le_bytes()
                            }
                    })
                    .map(|(i, _)| i * FRAME_BYTES + HEADER_BYTES)
                    .next_back()
                    .unwrap();
                let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
                let set = |flip| {
                    raw.write_all_at(&[before[at] ^ flip], at as u64).unwrap();
                    raw.sync_all().unwrap();
                };
                set(1);
                let got = observe();
                set(0);
                let retry = observe();
                let expected = if needed { Err(5) } else { Ok(good) };
                let after = if needed && rw { Err(5) } else { Ok(good) };
                if got != expected || retry != after {
                    wrong.push((rw, root_stat, role, got, retry));
                }
                assert!(fs::read(&member).unwrap() == before);
                drop(raw);
                t = unmount(guard);
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "unexpected root observation (writable, root_stat, role, damaged, restored): {wrong:?}"
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_fsync_follows_an_unlinked_descriptor_outside_both_retained_roots() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    const MARK: &[u8] = b"mounted-detached-child";
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"spare", b"replacement").unwrap();
    let stamp = pool.create_file(FS, b"file", MARK).unwrap();
    drop(pool);
    let guard = mount(dir, true, stamp.generation.get());
    let path = point.join("file");
    let pin = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    fs::remove_file(&path).unwrap();
    fs::rename(point.join("spare"), &path).unwrap();
    assert_eq!(pin.metadata().unwrap().nlink(), 0);
    pin.sync_data().unwrap();
    let root = fs::File::open(&point).unwrap();
    let before = fs::read(&member).unwrap();
    let positions: Vec<_> = before
        .chunks_exact(FRAME_BYTES)
        .enumerate()
        .filter(|(_, b)| b[HEADER_BYTES..].starts_with(MARK))
        .map(|(i, _)| (i * FRAME_BYTES + HEADER_BYTES) as u64)
        .collect();
    assert_eq!(positions.len(), 1);
    let at = positions[0];
    let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
    raw.write_all_at(b"!", at).unwrap();
    raw.sync_all().unwrap();
    // Both retained graphs still recover: the bad frame belongs only to pin.
    root.sync_all().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
    let outcome = pin.sync_all();
    raw.write_all_at(&MARK[..1], at).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(
        outcome
            .expect_err("fsync acknowledged a corrupt detached inode")
            .raw_os_error(),
        Some(5)
    );
    assert_eq!(root.sync_all().unwrap_err().raw_os_error(), Some(5));
    drop((raw, root, pin));
    let _dir = unmount(guard);
    assert!(fs::read(&member).unwrap() == before);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_directory_sync_requires_both_copies_of_the_published_tip() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::{MemberReader, RootCopy};
    let dir = tempfile::tempdir().unwrap();
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let member = dir.path().join("member");
    let mut pool =
        LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 32 * FRAME_BYTES as u64).unwrap();
    let initial = pool.create_filesystem(FS).unwrap();
    drop(pool);
    let guard = mount(dir, true, initial.generation.get());
    let root = fs::File::open(&point).unwrap();
    root.sync_all().unwrap();
    let tip = initial.generation.checked_add(1).unwrap();
    let primary = (1 + tip.get() % 2) * FRAME_BYTES as u64;
    let raw = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&member)
        .unwrap();
    let mut original = [0];
    raw.read_exact_at(&mut original, primary).unwrap();
    raw.write_all_at(&[original[0] ^ 1], primary).unwrap();
    raw.sync_all().unwrap();
    let damaged = fs::read(&member).unwrap();
    assert_eq!(root.sync_all().unwrap_err().raw_os_error(), Some(libc::EIO));
    drop((root, raw));
    let _dir = unmount(guard);
    assert!(damaged == fs::read(&member).unwrap()); // barrier did not repair or publish
    let reader = MemberReader::open(&member, ID).unwrap();
    let recovered = reader.recover_pool(tip.get()).unwrap();
    assert_eq!(recovered.stamp().generation, tip);
    let copies = recovered.root_pairs()[(tip.get() % 2) as usize];
    assert_eq!(
        (copies.primary, copies.backup),
        (RootCopy::Damaged, RootCopy::Valid(tip))
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn directory_cookie_resumes_the_open_stream_after_a_short_buffer_and_rename() {
    use rustix::fs::RawDir;
    use std::{
        io::{Seek, SeekFrom},
        mem::MaybeUninit,
    };
    // One getdents64 record for these sizes. Do not lose records in userspace
    // by reading ahead into another buffer between seeks.
    #[repr(align(8))]
    struct Buffer([MaybeUninit<u8>; 272]);
    let next = |fd: &fs::File, bytes: usize| -> Result<Option<(Vec<u8>, u64)>, rustix::io::Errno> {
        let mut buf = Buffer([MaybeUninit::uninit(); 272]);
        let mut it = RawDir::new(fd, &mut buf.0[..bytes]);
        it.next()
            .transpose()
            .map(|row| row.map(|r| (r.file_name().to_bytes().to_vec(), r.next_entry_cookie())))
    };
    let dir = tempfile::tempdir().unwrap();
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let long = "a".repeat(240);
    let mut pool = LocalPool::create_new(
        &dir.path().join("member"),
        ID,
        2 * LABEL_AREA_BYTES + 80 * 4096,
    )
    .unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, long.as_bytes(), b"A").unwrap();
    let tip = pool.create_file(FS, b"z", b"Z").unwrap();
    drop(pool);
    let g = mount(dir, true, tip.generation.get());
    let mut fd = fs::File::open(&point).unwrap();
    assert_eq!(next(&fd, 32).unwrap().unwrap().0, b".");
    let (dotdot, resume) = next(&fd, 32).unwrap().unwrap();
    assert_eq!(dotdot, b"..");
    fs::rename(point.join("z"), point.join("y")).unwrap();
    assert_eq!(next(&fd, 32), Err(rustix::io::Errno::INVAL));
    assert_eq!(next(&fd, 272).unwrap().unwrap().0, long.as_bytes());
    let (last, end) = next(&fd, 32).unwrap().unwrap();
    assert_eq!(last, b"z");
    assert_eq!(next(&fd, 32).unwrap(), None);
    fd.seek(SeekFrom::Start(end + 1)).unwrap();
    assert_eq!(
        next(&fd, 32),
        Err(rustix::io::Errno::INVAL),
        "an offset past this stream was accepted as EOF"
    );
    fd.seek(SeekFrom::Start(resume)).unwrap();
    assert_eq!(next(&fd, 272).unwrap().unwrap().0, long.as_bytes());
    assert_eq!(next(&fd, 32).unwrap().unwrap().0, b"z");
    drop(fd);
    let names = fs::read_dir(&point)
        .unwrap()
        .map(|r| r.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [std::ffi::OsStr::new(&long), std::ffi::OsStr::new("y")]
    );
    unmount(g);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn fresh_directory_stream_authenticates_names_without_opening_file_data() {
    use std::{ffi::OsString, fs::ReadDir, os::unix::fs::FileExt};
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    let mut t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p =
        LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 80 * FRAME_BYTES as u64).unwrap();
    p.create_filesystem(FS).unwrap();
    let marker = b"directory snapshot: unrelated file payload";
    p.create_file(FS, b"a", marker).unwrap();
    let floor = p.create_file(FS, b"z", b"last").unwrap().generation.get();
    drop(p);
    let names =
        |d: ReadDir| -> io::Result<Vec<OsString>> { d.map(|e| Ok(e?.file_name())).collect() };
    let expected = [OsString::from("a"), OsString::from("z")];
    let mut accepted = Vec::new();
    for (rw, role) in [(false, 6u16), (false, 5), (true, 6), (true, 5)] {
        let guard = mount(t, rw, floor);
        let before = fs::read(&member).unwrap();
        let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
        let pos = |test: &dyn Fn(&[u8]) -> bool| {
            before
                .chunks_exact(FRAME_BYTES)
                .enumerate()
                .filter(|(_, b)| b.starts_with(b"TIDEFRM\0") && test(&b[HEADER_BYTES..]))
                .map(|(i, _)| i * FRAME_BYTES + HEADER_BYTES)
                .next_back()
                .unwrap()
        };
        let set = |at: usize, flip: u8| {
            raw.write_all_at(&[before[at] ^ flip], at as u64).unwrap();
            raw.sync_all().unwrap();
        };
        let leaf =
            |role: u16| pos(&|b| b.starts_with(b"TIDELEAF") && b[10..12] == role.to_le_bytes());
        for unrelated in [pos(&|b| b.starts_with(marker)), leaf(7)] {
            set(unrelated, 1);
            assert_eq!(names(fs::read_dir(&point).unwrap()).unwrap(), expected);
            set(unrelated, 0);
        }
        let held = fs::read_dir(&point).unwrap();
        let at = leaf(role);
        set(at, 1);
        // OPENDIR already captured this stream; the next OPENDIR must not reuse it.
        assert_eq!(names(held).unwrap(), expected);
        let result = fs::read_dir(&point).and_then(&names);
        set(at, 0);
        if result.is_ok() {
            accepted.push((rw, role));
        } else {
            assert_eq!(result.unwrap_err().raw_os_error(), Some(5));
            let retry = fs::read_dir(&point).and_then(&names);
            if rw {
                assert_eq!(retry.unwrap_err().raw_os_error(), Some(5));
            } else {
                assert_eq!(retry.unwrap(), expected);
            }
        }
        assert!(fs::read(&member).unwrap() == before);
        drop(raw);
        t = unmount(guard);
    }
    assert!(
        accepted.is_empty(),
        "fresh listing accepted damaged (writable, table role): {accepted:?}"
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn lookup_distinguishes_absence_from_unreadable_directory_and_inode_tables() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    let mut t = tempfile::tempdir().unwrap();
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let member = t.path().join("member");
    let mut p =
        LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 80 * FRAME_BYTES as u64).unwrap();
    p.create_filesystem(FS).unwrap();
    let birth = p
        .create_file(FS, b"present", b"value")
        .unwrap()
        .generation
        .get();
    drop(p);
    let mut wrong = Vec::new();
    for rw in [false, true] {
        for (role, name, want) in [
            (5u16, "absent", Err(libc::EIO)),
            (5, "present", Err(libc::EIO)),
            (6, "absent", Err(libc::EIO)),
            (6, "present", Err(libc::EIO)),
            (7, "present", Err(libc::EIO)),
            (7, "absent", Err(libc::ENOENT)),
            (0, "present", Ok((birth, 5, 1))),
        ] {
            let guard = mount(t, rw, birth);
            let before = fs::read(&member).unwrap();
            let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
            let at = before
                .chunks_exact(FRAME_BYTES)
                .enumerate()
                .filter(|(_, b)| {
                    b.starts_with(b"TIDEFRM\0")
                        && if role == 0 {
                            b[HEADER_BYTES..].starts_with(b"value")
                        } else {
                            b[HEADER_BYTES..].starts_with(b"TIDELEAF")
                                && b[HEADER_BYTES + 10..HEADER_BYTES + 12] == role.to_le_bytes()
                        }
                })
                .map(|(i, _)| i * FRAME_BYTES + HEADER_BYTES)
                .next_back()
                .unwrap();
            let set = |flip| {
                raw.write_all_at(&[before[at] ^ flip], at as u64).unwrap();
                raw.sync_all().unwrap();
            };
            set(1);
            // Never looked up on this mount, so a cached dentry cannot answer.
            let got = fs::metadata(point.join(name))
                .map(|m| (m.ino(), m.len(), m.nlink()))
                .map_err(|e| e.raw_os_error().unwrap());
            set(0);
            if got != want {
                wrong.push((rw, role, name, got));
            } else if want == Err(libc::EIO) && rw {
                assert_eq!(
                    fs::metadata(point.join("after-fault"))
                        .unwrap_err()
                        .raw_os_error(),
                    Some(5)
                );
            } else {
                assert_eq!(fs::metadata(point.join("present")).unwrap().ino(), birth);
                assert_eq!(
                    fs::metadata(point.join("after-fault"))
                        .unwrap_err()
                        .raw_os_error(),
                    Some(2)
                );
            }
            assert!(fs::read(&member).unwrap() == before);
            drop(raw);
            t = unmount(guard);
        }
    }
    assert!(
        wrong.is_empty(),
        "lookup replies with damage (writable, role, name, reply): {wrong:?}"
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn descriptor_stat_reads_and_seeks_require_verified_metadata_even_after_the_last_unlink() {
    use std::{
        io::Write,
        os::unix::fs::{FileExt, OpenOptionsExt},
    };
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    #[derive(Debug, Clone, Copy)]
    enum Op {
        Stat,
        Read,
        Eof,
        SeekData,
        SeekHole,
    }
    let mut t = tempfile::tempdir().unwrap();
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let member = t.path().join("member");
    let template = t.path().join("template");
    let marker = b"payload not needed by descriptor stat";
    let mut pool = LocalPool::create_new(
        &template,
        ID,
        2 * LABEL_AREA_BYTES + 96 * FRAME_BYTES as u64,
    )
    .unwrap();
    pool.create_filesystem(FS).unwrap();
    let birth = pool.create_file(FS, b"a", marker).unwrap().generation.get();
    drop(pool);
    let mut wrong = Vec::new();
    for (rw, detached) in [(false, false), (true, false), (true, true)] {
        for (role, op) in [
            (5u16, Op::Stat),
            (6, Op::Stat),
            (7, Op::Stat),
            (0, Op::Stat),
            (7, Op::Read),
            (7, Op::Eof),
            (0, Op::Read),
            (0, Op::Eof),
            (7, Op::SeekData),
            (7, Op::SeekHole),
            (0, Op::SeekHole),
        ] {
            fs::copy(&template, &member).unwrap();
            let guard = mount(t, rw, birth);
            let path = point.join("a");
            let fd = fs::File::open(&path).unwrap();
            if detached {
                fs::remove_file(&path).unwrap();
                let mut new = fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&path)
                    .unwrap();
                new.write_all(b"another inode").unwrap();
                assert_ne!(new.metadata().unwrap().ino(), birth);
            }
            let observe = || -> Result<(), i32> {
                match op {
                    Op::Stat => {
                        let m = fd.metadata().map_err(|e| e.raw_os_error().unwrap())?;
                        assert_eq!(
                            (m.ino(), m.len(), m.nlink()),
                            (birth, marker.len() as u64, u64::from(!detached))
                        );
                    }
                    Op::SeekData | Op::SeekHole => {
                        use rustix::fs::{seek, SeekFrom};
                        let (origin, want) = if matches!(op, Op::SeekData) {
                            (SeekFrom::Data(1), 1)
                        } else {
                            (SeekFrom::Hole(1), marker.len() as u64)
                        };
                        assert_eq!(seek(&fd, origin).map_err(|e| e.raw_os_error())?, want);
                    }
                    Op::Read | Op::Eof => {
                        let mut buf = [0xd3; 4];
                        let eof = matches!(op, Op::Eof);
                        let offset = if eof { marker.len() as u64 } else { 1 };
                        match fd.read_at(&mut buf, offset) {
                            Ok(n) => {
                                assert_eq!(n, if eof { 0 } else { 4 });
                                if !eof {
                                    assert_eq!(&buf, &marker[1..5]);
                                }
                            }
                            Err(e) => {
                                assert_eq!(buf, [0xd3; 4]);
                                return Err(e.raw_os_error().unwrap());
                            }
                        }
                    }
                };
                Ok(())
            };
            assert_eq!(observe(), Ok(()));
            let before = fs::read(&member).unwrap();
            let at = before
                .chunks_exact(FRAME_BYTES)
                .enumerate()
                .filter(|(_, b)| {
                    let payload = &b[HEADER_BYTES..];
                    b.starts_with(b"TIDEFRM\0")
                        && if role == 0 {
                            payload.starts_with(marker)
                        } else {
                            payload.starts_with(b"TIDELEAF")
                                && payload[10..12] == role.to_le_bytes()
                        }
                })
                .map(|(i, _)| i * FRAME_BYTES + HEADER_BYTES)
                .next_back()
                .unwrap();
            let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
            let set = |flip: u8| {
                raw.write_all_at(&[before[at] ^ flip], at as u64).unwrap();
                raw.sync_all().unwrap();
            };
            set(1);
            let observed = observe();
            set(0);
            let retry = observe();
            let needs_damaged = role != 0 || matches!(op, Op::Read);
            let expected = if needs_damaged {
                Err(libc::EIO)
            } else {
                Ok(())
            };
            let after_repair = if rw { expected } else { Ok(()) };
            if observed != expected || retry != after_repair {
                wrong.push((rw, detached, role, op, observed, retry));
            }
            drop((raw, fd));
            t = unmount(guard);
            assert!(fs::read(&member).unwrap() == before);
        }
    }
    assert!(
        wrong.is_empty(),
        "descriptor (writable, unlinked, role, operation, damaged, retry): {wrong:?}"
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn namespace_edits_require_a_verified_pool_before_the_first_append() {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::MemberReader;
    let mut t = tempfile::tempdir().unwrap();
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let member = t.path().join("member");
    let template = t.path().join("template");
    let other = DatasetId([6; 16]);
    let marker = b"other dataset bytes carried into the successor";
    let mut pool = LocalPool::create_new(
        &template,
        ID,
        2 * LABEL_AREA_BYTES + 96 * FRAME_BYTES as u64,
    )
    .unwrap();
    pool.create_volume(other, 4096).unwrap();
    pool.write_volume(other, 0, marker).unwrap();
    pool.create_filesystem(FS).unwrap();
    let created = pool
        .create_file(FS, b"a", b"original")
        .unwrap()
        .generation
        .get();
    drop(pool);
    let mut wrong = Vec::new();
    for (op, fault) in [
        ("create", "inode"),
        ("unlink", "volume"),
        ("rename", "prior-primary"),
        ("link", "volume"),
        ("write", "prior-primary"),
        ("rename", "prior-backup"),
    ] {
        fs::copy(&template, &member).unwrap();
        let guard = mount(t, true, created);
        let a = point.join("a");
        let b = point.join("b");
        let fd = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&a)
            .unwrap();
        let before = fs::read(&member).unwrap();
        let prior = (1 + created % 2) * FRAME_BYTES as u64;
        let at = match fault {
            "inode" => before
                .windows(12)
                .rposition(|b| b.starts_with(b"TIDELEAF") && b[10..12] == [7, 0])
                .unwrap(),
            "volume" => before
                .windows(marker.len())
                .position(|b| b == marker)
                .unwrap(),
            "prior-primary" => prior as usize,
            _ => before.len() - LABEL_AREA_BYTES as usize + prior as usize,
        };
        let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
        let mut damaged = before.clone();
        damaged[at] ^= 1;
        raw.write_all_at(&damaged[at..=at], at as u64).unwrap();
        raw.sync_all().unwrap();
        let edit = || match op {
            "create" => fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&b)
                .map(drop),
            "unlink" => fs::remove_file(&a),
            "rename" => fs::rename(&a, &b),
            "link" => fs::hard_link(&a, &b),
            _ => fd.write_at(b"x", 1).map(|n| assert_eq!(n, 1)),
        };
        let observed = edit().map_err(|e| e.raw_os_error().unwrap());
        if fault == "prior-backup" {
            assert_eq!(observed, Ok(()));
            drop((raw, fd));
            t = unmount(guard);
            let reader = MemberReader::open(&member, ID).unwrap();
            let view = reader.recover_pool(created + 2).unwrap();
            assert_eq!(view.stamp().generation.get(), created + 2);
            assert_eq!(view.read_named_file(FS, b"b").unwrap(), b"original");
            assert_eq!(view.read_volume(other, 0, marker.len()).unwrap(), marker);
        } else {
            let untouched = fs::read(&member).unwrap() == damaged;
            raw.write_all_at(&before[at..=at], at as u64).unwrap();
            raw.sync_all().unwrap();
            let retry = edit().map_err(|e| e.raw_os_error().unwrap());
            drop((raw, fd));
            t = unmount(guard);
            if observed != Err(libc::EIO)
                || !untouched
                || retry != Err(libc::EIO)
                || fs::read(&member).unwrap() != before
            {
                wrong.push((op, fault, observed, untouched, retry));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "namespace edit (op, fault, reply, unchanged, retry): {wrong:?}"
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_exchange_publishes_both_names_without_retargeting_open_descriptors() {
    use rustix::fs::{renameat_with, RenameFlags as F};
    use rustix::io::Errno;
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 28 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"a", b"A").unwrap();
    let floor = pool.create_file(FS, b"b", b"B").unwrap().generation.get();
    drop(pool);
    let guard = mount(dir, true, floor);
    let root = fs::File::open(&point).unwrap();
    let a = fs::File::open(point.join("a")).unwrap();
    let b = fs::File::open(point.join("b")).unwrap();
    let (a_ino, b_ino) = (a.metadata().unwrap().ino(), b.metadata().unwrap().ino());
    fs::hard_link(point.join("a"), point.join("alias")).unwrap();
    let exchange = |x: &str, y: &str| renameat_with(&root, x, &root, y, F::EXCHANGE);
    let before = fs::read(&member).unwrap();
    assert_eq!(exchange("a", "missing"), Err(Errno::NOENT));
    assert_eq!(
        renameat_with(&root, "a", &root, "b", F::NOREPLACE),
        Err(Errno::EXIST)
    );
    assert!(fs::read(&member).unwrap() == before);
    exchange("a", "b").unwrap();
    assert_eq!(fs::metadata(point.join("a")).unwrap().ino(), b_ino);
    assert_eq!(fs::metadata(point.join("b")).unwrap().ino(), a_ino);
    let mut buf = [0; 1];
    a.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"A");
    b.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"B");
    let swapped = fs::read(&member).unwrap();
    exchange("b", "alias").unwrap(); // same inode, no space needed
    assert_eq!(exchange("a", "b"), Err(Errno::NOSPC)); // no slots for another publication
    assert!(fs::read(&member).unwrap() == swapped);
    root.sync_all().unwrap();
    drop((a, b, root));
    let dir = unmount(guard);
    let guard = mount(dir, false, floor + 3);
    for (name, ino, nlink, byte) in [
        ("a", b_ino, 1, b'B'),
        ("b", a_ino, 2, b'A'),
        ("alias", a_ino, 2, b'A'),
    ] {
        let p = point.join(name);
        let attr = fs::metadata(&p).unwrap();
        assert_eq!((attr.ino(), attr.nlink()), (ino, nlink));
        assert_eq!(fs::read(p).unwrap(), [byte]);
    }
    assert!(!point.join("missing").exists());
    drop(unmount(guard));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mount_selects_requested_filesystem_before_descriptor_repair() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::MemberReader;
    let mut dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let size = 2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64;
    let mut pool = LocalPool::create_new(&member, ID, size).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"marker", b"selected filesystem")
        .unwrap();
    let other = DatasetId([9; 16]);
    pool.create_filesystem(other).unwrap();
    pool.create_file(other, b"marker", b"different filesystem")
        .unwrap();
    let tip = pool.create_volume(DatasetId([5; 16]), 8192).unwrap();
    drop(pool);
    let inspect = || {
        let out = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args([
                "pool",
                "status",
                &"07".repeat(16),
                "--canonical-member",
                &"08".repeat(16),
                "--json",
                "--devices",
            ])
            .arg(&member)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let old = inspect();
    let floor = tip.generation.get();
    drop(LocalPool::import(&member, ID, floor).unwrap());
    let selected = floor + 1;
    // Lose only the backup descriptor of the selected generation. Compare the
    // entire small file, not just its selected stamp: repair preserves a stamp.
    let slot = (1 + selected % 2) * FRAME_BYTES as u64;
    let backup = size - LABEL_AREA_BYTES + slot;
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&member)
        .unwrap();
    let mut original = [0; FRAME_BYTES];
    f.read_exact_at(&mut original, slot).unwrap();
    assert_ne!(original, [0; FRAME_BYTES]);
    f.write_all_at(&[0; FRAME_BYTES], backup).unwrap();
    f.sync_all().unwrap();
    drop(f);
    let image = fs::read(&member).unwrap();
    let current = inspect();
    assert_eq!(current["generation"], selected);
    assert_eq!(current["root_copies_match"], false);
    let old = old["root_digest"].as_str().unwrap();
    let current = current["root_digest"].as_str().unwrap();
    assert_ne!(current, old);
    for (id, digest, reason) in [
        (other, old, "RootDigestMismatch"),
        (DatasetId([6; 16]), current, "FilesystemNotFound"),
        (DatasetId([5; 16]), current, "dataset is a volume"),
    ] {
        for edit in [false, true] {
            let cmd = mount_command(dir.path(), edit, floor, id, Some(digest));
            dir = expect_refused_mount(dir, cmd, Some(reason));
            assert!(
                fs::read(&member).unwrap() == image,
                "refused mount changed the member: {reason}, edit={edit}"
            );
        }
    }
    let view = mount_dataset(dir, false, floor, other, Some(current));
    assert!(
        MemberReader::open(&member, ID).is_ok(),
        "read-only mount must share the reader lock"
    );
    assert_eq!(
        fs::read(point.join("marker")).unwrap(),
        b"different filesystem"
    );
    let dir = unmount(view);
    assert!(
        fs::read(&member).unwrap() == image,
        "read-only mount repaired the descriptor"
    );
    let writer = mount_dataset(dir, true, floor, other, Some(current));
    assert!(matches!(
        MemberReader::open(&member, ID),
        Err(tidefs_local_member::Error::MemberBusy)
    ));
    assert_eq!(
        fs::read(point.join("marker")).unwrap(),
        b"different filesystem"
    );
    let dir = unmount(writer);
    let path = dir.path().join("member");
    let reopened = MemberReader::open(&path, ID).unwrap();
    assert_eq!(
        reopened.recover_pool(0).unwrap().stamp().generation.get(),
        selected + 1
    );
    let mut repaired = [0; FRAME_BYTES];
    fs::File::open(path)
        .unwrap()
        .read_exact_at(&mut repaired, backup)
        .unwrap();
    assert_eq!(repaired, original);
}

fn expect_refused_mount(
    dir: tempfile::TempDir,
    mut cmd: Command,
    reason: Option<&str>,
) -> tempfile::TempDir {
    let point = dir.path().join("mounted");
    let dev = fs::metadata(&point).unwrap().dev();
    use std::{io::Read, process::Stdio};
    let child = cmd.stderr(Stdio::piped()).spawn().unwrap();
    let mut rejected = MountGuard {
        child,
        dir: Some(dir),
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert_eq!(
            fs::metadata(&point).unwrap().dev(),
            dev,
            "refused mount exposed a namespace"
        );
        if let Some(exit) = rejected.child.try_wait().unwrap() {
            assert!(!exit.success());
            break;
        }
        assert!(Instant::now() < deadline, "mount did not refuse admission");
        thread::sleep(Duration::from_millis(25));
    }
    if let Some(reason) = reason {
        let mut err = String::new();
        rejected
            .child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        assert!(err.contains(reason), "expected {reason}: {err}");
    }
    // The failed helper exited without mounting, so no unmount is needed.
    rejected.dir.take().unwrap()
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn neither_mount_exposes_a_published_successor_with_corrupt_file_data() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::FrameError;
    use tidefs_local_member::{Error, MemberReader};
    const IMAGE: &[u8] = include_bytes!(
        "../../../crates/tidefs-local-member/tests/fixtures/refused-filesystem-takeover.img.zst"
    );
    let bytes = zstd::bulk::decompress(IMAGE, 2 * LABEL_AREA_BYTES as usize + 48 * 4096).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    fs::write(&member, &bytes).unwrap();
    let reader = MemberReader::open(&member, ID).unwrap();
    let published = reader.recover_root(4).unwrap().stamp;
    assert_eq!(published.generation.get(), 4);
    assert!(matches!(
        reader.recover_pool(4),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    drop(reader);
    let mut dir = dir;
    for edit in [false, true] {
        let cmd = mount_command(dir.path(), edit, 4, FS, None);
        dir = expect_refused_mount(dir, cmd, None);
        assert!(
            fs::read(&member).unwrap() == bytes,
            "refusal changed the captured image"
        );
    }
    // Change only the byte flipped by the capture hook. The two labels and
    // both retained graphs are otherwise identical; no new root is needed.
    let marker = b"!inal-check-file-payload";
    let mut hits = bytes
        .windows(marker.len())
        .enumerate()
        .filter(|(_, b)| *b == marker);
    let off = hits.next().unwrap().0;
    assert!(hits.next().is_none());
    let file = fs::OpenOptions::new().write(true).open(&member).unwrap();
    file.write_all_at(b"f", off as u64).unwrap();
    file.sync_all().unwrap();
    drop(file);
    let reader = MemberReader::open(&member, ID).unwrap();
    assert_eq!(reader.recover_pool(4).unwrap().stamp(), published);
    drop(reader);
    let reader = mount(dir, false, 4);
    assert_eq!(
        fs::read(point.join("retained")).unwrap(),
        b"final-check-file-payload"
    );
    let dir = unmount(reader);
    let writer = mount(dir, true, 4);
    assert_eq!(
        fs::read(point.join("retained")).unwrap(),
        b"final-check-file-payload"
    );
    let _dir = unmount(writer);
    assert_eq!(
        MemberReader::open(&member, ID)
            .unwrap()
            .recover_pool(5)
            .unwrap()
            .stamp()
            .generation
            .get(),
        5
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mount_live_filesystem_read_only_beside_retirement() {
    let dir = tempfile::tempdir().unwrap();
    let image = zstd::bulk::decompress(
        include_bytes!(
            "../../../crates/tidefs-local-member/tests/fixtures/live-fs-with-retirement.img.zst"
        ),
        2293760,
    )
    .unwrap();
    let digest = "aba421cba1a65997460466864e0586c2a57191d6e9ceb08d6e1640429ccbea6e";
    fs::write(dir.path().join("member"), &image).unwrap();
    fs::create_dir(dir.path().join("mounted")).unwrap();
    let guard = mount_dataset(dir, false, 7, FS, Some(digest));
    let point = guard.dir.as_ref().unwrap().path().join("mounted");
    assert_eq!(
        fs::read(point.join("survivor")).unwrap(),
        b"bytes from the live filesystem\n"
    );
    assert_eq!(
        fs::read(point.join("retired-only")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        fs::write(point.join("survivor"), b"edit")
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EROFS)
    );
    let mut dir = unmount(guard);
    assert!(fs::read(dir.path().join("member")).unwrap() == image);
    for (edit, id, digest, reason) in [
        (false, DatasetId([6; 16]), digest, "has a retirement record"),
        (true, FS, digest, "has a retirement record"),
        (
            false,
            FS,
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "RootDigestMismatch",
        ),
    ] {
        let cmd = mount_command(dir.path(), edit, 7, id, Some(digest));
        dir = expect_refused_mount(dir, cmd, Some(reason));
        assert!(fs::read(dir.path().join("member")).unwrap() == image);
    }
}

#[test]
#[ignore = "requires isolated Linux /dev/fuse, fusermount and local TMPDIR"]
fn full_mount_reuses_slots_while_an_unlinked_file_stays_open() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_member::MemberReader;
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    const B: u64 = 4096;
    // Bootstrap 3, filesystem 5, two file creates 12, five overwrites 25,
    // and mounted unlink 5. No append space remains for the first new write.
    let size = 2 * LABEL_AREA_BYTES + 50 * B;
    let mut pool = LocalPool::create_reclaimable(&member, ID, size).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"old", b"must survive").unwrap();
    pool.create_file(FS, b"current", &[0; 32]).unwrap();
    for i in 1..=5 {
        pool.set_file_contents(FS, b"current", &[i; 32]).unwrap();
    }
    let view = pool.view().unwrap();
    assert_eq!(view.remaining_append_bytes(), 5 * B);
    let floor = view.stamp().generation.get();
    drop(pool);
    let guard = mount(t, true, floor);
    let old = fs::File::open(point.join("old")).unwrap();
    let live = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(point.join("current"))
        .unwrap();
    let ino = old.metadata().unwrap().ino();
    fs::remove_file(point.join("old")).unwrap();
    assert_eq!(old.metadata().unwrap().nlink(), 0);
    let capacity = || rustix::fs::statvfs(&point).unwrap();
    assert_eq!(capacity().f_bavail, 0);
    let mut saw_grant = false;
    let mut previous = 5;
    let mut refused = 0;
    let mut prior = [0; 32];
    for i in 6..=85u8 {
        let until = Instant::now() + Duration::from_secs(8);
        let mut full = false;
        loop {
            match live.write_at(&[i; 32], 0) {
                Ok(32) => break,
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => {
                    full = true;
                    live.read_exact_at(&mut prior, 0).unwrap();
                    assert_eq!(prior, [previous; 32]);
                    assert!(Instant::now() < until, "no reclaim on live mount");
                    thread::sleep(Duration::from_millis(5));
                }
                other => panic!("unexpected mounted write: {other:?}"),
            }
        }
        if i == 6 {
            assert!(
                full,
                "first write succeeded without encountering the full arena"
            );
        }
        refused += usize::from(full);
        live.sync_all().unwrap();
        live.read_exact_at(&mut prior, 0).unwrap();
        assert_eq!(prior, [i; 32]);
        previous = i;
        let stat = capacity();
        assert_eq!(stat.f_bavail, stat.f_bfree);
        assert!(stat.f_bfree <= stat.f_blocks && stat.f_blocks == 50);
        saw_grant |= stat.f_bavail > 0;
        let mut detached = [0; 12];
        old.read_exact_at(&mut detached, 0).unwrap();
        assert_eq!(&detached, b"must survive");
        old.sync_all().unwrap();
    }
    assert!(refused > 1 && saw_grant);
    assert_eq!(old.metadata().unwrap().ino(), ino);
    assert_eq!(fs::metadata(&member).unwrap().len(), size);
    drop(old);
    drop(live);
    let _dir = unmount(guard);
    let r = MemberReader::open(&member, ID).unwrap();
    let view = r.recover_pool(floor + 82).unwrap();
    assert_eq!(
        view.stamp().generation.get(),
        floor + 82,
        "one takeover, unlink and eighty successful writes"
    );
    assert_eq!(view.remaining_append_bytes(), 0);
    assert_eq!(view.read_named_file(FS, b"current").unwrap(), [85; 32]);
    assert!(matches!(
        view.read_named_file(FS, b"old"),
        Err(tidefs_local_member::Error::NameNotFound)
    ));
    eprintln!("same FUSE file descriptors: 80 writes, {refused} ENOSPC episodes followed by success; detached inode {ino} preserved");
}

#[path = "canonical_mount/filesystem_snapshot.rs"]
mod filesystem_snapshot;
