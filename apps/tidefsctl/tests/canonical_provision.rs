// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const POOL: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MEMBER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn report(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn create_publishes_a_reopenable_genesis_and_never_reformats_a_member() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| cli(dir.path(), args);
    let create = [
        "pool",
        "create",
        POOL,
        "--devices",
        "member",
        "--file-devices",
        "--canonical-member",
        MEMBER,
        "--member-bytes",
        "4194304",
        "--json",
    ];
    let path = dir.path().join("member");
    // Unsupported options must not fall through to the legacy formatter.
    assert!(
        !run(&[&create[..], &["--redundancy", "replicated=2"]].concat())
            .status
            .success()
    );
    assert!(!path.exists());
    let created = report(run(&create));
    assert_eq!(created["generation"], 1);
    assert_eq!(fs::metadata(&path).unwrap().len(), 4194304);
    let contents = fs::read(&path).unwrap();
    assert!(!run(&create).status.success());
    assert_eq!(fs::read(path).unwrap(), contents);
    let status = report(run(&[
        "pool",
        "status",
        POOL,
        "--devices",
        "member",
        "--canonical-member",
        MEMBER,
        "--minimum-generation",
        "1",
        "--json",
    ]));
    assert_eq!(status["root_copies_match"], true);
    for (field, expected) in [
        ("pool_id", POOL),
        ("member_id", MEMBER),
        ("format", "canonical-member-v1"),
    ] {
        assert_eq!(status[field], expected);
        assert_eq!(created[field], expected);
    }
    assert_eq!(status["root_digest"].as_str().unwrap().len(), 64);
    assert_eq!(status["root_digest"], created["root_digest"]);
}
