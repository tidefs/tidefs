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
#[test]
#[ignore = "requires Linux /dev/fuse, fusermount and TMPDIR on an admitted local filesystem"]
fn canonical_replacement_readback_through_pool_mount() {
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let dataset = DatasetId([4; 16]);
    let mut p = LocalPool::create_new(&member, id, 2 * LABEL_AREA_BYTES + 48 * 4096).unwrap();
    p.create_filesystem(dataset).unwrap();
    p.create_file(dataset, b"old", b"before").unwrap();
    p.create_file(dataset, b"tmp", b"replacement").unwrap();
    let s = p.rename_file(dataset, b"tmp", b"old").unwrap();
    drop(p);
    let child = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "mount", &"07".repeat(16)])
        .arg(&point)
        .args([
            "--canonical-member",
            &"08".repeat(16),
            "--filesystem",
            &"04".repeat(16),
            "--minimum-generation",
            &s.generation.to_string(),
            "--read-only",
            "--devices",
        ])
        .arg(&member)
        .spawn()
        .unwrap();
    let mut guard = MountGuard {
        child,
        dir: Some(dir),
    };
    let wait = Instant::now() + Duration::from_secs(10);
    let file = point.join("old");
    loop {
        if file.try_exists().unwrap() {
            break;
        }
        assert!(
            guard.child.try_wait().unwrap().is_none(),
            "mount process exited before lookup"
        );
        assert!(Instant::now() < wait, "mount readiness timeout");
        thread::sleep(Duration::from_millis(25));
    }
    let names = fs::read_dir(&point)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(names, ["old"]);
    assert_eq!(fs::read(&file).unwrap(), b"replacement");
    assert_ne!(fs::metadata(&file).unwrap().ino(), 1);
    assert_eq!(
        fs::metadata(point.join("tmp")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    for error in [
        fs::OpenOptions::new().write(true).open(&file).unwrap_err(),
        fs::rename(&file, point.join("new")).unwrap_err(),
    ] {
        assert!(
            matches!(
                error.kind(),
                io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::PermissionDenied
            ),
            "unexpected refusal: {error}"
        );
    }
    assert!(matches!(
        LocalPool::import(&member, id, 0),
        Err(tidefs_local_member::Error::MemberBusy)
    ));
    assert!(
        guard.shutdown(&point),
        "test must unmount its own attachment"
    );
    let wait = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = guard.child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < wait, "mount process did not exit");
        thread::sleep(Duration::from_millis(25));
    }
    let dir = guard.dir.take().unwrap();
    drop(guard);
    let m = tidefs_local_member::MemberReader::open(&member, id).unwrap();
    assert_eq!(m.recover_pool(0).unwrap().stamp(), s);
    drop(m);
    drop(dir);
}
