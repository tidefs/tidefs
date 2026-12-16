// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};
use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};
use tidefs_types_pool_label_core::{
    decode_device_layout_v1_bytes, decode_label, encode_label_with_all_extensions,
    seal_label_with_all_extensions, PoolLifecycleKindV1, PoolLifecycleRecordV1,
    POOL_LABEL_LIFECYCLE_V1_MIN_WIRE_SIZE, POOL_LABEL_SIZE, POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE,
    POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE, POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE,
    POOL_LABEL_TOPOLOGY_ROSTER_V1_MIN_WIRE_SIZE, POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET,
    POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE,
};

#[path = "support/replay_roster.rs"]
mod replay_roster;

use replay_roster::{digest, fixture, uuid_hex, AMBIGUOUS, CAPACITY};

const NAME: &str = "replay-roster";

#[test]
#[ignore = "requires /dev/full and an isolated Linux guest with writable TideFS runtime directories"]
fn cached_owner_and_active_label_refusals_preserve_json_when_stdout_fails() {
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(CAPACITY).unwrap();
    let pool = format!("routing-evidence-{}", work.path().file_name().unwrap().to_string_lossy());
    let created = PoolCreator::create_pool(std::slice::from_ref(&member), &PoolCreateConfig {
        pool_name: pool.clone(), pool_guid: None, redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None, clustered: false,
    }).unwrap();
    let uuid = uuid_hex(&created.pool_guid);
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let root = Path::new("/run/tidefs/pools");
    fs::create_dir_all(root).unwrap();
    let target = format!("{pool}@saved");
    let request = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TMPDIR", work.path())
            .args(["snapshot", "get", &target, "identity.guid", "--json", "--devices"])
            .arg(&member);
        command
    };
    for cached in [true, false] {
        let manifest_dir = if cached {
            // A cached record is sufficient to block offline access even when
            // the member is EXPORTED and the socket does not exist.
            let dir = tempfile::tempdir_in(root).unwrap();
            let manifest = serde_json::json!({
                "pool_name": pool, "pool_uuid": uuid,
                "socket_path": dir.path().join("absent.sock"),
            });
            fs::write(dir.path().join("owner.json"), manifest.to_string()).unwrap();
            Some(dir)
        } else {
            // Change only the test member's label state. There is no owner
            // record or import claim, so the ACTIVE label itself must refuse.
            let member = File::options().read(true).write(true).open(&member).unwrap();
            let mut raw = vec![0; POOL_LABEL_SIZE];
            member.read_exact_at(&mut raw, 0).unwrap();
            let layout = decode_device_layout_v1_bytes(&raw).unwrap().unwrap();
            let mut label = decode_label(&raw).unwrap();
            assert_eq!(label.pool_state, PoolState::Exported);
            label.pool_state = PoolState::Active;
            let roster = [label.device_guid];
            let label = seal_label_with_all_extensions(label, Some(&layout), Some(&roster), None).unwrap();
            encode_label_with_all_extensions(&label, Some(&layout), Some(&roster), None, &mut raw).unwrap();
            for offset in [0, CAPACITY - POOL_LABEL_SIZE as u64] {
                member.write_all_at(&raw, offset).unwrap();
            }
            member.sync_all().unwrap();
            None
        };
        let before = digest(&member);
        let normal = request().output().unwrap();
        let full = File::options().write(true).open("/dev/full").unwrap();
        let failed = request().stdout(full).output().unwrap();
        drop(manifest_dir);

        assert_eq!(digest(&member), before);
        assert!(!claim.exists(), "{}", claim.display());
        assert!(!work.path().join("tidefs-offline-pools").exists());
        assert_eq!(normal.status.code(), Some(1), "{normal:?}");
        assert!(normal.stderr.is_empty(), "{normal:?}");
        let report: serde_json::Value = serde_json::from_slice(&normal.stdout).unwrap();
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["owner_required"], true, "{report}");
        if cached {
            assert_eq!(report["cached_import_state"], true, "{report}");
        } else {
            assert_eq!(report["state"], "ACTIVE", "{report}");
        }
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "cached={cached} routing refusal stdout failure: {stderr}");
        assert!(stderr.contains("failed to write live owner routing refusal to stdout"), "{stderr}");
        assert!(failed.stderr.ends_with(&normal.stdout), "{stderr}");
    }
}

#[test]
fn pool_scan_stdout_failure_is_a_cli_error() {
    use tidefs_local_member::{FreshMember, MemberIdentity, LABEL_AREA_BYTES};

    let work = tempfile::tempdir().unwrap();
    let ordinary = work.path().join("ordinary");
    File::create(&ordinary).unwrap().set_len(CAPACITY).unwrap();
    let canonical = work.path().join("canonical");
    drop(
        FreshMember::create_new(
            &canonical,
            MemberIdentity {
                pool: [1; 16],
                member: [2; 16],
            },
            2 * LABEL_AREA_BYTES + 4096,
        )
        .unwrap(),
    );
    let missing = work.path().join("missing");

    for (is_canonical, member) in [(false, &ordinary), (true, &canonical)] {
        for (json, path) in [(false, member), (true, member), (true, &missing)] {
            let scan = || {
                let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
                cmd.args(["pool", "scan"]);
                cmd.args(is_canonical.then_some("--canonical"));
                cmd.args(json.then_some("--json"));
                cmd.arg("--devices").arg(path);
                cmd
            };
            let control = scan().output().unwrap();
            assert_eq!(
                control.status.code(),
                Some(i32::from(path == &missing)),
                "{control:?}"
            );
            assert!(control.stderr.is_empty(), "{control:?}");
            if json {
                let report: serde_json::Value = serde_json::from_slice(&control.stdout).unwrap();
                if path == &missing {
                    assert_eq!(report["ok"], false, "{report}");
                    assert!(report.get("devices").is_none(), "{report}");
                } else {
                    assert_eq!(report["devices"].as_array().unwrap().len(), 1, "{report}");
                }
            } else {
                assert!(
                    String::from_utf8_lossy(&control.stdout).contains(if is_canonical {
                        "roots not checked"
                    } else {
                        "1 device(s) scanned"
                    }),
                    "{control:?}"
                );
            }
            let full = File::options().write(true).open("/dev/full").unwrap();
            let failed = scan().stdout(Stdio::from(full)).output().unwrap();
            let stderr = String::from_utf8_lossy(&failed.stderr);
            assert_eq!(failed.status.code(), Some(1), "{stderr}");
            assert!(
                stderr.contains("tidefsctl pool scan: failed to write stdout:"),
                "{stderr}"
            );
            assert!(!stderr.contains("panicked"), "{stderr}");
            if path == &missing {
                assert!(stderr.contains("missing"), "{stderr}");
            }
        }
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_reports_stdout_failure_without_panicking() {
    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let claim = Path::new("/run/tidefs/import").join(uuid_hex(&pool.uuid));
    let before = members.each_ref().map(|member| digest(member));

    for (name, json, refuses) in [
        (pool.name.as_str(), false, false),
        (pool.name.as_str(), true, false),
        ("other-pool", true, true),
    ] {
        let status = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.args(["pool", "status", name]).args(json.then_some("--json"));
            command.arg("--devices").args(&members);
            command
        };
        let normal = status().output().unwrap();
        assert_eq!(normal.status.code(), Some(i32::from(refuses)), "{normal:?}");
        assert!(normal.stderr.is_empty(), "{normal:?}");
        let error = if json {
            let report: serde_json::Value = serde_json::from_slice(&normal.stdout).unwrap();
            if refuses {
                assert_eq!(report["ok"], false, "{report}");
                assert!(report.get("health").is_none(), "{report}");
                Some(report["error"].as_str().unwrap().to_owned())
            } else {
                assert_eq!(report["state"], "EXPORTED", "{report}");
                None
            }
        } else {
            assert!(String::from_utf8_lossy(&normal.stdout).contains("EXPORTED"), "{normal:?}");
            None
        };

        let full = File::options().write(true).open("/dev/full").unwrap();
        let failed = status().stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("tidefsctl pool status: failed to write stdout:"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        if let Some(error) = error {
            assert!(stderr.contains(&error), "{stderr}");
        }
        assert!(!claim.exists());
    }
    assert_eq!(members.each_ref().map(|member| digest(member)), before);
}

#[test]
fn pool_scan_selects_each_pool_roster_independently() {
    use tidefs_types_pool_label_core::{PoolLabelV1, PoolState, POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE};

    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member");
    let other = work.path().join("other");
    let blank = work.path().join("blank");
    for path in [&member, &other, &blank] {
        File::create(path).unwrap().set_len(CAPACITY).unwrap();
    }
    let write = |path: &Path, label: PoolLabelV1, offset| {
        let roster = [label.device_guid];
        let layout = [0; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
        let label = seal_label_with_all_extensions(label, Some(&layout), Some(&roster), None).unwrap();
        let mut wire = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&label, Some(&layout), Some(&roster), None, &mut wire).unwrap();
        let file = File::options().write(true).open(path).unwrap();
        file.write_all_at(&wire, offset).unwrap();
        file.sync_all().unwrap();
    };
    let mut label = PoolLabelV1::new([1; 16], [2; 16], "selected-pool");
    label.device_count = 1;
    label.device_capacity_bytes = CAPACITY;
    label.topology_generation = 7;
    label.pool_state = PoolState::Exported;
    write(&member, label.clone(), 0);
    label.topology_generation = 8;
    label.pool_state = PoolState::Active;
    let backup = CAPACITY - POOL_LABEL_SIZE as u64;
    write(&member, label.clone(), backup);

    let mut sibling = PoolLabelV1::new([3; 16], [4; 16], "independent-pool");
    sibling.device_count = 1;
    sibling.device_capacity_bytes = CAPACITY;
    sibling.pool_state = PoolState::Exported;
    write(&other, sibling, 0);
    let scan = |paths: &[&Path]| {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "scan", "--json", "--devices"])
            .args(paths)
            .output()
            .unwrap()
    };
    let rows = |paths: &[&Path]| {
        let output = scan(paths);
        assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["devices"]
            .as_array().unwrap().clone()
    };
    let alone = rows(&[&member]);
    assert_eq!(alone[0]["pool_state"], "ACTIVE");
    assert_eq!(alone[0]["topology_generation"], 8);
    for paths in [[member.as_path(), &blank, &other], [other.as_path(), &blank, &member]] {
        let report = rows(&paths);
        assert_eq!(report.len(), paths.len());
        for (row, path) in report.iter().zip(paths) {
            assert_eq!(row["device_path"], path.to_str().unwrap());
            if path == member {
                assert_eq!(*row, alone[0], "unrelated Pool changed the selected label");
            } else if path == blank {
                assert_eq!(row["label_status"], "no label");
            } else {
                assert_eq!(row["pool_name"], "independent-pool");
                assert_eq!(row["pool_state"], "EXPORTED");
            }
        }
    }

    label.pool_guid = [5; 16];
    write(&member, label, backup);
    let refused = scan(&[&other, &member]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert!(report.get("devices").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("redundant labels disagree on Pool identity"), "{error}");
    assert!(error.contains(member.to_str().unwrap()), "{error}");
}

#[test]
fn pool_scan_refusal_identifies_exact_paths() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let work = tempfile::tempdir().unwrap();
    let paths = [
        OsStr::from_bytes(b"member-\x80\nnext"),
        OsStr::from_bytes(b"member-\x81\nnext"),
    ];
    let escaped = [r#""member-\x80\nnext""#, r#""member-\x81\nnext""#];
    let refusal = |paths: &[&OsStr], json| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.current_dir(work.path()).args(["pool", "scan"]);
        if json {
            cmd.arg("--json");
        }
        let output = cmd.arg("--devices").args(paths).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("devices").is_none(), "{report}");
            report["error"].as_str().unwrap().to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(error.lines().count(), 1, "{error:?}");
        error
    };

    for (path, expected) in paths.into_iter().zip(escaped) {
        for json in [false, true] {
            let error = refusal(&[path], json);
            assert!(error.contains(&format!("I/O error on {expected}: open:")), "{error:?}");
        }
    }
    let [first, second] = paths.map(|path| work.path().join(path));
    fs::write(&first, []).unwrap();
    fs::hard_link(&first, &second).unwrap();
    for json in [false, true] {
        let error = refusal(&paths, json);
        assert!(error.contains(&format!("{} and {} name the same Pool member backing", escaped[0], escaped[1])), "{error:?}");
    }
    assert_eq!(fs::metadata(&first).unwrap().len(), 0);
}

#[test]
fn pool_scan_text_keeps_each_identity_on_one_line() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let work = tempfile::tempdir().unwrap();
    let named = PathBuf::from("line\n  device_index=99");
    let name = "pool\r\n  pool_state=ACTIVE\t\u{1b}";
    File::create(work.path().join(&named)).unwrap().set_len(CAPACITY).unwrap();
    PoolCreator::create_pool(&[work.path().join(&named)], &PoolCreateConfig {
        pool_name: name.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None,
        clustered: false,
    }).unwrap();
    let blanks = [
        OsStr::from_bytes(b"byte-\x80"),
        OsStr::from_bytes(b"byte-\x81"),
        OsStr::new("byte-�"),
        OsStr::new("\"byte-\\x80\""),
    ];
    for path in blanks {
        fs::write(work.path().join(path), []).unwrap();
    }
    let scan = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.current_dir(work.path()).args(["pool", "scan"]);
        cmd
    };
    let output = scan().arg("--devices").arg(&named).args(blanks).output().unwrap();
    assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let fields = text.lines().filter(|line| line.starts_with("device: ")).collect::<Vec<_>>();
    assert_eq!(fields, [
        r#"device: "line\n  device_index=99""#,
        r#"device: "byte-\x80""#,
        r#"device: "byte-\x81""#,
        "device: byte-�",
        r#"device: "\"byte-\\x80\"""#,
    ], "{text:?}");
    assert!(text.lines().any(|line| line == r#"  pool_name="pool\r\n  pool_state=ACTIVE\t\u{1b}""#), "{text:?}");
    assert!(!text.lines().any(|line| matches!(line, "  device_index=99" | "  pool_state=ACTIVE")), "{text:?}");
    assert!(!text.contains(['\r', '\t', '\u{1b}']), "{text:?}");

    let output = scan().args(["--json", "--devices"]).arg(&named).output().unwrap();
    assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["devices"][0]["device_path"], named.to_str().unwrap());
    assert_eq!(report["devices"][0]["pool_name"], name);
}

#[test]
fn pool_scan_reports_a_truncated_label_instead_of_blank_media() {
    use tidefs_types_pool_label_core::{POOL_LABEL_MAGIC, POOL_LABEL_V1_EXT_WIRE_SIZE, POOL_LABEL_V1_VERSION};

    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("member");
    let scan = |json| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "scan"]);
        if json {
            cmd.arg("--json");
        }
        cmd.arg("--devices").arg(&path).output().unwrap()
    };
    let entry = || {
        let output = scan(true);
        assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["devices"][0].clone()
    };
    for bytes in [&[][..], &POOL_LABEL_MAGIC[..3], &[0; 32]] {
        fs::write(&path, bytes).unwrap();
        assert_eq!(entry()["label_status"], "no label");
    }

    let mut raw = [0; POOL_LABEL_V1_EXT_WIRE_SIZE - 1];
    raw[..4].copy_from_slice(&POOL_LABEL_MAGIC);
    raw[4..8].copy_from_slice(&POOL_LABEL_V1_VERSION.to_le_bytes());
    let diagnostic = "invalid TideFS label at offset 0: buffer too small for label";
    for len in [4, 7, 8, raw.len()] {
        fs::write(&path, &raw[..len]).unwrap();
        let report = entry();
        assert_eq!(report["label_status"], diagnostic, "{report}");
        assert_eq!(report["label_valid"], false, "{report}");
        assert!(report["pool_guid"].is_null() && report["pool_name"].is_null(), "{report}");
        assert_eq!(report["device_path"], path.to_str().unwrap(), "{report}");
    }
    let text = scan(false);
    assert!(text.status.success() && text.stderr.is_empty(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains(path.to_str().unwrap()) && text.contains(diagnostic), "{text}");
    assert_eq!(fs::read(&path).unwrap(), raw);

    let later = POOL_LABEL_V1_VERSION + 1;
    raw[4..8].copy_from_slice(&later.to_le_bytes());
    fs::write(&path, &raw[..8]).unwrap();
    let output = scan(true);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("devices").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(&format!("unsupported label version {later}")), "{report}");
    assert!(error.contains(path.to_str().unwrap()) && error.contains("offset 0"), "{report}");
}

#[test]
fn pool_scan_reports_invalid_utf8_names_without_masking_a_valid_copy() {
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("member");
    File::create(&path).unwrap().set_len(CAPACITY).unwrap();
    let name = "tidé";
    PoolCreator::create_pool(std::slice::from_ref(&path), &PoolCreateConfig {
        pool_name: name.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None,
        clustered: false,
    }).unwrap();
    let file = File::options().read(true).write(true).open(&path).unwrap();
    let mut raw = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut raw, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&raw).unwrap().unwrap();
    let mut label = decode_label(&raw).unwrap();
    label.pool_name[0] = 0xff;
    let sealed = seal_label_with_all_extensions(label, Some(&layout), None, None).unwrap();
    encode_label_with_all_extensions(&sealed, Some(&layout), None, None, &mut raw).unwrap();

    let scan = |json| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "scan"]);
        if json {
            cmd.arg("--json");
        }
        let output = cmd.arg("--devices").arg(&path).output().unwrap();
        assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let entry = || serde_json::from_str::<serde_json::Value>(&scan(true)).unwrap()["devices"][0].clone();
    let backup = CAPACITY - POOL_LABEL_SIZE as u64;
    file.write_all_at(&raw, 0).unwrap();
    file.sync_all().unwrap();
    let fallback = entry();
    assert_eq!(fallback["label_valid"], true, "{fallback}");
    assert_eq!(fallback["pool_name"], name, "{fallback}");

    file.write_all_at(&raw, backup).unwrap();
    file.write_all_at(&vec![0; POOL_LABEL_SIZE], 0).unwrap();
    file.sync_all().unwrap();
    let before = digest(&path);
    let invalid = entry();
    let diagnostic = format!("invalid TideFS label at offset {backup}: Pool name is not valid UTF-8");
    assert_eq!(invalid["label_valid"], false, "{invalid}");
    assert!(invalid["pool_name"].is_null() && invalid["pool_guid"].is_null(), "{invalid}");
    assert_eq!(invalid["device_path"], path.to_str().unwrap(), "{invalid}");
    assert_eq!(invalid["label_status"], diagnostic, "{invalid}");
    let text = scan(false);
    assert!(text.contains(path.to_str().unwrap()) && text.contains(&diagnostic), "{text}");
    assert_eq!(digest(&path), before);
}

