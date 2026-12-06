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
fn mount_command(point: &Path, member: &Path, edit: bool, floor: u64) -> Command {
    let mut command = canonical_mount_command(point, floor);
    command
        .arg(if edit {
            "--canonical-edit"
        } else {
            "--read-only"
        })
        .arg("--devices")
        .arg(member);
    command
}
fn canonical_mount_command(point: &Path, floor: u64) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    command
        .args(["pool", "mount", &"07".repeat(16)])
        .arg(point)
        .args([
            "--canonical-member",
            &"08".repeat(16),
            "--filesystem",
            &"04".repeat(16),
            "--minimum-generation",
            &floor.to_string(),
        ]);
    command
}
fn start_mount(
    dir: tempfile::TempDir,
    edit: bool,
    floor: u64,
    stderr: std::process::Stdio,
) -> MountGuard {
    let point = dir.path().join("mounted");
    let member = dir.path().join("member");
    let child = mount_command(&point, &member, edit, floor)
        .stderr(stderr)
        .spawn()
        .unwrap();
    MountGuard {
        child,
        dir: Some(dir),
    }
}
fn mount(dir: tempfile::TempDir, edit: bool, floor: u64) -> MountGuard {
    let point = dir.path().join("mounted");
    let before_mount_dev = fs::metadata(&point).unwrap().dev();
    let mut guard = start_mount(dir, edit, floor, std::process::Stdio::inherit());
    let wait = Instant::now() + Duration::from_secs(10);
    while fs::metadata(&point).unwrap().dev() == before_mount_dev {
        assert!(
            guard.child.try_wait().unwrap().is_none(),
            "mount exited before lookup"
        );
        assert!(Instant::now() < wait, "mount readiness timeout");
        thread::sleep(Duration::from_millis(25));
    }
    guard
}
// Use the kernel's mount flags, not the daemon's own permission checks.
fn kernel_mount_mode(point: &Path) -> &'static str {
    let dev = fs::metadata(point).unwrap().dev();
    let id = format!("{}:{}", rustix::fs::major(dev), rustix::fs::minor(dev));
    let info = fs::read_to_string("/proc/self/mountinfo").unwrap();
    let mut modes = info.lines().filter_map(|line| {
        let (fields, fs) = line.split_once(" - ")?;
        let mut f = fields.split_ascii_whitespace();
        if f.nth(2)? != id || fs.split_ascii_whitespace().nth(1)? != "tidefs" {
            return None;
        }
        f.nth(2)?.split(',').find_map(|opt| match opt {
            "ro" => Some("ro"),
            "rw" => Some("rw"),
            _ => None,
        })
    });
    let mode = modes
        .next()
        .expect("missing kernel mount mode for this TideFS filesystem");
    assert!(modes.next().is_none());
    mode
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
fn mounted_replace_survives_killed_writer_and_fresh_writable_takeover() {
    use std::os::unix::{fs::FileExt, process::ExitStatusExt};
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"old", b"before").unwrap();
    let initial = p.create_file(FS, b"tmp", b"B0").unwrap();
    drop(p);
    let mut guard = mount(dir, true, initial.generation.get());
    assert_eq!(kernel_mount_mode(&point), "rw");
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
    assert_eq!(a.metadata().unwrap().len(), 6);
    assert_eq!(b.metadata().unwrap().len(), 2);
    assert_eq!(b.metadata().unwrap().nlink(), 1);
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
    let surviving_inode = b.metadata().unwrap().ino();
    // Kill the actual foreground owner with both descriptors open. No RELEASE,
    // orderly unmount, or close-time write is allowed to make the rename durable.
    guard.child.kill().unwrap();
    assert_eq!(guard.child.wait().unwrap().signal(), Some(9));
    for err in [
        a.read_at(&mut old, 0).unwrap_err(),
        b.write_at(b"X", 0).unwrap_err(),
    ] {
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::NotConnected | io::ErrorKind::ConnectionAborted
            ) || err.raw_os_error() == Some(5),
            "unexpected dead-mount I/O: {err}"
        );
    }
    drop(a);
    drop(b);
    assert!(guard.shutdown(&point));
    let dir = guard.dir.take().unwrap();
    let committed = initial.generation.get() + 3; // takeover, write, rename
    let guard = mount(dir, true, committed);
    let recovered = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(point.join("old"))
        .unwrap();
    assert_eq!(recovered.metadata().unwrap().ino(), surviving_inode);
    assert_eq!(fs::read(point.join("old")).unwrap(), b"B1");
    assert!(!point.join("tmp").try_exists().unwrap());
    recovered.write_all_at(b"2", 1).unwrap();
    recovered.sync_all().unwrap();
    drop(recovered);
    let dir = unmount(guard);
    let stamp = tidefs_local_member::MemberReader::open(&member, ID)
        .unwrap()
        .recover_root(committed + 2)
        .unwrap()
        .stamp;
    let guard = mount(dir, false, stamp.generation.get());
    assert_eq!(fs::read(point.join("old")).unwrap(), b"B2");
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
fn mounted_corruption_returns_eio_and_fences_writable_barriers() {
    use std::os::unix::fs::FileExt;
    check_corrupt_file_operation(|f, off| {
        // The middle frame is bad. Its neighbors still verify independently.
        let mut b = [0; 1];
        f.read_exact_at(&mut b, off - 1).unwrap();
        assert_eq!(&b, b"1");
        f.read_exact_at(&mut b, 2 * off).unwrap();
        assert_eq!(&b, b"T");
        // Returning just the good prefix would hide the overlapping frame error.
        f.read_at(&mut [0; 2], off - 1).map(|_| ())
    });
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_fdatasync_detects_damage_before_any_read() {
    check_corrupt_file_operation(|f, _| f.sync_data());
}

fn close_checked(file: fs::File) -> rustix::io::Result<()> {
    use std::os::fd::IntoRawFd;
    // SAFETY: transfer ownership exactly once. Never retry even after EIO.
    unsafe { rustix::io::try_close(file.into_raw_fd()) }
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_fsync_follows_an_unlinked_descriptor_outside_both_retained_roots() {
    check_detached_barrier(false);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn closing_a_duplicate_first_detects_damage_to_the_unlinked_inode() {
    check_detached_barrier(true);
}

fn check_detached_barrier(close_duplicate: bool) {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    const MARK: &[u8] = b"mounted-detached-child";
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    let mut data = vec![42; MAX_PAYLOAD];
    data.extend_from_slice(MARK);
    pool.create_file(FS, b"spare", b"replacement").unwrap();
    let stamp = pool.create_file(FS, b"file", &data).unwrap();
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
    close_checked(pin.try_clone().unwrap()).unwrap();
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
    let replacement = fs::File::open(&path).unwrap();
    replacement.sync_all().unwrap(); // same pathname, different open inode
    let outcome = if close_duplicate {
        close_checked(pin.try_clone().unwrap()).map_err(io::Error::from)
    } else {
        pin.sync_all()
    };
    raw.write_all_at(&MARK[..1], at).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(
        outcome
            .expect_err("file barrier acknowledged a corrupt detached inode")
            .raw_os_error(),
        Some(5)
    );
    assert_eq!(pin.sync_all().unwrap_err().raw_os_error(), Some(5));
    assert_eq!(close_checked(pin), Err(rustix::io::Errno::IO));
    assert_eq!(replacement.sync_all().unwrap_err().raw_os_error(), Some(5));
    assert_eq!(root.sync_all().unwrap_err().raw_os_error(), Some(5));
    drop((raw, root, replacement));
    let _dir = unmount(guard);
    assert!(fs::read(&member).unwrap() == before);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_full_overwrite_does_not_hide_a_bad_source_frame() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::MAX_PAYLOAD;
    check_corrupt_file_operation(|f, off| {
        // Every replacement byte is supplied; none comes from the old frame.
        // Nevertheless preflight must refuse the corrupt source before appending.
        f.write_at(&[0x76; MAX_PAYLOAD], off).map(|_| ())
    });
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_punch_refuses_to_drop_a_corrupt_chunk() {
    use rustix::fs::{fallocate, FallocateFlags as F};
    check_corrupt_file_operation(|f, off| {
        // The first chunk needs new bytes, then preflight reaches the corrupt second chunk.
        fallocate(f, F::PUNCH_HOLE | F::KEEP_SIZE, off - 1, 4096).map_err(Into::into)
    });
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_shrink_checks_discarded_tail_before_writing_a_direct_root() {
    check_corrupt_file_operation(|f, _| f.set_len(1));
}

fn check_corrupt_file_operation(op: impl FnOnce(&fs::File, u64) -> io::Result<()>) {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    const DATA: &[u8] = b"private-test-corruption-marker";
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 24 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    let mut contents = vec![0x31; MAX_PAYLOAD];
    contents.extend_from_slice(DATA);
    contents.resize(2 * MAX_PAYLOAD, 0x4c);
    contents.extend_from_slice(b"Tail");
    let baseline = p.create_file(FS, b"old", &contents).unwrap();
    drop(p);
    let guard = mount(dir, true, baseline.generation.get());
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(point.join("old"))
        .unwrap();
    close_checked(f.try_clone().unwrap()).unwrap(); // healthy FLUSH is not final retirement
    let mut b = [0; 1];
    f.read_exact_at(&mut b, MAX_PAYLOAD as u64).unwrap();
    assert_eq!(b, [DATA[0]]);
    // Fault injection goes through the *test-owned backing file*, not the mount.
    // Search only this tiny image and require exactly one matching data frame.
    let raw = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&member)
        .unwrap();
    let mut image = [0; FRAME_BYTES];
    let mut locations = Vec::new();
    for i in 0..24 {
        let start = LABEL_AREA_BYTES + i * FRAME_BYTES as u64;
        raw.read_exact_at(&mut image, start).unwrap();
        if &image[..8] == b"TIDEFRM\0"
            && image[10..12] == [1, 0]
            && image[40..48] == 1u64.to_le_bytes()
            && image[HEADER_BYTES..].starts_with(DATA)
        {
            locations.push(start + HEADER_BYTES as u64);
        }
    }
    assert_eq!(locations.len(), 1);
    raw.write_all_at(b"!", locations[0] + 5).unwrap();
    raw.sync_all().unwrap();
    drop(raw);
    let before = fs::read(&member).unwrap();
    // No earlier prepared frame may have reached disk, even outside the published root.
    for err in [
        op(&f, MAX_PAYLOAD as u64).unwrap_err(),
        f.sync_all().unwrap_err(),
        fs::rename(point.join("old"), point.join("new")).unwrap_err(),
    ] {
        assert_eq!(err.raw_os_error(), Some(5), "expected Linux EIO, got {err}");
    }
    assert!(
        fs::read(&member).unwrap() == before,
        "failed operation changed backing bytes"
    );
    // Linux close on a duplicate reports the flush error; the surviving
    // description still reaches the fenced backend, rather than a stale FH.
    assert_eq!(
        close_checked(f.try_clone().unwrap()),
        Err(rustix::io::Errno::IO)
    );
    assert_eq!(f.sync_all().unwrap_err().raw_os_error(), Some(5));
    assert_eq!(close_checked(f), Err(rustix::io::Errno::IO));
    assert!(
        fs::read(&member).unwrap() == before,
        "close changed the fenced member"
    );
    let dir = unmount(guard);
    let m = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(
        m.recover_root(0).unwrap().stamp.generation.get(),
        baseline.generation.get() + 1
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
fn mounted_recovery_never_splices_a_new_file_into_an_old_root() {
    use tidefs_canonical_frame::{FRAME_BYTES as B, MAX_PAYLOAD as C};
    let mut dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let len = 2 * LABEL_AREA_BYTES + 40 * B as u64;
    let backup = (len - LABEL_AREA_BYTES) as usize;
    let mut pool = LocalPool::create_new(&member, ID, len).unwrap();
    pool.create_filesystem(FS).unwrap();
    let old = b"previous direct frame";
    let prior = pool.create_file(FS, b"cut", old).unwrap();
    let start = backup - pool.view().unwrap().remaining_append_bytes() as usize;
    let before = fs::read(&member).unwrap();
    let new: Vec<u8> = (0..2 * C + 11).map(|i| (1 + i % 239) as u8).collect();
    let tip = pool.set_file_contents(FS, b"cut", &new).unwrap();
    let end = backup - pool.view().unwrap().remaining_append_bytes() as usize;
    drop(pool);
    let complete = fs::read(&member).unwrap();
    assert_eq!(end - start, 8 * B); // three data frames, map, inode table, manifest, catalog, allocator
    let primary = (1 + (tip.generation.get() % 2) as usize) * B;
    // Rewrite only this unmounted test fixture. A read-only reopen must see the
    // exact old or new bytes and the corresponding allocation, never a mixture.
    let check = |dir: tempfile::TempDir, image: &[u8], published: bool| {
        fs::write(&member, image).unwrap();
        let guard = mount(dir, false, prior.generation.get());
        let path = point.join("cut");
        let want: &[u8] = if published { &new } else { old };
        let attr = fs::metadata(&path).unwrap();
        assert_eq!(
            (attr.len(), attr.blocks()),
            (want.len() as u64, if published { 32 } else { 8 })
        );
        assert_eq!(fs::read(path).unwrap(), want);
        unmount(guard)
    };
    for torn in (start..end).step_by(B) {
        let mut image = before.clone();
        image[start..torn + B / 2].copy_from_slice(&complete[start..torn + B / 2]);
        dir = check(dir, &image, false);
    }
    let mut image = before.clone();
    image[start..end].copy_from_slice(&complete[start..end]);
    dir = check(dir, &image, false);
    for (offset, whole, published) in [
        (backup + primary, false, false),
        (backup + primary, true, true),
        (primary, false, true),
        (primary, true, true),
    ] {
        let n = if whole { B } else { B / 2 };
        image[offset..offset + n].copy_from_slice(&complete[offset..offset + n]);
        dir = check(dir, &image, published);
    }
    // A fully written suffix with a bad child is unreachable from the old
    // labels. Publishing just the complete backup label makes the same bad
    // child mandatory, even though the old generation still meets the floor.
    let mut damaged = before;
    damaged[start..end].copy_from_slice(&complete[start..end]);
    damaged[start + B + tidefs_canonical_frame::HEADER_BYTES] ^= 0x80;
    dir = check(dir, &damaged, false);
    let label = backup + primary;
    damaged[label..label + B].copy_from_slice(&complete[label..label + B]);
    fs::write(&member, damaged).unwrap();
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(
        reader.recover_root(prior.generation.get()).unwrap().stamp,
        tip
    );
    assert!(matches!(
        reader.recover_pool(prior.generation.get()),
        Err(tidefs_local_member::Error::Frame(
            tidefs_canonical_frame::FrameError::DigestMismatch
        ))
    ));
    drop(reader);
    expect_refused_mount(dir, false, prior.generation.get(), "DigestMismatch");
}

#[test]
#[ignore = "requires Linux inotify and TMPDIR on an admitted local filesystem"]
fn mount_option_refusals_do_not_open_the_member() {
    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mount");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    drop(pool);
    let initial = fs::read(&member).unwrap();
    let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
    let wd = inotify::add_watch(&fd, &member, WatchFlags::OPEN).unwrap();
    let mut buf = [std::mem::MaybeUninit::uninit(); 512];
    let mut events = inotify::Reader::new(&fd, &mut buf);
    let run = |options: &[&str], paths: usize| {
        let mut cmd = canonical_mount_command(&point, u64::MAX);
        cmd.args(options);
        if paths != 0 {
            cmd.arg("--devices");
            for _ in 0..paths {
                cmd.arg(&member);
            }
        }
        let out = cmd.output().unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        String::from_utf8(out.stderr).unwrap()
    };
    for (flags, count) in [
        (&[][..], 1),
        (&["--canonical-edit", "--read-only"], 1),
        (&["--canonical-edit", "--enable-repair-writeback"], 1),
        (&["--read-only", "--writeback-cache"], 1),
        (&["--canonical-edit"], 0),
        (&["--canonical-edit"], 2),
    ] {
        let reason = run(flags, count);
        assert!(!reason.is_empty());
        assert!(
            matches!(events.next(), Err(rustix::io::Errno::AGAIN)),
            "{flags:?}, paths={count}: opened member on rejection: {reason}"
        );
    }
    #[cfg(feature = "cluster")]
    {
        let reason = run(
            &[
                "--canonical-edit",
                "--cluster-authority-addr",
                "127.0.0.1:1",
            ],
            1,
        );
        assert!(
            reason.contains("canonical mount cannot attach a cluster"),
            "{reason}"
        );
        assert!(matches!(events.next(), Err(rustix::io::Errno::AGAIN)));
    }
    // Same CLI, path and watch. Both admitted modes reach recovery; the
    // external floor then prevents exposure or descriptor repair.
    for flag in ["--read-only", "--canonical-edit"] {
        let reason = run(&[flag], 1);
        assert!(reason.contains("RootBelowFloor"), "{reason}");
        let e = events.next().unwrap();
        assert_eq!(e.wd(), wd);
        assert!(e.events().contains(ReadFlags::OPEN));
        while events.next().is_ok() {}
    }
    assert!(fs::read(&member).unwrap() == initial);
}

#[test]
#[ignore = "requires Linux inotify and TMPDIR on an admitted local filesystem"]
fn mount_checks_the_directory_before_opening_the_member_as_named() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mount");
    fs::create_dir(&point).unwrap();
    let live = t.path().join("live-link");
    let missing = t.path().join("dangling-link");
    symlink(&member, &live).unwrap();
    symlink(t.path().join("absent"), &missing).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    drop(pool);
    let before = fs::read(&member).unwrap();
    let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
    let wd = inotify::add_watch(&fd, &member, WatchFlags::OPEN).unwrap();
    let mut buf = [std::mem::MaybeUninit::uninit(); 512];
    let mut events = inotify::Reader::new(&fd, &mut buf);
    let refusal = |member: &Path, edit: bool| {
        // Impossible floor: a broken preflight cannot start a live mount.
        let out = mount_command(&point, member, edit, u64::MAX)
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        String::from_utf8(out.stderr).unwrap()
    };
    for edit in [false, true] {
        let link_error = refusal(&live, edit);
        assert!(
            link_error.contains(
                &std::io::Error::from_raw_os_error(rustix::io::Errno::LOOP.raw_os_error())
                    .to_string()
            ),
            "{link_error}"
        );
        assert_eq!(refusal(&missing, edit), link_error);
        assert!(matches!(events.next(), Err(rustix::io::Errno::AGAIN)));
    }
    let inside = point.join("member");
    fs::hard_link(&member, &inside).unwrap();
    for candidate in [&inside, &missing] {
        let msg = refusal(candidate, true);
        assert!(msg.contains("empty directory"), "{msg}");
        assert!(matches!(events.next(), Err(rustix::io::Errno::AGAIN)));
    }
    fs::remove_file(inside).unwrap();
    assert!(refusal(&member, false).contains("RootBelowFloor"));
    assert_eq!(events.next().unwrap().wd(), wd);
    assert!(fs::read(&member).unwrap() == before);
}

fn expect_refused_mount(
    dir: tempfile::TempDir,
    edit: bool,
    floor: u64,
    expected: &str,
) -> tempfile::TempDir {
    let point = dir.path().join("mounted");
    let dev = fs::metadata(&point).unwrap().dev();
    let mut rejected = start_mount(dir, edit, floor, std::process::Stdio::piped());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert_eq!(
            fs::metadata(&point).unwrap().dev(),
            dev,
            "a refused mount became visible"
        );
        if let Some(exit) = rejected.child.try_wait().unwrap() {
            assert!(!exit.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "competing or invalid mount did not refuse promptly"
        );
        thread::sleep(Duration::from_millis(25));
    }
    // The failed helper exited without mounting, so no unmount is needed.
    let mut cause = String::new();
    std::io::Read::read_to_string(&mut rejected.child.stderr.take().unwrap(), &mut cause).unwrap();
    assert!(cause.contains(expected), "expected {expected}: {cause}");
    rejected.dir.take().unwrap()
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn member_alias_excludes_a_writer_until_the_last_mounted_reader_exits() {
    let media = tempfile::tempdir().unwrap();
    let member = media.path().join("source");
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    let floor = pool
        .create_file(FS, b"note", b"alive")
        .unwrap()
        .generation
        .get();
    drop(pool);
    // Every process opens a different hard link to the same file.
    let alias = || {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("mounted")).unwrap();
        fs::hard_link(&member, d.path().join("member")).unwrap();
        d
    };
    let busy = |write| {
        expect_refused_mount(alias(), write, floor, "MemberBusy");
    };
    let before = fs::read(&member).unwrap();
    let first = mount(alias(), false, floor);
    let d = alias();
    let note = d.path().join("mounted/note");
    let last = mount(d, false, floor);
    busy(true);
    drop(unmount(first));
    busy(true);
    assert_eq!(fs::read(note).unwrap(), b"alive");
    drop(unmount(last));
    assert!(fs::read(&member).unwrap() == before);

    let writer = mount(alias(), true, floor);
    let taken = fs::read(&member).unwrap();
    assert!(taken != before, "writer did not publish a takeover");
    busy(false);
    busy(true);
    assert!(fs::read(&member).unwrap() == taken);
    drop(unmount(writer));
    let observer = mount(alias(), false, floor);
    drop(unmount(observer));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mount_checks_a_predecessor_only_frame_before_writable_takeover() {
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    let dir = tempfile::tempdir().unwrap();
    let point = dir.path().join("mounted");
    let member = dir.path().join("member");
    fs::create_dir(&point).unwrap();
    let len = 2 * LABEL_AREA_BYTES + 40 * FRAME_BYTES as u64;
    let mut p = LocalPool::create_new(&member, ID, len).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"new", b"surviving bytes").unwrap();
    let offset = len - LABEL_AREA_BYTES - p.view().unwrap().remaining_append_bytes();
    let previous = p.create_file(FS, b"old", b"predecessor only").unwrap();
    let tip = p.rename_file(FS, b"new", b"old").unwrap();
    drop(p);

    let mounted = mount(dir, false, previous.generation.get());
    assert_eq!(fs::read(point.join("old")).unwrap(), b"surviving bytes");
    assert_eq!(
        fs::metadata(point.join("new")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    let dir = unmount(mounted);
    let mut image = fs::read(&member).unwrap();
    let start = offset as usize + HEADER_BYTES;
    assert!(image[start..].starts_with(b"predecessor only"));
    image[start] ^= 0x80;
    fs::write(&member, &image).unwrap();
    let r = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(r.recover_root(tip.generation.get()).unwrap().stamp, tip);
    assert!(matches!(
        r.recover_pool(tip.generation.get()),
        Err(tidefs_local_member::Error::Frame(
            tidefs_canonical_frame::FrameError::DigestMismatch
        ))
    ));
    drop(r);
    let _dir = expect_refused_mount(dir, true, tip.generation.get(), "DigestMismatch");
    assert_eq!(
        fs::read(&member).unwrap(),
        image,
        "refusal wrote a takeover label"
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mount_refuses_a_bad_last_chunk_in_a_different_dataset() {
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    let dir = tempfile::tempdir().unwrap();
    let point = dir.path().join("mounted");
    let member = dir.path().join("member");
    fs::create_dir(&point).unwrap();
    let len = 2 * LABEL_AREA_BYTES + 40 * FRAME_BYTES as u64;
    let mut p = LocalPool::create_new(&member, ID, len).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"healthy", b"untouched filesystem")
        .unwrap();
    let vol = DatasetId([6; 16]); // ordered after the filesystem being mounted
    p.create_volume(vol, 4 * FRAME_BYTES as u64).unwrap();
    p.write_volume(vol, 0, b"also healthy").unwrap();
    let frame = len - LABEL_AREA_BYTES - p.view().unwrap().remaining_append_bytes();
    let at = 2 * MAX_PAYLOAD as u64;
    let tip = p.write_volume(vol, at, b"last allocated chunk").unwrap();
    assert_eq!(
        p.view().unwrap().read_volume(vol, at, 20).unwrap(),
        b"last allocated chunk"
    );
    drop(p);
    let mounted = mount(dir, false, tip.generation.get());
    assert_eq!(
        fs::read(point.join("healthy")).unwrap(),
        b"untouched filesystem"
    );
    let dir = unmount(mounted);
    let mut image = fs::read(&member).unwrap();
    let byte = frame as usize + HEADER_BYTES;
    assert!(image[byte..].starts_with(b"last allocated chunk"));
    image[byte] ^= 0x80;
    fs::write(&member, &image).unwrap();
    let r = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    assert_eq!(r.recover_root(tip.generation.get()).unwrap().stamp, tip);
    assert!(matches!(
        r.recover_pool(tip.generation.get()),
        Err(tidefs_local_member::Error::Frame(
            tidefs_canonical_frame::FrameError::DigestMismatch
        ))
    ));
    drop(r);
    let dir = expect_refused_mount(dir, false, tip.generation.get(), "DigestMismatch");
    let _dir = expect_refused_mount(dir, true, tip.generation.get(), "DigestMismatch");
    assert_eq!(
        fs::read(&member).unwrap(),
        image,
        "refusal changed the member"
    );
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_hard_links_reopen_as_one_inode_and_last_unlink_preserves_an_open_reader() {
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 56 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"old", b"keep").unwrap();
    let floor = p.create_file(FS, b"a", b"hello").unwrap().generation.get();
    drop(p);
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

    let guard = mount(dir, true, floor + 3);
    let reader = fs::File::open(&b).unwrap();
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
    fs::File::open(&point).unwrap().sync_all().unwrap();
    drop(reader);
    let dir = unmount(guard);

    let guard = mount(dir, false, floor + 6);
    for path in [&a, &b] {
        assert_eq!(
            fs::metadata(path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
    assert_eq!(fs::read(point.join("old")).unwrap(), b"keep");
    drop(unmount(guard));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_create_on_an_empty_filesystem_and_recover_its_first_file() {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    let dir = tempfile::tempdir().unwrap();
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let pool_id = "07".repeat(16);
    let fs_id = "04".repeat(16);
    let cli = |dir: &Path, args: &[&str]| -> serde_json::Value {
        let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .current_dir(dir)
            .args(args)
            .args([
                "--devices",
                "member",
                "--canonical-member",
                &"08".repeat(16),
                "--json",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    cli(
        dir.path(),
        &[
            "pool",
            "create",
            &pool_id,
            "--file-devices",
            "--member-bytes",
            "10485760",
        ],
    );
    let created = cli(
        dir.path(),
        &["filesystem", "create", &format!("{pool_id}/{fs_id}")],
    );
    let floor = created["generation"].as_u64().unwrap();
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
    for _ in 0..130 {
        drop(new("temp", 0o600).unwrap());
        fs::remove_file(point.join("temp")).unwrap();
    }
    let mut buf = [0; 6];
    old.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"pinned");
    drop(old);
    fs::File::open(&point).unwrap().sync_all().unwrap();
    let dir = unmount(guard);
    let status = cli(
        dir.path(),
        &[
            "pool",
            "status",
            &pool_id,
            "--minimum-generation",
            &(floor + 3).to_string(),
        ],
    );
    assert_eq!(
        status["datasets"],
        serde_json::json!([{"dataset_id": fs_id, "type": "filesystem"}])
    );
    assert_eq!(status["root_copies_match"], true);
    let guard = mount(dir, false, status["generation"].as_u64().unwrap());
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
fn mounted_truncate_keeps_inode_identity_and_never_resurrects_discarded_bytes() {
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    let floor = p
        .create_file(FS, b"original", b"abcdef")
        .unwrap()
        .generation
        .get();
    drop(p);
    let guard = mount(dir, true, floor);
    let path = point.join("original");
    let alias = point.join("alias");
    fs::hard_link(&path, &alias).unwrap();
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let ino = file.metadata().unwrap().ino();
    // Use raw flags; Rust OpenOptions rejects this combination before Linux.
    let read_trunc = || {
        rustix::fs::open(
            &alias,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::TRUNC,
            rustix::fs::Mode::empty(),
        )
    };
    let before = fs::read(&member).unwrap();
    assert_eq!(read_trunc().unwrap_err(), rustix::io::Errno::OPNOTSUPP);
    assert!(fs::read(&member).unwrap() == before);

    file.set_len(2).unwrap();
    file.set_len(6).unwrap();
    assert_eq!(fs::read(&alias).unwrap(), b"ab\0\0\0\0");
    assert_eq!(
        file.set_len(tidefs_local_member::AttachedNamespace::MAX_FILE_BYTES as u64 + 1)
            .unwrap_err()
            .raw_os_error(),
        Some(27)
    ); // EFBIG
    let held = (1..128)
        .map(|_| fs::File::open(&alias).unwrap())
        .collect::<Vec<_>>();
    let trunc = || {
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&alias)
    };
    let before = fs::read(&member).unwrap();
    assert_eq!(trunc().unwrap_err().raw_os_error(), Some(24)); // EMFILE, before truncating
    assert!(fs::read(&member).unwrap() == before);
    drop(held);
    assert_eq!(fs::read(&path).unwrap(), b"ab\0\0\0\0");
    drop(trunc().unwrap());
    assert_eq!(file.metadata().unwrap().len(), 0);
    file.write_all_at(b"x", 3).unwrap();
    file.sync_all().unwrap();
    drop(file);
    let dir = unmount(guard);
    let guard = mount(dir, false, floor + 6);
    let before = fs::read(&member).unwrap();
    assert_eq!(read_trunc().unwrap_err(), rustix::io::Errno::ROFS);
    assert!(fs::read(&member).unwrap() == before);
    for path in [path, alias] {
        let attr = fs::metadata(&path).unwrap();
        assert_eq!((attr.ino(), attr.nlink(), attr.len()), (ino, 2, 4));
        assert_eq!(fs::read(path).unwrap(), b"\0\0\0x");
    }
    drop(unmount(guard));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_ranges_cross_data_frames_and_reopen_after_changing_layout() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::MAX_PAYLOAD as C;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 72 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    let floor = pool
        .create_file(FS, b"file", b"base")
        .unwrap()
        .generation
        .get();
    drop(pool);
    let guard = mount(dir, true, floor);
    let path = point.join("file");
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let ino = file.metadata().unwrap().ino();
    let payload: Vec<u8> = (0..3 * C + 9).map(|i| (i % 251) as u8).collect();
    file.write_all_at(&payload, (C - 2) as u64).unwrap();
    let mut expected = b"base".to_vec();
    expected.resize(C - 2, 0);
    expected.extend_from_slice(&payload);
    // One edit uses a partial first frame, a borrowed middle, and a partial last.
    let at = 2 * C - 1;
    let patch: Vec<u8> = (0..C + 5).map(|i| (253 - i % 241) as u8).collect();
    file.write_all_at(&patch, at as u64).unwrap();
    expected[at..at + patch.len()].copy_from_slice(&patch);
    file.sync_all().unwrap();
    drop(file);
    let dir = unmount(guard);
    let guard = mount(dir, true, floor + 3);
    assert_eq!(fs::read(&path).unwrap(), expected);
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    // After import, keep old full frames, extend a partial data frame, leave
    // a full hole and allocate a new tail, all in this single edit.
    let at = 6 * C + 2;
    file.write_all_at(b"!", at as u64).unwrap();
    expected.resize(at, 0);
    expected.push(b'!');
    file.sync_all().unwrap();
    drop(file);
    let dir = unmount(guard);
    let guard = mount(dir, true, floor + 5);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), expected);
    // Start in the intervening hole, enter the newly allocated tail and cross
    // EOF. A short read must leave the caller's remaining buffer untouched.
    let mut clipped = [0xa5; 7];
    assert_eq!(file.read_at(&mut clipped, (6 * C - 2) as u64).unwrap(), 5);
    assert_eq!(clipped, [0, 0, 0, 0, b'!', 0xa5, 0xa5]);
    assert_eq!(
        rustix::fs::seek(&file, rustix::fs::SeekFrom::Hole((4 * C) as u64)).unwrap(),
        (5 * C) as u64
    );
    assert_eq!(
        rustix::fs::seek(&file, rustix::fs::SeekFrom::Data((5 * C) as u64)).unwrap(),
        (6 * C) as u64
    );
    file.set_len(C as u64).unwrap(); // indirect -> direct, retaining the exact first frame
    let direct = file.metadata().unwrap();
    assert_eq!((direct.len(), direct.blocks()), (C as u64, 8));
    file.set_len((C + 7) as u64).unwrap(); // direct -> indirect, discarded tail must not return
    file.sync_all().unwrap();
    drop(file);
    let dir = unmount(guard);
    let guard = mount(dir, false, floor + 8);
    expected.truncate(C);
    expected.resize(C + 7, 0);
    let grown = fs::metadata(&path).unwrap();
    assert_eq!(
        (grown.ino(), grown.len(), grown.blocks()),
        (ino, (C + 7) as u64, 16)
    );
    assert_eq!(fs::read(path).unwrap(), expected);
    drop(unmount(guard));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_sparse_growth_survives_remount_and_reports_only_owned_frames() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::MAX_PAYLOAD as C;
    let end = tidefs_local_member::AttachedNamespace::MAX_FILE_BYTES;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    // 36 append slots cannot possibly store the file's 62 chunks densely.
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 36 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    let floor = pool
        .create_file(FS, b"sparse", &[])
        .unwrap()
        .generation
        .get();
    drop(pool);
    let guard = mount(dir, true, floor);
    let path = point.join("sparse");
    let open = || {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap()
    };
    let file = open();
    file.write_all_at(b"xy", (end - 2) as u64).unwrap();
    assert_eq!(file.metadata().unwrap().blocks(), 16); // one data + one map
    file.write_all_at(&[0], (21 * C + 1) as u64).unwrap(); // allocated zero, not a hole
    assert_eq!(file.metadata().unwrap().blocks(), 24);
    file.sync_all().unwrap();
    drop(file);
    let dir = unmount(guard);
    let guard = mount(dir, true, floor + 3);
    let file = open();
    let mut expected = vec![0; end];
    expected[end - 2..].copy_from_slice(b"xy");
    assert_eq!(fs::read(&path).unwrap(), expected);
    assert_eq!(file.metadata().unwrap().blocks(), 24);
    file.set_len((3 * C + 9) as u64).unwrap(); // both data chunks are beyond new EOF
    let short_eof = (3 * C + 9) as u64;
    let attr = file.metadata().unwrap();
    assert_eq!((attr.len(), attr.blocks()), (short_eof, 8));
    let mut tail = [0xff; 2];
    assert_eq!(file.read_at(&mut tail, short_eof - 1).unwrap(), 1);
    assert_eq!(tail, [0, 0xff]);
    assert_eq!(seek(&file, Hole(short_eof - 1)), Ok(short_eof - 1));
    assert_eq!(seek(&file, Hole(short_eof)), Err(rustix::io::Errno::NXIO));
    // Five slots remain. Writing into the hole costs six; extending it costs five.
    let before = fs::read(&member).unwrap();
    assert_eq!(
        file.write_at(b"z", 2 * C as u64)
            .unwrap_err()
            .raw_os_error(),
        Some(28)
    );
    assert!(
        fs::read(&member).unwrap() == before,
        "ENOSPC consumed append space"
    );
    file.set_len(end as u64).unwrap();
    file.sync_all().unwrap();
    drop(file);
    let dir = unmount(guard);
    let guard = mount(dir, false, floor + 6);
    let attr = fs::metadata(&path).unwrap();
    assert_eq!((attr.len(), attr.blocks()), (end as u64, 8));
    let file = fs::File::open(&path).unwrap();
    use rustix::fs::{
        seek,
        SeekFrom::{Data, Hole},
    };
    assert_eq!(seek(&file, Hole(37)), Ok(37));
    assert_eq!(seek(&file, Data(37)), Err(rustix::io::Errno::NXIO));
    drop(file);
    assert_eq!(fs::read(path).unwrap(), vec![0; end]);
    drop(unmount(guard));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_create_reserves_its_name_and_publication_before_appending() {
    use std::os::unix::fs::OpenOptionsExt;
    for available in [5, 6] {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let point = dir.path().join("mounted");
        fs::create_dir(&point).unwrap();
        let mut pool =
            LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + (8 + available) * 4096)
                .unwrap();
        let floor = pool.create_filesystem(FS).unwrap().generation.get();
        assert_eq!(
            pool.view().unwrap().remaining_append_bytes(),
            available * 4096
        );
        drop(pool);
        let guard = mount(dir, true, floor);
        let before = fs::read(&member).unwrap();
        let result = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(point.join("new"));
        if available == 5 {
            assert_eq!(result.unwrap_err().raw_os_error(), Some(28));
            assert!(
                fs::read(&member).unwrap() == before,
                "short create changed backing bytes"
            );
        } else {
            result.unwrap().sync_all().unwrap();
        }
        let dir = unmount(guard);
        let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
        let view = reader.recover_pool(floor).unwrap();
        if available == 5 {
            assert_eq!(view.remaining_append_bytes(), available * 4096);
            assert!(matches!(
                view.read_named_file(FS, b"new"),
                Err(tidefs_local_member::Error::NameNotFound)
            ));
        } else {
            assert_eq!(view.remaining_append_bytes(), 0);
            assert!(view.read_named_file(FS, b"new").unwrap().is_empty());
        }
        drop(view);
        drop(reader);
        drop(dir);
    }
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_create_does_not_return_a_handle_if_recovery_cannot_read_a_sibling() {
    damaged_name_publication(NameChange::Create);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_link_refuses_an_unreadable_source_before_writing_labels() {
    damaged_name_publication(NameChange::Link);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_unlink_refuses_to_drop_the_last_name_of_an_unreadable_open_file() {
    damaged_name_publication(NameChange::Unlink);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_exchange_refuses_an_unreadable_destination_before_writing_labels() {
    damaged_name_publication(NameChange::Exchange);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_replace_refuses_to_hide_damage_to_an_open_destination() {
    damaged_name_publication(NameChange::Replace);
}

enum NameChange {
    Create,
    Link,
    Unlink,
    Exchange,
    Replace,
}

fn damaged_name_publication(change: NameChange) {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 80 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    let data = vec![0x7d; MAX_PAYLOAD];
    if matches!(change, NameChange::Exchange | NameChange::Replace) {
        p.create_file(FS, b"other", b"source").unwrap();
    }
    let prior = p.create_file(FS, b"sibling", &data).unwrap();
    drop(p);
    let guard = mount(t, true, prior.generation.get());
    let pin = if matches!(change, NameChange::Unlink | NameChange::Replace) {
        Some(fs::File::open(point.join("sibling")).unwrap())
    } else {
        None
    };
    let before = fs::read(&member).unwrap();
    let hits: Vec<_> = before
        .chunks_exact(FRAME_BYTES)
        .enumerate()
        .filter(|(_, b)| b[HEADER_BYTES..] == data[..])
        .map(|(i, _)| (i * FRAME_BYTES + HEADER_BYTES) as u64)
        .collect();
    assert_eq!(hits.len(), 1);
    let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
    raw.write_all_at(b"!", hits[0]).unwrap();
    raw.sync_all().unwrap();
    let root = fs::File::open(&point).unwrap();
    let publish = |name: &str| match change {
        NameChange::Replace => fs::rename(point.join("other"), point.join("sibling")),
        NameChange::Exchange => rustix::fs::renameat_with(
            &root,
            "other",
            &root,
            "sibling",
            rustix::fs::RenameFlags::EXCHANGE,
        )
        .map_err(Into::into),
        NameChange::Unlink => fs::remove_file(point.join("sibling")),
        NameChange::Link => fs::hard_link(point.join("sibling"), point.join(name)),
        NameChange::Create => fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(point.join(name))
            .map(drop),
    };
    let result = publish("new");
    raw.write_all_at(&data[..1], hits[0]).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(
        result
            .expect_err("namespace operation acknowledged despite unreadable data")
            .raw_os_error(),
        Some(5)
    );
    assert_eq!(publish("retry").unwrap_err().raw_os_error(), Some(5));
    drop((raw, pin, root));
    let _dir = unmount(guard);
    let r = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    let v = r.recover_pool(prior.generation.get()).unwrap();
    assert_eq!(v.read_named_file(FS, b"sibling").unwrap(), data);
    if matches!(change, NameChange::Exchange | NameChange::Replace) {
        assert_eq!(v.read_named_file(FS, b"other").unwrap(), b"source");
    }
    if !matches!(change, NameChange::Create) {
        // An operation on existing files must verify the damaged operand before publishing.
        let after = fs::read(&member).unwrap();
        if matches!(change, NameChange::Unlink | NameChange::Link) {
            assert!(
                after == before,
                "rejected name change wrote to the backing image"
            );
        }
        let labels = LABEL_AREA_BYTES as usize;
        assert!(after[..labels] == before[..labels]);
        assert!(after[after.len() - labels..] == before[before.len() - labels..]);
        assert!(matches!(
            v.read_named_file(FS, b"new"),
            Err(tidefs_local_member::Error::NameNotFound)
        ));
    } else {
        // After repairing the sibling, the unacknowledged create is visible.
        assert_eq!(v.read_named_file(FS, b"new").unwrap(), b"");
    }
    assert!(matches!(
        v.read_named_file(FS, b"retry"),
        Err(tidefs_local_member::Error::NameNotFound)
    ));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_sparse_queries_cannot_use_an_invalidated_chunk_map() {
    use rustix::fs::{
        seek,
        SeekFrom::{Data, Hole},
    };
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"file", b"").unwrap();
    drop(pool);
    let mut writer = tidefs_local_member::AttachedNamespace::writable(&member, ID, FS, 0).unwrap();
    let n = writer.lookup(b"file").unwrap();
    let end = 2 * MAX_PAYLOAD as u64;
    writer.write(n, end, b"tail").unwrap();
    let floor = writer.barrier(Some(n)).unwrap().generation.get();
    drop(writer);
    let mut t = t;
    for (edit, read) in [(false, true), (false, false), (true, true), (true, false)] {
        let guard = mount(t, edit, floor);
        let file = fs::File::open(point.join("file")).unwrap();
        let mut buf = [0xff; 1];
        assert_eq!(file.read_at(&mut buf, 9).unwrap(), 1);
        assert_eq!(buf, [0]);
        assert_eq!(seek(&file, Data(9)).unwrap(), end);
        let before = fs::read(&member).unwrap();
        let maps: Vec<_> = before
            .chunks_exact(FRAME_BYTES)
            .enumerate()
            .filter(|(_, b)| {
                b[..8] == *b"TIDEFRM\0"
                    && b[HEADER_BYTES..HEADER_BYTES + 8] == *b"TIDELEAF"
                    && b[HEADER_BYTES + 10..HEADER_BYTES + 12] == 16u16.to_le_bytes()
            })
            .map(|(i, _)| (i * FRAME_BYTES + HEADER_BYTES + 24) as u64)
            .collect();
        assert_eq!(maps.len(), 1);
        let at = maps[0];
        let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
        raw.write_all_at(&[before[at as usize] ^ 1], at).unwrap();
        raw.sync_all().unwrap();
        let stat_on_damaged_map = (!edit).then(|| file.metadata());
        let result = if read {
            file.read_at(&mut buf, 17).map(|_| ())
        } else {
            seek(&file, Hole(17)).map(|_| ()).map_err(io::Error::from)
        };
        raw.write_all_at(&before[at as usize..at as usize + 1], at)
            .unwrap();
        raw.sync_all().unwrap();
        assert_eq!(
            result
                .expect_err("cached sparse answer survived map damage")
                .raw_os_error(),
            Some(5)
        );
        if let Some(stat) = stat_on_damaged_map {
            assert_eq!(stat.unwrap_err().raw_os_error(), Some(5));
        }
        if edit {
            assert_eq!(file.sync_all().unwrap_err().raw_os_error(), Some(5));
        } else {
            assert_eq!(seek(&file, Hole(17)).unwrap(), 17);
        }
        drop((file, raw));
        t = unmount(guard);
        assert!(fs::read(&member).unwrap() == before);
    }
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_write_reports_io_error_if_recovery_cannot_read_the_untouched_tail() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    let mut data = vec![0x42; 2 * MAX_PAYLOAD];
    data[MAX_PAYLOAD..].fill(0x71);
    let initial = pool.create_file(FS, b"file", &data).unwrap();
    drop(pool);
    let guard = mount(t, true, initial.generation.get());
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(point.join("file"))
        .unwrap();
    let before = fs::read(&member).unwrap();
    let loc: Vec<_> = before
        .chunks_exact(FRAME_BYTES)
        .enumerate()
        .filter(|(_, b)| b[HEADER_BYTES..] == data[MAX_PAYLOAD..])
        .map(|(i, _)| (i * FRAME_BYTES + HEADER_BYTES) as u64)
        .collect();
    assert_eq!(loc.len(), 1);
    let at = loc[0];
    let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
    raw.write_all_at(b"!", at).unwrap();
    raw.sync_all().unwrap();
    let result = file.write_at(b"patch", 1);
    raw.write_all_at(&[0x71], at).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(
        result
            .expect_err("write acknowledged an unreadable retained tail")
            .raw_os_error(),
        Some(5)
    );
    assert_eq!(
        file.write_at(b"retry", 1).unwrap_err().raw_os_error(),
        Some(5)
    );
    drop((raw, file));
    let _t = unmount(guard);
    // The writable mount published a takeover before `before` was captured.
    // The failing write may have staged frames, but neither label area may change.
    let after = fs::read(&member).unwrap();
    let labels = LABEL_AREA_BYTES as usize;
    assert!(after[..labels] == before[..labels]);
    assert!(after[after.len() - labels..] == before[before.len() - labels..]);
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    let view = reader.recover_pool(initial.generation.get()).unwrap();
    assert_eq!(view.stamp().generation.get(), initial.generation.get() + 1);
    assert_eq!(view.read_named_file(FS, b"file").unwrap(), data);
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_file_edits_refuse_damaged_source_metadata_before_appending() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    let mut t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 80 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    let expected = vec![0x42; 2 * MAX_PAYLOAD + 1];
    let floor = pool
        .create_file(FS, b"file", &expected)
        .unwrap()
        .generation
        .get();
    drop(pool);
    // Last appended leaf of the requested type is the selected version in
    // this append-only fixture. Neither open nor takeover changes its inode.
    for (tag, shrink) in [
        (16u16, false),
        (7, true),
        (6, false),
        (5, true),
        (1, false),
        (2, true),
        (3, false),
    ] {
        let guard = mount(t, true, floor);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(point.join("file"))
            .unwrap();
        let before = fs::read(&member).unwrap();
        let at = before
            .chunks_exact(FRAME_BYTES)
            .enumerate()
            .filter(|(_, b)| {
                b[..8] == *b"TIDEFRM\0"
                    && b[HEADER_BYTES..HEADER_BYTES + 8] == *b"TIDELEAF"
                    && b[HEADER_BYTES + 10..HEADER_BYTES + 12] == tag.to_le_bytes()
            })
            .map(|(i, _)| (i * FRAME_BYTES + HEADER_BYTES) as u64)
            .last()
            .unwrap();
        let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
        raw.write_all_at(b"!", at).unwrap();
        raw.sync_all().unwrap();
        let result = if shrink {
            file.set_len(1)
        } else {
            file.write_at(b"X", 1).map(|_| ())
        };
        raw.write_all_at(&before[at as usize..at as usize + 1], at)
            .unwrap();
        raw.sync_all().unwrap();
        assert_eq!(
            result
                .expect_err("cached file edit survived source damage")
                .raw_os_error(),
            Some(5),
            "leaf {tag}"
        );
        assert_eq!(
            file.write_at(b"retry", 0).unwrap_err().raw_os_error(),
            Some(5)
        );
        drop((file, raw));
        t = unmount(guard);
        assert!(
            fs::read(&member).unwrap() == before,
            "leaf {tag}: edit appended or relabeled"
        );
        let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
        assert_eq!(
            reader
                .recover_pool(floor)
                .unwrap()
                .read_named_file(FS, b"file")
                .unwrap(),
            expected
        );
    }
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_seek_finds_holes_and_allocated_zeros_by_open_inode() {
    use rustix::fs::{
        seek,
        SeekFrom::{Current, Data, Hole},
    };
    use rustix::io::Errno;
    use std::os::unix::fs::FileExt;
    const C: u64 = tidefs_canonical_frame::MAX_PAYLOAD as u64;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 50 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"sparse", &[]).unwrap();
    let floor = pool
        .create_file(FS, b"replacement", b"dense")
        .unwrap()
        .generation
        .get();
    drop(pool);
    let path = point.join("sparse");
    let guard = mount(dir, true, floor);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    for whence in [Data(0), Hole(0)] {
        assert_eq!(seek(&file, whence), Err(Errno::NXIO));
    }
    file.write_all_at(&[0], C + 7).unwrap(); // data at chunk granularity, including explicit zeros
    file.write_all_at(b"x", 4 * C + 2).unwrap();
    file.sync_all().unwrap();
    drop(file);
    let dir = unmount(guard);
    let check = |file: &fs::File| {
        let len = 4 * C + 3;
        for (whence, want) in [
            (Hole(1), 1),
            (Data(0), C),
            (Data(C + 1), C + 1),
            (Data(2 * C - 1), 2 * C - 1), // final allocated zero is still data
            (Hole(2 * C - 1), 2 * C),
            (Hole(2 * C), 2 * C),         // exact boundary is already a hole
            (Hole(3 * C + 1), 3 * C + 1), // inside the second consecutive hole
            (Data(3 * C + 1), 4 * C),
            (Hole(C), 2 * C),
            (Data(2 * C), 4 * C),
            (Hole(len - 1), len),
        ] {
            assert_eq!(seek(file, whence), Ok(want), "{whence:?}");
        }
        for whence in [Hole(len), Data(len), Hole(len + 1), Data(len + 1)] {
            assert_eq!(seek(file, whence), Err(Errno::NXIO), "{whence:?}");
        }
        assert_eq!(seek(file, Current(0)), Ok(len)); // failed seeks leave position unchanged
    };
    let guard = mount(dir, false, floor + 3);
    check(&fs::File::open(&path).unwrap());
    let dir = unmount(guard);
    let guard = mount(dir, true, floor + 3);
    let old = fs::File::open(&path).unwrap();
    fs::rename(point.join("replacement"), &path).unwrap();
    check(&old); // displaced inode, no names
    let dense = fs::File::open(&path).unwrap();
    assert_eq!(seek(&dense, Data(1)), Ok(1));
    assert_eq!(seek(&dense, Hole(1)), Ok(5));
    drop((old, dense));
    drop(unmount(guard));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_punch_keeps_size_and_edges_and_publishes_only_whole_holes() {
    use rustix::fs::{
        fallocate, seek, FallocateFlags as F,
        SeekFrom::{Data, Hole},
    };
    use rustix::io::Errno;
    const C: usize = tidefs_canonical_frame::MAX_PAYLOAD;
    let mode = F::PUNCH_HOLE | F::KEEP_SIZE;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut expected: Vec<_> = (0..4 * C + 19).map(|i| (1 + i % 239) as u8).collect();
    // The partial punch below erases the first frame's only nonzero byte.
    expected[..C].fill(0);
    expected[C - 1] = 0xff;
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 41 * 4096).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"large", &expected).unwrap();
    let floor = pool
        .create_file(FS, b"tiny", b"short")
        .unwrap()
        .generation
        .get();
    drop(pool);
    let guard = mount(dir, true, floor);
    let path = point.join("large");
    let alias = point.join("alias");
    fs::hard_link(&path, &alias).unwrap();
    let open = |p: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(p)
            .unwrap()
    };
    let file = open(&alias);
    let small = open(&point.join("tiny"));
    assert_eq!(fallocate(&file, F::ZERO_RANGE, 0, 9), Err(Errno::OPNOTSUPP));
    let (a, b) = (C - 3, 3 * C + 5);
    fallocate(&file, mode, a as u64, (b - a) as u64).unwrap();
    expected[a..b].fill(0);
    assert_eq!(fs::read(&path).unwrap(), expected);
    assert_eq!(file.metadata().unwrap().blocks(), 32); // data 0,3,4 plus map
    assert_eq!(seek(&file, Hole(0)), Ok(C as u64));
    assert_eq!(seek(&file, Data(C as u64)), Ok((3 * C) as u64));
    fallocate(&small, mode, 0, 256).unwrap(); // single direct file to a hole, EOF unchanged
    assert_eq!(seek(&small, Data(0)), Err(Errno::NXIO));
    // Append space exhausted. Refusing a new partial punch cannot change bytes;
    // requests inside an existing hole or past EOF need no new allocation.
    assert_eq!(fallocate(&file, mode, 0, 1), Err(Errno::NOSPC));
    fallocate(&file, mode, (C + 1) as u64, 3).unwrap();
    fallocate(&file, mode, expected.len() as u64 + 1, 3).unwrap();
    file.sync_all().unwrap();
    small.sync_all().unwrap();
    drop((file, small));
    let dir = unmount(guard);
    let guard = mount(dir, false, floor + 4);
    assert_eq!(fs::read(&alias).unwrap(), expected);
    assert_eq!(fs::metadata(&path).unwrap().blocks(), 32);
    let reopened = fs::File::open(&path).unwrap();
    assert_eq!(seek(&reopened, Data((C - 1) as u64)), Ok((C - 1) as u64));
    assert_eq!(seek(&reopened, Hole((C - 1) as u64)), Ok(C as u64));
    drop(reopened);
    let small = fs::File::open(point.join("tiny")).unwrap();
    assert_eq!(seek(&small, Hole(1)), Ok(1));
    assert_eq!(seek(&small, Data(0)), Err(Errno::NXIO));
    assert_eq!(fs::read(point.join("tiny")).unwrap(), [0; 5]);
    drop(small);
    drop(unmount(guard));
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
    assert_eq!(exchange("a", "missing"), Err(Errno::NOENT));
    assert_eq!(
        renameat_with(&root, "a", &root, "b", F::NOREPLACE),
        Err(Errno::EXIST)
    );
    exchange("a", "b").unwrap();
    let mut buf = [0; 1];
    a.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"A");
    b.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"B");
    let full = fs::read(&member).unwrap();
    exchange("b", "alias").unwrap(); // same inode, no space needed
    assert!(
        fs::read(&member).unwrap() == full,
        "same-inode exchange wrote to the member"
    );
    assert_eq!(exchange("a", "b"), Err(Errno::NOSPC)); // no slots for another publication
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
fn mounted_concurrent_appends_preserve_record_boundaries_and_reported_prefixes() {
    use std::{
        io::{Seek, Write},
        os::unix::fs::{FileExt, OpenOptionsExt},
        sync::Barrier,
    };
    const N: usize = 96 * 1024;
    for (slots, expect_short) in [(160, false), (90, true)] {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let point = dir.path().join("mounted");
        fs::create_dir(&point).unwrap();
        let mut pool =
            LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + slots * 4096).unwrap();
        let floor = pool.create_filesystem(FS).unwrap().generation.get();
        drop(pool);
        let guard = mount(dir, true, floor);
        let path = point.join("log");
        let alias = point.join("alias");
        let mut a = fs::OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        a.write_all(b"seed").unwrap();
        // Linux pwrite on an O_APPEND description appends without moving f_pos.
        assert_eq!(a.write_at(b"!", 0).unwrap(), 1);
        assert_eq!(a.stream_position().unwrap(), 4);
        assert_eq!(fs::read(&path).unwrap(), b"seed!");
        fs::hard_link(&path, &alias).unwrap();
        let b = fs::OpenOptions::new().append(true).open(&alias).unwrap();
        let rec_a: Vec<u8> = (0..N).map(|i| (i % 113) as u8).collect();
        let rec_b: Vec<u8> = rec_a.iter().map(|b| b + 128).collect();
        let start = Barrier::new(2);
        let write_once = |mut f: fs::File, data: &[u8]| {
            start.wait();
            // Exactly one syscall, not write_all: a positive short count is observable.
            let n = f.write(data).unwrap();
            let pos = f.stream_position().unwrap();
            if n < data.len() {
                // The rejected fragment still doesn't fit; a retry must not consume any offset.
                let err = f.write(&data[n..]).unwrap_err();
                assert_eq!(err.raw_os_error(), Some(28)); // Linux ENOSPC
                assert_eq!(f.stream_position().unwrap(), pos);
            }
            f.sync_all().unwrap();
            (n, pos)
        };
        let ((na, pa), (nb, pb)) = std::thread::scope(|s| {
            let left = s.spawn(|| write_once(a, &rec_a));
            let right = s.spawn(|| write_once(b, &rec_b));
            (left.join().unwrap(), right.join().unwrap())
        });
        if expect_short {
            assert_eq!(na.max(nb), N);
            assert!((1..N).contains(&na.min(nb)));
        } else {
            assert_eq!((na, nb), (N, N));
        }
        let mut want = b"seed!".to_vec();
        let mut records = [(pa, &rec_a[..na]), (pb, &rec_b[..nb])];
        records.sort_by_key(|r| r.0);
        for (pos, record) in records {
            want.extend_from_slice(record);
            assert_eq!(pos, want.len() as u64);
        }
        let dir = unmount(guard);
        // Takeover, create, seed, positional append, link; plus >=2 WRITE replies
        // for each complete 96 KiB syscall (one reply for a short prefix).
        let guard = mount(dir, false, floor + 5 + if expect_short { 3 } else { 4 });
        let actual = fs::read(&alias).unwrap();
        assert_eq!(actual.len(), want.len());
        assert!(
            actual == want,
            "acknowledged records overlap, interleave or contain the wrong prefix"
        );
        drop(unmount(guard));
    }
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_directory_preserves_raw_max_length_name_across_rename_and_reopen() {
    use rustix::fs::{seek, RawDir, SeekFrom};
    use std::{ffi::OsStr, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"old", b"sentinel").unwrap();
    let tip = p.create_file(FS, b"a\xff", b"raw bytes").unwrap();
    drop(p);
    let guard = mount(dir, true, tip.generation.get());
    let raw = OsStr::from_bytes(b"a\xff");
    let max = OsStr::from_bytes(&[0xff; 255]);
    let stream = fs::File::open(&point).unwrap();
    let inode = fs::metadata(point.join(raw)).unwrap().ino();
    // Force a new getdents call for the next row; do not rely on libc buffering.
    let mut tiny = [MaybeUninit::uninit(); 32];
    let dot_cookie = {
        let mut page = RawDir::new(&stream, &mut tiny);
        let dot = page.next().unwrap().unwrap();
        assert_eq!(dot.file_name().to_bytes(), b".");
        dot.next_entry_cookie()
    };
    fs::rename(point.join(raw), point.join(max)).unwrap();
    let mut buf = [MaybeUninit::uninit(); 512];
    seek(&stream, SeekFrom::Start(dot_cookie)).unwrap();
    let mut page = RawDir::new(&stream, &mut buf);
    let mut suffix = Vec::new();
    while let Some(row) = page.next() {
        let row = row.unwrap();
        suffix.push((
            row.file_name().to_bytes().to_vec(),
            row.ino(),
            row.next_entry_cookie(),
        ));
    }
    assert_eq!(
        suffix
            .iter()
            .map(|(name, _, _)| name.as_slice())
            .collect::<Vec<_>>(),
        [&b".."[..], raw.as_bytes(), b"old"]
    );
    assert_eq!(suffix[1].1, inode);
    assert!(suffix[0].2 > dot_cookie && suffix.windows(2).all(|p| p[0].2 < p[1].2));
    seek(&stream, SeekFrom::Start(1u64 << 40)).unwrap();
    assert!(RawDir::new(&stream, &mut buf).next().is_none());
    drop(stream);
    let mut current = fs::read_dir(&point)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect::<Vec<_>>();
    current.sort();
    assert_eq!(current, [OsStr::new("old"), max]);
    fs::File::open(&point).unwrap().sync_all().unwrap();
    let dir = unmount(guard);
    let reader = tidefs_local_member::MemberReader::open(&member, ID).unwrap();
    let recovered = reader.recover_pool(0).unwrap();
    assert_eq!(
        recovered.read_named_file(FS, max.as_bytes()).unwrap(),
        b"raw bytes"
    );
    let gen = recovered.stamp().generation.get();
    drop(reader);
    let guard = mount(dir, false, gen);
    assert_eq!(fs::read(point.join(max)).unwrap(), b"raw bytes");
    assert!(!point.join(raw).try_exists().unwrap());
    let mut names = fs::read_dir(&point)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, [OsStr::new("old"), max]);
    drop(unmount(guard));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn final_generation_refuses_only_renames_that_need_publication() {
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::FRAME_BYTES;
    use tidefs_local_member::{AttachedNamespace, Error, MemberReader, RenameMode};
    let dir = tempfile::tempdir().unwrap();
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let path = dir.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64;
    let mut pool = LocalPool::create_new(&path, ID, size).unwrap();
    pool.create_filesystem(FS).unwrap();
    pool.create_file(FS, b"a", b"bytes").unwrap();
    drop(pool);
    let mut ns = AttachedNamespace::writable(&path, ID, FS, 0).unwrap();
    let inode = ns.lookup(b"a").unwrap();
    ns.link(inode, b"b").unwrap();
    let tip = ns.barrier(None).unwrap();
    drop(ns);
    // Seed two consecutive ownership-only descriptors using the real graph.
    // The following production takeover, not this fixture, publishes MAX.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let slot = |generation: u64| (1 + generation % 2) * FRAME_BYTES as u64;
    let mut sector = [0; FRAME_BYTES];
    file.read_exact_at(&mut sector, slot(tip.generation.get()))
        .unwrap();
    let mut parent = tip.digest;
    for gen in [u64::MAX - 2, u64::MAX - 1] {
        sector[56..64].copy_from_slice(&gen.to_le_bytes());
        sector[64..72].copy_from_slice(&(gen - 1).to_le_bytes());
        sector[72..104].copy_from_slice(&parent);
        let footer = FRAME_BYTES - 32;
        parent = *blake3::hash(&sector[..footer]).as_bytes();
        sector[footer..].copy_from_slice(&parent);
        for base in [0, size - LABEL_AREA_BYTES] {
            file.write_all_at(&sector, base + slot(gen)).unwrap();
        }
    }
    file.sync_all().unwrap();
    drop(file);
    // Linux may resolve an alias rename without sending FUSE RENAME. Exercise
    // the actual storage wrapper too, on a separate copy at the same boundary.
    let copy = dir.path().join("direct");
    fs::copy(&path, &copy).unwrap();
    let mut ns = AttachedNamespace::writable(&copy, ID, FS, u64::MAX - 1).unwrap();
    assert_eq!(ns.barrier(None).unwrap().generation.get(), u64::MAX);
    let image = fs::read(&copy).unwrap();
    for mode in [RenameMode::Replace, RenameMode::Exchange] {
        ns.rename(b"a", b"b", mode).unwrap();
    }
    assert!(matches!(
        ns.rename(b"a", b"b", RenameMode::NoReplace),
        Err(Error::NameExists)
    ));
    assert!(matches!(
        ns.rename(b"a", b"absent", RenameMode::Exchange),
        Err(Error::NameNotFound)
    ));
    assert!(matches!(
        ns.rename(b"a", b"c", RenameMode::Replace),
        Err(Error::RootGenerationExhausted)
    ));
    drop(ns);
    assert!(fs::read(&copy).unwrap() == image);
    let guard = mount(dir, true, u64::MAX - 1);
    let image = fs::read(&path).unwrap();
    fs::rename(point.join("a"), point.join("b")).unwrap();
    assert_eq!(
        fs::rename(point.join("a"), point.join("c"))
            .unwrap_err()
            .raw_os_error(),
        Some(rustix::io::Errno::OVERFLOW.raw_os_error())
    );
    let dir = unmount(guard);
    let path = dir.path().join("member");
    assert!(fs::read(&path).unwrap() == image);
    let r = MemberReader::open(&path, ID).unwrap();
    assert_eq!(
        r.recover_pool(u64::MAX).unwrap().stamp().generation.get(),
        u64::MAX
    );
    drop(r);
    let mut ns = AttachedNamespace::read_only(&path, ID, FS, u64::MAX).unwrap();
    assert_eq!(ns.lookup(b"a").unwrap(), inode);
    assert_eq!(ns.lookup(b"b").unwrap(), inode);
    assert!(matches!(ns.lookup(b"c"), Err(Error::NameNotFound)));
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn unchanged_file_edits_require_the_linked_inode_without_publishing() {
    use rustix::fs::{fallocate, FallocateFlags as F};
    use std::{fs::File, os::unix::fs::FileExt};
    use tidefs_canonical_frame::{FrameError, FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD};
    use tidefs_local_member::{AttachedNamespace, Error, MemberReader};
    let mut t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 80 * 4096).unwrap();
    p.create_filesystem(FS).unwrap();
    p.create_file(FS, b"file", b"").unwrap();
    drop(p);
    let mut ns = AttachedNamespace::writable(&member, ID, FS, 0).unwrap();
    let n = ns.lookup(b"file").unwrap();
    let data = 2 * MAX_PAYLOAD as u64;
    ns.write(n, data, b"tail").unwrap();
    ns.link(n, b"alias").unwrap();
    let floor = ns.barrier(None).unwrap().generation.get();
    drop(ns);
    let eof = data + 4;
    let punch = F::PUNCH_HOLE | F::KEEP_SIZE;
    let disturb = |before: &[u8], data_child: bool| {
        let at = before
            .chunks_exact(FRAME_BYTES)
            .enumerate()
            .filter(|(_, b)| {
                b.starts_with(b"TIDEFRM\0")
                    && if data_child {
                        b[10..12] == 1u16.to_le_bytes() && b[HEADER_BYTES..].starts_with(b"tail")
                    } else {
                        b[HEADER_BYTES..].starts_with(b"TIDELEAF")
                            && b[HEADER_BYTES + 10..HEADER_BYTES + 12] == 7u16.to_le_bytes()
                    }
            })
            .map(|(i, _)| i * FRAME_BYTES + HEADER_BYTES)
            .next_back()
            .unwrap();
        let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
        raw.write_all_at(&[before[at] ^ 1], at as u64).unwrap();
        raw.sync_all().unwrap();
        (raw, at)
    };
    let restore = |raw: File, at: usize, before: &[u8]| {
        raw.write_all_at(&before[at..=at], at as u64).unwrap();
        raw.sync_all().unwrap();
    };
    let mut wrongly_accepted = Vec::new();
    for op in ["same length", "past EOF", "hole ending at first data"] {
        let guard = mount(t, true, floor);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(point.join("alias"))
            .unwrap();
        let before = fs::read(&member).unwrap();
        let unchanged = || match op {
            "same length" => file.set_len(eof),
            "past EOF" => fallocate(&file, punch, eof + 7, 2).map_err(io::Error::from),
            _ => fallocate(&file, punch, 7, data - 7).map_err(io::Error::from),
        };
        unchanged().unwrap();
        assert!(
            fs::read(&member).unwrap() == before,
            "healthy {op} published"
        );
        let (raw, at) = disturb(&before, op == "same length");
        let result = unchanged();
        restore(raw, at, &before);
        if let Err(e) = result {
            assert_eq!(e.raw_os_error(), Some(5), "{op}");
            assert_eq!(
                file.sync_all().unwrap_err().raw_os_error(),
                Some(5),
                "{op} left writer live"
            );
        } else {
            wrongly_accepted.push(op);
        }
        drop(file);
        t = unmount(guard);
        assert!(fs::read(&member).unwrap() == before, "{op} changed member");
    }
    // Linux may short-circuit zero-byte writes; exercise the facade itself.
    let mut ns = AttachedNamespace::writable(&member, ID, FS, floor).unwrap();
    let before = fs::read(&member).unwrap();
    ns.write(n, u64::MAX, &[]).unwrap();
    assert!(fs::read(&member).unwrap() == before);
    let (raw, at) = disturb(&before, true);
    let result = ns.write(n, u64::MAX, &[]);
    restore(raw, at, &before);
    match result {
        Ok(()) => wrongly_accepted.push("empty write"),
        Err(Error::Frame(FrameError::DigestMismatch)) => {
            assert!(matches!(ns.barrier(None), Err(Error::WriterFenced)))
        }
        other => panic!("unexpected empty-write reply: {other:?}"),
    }
    drop(ns);
    assert!(fs::read(&member).unwrap() == before);
    let reader = MemberReader::open(&member, ID).unwrap();
    let view = reader.recover_pool(floor).unwrap();
    let mut expected = vec![0; data as usize];
    expected.extend_from_slice(b"tail");
    for name in [b"file".as_slice(), b"alias".as_slice()] {
        assert_eq!(view.read_named_file(FS, name).unwrap(), expected);
    }
    assert!(
        wrongly_accepted.is_empty(),
        "acknowledged despite damaged inode table or indirect data: {wrongly_accepted:?}"
    );
}

fn newest_inode_table_payload(image: &[u8]) -> usize {
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    image
        .chunks_exact(FRAME_BYTES)
        .enumerate()
        .filter(|(_, r)| {
            r.starts_with(b"TIDEFRM\0")
                && r[HEADER_BYTES..].starts_with(b"TIDELEAF")
                && r[HEADER_BYTES + 10..HEADER_BYTES + 12] == 7u16.to_le_bytes()
        })
        .map(|(i, _)| i * FRAME_BYTES + HEADER_BYTES)
        .next_back()
        .unwrap()
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn mounted_file_and_directory_queries_do_not_treat_an_unreadable_inode_table_as_absence() {
    use rustix::fs::{seek, SeekFrom};
    use std::os::unix::fs::FileExt;
    let mut dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 4096 * 64).unwrap();
    p.create_filesystem(FS).unwrap();
    let floor = p
        .create_file(FS, b"a", b"initial")
        .unwrap()
        .generation
        .get();
    drop(p);
    for op in [
        "read",
        "seek",
        "negative lookup",
        "open directory",
        "detached write",
    ] {
        let guard = mount(dir, true, floor);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(point.join("a"))
            .unwrap();
        if op == "detached write" {
            fs::remove_file(point.join("a")).unwrap();
            // A genuine last-link refusal is normal and does not fence the writer.
            let cut = fs::read(&member).unwrap();
            assert_eq!(file.write_at(b"x", 0).unwrap_err().raw_os_error(), Some(95));
            file.sync_all().unwrap();
            assert!(fs::read(&member).unwrap() == cut);
        }
        let before = fs::read(&member).unwrap();
        let at = newest_inode_table_payload(&before);
        let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
        raw.write_all_at(&[before[at] ^ 1], at as u64).unwrap();
        raw.sync_all().unwrap();
        let result = match op {
            "read" => file.read_at(&mut [0; 1], 0).map(drop),
            "seek" => seek(&file, SeekFrom::Hole(0))
                .map(drop)
                .map_err(io::Error::from),
            "detached write" => file.write_at(b"x", 0).map(drop),
            "negative lookup" => fs::metadata(point.join("never-present")).map(drop),
            _ => fs::read_dir(&point)
                .and_then(|it| it.collect::<io::Result<Vec<_>>>())
                .map(drop),
        };
        raw.write_all_at(&before[at..=at], at as u64).unwrap();
        raw.sync_all().unwrap();
        assert_eq!(
            result.expect_err(op).raw_os_error(),
            Some(5),
            "{op} bypassed unreadable inode table"
        );
        assert_eq!(file.sync_all().unwrap_err().raw_os_error(), Some(5));
        drop((raw, file));
        dir = unmount(guard);
        assert!(fs::read(&member).unwrap() == before);
    }
}

#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn read_only_mount_checks_names_and_open_inodes_at_its_original_root() {
    use std::os::unix::fs::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let mut p = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 4096 * 64).unwrap();
    p.create_filesystem(FS).unwrap();
    let stamp = p.create_file(FS, b"present", b"initial").unwrap();
    drop(p);
    let before = fs::read(&member).unwrap();
    // Build an alternative, completely valid successor before mounting. Installing
    // it later in this disposable image tests root selection without a second writer.
    let next_image = dir.path().join("successor");
    fs::copy(&member, &next_image).unwrap();
    let mut next = tidefs_local_member::AttachedNamespace::writable(
        &next_image,
        ID,
        FS,
        stamp.generation.get(),
    )
    .unwrap();
    let inode = next.lookup(b"present").unwrap();
    next.write(inode, 7, b"-new").unwrap();
    next.link(inode, b"later").unwrap();
    let tip = next.barrier(None).unwrap();
    drop(next);
    let successor = fs::read(&next_image).unwrap();
    let guard = mount(dir, false, stamp.generation.get());
    assert_eq!(kernel_mount_mode(&point), "ro");
    let open = fs::File::open(point.join("present")).unwrap();
    let raw = fs::OpenOptions::new().write(true).open(&member).unwrap();
    let at = newest_inode_table_payload(&before);
    raw.write_all_at(&[before[at] ^ 1], at as u64).unwrap();
    raw.sync_all().unwrap();
    let lookup = |name| fs::metadata(point.join(name)).map(drop);
    let listing = || {
        fs::read_dir(&point).and_then(|it| {
            it.map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<Vec<_>>>()
        })
    };
    let observed = [
        lookup("present"),
        lookup("not-present"),
        listing().map(drop),
        open.metadata().map(drop),
        open.read_at(&mut [0; 1], 0).map(drop),
        rustix::fs::seek(&open, rustix::fs::SeekFrom::Hole(0))
            .map(drop)
            .map_err(io::Error::from),
    ];
    raw.write_all_at(&before[at..=at], at as u64).unwrap();
    raw.sync_all().unwrap();
    for (query, result) in [
        "present name",
        "missing name",
        "directory listing",
        "fstat",
        "pread",
        "seek",
    ]
    .into_iter()
    .zip(observed)
    {
        assert_eq!(
            result.err().and_then(|e| e.raw_os_error()),
            Some(5),
            "{query} did not report EIO"
        );
    }
    lookup("present").unwrap();
    assert_eq!(
        lookup("not-present").unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(listing().unwrap(), [std::ffi::OsString::from("present")]);
    assert!(fs::read(&member).unwrap() == before);
    raw.write_all_at(&successor, 0).unwrap();
    raw.sync_all().unwrap();
    drop(raw);
    assert_eq!(lookup("later").unwrap_err().kind(), io::ErrorKind::NotFound);
    assert_eq!(listing().unwrap(), [std::ffi::OsString::from("present")]);
    let attr = open.metadata().unwrap();
    assert_eq!((attr.ino(), attr.nlink(), attr.len()), (inode.get(), 1, 7));
    let mut buf = [0; 11];
    assert_eq!(open.read_at(&mut buf, 0).unwrap(), 7);
    assert_eq!(&buf[..7], b"initial");
    drop(open);
    let dir = unmount(guard);
    let fresh = mount(dir, false, tip.generation.get());
    let attr = fs::metadata(point.join("later")).unwrap();
    assert_eq!((attr.ino(), attr.nlink(), attr.len()), (inode.get(), 2, 11));
    assert_eq!(fs::read(point.join("later")).unwrap(), b"initial-new");
    let _dir = unmount(fresh);
    assert!(fs::read(&member).unwrap() == successor);
}

#[test]
#[ignore = "requires Linux private mount namespace, unshare, /dev/fuse and a local filesystem"]
fn failed_fuse_setup_releases_member_without_undoing_takeover() {
    use tidefs_local_member::MemberReader;
    const CHILD: &str = "TIDEFS_TEST_NO_FUSE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // Make propagation private BEFORE shadowing the FUSE device. Only the
        // subprocess sees this fault; no persistent device or mount is changed.
        let rc = Command::new("unshare")
            .args([
                "-m",
                "sh",
                "-ec",
                "mount --make-rprivate /; mount -o bind /dev/null /dev/fuse; exec \"$@\"",
                "sh",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "failed_fuse_setup_releases_member_without_undoing_takeover",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(rc.success());
        return;
    }
    assert_eq!(
        fs::metadata("/dev/null").unwrap().rdev(),
        fs::metadata("/dev/fuse").unwrap().rdev()
    );
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    let point = t.path().join("mount");
    fs::create_dir(&point).unwrap();
    let mut pool = LocalPool::create_new(&member, ID, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    let initial = pool.create_filesystem(FS).unwrap();
    drop(pool);
    let image = fs::read(&member).unwrap();
    let dev = fs::metadata(&point).unwrap().dev();
    for edit in [false, true] {
        let out = mount_command(&point, &member, edit, initial.generation.get())
            .output()
            .unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        let why = String::from_utf8(out.stderr).unwrap();
        assert_eq!(fs::metadata(&point).unwrap().dev(), dev);
        assert_eq!(fs::read_dir(&point).unwrap().count(), 0);
        // Check before this process exits: process teardown must not be what
        // releases the lease. A live shared reader would defeat LOCK_EX too.
        let f = fs::File::open(&member).unwrap();
        rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
        drop(f);
        let m = MemberReader::open(&member, ID).unwrap();
        let recovered = m.recover_pool(initial.generation.get()).unwrap().stamp();
        assert_eq!(
            recovered.generation.get(),
            initial.generation.get() + u64::from(edit)
        );
        if !edit {
            assert_eq!(recovered, initial);
            assert!(fs::read(&member).unwrap() == image);
        }
        let action = if edit {
            "committed takeover generation"
        } else {
            "read-only generation"
        };
        assert!(why.contains("before INIT"), "{why}");
        assert!(
            why.contains(&format!("{action} {}", recovered.generation)),
            "{why}"
        );
    }
}
