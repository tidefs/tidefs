// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(feature = "diagnostics")]

use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;
use tidefs_pool_scan::committed_root::{write_committed_root_entry, COMMITTED_ROOT_ENTRY_SIZE};
use tidefs_pool_scan::segment::{
    build_system_area, SegmentDescriptor, SegmentState, SYSTEM_AREA_HEADER_SIZE,
};
use tidefs_types_pool_label_core::{
    encode_label, seal_label, PoolLabelV1, PoolState, POOL_LABEL_SIZE, POOL_LABEL_V1_EXT_WIRE_SIZE,
};

#[cfg(target_os = "linux")]
#[test]
fn diagnostic_json_stdout_failure_is_a_cli_error() {
    let full = File::options().write(true).open("/dev/full").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["diag", "--json"])
        .stdout(Stdio::from(full))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("tidefsctl diag: failed to write support bundle to stdout:"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[cfg(target_os = "linux")]
#[test]
fn kernel_status_stdout_failure_does_not_copy_the_passive_report() {
    let work = tempfile::tempdir().unwrap();
    let missing = work.path().join("missing-control");
    let regular = work.path().join("regular-control");
    let payload = b"not a control device";
    fs::write(&regular, payload).unwrap();
    for (path, state, kind) in [
        (missing.as_path(), "missing", "missing"),
        (regular.as_path(), "wrong-type", "regular-file"),
        (Path::new("/dev/null"), "character-device-present", "character-device"),
    ] {
        for json in [false, true] {
            let status = || {
                let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
                command.args(["kernel", "status", "--control-dev"]).arg(path);
                if json {
                    command.arg("--json");
                }
                command
            };
            let normal = status().output().unwrap();
            assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
            if json {
                let report: Value = serde_json::from_slice(&normal.stdout).unwrap();
                assert_eq!(report["control_device"], path.to_str().unwrap());
                assert_eq!(report["device_state"], state, "{report}");
                assert_eq!(report["device_kind"], kind, "{report}");
                assert_eq!(report["control_endpoint_opened"], false);
                assert_eq!(report["readonly_status_calls_issued"], false);
            } else {
                let text = std::str::from_utf8(&normal.stdout).unwrap();
                assert!(text.starts_with(&format!("kernel_control_device: {}\n", path.display())), "{text}");
                for line in [format!("device_state: {state}"), format!("device_kind: {kind}"),
                    "control_endpoint_opened: false".to_owned(), "readonly_status_calls_issued: false".to_owned()] {
                    assert!(text.lines().any(|actual| actual == line), "{text}");
                }
            }
            let full = File::options().write(true).open("/dev/full").unwrap();
            let failed = status().stdout(Stdio::from(full)).output().unwrap();
            let error = String::from_utf8_lossy(&failed.stderr);
            assert_eq!(failed.status.code(), Some(1), "{error}");
            assert!(error.starts_with("tidefsctl kernel status: failed to write report to stdout:"), "{error}");
            assert_eq!(error.lines().count(), 1, "{error}");
            assert!(!error.contains(path.to_str().unwrap()), "{error}");
            assert_eq!(status().output().unwrap().stdout, normal.stdout);
        }
    }
    assert!(!missing.exists());
    assert_eq!(fs::read(regular).unwrap(), payload);
}

const SYSTEM_AREA: u64 = 512 * 1024;
const MEMBER_BYTES: u64 = 2 * SYSTEM_AREA;

fn write_member(path: &Path, index: u8, state: PoolState, txg: Option<u64>) {
    let mut system = build_system_area(&[], u32::from(txg.is_some()));
    if let Some(txg) = txg {
        write_committed_root_entry(&mut system, SYSTEM_AREA_HEADER_SIZE, txg, 1, 0, 0);
    }
    write_member_with_system_area(path, index, state, &system);
}

fn write_member_with_system_area(path: &Path, index: u8, state: PoolState, system: &[u8]) {
    write_member_with_area_extent(path, index, state, system, system.len() as u64);
}

fn write_member_with_area_extent(
    path: &Path,
    index: u8,
    state: PoolState,
    system: &[u8],
    declared_size: u64,
) {
    let mut label = PoolLabelV1::new([1; 16], [index + 2; 16], "diagnostic");
    label.pool_state = state;
    label.device_index = u32::from(index);
    label.device_count = 2;
    label.device_capacity_bytes = MEMBER_BYTES;
    label.system_area_pointer = SYSTEM_AREA;
    label.system_area_size = declared_size;
    let label = seal_label(label).unwrap();
    let mut wire = [0; POOL_LABEL_V1_EXT_WIRE_SIZE];
    encode_label(&label, &mut wire).unwrap();

    let file = File::create(path).unwrap();
    file.set_len(MEMBER_BYTES).unwrap();
    file.write_all_at(&wire, 0).unwrap();
    file.write_all_at(system, SYSTEM_AREA).unwrap();
    file.write_all_at(&wire, MEMBER_BYTES - POOL_LABEL_SIZE as u64)
        .unwrap();
    file.sync_all().unwrap();
}

fn diagnostic_pools(members: &[&Path]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["diag", "--json", "--devices"])
        .args(members)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let bundle: Value = serde_json::from_slice(&output.stdout).unwrap();
    bundle["pools"].clone()
}

fn diag(members: &[&Path]) -> Value {
    let pools = diagnostic_pools(members);
    assert_eq!(pools["entries"].as_array().unwrap().len(), 1);
    pools
}

#[test]
fn offline_pool_evidence_requires_supported_agreeing_label_features() {
    use tidefs_types_pool_label_core::{decode_label, features};

    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("member-a");
    let second = temp.path().join("member-b");
    let future_feature = 1 << 63;
    let rewrite_features = |path: &Path, incompat, ro_compat, compat| {
        let file = File::options().read(true).write(true).open(path).unwrap();
        let mut wire = [0; POOL_LABEL_V1_EXT_WIRE_SIZE];
        file.read_exact_at(&mut wire, 0).unwrap();
        let mut label = decode_label(&wire).unwrap();
        label.features_incompat = incompat;
        label.features_ro_compat = ro_compat;
        label.features_compat = compat;
        encode_label(&seal_label(label).unwrap(), &mut wire).unwrap();
        file.write_all_at(&wire, 0).unwrap();
        file.write_all_at(&wire, MEMBER_BYTES - POOL_LABEL_SIZE as u64).unwrap();
        file.sync_all().unwrap();
    };

    write_member(&first, 0, PoolState::Exported, Some(40));
    write_member(&second, 1, PoolState::Exported, Some(41));
    let control = diag(&[&first, &second]);
    assert_eq!(control["entries"][0]["latest_txg"], 41);

    for (incompat, ro_compat, compat, fact_set) in [
        (future_feature, 0, 0, "exported-label-only-unsupported-features"),
        (0, future_feature, 0, "exported-label-only-unsupported-features"),
        (0, 0, future_feature, "exported-label-only-unsupported-features"),
        (0, 0, features::DEVICE_CLASS_AWARE, "exported-label-only-conflicting-features"),
    ] {
        rewrite_features(&first, 0, 0, 0);
        rewrite_features(&second, incompat, ro_compat, compat);
        for paths in [[first.as_path(), second.as_path()], [second.as_path(), first.as_path()]] {
            let report = diag(&paths);
            let entry = &report["entries"][0];
            assert_eq!(entry["latest_txg"], Value::Null, "unadmitted label features: {report}");
            assert_eq!(report["availability"], "limited", "{report}");
            assert_eq!(entry["fact_set"], fact_set);
            assert_eq!(entry["state"], "EXPORTED");
            assert_eq!(entry["committed_root_count"], 0);
        }
    }
}