#[test]
fn pool_scan_refuses_invalid_topology_roster_evidence() {
    let work = tempfile::tempdir().unwrap();
    let (members, _, _) = fixture(work.path(), false);
    let scan = |json| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.args(["pool", "scan"]);
        if json {
            command.arg("--json");
        }
        command.arg("--devices").args(&members).output().unwrap()
    };
    let healthy = scan(true);
    assert!(healthy.status.success(), "{healthy:?}");

    let file = File::options().read(true).write(true).open(&members[1]).unwrap();
    let start = POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET as u64;
    let checksum = POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE
        + members.len() * POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE;
    for offset in [0, CAPACITY - POOL_LABEL_SIZE as u64] {
        // The base label and the other copy remain valid in every case.
        let mut original = vec![0; checksum + POOL_LABEL_TOPOLOGY_ROSTER_V1_CHECKSUM_SIZE];
        file.read_exact_at(&mut original, offset + start).unwrap();
        let mut bad_checksum = original.clone();
        bad_checksum[checksum] ^= 1;
        let mut bad_header = original.clone();
        bad_header[20..24].fill(0); // Empty roster is invalid before checksum validation.
        let mut duplicate = original.clone();
        let first = POOL_LABEL_TOPOLOGY_ROSTER_V1_HEADER_SIZE;
        let second = first + POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE;
        duplicate.copy_within(first..second, second);
        let seal = blake3::hash(&duplicate[..checksum]);
        duplicate[checksum..].copy_from_slice(seal.as_bytes());
        let mut unsupported = original.clone();
        unsupported[8..10].copy_from_slice(&127u16.to_le_bytes());
        for (roster, detail) in [
            (bad_checksum, "topology roster checksum mismatch"),
            (bad_header, "bad topology roster"),
            (duplicate, "duplicate topology roster device GUID"),
            (unsupported, "unsupported topology roster version 127"),
        ] {
            file.write_all_at(&roster, offset + start).unwrap();
            file.sync_all().unwrap();
            let before = members.each_ref().map(|member| digest(member));
            let diagnostic = format!("{detail} on {} at label offset {offset}", members[1].display());

            let text = scan(false);
            assert_eq!(text.status.code(), Some(1), "{text:?}");
            assert!(text.stdout.is_empty(), "{text:?}");
            assert!(String::from_utf8_lossy(&text.stderr).contains(&diagnostic), "{text:?}");

            let json = scan(true);
            assert_eq!(json.status.code(), Some(1), "{json:?}");
            assert!(json.stderr.is_empty(), "{json:?}");
            let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["operation"], "scan", "{report}");
            assert!(report.get("devices").is_none(), "{report}");
            assert_eq!(report["error"], diagnostic, "{report}");
            assert_eq!(members.each_ref().map(|member| digest(member)), before);
        }
        file.write_all_at(&original, offset + start).unwrap();
        file.sync_all().unwrap();
        assert_eq!(scan(true).stdout, healthy.stdout);
    }
}

#[test]
fn pool_scan_locates_invalid_lifecycle_and_evacuation_evidence() {
    let work = tempfile::tempdir().unwrap();
    let (members, guids, _) = fixture(work.path(), false);
    let scan = |json| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.args(["pool", "scan"]);
        if json {
            command.arg("--json");
        }
        command.arg("--devices").args(&members).output().unwrap()
    };
    let healthy = scan(true);
    assert!(healthy.status.success(), "{healthy:?}");
    let file = File::options().read(true).write(true).open(&members[1]).unwrap();
    let lifecycle_offset = POOL_LABEL_TOPOLOGY_ROSTER_V1_OFFSET
        + POOL_LABEL_TOPOLOGY_ROSTER_V1_MIN_WIRE_SIZE
        + POOL_LABEL_TOPOLOGY_ROSTER_V1_MEMBER_SIZE;
    for offset in [0, CAPACITY - POOL_LABEL_SIZE as u64] {
        let mut original = vec![0; POOL_LABEL_SIZE];
        file.read_exact_at(&mut original, offset).unwrap();
        let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
        let label = decode_label(&original).unwrap();
        let clear = PoolLifecycleRecordV1::new(
            1, label.topology_generation, PoolLifecycleKindV1::Clear, &[],
        ).unwrap();
        let sealed = seal_label_with_all_extensions(label, Some(&layout), Some(&guids), Some(clear))
            .unwrap();
        let mut bad_lifecycle = original.clone();
        encode_label_with_all_extensions(
            &sealed, Some(&layout), Some(&guids), Some(clear), &mut bad_lifecycle,
        ).unwrap();
        let lifecycle_end = lifecycle_offset + POOL_LABEL_LIFECYCLE_V1_MIN_WIRE_SIZE;
        bad_lifecycle[lifecycle_end - 1] ^= 1;

        let mut bad_evacuation = original.clone();
        let extension = &mut bad_evacuation[lifecycle_offset..];
        // Recognized V1 header with zero records and a deliberately bad checksum.
        extension[..8].copy_from_slice(b"TFSEVAC1");
        extension[8..12].copy_from_slice(&1u32.to_le_bytes());
        let checksum = blake3::hash(&extension[..16]);
        extension[16..48].copy_from_slice(checksum.as_bytes());
        extension[16] ^= 1;

        for (raw, reason) in [
            (bad_lifecycle, "Pool lifecycle checksum mismatch"),
            (bad_evacuation, "completed evacuation extension checksum mismatch"),
        ] {
            file.write_all_at(&raw, offset).unwrap();
            file.sync_all().unwrap();
            let before = members.each_ref().map(|member| digest(member));
            let diagnostic = format!("{reason} on {} at label offset {offset}", members[1].display());
            let text = scan(false);
            assert_eq!(text.status.code(), Some(1), "{text:?}");
            assert!(text.stdout.is_empty(), "{text:?}");
            assert!(String::from_utf8_lossy(&text.stderr).contains(&diagnostic), "{text:?}");
            let json = scan(true);
            assert_eq!(json.status.code(), Some(1), "{json:?}");
            assert!(json.stderr.is_empty(), "{json:?}");
            let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["operation"], "scan", "{report}");
            assert!(report.get("devices").is_none(), "{report}");
            assert_eq!(report["error"], diagnostic, "{report}");
            assert_eq!(members.each_ref().map(|member| digest(member)), before);
        }
        file.write_all_at(&original, offset).unwrap();
        file.sync_all().unwrap();
        assert_eq!(scan(true).stdout, healthy.stdout);
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn discovery_refuses_disagreeing_fallback_rosters() {
    let work = tempfile::tempdir().unwrap();
    let (members, guids, pool) = fixture(work.path(), false);
    let status = |paths: &[PathBuf]| {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "status", &pool.name, "--json", "--devices"])
            .args(paths)
            .output()
            .unwrap()
    };
    for (paths, health) in [(&members[..], "ONLINE"), (&members[..1], "DEGRADED")] {
        let output = status(paths);
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["health"], health, "{report}");
    }

    let file = File::options().read(true).write(true).open(&members[1]).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let label = decode_label(&original).unwrap();
    // Both alternatives preserve the selected member's own durable index,
    // full GUID, generation and declared count, but not the common roster.
    let competing_roster = [[0xF1; 16], guids[1]];
    let backup_offset = CAPACITY - POOL_LABEL_SIZE as u64;
    let claim_name = uuid_hex(&pool.uuid);
    let claim = Path::new("/run/tidefs/import").join(claim_name);
    for roster in [Some(competing_roster.as_slice()), None] {
        let sealed = seal_label_with_all_extensions(label.clone(), Some(&layout), roster, None)
            .unwrap();
        let mut raw = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&sealed, Some(&layout), roster, None, &mut raw).unwrap();
        file.write_all_at(&raw, backup_offset).unwrap();
        file.sync_all().unwrap();
        // The intact primary family still takes precedence over one staged copy.
        let predecessor = status(&members);
        assert!(predecessor.status.success(), "{predecessor:?}");
        let report: serde_json::Value = serde_json::from_slice(&predecessor.stdout).unwrap();
        assert_eq!(report["health"], "ONLINE", "{report}");

        file.write_all_at(&raw, 0).unwrap();
        file.sync_all().unwrap();
        let before = members.each_ref().map(|member| digest(member));

        let scan = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "scan", "--json", "--devices"])
            .args(&members)
            .output()
            .unwrap();
        for output in [scan, status(&members)] {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("devices").is_none(), "{report}");
            assert!(report.get("health").is_none(), "{report}");
            let error = report["error"].as_str().unwrap();
            assert!(error.contains("fallback Pool topology rosters disagree"), "{report}");
            for path in &members {
                assert!(error.contains(path.to_str().unwrap()), "{report}");
            }
        }
        assert_eq!(members.each_ref().map(|member| digest(member)), before);
        assert!(!claim.exists(), "{}", claim.display());
        file.write_all_at(&original, 0).unwrap();
        file.write_all_at(&original, backup_offset).unwrap();
        file.sync_all().unwrap();
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_keeps_the_pool_name_on_one_text_line() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member");
    File::create(&member).unwrap().set_len(CAPACITY).unwrap();
    let name = "tank\n  health:      DEGRADED\t";
    let config = PoolCreateConfig {
        pool_name: name.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None,
        clustered: false,
    };
    let created = PoolCreator::create_pool(std::slice::from_ref(&member), &config).unwrap();
    let claim = Path::new("/run/tidefs/import").join(uuid_hex(&created.pool_guid));
    let before = digest(&member);
    let status = |json| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "status", name]);
        if json {
            cmd.arg("--json");
        }
        let output = cmd.arg("--devices").arg(&member).output().unwrap();
        assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
        output.stdout
    };
    let text = String::from_utf8(status(false)).unwrap();
    assert_eq!(text.lines().next(), Some(r#"pool: "tank\n  health:      DEGRADED\t""#), "{text:?}");
    assert_eq!(text.lines().filter(|line| line.starts_with("  health:")).collect::<Vec<_>>(), ["  health:      ONLINE"]);
    let report: serde_json::Value = serde_json::from_slice(&status(true)).unwrap();
    assert_eq!(report["pool_name"], name);
    assert_eq!(report["health"], "ONLINE");
    assert!(!claim.exists(), "{}", claim.display());
    assert_eq!(digest(&member), before);
}

#[test]
fn offline_integrity_setup_failure_uses_the_requested_format() {
    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let blocked = work.path().join("blocked");
    File::create(&blocked).unwrap();
    let expected_path = blocked.join("tidefs-offline-pools").join(uuid_hex(&pool.uuid));
    let before = members.each_ref().map(|member| digest(member));

    for (json, full_stdout) in [(true, false), (false, false), (true, true)] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.env("TMPDIR", &blocked)
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args(["pool", "integrity-check", &pool.name]);
        if json {
            cmd.arg("--json");
        }
        if full_stdout {
            cmd.stdout(File::options().write(true).open("/dev/full").unwrap());
        }
        let output = cmd.arg("--devices").args(&members).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        let error = if json && !full_stdout {
            assert!(output.stderr.is_empty(), "expected JSON refusal on stdout: {output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["pool"], pool.name, "{report}");
            assert_eq!(report["pass"], false, "{report}");
            assert_eq!(report["state_source"], "offline-explicit-devices", "{report}");
            assert_eq!(report["inspection_state"], "read-only", "{report}");
            assert_eq!(report["device_count"], 2, "{report}");
            assert!(report.get("pool_uuid").is_none(), "{report}");
            report["error"].as_str().unwrap().to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            if full_stdout {
                assert!(stderr.contains("failed to write stdout: No space left on device"), "{stderr}");
                assert!(!stderr.contains("panicked"), "{stderr}");
                assert!(!stderr.contains("(completed)"), "{stderr}");
            }
            stderr.into_owned()
        };
        assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
        assert!(error.contains(expected_path.to_str().unwrap()), "{error}");
    }
    assert!(!Path::new("/run/tidefs/import").join(uuid_hex(&pool.uuid)).exists());
    assert_eq!(members.each_ref().map(|member| digest(member)), before);
}

#[test]
#[ignore = "requires an isolated Linux guest with cc and a writable /run/tidefs"]
fn offline_integrity_reports_both_filesystem_and_claim_release_failures() {
    let work = tempfile::tempdir().unwrap();
    let name = "integrity-claim-release";
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let ctl = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32));
        command
    };
    let created = ctl().args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let created = ctl().args(["filesystem", "create", &format!("{name}/data"), "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let library = import_claim_unlink_fault(work.path());
    let before = digest(&member);

    for (json, fail_release) in [(true, false), (true, true), (false, true)] {
        let mut command = ctl();
        command.args(["pool", "integrity-check", name, "--dataset", "missing"]);
        if json {
            command.arg("--json");
        }
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        let output = command.arg("--devices").arg(&member).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        if fail_release {
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap();
        } else {
            assert!(!claim.exists());
        }
        assert_eq!(digest(&member), before);
        let error = if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["pass"], false, "{report}");
            assert!(report.get("verifier").is_none() && report.get("pool_uuid").is_none(), "{report}");
            report["error"].as_str().unwrap().to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        };
        assert!(error.contains("absent from the canonical catalog"), "{error}");
        assert_eq!(error.contains("release import lock"), fail_release, "{error}");
    }
}

#[test]
#[ignore = "requires /dev/full and writable TideFS runtime directories"]
fn offline_dataset_inventory_reports_stdout_failures() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    File::create_new(&member).unwrap().set_len(64 << 20).unwrap();
    let name = "inventory-stdout";
    let filesystem = format!("{name}/files");
    let volume = format!("{name}/disk");
    let ctl = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command
            .env("TMPDIR", work.path())
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32));
        command
    };
    let created = ctl()
        .args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    for args in [
        &["filesystem", "create", filesystem.as_str()][..],
        &["volume", "create", volume.as_str(), "--size", "1MiB"][..],
    ] {
        let output = ctl().args(args).arg("--devices").arg(&member).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let before = digest(&member);
    let absent = work.path().join("missing.img");
    for (kind, expected) in [
        ("dataset", &[volume.as_str(), filesystem.as_str()][..]),
        ("filesystem", &[filesystem.as_str()][..]),
        ("volume", &[volume.as_str()][..]),
    ] {
        for (json, device) in [(true, &member), (false, &member), (true, &absent)] {
            let list = || {
                let mut command = ctl();
                command.args([kind, "list", "--pool", name])
                    .args(json.then_some("--json")).arg("--devices").arg(device);
                command
            };
            let control = list().output().unwrap();
            assert!(control.stderr.is_empty(), "{control:?}");
            let reason = if device == &absent {
                assert_eq!(control.status.code(), Some(1), "{control:?}");
                let report: serde_json::Value = serde_json::from_slice(&control.stdout).unwrap();
                let reason = report["error"].as_str().unwrap();
                assert!(reason.contains("label scan failed"), "{report}");
                assert_eq!(report, serde_json::json!({"ok": false, "command": format!("{kind} list"), "operation": "list", "error": reason}));
                Some(reason.to_owned())
            } else {
                assert!(control.status.success(), "{control:?}");
                if json {
                    let report: serde_json::Value = serde_json::from_slice(&control.stdout).unwrap();
                    assert_eq!(report["pool"], name);
                    let mut names: Vec<_> = report["items"].as_array().unwrap().iter()
                        .map(|row| row["name"].as_str().unwrap()).collect();
                    names.sort_unstable();
                    assert_eq!(names, expected, "{report}");
                } else {
                    let rows = String::from_utf8_lossy(&control.stdout);
                    for target in [volume.as_str(), filesystem.as_str()] {
                        assert_eq!(rows.contains(target), expected.contains(&target), "{rows}");
                    }
                }
                None
            };
            let full = File::options().write(true).open("/dev/full").unwrap();
            let output = list().stdout(Stdio::from(full)).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{kind}: {stderr}");
            assert!(stderr.contains(&format!("tidefsctl {kind} list: failed to write stdout:")), "{stderr}");
            assert!(stderr.contains("No space left on device") && !stderr.contains("panicked"), "{stderr}");
            if let Some(reason) = reason {
                assert!(stderr.contains(&reason), "{stderr}");
            }
            assert!(!claim.exists(), "{}", claim.display());
            assert_eq!(digest(&member), before);
        }
    }
}

