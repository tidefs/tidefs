// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{ctl, json, Pool};
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::Path,
    process::Command,
};
use tidefs_local_filesystem::{
    crash_hooks::{arm_crash_hooks, CrashMode, CrashTestConfig},
    LocalFileSystem, RootAuthenticationKey,
};
use tidefs_local_object_store::{CrashInjectionPoint, StoreOptions};

const BYTES: u64 = 16 << 20;
const CUT: &str = "TIDEFS_TEST_RESERVATION_CUT";

// Run the same commit path as a writer, then exit after root selection and
// before the owner can finish the commit.
// This child is the only owner of the exported test Pool; no open mount is
// inherited and no destructor can flush the stale accounting pages on exit.
fn cut_writer(name: &str, allocate: bool) -> ! {
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        Path::new("writer"),
        &[Path::new("member.img").to_owned()],
        name,
        Default::default(),
        StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]),
        Default::default(),
    )
    .unwrap();
    fs.set_auto_commit(false).unwrap();
    fs.rename("/before", "/selected", true).unwrap();
    if allocate {
        fs.fallocate_file("/file", 0, BYTES).unwrap();
    } else {
        fs.punch_hole("/file", 0, BYTES).unwrap();
    }
    arm_crash_hooks(CrashTestConfig {
        armed_hooks: [(CrashInjectionPoint::CommitGroupAfterCommit, 1)].into(),
        crash_mode: CrashMode::PowerLoss,
    });
    fs.commit().unwrap();
    panic!("writer returned without reaching selected-root cut");
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn recover_selected_file_reservations_before_counter_flush() {
    if let Ok(mode) = std::env::var(CUT) {
        let (operation, name) = mode.split_once(':').unwrap();
        assert!(matches!(operation, "allocate" | "release"));
        cut_writer(name, operation == "allocate");
    }
    let mut recovered = Vec::new();
    for (operation, old, selected) in [("allocate", 0, BYTES), ("release", BYTES, 0)] {
        let work = tempfile::tempdir().unwrap().keep();
        let mut pool = Pool::new(&work, operation);
        // Use the member's real path for CLI and child, not a second store.
        fs::rename(&pool.member, work.join("member.img")).unwrap();
        pool.member = work.join("member.img");
        json(pool.create().arg("--no-mount"));
        pool.mount_again(&[]);
        let file = pool.mount.join("file");
        let f = File::create(&file).unwrap();
        if old != 0 {
            rustix::fs::fallocate(&f, rustix::fs::FallocateFlags::empty(), 0, old).unwrap();
        }
        f.sync_all().unwrap();
        drop(f);
        fs::write(pool.mount.join("before"), b"same transaction").unwrap();
        File::open(pool.mount.join("before"))
            .unwrap()
            .sync_all()
            .unwrap();
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        let reported = |pool: &Pool<'_>| {
            json(ctl().args(["filesystem", "get", &pool.name, "space.reserved"]))["value"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(reported(&pool), old);
        pool.export();
        assert!(pool.child.take().unwrap().wait().unwrap().success());
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "reservation_recovery::recover_selected_file_reservations_before_counter_flush",
                "--ignored",
                "--nocapture",
            ])
            .current_dir(&work)
            .env(CUT, format!("{operation}:{}", pool.name))
            .status()
            .unwrap();
        assert_eq!(
            status.code(),
            Some(99),
            "writer did not reach the crash point"
        );
        pool.mount_again(&[]);
        assert_eq!(
            fs::read(pool.mount.join("selected")).unwrap(),
            b"same transaction"
        );
        assert!(!pool.mount.join("before").exists());
        assert_eq!(fs::metadata(&file).unwrap().blocks() * 512, selected);
        let after_cut = reported(&pool);
        fs::rename(pool.mount.join("selected"), pool.mount.join("republished")).unwrap();
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        pool.export();
        pool.mount_again(&[]);
        assert_eq!(
            fs::read(pool.mount.join("republished")).unwrap(),
            b"same transaction"
        );
        recovered.push((after_cut, reported(&pool)));
        pool.export();
        drop(pool);
        fs::remove_dir_all(work).unwrap();
    }
    assert_eq!(
        recovered,
        [(BYTES, BYTES), (0, 0)],
        "(after cut, after metadata publication) for allocation and release"
    );
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn sibling_file_cannot_spend_a_synced_reservation() {
    check_file_reservation_under_pressure(None, BYTES);
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn child_filesystem_cannot_spend_a_synced_reservation() {
    check_file_reservation_under_pressure(Some("child"), BYTES);
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn small_file_grant_survives_sibling_inode_growth() {
    check_file_reservation_under_pressure(None, 4 << 20);
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn small_file_grant_survives_child_payload_pressure() {
    check_file_reservation_under_pressure(Some("child"), 4 << 20);
}

fn check_file_reservation_under_pressure(sibling: Option<&str>, grant: u64) {
    use std::os::unix::{fs::FileExt, process::ExitStatusExt};
    const MIB: usize = 1 << 20;
    fn pattern(file: u8, m: u64, buf: &mut [u8]) {
        let mut h = blake3::Hasher::new();
        h.update(&[file]);
        h.update(&m.to_le_bytes());
        h.finalize_xof().fill(buf);
    }
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "filefloor");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(96 << 20)
        .unwrap();
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    if let Some(name) = sibling {
        json(ctl().args(["fs", "mk", &format!("{}/{name}", pool.name), "--no-mount"]));
    }
    let a = pool.mount.join("reserved");
    let b = pool.mount.join("growth");
    let reserved = File::create(&a).unwrap();
    rustix::fs::fallocate(&reserved, rustix::fs::FallocateFlags::empty(), 0, grant).unwrap();
    reserved.sync_all().unwrap();
    drop(reserved);
    assert_eq!(fs::metadata(&a).unwrap().blocks() * 512, grant);
    if sibling.is_some() {
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        pool.export();
        pool.mount_dataset_again(sibling, &[], &[]);
        assert!(!a.exists());
    }
    File::create(&b).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    pool.mount_dataset_again(sibling, &[], &[]);
    let mut data = vec![0; MIB];
    let mut sync_until_full = |path: &Path, tag: u8, limit: u64| {
        let file = File::options().write(true).open(path).unwrap();
        let mut end = 0;
        while end < limit {
            pattern(tag, end / MIB as u64, &mut data);
            let within = (end % MIB as u64) as usize;
            match file.write_at(&data[within..], end) {
                Ok(0) => panic!("zero-length write to {path:?} at {end}"),
                Ok(n) => {
                    file.sync_all().unwrap();
                    end += n as u64;
                }
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => break,
                Err(e) => panic!("unexpected write failure on {path:?} at {end}: {e}"),
            }
        }
        end
    };
    let growth = sync_until_full(&b, 0, 96 << 20);
    assert!((MIB as u64..96 << 20).contains(&growth));
    if sibling.is_some() {
        pool.export();
        pool.mount_again(&[]);
    }
    assert_eq!(fs::metadata(&a).unwrap().blocks() * 512, grant);
    let converted = sync_until_full(&a, 1, grant);
    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    super::success(Command::new("umount").arg(&pool.mount).output().unwrap());
    pool.mount_again(&["--read-only"]);
    let remaining = json(ctl().args(["fs", "get", &pool.name, "space.reserved"]))["value"]
        .as_u64()
        .unwrap();
    assert_eq!(remaining, grant - converted);
    let mut got = vec![0; MIB];
    for (path, tag, len, written) in [(a, 1, grant, converted), (b, 0, growth, growth)] {
        if tag == 0 && sibling.is_some() {
            pool.export();
            pool.mount_dataset_again(sibling, &["--read-only"], &[]);
        }
        let f = File::open(path).unwrap();
        assert_eq!(f.metadata().unwrap().len(), len);
        for start in (0..len).step_by(MIB) {
            let n = MIB.min((len - start) as usize);
            pattern(tag, start / MIB as u64, &mut data);
            data[(written.saturating_sub(start) as usize).min(n)..n].fill(0);
            f.read_exact_at(&mut got[..n], start).unwrap();
            assert!(got[..n] == data[..n], "file {tag} at {start}");
        }
    }
    pool.export();
    assert_eq!(
        converted, grant,
        "reserved write after {growth} bytes of sibling growth ({sibling:?})"
    );
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn synced_pages_can_spend_a_grant_after_a_sibling_is_already_durable() {
    use std::os::unix::{
        fs::{FileExt, OpenOptionsExt},
        process::ExitStatusExt,
    };

    const MIB: usize = 1 << 20;
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let pattern = |tag: u8, unit: u64, buf: &mut [u8]| {
        let mut h = blake3::Hasher::new();
        h.update(&[tag]);
        h.update(&unit.to_le_bytes());
        h.finalize_xof().fill(buf);
    };
    for sibling_mib in [0_u64, 64] {
        let work = tempfile::tempdir().unwrap();
        let mut pool = Pool::new(work.path(), "priorgrowth");
        File::options()
            .write(true)
            .open(&pool.member)
            .unwrap()
            .set_len(96 << 20)
            .unwrap();
        json(pool.create().arg("--no-mount"));
        pool.mount_again(&[]);
        let sibling = pool.mount.join("sibling");
        let target = pool.mount.join("reserved");
        let mut block = vec![0; MIB];
        let f = File::create(&sibling).unwrap();
        for i in 0..sibling_mib {
            pattern(0, i, &mut block);
            f.write_all_at(&block, i * MIB as u64).unwrap();
            f.sync_all().unwrap();
        }
        drop(f);
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        pool.export();
        pool.mount_again(&[]);
        let f = File::create(&target).unwrap();
        rustix::fs::fallocate(&f, rustix::fs::FallocateFlags::empty(), 0, BYTES).unwrap();
        f.sync_all().unwrap();
        drop(f);
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        pool.export();
        pool.mount_again(&[]);
        let reserved = |name: &str| {
            json(ctl().args(["fs", "get", name, "space.reserved"]))["value"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(reserved(&pool.name), BYTES);
        let f = File::options()
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(&target)
            .unwrap();
        let mut page = Page([0; 4096]);
        let mut synced = 0;
        while synced < BYTES {
            pattern(1, synced, &mut page.0);
            match f.write_at(&page.0, synced) {
                Ok(n) => assert_eq!(n, page.0.len()),
                Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => break,
                Err(e) => panic!("reserved write at {synced}: {e}"),
            }
            f.sync_all().unwrap();
            synced += page.0.len() as u64;
        }
        drop(f);
        let mut owner = pool.child.take().unwrap();
        owner.kill().unwrap();
        assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
        super::success(Command::new("umount").arg(&pool.mount).output().unwrap());
        pool.mount_again(&["--read-only"]);
        assert_eq!(reserved(&pool.name), BYTES - synced);
        let f = File::open(&target).unwrap();
        assert_eq!(f.metadata().unwrap().len(), BYTES);
        let mut read = [0; 4096];
        for off in (0..BYTES).step_by(read.len()) {
            if off < synced {
                pattern(1, off, &mut page.0);
            } else {
                page.0.fill(0);
            }
            f.read_exact_at(&mut read, off).unwrap();
            assert!(read == page.0, "reserved file at {off}");
        }
        drop(f);
        let f = File::open(sibling).unwrap();
        assert_eq!(f.metadata().unwrap().len(), sibling_mib * MIB as u64);
        let mut got = vec![0; MIB];
        for i in 0..sibling_mib {
            pattern(0, i, &mut block);
            f.read_exact_at(&mut got, i * MIB as u64).unwrap();
            assert!(block == got, "sibling MiB {i}");
        }
        drop(f);
        pool.export();
        assert_eq!(
            synced, BYTES,
            "reserved bytes writable with {sibling_mib} MiB already durable"
        );
    }
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn competing_reservation_fails_at_fallocate_not_fsync() {
    use rustix::fs::{fallocate, FallocateFlags};
    const PROMISE: u64 = 56 << 20;
    for child in [None, Some("child")] {
        let work = tempfile::tempdir().unwrap();
        let mut pool = Pool::new(work.path(), "promises");
        File::options()
            .write(true)
            .open(&pool.member)
            .unwrap()
            .set_len(96 << 20)
            .unwrap();
        json(pool.create().arg("--no-mount"));
        pool.mount_again(&[]);
        if let Some(name) = child {
            json(ctl().args(["fs", "mk", &format!("{}/{name}", pool.name), "--no-mount"]));
        }
        let first = pool.mount.join("first");
        let second = pool.mount.join("second");
        let f = File::create(&first).unwrap();
        fallocate(&f, FallocateFlags::empty(), 0, PROMISE).unwrap();
        f.sync_all().unwrap();
        drop(f);
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        pool.export();
        pool.mount_dataset_again(child, &[], &[]);
        let f = File::create(&second).unwrap();
        for flags in [FallocateFlags::empty(), FallocateFlags::KEEP_SIZE] {
            let err =
                fallocate(&f, flags, 0, PROMISE).expect_err("two 56 MiB reservations cannot fit");
            assert_eq!(err.raw_os_error(), libc::ENOSPC);
            let meta = f.metadata().unwrap();
            assert_eq!((meta.len(), meta.blocks()), (0, 0));
        }
        f.sync_all().unwrap();
        drop(f);
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        pool.export();
        pool.mount_again(&[]);
        let f = File::options().write(true).open(&first).unwrap();
        assert_eq!(f.metadata().unwrap().blocks() * 512, PROMISE);
        f.set_len(0).unwrap();
        f.sync_all().unwrap();
        drop(f);
        pool.export();
        pool.mount_dataset_again(child, &[], &[]);
        let f = File::options().write(true).open(&second).unwrap();
        assert_eq!(
            (f.metadata().unwrap().len(), f.metadata().unwrap().blocks()),
            (0, 0)
        );
        fallocate(&f, FallocateFlags::KEEP_SIZE, 0, PROMISE).unwrap();
        f.sync_all().unwrap();
        drop(f);
        pool.export();
        pool.mount_dataset_again(child, &["--read-only"], &[]);
        let meta = fs::metadata(second).unwrap();
        assert_eq!((meta.len(), meta.blocks() * 512), (0, PROMISE));
        pool.export();
    }
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn snapshot_rollback_restores_spendable_unwritten_extents() {
    use std::os::unix::{fs::FileExt, process::ExitStatusExt};
    const SIZE: usize = 1 << 20;
    const PAGE: usize = 4096;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "rollbackgrant");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let path = pool.mount.join("file");
    let snap = format!("{}@before", pool.name);
    let mut expected = vec![0; SIZE];
    expected[..PAGE].fill(0x71);
    let reserved = |name: &str| {
        json(ctl().args(["fs", "get", name, "space.reserved"]))["value"]
            .as_u64()
            .unwrap()
    };
    let f = File::create(&path).unwrap();
    rustix::fs::fallocate(&f, rustix::fs::FallocateFlags::empty(), 0, SIZE as u64).unwrap();
    f.write_all_at(&expected[..PAGE], 0).unwrap();
    f.sync_all().unwrap();
    drop(f);
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    super::success(ctl().args(["snapshot", "create", &snap]).output().unwrap());
    pool.export();
    pool.mount_again(&[]);
    assert_eq!(reserved(&pool.name), (SIZE - PAGE) as u64);
    let f = File::create(&path).unwrap();
    f.sync_all().unwrap();
    drop(f);
    assert_eq!(reserved(&pool.name), 0);
    super::success(
        ctl()
            .args(["snapshot", "rollback", &snap])
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(&path).unwrap(), expected);
    assert_eq!(fs::metadata(&path).unwrap().blocks() * 512, SIZE as u64);
    assert_eq!(reserved(&pool.name), (SIZE - PAGE) as u64);
    expected[SIZE - PAGE..].fill(0xd3);
    let f = File::options().write(true).open(&path).unwrap();
    f.write_all_at(&expected[SIZE - PAGE..], (SIZE - PAGE) as u64)
        .unwrap();
    f.sync_all().unwrap();
    drop(f);
    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    super::success(Command::new("umount").arg(&pool.mount).output().unwrap());
    pool.mount_again(&["--read-only"]);
    assert_eq!(reserved(&pool.name), (SIZE - 2 * PAGE) as u64);
    assert_eq!(fs::metadata(&path).unwrap().blocks() * 512, SIZE as u64);
    assert_eq!(fs::read(&path).unwrap(), expected);
    pool.export();
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn rollback_preserves_the_attached_child_mount() {
    use std::os::unix::fs::FileExt;
    const GRANT: u64 = 76 << 20;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "rollbackcover");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(128 << 20)
        .unwrap();
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let child = format!("{}/child", pool.name);
    json(ctl().args(["fs", "mk", &child]));
    let child_dir = pool.mount.join("child");
    let mount_id = || {
        super::success(
            Command::new("findmnt")
                .args(["-rn", "-o", "ID", "--mountpoint"])
                .arg(&child_dir)
                .output()
                .unwrap(),
        )
    };
    let id = mount_id();
    assert!(!id.is_empty());
    let reserve = |path: &Path| {
        let f = File::create(path).unwrap();
        rustix::fs::fallocate(&f, rustix::fs::FallocateFlags::empty(), 0, GRANT).unwrap();
        f.sync_all().unwrap();
        f
    };
    let target = pool.mount.join("root-grant");
    let root = reserve(&target);
    let before = pool.mount.join("before");
    let after = pool.mount.join("after");
    fs::write(&before, b"parent").unwrap();
    File::open(&before).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let snap = format!("{}@before", pool.name);
    super::success(ctl().args(["snapshot", "create", &snap]).output().unwrap());
    fs::rename(&before, &after).unwrap();
    root.set_len(0).unwrap();
    root.sync_all().unwrap();
    drop(root);
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let peer = reserve(&child_dir.join("peer-grant"));
    let witness = child_dir.join("witness");
    fs::write(&witness, b"child").unwrap();
    let handle = File::open(&witness).unwrap();
    handle.sync_all().unwrap();
    File::open(&child_dir).unwrap().sync_all().unwrap();
    let verify_child = || {
        assert_eq!(mount_id(), id);
        assert_eq!(fs::read(&witness).unwrap(), b"child");
        let mut got = [0; 5];
        handle.read_exact_at(&mut got, 0).unwrap();
        assert_eq!(&got, b"child");
    };
    let rollback = || {
        ctl()
            .args(["snapshot", "rollback", &snap])
            .output()
            .unwrap()
    };
    let output = rollback();
    assert!(
        !output.status.success() && String::from_utf8_lossy(&output.stderr).contains("no space"),
        "{output:?}"
    );
    // The Pool excluded the child's grant when refusing; the diagnostic
    // must not report those same bytes as available to the root.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let available: u64 = stderr
        .split_once(", available ")
        .and_then(|(_, tail)| tail.split_once(',').map(|(bytes, _)| bytes))
        .and_then(|bytes| bytes.parse().ok())
        .unwrap_or_else(|| panic!("missing available bytes: {stderr}"));
    assert!(available <= (128 << 20) - GRANT, "{stderr}");
    verify_child();
    assert_eq!(fs::metadata(&target).unwrap().len(), 0);
    assert_eq!(
        fs::metadata(child_dir.join("peer-grant")).unwrap().blocks() * 512,
        GRANT
    );
    assert!(!before.try_exists().unwrap());
    assert_eq!(fs::read(&after).unwrap(), b"parent");
    peer.set_len(0).unwrap();
    peer.sync_all().unwrap();
    drop(peer);
    super::success(rollback());
    verify_child();
    assert_eq!(fs::metadata(&target).unwrap().blocks() * 512, GRANT);
    assert!(!after.try_exists().unwrap());
    assert_eq!(fs::read(&before).unwrap(), b"parent");
    drop(handle);
    pool.export();
}

#[test]
#[ignore = "requires isolated Linux FUSE, strace, and writable Pool runtime directories"]
fn offline_rollback_refuses_impossible_file_grants_before_writes() {
    const GRANT: u64 = 76 << 20;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "rollback-ceiling");
    File::options().write(true).open(&pool.member).unwrap().set_len(128 << 20).unwrap();
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let child = format!("{}/child", pool.name);
    json(ctl().args(["fs", "mk", &child]));
    let reserve = |path: &Path| {
        let file = File::create(path).unwrap();
        rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, GRANT).unwrap();
        file.sync_all().unwrap();
        File::open(path.parent().unwrap()).unwrap().sync_all().unwrap();
        file
    };
    let root_path = pool.mount.join("root-grant");
    let root = reserve(&root_path);
    let target = format!("{}@reserved", pool.name);
    super::success(ctl().args(["snapshot", "create", &target]).output().unwrap());
    root.set_len(0).unwrap();
    root.sync_all().unwrap();
    drop(root);
    let peer_path = pool.mount.join("child/peer-grant");
    drop(reserve(&peer_path));
    pool.export();

    let trace = work.path().join("member-writes");
    let rollback = |member: &Path| {
        let mut command = Command::new("strace");
        command.args(["-f", "-qq", "-P"]).arg(member)
            .args(["-e", "trace=write,writev,pwrite64,pwritev,pwritev2,ftruncate,fallocate", "-o"])
            .arg(&trace)
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .env(super::KEY, "42".repeat(32))
            .args(["snapshot", "rollback", &target, "--devices"]).arg(member);
        command.output().unwrap()
    };
    let refused = rollback(&pool.member);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no space"), "{refused:?}");
    let writes = fs::read_to_string(&trace).unwrap();
    assert!(writes.is_empty(), "refused rollback wrote the member: {writes}");

    pool.mount_again(&[]);
    assert_eq!(fs::metadata(&root_path).unwrap().len(), 0);
    let peer = File::options().write(true).open(&peer_path).unwrap();
    assert_eq!(peer.metadata().unwrap().blocks() * 512, GRANT);
    peer.set_len(0).unwrap();
    peer.sync_all().unwrap();
    drop(peer);
    pool.export();
    super::success(rollback(&pool.member));
    assert!(!fs::read_to_string(&trace).unwrap().is_empty(), "trace missed successful rollback writes");
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::metadata(&root_path).unwrap().blocks() * 512, GRANT);
    pool.export();
}

#[test]
#[ignore = "requires isolated Linux FUSE and writable Pool runtime directories"]
fn available_space_excludes_file_grants_across_mounts_and_reopen() {
    const CAP: u64 = 128 << 20;
    const GRANT: u64 = 76 << 20;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "freegrant");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(CAP)
        .unwrap();
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let child = format!("{}/child", pool.name);
    json(ctl().args(["fs", "mk", &child]));
    let observe = |pool: &Pool<'_>, held| {
        let check = |available| {
            if held {
                assert!(
                    available <= CAP - GRANT,
                    "promised space reported free: {available}"
                );
            } else {
                assert!(available > GRANT, "unpromised space missing: {available}");
            }
        };
        for (dir, name) in [
            (pool.mount.clone(), &pool.name),
            (pool.mount.join("child"), &child),
        ] {
            let stats = rustix::fs::statvfs(&dir).unwrap();
            check(stats.f_bavail * stats.f_frsize);
            check(
                json(ctl().args(["fs", "get", name, "space.available"]))["value"]
                    .as_u64()
                    .unwrap(),
            );
        }
        check(
            json(ctl().args(["pool", "get", &pool.name, "space.available"]))["value"]
                .as_u64()
                .unwrap(),
        );
    };
    let reserve = |path| {
        let f = File::create(path).unwrap();
        rustix::fs::fallocate(&f, rustix::fs::FallocateFlags::empty(), 0, GRANT).unwrap();
        f.sync_all().unwrap();
        f
    };
    observe(&pool, false);
    let peer = reserve(pool.mount.join("child/held"));
    observe(&pool, true);
    peer.set_len(0).unwrap();
    peer.sync_all().unwrap();
    drop(peer);
    observe(&pool, false);
    drop(reserve(pool.mount.join("held")));
    observe(&pool, true);
    pool.export();
    pool.mount_again(&["--read-only"]);
    observe(&pool, true);
    assert_eq!(
        fs::metadata(pool.mount.join("held")).unwrap().blocks() * 512,
        GRANT
    );
    pool.export();
}