#[test]
fn offline_pool_evidence_uses_the_extent_from_the_selected_label() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member-with-different-label-copies");
    write_member(&member, 0, PoolState::Exported, Some(41));

    let file = File::options().read(true).write(true).open(&member).unwrap();
    let mut leading = [0; POOL_LABEL_V1_EXT_WIRE_SIZE];
    file.read_exact_at(&mut leading, 0).unwrap();
    let mut rejected = tidefs_types_pool_label_core::decode_label(&leading).unwrap();
    // The primary copy has a damaged name but a checked label checksum. The
    // intact backup identifies the Pool and its own distinct root table.
    rejected.pool_name[0] = 0xff;
    rejected.system_area_pointer = SYSTEM_AREA + 4096;
    let mut old_system = build_system_area(&[], 1);
    write_committed_root_entry(&mut old_system, SYSTEM_AREA_HEADER_SIZE, 42, 1, 0, 0);
    let rejected = seal_label(rejected).unwrap();
    encode_label(&rejected, &mut leading).unwrap();
    file.write_all_at(&leading, 0).unwrap();
    file.write_all_at(&old_system, rejected.system_area_pointer).unwrap();
    file.sync_all().unwrap();

    let report = diag(&[&member]);
    let entry = &report["entries"][0];
    assert_eq!(report["availability"], "available", "{report}");
    assert_eq!(entry["name"], "diagnostic");
    assert_eq!(entry["latest_txg"], 41, "unselected root extent: {report}");
}

#[test]
fn segment_root_uses_the_open_member_after_its_path_is_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member");
    let replacement = temp.path().join("replacement");
    for (path, txg, offset) in [
        (&member, 41, SYSTEM_AREA + 4096),
        (&replacement, 42, SYSTEM_AREA + 8192),
    ] {
        let segment = SegmentDescriptor::new(
            1, offset, COMMITTED_ROOT_ENTRY_SIZE as u64, SegmentState::Sealed,
        );
        let system = build_system_area(&[segment], 0);
        write_member_with_system_area(path, 0, PoolState::Exported, &system);
        let mut footer = [0; COMMITTED_ROOT_ENTRY_SIZE];
        write_committed_root_entry(&mut footer, 0, txg, 1, 1, offset);
        let file = File::options().write(true).open(path).unwrap();
        file.write_all_at(&footer, offset).unwrap();
        file.sync_all().unwrap();
    }
    let mut scan = tidefs_pool_scan::scan_diagnostic_pools(std::slice::from_ref(&member)).unwrap();
    let selected = scan.pools.get_mut(&[1; 16]).unwrap().as_mut().unwrap();

    fs::rename(replacement, &member).unwrap();
    assert_eq!(selected.segment_root().unwrap().unwrap().commit_group, 41);
    assert_eq!(diag(&[&member])["entries"][0]["latest_txg"], 42);
}

#[test]
fn offline_pool_evidence_reports_inputs_without_valid_labels() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member");
    let blank = temp.path().join("private-blank-device");
    File::create(&blank).unwrap().set_len(MEMBER_BYTES).unwrap();
    write_member(&member, 0, PoolState::Exported, Some(41));

    let complete = diag(&[&member]);
    assert_eq!(complete["availability"], "available", "{complete}");
    assert_eq!(complete["entries"][0]["latest_txg"], 41);
    for paths in [[member.as_path(), blank.as_path()], [blank.as_path(), member.as_path()]] {
        let report = diag(&paths);
        assert_eq!(report["entries"], complete["entries"]);
        assert_eq!(report["availability"], "limited", "omitted input not reported: {report}");
        assert!(report["note"].as_str().unwrap().contains("1 supplied device had no valid TideFS label"));
        assert!(!report.to_string().contains("private-blank-device"));
    }
    let empty = diagnostic_pools(&[&blank]);
    assert_eq!(empty["availability"], "unavailable", "{empty}");
    assert_eq!(empty["entries"], serde_json::json!([]));
    assert!(!empty.to_string().contains("private-blank-device"));
}

#[test]
fn offline_pool_evidence_survives_unreadable_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member");
    let missing = temp.path().join("private-missing-member");
    let directory = temp.path().join("private-directory");
    fs::create_dir(&directory).unwrap();
    write_member(&member, 0, PoolState::Exported, Some(41));

    let complete = diag(&[&member]);
    assert_eq!(complete["availability"], "available", "{complete}");
    assert_eq!(complete["entries"][0]["latest_txg"], 41);
    for paths in [[&member, &missing, &directory], [&directory, &missing, &member]] {
        let report = diagnostic_pools(&paths.map(|path| path.as_path()));
        assert_eq!(report["entries"], complete["entries"], "{report}");
        assert_eq!(report["availability"], "limited", "{report}");
        assert_eq!(report["note"], "2 supplied devices could not be opened or read");
        assert!(!report.to_string().contains("private-"));
    }
    let unavailable = diagnostic_pools(&[&missing]);
    assert_eq!(unavailable["availability"], "unavailable", "{unavailable}");
    assert_eq!(unavailable["entries"], serde_json::json!([]));
    assert_eq!(unavailable["note"], "1 supplied device could not be opened or read");

    let alias = temp.path().join("alias");
    fs::hard_link(&member, &alias).unwrap();
    let duplicate = diagnostic_pools(&[&member, &missing, &alias]);
    assert_eq!(duplicate["availability"], "unavailable", "{duplicate}");
    assert_eq!(duplicate["entries"], serde_json::json!([]));
    assert!(!duplicate.to_string().contains("private-"));
}