#[test]
#[ignore = "requires cc, an isolated writable /run/tidefs, and TIDEFS_TEST_NAMED_PACK_MOUNT on fs-verity ext4"]
fn offline_dataset_inventory_preserves_catalog_and_claim_release_failures() {
    use std::os::unix::fs::DirBuilderExt;
    use tidefs_dataset_catalog::{DatasetFlags, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let backing = tempfile::tempdir_in(std::env::var_os("TIDEFS_TEST_NAMED_PACK_MOUNT").expect("fs-verity mount")).unwrap();
    let packs = backing.path().join("packs");
    let detached = backing.path().join("detached");
    fs::DirBuilder::new().mode(0o700).create(&packs).unwrap();
    let member = work.path().join("member.img");
    File::create_new(&member).unwrap().set_len(64 << 20).unwrap();
    let name = "inventory-claim-release";
    let members = std::slice::from_ref(&member);
    let pool = PoolCreator::create_pool(members, &PoolCreateConfig {
        pool_name: name.into(), pool_guid: None, redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None, clustered: false,
    }).unwrap();
    let claim = Path::new("/run/tidefs/import").join(uuid_hex(&pool.pool_guid));
    {
        let metadata = work.path().join("fixture-runtime");
        fs::create_dir(&metadata).unwrap();
        let mut runtime = PoolRuntime::open_block_devices(
            &metadata, members, name, PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        runtime.configure_named_pack_directory(&packs).unwrap();
        let id = runtime.next_named_dataset_id().unwrap();
        runtime.create_volume("data", id, 4 << 20, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        runtime.pool_mut().sync_all().unwrap();
    }

    let before = digest(&member);
    let library = import_claim_unlink_fault(work.path());
    let list = |kind, json, fault| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TMPDIR", work.path()).args([kind, "list", "--pool", name, "--devices"]).arg(&member);
        if json {
            command.arg("--json");
        }
        if fault {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        let output = command.output().unwrap();
        if fault {
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap();
        } else {
            assert!(!claim.exists());
        }
        output
    };
    let refused = |kind, json, output: std::process::Output| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = report["error"].as_str().unwrap();
            assert_eq!(report, serde_json::json!({"ok": false, "command": format!("{kind} list"), "operation": "list", "error": error}));
            error.to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        }
    };
    fs::rename(&packs, &detached).unwrap();
    let catalog_error = refused("dataset", true, list("dataset", true, false));
    assert!(catalog_error.starts_with("read-only Pool open failed:") && catalog_error.contains("named pack I/O"), "{catalog_error}");
    for (kind, json) in [("dataset", true), ("filesystem", true), ("volume", false)] {
        let both = refused(kind, json, list(kind, json, true));
        assert!(both.contains(&catalog_error) && both.contains("release import lock"), "expected both errors: {both}");
    }
    fs::rename(&detached, &packs).unwrap();
    let release_only = refused("dataset", true, list("dataset", true, true));
    assert!(release_only.contains("release import lock") && !release_only.contains("read-only Pool open failed"), "{release_only}");
    let retry = list("dataset", true, false);
    assert!(retry.status.success(), "{retry:?}");
    let rows: serde_json::Value = serde_json::from_slice(&retry.stdout).unwrap();
    assert_eq!(rows["items"].as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows["items"][0]["name"], format!("{name}/data"));
    assert_eq!(digest(&member), before);
}

#[test]
#[ignore = "requires /dev/full, cc, and an isolated writable /run/tidefs"]
fn offline_integrity_retains_completed_verdict_after_failed_claim_release() {
    let work = tempfile::tempdir().unwrap();
    let name = "integrity-completed-release";
    let member = work.path().join("member.img");
    File::create_new(&member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let ctl = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32));
        command
    };
    let created = ctl()
        .args([
            "pool",
            "create",
            name,
            "--no-mount",
            "--file-devices",
            "--json",
            "--devices",
        ])
        .arg(&member)
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let created = ctl()
        .args([
            "filesystem",
            "create",
            &format!("{name}/data"),
            "--json",
            "--devices",
        ])
        .arg(&member)
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let library = import_claim_unlink_fault(work.path());
    let before = digest(&member);
    let check = |json: bool, fail_release: bool, full_stdout: bool| {
        let mut command = ctl();
        command.args(["pool", "integrity-check", name, "--dataset", "data"]);
        command.args(json.then_some("--json"));
        if fail_release {
            command
                .env("LD_PRELOAD", &library)
                .env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        if full_stdout {
            command.stdout(File::options().write(true).open("/dev/full").unwrap());
        }
        let output = command.arg("--devices").arg(&member).output().unwrap();
        if fail_release {
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap(); // Only this test's exact disposable claim.
        } else {
            assert!(!claim.exists(), "{}", claim.display());
        }
        assert_eq!(digest(&member), before);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(i32::from(fail_release || full_stdout)),
            "{stderr}"
        );
        output
    };

    let clean = check(true, false, false);
    let clean: serde_json::Value = serde_json::from_slice(&clean.stdout).unwrap();
    assert_eq!(clean["pass"], true, "{clean}");
    assert_eq!(clean["dataset_path"], "data", "{clean}");
    assert_eq!(clean["pool_uuid"].as_str().unwrap().replace('-', ""), uuid);
    assert!(clean["verifier"]["selected_root"].is_object(), "{clean}");
    assert!(clean.get("claim_release_error").is_none());

    let failed = check(true, true, false);
    for line in String::from_utf8_lossy(&failed.stderr).lines() {
        assert_eq!(line, "recovery: policy=read-only skips commit_group journal recovery");
    }
    let failed: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(failed["pass"], false, "{failed}");
    assert_eq!(
        failed["integrity_pass"], true,
        "completed integrity findings lost: {failed}"
    );
    assert!(failed["claim_release_error"]
        .as_str()
        .unwrap()
        .contains("release import lock"));
    for field in ["pool_uuid", "dataset_path", "verifier"] {
        assert_eq!(failed[field], clean[field], "{field}: {failed}");
    }

    let failed = check(false, true, false);
    let text = std::str::from_utf8(&failed.stdout).unwrap();
    assert!(
        text.contains("scope:         filesystem dataset 'data'"),
        "{text}"
    );
    assert!(text.contains("pass:          no"), "{text}");
    assert!(text.contains("integrity:     pass (completed)"), "{text}");
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("release import lock"),
        "{failed:?}"
    );
    for (json, fail_release) in [(true, false), (false, false), (true, true), (false, true)] {
        let output = check(json, fail_release, true);
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("failed to write stdout: No space left on device"),
            "{stderr}"
        );
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert!(
            stderr.contains("pool integrity-check: integrity-completed-release"),
            "{stderr}"
        );
        assert!(
            stderr.contains(clean["pool_uuid"].as_str().unwrap()),
            "{stderr}"
        );
        assert!(
            stderr.contains("scope:         filesystem dataset 'data'"),
            "{stderr}"
        );
        assert!(stderr.contains("verifier:      "), "{stderr}");
        assert_eq!(
            stderr.matches("release import lock").count(),
            usize::from(fail_release),
            "{stderr}"
        );
        let verdict = if fail_release { "no" } else { "yes" };
        assert!(
            stderr.contains(&format!("pass:          {verdict}")),
            "{stderr}"
        );
    }
    let retried = check(true, false, false);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&retried.stdout).unwrap()["pass"],
        true
    );
}

#[test]
#[ignore = "requires an isolated Linux guest with cc and a writable /run/tidefs"]
fn offline_dataset_get_reports_read_and_claim_release_failures() {
    let work = tempfile::tempdir().unwrap();
    let library = import_claim_unlink_fault(work.path());
    for (kind, property) in [("filesystem", "access.readonly"), ("volume", "space.capacity")] {
        let name = format!("{kind}-get-claim-release");
        let target = format!("{name}/data");
        let missing = format!("{name}/missing");
        let member = work.path().join(format!("{kind}.img"));
        File::create_new(&member).unwrap().set_len(64 << 20).unwrap();
        let ctl = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
                .env("TMPDIR", work.path());
            command
        };
        let created = ctl().args(["pool", "create", &name, "--no-mount", "--file-devices", "--json", "--devices"])
            .arg(&member).output().unwrap();
        assert!(created.status.success(), "{created:?}");
        let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        let claim = Path::new("/run/tidefs/import").join(uuid);
        let mut create = ctl();
        create.args([kind, "create", &target]);
        if kind == "volume" {
            create.args(["--size", "8MiB"]);
        }
        let created = create.arg("--devices").arg(&member).output().unwrap();
        assert!(created.status.success(), "{created:?}");
        let before = digest(&member);
        let surface = format!("{kind} get");
        let get = |dataset: &str, json: bool, fail_release: bool| {
            assert!(!claim.exists(), "{}", claim.display());
            let mut command = ctl();
            command.args([kind, "get", dataset, property, "--devices"]).arg(&member);
            if json {
                command.arg("--json");
            }
            if fail_release {
                command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
            }
            let output = command.output().unwrap();
            if fail_release {
                assert!(fs::symlink_metadata(&claim).unwrap().is_file());
                fs::remove_file(&claim).unwrap();
            } else {
                assert!(!claim.exists());
            }
            assert_eq!(digest(&member), before);
            output
        };
        let refused = |output: std::process::Output, json: bool| {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            if !json {
                assert!(output.stdout.is_empty(), "{output:?}");
                return String::from_utf8(output.stderr).unwrap();
            }
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = report["error"].as_str().unwrap();
            assert_eq!(report, serde_json::json!({"ok": false, "command": surface, "operation": "get", "error": error}));
            error.to_owned()
        };
        let missing_error = refused(get(&missing, true, false), true);
        if kind == "volume" {
            assert_eq!(missing_error, "dataset not found in catalog");
        } else {
            assert!(missing_error.contains("absent from the canonical catalog"), "{missing_error}");
        }
        for json in [true, false] {
            let error = refused(get(&missing, json, true), json);
            assert!(error.contains(&missing_error) && error.contains("release import lock"), "{error}");
        }
        let release_error = refused(get(&target, true, true), true);
        assert!(release_error.contains("release import lock"), "{release_error}");
        let success = get(&target, true, false);
        assert!(success.status.success(), "{success:?}");
        let row: serde_json::Value = serde_json::from_slice(&success.stdout).unwrap();
        assert_eq!(row["value"], if kind == "volume" { serde_json::json!(8 << 20) } else { serde_json::json!(false) });
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with cc and a writable /run/tidefs"]
fn offline_strategy_inspection_reports_read_and_claim_release_failures() {
    let work = tempfile::tempdir().unwrap();
    let name = "strategy-claim-release";
    let target = format!("{name}/selected");
    let member = work.path().join("member.img");
    File::create_new(&member).unwrap().set_len(64 << 20).unwrap();
    let key = "TIDEFS_ROOT_AUTHENTICATION_KEY_HEX";
    let ctl = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env(key, "42".repeat(32)).env("TMPDIR", work.path());
        command
    };
    let created = ctl().args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let created = ctl().args(["filesystem", "create", &target, "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");

    let library = import_claim_unlink_fault(work.path());
    let before = digest(&member);
    let inspect = |list, wrong_key, fail_release| {
        assert!(!claim.exists(), "{}", claim.display());
        let mut command = ctl();
        command.args(["filesystem", "set-strategy", &target]);
        if list {
            command.arg("--list");
        }
        if wrong_key {
            command.env(key, "43".repeat(32));
        }
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        let output = command.arg("--devices").arg(&member).output().unwrap();
        if fail_release {
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap();
        }
        assert!(!claim.exists());
        assert_eq!(digest(&member), before);
        output
    };
    let refusal = |output: std::process::Output| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    for list in [true, false] {
        let only_read = refusal(inspect(list, true, false));
        let read_error = only_read.lines().last().unwrap()
            .strip_prefix("tidefsctl filesystem set-strategy: ").unwrap();
        assert!(read_error.contains("root authentication"), "{read_error}");
        let both = refusal(inspect(list, true, true));
        assert!(both.contains(read_error) && both.contains("release import lock"), "{both}");
    }
    let release = refusal(inspect(true, false, true));
    assert!(release.contains("release import lock"), "{release}");
    let clean = inspect(true, false, false);
    assert!(clean.status.success(), "{clean:?}");
    assert_eq!(clean.stdout, b"filesystem 'selected' has no feature flags enabled\n");

    let edit = |args: &[&str]| {
        assert!(!claim.exists());
        let output = ctl().arg("filesystem").arg(args[0]).arg(&target).args(&args[1..])
            .arg("--devices").arg(&member)
            .env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim)
            .output().unwrap();
        assert!(fs::symlink_metadata(&claim).unwrap().is_file(), "{output:?}");
        fs::remove_file(&claim).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let scan = ctl().args(["pool", "scan", "--json", "--devices"]).arg(&member).output().unwrap();
        assert!(scan.status.success(), "{scan:?}");
        let scan: serde_json::Value = serde_json::from_slice(&scan.stdout).unwrap();
        assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED", "{scan}");
        output
    };
    let stamp = || (digest(&member), fs::metadata(&member).unwrap().modified().unwrap());
    for (args, noop, probe, feature) in [
        (&["set", "access.atime=off"][..], &["set", "access.atime=off"][..], &["get", "access.atime", "--json"][..], None),
        (
            &["set-strategy", "--enable", "org.tidefs:posix_acl"][..],
            &["set-strategy", "--enable", "org.tidefs:xattr_support", "--disable", "org.tidefs:xattr_support"][..],
            &["set-strategy", "--list"][..],
            Some("org.tidefs:posix_acl"),
        ),
        (&["upgrade"][..], &["upgrade"][..], &["set-strategy", "--list"][..], Some("org.tidefs:xattr_support")),
    ] {
        let committed = refusal(edit(args));
        assert!(committed.contains(&format!("filesystem {} committed", args[0])), "{committed}");
        assert!(committed.contains("Pool labels verified as Exported") && committed.contains("release import claim"), "{committed}");
        assert!(!committed.contains("Pool export failed"), "{committed}");
        let probe = ctl().arg("filesystem").arg(probe[0]).arg(&target).args(&probe[1..])
            .arg("--devices").arg(&member).output().unwrap();
        assert!(probe.status.success(), "{probe:?}");
        if let Some(feature) = feature {
            assert!(String::from_utf8_lossy(&probe.stdout).contains(feature), "{probe:?}");
        } else {
            let report: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
            assert_eq!(report["value"], false, "{report}");
        }

        let before = stamp();
        let unchanged = refusal(edit(noop));
        assert!(unchanged.contains("no filesystem change needed") && unchanged.contains("release read-only import claim"), "{unchanged}");
        assert!(!unchanged.contains("committed") && !unchanged.contains("labels verified"), "{unchanged}");
        assert_eq!(stamp(), before);
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with cc and a writable /run/tidefs"]
fn offline_extract_preserves_failures_and_withholds_output_until_claim_release() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let name = "extract-claim-release";
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let members = std::slice::from_ref(&member);
    let saved = b"saved\x00\xff bytes";
    let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("fixture-root"), members, name, PoolRedundancyPolicy::default(),
        StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]),
        RecoveryPolicy::default(),
    ).unwrap();
    filesystem.create_file("/file", 0o644).unwrap();
    filesystem.write_file("/file", 0, saved).unwrap();
    filesystem.sync_all().unwrap();
    filesystem.create_snapshot("saved").unwrap();
    filesystem.close_mounted().unwrap();

    let library = import_claim_unlink_fault(work.path());
    let output_dir = work.path().join("output");
    fs::create_dir(&output_dir).unwrap();
    let destination = output_dir.join("recovered");
    let target = format!("{name}@saved");
    let before = digest(&member);
    let extract = |path, named, fail_release| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32));
        command.args(["snapshot", "extract", &target, path, "--devices"]).arg(&member);
        if named {
            command.arg("--output").arg(&destination);
        }
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        command.output().unwrap()
    };
    for (path, named, fail_release) in [
        ("/absent", true, false),
        ("/absent", true, true),
        ("/file", true, true),
        ("/file", false, true),
    ] {
        let output = extract(path, named, fail_release);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        if fail_release {
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap();
        } else {
            assert!(!claim.exists());
        }
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(error.contains("not found"), path == "/absent", "{error}");
        assert_eq!(error.contains("release import lock"), fail_release, "{error}");
    }
    let recovered = extract("/file", true, false);
    assert!(recovered.status.success() && recovered.stdout.is_empty(), "{recovered:?}");
    assert_eq!(fs::read(destination).unwrap(), saved);
    assert!(!claim.exists());
    assert_eq!(digest(&member), before);
}

#[test]
#[cfg(feature = "replication-io")]
#[ignore = "requires an isolated Linux guest with /dev/full, cc, and a writable /run/tidefs"]
fn offline_send_preserves_failures_and_withholds_output_until_claim_release() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let name = "send-claim-release";
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let saved = b"payload retained in the exported source";
    let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("fixture-root"), std::slice::from_ref(&member), name,
        PoolRedundancyPolicy::default(), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    filesystem.create_file("/file", 0o644).unwrap();
    filesystem.write_file("/file", 0, saved).unwrap();
    filesystem.sync_all().unwrap();
    filesystem.close_mounted().unwrap();

    let library = import_claim_unlink_fault(work.path());
    let output_dir = work.path().join("output");
    fs::create_dir(&output_dir).unwrap();
    let destination = output_dir.join("send.vfs");
    let absent_base = "00".repeat(24);
    let before = digest(&member);
    let send = |format, invalid_base, fail_release, full_stdout| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32));
        command.args(["snapshot", "send", name, "--format", format, "--devices"]).arg(&member)
            .arg("--output").arg(&destination);
        if invalid_base {
            command.args(["--incremental", "--from-root", &absent_base]);
        }
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        if full_stdout {
            let full = File::options().write(true).open("/dev/full").unwrap();
            command.stdout(std::process::Stdio::from(full));
        }
        command.output().unwrap()
    };
    for (format, magic) in [("vfssend1", b"VFSSEND1"), ("vfssend2", b"VFSSEND2")] {
        for (invalid_base, fail_release) in [(true, false), (true, true), (false, true)] {
            let output = send(format, invalid_base, fail_release, false);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            if fail_release {
                assert!(fs::symlink_metadata(&claim).unwrap().is_file());
                fs::remove_file(&claim).unwrap();
            } else {
                assert!(!claim.exists());
            }
            assert!(output.stdout.is_empty(), "{output:?}");
            assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
            let error = String::from_utf8_lossy(&output.stderr);
            assert_eq!(error.contains("resolve --from-root"), invalid_base, "{error}");
            assert_eq!(error.contains("release import lock"), fail_release, "{error}");
        }
        let output = send(format, false, false, false);
        assert!(output.status.success(), "{output:?}");
        let receipt = String::from_utf8_lossy(&output.stdout);
        assert!(receipt.starts_with(&format!("wrote stream to {} (", destination.display())), "{receipt}");
        assert!(!claim.exists());
        let bytes = fs::read(&destination).unwrap();
        assert!(bytes.starts_with(magic));
        assert!(bytes.windows(saved.len()).any(|part| part == saved));
        fs::remove_file(&destination).unwrap();

        let output = send(format, false, false, true);
        assert!(!claim.exists());
        let published = fs::read(&destination).unwrap();
        assert!(published.starts_with(magic));
        assert!(published.windows(saved.len()).any(|part| part == saved));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&format!("wrote stream to {destination:?} (")), "{stderr}");
        assert!(stderr.contains(&format!("format={format}")), "{stderr}");
        assert!(stderr.contains("failed to write receipt to stdout:") && stderr.contains("No space left on device"), "{stderr}");
        let retry = send(format, false, false, false);
        assert_eq!(retry.status.code(), Some(1), "{retry:?}");
        assert!(retry.stdout.is_empty(), "{retry:?}");
        assert!(String::from_utf8_lossy(&retry.stderr).contains("requires a new output file"), "{retry:?}");
        assert!(fs::read(&destination).unwrap() == published, "retry changed the published stream");
        fs::remove_file(&destination).unwrap();
    }
    assert_eq!(digest(&member), before);
}

