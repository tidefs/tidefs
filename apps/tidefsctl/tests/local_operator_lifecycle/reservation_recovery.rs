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

// Run the same commit path as a writer, but exit before commit_space_delta.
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
