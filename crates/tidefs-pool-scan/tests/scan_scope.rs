// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::process::Command;

fn scan() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefs-pool-scan"));
    command.arg("scan");
    command
}

#[test]
fn explicit_scan_keeps_missing_device_paths() {
    let work = tempfile::tempdir().unwrap();
    let missing = work.path().join("missing.raw");
    let blank = work.path().join("blank.raw");
    std::fs::write(&blank, vec![0; 4096]).unwrap();
    let missing = missing.to_str().unwrap();
    let blank = blank.to_str().unwrap();
    for (list, has_blank) in [
        (missing.to_owned(), false),
        (format!("{blank},{missing}"), true),
    ] {
        let output = scan()
            .args(["--json", "--devices", &list])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let rows = report["devices"].as_object().unwrap();
        assert_eq!(rows.len(), 1 + usize::from(has_blank), "{report}");
        assert_eq!(report["total_devices"], rows.len());
        assert_eq!(report["labeled_devices"], 0);
        assert_eq!(rows[missing]["device_path"], missing);
        assert_eq!(rows[missing]["label_valid"], false);
        assert!(rows[missing]["label_status"]
            .as_str()
            .unwrap()
            .starts_with("error: "));
        let errors = report["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{report}");
        assert!(errors[0].as_str().unwrap().starts_with(missing));
        if has_blank {
            assert_eq!(rows[blank]["label_status"], "no label");
            assert_eq!(rows[blank]["size_bytes"], 4096);
        }
    }
}

#[test]
fn malformed_explicit_scan_refuses_before_reporting() {
    let cases: &[(&[&str], &str)] = &[
        (&["--devices"], "requires a comma-separated list"),
        (&["--devices", "--json"], "requires a comma-separated list"),
        (&["--devices", ""], "must not contain empty paths"),
        (
            &["--devices", "first,,second"],
            "must not contain empty paths",
        ),
        (&["--devices", "first,  "], "must not contain empty paths"),
        (&["--devices", "first", "--devices", "second"], "only once"),
    ];
    for (args, reason) in cases {
        let output = scan().args(*args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
    }
}

#[test]
fn malformed_assembly_selector_refuses_before_reporting() {
    let good = "000cABabABabABabABabABabABabABab";
    let invalid = [
        format!("zz{}", &good[2..]),
        format!("+0{}", &good[2..]),
        format!("é{}", &good[2..]),
    ];
    let cases: &[(&[&str], &str)] = &[
        (&["--pool-uuid"], "requires 32 hexadecimal digits"),
        (&["--pool-uuid", "--json"], "requires 32 hexadecimal digits"),
        (&["--pool-uuid", ""], "requires 32 hexadecimal digits"),
        (
            &["--pool-uuid", &good[..31]],
            "requires 32 hexadecimal digits",
        ),
        (
            &["--pool-uuid", &invalid[0]],
            "requires 32 hexadecimal digits",
        ),
        (
            &["--pool-uuid", &invalid[1]],
            "requires 32 hexadecimal digits",
        ),
        (
            &["--pool-uuid", &invalid[2]],
            "requires 32 hexadecimal digits",
        ),
        (&["--pool-uuid", good, "--pool-uuid", good], "only once"),
    ];
    for (args, reason) in cases {
        let output = Command::new(env!("CARGO_BIN_EXE_tidefs-pool-scan"))
            .args(["assemble", "--json"])
            .args(*args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
    }
}