#[test]
#[ignore = "requires /dev/full, cc, and an isolated writable /run/tidefs"]
fn offline_snapshot_list_reports_both_errors_without_inventory() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let name = "snapshot-list-claim-release";
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("fixture-root"), std::slice::from_ref(&member), name,
        PoolRedundancyPolicy::default(), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    filesystem.create_file("/file", 0o644).unwrap();
    filesystem.write_file("/file", 0, b"retained data").unwrap();
    filesystem.sync_all().unwrap();
    filesystem.create_snapshot("saved").unwrap();
    filesystem.close_mounted().unwrap();

    let library = import_claim_unlink_fault(work.path());
    let before = digest(&member);
    let list = |machine, wrong_key, fail_release| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TMPDIR", work.path())
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", if wrong_key { "43" } else { "42" }.repeat(32));
        command.args(["snapshot", "list", name, "--devices"]).arg(&member);
        if machine {
            command.arg("--json");
        }
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        command
    };
    for machine in [false, true] {
        for (wrong_key, fail_release) in [(true, false), (true, true), (false, true)] {
            let output = list(machine, wrong_key, fail_release).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            if fail_release {
                assert!(fs::symlink_metadata(&claim).unwrap().is_file());
                fs::remove_file(&claim).unwrap();
            } else {
                assert!(!claim.exists());
            }
            let error = if machine {
                let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["ok"], false, "{report}");
                assert_eq!(report["operation"], "list", "{report}");
                assert_eq!(report.as_object().unwrap().len(), 3, "{report}");
                report["error"].as_str().unwrap().to_owned()
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                String::from_utf8(output.stderr).unwrap()
            };
            assert_eq!(error.contains("root authentication"), wrong_key, "{error}");
            assert_eq!(error.contains("release import lock"), fail_release, "{error}");
        }
    }
    let output = list(true, false, false).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pool_uuid"], uuid, "{report}");
    assert_eq!(report["snapshots"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["snapshots"][0]["name"], "saved", "{report}");
    let text = list(false, false, false).output().unwrap();
    assert!(text.status.success(), "{text:?}");
    assert!(String::from_utf8_lossy(&text.stdout).contains("snapshot entry 'saved'"), "{text:?}");

    let list_to_full = |machine, wrong_key, fail_release| {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = list(machine, wrong_key, fail_release)
            .stdout(Stdio::from(full)).output().unwrap();
        if fail_release {
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap();
        }
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("tidefsctl snapshot list: failed to write stdout:"), "{stderr}");
        assert!(stderr.contains("No space left on device") && !stderr.contains("panicked"), "{stderr}");
        assert!(!claim.exists(), "{}", claim.display());
        assert_eq!(digest(&member), before);
        stderr
    };
    list_to_full(true, false, false);
    list_to_full(false, false, false);
    let both = list_to_full(true, true, true);
    assert!(both.contains("root authentication") && both.contains("release import lock"), "{both}");
    assert!(!claim.exists());
    assert_eq!(digest(&member), before);
}