#[test]
fn offline_pool_evidence_refuses_repeated_paths_even_if_unreadable() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member");
    let missing = temp.path().join("private-repeated-device");
    write_member(&member, 0, PoolState::Exported, Some(41));

    let control = diag(&[&member, &missing]);
    assert_eq!(control["availability"], "limited", "{control}");
    assert_eq!(control["entries"][0]["latest_txg"], 41);
    for paths in [[&member, &missing, &missing], [&missing, &member, &missing]] {
        let report = diagnostic_pools(&paths.map(|path| path.as_path()));
        assert_eq!(report["availability"], "unavailable", "{report}");
        assert_eq!(report["entries"], serde_json::json!([]));
        assert!(!report.to_string().contains("private-repeated-device"));
    }
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires root and Linux loop devices in an isolated guest"]
fn offline_segment_root_refuses_overlapping_loop_members() {
    use std::path::PathBuf;

    struct ReadOnlyLoop(PathBuf);
    impl ReadOnlyLoop {
        fn attach(image: &Path, offset: u64) -> Self {
            let output = Command::new("losetup")
                .args(["--find", "--show", "--read-only", "--offset"])
                .arg(offset.to_string())
                .arg("--sizelimit")
                .arg(MEMBER_BYTES.to_string())
                .arg(image)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            Self(String::from_utf8(output.stdout).unwrap().trim().into())
        }
    }
    impl Drop for ReadOnlyLoop {
        fn drop(&mut self) {
            let status = Command::new("losetup").arg("--detach").arg(&self.0).status().unwrap();
            assert!(status.success(), "could not release own loop {:?}", self.0);
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("member-a");
    let b = temp.path().join("member-b");
    write_member(&a, 0, PoolState::Exported, Some(40));
    write_member(&b, 1, PoolState::Exported, Some(41));
    let a = fs::read(a).unwrap();
    let b = fs::read(b).unwrap();

    // At the overlapping offset, the first member's backup label lies
    // before the second member's first byte. Both still have valid labels.
    for (offset, expected) in [(MEMBER_BYTES, Some(41)), (MEMBER_BYTES - 128 * 1024, None)] {
        let image = temp.path().join(format!("private-image-{offset}"));
        let file = File::create(&image).unwrap();
        file.write_all_at(&a, 0).unwrap();
        file.write_all_at(&b, offset).unwrap();
        file.sync_all().unwrap();
        drop(file);
        let before = fs::read(&image).unwrap();
        let first = ReadOnlyLoop::attach(&image, 0);
        let second = ReadOnlyLoop::attach(&image, offset);
        for paths in [[first.0.as_path(), second.0.as_path()], [second.0.as_path(), first.0.as_path()]] {
            let report = diag(&paths);
            let entry = &report["entries"][0];
            assert_eq!(entry["state"], "EXPORTED", "{report}");
            assert_eq!(entry["device_count"], 2, "{report}");
            assert_eq!(entry["latest_txg"], serde_json::json!(expected), "{report}");
            if expected.is_some() {
                assert_eq!(report["availability"], "available", "{report}");
                assert_eq!(entry["committed_root_count"], 1, "{report}");
            } else {
                assert_eq!(report["availability"], "limited", "{report}");
                assert_eq!(entry["committed_root_count"], 0, "{report}");
                assert_eq!(entry["fact_set"], "exported-label-only-overlapping-member-ranges", "{report}");
            }
            assert!(!report.to_string().contains("/dev/loop"));
            assert!(!report.to_string().contains("private-image"));
        }
        assert_eq!(fs::read(&image).unwrap(), before);
    }
}

#[test]
fn offline_pool_evidence_requires_root_agreement_at_the_latest_txg() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("root-agreement-first");
    let second = temp.path().join("root-agreement-second");
    let footer_offset = 3 * SYSTEM_AREA / 4;
    let segment = SegmentDescriptor::new(
        8, footer_offset, COMMITTED_ROOT_ENTRY_SIZE as u64, SegmentState::Sealed,
    );

    for (second_roots, use_footer, expected) in [
        (vec![(41, 2)], false, None),
        (vec![(41, 2)], true, None),
        (vec![(41, 1)], true, Some(41)),
        (vec![(41, 2), (42, 3)], false, Some(42)),
    ] {
        let mut system = build_system_area(&[], 2);
        write_committed_root_entry(&mut system, SYSTEM_AREA_HEADER_SIZE, 40, 1, 0, 0);
        write_committed_root_entry(
            &mut system, SYSTEM_AREA_HEADER_SIZE + COMMITTED_ROOT_ENTRY_SIZE, 41, 1, 0, 0,
        );
        write_member_with_system_area(&first, 0, PoolState::Exported, &system);

        if use_footer {
            let system = build_system_area(std::slice::from_ref(&segment), 0);
            write_member_with_system_area(&second, 1, PoolState::Exported, &system);
            let (txg, object) = second_roots[0];
            let mut footer = [0; COMMITTED_ROOT_ENTRY_SIZE];
            write_committed_root_entry(&mut footer, 0, txg, object, 8, footer_offset);
            let file = File::options().write(true).open(&second).unwrap();
            file.write_all_at(&footer, footer_offset).unwrap();
            file.sync_all().unwrap();
        } else {
            let mut system = build_system_area(&[], second_roots.len() as u32);
            for (index, (txg, object)) in second_roots.into_iter().enumerate() {
                write_committed_root_entry(
                    &mut system, SYSTEM_AREA_HEADER_SIZE + index * COMMITTED_ROOT_ENTRY_SIZE,
                    txg, object, 0, 0,
                );
            }
            write_member_with_system_area(&second, 1, PoolState::Exported, &system);
        }

        for paths in [[first.as_path(), second.as_path()], [second.as_path(), first.as_path()]] {
            let report = diag(&paths);
            let entry = &report["entries"][0];
            assert_eq!(entry["latest_txg"], serde_json::json!(expected), "ambiguous root: {report}");
            assert_eq!(entry["committed_root_count"], u32::from(expected.is_some()));
            if expected.is_none() {
                assert_eq!(report["availability"], "limited", "{report}");
                assert_eq!(entry["fact_set"], "exported-label-only-conflicting-roots");
            } else {
                assert_eq!(report["availability"], "available", "{report}");
            }
            assert!(!report.to_string().contains("root-agreement-first"));
        }
    }
}

#[test]
fn concurrent_diagnostics_keep_each_published_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let output_dir = temp.path().join("bundles");
    fs::create_dir(&output_dir).unwrap();
    let members: Vec<_> = (1..=8)
        .map(|txg| {
            let member = temp.path().join(format!("member-{txg}"));
            write_member(&member, 0, PoolState::Exported, Some(txg));
            (txg, member)
        })
        .collect();
    let children: Vec<_> = members
        .iter()
        .map(|(txg, member)| {
            let child = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
                .arg("diag")
                .arg("--output")
                .arg(&output_dir)
                .arg("--devices")
                .arg(member)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            (*txg, child)
        })
        .collect();
    let completed: Vec<_> = children
        .into_iter()
        .map(|(txg, child)| (txg, child.wait_with_output().unwrap()))
        .collect();

    let mut paths = std::collections::BTreeSet::new();
    for (txg, output) in completed {
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        let path = stderr
            .lines()
            .find_map(|line| line.strip_prefix("tidefsctl diag: support bundle written to "))
            .unwrap();
        assert!(paths.insert(path.to_owned()), "two diagnostics published to {path}");
        let bundle: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(bundle["pools"]["entries"][0]["latest_txg"], txg);
    }
    assert_eq!(fs::read_dir(output_dir).unwrap().count(), paths.len());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires strace syscall injection"]
fn diagnostic_bundle_reports_the_named_file_on_directory_sync_failure() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().canonicalize().unwrap().join("bundles");
    fs::create_dir(&directory).unwrap();
    let member = temp.path().join("member");
    write_member(&member, 0, PoolState::Exported, Some(41));
    let trace = temp.path().join("directory-sync.trace");

    let output = Command::new("strace")
        .args(["-y", "-e", "trace=fsync", "-e", "inject=fsync:error=EIO", "-P"])
        .arg(&directory)
        .arg("-o").arg(&trace)
        .arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .arg("diag").arg("--output").arg(&directory).arg("--devices").arg(&member)
        .output().unwrap();
    let calls = fs::read_to_string(trace).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}\n{calls}");
    assert!(calls.contains("EIO") && calls.contains("(INJECTED)"), "{calls}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(!stderr.contains("support bundle written to"), "{stderr}");

    let mut entries = fs::read_dir(directory).unwrap();
    let path = entries.next().unwrap().unwrap().path();
    assert!(entries.next().is_none());
    assert_eq!(path.extension().unwrap(), "json");
    assert!(stderr.contains("support bundle was named but directory sync failed"), "{stderr}");
    assert!(stderr.contains(path.to_str().unwrap()), "{stderr}");
    let bundle: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(bundle["redacted"], true);
    assert_eq!(bundle["pools"]["entries"][0]["latest_txg"], 41);
}

