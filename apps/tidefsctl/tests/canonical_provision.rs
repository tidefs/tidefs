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
    assert!(ns.entries().unwrap().is_empty());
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

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn status_distinguishes_blank_torn_and_whole_first_use_labels() {
    use std::{fs::OpenOptions, os::unix::fs::FileExt};
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 20 * 4096;
    let mut pool = LocalPool::create_new(
        &path,
        MemberIdentity {
            pool: [0xaa; 16],
            member: [0xbb; 16],
        },
        size,
    )
    .unwrap();
    pool.create_volume(DatasetId([0xdd; 16]), 8192).unwrap();
    drop(pool);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut one = [0; 4096];
    let mut two = [0; 4096];
    let blank = [0; 4096];
    file.read_exact_at(&mut one, 8192).unwrap();
    file.read_exact_at(&mut two, 4096).unwrap();
    let mut torn1 = blank;
    let mut torn2 = blank;
    torn1[..88].copy_from_slice(&one[..88]);
    torn2[..88].copy_from_slice(&two[..88]);
    let check = |p1: &[u8; 4096],
                 b1: &[u8; 4096],
                 p2: &[u8; 4096],
                 b2: &[u8; 4096],
                 floor: &str,
                 expected: Result<u64, &str>| {
        let backup = size - LABEL_AREA_BYTES;
        for (off, bytes) in [
            (8192, p1),
            (backup + 8192, b1),
            (4096, p2),
            (backup + 4096, b2),
        ] {
            file.write_all_at(bytes, off).unwrap();
        }
        file.sync_all().unwrap();
        let output = cli(
            t.path(),
            &[
                "pool",
                "status",
                POOL,
                "--devices",
                "member",
                "--canonical-member",
                MEMBER,
                "--minimum-generation",
                floor,
                "--json",
            ],
        );
        match expected {
            Ok(g) => {
                let json = report(output);
                assert_eq!(json["generation"], g);
                assert_eq!(
                    json["datasets"].as_array().unwrap().len(),
                    if g == 1 { 0 } else { 1 }
                );
            }
            Err(e) => {
                assert!(!output.status.success());
                assert!(
                    output.stdout.is_empty(),
                    "a refused root has no status report"
                );
                let diagnostic = String::from_utf8_lossy(&output.stderr);
                assert!(diagnostic.contains(e), "expected {e}: {diagnostic}");
            }
        }
    };
    check(&blank, &blank, &blank, &blank, "1", Err("NoPublishedRoot"));
    check(&blank, &torn1, &blank, &blank, "1", Err("AmbiguousRoots"));
    check(&blank, &one, &blank, &blank, "1", Ok(1));
    check(&torn1, &one, &blank, &blank, "2", Err("RootBelowFloor"));
    check(&one, &one, &blank, &blank, "1", Ok(1));
    check(&one, &one, &blank, &torn2, "1", Err("AmbiguousRoots"));
    check(&one, &one, &blank, &two, "2", Ok(2));
    check(&one, &one, &torn2, &two, "2", Ok(2));
    check(&one, &one, &two, &two, "3", Err("RootBelowFloor"));
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn offline_volume_create_reserves_torn_data_but_not_trailing_zero_extents() {
    use std::{fs::OpenOptions, os::unix::fs::FileExt};
    use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let size = 2 * LABEL_AREA_BYTES + 136 * 4096;
    let end = size - LABEL_AREA_BYTES;
    for (name, remaining) in [
        ("room", None),
        ("exact", Some(4)),
        ("one-short", Some(3)),
        ("full", Some(0)),
    ] {
        let path = t.path().join(name);
        let mut p = LocalPool::create_new(&path, id, size).unwrap();
        let start = end - p.view().unwrap().remaining_append_bytes();
        drop(p);
        let f = OpenOptions::new().write(true).open(&path).unwrap();
        // A sparse gap before the torn byte and allocated but zero-filled
        // blocks after it: extent allocation alone gives the wrong answer.
        let mark = remaining.map_or(start + 2 * 128 * 1024, |n| end - n * 4096 - 1);
        if matches!(remaining, Some(3 | 4)) {
            // Single backup witness: one frame short must refuse *before*
            // primary repair. Exact fit must both repair and create.
            f.write_all_at(b"!", 2 * 4096).unwrap();
        }
        f.write_all_at(b"!", start + 1).unwrap();
        f.write_all_at(b"?", mark).unwrap();
        if remaining != Some(0) {
            f.write_all_at(&[0; 8192], end - 8192).unwrap();
        }
        f.sync_all().unwrap();
        drop(f);
        let before = fs::read(&path).unwrap();
        let target = format!("{POOL}/{}", "dd".repeat(16));
        let opts = ["--devices", name, "--canonical-member", MEMBER, "--json"];
        let got = cli(
            t.path(),
            &[&["volume", "create", &target, "--size", "8192"][..], &opts].concat(),
        );
        let after = fs::read(&path).unwrap();
        if remaining.is_some_and(|n| n < 4) {
            assert!(!got.status.success());
            let why: Value = serde_json::from_slice(&got.stdout).unwrap();
            assert!(why["error"].as_str().unwrap().contains("NoSpace"), "{why}");
            assert!(before == after);
        } else {
            report(got);
            let next = (mark / 4096 + 1) * 4096;
            assert!(before[start as usize..next as usize] == after[start as usize..next as usize]);
            // Exactly one takeover allocator and three volume creation frames.
            let status = report(cli(
                t.path(),
                &[&["pool", "status", POOL][..], &opts].concat(),
            ));
            assert_eq!(status["committed_append_bytes"], end - next - 4 * 4096);
            assert_eq!(status["datasets"][0]["volume_capacity_bytes"], 8192);
        }
    }
}

#[test]
#[ignore = "requires admitted backing and Linux procfs I/O accounting"]
fn clean_takeover_avoids_one_graph_read_but_repairs_still_revalidate_data() {
    use std::{io::Read, os::unix::fs::FileExt, process::Stdio};
    use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let t = tempfile::tempdir().unwrap();
    let sample = t.path().join("seed");
    let id = MemberIdentity {
        pool: [0xaa; 16],
        member: [0xbb; 16],
    };
    let vol = DatasetId([0xdd; 16]);
    let mut p = LocalPool::create_new(&sample, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    let n = 96 * 1024;
    p.create_volume(vol, n as u64).unwrap();
    let tip = p.write_volume(vol, 0, &vec![0x51; n]).unwrap();
    drop(p);
    let primary = |generation: u64| (1 + generation % 2) * 4096;
    let run = |name: &str, damaged_at: Option<u64>| {
        let path = t.path().join(name);
        fs::write(&path, fs::read(&sample).unwrap()).unwrap();
        let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
        if let Some(at) = damaged_at {
            f.write_all_at(b"!", at).unwrap();
        }
        f.sync_all().unwrap();
        drop(f);
        let mut child = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .current_dir(t.path())
            .args([
                "volume",
                "create",
                &format!("{POOL}/{}", "ee".repeat(16)),
                "--size",
                "8192",
                "--devices",
                name,
                "--canonical-member",
                MEMBER,
                "--json",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = Vec::new();
        child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        // Sample this CLI only, after its output closes and before reaping
        // it. rchar counts positional reads even when they hit page cache.
        let meter = fs::read_to_string(format!("/proc/{}/io", child.id())).unwrap();
        assert!(
            child.wait().unwrap().success(),
            "{}",
            String::from_utf8_lossy(&out)
        );
        let desc: Value = serde_json::from_slice(&out).unwrap();
        let bytes: u64 = meter
            .lines()
            .find_map(|s| s.strip_prefix("rchar: "))
            .unwrap()
            .parse()
            .unwrap();
        (bytes, desc["generation"].as_u64().unwrap())
    };
    let (clean, g) = run("clean", None);
    assert_eq!(g, tip.generation.get() + 2);
    for (name, generation) in [
        ("selected", tip.generation.get()),
        ("previous", tip.generation.get() - 1),
    ] {
        let (repair, h) = run(name, Some(primary(generation)));
        assert_eq!(g, h);
        eprintln!("takeover rchar: clean={clean}, {name} repair={repair}");
        assert!(
            repair >= clean + n as u64,
            "{name} repair did not reread a volume payload: clean={clean}, repair={repair}"
        );
    }
}