#[test]
#[ignore = "requires an isolated Linux guest with cc, /dev/full, and a writable /run/tidefs"]
fn offline_snapshot_inspection_preserves_both_failures() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let name = "snapshot-inspection-release";
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("fixture-root"), std::slice::from_ref(&member), name,
        PoolRedundancyPolicy::default(), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    filesystem.create_snapshot("saved").unwrap();
    filesystem.hold_snapshot("saved").unwrap();
    filesystem.close_mounted().unwrap();

    let library = import_claim_unlink_fault(work.path());
    let before = digest(&member);
    let target = format!("{name}@saved");
    for (operation, inspection_error) in [
        ("holds", "root authentication"),
        ("get", "unknown property"),
        ("scrub", "root authentication"),
    ] {
        for (fail_inspection, fail_release) in [(true, false), (true, true), (false, true), (false, false)] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            let key = if fail_inspection && operation != "get" { "43" } else { "42" };
            command.env("TMPDIR", work.path()).env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", key.repeat(32));
            command.args(["snapshot", operation]);
            match operation {
                "holds" => command.args([name, "saved"]),
                "get" => {
                    let property = if fail_inspection { "missing.property" } else { "identity.guid" };
                    command.args([target.as_str(), property, "--json"])
                }
                "scrub" => command.args([target.as_str(), "--json"]),
                _ => unreachable!(),
            };
            command.arg("--devices").arg(&member);
            if fail_release {
                command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
            }
            let output = command.output().unwrap();
            if fail_release {
                assert!(fs::symlink_metadata(&claim).unwrap().is_file());
                fs::remove_file(&claim).unwrap();
            } else {
                assert!(!claim.exists());
            }
            let failed = fail_inspection || fail_release;
            assert_eq!(output.status.code(), Some(i32::from(failed)), "{operation}: {output:?}");
            let error = match operation {
                "holds" if failed => {
                    assert!(output.stdout.is_empty(), "{output:?}");
                    String::from_utf8(output.stderr).unwrap()
                }
                "holds" => {
                    assert_eq!(output.stdout, b"snapshot hold 'saved' kind=snapshot holds=1\n");
                    continue;
                }
                operation => {
                    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
                        .unwrap_or_else(|_| panic!("{operation}: {output:?}"));
                    if operation == "get" {
                        assert_eq!(report["ok"], !failed, "{report}");
                        if !failed {
                            assert_eq!(report["pool_uuid"], uuid, "{report}");
                            continue;
                        }
                        assert_eq!(report.as_object().unwrap().len(), 3, "{report}");
                        report["error"].as_str().unwrap().to_owned()
                    } else {
                        assert_eq!(report["pass"], !failed, "{report}");
                        assert_eq!(report["snapshot"], target, "{report}");
                        assert_eq!(report["repair_attempted"], false, "{report}");
                        if !fail_release || !fail_inspection {
                            assert_eq!(report["pool_uuid"], created["pool_guid"], "{report}");
                            assert_eq!(report["scope"], "retained-filesystem-snapshot", "{report}");
                        } else {
                            assert!(report.get("pool_uuid").is_none(), "{report}");
                            assert!(report.get("scope").is_none(), "{report}");
                        }
                        if !fail_inspection {
                            assert!(report["source_transaction_id"].is_u64(), "{report}");
                            assert!(report["source_generation"].is_u64(), "{report}");
                            assert!(report.get("scan_error").is_none(), "{report}");
                            if fail_release {
                                assert_eq!(report["scan_pass"], true, "{report}");
                                report["claim_release_error"].as_str().unwrap().to_owned()
                            } else {
                                assert!(report.get("scan_pass").is_none() && report.get("claim_release_error").is_none(), "{report}");
                                continue;
                            }
                        } else {
                            assert!(report.get("source_transaction_id").is_none(), "{report}");
                            assert!(report.get("scan_pass").is_none() && report.get("claim_release_error").is_none(), "{report}");
                            report["scan_error"].as_str().unwrap().to_owned()
                        }
                    }
                }
            };
            assert_eq!(error.contains(inspection_error), fail_inspection, "{operation}: {error}");
            assert_eq!(error.contains("release import lock"), fail_release, "{operation}: {error}");
        }
    }

    for (key, fail_release) in [("42", false), ("42", true), ("43", false), ("43", true)] {
        let scrub = |full_stdout: bool| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.env("TMPDIR", work.path())
                .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", key.repeat(32))
                .args(["snapshot", "scrub", &target, "--json", "--devices"]).arg(&member);
            if fail_release {
                command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
            }
            if full_stdout {
                command.stdout(File::options().write(true).open("/dev/full").unwrap());
            }
            let output = command.output().unwrap();
            if fail_release {
                assert!(fs::symlink_metadata(&claim).unwrap().is_file());
                fs::remove_file(&claim).unwrap();
            }
            assert!(!claim.exists());
            assert_eq!(digest(&member), before);
            output
        };
        let normal = scrub(false);
        let failed = key == "43" || fail_release;
        assert_eq!(normal.status.code(), Some(i32::from(failed)), "{normal:?}");
        let report: serde_json::Value = serde_json::from_slice(&normal.stdout).unwrap();
        assert_eq!(report["pass"], !failed, "{report}");
        let output = scrub(true);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write JSON report to stdout:"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert!(output.stderr.ends_with(&normal.stdout), "offline scrub lost the original JSON: {stderr}");
    }

    let text_scrub = |key: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TMPDIR", work.path())
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", key.repeat(32))
            .args(["snapshot", "scrub", &target, "--devices"]).arg(&member);
        command
    };
    let normal = text_scrub("42").output().unwrap();
    assert!(normal.status.success(), "{normal:?}");
    let report = String::from_utf8(normal.stdout).unwrap();
    assert!(report.contains(&format!("{target} verified on exported Pool (transaction")), "{report}");
    for full_stdout in [false, true] {
        let mut command = text_scrub("42");
        command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        if full_stdout {
            command.stdout(File::options().write(true).open("/dev/full").unwrap());
        }
        let output = command.output().unwrap();
        assert!(fs::symlink_metadata(&claim).unwrap().is_file());
        fs::remove_file(&claim).unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("release import lock"), "{stderr}");
        assert_eq!(stderr.contains("failed to write text report to stdout:"), full_stdout, "{stderr}");
        if full_stdout {
            assert!(stderr.contains(&report), "{stderr}");
        } else {
            assert_eq!(output.stdout, report.as_bytes(), "{output:?}");
        }
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert_eq!(digest(&member), before);
    }
    for (key, verified) in [("42", true), ("43", false)] {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = text_scrub(key).stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert_eq!(stderr.contains("failed to write text report to stdout:"), verified, "{stderr}");
        assert_eq!(stderr.contains(&report), verified, "{stderr}");
        assert_eq!(stderr.contains("root authentication"), !verified, "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert!(!claim.exists());
    }

    let qualified = format!("{name}/root@saved");
    for (operands, expected) in [
        (vec![name], "snapshot hold 'saved' kind=snapshot holds=1\n"),
        (vec![name, "saved"], "snapshot hold 'saved' kind=snapshot holds=1\n"),
        (vec![qualified.as_str()], "snapshot hold 'root@saved' kind=snapshot holds=1\n"),
    ] {
        let holds = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.env("TMPDIR", work.path())
                .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
                .args(["snapshot", "holds"]).args(&operands)
                .arg("--devices").arg(&member);
            command
        };
        let output = holds().output().unwrap();
        assert!(output.status.success(), "{operands:?}: {output:?}");
        assert_eq!(output.stdout, expected.as_bytes(), "{operands:?}: {output:?}");

        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = holds().stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{operands:?}: {stderr}");
        assert!(stderr.contains("failed to write hold report to stdout:"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert!(!claim.exists());
    }
    assert_eq!(digest(&member), before);
}

#[test]
fn offline_pool_property_setup_refusals_use_the_requested_format() {
    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let blocked = work.path().join("blocked");
    File::create(&blocked).unwrap();
    let uuid = uuid_hex(&pool.uuid);
    let expected_path = blocked.join("tidefs-offline-pools").join(&uuid);
    let before = members.each_ref().map(|member| digest(member));

    for (operation, json) in [("get", true), ("get", false), ("list-props", false)] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.env("TMPDIR", &blocked).args(["pool", operation, &pool.name]);
        if operation == "get" {
            cmd.arg("members.present");
        }
        if json {
            cmd.arg("--json");
        }
        let output = cmd.arg("--devices").args(&members).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = if json {
            assert!(output.stderr.is_empty(), "expected JSON refusal on stdout: {output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = report["error"].as_str().unwrap();
            assert_eq!(report, serde_json::json!({"ok": false, "operation": operation, "error": error}));
            error.to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            let text = String::from_utf8(output.stderr).unwrap();
            assert!(text.starts_with(&format!("tidefsctl pool {operation}: ")), "{text}");
            text
        };
        assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
        assert!(error.contains(expected_path.to_str().unwrap()), "{error}");
    }
    assert!(!Path::new("/run/tidefs/import").join(&uuid).exists());
    assert_eq!(members.each_ref().map(|member| digest(member)), before);
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_pool_property_reads_preserve_errors_when_claim_release_fails() {
    let work = tempfile::tempdir().unwrap();
    let name = "property-claim-release";
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let ctl = || Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    let created = ctl()
        .args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let created = ctl().env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
        .args(["filesystem", "create", &format!("{name}/data"), "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let library = import_claim_unlink_fault(work.path());
    let before = digest(&member);
    let get = |operation, json, key: Option<String>, fail_release| {
        let mut command = ctl();
        command.args(["pool", operation, name]);
        if operation == "get" {
            command.arg("members.present");
        }
        if json {
            command.arg("--json");
        }
        command.env_remove("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX");
        if let Some(key) = key {
            command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", key);
        }
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        command.arg("--devices").arg(&member).output().unwrap()
    };

    for (operation, json, missing_key, fail_release) in [
        ("get", true, true, false),
        ("get", true, true, true),
        ("list-props", false, true, true),
        ("get", true, false, true),
    ] {
        let output = get(operation, json, (!missing_key).then(|| "42".repeat(32)), fail_release);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        if fail_release {
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap();
        } else {
            assert!(!claim.exists());
        }
        let error = if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = report["error"].as_str().unwrap();
            assert_eq!(report, serde_json::json!({"ok": false, "operation": operation, "error": error}));
            error.to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(error.contains("root authentication key is required"), missing_key, "{error}");
        assert_eq!(error.contains("release import lock"), fail_release, "{error}");
    }
    let retry = get("get", true, Some("42".repeat(32)), false);
    assert!(retry.status.success() && retry.stderr.is_empty(), "{retry:?}");
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&retry.stdout).unwrap()["value"], 1);
    assert!(!claim.exists());
    assert_eq!(digest(&member), before);
}

#[test]
#[ignore = "requires an isolated Linux guest with cc and a writable /run/tidefs"]
fn offline_pool_set_reports_no_change_when_claim_release_fails() {
    let work = tempfile::tempdir().unwrap();
    let name = "property-noop-claim-release";
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let ctl = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TMPDIR", work.path())
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32));
        command
    };
    let created = ctl()
        .args(["pool", "create", name, "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member).output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let library = import_claim_unlink_fault(work.path());
    let set = |assignment, fail_release| {
        let mut command = ctl();
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        command.args(["pool", "set", name, assignment, "--devices"])
            .arg(&member).output().unwrap()
    };
    let configured = set("perf.write-workers=3", false);
    assert!(configured.status.success(), "{configured:?}");
    let fingerprint = || (digest(&member), fs::metadata(&member).unwrap().modified().unwrap());
    let before = fingerprint();
    for assignment in ["perf.write-workers=3", "perf.parity-workers=-"] {
        let failed = set(assignment, true);
        assert!(fs::symlink_metadata(&claim).unwrap().is_file());
        fs::remove_file(&claim).unwrap();
        assert_eq!(fingerprint(), before);
        assert_eq!(failed.status.code(), Some(1), "{failed:?}");
        assert!(failed.stdout.is_empty(), "{failed:?}");
        let error = String::from_utf8_lossy(&failed.stderr);
        assert!(error.contains("release import lock"), "{error}");
        assert!(error.contains("property unchanged"), "{error}");
        assert!(!error.contains("property committed") && !error.contains("labels verified"), "{error}");

        let retry = set(assignment, false);
        assert!(retry.status.success() && !retry.stdout.is_empty(), "{retry:?}");
        assert!(!claim.exists());
        assert_eq!(fingerprint(), before);
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_refuses_conflicting_selected_pool_names() {
    let work = tempfile::tempdir().unwrap();
    let (members, roster, pool) = fixture(work.path(), false);
    let uuid = uuid_hex(&pool.uuid);
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let backup = CAPACITY - POOL_LABEL_SIZE as u64;
    let file = File::options().read(true).write(true).open(&members[1]).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let mut label = decode_label(&original).unwrap();
    let other = "replay-other";
    label.pool_name.fill(0);
    label.pool_name[..other.len()].copy_from_slice(other.as_bytes());
    label.pool_name_len = other.len() as u16;
    let sealed = seal_label_with_all_extensions(label, Some(&layout), Some(&roster), None).unwrap();
    let mut raw = vec![0; POOL_LABEL_SIZE];
    encode_label_with_all_extensions(&sealed, Some(&layout), Some(&roster), None, &mut raw).unwrap();

    let status = |name: &str, paths: [&PathBuf; 2]| {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "status", name, "--json", "--devices"])
            .args(paths).output().unwrap()
    };
    file.write_all_at(&raw, backup).unwrap();
    file.sync_all().unwrap();
    let predecessor = status(&pool.name, members.each_ref());
    assert!(predecessor.status.success(), "{predecessor:?}");
    let report: serde_json::Value = serde_json::from_slice(&predecessor.stdout).unwrap();
    assert_eq!(report["pool_name"], pool.name, "{report}");
    assert_eq!(report["health"], "ONLINE", "{report}");

    file.write_all_at(&raw, 0).unwrap();
    file.sync_all().unwrap();
    let before = members.each_ref().map(|path| digest(path));
    let outcomes = [status(&pool.name, members.each_ref()), status(other, [&members[1], &members[0]])];
    assert!(outcomes.iter().all(|output| output.status.code() == Some(1)), "{outcomes:?}");
    for output in outcomes {
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("health").is_none(), "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains("Pool member names disagree"), "{report}");
        assert!(error.contains(&pool.name) && error.contains(other), "{report}");
        assert!(members.iter().all(|path| error.contains(path.to_str().unwrap())), "{report}");
    }
    let inventory = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "scan", "--json", "--devices"])
        .args(&members).output().unwrap();
    assert!(inventory.status.success(), "{inventory:?}");
    let report: serde_json::Value = serde_json::from_slice(&inventory.stdout).unwrap();
    assert_eq!(report["devices"][0]["pool_name"], pool.name, "{report}");
    assert_eq!(report["devices"][1]["pool_name"], other, "{report}");
    assert_eq!(members.each_ref().map(|path| digest(path)), before);
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_export_refuses_a_reopened_pool_with_a_different_name() {
    use rustix::fs::{flock, FlockOperation};
    use std::os::unix::fs::{symlink, MetadataExt};
    use std::process::Stdio;
    use std::time::Instant;
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("member");
    let replacement = work.path().join("relabeled");
    File::create(&path).unwrap().set_len(CAPACITY).unwrap();
    let pool = PoolCreator::create_pool(std::slice::from_ref(&path), &PoolCreateConfig {
        pool_name: NAME.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None,
        clustered: false,
    }).unwrap();
    fs::copy(&path, &replacement).unwrap();
    let other = "reopened-export";
    let file = File::options().read(true).write(true).open(&replacement).unwrap();
    let mut bytes = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut bytes, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&bytes).unwrap().unwrap();
    let mut label = decode_label(&bytes).unwrap();
    label.pool_name.fill(0);
    label.pool_name[..other.len()].copy_from_slice(other.as_bytes());
    label.pool_name_len = other.len() as u16;
    label.pool_state = PoolState::Active;
    let sealed = seal_label_with_all_extensions(label, Some(&layout), None, None).unwrap();
    encode_label_with_all_extensions(&sealed, Some(&layout), None, None, &mut bytes).unwrap();
    for offset in [0, CAPACITY - POOL_LABEL_SIZE as u64] {
        file.write_all_at(&bytes, offset).unwrap();
    }
    file.sync_all().unwrap();
    let before = [digest(&path), digest(&replacement)];

    let lock_dir = Path::new("/run/tidefs/import");
    fs::create_dir_all(lock_dir).unwrap();
    let uuid = pool.pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let claim = lock_dir.join(uuid);
    let gate = File::open(lock_dir).unwrap();
    let gate_metadata = gate.metadata().unwrap();
    let gate_identity = format!(
        "{:02x}:{:02x}:{}",
        libc::major(gate_metadata.dev()),
        libc::minor(gate_metadata.dev()),
        gate_metadata.ino(),
    );
    let selected = work.path().join("selected");
    let next = work.path().join("next");
    let export = |force| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.args(["pool", "export", NAME]);
        if force {
            command.arg("--force");
        }
        command.arg("--devices").arg(&selected);
        command
    };

    for force in [false, true] {
        symlink(&path, &selected).unwrap();
        symlink(&replacement, &next).unwrap();
        flock(&gate, FlockOperation::LockExclusive).unwrap();
        let mut child = export(force).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let pid = child.id().to_string();
        let deadline = Instant::now() + Duration::from_secs(5);
        // The pre-exec child can inherit the gate descriptor. Wait for the
        // CLI to block on the exact lock, not merely to hold an open FD.
        while !fs::read_to_string("/proc/locks").is_ok_and(|locks| {
            locks.lines().any(|line| {
                let mut fields = line.split_ascii_whitespace().skip(1);
                fields.next() == Some("->")
                    && fields.next() == Some("FLOCK")
                    && fields.next() == Some("ADVISORY")
                    && fields.next() == Some("WRITE")
                    && fields.next() == Some(pid.as_str())
                    && fields.next() == Some(gate_identity.as_str())
            })
        }) {
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                let _ = child.kill();
                panic!("export did not reach import admission: {:?}", child.wait_with_output().unwrap());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let swapped = fs::rename(&next, &selected);
        flock(&gate, FlockOperation::Unlock).unwrap();
        if let Err(error) = swapped {
            let _ = child.kill();
            let _ = child.wait();
            panic!("substitute the relabeled member: {error}");
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("export did not return after admission: {:?}", child.wait_with_output().unwrap());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(&format!("opened member {} at offset 0", selected.display())), "{error}");
        assert!(error.contains(&format!("belongs to Pool {other:?}, not {NAME:?}")), "{error}");
        assert_eq!([digest(&path), digest(&replacement)], before);
        assert!(!claim.exists(), "{}", claim.display());
        fs::remove_file(&selected).unwrap();
    }
    symlink(&path, &selected).unwrap();
    let unchanged = export(true).output().unwrap();
    assert!(unchanged.status.success(), "{unchanged:?}");
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_export_requires_the_complete_roster() {
    let work = tempfile::tempdir().unwrap();
    let members = ["first", "second"].map(|name| {
        let path = work.path().join(name);
        File::create(&path).unwrap().set_len(64 << 20).unwrap();
        path
    });
    let config = PoolCreateConfig {
        pool_name: NAME.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(2),
        encryption_key: None,
        clustered: false,
    };
    let pool = PoolCreator::create_pool(&members, &config).unwrap();
    let before = members.each_ref().map(|member| digest(member));
    let claim_name = pool.pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let claim = Path::new("/run/tidefs/import").join(&claim_name);
    let cli = || Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    let status = |paths: &[PathBuf]| {
        let output = cli().args(["pool", "status", NAME, "--json", "--devices"])
            .args(paths).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let export = |paths: &[PathBuf], force, json| {
        let mut command = cli();
        command.args(["pool", "export", NAME]);
        if force {
            command.arg("--force");
        }
        if json {
            command.arg("--json");
        }
        command.arg("--devices").args(paths).output().unwrap()
    };
    for member in &members {
        let subset = std::slice::from_ref(member);
        let report = status(subset);
        assert_eq!(report["health"], "DEGRADED", "{report}");
        for force in [false, true] {
            let reason = "offline export requires the complete Pool roster";
            let text = export(subset, force, false);
            assert_eq!(text.status.code(), Some(1), "{text:?}");
            assert!(text.stdout.is_empty(), "{text:?}");
            assert!(String::from_utf8_lossy(&text.stderr).contains(reason), "{text:?}");
            let output = export(subset, force, true);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["attempted_pool_uuid"], claim_name, "{report}");
            assert!(report.get("state").is_none() && report.get("pool_uuid").is_none(), "{report}");
            assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
            assert!(!claim.exists(), "{}", claim.display());
            assert_eq!(members.each_ref().map(|path| digest(path)), before);
        }
    }
    for force in [false, true] {
        let output = export(&members, force, true);
        assert!(output.status.success(), "{output:?}");
        let receipt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(receipt["pool_uuid"], claim_name, "{receipt}");
        assert_eq!(receipt["state"], "Exported", "{receipt}");
        assert!(receipt.get("attempted_pool_uuid").is_none(), "{receipt}");
        assert!(!claim.exists(), "{}", claim.display());
        let report = status(&members);
        assert_eq!(report["health"], "ONLINE", "{report}");
        assert_eq!(report["state"], "EXPORTED", "{report}");
        assert_eq!(members.each_ref().map(|path| digest(path)), before);
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_export_refuses_a_shortened_member_before_writing() {
    let work = tempfile::tempdir().unwrap();
    let members = ["intact", "short"].map(|leaf| {
        let path = work.path().join(leaf);
        File::create(&path).unwrap().set_len(CAPACITY).unwrap();
        path
    });
    let pool = PoolCreator::create_pool(&members, &PoolCreateConfig {
        pool_name: NAME.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(2),
        encryption_key: None,
        clustered: false,
    }).unwrap();
    let claim_name = pool.pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let claim = Path::new("/run/tidefs/import").join(claim_name);
    let short = File::options().write(true).open(&members[1]).unwrap();
    let shortened = CAPACITY / 2;
    short.set_len(shortened).unwrap();
    let before = members.each_ref().map(|member| digest(member));
    let export = |force| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "export", NAME]);
        if force {
            cmd.arg("--force");
        }
        cmd.arg("--devices").args(&members).output().unwrap()
    };
    for force in [false, true] {
        let output = export(force);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(&format!("{} at offset 0", members[1].display())), "{error}");
        assert!(error.contains(&format!("member has {shortened} bytes, label declares {CAPACITY}")), "{error}");
        assert_eq!(members.each_ref().map(|member| digest(member)), before);
        assert!(!claim.exists(), "{}", claim.display());
    }
    short.set_len(CAPACITY).unwrap();
    for force in [false, true] {
        let output = export(force);
        assert!(output.status.success(), "{output:?}");
        assert!(!claim.exists(), "{}", claim.display());
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_export_refuses_unsupported_selected_label_features() {
    let work = tempfile::tempdir().unwrap();
    let (members, roster, pool) = fixture(work.path(), false);
    let uuid = uuid_hex(&pool.uuid);
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let backup = CAPACITY - POOL_LABEL_SIZE as u64;
    let file = File::options().read(true).write(true).open(&members[1]).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let mut label = decode_label(&original).unwrap();
    label.features_incompat |= 1 << 63;
    let label = seal_label_with_all_extensions(label, Some(&layout), Some(&roster), None).unwrap();
    let mut unsupported = vec![0; POOL_LABEL_SIZE];
    encode_label_with_all_extensions(&label, Some(&layout), Some(&roster), None, &mut unsupported)
        .unwrap();

    let export = |force| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "export", &pool.name]);
        if force {
            cmd.arg("--force");
        }
        cmd.arg("--devices").args(&members).output().unwrap()
    };
    // Both copies of this member carry the unknown flag, so no complete
    // family can select the same member's unmodified predecessor.
    for offset in [0, backup] {
        file.write_all_at(&unsupported, offset).unwrap();
    }
    file.sync_all().unwrap();
    let before = members.each_ref().map(|path| digest(path));
    let results = [false, true].map(export);
    assert!(results.iter().all(|output| output.status.code() == Some(1)), "{results:?}");
    for output in results {
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("unsupported feature flags 0x8000000000000000"), "{error}");
        assert!(error.contains(&format!("{} at offset 0", members[1].display())), "{error}");
    }
    assert_eq!(members.each_ref().map(|path| digest(path)), before);
    assert!(!claim.exists(), "{}", claim.display());

    for offset in [0, backup] {
        file.write_all_at(&original, offset).unwrap();
    }
    file.sync_all().unwrap();
    for force in [false, true] {
        let output = export(force);
        assert!(output.status.success(), "{output:?}");
        assert!(!claim.exists(), "{}", claim.display());
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_export_refuses_invalid_selected_device_layouts() {
    use tidefs_local_object_store::device_layout::{
        decode_device_layout_v1, encode_device_layout_v1, DEVICE_LAYOUT_V1_CRC32C_OFFSET,
    };

    let work = tempfile::tempdir().unwrap();
    let (members, roster, pool) = fixture(work.path(), false);
    let uuid = uuid_hex(&pool.uuid);
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let backup = CAPACITY - POOL_LABEL_SIZE as u64;
    let file = File::options().read(true).write(true).open(&members[1]).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let label = decode_label(&original).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let mut bad_crc = layout;
    bad_crc[DEVICE_LAYOUT_V1_CRC32C_OFFSET] ^= 1;
    let mut mismatched = layout;
    let mut decoded = decode_device_layout_v1(&layout).unwrap();
    decoded.device_size_bytes += 4096;
    encode_device_layout_v1(&decoded, &mut mismatched);
    let mut decoded = decode_device_layout_v1(&layout).unwrap();
    decoded.data_journal_offset += 4096;
    let mut noncanonical = layout;
    encode_device_layout_v1(&decoded, &mut noncanonical);
    let system = decode_device_layout_v1(&layout).unwrap();
    let mut outside_system = label.clone();
    outside_system.system_area_pointer = system.system_area_offset + system.system_area_len;

    let export = |force| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "export", &pool.name]);
        if force {
            cmd.arg("--force");
        }
        cmd.arg("--devices").args(&members).output().unwrap()
    };
    for (label, layout, reason) in [
        (label.clone(), bad_crc, "CRC32C mismatch"),
        (label.clone(), mismatched, "device size mismatch"),
        (label, noncanonical, "DeviceLayoutV1 record does not match layout policy"),
        (outside_system, layout, "committed-root extent lies outside DeviceLayoutV1 system area"),
    ] {
        let sealed = seal_label_with_all_extensions(label, Some(&layout), Some(&roster), None).unwrap();
        let mut raw = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&sealed, Some(&layout), Some(&roster), None, &mut raw).unwrap();
        for offset in [0, backup] {
            file.write_all_at(&raw, offset).unwrap();
        }
        file.sync_all().unwrap();
        let before = members.each_ref().map(|path| digest(path));
        let results = [false, true].map(export);
        assert!(results.iter().all(|output| output.status.code() == Some(1)), "{results:?}");
        for output in results {
            assert!(output.stdout.is_empty(), "{output:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains(reason), "{error}");
            assert!(error.contains(&format!("{} at offset 0", members[1].display())), "{error}");
        }
        assert_eq!(members.each_ref().map(|path| digest(path)), before);
        assert!(!claim.exists(), "{}", claim.display());
    }

    for offset in [0, backup] {
        file.write_all_at(&original, offset).unwrap();
    }
    file.sync_all().unwrap();
    let restored = export(true);
    assert!(restored.status.success(), "{restored:?}");
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_destroy_preserves_conflicting_redundant_labels() {
    for (name, zero, same_pool) in [
        ("foreign-tombstone", false, false),
        ("foreign-zero", true, false),
        ("wrong-member-tombstone", false, true),
        ("wrong-member-zero", true, true),
    ] {
        let work = tempfile::tempdir().unwrap();
        let [first, second, foreign] = ["first", "second", "foreign"].map(|leaf| {
            let path = work.path().join(leaf);
            File::create(&path).unwrap().set_len(CAPACITY).unwrap();
            path
        });
        let members = [first, second];
        let create = |members: &[PathBuf], pool_name: &str, copies| {
            PoolCreator::create_pool(members, &PoolCreateConfig {
                pool_name: pool_name.into(),
                pool_guid: None,
                redundancy: RedundancyPolicy::replicated(copies),
                encryption_key: None,
                clustered: false,
            }).unwrap()
        };
        let pool = create(&members, name, 2);
        let (source, reason) = if same_pool {
            (&members[0], "names a different member of the same Pool topology generation")
        } else {
            create(std::slice::from_ref(&foreign), "unrelated", 1);
            (&foreign, "belongs to another Pool")
        };
        let uuid = pool.pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let claim = Path::new("/run/tidefs/import").join(&uuid);
        let backup = CAPACITY - POOL_LABEL_SIZE as u64;
        let second = File::options().read(true).write(true).open(&members[1]).unwrap();
        let mut original = vec![0; POOL_LABEL_SIZE];
        second.read_exact_at(&mut original, backup).unwrap();
        let mut other_label = vec![0; POOL_LABEL_SIZE];
        File::open(source).unwrap().read_exact_at(&mut other_label, backup).unwrap();
        let conflicting = decode_label(&other_label).unwrap();
        let selected = decode_label(&original).unwrap();
        assert_eq!(conflicting.pool_guid == selected.pool_guid, same_pool);
        if same_pool {
            assert_eq!(conflicting.topology_generation, selected.topology_generation);
            assert_ne!(conflicting.device_guid, selected.device_guid);
            assert_ne!(conflicting.device_index, selected.device_index);
        }
        second.write_all_at(&other_label, backup).unwrap();
        second.sync_all().unwrap();
        let before = members.each_ref().map(|path| digest(path));

        let destroy = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.args(["pool", "destroy", name, "--confirm-uuid", &uuid, "--json"]);
            if zero {
                command.arg("--zero-superblock");
            }
            command.arg("--devices").args(&members).output().unwrap()
        };
        let refused = destroy();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stderr.is_empty(), "{refused:?}");
        let report: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
        let error = report["error"].as_str().unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(error.contains(reason), "{report}");
        assert!(error.contains(&format!("{} at offset {backup}", members[1].display())), "{report}");
        assert_eq!(members.each_ref().map(|path| digest(path)), before);
        assert!(!claim.exists(), "{}", claim.display());

        second.write_all_at(&original, backup).unwrap();
        second.sync_all().unwrap();
        let retired = destroy();
        assert!(retired.status.success(), "{retired:?}");
        assert!(!claim.exists(), "{}", claim.display());
        for path in &members {
            let member = File::open(path).unwrap();
            for offset in [0, backup] {
                let mut raw = vec![0; POOL_LABEL_SIZE];
                member.read_exact_at(&mut raw, offset).unwrap();
                if zero {
                    assert!(raw.iter().all(|&byte| byte == 0));
                } else {
                    let label = decode_label(&raw).unwrap();
                    assert_eq!(label.pool_guid, pool.pool_guid);
                    assert_eq!(label.pool_state, tidefs_types_pool_label_core::PoolState::Destroyed);
                }
            }
        }
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with cc, /dev/full, and a writable /run/tidefs"]
fn offline_export_reports_an_unconfirmed_label_rollback() {
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("member.img");
    File::create(&path).unwrap().set_len(CAPACITY).unwrap();
    let name = "unconfirmed-export";
    let pool = PoolCreator::create_pool(
        std::slice::from_ref(&path),
        &PoolCreateConfig {
            pool_name: name.into(),
            pool_guid: None,
            redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None,
            clustered: false,
        },
    )
    .unwrap();
    let uuid = pool
        .pool_guid
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let backup = CAPACITY - POOL_LABEL_SIZE as u64;
    let library = import_claim_unlink_fault(work.path());
    let export = |force, json, limited, fail_release, full_stdout| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.args(["pool", "export", name]);
        if force {
            command.arg("--force");
        }
        if json {
            command.arg("--json");
        }
        command.arg("--devices").arg(&path);
        if limited {
            limit_child_file_size(&mut command, (backup + 320) as libc::rlim_t);
        }
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        if full_stdout {
            command.stdout(std::process::Stdio::from(File::options().write(true).open("/dev/full").unwrap()));
        }
        command.output().unwrap()
    };
    let before = digest(&path);
    let interrupted = export(true, true, true, false, false);
    assert_eq!(interrupted.status.code(), Some(1), "{interrupted:?}");
    assert!(interrupted.stderr.is_empty(), "{interrupted:?}");
    let report: serde_json::Value = serde_json::from_slice(&interrupted.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(
        report["kind"], "export_label_rollback_unconfirmed",
        "{report}"
    );
    assert_eq!(report["attempted_pool_uuid"], uuid, "{report}");
    assert_eq!(report["pool_name"], name, "{report}");
    assert_eq!(report["members_may_have_changed"], true, "{report}");
    assert!(report.get("state").is_none(), "{report}");
    let write_error = format!("write label at {backup}: File too large");
    assert!(
        report["error"].as_str().unwrap().contains(&write_error),
        "{report}"
    );
    let rollback = report["rollback_errors"].as_array().unwrap();
    assert!(!rollback.is_empty(), "{report}");
    assert!(
        rollback
            .iter()
            .all(|error| error.as_str().unwrap().contains(&write_error)),
        "{report}"
    );
    assert!(!claim.exists(), "{}", claim.display());

    let dual = export(true, true, true, true, false);
    assert_eq!(dual.status.code(), Some(1), "{dual:?}");
    assert!(dual.stderr.is_empty(), "{dual:?}");
    assert!(fs::symlink_metadata(&claim).unwrap().is_file());
    fs::remove_file(&claim).unwrap();
    let mut dual_report: serde_json::Value = serde_json::from_slice(&dual.stdout).unwrap();
    assert!(dual_report.as_object_mut().unwrap().remove("claim_release_error")
        .and_then(|error| error.as_str().map(|message| message.contains("release import lock")))
        .unwrap_or(false), "expected release error alongside unconfirmed rollback: {dual:?}");
    assert_eq!(dual_report, report);

    let full = export(true, true, true, true, true);
    assert!(fs::symlink_metadata(&claim).unwrap().is_file());
    fs::remove_file(&claim).unwrap();
    let error = String::from_utf8_lossy(&full.stderr);
    assert_eq!(full.status.code(), Some(1), "offline export stdout failure: {error}");
    for reason in ["tidefsctl pool export: failed to write stdout", "Pool label rollback unconfirmed",
        &write_error, "release import lock", &uuid, name] {
        assert!(error.contains(reason), "missing {reason}: {error}");
    }
    assert!(!error.contains("panicked"), "{error}");

    let text = export(true, false, true, true, false);
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    assert!(fs::symlink_metadata(&claim).unwrap().is_file());
    fs::remove_file(&claim).unwrap();
    let error = String::from_utf8_lossy(&text.stderr);
    assert!(
        error.contains("Pool label rollback unconfirmed") && error.contains(&write_error)
            && error.contains("release import lock"),
        "{error}"
    );
    let no_write = export(false, true, true, false, false);
    assert!(no_write.status.success(), "{no_write:?}");
    let retry = export(true, true, false, false, false);
    assert!(retry.status.success(), "{retry:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&retry.stdout).unwrap();
    assert_eq!(receipt["state"], "Exported", "{receipt}");
    assert_eq!(receipt["pool_uuid"], uuid, "{receipt}");
    // Forced export rewrites the same state on this fixture. A byte match
    // does not prove that the CLI successfully rewrote and synced the backup.
    assert_eq!(digest(&path), before);
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with cc, /dev/full, and a writable /run/tidefs"]
fn offline_export_reports_verified_labels_when_claim_release_fails() {
    use std::os::unix::fs::MetadataExt;
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let uuid = uuid_hex(&pool.uuid);
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let library = import_claim_unlink_fault(work.path());

    let export = |json, fault, full_stdout| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.args(["pool", "export", &pool.name, "--force"]);
        if json {
            command.arg("--json");
        }
        if fault {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        if full_stdout {
            command.stdout(std::process::Stdio::from(File::options().write(true).open("/dev/full").unwrap()));
        }
        command.arg("--devices").args(&members).output().unwrap()
    };

    let before = members.each_ref().map(|member| digest(member));
    for json in [true, false] {
        let interrupted = export(json, true, false);
        assert_eq!(interrupted.status.code(), Some(1), "{interrupted:?}");
        let retained = fs::symlink_metadata(&claim).unwrap();
        assert!(retained.is_file());
        for path in &members {
            let file = File::open(path).unwrap();
            for offset in [0, CAPACITY - POOL_LABEL_SIZE as u64] {
                let mut raw = vec![0; POOL_LABEL_SIZE];
                file.read_exact_at(&mut raw, offset).unwrap();
                let label = decode_label(&raw).unwrap();
                assert_eq!(label.pool_guid, pool.uuid);
                assert_eq!(label.pool_state, PoolState::Exported);
            }
        }
        assert_eq!(members.each_ref().map(|member| digest(member)), before);
        assert_eq!(fs::symlink_metadata(&claim).unwrap().ino(), retained.ino());
        fs::remove_file(&claim).unwrap();
        if json {
            assert!(interrupted.stderr.is_empty(), "{interrupted:?}");
            let report: serde_json::Value = serde_json::from_slice(&interrupted.stdout).unwrap();
            assert_eq!(report["kind"], "exported_labels_claim_release_failed", "{report}");
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"], uuid, "{report}");
            assert_eq!(report["pool_name"], pool.name, "{report}");
            assert_eq!(report["label_state"], "Exported", "{report}");
            assert_eq!(report["claim_released"], false, "{report}");
            assert!(report.get("state").is_none(), "{report}");
        } else {
            assert!(interrupted.stdout.is_empty(), "{interrupted:?}");
            let error = String::from_utf8_lossy(&interrupted.stderr);
            assert!(error.contains(&uuid) && error.contains(&pool.name), "{error}");
            assert!(error.contains("labels verified as Exported"), "{error}");
            assert!(error.contains("import claim was not released"), "{error}");
        }
    }
    for fault in [true, false] {
        let full = export(true, fault, true);
        assert_eq!(claim.exists(), fault, "{full:?}");
        if fault {
            fs::remove_file(&claim).unwrap();
        }
        assert_eq!(members.each_ref().map(|member| digest(member)), before);
        let error = String::from_utf8_lossy(&full.stderr);
        assert_eq!(full.status.code(), Some(1), "offline export stdout failure: {error}");
        assert!(error.contains("tidefsctl pool export: failed to write stdout"), "{error}");
        assert!(error.contains(&uuid) && error.contains(&pool.name), "{error}");
        assert!(error.contains("labels verified as Exported"), "{error}");
        assert_eq!(error.contains("import claim was not released"), fault, "{error}");
        assert!(!error.contains("panicked"), "{error}");
    }
    let healthy = export(true, false, false);
    assert!(healthy.status.success(), "{healthy:?}");
    let report: serde_json::Value = serde_json::from_slice(&healthy.stdout).unwrap();
    assert_eq!(report["state"], "Exported", "{report}");
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_destroy_reports_completed_retirement_on_stdout_failure() {
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    for (name, zero, json) in [("retire-tombstone", false, true), ("retire-zero", true, false)] {
        let path = work.path().join(name);
        File::create_new(&path).unwrap().set_len(CAPACITY).unwrap();
        let created = PoolCreator::create_pool(std::slice::from_ref(&path), &PoolCreateConfig {
            pool_name: name.into(), pool_guid: None, redundancy: RedundancyPolicy::replicated(1),
            encryption_key: None, clustered: false,
        }).unwrap();
        let uuid = uuid_hex(&created.pool_guid);
        let claim = Path::new("/run/tidefs/import").join(&uuid);
        let destroy = |confirmation: &str| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.args(["pool", "destroy", name, "--confirm-uuid", confirmation]);
            command.args(zero.then_some("--zero-superblock"));
            command.arg("--devices").arg(&path);
            command
        };
        let on_full = |command: &mut Command| {
            let full = File::options().write(true).open("/dev/full").unwrap();
            command.stdout(Stdio::from(full)).output().unwrap()
        };
        let before = digest(&path);
        let refused = on_full(destroy(&"0".repeat(32)).arg("--json"));
        assert_eq!(digest(&path), before);

        let completed = on_full(destroy(&uuid).args(json.then_some("--json")));
        assert!(!claim.exists(), "{}", claim.display());
        let file = File::open(&path).unwrap();
        for offset in [0, CAPACITY - POOL_LABEL_SIZE as u64] {
            let mut label = vec![0; POOL_LABEL_SIZE];
            file.read_exact_at(&mut label, offset).unwrap();
            if zero {
                assert!(label.iter().all(|byte| *byte == 0));
            } else {
                let label = decode_label(&label).unwrap();
                assert_eq!(label.pool_guid, created.pool_guid);
                assert_eq!(label.pool_state, PoolState::Destroyed);
            }
        }
        let error = String::from_utf8_lossy(&completed.stderr);
        assert_eq!(completed.status.code(), Some(1), "{error}");
        assert!(error.replace('-', "").contains(&uuid) && error.contains("destroy completed"), "{error}");
        assert!(error.contains(if zero { "labels verified as Zeroed" } else { "labels verified as Destroyed" }), "{error}");
        assert!(error.contains("import claim released") && error.contains("secure erase"), "{error}");
        assert!(error.contains("failed to write stdout:") && !error.contains("panicked"), "{error}");

        let error = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(1), "{error}");
        assert!(error.contains("requires --confirm-uuid") && !error.contains("destroy completed"), "{error}");
        assert!(error.contains("failed to write stdout:") && !error.contains("panicked"), "{error}");
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with cc and a writable /run/tidefs"]
fn offline_destroy_reports_verified_labels_when_claim_release_fails() {
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let library = import_claim_unlink_fault(work.path());
    for (zero, state) in [(false, "Destroyed"), (true, "Zeroed")] {
        let name = format!(
            "destroy-release-{}-{state}",
            work.path().file_name().unwrap().to_string_lossy()
        );
        let path = work.path().join(state);
        File::create(&path).unwrap().set_len(CAPACITY).unwrap();
        let created = PoolCreator::create_pool(
            std::slice::from_ref(&path),
            &PoolCreateConfig {
                pool_name: name.clone(),
                pool_guid: None,
                redundancy: RedundancyPolicy::replicated(1),
                encryption_key: None,
                clustered: false,
            },
        )
        .unwrap();
        let uuid = uuid_hex(&created.pool_guid);
        let claim = Path::new("/run/tidefs/import").join(&uuid);
        let destroy = |json, fault, full| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.args(["pool", "destroy", &name, "--confirm-uuid", &uuid]);
            if zero {
                command.arg("--zero-superblock");
            }
            if json {
                command.arg("--json");
            }
            if fault {
                command
                    .env("LD_PRELOAD", &library)
                    .env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
            }
            if full {
                command.stdout(Stdio::from(File::options().write(true).open("/dev/full").unwrap()));
            }
            command.arg("--devices").arg(&path).output().unwrap()
        };

        for (json, full) in [(true, false), (false, false), (true, true)] {
            let interrupted = destroy(json, true, full);
            assert_eq!(interrupted.status.code(), Some(1), "{interrupted:?}");
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap();
            let file = File::open(&path).unwrap();
            for offset in [0, CAPACITY - POOL_LABEL_SIZE as u64] {
                let mut raw = vec![0; POOL_LABEL_SIZE];
                file.read_exact_at(&mut raw, offset).unwrap();
                if zero {
                    assert!(raw.iter().all(|&byte| byte == 0));
                } else {
                    let label = decode_label(&raw).unwrap();
                    assert_eq!(label.pool_guid, created.pool_guid);
                    assert_eq!(label.pool_state, PoolState::Destroyed);
                }
            }
            if json && !full {
                assert!(interrupted.stderr.is_empty(), "{interrupted:?}");
                let report: serde_json::Value =
                    serde_json::from_slice(&interrupted.stdout).unwrap();
                assert_eq!(
                    report["kind"], "destroyed_labels_claim_release_failed",
                    "{report}"
                );
                assert_eq!(report["ok"], false, "{report}");
                assert_eq!(report["operation"], "destroy", "{report}");
                assert_eq!(
                    report["pool_uuid"].as_str().unwrap().replace('-', ""),
                    uuid,
                    "{report}"
                );
                assert_eq!(report["pool_name"], name, "{report}");
                assert_eq!(report["label_state"], state, "{report}");
                assert_eq!(report["claim_released"], false, "{report}");
                assert_eq!(report["redundant_label_areas_zeroed"], zero, "{report}");
            } else {
                assert!(interrupted.stdout.is_empty(), "{interrupted:?}");
                let error = String::from_utf8_lossy(&interrupted.stderr);
                assert!(
                    error.contains(&name) && error.replace('-', "").contains(&uuid),
                    "{error}"
                );
                assert!(
                    error.contains(&format!("labels verified as {state}")),
                    "{error}"
                );
                assert!(error.contains("import claim was not released"), "{error}");
                assert_eq!(error.contains("failed to write stdout:"), full, "{error}");
                assert!(!error.contains("destroy completed") && !error.contains("panicked"), "{error}");
            }
        }
        let healthy = destroy(true, false, false);
        assert!(healthy.status.success(), "{healthy:?}");
        let receipt: serde_json::Value = serde_json::from_slice(&healthy.stdout).unwrap();
        assert_eq!(receipt["ok"], true, "{receipt}");
        assert_eq!(receipt["redundant_label_areas_zeroed"], zero, "{receipt}");
        assert!(!claim.exists());
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with cc and a writable /run/tidefs"]
fn offline_dataset_edits_distinguish_verified_export_from_failed_claim_release() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let pool = "dataset-edit-release";
    let source = format!("{pool}/before");
    let renamed = format!("{pool}/after");
    let command = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.env("TMPDIR", work.path()).args(args).arg("--devices").arg(&member);
        cmd
    };
    let json = |cmd: &mut Command| {
        let output = cmd.arg("--json").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let created = json(&mut command(&["pool", "create", pool, "--file-devices", "--no-mount"]));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let sibling = format!("{pool}/sibling");
    let retained = json(&mut command(&["volume", "create", &sibling, "--size", "1MiB"]));
    let fault = import_claim_unlink_fault(work.path());
    let fail_release = |args: &[&str]| {
        assert!(!claim.exists());
        let output = command(args).env("LD_PRELOAD", &fault)
            .env("TIDEFS_TEST_IMPORT_CLAIM", &claim).output().unwrap();
        assert!(fs::symlink_metadata(&claim).unwrap().is_file(), "{output:?}");
        // The faulted child has exited; remove only this fixture's claim.
        fs::remove_file(&claim).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let scan = json(&mut command(&["pool", "scan"]));
        assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED", "{scan}");
        output
    };

    let output = fail_release(&["volume", "create", &source, "--size", "1MiB", "--json"]);
    let refusal: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    let error = refusal["error"].as_str().unwrap();
    assert!(error.contains("dataset creation committed") && error.contains("Pool labels verified as Exported"), "{error}");
    assert!(error.contains("release import claim") && !error.contains("Pool export failed"), "{error}");
    let volume = json(&mut command(&["volume", "get", &source, "identity.guid"]));
    let id = volume["value"].as_str().unwrap();
    assert!(error.contains(&format!("volume '{source}' ({id}): size_bytes=1048576 block_size_bytes=4096")), "{error}");
    let capacity = || json(&mut command(&["volume", "get", &source, "space.capacity", "--units", "raw"]));
    assert_eq!(capacity()["value"], 1 << 20);

    let output = fail_release(&["volume", "resize", &source, "--size", "2MiB"]);
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("resize committed") && error.contains("Pool labels verified as Exported"), "{error}");
    assert!(error.contains("release import claim") && !error.contains("Pool export failed"), "{error}");
    assert!(error.contains(&format!(
        "volume '{source}' ({id}): size_bytes=2097152 block_size_bytes=4096 generation=2 resize_generation=2",
    )), "{error}");
    assert_eq!(capacity()["value"], 2 << 20);

    let stamp = || (digest(&member), fs::metadata(&member).unwrap().modified().unwrap());
    let output = fail_release(&["volume", "set", &sibling, "access.readonly=on", "--json"]);
    let refusal: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    let error = refusal["error"].as_str().unwrap();
    let sibling_id = retained["id"].as_str().unwrap();
    assert!(error.contains(&format!("volume '{sibling}' ({sibling_id}): access.readonly=on; property committed")), "{error}");
    assert!(error.contains("Pool labels verified as Exported") && error.contains("release import claim") && !error.contains("Pool export failed"), "{error}");
    let property = || json(&mut command(&["volume", "get", &sibling, "access.readonly"]));
    assert_eq!(property()["value"], true);

    let before = stamp();
    let output = fail_release(&["volume", "set", &sibling, "access.readonly=on"]);
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("property unchanged") && error.contains("release read-only import claim"), "{error}");
    assert!(!error.contains("property committed") && !error.contains("labels verified"), "{error}");
    assert_eq!(stamp(), before);

    let output = fail_release(&["volume", "set", &sibling, "access.readonly=-"]);
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(&format!("volume '{sibling}' ({sibling_id}): access.readonly=-; property committed")), "{error}");
    assert!(error.contains("Pool labels verified as Exported") && error.contains("release import claim"), "{error}");
    let cleared = property();
    assert_eq!(cleared["value"], false, "{cleared}");
    assert_eq!(cleared["source"], "default", "{cleared}");

    let before = stamp();
    let output = fail_release(&["volume", "resize", &source, "--size", "2MiB", "--json"]);
    let refusal: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    let error = refusal["error"].as_str().unwrap();
    assert!(error.contains("already matches committed capacity") && error.contains("release refused import claim"), "{error}");
    assert!(!error.contains("resize committed") && !error.contains("Pool export") && !error.contains("resize_generation="), "{error}");
    assert_eq!(stamp(), before);

    let output = fail_release(&["volume", "rename", &source, &renamed]);
    assert!(output.stdout.is_empty(), "{output:?}");
    let found = json(&mut command(&["volume", "get", &renamed, "identity.guid"]));
    assert_eq!(found["value"], volume["value"], "{found}");
    let catalog = json(&mut command(&["dataset", "list", "--pool", pool]));
    assert!(!catalog["items"].as_array().unwrap().iter().any(|row| row["name"] == source), "{catalog}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("rename committed") && error.contains("Pool labels verified as Exported"), "{error}");
    assert!(error.contains(&format!("volume '{source}' ({id}) to '{renamed}': rename committed")), "{error}");
    assert!(error.contains("release import claim") && !error.contains("Pool export failed"), "{error}");

    let output = fail_release(&["volume", "destroy", &renamed, "--json"]);
    let refusal: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    let error = refusal["error"].as_str().unwrap();
    let id = volume["value"].as_str().unwrap();
    assert!(error.contains(&format!("volume '{renamed}' ({id}) logically destroyed")), "{error}");
    assert!(error.contains("reclaim authority=pool-delete") && error.contains("secure_erasure=false"), "{error}");
    assert!(error.contains("Pool labels verified as Exported"), "{error}");
    assert!(error.contains("release import claim") && !error.contains("Pool export failed"), "{error}");
    let catalog = json(&mut command(&["dataset", "list", "--pool", pool]));
    assert!(!catalog["items"].as_array().unwrap().iter().any(|row| row["name"] == renamed), "{catalog}");
    let found = json(&mut command(&["volume", "get", &sibling, "identity.guid"]));
    assert_eq!(found["value"], retained["id"], "{found}");
    assert!(!claim.exists());
}

fn import_claim_unlink_fault(work: &Path) -> PathBuf {
    let library = work.join("fail-import-claim.so");
    assert!(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&library)
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/fail_import_claim_unlink.c"
        ))
        .status()
        .unwrap()
        .success());
    library
}