#[test]
fn offline_pool_evidence_requires_the_complete_system_root_table() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("root-table-member");
    let sibling = temp.path().join("sibling");
    write_member(&sibling, 1, PoolState::Exported, Some(40));

    let mut system = build_system_area(&[], 2);
    // Both records fit on the file, but the label can exclude part of the second.
    write_committed_root_entry(&mut system, SYSTEM_AREA_HEADER_SIZE, 41, 1, 0, 0);
    let complete = system.len() as u64;
    for (declared, expected) in [
        (complete - 1, None),
        (MEMBER_BYTES - SYSTEM_AREA + 1, None),
        (complete, Some(41)),
    ] {
        write_member_with_area_extent(&member, 0, PoolState::Exported, &system, declared);
        let report = diag(&[&member]);
        assert_eq!(
            report["entries"][0]["latest_txg"],
            serde_json::json!(expected),
            "inconsistent extent: {report}"
        );
        assert_eq!(
            report["availability"],
            if expected.is_some() { "available" } else { "limited" }
        );
        let together = diag(&[&member, &sibling]);
        assert_eq!(together["availability"], "available", "{together}");
        assert_eq!(together["entries"][0]["latest_txg"], expected.unwrap_or(40));
    }
}

#[test]
fn offline_segment_root_refuses_a_shortened_member() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("private-shortened-member");
    write_member(&member, 0, PoolState::Exported, Some(41));
    let file = File::options().write(true).open(&member).unwrap();

    for (length, expected) in [(MEMBER_BYTES, Some(41)), (MEMBER_BYTES - 1, None), (MEMBER_BYTES, Some(41))] {
        // The size change leaves the primary label and the root table intact.
        file.set_len(length).unwrap();
        file.sync_all().unwrap();
        let before = fs::read(&member).unwrap();
        let report = diag(&[&member]);
        let entry = &report["entries"][0];
        assert_eq!(entry["state"], "EXPORTED", "{report}");
        assert_eq!(entry["latest_txg"], serde_json::json!(expected), "{report}");
        if expected.is_none() {
            assert_eq!(report["availability"], "limited", "{report}");
            assert_eq!(entry["committed_root_count"], 0, "{report}");
            assert_eq!(entry["fact_set"], "exported-label-only-short-member", "{report}");
        } else {
            assert_eq!(report["availability"], "available", "{report}");
        }
        assert!(!report.to_string().contains("private-shortened-member"));
        assert_eq!(fs::read(&member).unwrap(), before);
    }
}

