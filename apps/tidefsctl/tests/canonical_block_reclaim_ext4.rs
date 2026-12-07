// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "block-volume"))]
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};
use tidefs_canonical_frame::DatasetId;
#[path = "support/ublk.rs"]
#[allow(dead_code)]
mod ublk;

fn checked(cmd: &mut Command) -> Vec<u8> {
    let o = cmd.output().unwrap();
    assert!(
        o.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    o.stdout
}

// The mountpoint is its own tempdir, outside the test's member directory.
// Never recursively clean a mountpoint if its unmount failed during unwind.
struct Mount(Option<tempfile::TempDir>);
impl Mount {
    fn open(dev: &Path, options: &str) -> Self {
        let d = tempfile::tempdir().unwrap();
        checked(
            Command::new("mount")
                .args(["-t", "ext4", "-o", options])
                .arg(dev)
                .arg(d.path()),
        );
        Self(Some(d))
    }
    fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
    fn close(mut self) {
        checked(Command::new("umount").arg(self.path()));
        self.0.take();
    }
}
impl Drop for Mount {
    fn drop(&mut self) {
        if let Some(d) = self.0.take() {
            if !Command::new("umount")
                .arg(d.path())
                .status()
                .is_ok_and(|s| s.success())
            {
                eprintln!(
                    "could not unmount {}; leaving mountpoint intact",
                    d.keep().display()
                );
            }
        }
    }
}

fn dev_path(sys: &Path) -> PathBuf {
    Path::new("/dev").join(sys.file_name().unwrap())
}

#[test]
#[ignore = "requires isolated root Linux ublk, ext4 tools, private mount namespace and local TMPDIR"]
fn ext4_writes_do_not_fail_before_reclaim_on_24_mib_member() {
    sustained_ext4(24);
}
#[test]
#[ignore = "requires isolated root Linux ublk, ext4 tools, private mount namespace and local TMPDIR"]
fn ext4_writes_do_not_fail_before_reclaim_on_64_mib_member() {
    sustained_ext4(64);
}

fn sustained_ext4(mib: u64) {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert_ne!(
        fs::read_link("/proc/self/ns/mnt").unwrap(),
        fs::read_link("/proc/1/ns/mnt").unwrap(),
        "use a private mount namespace"
    );
    let t = tempfile::tempdir().unwrap();
    let member = t.path().join("member");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(t.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = t.path().join("job.sock");
    let vol = DatasetId([4; 16]);
    let pool = "07".repeat(16);
    let ident = "08".repeat(16);
    let cli = env!("CARGO_BIN_EXE_tidefsctl");
    let make = |args: &[&str]| {
        checked(
            Command::new(cli)
                .args(args)
                .args(["--canonical-member", &ident, "--devices"])
                .arg(&member)
                .arg("--json"),
        )
    };
    make(&[
        "pool",
        "create",
        &pool,
        "--file-devices",
        "--reclaimable",
        "--member-bytes",
        &(mib << 20).to_string(),
    ]);
    let receipt: serde_json::Value = serde_json::from_slice(&make(&[
        "volume",
        "create",
        &format!("{}/{}", pool, "04".repeat(16)),
        "--size",
        "33554432",
    ]))
    .unwrap();
    let floor = receipt["generation"].as_u64().unwrap();
    let mut cmd = ublk::export_command(&member, vol, floor, None);
    cmd.arg("--job-socket").arg(&socket);
    let (owner, fd, sys) = ublk::wait_for_export(ublk::Server(cmd.spawn().unwrap()));
    let dev = dev_path(&sys);
    checked(
        Command::new("mkfs.ext4")
            .args([
                "-q",
                "-F",
                "-b",
                "4096",
                "-E",
                "nodiscard,lazy_itable_init=0,lazy_journal_init=0",
            ])
            .arg(&dev),
    );
    let m = Mount::open(&dev, "noatime");
    const B: usize = 32768;
    const WINDOWS: usize = 64;
    let guard = vec![0x6b; B];
    let mut expected = vec![0x73; B * WINDOWS];
    fs::write(m.path().join("guard"), &guard).unwrap();
    File::open(m.path().join("guard"))
        .unwrap()
        .sync_all()
        .unwrap();
    let f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(m.path().join("data"))
        .unwrap();
    f.write_all_at(&expected, 0).unwrap();
    f.sync_all().unwrap();
    File::open(m.path()).unwrap().sync_all().unwrap();
    let start = Instant::now();
    let mut latency = Vec::new();
    for i in 0..1024 {
        let off = (i % WINDOWS) * B;
        let window = &mut expected[off..off + B];
        window.fill((i % 251 + 1) as u8);
        let begin = Instant::now();
        f.write_all_at(window, off as u64)
            .and_then(|_| f.sync_all())
            .unwrap_or_else(|e| {
                panic!(
                    "{mib} MiB member, operation {} after {i} successful syncs: {e}",
                    i + 1
                )
            });
        latency.push(begin.elapsed());
    }
    latency.sort_unstable();
    eprintln!(
        "{mib} MiB: 1024 file syncs in {:?}; p95 {:?}",
        start.elapsed(),
        latency[972]
    );
    let progress: serde_json::Value = serde_json::from_slice(&checked(
        Command::new(cli)
            .args(["block", "reclaim", "status", "--json", "--socket"])
            .arg(&socket),
    ))
    .unwrap();
    assert!(
        progress["slots_examined"].as_u64().unwrap() > 0,
        "{progress}"
    );
    eprintln!("{progress}");
    drop(f);
    m.close();
    drop(fd);
    ublk::stop_export(owner);
    let mut cmd = ublk::export_command(&member, vol, floor, None);
    cmd.arg("--read-only");
    let (reader, fd, sys) = ublk::wait_for_device(ublk::Server(cmd.spawn().unwrap()), false);
    let dev = dev_path(&sys);
    checked(Command::new("e2fsck").arg("-fn").arg(&dev));
    let m = Mount::open(&dev, "ro,noload");
    assert!(fs::read(m.path().join("guard")).unwrap() == guard);
    assert!(fs::read(m.path().join("data")).unwrap() == expected);
    m.close();
    drop(fd);
    ublk::stop_export(reader);
}

#[test]
#[ignore = "requires isolated root Linux ublk and local TMPDIR"]
fn sparse_map_promotion_needs_a_complete_grant_larger_than_256_frames() {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    use tidefs_local_member::{LocalPool, MemberIdentity, MemberReader};
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    const B: usize = 4096;
    const STRIDE: u64 = 1 << 37;
    const ID: MemberIdentity = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let vol = DatasetId([4; 16]);
    #[repr(align(4096))]
    struct Page([u8; B]);
    for mib in [8, 3, 4] {
        let t = tempfile::tempdir().unwrap();
        let member = t.path().join("member");
        let mut pool = LocalPool::create_reclaimable(&member, ID, mib << 20).unwrap();
        pool.create_volume(vol, 56 * STRIDE).unwrap();
        let mut expected = [0u8; 56];
        for (i, byte) in expected[..55].iter_mut().enumerate() {
            *byte = (i + 1) as u8;
            pool.write_volume(vol, i as u64 * STRIDE, &[*byte]).unwrap();
        }
        // Use the ordinary member API only to prepare history. The qualifying
        // promotion is one direct Linux WRITE with no administrative grant.
        if mib == 4 {
            while pool.view().unwrap().remaining_append_bytes() > 19 * B as u64 {
                expected[0] = expected[0].wrapping_add(1);
                pool.write_volume(vol, 0, &[expected[0]]).unwrap();
            }
        }
        let view = pool.view().unwrap();
        let append = view.remaining_append_bytes() / B as u64;
        let floor = view.stamp().generation.get();
        drop(pool);
        let (owner, dev, _) = ublk::wait_for_export(ublk::Server(
            ublk::export_command(&member, vol, floor, None)
                .spawn()
                .unwrap(),
        ));
        let direct = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", dev.as_raw_fd()))
            .unwrap();
        let before = (mib == 3).then(|| fs::read(&member).unwrap());
        let mut page = Page([0; B]);
        page.0[0] = 56;
        let result = direct.write_at(&page.0, 55 * STRIDE);
        if let Some(before) = before {
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::ENOSPC));
            assert!(
                fs::read(&member).unwrap() == before,
                "refusal staged frames"
            );
        } else {
            assert_eq!(result.unwrap(), B);
            direct.sync_all().unwrap();
            expected[55] = 56;
        }
        drop(direct);
        drop(dev);
        ublk::stop_export(owner);
        let r = MemberReader::open(&member, ID).unwrap();
        let v = r.recover_pool(floor + 1).unwrap();
        assert_eq!(v.stamp().generation.get(), floor + 1 + u64::from(mib != 3));
        let left = v.remaining_append_bytes() / B as u64;
        match mib {
            8 => assert_eq!(append - left, 286),
            4 => {
                assert!(286 - append > 256);
                assert_eq!(left, 0);
            }
            _ => assert_eq!(left, append),
        }
        for (i, byte) in expected.iter().enumerate() {
            let recovered = v.read_volume(vol, i as u64 * STRIDE, B).unwrap();
            assert_eq!(recovered[0], *byte);
            assert!(recovered[1..].iter().all(|&b| b == 0));
        }
        eprintln!("{mib} MiB: {append} append frames before promotion; {left} after; exact data at 56 offsets");
    }
}