fn limit_child_file_size(command: &mut Command, bytes: libc::rlim_t) {
    use std::os::unix::process::CommandExt;

    // SAFETY: this changes only the child's limit and signal disposition before exec.
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit {
                rlim_cur: bytes,
                rlim_max: bytes,
            };
            if libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR
                || libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with cc and a writable /run/tidefs"]
fn offline_destroy_reports_unconfirmed_partial_label_publication() {
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let library = import_claim_unlink_fault(work.path());
    // Both cuts leave nonzero bytes after the short write.
    for (name, zero, prefix) in [
        ("partial-tombstone", false, 320),
        ("partial-zero", true, 16),
    ] {
        let path = work.path().join(name);
        File::create(&path).unwrap().set_len(CAPACITY).unwrap();
        let pool = PoolCreator::create_pool(
            std::slice::from_ref(&path),
            &PoolCreateConfig {
                pool_name: name.into(),
                pool_guid: None,
                redundancy: RedundancyPolicy::replicated(1),
                encryption_key: None,
                clustered: false,
            },
        )
        .unwrap();
        let uuid = pool
            .pool_guid
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let claim = Path::new("/run/tidefs/import").join(&uuid);
        let destroy = |zero| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.args(["pool", "destroy", name, "--confirm-uuid", &uuid]);
            if zero {
                command.arg("--zero-superblock");
            }
            command.arg("--devices").arg(&path);
            command
        };
        if zero {
            let retired = destroy(false).output().unwrap();
            assert!(retired.status.success(), "{retired:?}");
        }
        let backup = CAPACITY - POOL_LABEL_SIZE as u64;
        let labels = || {
            [0, backup].map(|offset| {
                let mut bytes = vec![0; POOL_LABEL_SIZE];
                File::open(&path)
                    .unwrap()
                    .read_exact_at(&mut bytes, offset)
                    .unwrap();
                bytes
            })
        };
        let before = labels();
        let write_limit = (backup + prefix) as libc::rlim_t;
        let run_interrupted = |json, fail_release, full| {
            let mut command = destroy(zero);
            if json {
                command.arg("--json");
            }
            if fail_release {
                command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
            }
            if full {
                command.stdout(Stdio::from(File::options().write(true).open("/dev/full").unwrap()));
            }
            limit_child_file_size(&mut command, write_limit);
            command.output().unwrap()
        };
        let interrupted = run_interrupted(true, false, false);
        assert_eq!(interrupted.status.code(), Some(1), "{interrupted:?}");
        assert!(interrupted.stderr.is_empty(), "{interrupted:?}");
        let after = labels();
        assert_eq!(
            after[0], before[0],
            "primary changed before backup completed"
        );
        assert_ne!(after[1], before[1], "fixture never reached a label write");
        assert_eq!(after[1][prefix as usize..], before[1][prefix as usize..]);
        assert!(!claim.exists(), "{}", claim.display());
        let report: serde_json::Value = serde_json::from_slice(&interrupted.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(
            report["kind"], "destroy_label_publication_unconfirmed",
            "{report}"
        );
        let attempted = report["attempted_pool_uuid"]
            .as_str()
            .unwrap()
            .replace('-', "");
        assert_eq!(attempted, uuid, "{report}");
        assert_eq!(report["zero_superblock"], zero, "{report}");
        assert_eq!(report["members_may_have_changed"], true, "{report}");
        assert!(report.get("pool_uuid").is_none(), "{report}");
        assert!(
            report.get("redundant_label_areas_zeroed").is_none(),
            "{report}"
        );
        assert!(
            report["error"].as_str().unwrap().contains("File too large"),
            "{report}"
        );
        assert!(
            report["recovery"]
                .as_str()
                .unwrap()
                .contains("complete roster"),
            "{report}"
        );

        assert!(report.get("claim_release_error").is_none(), "{report}");

        let dual = run_interrupted(true, true, false);
        assert_eq!(dual.status.code(), Some(1), "{dual:?}");
        assert!(dual.stderr.is_empty(), "{dual:?}");
        assert!(fs::symlink_metadata(&claim).unwrap().is_file());
        fs::remove_file(&claim).unwrap();
        let mut dual_report: serde_json::Value = serde_json::from_slice(&dual.stdout).unwrap();
        assert!(
            dual_report.as_object_mut().unwrap().remove("claim_release_error")
                .and_then(|error| error.as_str().map(|message| message.contains("release import lock")))
                .unwrap_or(false),
            "expected a release error alongside unconfirmed destroy publication: {dual:?}"
        );
        assert!(dual_report["recovery"].as_str().unwrap().contains("inspect the local import claim"), "{dual_report}");
        dual_report["recovery"] = report["recovery"].clone();
        assert_eq!(dual_report, report);

        for full in [false, true] {
            let text = run_interrupted(full, true, full);
            assert_eq!(text.status.code(), Some(1), "{text:?}");
            assert!(text.stdout.is_empty(), "{text:?}");
            assert!(fs::symlink_metadata(&claim).unwrap().is_file());
            fs::remove_file(&claim).unwrap();
            let error = String::from_utf8_lossy(&text.stderr);
            assert!(
                error.contains("members may have changed") && error.contains("File too large")
                    && error.contains("release import lock") && error.contains("inspect the local import claim"),
                "{error}"
            );
            assert_eq!(error.contains("failed to write stdout:"), full, "{error}");
            assert!(!error.contains("destroy completed") && !error.contains("panicked"), "{error}");
            assert_eq!(labels(), after);
        }

        let retry = destroy(zero).arg("--json").output().unwrap();
        assert!(retry.status.success(), "{retry:?}");
        let receipt: serde_json::Value = serde_json::from_slice(&retry.stdout).unwrap();
        assert_eq!(receipt["ok"], true, "{receipt}");
        assert_eq!(receipt["pool_name"], name, "{receipt}");
        let confirmed = receipt["pool_uuid"].as_str().unwrap().replace('-', "");
        assert_eq!(confirmed, uuid, "{receipt}");
        assert_eq!(receipt["redundant_label_areas_zeroed"], zero, "{receipt}");
        assert!(!claim.exists(), "{}", claim.display());
        for label in labels() {
            if zero {
                assert!(label.iter().all(|byte| *byte == 0));
            } else {
                let label = decode_label(&label).unwrap();
                assert_eq!(label.pool_guid, pool.pool_guid);
                assert_eq!(label.pool_state, PoolState::Destroyed);
            }
        }
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_destroy_refuses_unsupported_label_features() {
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("member");
    File::create(&path).unwrap().set_len(CAPACITY).unwrap();
    let pool = PoolCreator::create_pool(std::slice::from_ref(&path), &PoolCreateConfig {
        pool_name: NAME.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None,
        clustered: false,
    }).unwrap();
    let uuid = pool.pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let file = File::options().read(true).write(true).open(&path).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let unsupported = |state| {
        let mut label = decode_label(&original).unwrap();
        label.pool_state = state;
        label.features_incompat |= 1 << 63;
        let label = seal_label_with_all_extensions(label, Some(&layout), None, None).unwrap();
        let mut bytes = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&label, Some(&layout), None, None, &mut bytes).unwrap();
        bytes
    };
    let destroy = |zero| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "destroy", NAME, "--confirm-uuid", &uuid, "--json"]);
        if zero {
            cmd.arg("--zero-superblock");
        }
        cmd.arg("--devices").arg(&path).output().unwrap()
    };
    let refuse = |offset, zero| {
        let before = digest(&path);
        let output = destroy(zero);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains("unsupported feature flags 0x8000000000000000"), "{report}");
        assert!(error.contains(&format!("{} at offset {offset}", path.display())), "{report}");
        assert_eq!(digest(&path), before);
        assert!(!claim.exists(), "{}", claim.display());
    };
    let backup = CAPACITY - POOL_LABEL_SIZE as u64;
    for (offset, zero) in [(0, false), (backup, true)] {
        file.write_all_at(&unsupported(PoolState::Exported), offset).unwrap();
        file.sync_all().unwrap();
        refuse(offset, zero);
        file.write_all_at(&original, offset).unwrap();
        file.sync_all().unwrap();
    }

    // Keep the witness produced by an exact zeroing operation, but present a
    // valid terminal copy with an unsupported feature on the subsequent retry.
    let zeroed = destroy(true);
    assert!(zeroed.status.success(), "{zeroed:?}");
    file.write_all_at(&unsupported(PoolState::Destroyed), 0).unwrap();
    file.sync_all().unwrap();
    refuse(0, true);
    file.write_all_at(&vec![0; POOL_LABEL_SIZE], 0).unwrap();
    file.sync_all().unwrap();
    let retried = destroy(true);
    assert!(retried.status.success(), "{retried:?}");
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_destroy_refuses_a_shortened_member_before_writing() {
    let work = tempfile::tempdir().unwrap();
    let members = ["first", "short"].map(|leaf| {
        let path = work.path().join(leaf);
        File::create(&path).unwrap().set_len(CAPACITY).unwrap();
        path
    });
    let pool = PoolCreator::create_pool(&members, &PoolCreateConfig {
        pool_name: NAME.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(2),
        encryption_key: None,
        clustered: false,
    }).unwrap();
    let uuid = pool.pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let shortened = CAPACITY / 2;
    let short = File::options().write(true).open(&members[1]).unwrap();
    short.set_len(shortened).unwrap();
    let before = members.each_ref().map(|member| digest(member));
    let destroy = |zero| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "destroy", NAME, "--confirm-uuid", &uuid, "--json"]);
        if zero {
            cmd.arg("--zero-superblock");
        }
        cmd.arg("--devices").args(&members).output().unwrap()
    };
    for zero in [false, true] {
        let output = destroy(zero);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(&format!("{} at offset 0", members[1].display())), "{report}");
        assert!(error.contains(&format!("member has {shortened} bytes, label declares {CAPACITY}")), "{report}");
        assert_eq!(members.each_ref().map(|member| digest(member)), before);
        assert!(!claim.exists(), "{}", claim.display());
    }

    // At its original length the member can be destroyed using the valid
    // primary even though truncation removed the original backup.
    short.set_len(CAPACITY).unwrap();
    let output = destroy(false);
    assert!(output.status.success(), "{output:?}");
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_destroy_refuses_invalid_device_layouts() {
    use tidefs_local_object_store::device_layout::{
        decode_device_layout_v1, encode_device_layout_v1, DEVICE_LAYOUT_V1_CRC32C_OFFSET,
    };
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("member");
    File::create(&path).unwrap().set_len(CAPACITY).unwrap();
    let pool = PoolCreator::create_pool(std::slice::from_ref(&path), &PoolCreateConfig {
        pool_name: NAME.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(1),
        encryption_key: None,
        clustered: false,
    }).unwrap();
    let uuid = pool.pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let file = File::options().read(true).write(true).open(&path).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let mut bad_crc = layout;
    bad_crc[DEVICE_LAYOUT_V1_CRC32C_OFFSET] ^= 1;
    let mut wrong_size = layout;
    let mut decoded = decode_device_layout_v1(&layout).unwrap();
    decoded.device_size_bytes += 4096;
    encode_device_layout_v1(&decoded, &mut wrong_size);
    let write = |offset, bytes: &[u8]| {
        file.write_all_at(bytes, offset).unwrap();
        file.sync_all().unwrap();
    };
    let publish = |offset, state, layout| {
        let mut label = decode_label(&original).unwrap();
        label.pool_state = state;
        let sealed = seal_label_with_all_extensions(label, Some(layout), None, None).unwrap();
        let mut raw = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&sealed, Some(layout), None, None, &mut raw).unwrap();
        write(offset, &raw);
    };
    let destroy = |zero| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "destroy", NAME, "--confirm-uuid", &uuid, "--json"]);
        if zero {
            cmd.arg("--zero-superblock");
        }
        cmd.arg("--devices").arg(&path).output().unwrap()
    };
    let refuse = |offset, zero, reason| {
        let before = digest(&path);
        let output = destroy(zero);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(reason), "{report}");
        assert!(error.contains(&format!("{} at offset {offset}", path.display())), "{report}");
        assert_eq!(digest(&path), before);
        assert!(!claim.exists(), "{}", claim.display());
    };
    let backup = CAPACITY - POOL_LABEL_SIZE as u64;
    publish(0, PoolState::Exported, &bad_crc);
    refuse(0, false, "CRC32C mismatch");
    write(0, &original);
    publish(backup, PoolState::Exported, &wrong_size);
    refuse(backup, true, "device size mismatch");
    write(backup, &original);

    let zeroed = destroy(true);
    assert!(zeroed.status.success(), "{zeroed:?}");
    // Keep the witness, but present a valid terminal label with a bad layout.
    publish(backup, PoolState::Destroyed, &bad_crc);
    refuse(backup, true, "CRC32C mismatch");
    publish(backup, PoolState::Destroyed, &layout);
    let retried = destroy(true);
    assert!(retried.status.success(), "{retried:?}");
    let mut erased = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut erased, backup).unwrap();
    assert!(erased.iter().all(|byte| *byte == 0));
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_refuses_a_root_extent_outside_the_layout() {
    use tidefs_local_object_store::device_layout::decode_device_layout_v1;

    let work = tempfile::tempdir().unwrap();
    let (members, roster, pool) = fixture(work.path(), false);
    let uuid = uuid_hex(&pool.uuid);
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let file = File::options().read(true).write(true).open(&members[1]).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let mut label = decode_label(&original).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let decoded = decode_device_layout_v1(&layout).unwrap();
    label.system_area_pointer = decoded.system_area_offset + decoded.system_area_len;
    let label = seal_label_with_all_extensions(label, Some(&layout), Some(&roster), None).unwrap();
    let mut damaged = original.clone();
    encode_label_with_all_extensions(&label, Some(&layout), Some(&roster), None, &mut damaged).unwrap();
    let copy_offsets = [0, CAPACITY - POOL_LABEL_SIZE as u64];
    let write_both = |bytes: &[u8]| {
        for offset in copy_offsets {
            file.write_all_at(bytes, offset).unwrap();
        }
        file.sync_all().unwrap();
    };
    let status = |members: &[PathBuf], json| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["pool", "status", &pool.name]);
        if json {
            cmd.arg("--json");
        }
        cmd.arg("--devices").args(members).output().unwrap()
    };

    write_both(&damaged);
    let before = members.each_ref().map(|path| digest(path));
    for paths in [&members[..], &members[1..]] {
        for json in [true, false] {
            let output = status(paths, json);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let error = if json {
                assert!(output.stderr.is_empty(), "{output:?}");
                let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["ok"], false, "{report}");
                assert!(report.get("health").is_none(), "{report}");
                report["error"].as_str().unwrap().to_owned()
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                String::from_utf8(output.stderr).unwrap()
            };
            assert!(error.contains("committed-root extent lies outside DeviceLayoutV1 system area"), "{error}");
            assert!(error.contains(&format!("{} at offset 0", members[1].display())), "{error}");
            assert!(!claim.exists(), "{}", claim.display());
        }
    }
    assert_eq!(members.each_ref().map(|path| digest(path)), before);
    write_both(&original);
    for (paths, expected) in [(&members[..], "ONLINE"), (&members[1..], "DEGRADED")] {
        let output = status(paths, true);
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["health"], expected, "{report}");
        assert_eq!(report["store_integrity_checked"], false, "{report}");
    }
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_preserves_a_dead_owners_import_record() {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;

    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(uuid_hex(&pool.uuid));
    let digest_members = || members.each_ref().map(|member| digest(member));
    let before = digest_members();
    let status = |json, paths: &[PathBuf]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.args(["pool", "status", &pool.name]);
        if json {
            command.arg("--json");
        }
        command.arg("--devices").args(paths).output().unwrap()
    };

    fs::create_dir_all(lock_dir).unwrap();
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    // Same observation scope, but a PID above Linux's pid_max. This is a
    // dead, well-formed ordinary record rather than a parse failure.
    let record = format!(
        "{} 1 {} {} {}\n",
        i32::MAX,
        boot.trim(),
        fs::metadata("/proc/self/ns/pid").unwrap().ino(),
        fs::metadata("/proc/self/ns/time").unwrap().ino(),
    );
    let mut file = File::create_new(&claim).unwrap();
    file.write_all(record.as_bytes()).unwrap();
    let inode = file.metadata().unwrap().ino();
    drop(file);

    let refused = [true, false].map(|json| status(json, &members));
    let retained = fs::read_to_string(&claim).ok();
    let retained_inode = fs::metadata(&claim).ok().map(|metadata| metadata.ino());
    if retained_inode == Some(inode) {
        fs::remove_file(&claim).unwrap();
    }
    assert_eq!(retained.as_deref(), Some(record.as_str()), "{refused:?}");
    assert_eq!(retained_inode, Some(inode), "{refused:?}");
    assert_eq!(digest_members(), before);
    let [json, text] = refused;
    assert_eq!(json.status.code(), Some(1), "{json:?}");
    assert!(json.stderr.is_empty(), "{json:?}");
    let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("health").is_none(), "{report}");
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .contains("retains a dead import owner's record"),
        "{report}"
    );
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    let error = String::from_utf8_lossy(&text.stderr);
    assert!(
        error.contains("retains a dead import owner's record"),
        "{error}"
    );

    for (paths, expected) in [(&members[..], "ONLINE"), (&members[..1], "DEGRADED")] {
        let idle = status(true, paths);
        assert!(idle.status.success(), "{idle:?}");
        let report: serde_json::Value = serde_json::from_slice(&idle.stdout).unwrap();
        assert_eq!(report["health"], expected, "{report}");
        assert!(!claim.exists(), "{report}");
    }
    assert_eq!(digest_members(), before);
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_refuses_invalid_import_record_files_without_waiting() {
    use std::os::unix::fs::{symlink, FileTypeExt, MetadataExt};

    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let locks = Path::new("/run/tidefs/import");
    fs::create_dir_all(locks).unwrap();
    let claim = locks.join(uuid_hex(&pool.uuid));
    let status = || {
        Command::new("timeout")
            .args(["--kill-after=1s", "5s", env!("CARGO_BIN_EXE_tidefsctl")])
            .args(["pool", "status", &pool.name, "--json", "--devices"])
            .args(&members)
            .output()
            .unwrap()
    };
    let digest_members = || members.each_ref().map(|member| digest(member));
    let before = digest_members();
    let assert_refused = |output: std::process::Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("health").is_none(), "{report}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
    };

    let fifo = Command::new("mkfifo").arg(&claim).output().unwrap();
    assert!(fifo.status.success(), "{fifo:?}");
    let inode = fs::symlink_metadata(&claim).unwrap().ino();
    let refused = status();
    let retained = fs::symlink_metadata(&claim).unwrap();
    assert_eq!(retained.ino(), inode);
    assert!(retained.file_type().is_fifo());
    fs::remove_file(&claim).unwrap();
    assert_refused(refused, "import record must be a regular file");

    let oversized = vec![b' '; 257];
    {
        use std::io::Write;
        File::create_new(&claim).unwrap().write_all(&oversized).unwrap();
    }
    let refused = status();
    assert_eq!(fs::read(&claim).unwrap(), oversized);
    fs::remove_file(&claim).unwrap();
    assert_refused(refused, "import record exceeds 256 bytes");

    let absent = work.path().join("absent-record");
    symlink(&absent, &claim).unwrap();
    let refused = status();
    assert_eq!(fs::read_link(&claim).unwrap(), absent);
    assert!(!absent.exists());
    fs::remove_file(&claim).unwrap();
    assert_refused(refused, "read import lock owner");

    let idle = status();
    assert!(idle.status.success(), "{idle:?}");
    let report: serde_json::Value = serde_json::from_slice(&idle.stdout).unwrap();
    assert_eq!(report["health"], "ONLINE", "{report}");
    assert!(!claim.exists());
    assert_eq!(digest_members(), before);
}