#[test]
fn unrelated_pool_does_not_change_diagnostic_topology_selection() {
    use tidefs_types_pool_label_core::{
        encode_label_with_extensions, seal_label_with_extensions, POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE,
    };

    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("topology-member");
    let other = temp.path().join("unrelated-member");
    let file = File::create(&member).unwrap();
    file.set_len(MEMBER_BYTES).unwrap();
    let mut label = PoolLabelV1::new([3; 16], [4; 16], "selected-topology");
    let roster = [label.device_guid];
    let layout = [0; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
    label.device_capacity_bytes = MEMBER_BYTES;
    for (generation, state, offset) in [
        (7, PoolState::Exported, 0),
        (8, PoolState::Active, MEMBER_BYTES - POOL_LABEL_SIZE as u64),
    ] {
        label.pool_state = state;
        label.topology_generation = generation;
        let sealed = seal_label_with_extensions(label.clone(), Some(&layout), Some(&roster)).unwrap();
        let mut wire = vec![0; POOL_LABEL_SIZE];
        encode_label_with_extensions(&sealed, Some(&layout), Some(&roster), &mut wire).unwrap();
        file.write_all_at(&wire, offset).unwrap();
    }
    file.sync_all().unwrap();
    write_member(&other, 0, PoolState::Exported, Some(41));

    let alone = diag(&[&member]);
    let selected = &alone["entries"][0];
    assert_eq!(alone["availability"], "limited", "{alone}");
    assert_eq!(selected["source"], "offline-device-scan");
    assert_eq!(selected["fact_set"], "imported-active-label-only", "{alone}");
    assert_eq!(selected["live_owner_required"], true);
    assert_eq!(selected["committed_root_count"], 0);
    assert!(selected["latest_txg"].is_null());
    for members in [
        [member.as_path(), other.as_path()],
        [other.as_path(), member.as_path()],
    ] {
        let together = diagnostic_pools(&members);
        let entries = together["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2, "{together}");
        let actual = entries.iter().find(|entry| entry["guid"] == selected["guid"]).unwrap();
        assert_eq!(actual, selected, "unrelated Pool changed selected label evidence");
        let unrelated = entries.iter().find(|entry| entry["name"] == "diagnostic").unwrap();
        assert_eq!(unrelated["latest_txg"], 41);
    }

    // The same member cannot establish two Pool identities.
    label.pool_guid = [5; 16];
    let sealed = seal_label_with_extensions(label, Some(&layout), Some(&roster)).unwrap();
    let mut wire = vec![0; POOL_LABEL_SIZE];
    encode_label_with_extensions(&sealed, Some(&layout), Some(&roster), &mut wire).unwrap();
    file.write_all_at(&wire, MEMBER_BYTES - POOL_LABEL_SIZE as u64).unwrap();
    file.sync_all().unwrap();
    let ambiguous = diagnostic_pools(&[&member, &other]);
    assert_eq!(ambiguous["availability"], "unavailable", "{ambiguous}");
    assert_eq!(ambiguous["entries"], serde_json::json!([]));
    assert!(!ambiguous.to_string().contains("topology-member"));
}

#[test]
fn conflicting_topology_does_not_hide_another_pools_evidence() {
    use tidefs_types_pool_label_core::{
        encode_label_with_extensions, seal_label_with_extensions, POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE,
    };

    let temp = tempfile::tempdir().unwrap();
    let conflict = temp.path().join("private-conflicting-member");
    let healthy = temp.path().join("healthy-member");
    let file = File::create(&conflict).unwrap();
    file.set_len(MEMBER_BYTES).unwrap();
    let layout = [0; POOL_LABEL_DEVICE_LAYOUT_V1_WIRE_SIZE];
    let roster = [[4; 16]];
    for (name, offset) in [
        ("first-name", 0),
        ("second-name", MEMBER_BYTES - POOL_LABEL_SIZE as u64),
    ] {
        let mut label = PoolLabelV1::new([3; 16], roster[0], name);
        label.pool_state = PoolState::Exported;
        label.topology_generation = 7;
        label.device_capacity_bytes = MEMBER_BYTES;
        let sealed = seal_label_with_extensions(label, Some(&layout), Some(&roster)).unwrap();
        let mut wire = vec![0; POOL_LABEL_SIZE];
        encode_label_with_extensions(&sealed, Some(&layout), Some(&roster), &mut wire).unwrap();
        file.write_all_at(&wire, offset).unwrap();
    }
    file.sync_all().unwrap();
    write_member(&healthy, 0, PoolState::Exported, Some(41));

    let expected = diag(&[&healthy]);
    assert_eq!(expected["availability"], "available", "{expected}");
    assert_eq!(expected["entries"][0]["latest_txg"], 41);
    for members in [
        [conflict.as_path(), healthy.as_path()],
        [healthy.as_path(), conflict.as_path()],
    ] {
        let together = diagnostic_pools(&members);
        assert_eq!(together["entries"], expected["entries"], "healthy Pool evidence was lost");
        assert_eq!(together["availability"], "limited", "{together}");
        assert!(together["note"].as_str().unwrap().contains("label selection"));
        assert!(!together.to_string().contains("private-conflicting-member"));
    }
    let failed = diagnostic_pools(&[&conflict]);
    assert_eq!(failed["availability"], "unavailable", "{failed}");
    assert_eq!(failed["entries"], serde_json::json!([]));
    assert!(failed["note"].as_str().unwrap().contains("label selection"));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn exported_store_roster_limits_are_reported_before_inspection() {
    let temp = tempfile::tempdir().unwrap();
    let members = [temp.path().join("mirror-a"), temp.path().join("mirror-b")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let create = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "pool", "create", "--no-mount", "diag-mirror", "--file-devices",
            "--redundancy", "replicated=2", "--json", "--devices",
        ])
        .args(&members)
        .output()
        .unwrap();
    assert!(create.status.success(), "{create:?}");
    let lock_dir = Path::new("/run/tidefs/import");
    let owner = tidefs_pool_import::pool_import_owned(&members, lock_dir, true, None).unwrap();
    let digest = |path: &std::path::PathBuf| {
        blake3::Hasher::new()
            .update_reader(File::open(path).unwrap())
            .unwrap()
            .finalize()
    };
    let before = members.each_ref().map(digest);

    for member in &members {
        let report = diag(&[member]);
        let entry = &report["entries"][0];
        assert_eq!(report["availability"], "limited", "{report}");
        assert_eq!(entry["fact_set"], "exported-label-only-roster-incomplete", "{report}");
        assert_eq!(entry["state"], "EXPORTED");
        assert_eq!(entry["device_count"], 2);
        assert_eq!(entry["live_owner_required"], serde_json::json!(false));
        assert!(entry["selected_composition_generation"].is_null());
        assert!(!report.to_string().contains(member.file_name().unwrap().to_str().unwrap()));
    }

    let both = members.each_ref().map(|member| member.as_path());
    let held = diag(&both);
    assert_eq!(held["entries"][0]["fact_set"], "exported-label-only-import-claim-held", "{held}");
    owner.export().unwrap();
    let idle = diag(&both);
    assert_eq!(idle["entries"][0]["fact_set"], "exported-label-only-no-selected-composition", "{idle}");
    assert_eq!(members.each_ref().map(digest), before);

    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, encode_label_with_all_extensions,
        seal_label_with_all_extensions, DeviceClass, PoolLifecycleKindV1, PoolLifecycleRecordV1,
    };
    let labels = members.each_ref().map(|member| {
        let file = File::options().read(true).write(true).open(member).unwrap();
        let mut wire = vec![0; POOL_LABEL_SIZE];
        file.read_exact_at(&mut wire, 0).unwrap();
        let layout = decode_device_layout_v1_bytes(&wire).unwrap().unwrap();
        (file, decode_label(&wire).unwrap(), layout)
    });
    let roster = labels.each_ref().map(|(_, label, _)| label.device_guid);
    let created: Value = serde_json::from_slice(&create.stdout).unwrap();
    let claim = lock_dir.join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let existing_record = "unreadable import record\n";
    enum Disagreement {
        DeviceClass,
        CommitGroup,
        Lifecycle,
    }
    // Keep the roster and both copies on each member consistent. Change
    // only one field between members so each refusal has a distinct cause.
    for (different, fact_set) in [
        (Disagreement::DeviceClass, "exported-label-only-conflicting-device-classes"),
        (Disagreement::CommitGroup, "exported-label-only-conflicting-commit-groups"),
        (Disagreement::Lifecycle, "exported-label-only-conflicting-lifecycle"),
    ] {
        for (index, (file, label, layout)) in labels.iter().enumerate() {
            let mut label = label.clone();
            let mut sequence = 1;
            if index == 1 {
                match different {
                    Disagreement::DeviceClass => {
                        assert_ne!(label.device_class, DeviceClass::Ssd);
                        label.device_class = DeviceClass::Ssd;
                    }
                    Disagreement::CommitGroup => label.commit_group += 1,
                    Disagreement::Lifecycle => sequence += 1,
                }
            }
            let record = PoolLifecycleRecordV1::new(
                sequence, label.topology_generation, PoolLifecycleKindV1::Clear, &[],
            ).unwrap();
            let capacity = label.device_capacity_bytes;
            let label = seal_label_with_all_extensions(label, Some(layout), Some(&roster), Some(record)).unwrap();
            let mut wire = vec![0; POOL_LABEL_SIZE];
            encode_label_with_all_extensions(&label, Some(layout), Some(&roster), Some(record), &mut wire).unwrap();
            for offset in [0, capacity - POOL_LABEL_SIZE as u64] {
                file.write_all_at(&wire, offset).unwrap();
            }
            file.sync_all().unwrap();
        }
        let split = members.each_ref().map(digest);
        for claim_present in [false, true] {
            if claim_present {
                fs::write(&claim, existing_record).unwrap();
            }
            for paths in [both, [both[1], both[0]]] {
                let report = diag(&paths);
                let entry = &report["entries"][0];
                assert_eq!(report["availability"], "limited", "{report}");
                assert_eq!(entry["fact_set"], fact_set, "{report}");
                assert_eq!(entry["state"], "EXPORTED");
                assert_eq!(entry["committed_root_count"], 0);
                assert!(entry["selected_composition_generation"].is_null());
                assert!(!report.to_string().contains("mirror-a"));
                assert!(!report.to_string().contains("mirror-b"));
            }
            if claim_present {
                assert_eq!(fs::read_to_string(&claim).unwrap(), existing_record);
                fs::remove_file(&claim).unwrap();
            } else {
                assert!(!claim.exists());
            }
        }
        assert_eq!(members.each_ref().map(digest), split);
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn encrypted_exported_pool_diagnostics_report_the_keyless_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("private-encrypted-member");
    let envelope = temp.path().join("private-key-envelope");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let create = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .env(tidefs_local_filesystem::ROOT_AUTHENTICATION_ENV_VAR, "42".repeat(32))
        .args([
            "pool", "create", "--no-mount", "diag-encrypted", "--file-devices", "--json",
            "--feature-flags", "encryption", "--encryption-envelope",
        ])
        .arg(&envelope)
        .arg("--devices")
        .arg(&member)
        .output()
        .unwrap();
    assert!(create.status.success(), "{create:?}");
    let digest = |path: &Path| {
        blake3::Hasher::new()
            .update_reader(File::open(path).unwrap())
            .unwrap()
            .finalize()
    };
    let member_digest = digest(&member);
    let envelope_digest = digest(&envelope);
    let created: Value = serde_json::from_slice(&create.stdout).unwrap();
    let claim = Path::new("/run/tidefs/import")
        .join(created["pool_guid"].as_str().unwrap().replace('-', ""));

    for existing_record in [false, true] {
        if existing_record {
            // This record requires operator recovery; keyless diagnostics do not inspect it.
            fs::write(&claim, "unreadable import record\n").unwrap();
        }
        let report = diag(&[&member]);
        let entry = &report["entries"][0];
        assert_eq!(report["availability"], "limited", "{report}");
        assert_eq!(entry["fact_set"], "exported-label-only-encryption-key-required", "{report}");
        assert_eq!(entry["state"], "EXPORTED");
        assert_eq!(entry["committed_root_count"], 0);
        assert!(entry["selected_composition_generation"].is_null());
        assert!(entry["latest_txg"].is_null());
        assert!(!report.to_string().contains("private-"));
        if existing_record {
            assert_eq!(fs::read_to_string(&claim).unwrap(), "unreadable import record\n");
            fs::remove_file(&claim).unwrap();
        } else {
            assert!(!claim.exists());
        }
    }
    assert_eq!(digest(&member), member_digest);
    assert_eq!(digest(&envelope), envelope_digest);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated Linux guest with a writable /run/tidefs"]
fn ordinary_exported_diag_reports_only_a_checked_composition() {
    use std::os::unix::fs::MetadataExt;
    use tidefs_local_object_store::{pool::AdmittedPoolOpen, StoreOptions};
    use tidefs_pool_import::pool_import_owned_for_named_fixed_roster;
    use tidefs_pool_runtime::PoolRuntime;

    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("private-diagnostic-member");
    let members = std::slice::from_ref(&member);
    let lock_dir = Path::new("/run/tidefs/import");
    let name = "diag-composition";
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let create = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "pool",
            "create",
            "--no-mount",
            name,
            "--file-devices",
            "--json",
            "--devices",
        ])
        .arg(&member)
        .output()
        .unwrap();
    assert!(create.status.success(), "{create:?}");
    let created: Value = serde_json::from_slice(&create.stdout).unwrap();
    assert_eq!(created["committed_root_epoch"], 1);
    let pool_guid = tidefs_pool_scan::scan_labels(members).unwrap()[0].pool_guid.unwrap();
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&member).unwrap())
            .unwrap()
            .finalize()
    };
    let inspect = |availability, fact_set, generation: Option<u64>, owner_required| {
        let before = digest();
        let report = diag(&[&member]);
        let entry = &report["entries"][0];
        assert_eq!(report["availability"], availability, "{report}");
        assert_eq!(entry["fact_set"], fact_set, "{report}");
        assert_eq!(entry["name"], name);
        assert_eq!(entry["state"], "EXPORTED");
        assert_eq!(entry["live_owner_required"], owner_required);
        assert_eq!(entry["committed_root_count"], u32::from(generation.is_some()));
        assert_eq!(
            entry["selected_composition_generation"],
            serde_json::json!(generation)
        );
        assert!(entry["latest_txg"].is_null());
        assert!(!report.to_string().contains("private-diagnostic-member"));
        assert_eq!(digest(), before);
    };

    inspect(
        "limited", "exported-label-only-no-selected-composition", None, false,
    );

    let mut owner =
        pool_import_owned_for_named_fixed_roster(members, lock_dir, pool_guid, name).unwrap();
    let claim_path = lock_dir.join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let live_claim = fs::read_to_string(&claim_path).unwrap();
    inspect("limited", "exported-label-only-import-claim-held", None, true);
    assert_eq!(fs::read_to_string(&claim_path).unwrap(), live_claim);
    let pool = owner
        .open_fixed_roster_pool(temp.path(), &StoreOptions::default(), AdmittedPoolOpen::Writable)
        .unwrap();
    let mut runtime = PoolRuntime::open(pool).unwrap();
    owner.activate_admitted_labels().unwrap();
    runtime.replace_pool_properties(Default::default()).unwrap();
    runtime.replace_pool_properties(Default::default()).unwrap();
    let generation = runtime.generation();
    assert_eq!(generation, 2);
    drop(runtime);
    owner.export().unwrap();
    inspect(
        "available", "exported-offline-selected-composition", Some(generation), false,
    );

    // Keep the real boot and namespace fields, but use a PID above Linux's
    // pid_max. This is a stale ordinary record, not a malformed record.
    let (_, identity) = live_claim.split_once(' ').unwrap();
    let dead_claim = format!("{} {identity}", i32::MAX);
    for (record, fact_set) in [
        (dead_claim.clone(), "exported-label-only-import-recovery-required"),
        (format!("carrier {dead_claim}"), "exported-label-only-import-recovery-required"),
        ("malformed record\n".to_owned(), "exported-label-only-composition-unavailable"),
    ] {
        fs::write(&claim_path, &record).unwrap();
        let original_inode = fs::metadata(&claim_path).unwrap().ino();
        inspect("limited", fact_set, None, false);
        assert_eq!(fs::read_to_string(&claim_path).unwrap(), record);
        assert_eq!(fs::metadata(&claim_path).unwrap().ino(), original_inode);
        fs::remove_file(&claim_path).unwrap();
    }

    // Keep valid label checksums while testing a bad layout checksum and a
    // root extent outside an intact layout's system area.
    use tidefs_local_object_store::device_layout::{
        decode_device_layout_v1, DEVICE_LAYOUT_V1_CRC32C_OFFSET,
    };
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions,
        seal_label_with_all_extensions,
    };
    let file = File::options().read(true).write(true).open(&member).unwrap();
    let tail = file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64;
    let original = [0, tail].map(|offset| {
        let mut wire = vec![0; POOL_LABEL_SIZE];
        file.read_exact_at(&mut wire, offset).unwrap();
        wire
    });
    for bad_checksum in [true, false] {
        for (offset, original) in [0, tail].into_iter().zip(&original) {
            let mut label = decode_label(original).unwrap();
            let mut layout = decode_device_layout_v1_bytes(original).unwrap().unwrap();
            let roster = decode_topology_roster_v1(original).unwrap().map(|roster| {
                (0..roster.len()).map(|index| roster.member_guid(index).unwrap()).collect::<Vec<_>>()
            });
            let lifecycle = decode_pool_lifecycle_v1(original).unwrap();
            if bad_checksum {
                layout[DEVICE_LAYOUT_V1_CRC32C_OFFSET] ^= 1;
            } else {
                let layout = decode_device_layout_v1(&layout).unwrap();
                label.system_area_pointer = layout.system_area_offset + layout.system_area_len;
            }
            let label = seal_label_with_all_extensions(label, Some(&layout), roster.as_deref(), lifecycle).unwrap();
            let mut wire = original.clone();
            encode_label_with_all_extensions(&label, Some(&layout), roster.as_deref(), lifecycle, &mut wire).unwrap();
            file.write_all_at(&wire, offset).unwrap();
        }
        file.sync_all().unwrap();
        inspect("limited", "exported-label-only-invalid-device-layout", None, false);
        assert!(!claim_path.exists());
    }
    for (offset, original) in [0, tail].into_iter().zip(&original) {
        file.write_all_at(original, offset).unwrap();
    }
    file.sync_all().unwrap();
    inspect("available", "exported-offline-selected-composition", Some(generation), false);

    // Break the checksum on all three selector copies of this private image;
    // its labels and bootstrap root remain intact.
    for offset in [282_624, 286_720, 290_816] {
        let mut bytes = [0; 80];
        file.read_exact_at(&mut bytes, offset).unwrap();
        assert!(bytes.iter().any(|byte| *byte != 0));
        bytes[79] ^= 0x80;
        file.write_all_at(&bytes, offset).unwrap();
    }
    file.sync_all().unwrap();
    inspect(
        "limited", "exported-label-only-composition-unavailable", None, false,
    );
}

