// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;
use tidefs_local_object_store::PoolRedundancyPolicy;

fn digest(path: &Path) -> blake3::Hash {
    let mut file = File::open(path).unwrap();
    let mut hash = blake3::Hasher::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer).unwrap();
        if n == 0 {
            return hash.finalize();
        }
        hash.update(&buffer[..n]);
    }
}

#[test]
fn unsupported_automatic_erasure_mount_leaves_members_untouched() {
    if PoolRedundancyPolicy::erasure(2, 1)
        .ensure_available()
        .is_ok()
    {
        // This regression targets a CLI linked without the erasure runtime.
        return;
    }

    let work = tempfile::tempdir().unwrap();
    let mount = work.path().join("mount");
    let members = [0, 1, 2].map(|i| {
        let path = work.path().join(format!("member-{i}.img"));
        let mut file = File::create(&path).unwrap();
        file.set_len(128 << 20).unwrap();
        file.seek(SeekFrom::Start(63 << 20)).unwrap();
        file.write_all(&[0x59; 4096]).unwrap();
        path
    });
    let prior = members.each_ref().map(|member| digest(member));
    let create = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32));
        cmd.args(["pool", "create", "ec-preflight", "--file-devices"])
            .args(["--redundancy", "erasure=2+1"]);
        cmd
    };

    let refused = create()
        .arg("--zero")
        .arg("--mountpoint")
        .arg(&mount)
        .arg("--devices")
        .args(&members)
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    assert_eq!(members.each_ref().map(|member| digest(member)), prior);
    assert!(!mount.exists());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(error.contains("cannot automatically mount"), "{refused:?}");
    assert!(error.contains("--no-mount"), "{refused:?}");

    let offline = create()
        .args(["--no-mount", "--devices"])
        .args(&members)
        .output()
        .unwrap();
    assert!(offline.status.success(), "{offline:?}");
    assert_ne!(members.each_ref().map(|member| digest(member)), prior);
    assert!(!mount.exists());
}