#[test]
fn exported_pool_inspection_preserves_a_replaced_claim_on_release() {
    use std::os::unix::fs::MetadataExt;

    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let locks = work.path().join("claims");
    let claim = locks.join(uuid_hex(&pool.uuid));
    let replacement = locks.join("replacement");
    let before = members.each_ref().map(|member| digest(member));
    let mut successor = None;

    let observed = tidefs_pool_import::with_exported_pool_inspection(
        &members,
        &locks,
        pool.uuid,
        |config| {
            assert_eq!(config.pool_uuid, pool.uuid);
            let original = fs::metadata(&claim).unwrap().ino();
            // The replacement has identical contents. Release must compare
            // the inode, not just the published owner or the pathname.
            let record = fs::read(&claim).unwrap();
            fs::write(&replacement, &record).unwrap();
            let inode = fs::metadata(&replacement).unwrap().ino();
            assert_ne!(inode, original);
            fs::rename(&replacement, &claim).unwrap();
            successor = Some((inode, record));
        },
    );
    let (inode, record) = successor.expect("inspection ran under the acquired claim");
    assert_eq!(
        fs::read(&claim).ok().as_deref(),
        Some(record.as_slice()),
        "{observed:?}"
    );
    assert_eq!(fs::metadata(&claim).unwrap().ino(), inode);
    let error = observed.unwrap_err().to_string();
    assert!(error.contains("claim was replaced"), "{error}");

    fs::remove_file(&claim).unwrap();
    let selected =
        tidefs_pool_import::with_exported_pool_inspection(&members, &locks, pool.uuid, |config| {
            config.pool_uuid
        })
        .unwrap();
    assert_eq!(selected, pool.uuid);
    assert!(!claim.exists());
    assert_eq!(members.each_ref().map(|member| digest(member)), before);
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_refuses_a_shortened_member() {
    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let uuid = uuid_hex(&pool.uuid);
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let request = |paths: &[&PathBuf], json: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.args(["pool", "status", &pool.name]);
        if json {
            command.arg("--json");
        }
        command.arg("--devices").args(paths).output().unwrap()
    };
    let status = |paths: &[&PathBuf]| request(paths, true);
    let health = |paths: &[&PathBuf], expected| {
        let output = status(paths);
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["source_classification"], "source:offline-member-labels", "{report}");
        assert_eq!(report["source:status"], "source:offline-member-labels", "{report}");
        assert_eq!(report["scope"], "local-pool", "{report}");
        assert_eq!(report["store_integrity_checked"], false, "{report}");
        assert_eq!(report["health"], expected, "{report}");
        let output = request(paths, false);
        assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("source_classification: source:offline-member-labels"), "{text}");
        assert!(text.contains("Store integrity was not checked"), "{text}");
        assert!(text.contains(&format!("  health:      {expected}")), "{text}");
    };
    let original = members.each_ref().map(|path| digest(path));
    health(&[&members[0], &members[1]], "ONLINE");
    assert_eq!(members.each_ref().map(|path| digest(path)), original);

    // Keep the valid primary but remove part of the member and its backup.
    let shortened = CAPACITY / 2;
    File::options().write(true).open(&members[1]).unwrap().set_len(shortened).unwrap();
    let before = members.each_ref().map(|path| digest(path));
    for paths in [&[&members[0], &members[1]][..], &[&members[1]][..]] {
        let output = status(paths);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("health").is_none(), "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(members[1].to_str().unwrap()), "{report}");
        assert!(error.contains(&format!("member has {shortened} bytes, label declares {CAPACITY}")), "{report}");
    }
    health(&[&members[0]], "DEGRADED");
    assert_eq!(members.each_ref().map(|path| digest(path)), before);
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_reports_both_inspection_and_claim_release_failures() {
    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let uuid = uuid_hex(&pool.uuid);
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let library = import_claim_unlink_fault(work.path());
    let shortened = CAPACITY / 2;
    File::options().write(true).open(&members[1]).unwrap().set_len(shortened).unwrap();
    let before = members.each_ref().map(|member| digest(member));

    for (json, fail_release, include_short) in [
        (true, false, true),
        (true, true, true),
        (false, true, true),
        (true, true, false),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.args(["pool", "status", &pool.name]);
        if json {
            command.arg("--json");
        }
        if fail_release {
            command.env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
        }
        let paths = if include_short { &members[..] } else { &members[..1] };
        let output = command.arg("--devices").args(paths).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let record = fs::symlink_metadata(&claim);
        if fail_release {
            assert!(record.unwrap().is_file());
            fs::remove_file(&claim).unwrap();
        } else {
            assert!(matches!(record, Err(error) if error.kind() == std::io::ErrorKind::NotFound));
        }
        assert_eq!(members.each_ref().map(|member| digest(member)), before);

        let error = if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"].as_str().unwrap().replace('-', ""), uuid, "{report}");
            assert!(report.get("health").is_none(), "{report}");
            report["error"].as_str().unwrap().to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(error.contains(&format!("member has {shortened} bytes, label declares {CAPACITY}")), include_short, "{error}");
        assert_eq!(error.contains("release import lock"), fail_release, "{error}");
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_status_requires_a_valid_member_roster() {
    let work = tempfile::tempdir().unwrap();
    let name = "cloned-status-roster";
    let config = PoolCreateConfig {
        pool_name: name.into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(2),
        encryption_key: None,
        clustered: false,
    };
    let [first, second] = ["first", "second"].map(|leaf| {
        let path = work.path().join(leaf);
        File::create(&path).unwrap().set_len(CAPACITY).unwrap();
        path
    });
    let members = [first, second];
    let pool = PoolCreator::create_pool(&members, &config).unwrap();
    let cloned = work.path().join("clone");
    fs::copy(&members[0], &cloned).unwrap();
    let claim_name = pool.pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let claim = Path::new("/run/tidefs/import/").join(claim_name);
    let before = members.each_ref().map(|member| digest(member));
    let cloned_before = digest(&cloned);
    let status = |paths: &[&Path]| {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "status", name, "--json", "--devices"])
            .args(paths)
            .output()
            .unwrap()
    };
    let refused = status(&[&members[0], &cloned]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("health").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("claim the same Pool member index 0"), "{report}");
    for path in [&members[0], &cloned] {
        assert!(error.contains(path.to_str().unwrap()), "{report}");
    }
    assert_eq!(digest(&cloned), cloned_before);

    // Keep an otherwise valid base label and Store identity, but move the
    // claimed index just past the declared two-member roster.
    let file = File::options().read(true).write(true).open(&cloned).unwrap();
    let mut raw = [0; POOL_LABEL_V1_WITH_DEVICE_LAYOUT_WIRE_SIZE];
    file.read_exact_at(&mut raw, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&raw).unwrap().unwrap();
    let label = decode_label(&raw).unwrap();
    assert_eq!(label.device_count, 2);
    let mut refuse_label = |index, count, reason: &str| {
        let mut malformed = label.clone();
        malformed.device_index = index;
        malformed.device_count = count;
        let sealed = seal_label_with_all_extensions(malformed, Some(&layout), None, None).unwrap();
        encode_label_with_all_extensions(&sealed, Some(&layout), None, None, &mut raw).unwrap();
        file.write_all_at(&raw, 0).unwrap();
        file.write_all_at(&raw, CAPACITY - POOL_LABEL_SIZE as u64).unwrap();
        file.sync_all().unwrap();
        let malformed_before = digest(&cloned);
        let refused = status(&[&cloned]);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let report: serde_json::Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("health").is_none(), "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(reason) && error.contains(cloned.to_str().unwrap()), "{report}");
        assert_eq!(digest(&cloned), malformed_before);
    };
    refuse_label(2, 2, "member index 2 is outside the declared roster of 2");
    refuse_label(0, 16_346, "declared member count 16346 is outside 1..=16345");
    refuse_label(0, 0, "declared member count 0 is outside 1..=16345");

    let complete: &[&Path] = &[&members[0], &members[1]];
    let degraded: &[&Path] = &[&members[0]];
    for (paths, health) in [(complete, "ONLINE"), (degraded, "DEGRADED")] {
        let result = status(paths);
        assert!(result.status.success(), "{result:?}");
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["state"], "EXPORTED", "{report}");
        assert_eq!(report["device_count"], 2, "{report}");
        assert_eq!(report["health"], health, "{report}");
    }
    assert_eq!(members.each_ref().map(|member| digest(member)), before);
    assert!(!claim.exists(), "offline status leaked the Pool claim");
}

