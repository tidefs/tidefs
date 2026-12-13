// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Command, Output};

const MEMBER_BYTES: u64 = 128 << 20;
const UNUSED_OFFSETS: [u64; 2] = [1 << 20, MEMBER_BYTES - 1_048_576];
const OLD_DATA: [u8; 4096] = [0xa7; 4096];

fn member(path: &Path) -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    file.set_len(MEMBER_BYTES).unwrap();
    for offset in UNUSED_OFFSETS {
        file.write_all_at(&OLD_DATA, offset).unwrap();
    }
    file
}

fn create(name: &str, members: &[&Path], zero: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    command.args([
        "pool",
        "create",
        name,
        "--no-mount",
        "--file-devices",
        "--json",
    ]);
    if zero {
        command.arg("--zero");
    }
    command.arg("--devices").args(members).output().unwrap()
}

#[cfg(target_os = "linux")]
fn digest(path: &Path) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut File::open(path).unwrap(), &mut hasher).unwrap();
    hasher.finalize()
}

#[cfg(target_os = "linux")]
#[test]
fn pool_encryption_requires_an_exact_feature_flag() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let envelope = dir.path().join("key.envelope");
    let _member = member(&path);
    let before = digest(&path);
    let create = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args([
                "pool", "create", "encryption-opt-in", "--no-mount", "--file-devices", "--zero",
            ])
            .arg("--encryption-envelope")
            .arg(&envelope);
        command
    };

    for value in [
        "no-encryption",
        "encryption,compression",
        "compression,encryption",
        "compression",
    ] {
        let refused = create()
            .args(["--feature-flags", value, "--devices"])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("unsupported --feature-flags"),
            "{refused:?}"
        );
        assert_eq!(digest(&path), before);
        assert!(!envelope.exists());
    }

    let exported = create()
        .args(["--feature-flags", "encryption", "--devices"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(exported.status.success(), "{exported:?}");
    assert!(String::from_utf8_lossy(&exported.stdout).contains("EXPORTED"), "{exported:?}");
    assert_ne!(digest(&path), before);
    assert!(envelope.metadata().unwrap().len() > 0);
}

#[cfg(target_os = "linux")]
#[test]
fn encrypted_create_refuses_automatic_mount_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let envelope = dir.path().join("key.envelope");
    let mount = dir.path().join("mount");
    let _member = member(&path);
    let before = digest(&path);
    for explicit_mountpoint in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args(["pool", "create", "encrypted-create", "--file-devices", "--zero"])
            .args(["--feature-flags", "encryption", "--encryption-envelope"])
            .arg(&envelope);
        if explicit_mountpoint {
            command.arg("--mountpoint").arg(&mount);
        }
        let refused = command.arg("--devices").arg(&path).output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        let error = String::from_utf8_lossy(&refused.stderr);
        assert!(
            error.contains("device-level encryption is not supported on mounted filesystems"),
            "{refused:?}"
        );
        assert!(error.contains("--no-mount"), "{refused:?}");
        assert_eq!(digest(&path), before);
        assert!(!envelope.exists());
        assert!(!mount.exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn create_reports_external_lock_without_mutating_other_members() {
    use rustix::fs::{flock, FlockOperation};

    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.img");
    let second = dir.path().join("second.img");
    let first_file = member(&first);
    let held = member(&second);
    flock(&held, FlockOperation::NonBlockingLockExclusive).unwrap();
    let before = (digest(&first), digest(&second));

    for zero in [false, true] {
        let refused = create("contended", &[&first, &second], zero);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        let message = String::from_utf8_lossy(&refused.stderr);
        let expected = format!("device {} is locked by another holder", second.display());
        assert!(message.contains(&expected), "{refused:?}");
        assert!(!message.contains("pool operation"), "{refused:?}");
        assert_eq!((digest(&first), digest(&second)), before);
        // The rejected command dropped its earlier member lock.
        flock(&first_file, FlockOperation::NonBlockingLockExclusive).unwrap();
        flock(&first_file, FlockOperation::Unlock).unwrap();
    }

    drop(held);
    let retry = create("contended", &[&first, &second], false);
    assert!(retry.status.success(), "{retry:?}");
    assert_ne!((digest(&first), digest(&second)), before);
}

fn assert_unused(file: &File, expected: &[u8; OLD_DATA.len()]) {
    for offset in UNUSED_OFFSETS {
        let mut actual = [0; OLD_DATA.len()];
        file.read_exact_at(&mut actual, offset).unwrap();
        assert_eq!(&actual[..], &expected[..], "unused bytes at {offset}");
    }
}

#[test]
fn create_preserves_unused_media_unless_zero_is_requested() {
    let dir = tempfile::tempdir().unwrap();
    let untouched = dir.path().join("untouched.img");
    let zeroed = dir.path().join("zeroed.img");
    let untouched_file = member(&untouched);
    let zeroed_file = member(&zeroed);

    let normal = create("normal", &[&untouched], false);
    assert!(normal.status.success(), "{normal:?}");
    assert_unused(&untouched_file, &OLD_DATA);
    let retry = create("normal", &[&untouched], false);
    assert!(retry.status.success(), "{retry:?}");
    assert_unused(&untouched_file, &OLD_DATA);

    // A conflicting member must be noticed before the first member is wiped.
    let refused = create("refused", &[&zeroed, &untouched], true);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("already have TideFS labels"),
        "{refused:?}"
    );
    assert_unused(&untouched_file, &OLD_DATA);
    assert_unused(&zeroed_file, &OLD_DATA);

    let explicit = create("zeroed", &[&zeroed], true);
    assert!(explicit.status.success(), "{explicit:?}");
    assert_unused(&zeroed_file, &[0; OLD_DATA.len()]);
}