#[test]
fn offline_pool_evidence_requires_agreeing_exported_labels_and_located_root() {
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("member-a");
    let b = temp.path().join("member-b");
    write_member(&a, 0, PoolState::Exported, Some(41));
    write_member(&b, 1, PoolState::Exported, Some(42));
    let control = diag(&[&a, &b]);
    assert_eq!(control["availability"], "available");
    assert_eq!(
        control["entries"][0]["fact_set"],
        "exported-offline-device-scan"
    );
    assert_eq!(control["entries"][0]["latest_txg"], 42);
    assert_eq!(control["entries"][0]["committed_root_count"], 1);

    write_member(&b, 1, PoolState::Active, Some(42));
    for (first, second) in [(&a, &b), (&b, &a)] {
        let report = diag(&[first, second]);
        let entry = &report["entries"][0];
        assert_eq!(report["availability"], "limited");
        assert_eq!(entry["fact_set"], "conflicting-label-state");
        assert_eq!(entry["state"], "UNKNOWN");
        assert_eq!(entry["live_owner_required"], true);
        assert_eq!(entry["committed_root_count"], 0);
        assert!(entry["latest_txg"].is_null());
    }

    write_member(&a, 0, PoolState::Exported, None);
    write_member(&b, 1, PoolState::Exported, None);
    let report = diag(&[&a, &b]);
    let entry = &report["entries"][0];
    assert_eq!(report["availability"], "limited");
    assert_eq!(entry["fact_set"], "exported-label-only-no-committed-root");
    assert_eq!(entry["state"], "EXPORTED");
    assert_eq!(entry["committed_root_count"], 0);
    assert!(entry["latest_txg"].is_null());
}

