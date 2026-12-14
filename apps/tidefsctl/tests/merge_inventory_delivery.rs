// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "receive-merge"))]

use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use tidefs_local_filesystem::encoding::{
    ConflictClass, ConflictDivergence, ConflictEntry, ConflictInventory, GenerationOrderingDivergence,
};
use tidefs_local_filesystem::receive_merge_planner::ResolvedConflictInventory;

fn merge(operation: &str, path: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    command.args(["merge", operation, "--inventory"]).arg(path);
    command
}

fn stdout_full(command: &mut Command) -> Output {
    let full = File::options().write(true).open("/dev/full").unwrap();
    command.stdout(Stdio::from(full)).output().unwrap()
}

#[test]
fn merge_report_delivery_failure_keeps_inventory_off_stderr() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("conflicts.json");
    let destination = work.path().join("resolved.json");
    let mut inventory = ConflictInventory::empty(17, 7);
    inventory.entries.push(ConflictEntry {
        class: ConflictClass::GenerationOrdering,
        divergence: ConflictDivergence::GenerationOrdering(
            GenerationOrderingDivergence::SameTxgDifferentContent,
        ),
        stream_identity: "stream-witness".into(),
        target_identity: "target-witness".into(),
        stream_txg: Some(19),
        target_txg: Some(19),
        stream_object_key: None,
        target_object_key: None,
    });
    let inventory = inventory.to_json().unwrap();
    fs::write(&source, &inventory).unwrap();

    let resolve = || {
        let mut command = merge("resolve", &source);
        command.args(["--entry", "0:keep_local", "--anchor-target", "19:9:37"]);
        command
    };
    let shows = [
        (&source, "Conflict inventory:\n  common ancestor: txg=17 gen=7\n  entries: 1\n  [0] class=GenerationOrdering stream=stream-witness target=target-witness divergence=GenerationOrdering(SameTxgDifferentContent)\n"),
        (&destination, "Resolved conflict inventory:\n  common ancestor: txg=17 gen=7\n  entries: 1 (resolved: 1, unresolved: 0)\n  anchored at target: txg=19 gen=9 checksum=37\n  [0] class=GenerationOrdering stream=stream-witness target=target-witness resolution=Some(KeepLocal)\n"),
    ];
    let normal = resolve().output().unwrap();
    assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
    let resolved = ResolvedConflictInventory::from_json(std::str::from_utf8(&normal.stdout).unwrap()).unwrap();
    assert_eq!(normal.stdout, format!("{}\n", resolved.to_json().unwrap()).into_bytes());

    let output = stdout_full(resolve().arg("--output").arg(&destination));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(&destination).unwrap(), resolved.to_json().unwrap().as_bytes());
    let validated = merge("validate", &destination).args(["--current-target", "19:9:37"]).output().unwrap();
    assert!(validated.status.success(), "{validated:?}");
    let refused = stdout_full(merge("resolve", &source).args(["--entry", "1:keep_local"]));
    let error = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{error}");
    assert!(error.contains("entry index 1 out of bounds"), "{error}");
    assert!(!error.contains("failed to write inventory"), "{error}");

    for (path, expected) in shows {
        let normal = merge("show", path).output().unwrap();
        assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
        assert_eq!(normal.stdout, expected.as_bytes());
        assert_delivery_failure("show", stdout_full(&mut merge("show", path)));
    }
    assert_delivery_failure("resolve", stdout_full(&mut resolve()));
    assert_eq!(fs::read_to_string(source).unwrap(), inventory);
    assert_eq!(fs::read(&destination).unwrap(), resolved.to_json().unwrap().as_bytes());
}

fn assert_delivery_failure(operation: &str, output: Output) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(error.starts_with(&format!("tidefsctl merge {operation}: failed to write inventory to stdout:")), "{error}");
    assert_eq!(error.lines().count(), 1, "{error}");
    assert!(!error.contains("witness") && !error.contains("KeepLocal"), "{error}");
}
