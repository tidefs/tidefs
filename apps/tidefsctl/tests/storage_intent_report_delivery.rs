// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "storage-intent"))]

use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn cli(args: &[&str], json: bool) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    command.arg("storage-intent").args(args);
    if json {
        command.arg("--json");
    }
    command
}

fn stdout_full(command: &mut Command) -> Output {
    let full = File::options().write(true).open("/dev/full").unwrap();
    command.stdout(Stdio::from(full)).output().unwrap()
}

fn assert_delivery_failure(operation: &str, output: Output, staged: Option<&Path>) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{operation}: {stderr}");
    let mut lines = stderr.lines();
    let prefix = format!("tidefsctl storage-intent {operation}: failed to write report to stdout:");
    assert!(lines.next().is_some_and(|line| line.starts_with(&prefix)), "{stderr}");
    if let Some(path) = staged {
        let expected = format!("tidefsctl storage-intent {operation}: wrote staged policy document to {path:?}");
        assert_eq!(lines.next(), Some(expected.as_str()), "{stderr}");
    }
    assert_eq!(lines.next(), None, "{stderr}");
    assert!(!stderr.contains("report-witness"), "{stderr}");
}

#[test]
fn storage_intent_retains_only_the_staged_path_when_stdout_fails() {
    let work = tempfile::tempdir().unwrap();
    let target = "tank/report-witness";
    for json in [false, true] {
        for (operation, flags) in [("set", ["--allow", "bounded-readahead"].as_slice()), ("clear", &["--all"])] {
            let args = ["policy", operation, target];
            let normal_path = work.path().join(format!("normal-{operation}-{json}"));
            let staged_path = work.path().join(format!("staged-{operation}-{json}"));
            let normal = cli(&args, json).args(flags).arg("--output").arg(&normal_path).output().unwrap();
            assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
            let policy = fs::read(&normal_path).unwrap();
            let decoded: serde_json::Value = serde_json::from_slice(&policy).unwrap();
            assert_eq!(decoded["target"], target);
            assert_eq!(decoded["command"], format!("storage-intent policy {operation}"));
            if json {
                assert_eq!(normal.stdout.strip_suffix(b"\n"), Some(policy.as_slice()));
            } else {
                let stdout = String::from_utf8_lossy(&normal.stdout);
                assert!(stdout.starts_with("storage-intent policy source\n")
                    && stdout.contains(&format!("  target: {target}\n")), "{stdout}");
            }
            let operation_name = format!("policy {operation}");
            assert_delivery_failure(&operation_name,
                stdout_full(cli(&args, json).args(flags).arg("--output").arg(&staged_path)),
                Some(&staged_path));
            assert_eq!(fs::read(&staged_path).unwrap(), policy);
            assert_delivery_failure(&operation_name, stdout_full(cli(&args, json).args(flags)), None);

            for report in ["show", "dry-run"] {
                let command = |path: &Path| {
                    let mut command = cli(&["policy", report], json);
                    command.arg("--input").arg(path);
                    command
                };
                let normal = command(&normal_path).output().unwrap();
                let staged = command(&staged_path).output().unwrap();
                assert!(normal.status.success() && staged.status.success(), "{normal:?} {staged:?}");
                assert_eq!(normal.stdout, staged.stdout);
                assert!(String::from_utf8_lossy(&staged.stdout).contains(target));
                assert_delivery_failure(&format!("policy {report}"), stdout_full(&mut command(&staged_path)), None);
                assert_eq!(fs::read(&staged_path).unwrap(), policy);
            }
        }

        let args = ["explain", "--dataset", target];
        let normal = cli(&args, json).output().unwrap();
        assert!(normal.status.success() && String::from_utf8_lossy(&normal.stdout).contains(target));
        assert_delivery_failure("explain", stdout_full(&mut cli(&args, json)), None);
    }

    let path = work.path().join("absent").join("not-written");
    let refused = stdout_full(cli(&["policy", "clear", target, "--all"], true).arg("--output").arg(&path));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("failed to write") && !stderr.contains("wrote staged") && !stderr.contains("stdout"), "{stderr}");
    assert!(!path.exists());
}
