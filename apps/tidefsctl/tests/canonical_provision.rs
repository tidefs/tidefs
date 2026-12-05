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
    assert_eq!(status["datasets"], serde_json::json!([]));
    assert_eq!(status["member_bytes"], 4194304);
    assert_eq!(
        status["committed_append_bytes"],
        4194304 - 2 * 1048576 - 3 * 4096
    );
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

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn offline_dataset_creation_checks_admission_before_takeover() {
    use tidefs_local_member::{
        DatasetId, MemberIdentity, MemberReader, ReadOnlyNamespace, LABEL_AREA_BYTES,
    };
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| cli(dir.path(), args);
    let identity = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let path = dir.path().join("member");
    let flags = [
        "--devices",
        "member",
        "--canonical-member",
        MEMBER,
        "--json",
    ];
    let fs_target = format!("{POOL}/{}", "cc".repeat(16));
    let vol_target = format!("{POOL}/{}", "dd".repeat(16));
    let size = (2 * LABEL_AREA_BYTES + 11 * 4096).to_string(); // just fits all three publications
    let created = report(run(&[
        &[
            "pool",
            "create",
            POOL,
            "--member-bytes",
            &size,
            "--file-devices",
        ][..],
        &flags,
    ]
    .concat()));
    let create_fs = [&["filesystem", "create", &fs_target][..], &flags].concat();
    let create_volume = [
        &["volume", "create", &vol_target, "--size", "8192"][..],
        &flags,
    ]
    .concat();
    let refused = |args: &[&str], reason: &str| {
        let output = run(args);
        assert!(!output.status.success());
        let error: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(error["error"].as_str().unwrap().contains(reason), "{error}");
    };
    let report_status = || report(run(&[&["pool", "status", POOL][..], &flags].concat()));
    refused(
        &[&create_fs[..], &["--minimum-generation", "2"]].concat(),
        "RootBelowFloor",
    );
    assert_eq!(report_status()["root_digest"], created["root_digest"]);
    let fs = report(run(&create_fs));
    let ns = ReadOnlyNamespace::open(
        &path,
        identity,
        DatasetId([0xcc; 16]),
        fs["generation"].as_u64().unwrap(),
    )
    .unwrap();
    assert_eq!(ns.entries().count(), 0);
    refused(&create_volume, "MemberBusy");
    drop(ns);
    // A volume may not claim the ID of an existing filesystem.
    refused(
        &[
            &["volume", "create", &fs_target, "--size", "8192"][..],
            &flags,
        ]
        .concat(),
        "VolumeExists",
    );
    assert_eq!(report_status()["root_digest"], fs["root_digest"]);
    let volume = report(run(&create_volume));
    let member = MemberReader::open(&path, identity).unwrap();
    let view = member
        .recover_pool(volume["generation"].as_u64().unwrap())
        .unwrap();
    let vol = DatasetId([0xdd; 16]);
    assert_eq!(view.volume_capacity(vol), Some(8192));
    assert_eq!(view.read_volume(vol, 8188, 4).unwrap(), [0; 4]);
    drop(member);
    let unused = format!("{POOL}/{}", "ee".repeat(16));
    let contents = fs::read(&path).unwrap();
    refused(
        &[&["filesystem", "create", &unused][..], &flags].concat(),
        "NoSpace",
    );
    assert_eq!(fs::read(&path).unwrap(), contents);
    let status = report_status();
    assert_eq!(status["root_digest"], volume["root_digest"]);
    assert_eq!(status["committed_append_bytes"], 0);
    assert_eq!(
        status["datasets"],
        serde_json::json!([
            {"dataset_id":"cc".repeat(16), "type":"filesystem"},
            {"dataset_id":"dd".repeat(16), "type":"volume", "volume_capacity_bytes":8192}
        ])
    );

    // Corrupt only the volume's own metadata frame. Both root descriptors and
    // the catalog still verify; status must not print even the intact filesystem.
    use std::os::unix::fs::FileExt;
    use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
    let offsets: Vec<_> = contents
        .chunks_exact(FRAME_BYTES)
        .enumerate()
        .filter(|(_, frame)| &frame[..8] == b"TIDEFRM\0" && frame[48..64] == [0xdd; 16])
        .map(|(index, _)| (index * FRAME_BYTES + HEADER_BYTES) as u64)
        .collect();
    let [offset] = offsets[..] else {
        panic!("expected one empty volume frame")
    };
    let raw = fs::OpenOptions::new().write(true).open(path).unwrap();
    raw.write_all_at(&[contents[offset as usize] ^ 1], offset)
        .unwrap();
    raw.sync_all().unwrap();
    for opts in [&flags[..], &flags[..flags.len() - 1]] {
        let output = run(&[&["pool", "status", POOL][..], opts].concat());
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("DigestMismatch"));
    }
}