#[test]
#[ignore = "requires an isolated Linux guest with FUSE and an empty /run/tidefs"]
fn pool_import_refuses_ambiguous_mounted_roster_before_writing() {
    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), true);
    let mount = work.path().join("mount");
    fs::create_dir(&mount).unwrap();
    let before = members.each_ref().map(|p| digest(p));
    for paths in [members.clone(), [members[1].clone(), members[0].clone()]] {
        let output = Command::new("timeout")
            .args(["--kill-after=2s", "10s", env!("CARGO_BIN_EXE_tidefsctl")])
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args(["pool", "import", &pool.name, "--foreground", "--mountpoint"])
            .arg(&mount)
            .arg("--devices")
            .args(paths)
            .output()
            .unwrap();
        if matches!(output.status.code(), Some(124 | 137)) {
            let _ = Command::new("fusermount3").arg("-uz").arg(&mount).output();
        }
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(AMBIGUOUS),
            "{output:?}"
        );
        assert_eq!(members.each_ref().map(|p| digest(p)), before);
    }
}

#[test]
#[ignore = "requires Linux FUSE and writable TideFS runtime directories"]
fn background_import_reports_ambiguous_replay_keys_before_launch() {
    let work = tempfile::tempdir().unwrap();
    let collision_dir = work.path().join("collision");
    fs::create_dir(&collision_dir).unwrap();
    let (members, _, pool) = fixture(&collision_dir, true);
    let claim = Path::new("/run/tidefs/import").join(uuid_hex(&pool.uuid));
    assert!(!claim.exists(), "fixture Pool already claimed");
    let fingerprint = || members.each_ref().map(|member| {
        (digest(member), fs::metadata(member).unwrap().modified().unwrap())
    });
    let before = fingerprint();
    let import = |name: &str, paths: &[PathBuf]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args(["pool", "import", name, "--devices"]).args(paths);
        command
    };
    let export = |name: &str| Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "export", name]).output().unwrap();
    for (json, paths) in [(true, members.clone()), (false, [members[1].clone(), members[0].clone()])] {
        let mount = work.path().join(if json { "json-mount" } else { "text-mount" });
        let output = import(&pool.name, &paths).arg("--mountpoint").arg(&mount)
            .args(json.then_some("--json")).output().unwrap();
        if output.status.success() {
            let cleanup = export(&pool.name);
            panic!("a colliding roster started an owner: {output:?}; export: {cleanup:?}");
        }
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let diagnostic = if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
            report["error"].as_str().unwrap().to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        };
        assert!(diagnostic.contains(AMBIGUOUS) && !diagnostic.contains("; log: "), "{diagnostic}");
        assert!(!mount.exists() && !claim.exists(), "{diagnostic}");
        assert_eq!(fingerprint(), before);
    }

    // The empty collision fixture has no filesystem root to reopen. Verify
    // that read-only import passes this gate and reaches key preflight.
    let read_only = import(&pool.name, &members).args(["--no-mount", "--read-only", "--json"])
        .env_remove("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX").output().unwrap();
    assert_eq!(read_only.status.code(), Some(1), "{read_only:?}");
    let report: serde_json::Value = serde_json::from_slice(&read_only.stdout).unwrap();
    assert!(report["error"].as_str().unwrap().contains("missing root authentication key"), "{report}");
    assert!(!claim.exists());
    assert_eq!(fingerprint(), before);

    let control_dir = work.path().join("distinct");
    fs::create_dir(&control_dir).unwrap();
    let (distinct, _, control_pool) = fixture(&control_dir, false);
    let output = import(&control_pool.name, &distinct).args(["--no-mount", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let cleanup = export(&control_pool.name);
    assert!(cleanup.status.success(), "{cleanup:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["state"], "Active", "{report}");
    assert_eq!(report["read_only"], false, "{report}");
    assert_eq!(report["pool_uuid"], uuid_hex(&control_pool.uuid), "{report}");
    assert!(!Path::new("/run/tidefs/import").join(uuid_hex(&control_pool.uuid)).exists());
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires Linux FUSE and writable TideFS runtime directories"]
fn background_writable_import_reports_missing_durable_member_indices() {
    let work = tempfile::tempdir().unwrap();
    let (members, _, pool) = fixture(work.path(), false);
    let claim = Path::new("/run/tidefs/import").join(uuid_hex(&pool.uuid));
    assert!(!claim.exists(), "fixture Pool already claimed");
    let fingerprint = || members.each_ref().map(|member| {
        (digest(member), fs::metadata(member).unwrap().modified().unwrap())
    });
    let before = fingerprint();
    let import = |paths: &[PathBuf]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args(["pool", "import", &pool.name, "--devices"]).args(paths);
        command
    };
    let export = || Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "export", &pool.name]).output().unwrap();

    for (index, present) in members.iter().enumerate() {
        let mount = work.path().join(format!("missing-{}", 1 - index));
        let machine = index == 0;
        let output = import(std::slice::from_ref(present)).arg("--mountpoint").arg(&mount)
            .args(machine.then_some("--json")).output().unwrap();
        if output.status.success() {
            let cleanup = export();
            panic!("a partial roster started a writer: {output:?}; export: {cleanup:?}");
        }
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let diagnostic = if machine {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
            report["error"].as_str().unwrap().to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        };
        assert!(diagnostic.contains(&format!("required devices unavailable: indices [{}]", 1 - index)), "{diagnostic}");
        assert!(!mount.exists() && !claim.exists(), "{diagnostic}");
        assert_eq!(fingerprint(), before);
    }

    let survivor = &members[..1];
    let read_only = import(survivor).args(["--no-mount", "--read-only", "--json"])
        .env_remove("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX").output().unwrap();
    assert_eq!(read_only.status.code(), Some(1), "{read_only:?}");
    let report: serde_json::Value = serde_json::from_slice(&read_only.stdout).unwrap();
    assert!(report["error"].as_str().unwrap().contains("missing root authentication key"), "{report}");
    assert!(!claim.exists());
    assert_eq!(fingerprint(), before);

    let started = import(&members).args(["--no-mount", "--json"]).output().unwrap();
    assert!(started.status.success(), "{started:?}");
    let reused = import(survivor).args(["--no-mount", "--json"])
        .env_remove("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX").output().unwrap();
    let cleanup = export();
    assert!(cleanup.status.success(), "{cleanup:?}");
    assert!(reused.status.success(), "{reused:?}");
    let started: serde_json::Value = serde_json::from_slice(&started.stdout).unwrap();
    let reused: serde_json::Value = serde_json::from_slice(&reused.stdout).unwrap();
    assert_eq!(reused["pid"], started["pid"]);
    assert_eq!(reused["already_owned"], true, "{reused}");
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn offline_volume_create_refuses_before_writing_any_member() {
    for colliding in [true, false] {
        let work = tempfile::tempdir().unwrap();
        let (members, _, pool) = fixture(work.path(), colliding);
        let claim = Path::new("/run/tidefs/import/").join(uuid_hex(&pool.uuid));
        assert!(!claim.exists(), "fixture Pool already claimed");
        for (index, paths) in [members.clone(), [members[1].clone(), members[0].clone()]]
            .into_iter()
            .enumerate()
        {
            let before = members.each_ref().map(|member| {
                let file = File::options().write(true).open(member).unwrap();
                // Detect an ACTIVE label write even if export restores its bytes.
                file.set_modified(UNIX_EPOCH + Duration::from_secs(86_400))
                    .unwrap();
                (digest(member), file.metadata().unwrap().modified().unwrap())
            });
            let volume = format!("{}/vol-{index}", pool.name);
            let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
                .args([
                    "volume",
                    "create",
                    &volume,
                    "--size",
                    "8388608",
                    "--devices",
                ])
                .args(paths)
                .output()
                .unwrap();
            assert!(
                !claim.exists(),
                "offline command leaked the Pool claim: {output:?}"
            );
            if colliding {
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains(AMBIGUOUS),
                    "{output:?}"
                );
                assert_eq!(
                    members
                        .each_ref()
                        .map(|p| (digest(p), fs::metadata(p).unwrap().modified().unwrap())),
                    before,
                    "refusal wrote a Pool member: {output:?}"
                );
            } else {
                assert!(output.status.success(), "{output:?}");
            }
        }
    }
}