#[test]
fn offline_pool_evidence_does_not_count_a_cloned_member_twice() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member-a");
    let clone = temp.path().join("cloned-member");
    write_member(&member, 0, PoolState::Exported, Some(41));
    fs::copy(&member, &clone).unwrap();
    let before = fs::read(&member).unwrap();

    for members in [
        [member.as_path(), clone.as_path()],
        [clone.as_path(), member.as_path()],
    ] {
        let report = diag(&members);
        let entry = &report["entries"][0];
        assert_eq!(report["availability"], "limited", "{report}");
        assert_eq!(entry["fact_set"], "exported-label-only-roster-rejected");
        assert_eq!(entry["committed_root_count"], 0);
        assert!(entry["latest_txg"].is_null());
        assert!(!report.to_string().contains("cloned-member"));
    }
    let degraded = diag(&[&member]);
    assert_eq!(degraded["availability"], "available", "{degraded}");
    assert_eq!(degraded["entries"][0]["latest_txg"], 41);
    assert_eq!(fs::read(&member).unwrap(), before);
    assert_eq!(fs::read(&clone).unwrap(), before);
}

#[test]
fn offline_pool_evidence_rejects_an_index_outside_the_roster() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member-a");
    let invalid = temp.path().join("out-of-range-member");
    write_member(&member, 0, PoolState::Exported, Some(41));
    write_member(&invalid, 2, PoolState::Exported, Some(42));
    let before = fs::read(&invalid).unwrap();

    let report = diag(&[&member, &invalid]);
    let entry = &report["entries"][0];
    assert_eq!(report["availability"], "limited", "{report}");
    assert_eq!(entry["fact_set"], "exported-label-only-roster-rejected");
    assert_eq!(entry["state"], "EXPORTED");
    assert_eq!(entry["committed_root_count"], 0);
    assert!(entry["latest_txg"].is_null());
    assert!(!report.to_string().contains("out-of-range-member"));
    assert_eq!(fs::read(&invalid).unwrap(), before);
}

#[test]
fn offline_pool_evidence_uses_only_checked_system_area_headers() {
    let temp = tempfile::tempdir().unwrap();
    let good = temp.path().join("member-a");
    let damaged = temp.path().join("member-b");
    write_member(&good, 0, PoolState::Exported, Some(41));
    write_member(&damaged, 1, PoolState::Exported, Some(42));
    let clean = diag(&[&good, &damaged]);
    assert_eq!(clean["entries"][0]["latest_txg"], 42, "{clean}");

    // Damage the header checksum without touching either count or the
    // independently checksummed root record immediately following it.
    let file = File::options().read(true).write(true).open(&damaged).unwrap();
    let mut checksum_byte = [0];
    file.read_exact_at(&mut checksum_byte, SYSTEM_AREA + 24).unwrap();
    file.write_all_at(&[checksum_byte[0] ^ 1], SYSTEM_AREA + 24).unwrap();
    file.sync_all().unwrap();
    let before = fs::read(&damaged).unwrap();

    let lone = diag(&[&damaged]);
    assert_eq!(lone["availability"], "limited", "{lone}");
    assert_eq!(lone["entries"][0]["committed_root_count"], 0);
    assert!(lone["entries"][0]["latest_txg"].is_null());
    for members in [
        [good.as_path(), damaged.as_path()],
        [damaged.as_path(), good.as_path()],
    ] {
        let report = diag(&members);
        assert_eq!(report["availability"], "available", "{report}");
        assert_eq!(report["entries"][0]["latest_txg"], 41, "{report}");
    }
    assert_eq!(fs::read(&damaged).unwrap(), before);
}

