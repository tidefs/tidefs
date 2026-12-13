// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]
use std::{fs, io::Write, path::Path, process::{Command, Stdio}};
use tidefs_canonical_frame::overwrite_arena::Identity;
use tidefs_pool_import::overwrite_arena::admit;

fn seed(path: &Path) -> bool {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefs-arena-seed"));
    let mut child = command.arg(path).args(["arena-qa-seed", "55555555555555555555555555555555",
        "66666666666666666666666666666666", "77777777777777777777777777777777", "4"])
        .stdin(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(&[0x44; 32]).unwrap();
    child.wait().unwrap().success()
}

#[test]
fn seed_command_builds_exact_graph_and_never_replaces_existing_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    assert!(seed(&path));
    let identity = Identity { pool: [0x55; 16], member: [0x66; 16] };
    let claim = admit(&path, &dir.path().join("locks"), identity, true).unwrap();
    let state = claim.inspect_metadata(&[0x44; 32]).unwrap().state;
    assert_eq!(state.live.inodes.len(), 2);
    assert_eq!(state.live.mappings.len(), 2);
    let retained = state.retained.unwrap();
    assert_eq!(retained.files.mappings, state.live.mappings);
    let before = fs::metadata(&path).unwrap();
    assert!(!seed(&path));
    let after = fs::metadata(&path).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert_eq!((before.ino(), before.len(), before.mtime_nsec()), (after.ino(), after.len(), after.mtime_nsec()));
    let dangling = dir.path().join("dangling");
    let absent = dir.path().join("absent");
    std::os::unix::fs::symlink(&absent, &dangling).unwrap();
    assert!(!seed(&dangling));
    assert!(!absent.exists());
    assert!(dangling.symlink_metadata().unwrap().is_symlink());
    claim.export().unwrap();
}
