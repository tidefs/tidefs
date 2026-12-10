// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]
use std::{fs, path::Path, process::Command};
use tidefs_canonical_frame::DatasetId;
use tidefs_local_member::{LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};

#[test]
#[ignore = "requires a private namespace without /dev/fuse and TMPDIR on a local filesystem"]
fn missing_fuse_device_refuses_before_namespace_takeover() {
    assert!(!Path::new("/dev/fuse").try_exists().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member");
    let point = dir.path().join("mounted");
    fs::create_dir(&point).unwrap();
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let mut pool =
        LocalPool::create_reclaimable(&member, id, 2 * LABEL_AREA_BYTES + 64 * 4096).unwrap();
    let stamp = pool.create_filesystem(DatasetId([4; 16])).unwrap();
    drop(pool);
    let before = fs::read(&member).unwrap();
    for mode in ["--read-only", "--canonical-edit"] {
        let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["filesystem", "probe-canonical-fuse", &"07".repeat(16)])
            .arg(&point)
            .args([
                "--canonical-member",
                &"08".repeat(16),
                "--filesystem",
                &"04".repeat(16),
                "--minimum-generation",
                &stamp.generation.get().to_string(),
                mode,
                "--devices",
            ])
            .arg(&member)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("canonical mount: /dev/fuse:"),
            "{mode}: {error}"
        );
        assert!(
            fs::read(&member).unwrap() == before,
            "{mode} changed the member"
        );
        assert_eq!(
            MemberReader::open(&member, id)
                .unwrap()
                .recover_pool(0)
                .unwrap()
                .stamp(),
            stamp
        );
    }
}