#[test]
fn offline_pool_evidence_keeps_footer_locations_on_their_own_member() {
    let temp = tempfile::tempdir().unwrap();
    let table_member = temp.path().join("member-with-table");
    let other = temp.path().join("member-without-table");
    let segment = SegmentDescriptor::new(1, SYSTEM_AREA + 4096, 4096, SegmentState::Sealed);
    let end = segment.end_offset();
    let system = build_system_area(&[segment], 0);
    write_member_with_system_area(&table_member, 0, PoolState::Exported, &system);
    write_member(&other, 1, PoolState::Exported, None);

    let write_footer = |path: &Path, txg, segment_id| {
        let offset = end - COMMITTED_ROOT_ENTRY_SIZE as u64;
        let mut bytes = [0; COMMITTED_ROOT_ENTRY_SIZE];
        write_committed_root_entry(&mut bytes, 0, txg, 1, segment_id, offset);
        let file = File::options().write(true).open(path).unwrap();
        file.write_all_at(&bytes, offset).unwrap();
        file.sync_all().unwrap();
    };
    write_footer(&other, 42, 1);
    let before = fs::read(&other).unwrap();
    let orders = [
        [table_member.as_path(), other.as_path()],
        [other.as_path(), table_member.as_path()],
    ];
    for members in orders {
        let report = diag(&members);
        assert_eq!(report["availability"], "limited", "{report}");
        assert_eq!(report["entries"][0]["committed_root_count"], 0);
        assert!(report["entries"][0]["latest_txg"].is_null());
    }

    // The right member and byte location do not make a footer for a
    // different segment evidence for this one.
    write_footer(&table_member, 43, 2);
    let wrong = fs::read(&table_member).unwrap();
    for members in orders {
        let report = diag(&members);
        assert_eq!(report["availability"], "limited", "{report}");
        assert_eq!(report["entries"][0]["committed_root_count"], 0);
        assert!(report["entries"][0]["latest_txg"].is_null());
    }
    assert_eq!(fs::read(&table_member).unwrap(), wrong);

    write_footer(&table_member, 41, 1);
    let table_before = fs::read(&table_member).unwrap();
    for members in orders {
        let report = diag(&members);
        assert_eq!(report["availability"], "available", "{report}");
        assert_eq!(report["entries"][0]["latest_txg"], 41, "{report}");
    }
    assert_eq!(fs::read(&table_member).unwrap(), table_before);
    assert_eq!(fs::read(&other).unwrap(), before);
}

#[test]
fn offline_pool_evidence_requires_the_complete_segment_table() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member");
    let segment = SegmentDescriptor::new(1, SYSTEM_AREA + 4096, 4096, SegmentState::Sealed);
    let footer_offset = segment.end_offset() - COMMITTED_ROOT_ENTRY_SIZE as u64;
    let mut system = build_system_area(&[segment], 0);
    let mut footer = [0; COMMITTED_ROOT_ENTRY_SIZE];
    write_committed_root_entry(&mut footer, 0, 41, 1, 1, footer_offset);

    for (count, availability, txg) in [(2u32, "limited", None), (1, "available", Some(41))] {
        // The second declared entry does not fit inside the system area.
        system[8..12].copy_from_slice(&count.to_le_bytes());
        let checksum = blake3::hash(&system[..24]);
        system[24..56].copy_from_slice(checksum.as_bytes());
        write_member_with_system_area(&member, 0, PoolState::Exported, &system);
        let file = File::options().write(true).open(&member).unwrap();
        file.write_all_at(&footer, footer_offset).unwrap();
        file.sync_all().unwrap();
        let before = fs::read(&member).unwrap();

        let report = diag(&[&member]);
        assert_eq!(report["availability"], availability, "{report}");
        assert_eq!(report["entries"][0]["latest_txg"], serde_json::json!(txg));
        assert_eq!(fs::read(&member).unwrap(), before);
    }
}

#[test]
fn offline_pool_evidence_refuses_conflicting_segment_descriptors() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member-with-table");
    let sibling = temp.path().join("sibling");
    let width = COMMITTED_ROOT_ENTRY_SIZE as u64;
    let first = SegmentDescriptor::new(1, SYSTEM_AREA + 4096, width, SegmentState::Sealed);
    let second = SegmentDescriptor::new(1, SYSTEM_AREA + 8192, width, SegmentState::Sealed);
    write_member(&sibling, 1, PoolState::Exported, Some(40));

    for (descriptors, expected) in [
        ([first.clone(), second.clone()], None),
        ([second.clone(), first.clone()], None),
        ([first.clone(), first.clone()], Some(41)),
    ] {
        let system = build_system_area(&descriptors, 0);
        write_member_with_system_area(&member, 0, PoolState::Exported, &system);
        let file = File::options().write(true).open(&member).unwrap();
        for (descriptor, txg) in [(&first, 41), (&second, 42)] {
            let mut root = [0; COMMITTED_ROOT_ENTRY_SIZE];
            write_committed_root_entry(&mut root, 0, txg, 1, 1, descriptor.base_offset);
            file.write_all_at(&root, descriptor.base_offset).unwrap();
        }
        file.sync_all().unwrap();

        let report = diag(&[&member]);
        assert_eq!(
            report["entries"][0]["latest_txg"],
            serde_json::json!(expected),
            "conflicting segment descriptors: {report}"
        );
        let availability = if expected.is_some() { "available" } else { "limited" };
        assert_eq!(report["availability"], availability, "{report}");
        let together = diag(&[&member, &sibling]);
        assert_eq!(together["availability"], "available", "{together}");
        assert_eq!(together["entries"][0]["latest_txg"], expected.unwrap_or(40));
    }
}

#[test]
fn offline_pool_evidence_requires_the_footer_to_fit_in_its_segment() {
    let temp = tempfile::tempdir().unwrap();
    let member = temp.path().join("member");
    let end = SYSTEM_AREA + 8192;
    let width = COMMITTED_ROOT_ENTRY_SIZE as u64;
    let offset = end - width;
    let mut footer = [0; COMMITTED_ROOT_ENTRY_SIZE];
    write_committed_root_entry(&mut footer, 0, 41, 1, 1, offset);

    let short = SegmentDescriptor::new(1, end - 1, 1, SegmentState::Sealed);
    let exact = SegmentDescriptor::new(1, offset, width, SegmentState::Sealed);
    let overflow = SegmentDescriptor::new(0, u64::MAX - width + 1, width, SegmentState::Sealed);
    for (segments, txg) in [
        (vec![short], None),
        (vec![exact.clone()], Some(41)),
        // An invalid earlier descriptor must not suppress a valid footer.
        (vec![overflow, exact], Some(41)),
    ] {
        let system = build_system_area(&segments, 0);
        write_member_with_system_area(&member, 0, PoolState::Exported, &system);
        let file = File::options().write(true).open(&member).unwrap();
        file.write_all_at(&footer, offset).unwrap();
        file.sync_all().unwrap();
        let before = fs::read(&member).unwrap();

        let report = diag(&[&member]);
        let availability = if txg.is_some() { "available" } else { "limited" };
        assert_eq!(report["availability"], availability, "{report}");
        assert_eq!(report["entries"][0]["latest_txg"], serde_json::json!(txg));
        assert_eq!(fs::read(&member).unwrap(), before);
    }
}
