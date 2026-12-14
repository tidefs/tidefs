// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]
use std::{
    fs,
    os::unix::fs::FileExt,
    path::Path,
    process::{Command, Output, Stdio},
};
use tidefs_canonical_frame::{FRAME_BYTES, HEADER_BYTES};
use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};

const ID: MemberIdentity = MemberIdentity {
    pool: [0xaa; 16],
    member: [0xbb; 16],
};
const VOL: DatasetId = DatasetId([0xcc; 16]);
const SNAP: [u8; 16] = [0xdd; 16];
const B: u64 = FRAME_BYTES as u64;
fn command(path: &Path, op: &str, snap: &str) -> Output {
    snapshot_command(path, op, snap).output().unwrap()
}
fn snapshot_command(path: &Path, op: &str, snap: &str) -> Command {
    let target = format!("{}/{}@{snap}", "aa".repeat(16), "cc".repeat(16));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    cmd.args([
        "snapshot",
        op,
        &target,
        "--canonical-member",
        &"bb".repeat(16),
        "--devices",
    ])
    .arg(path);
    cmd
}
fn status(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args([
            "pool",
            "status",
            &"aa".repeat(16),
            "--json",
            "--canonical-member",
            &"bb".repeat(16),
            "--devices",
        ])
        .arg(path)
        .output()
        .unwrap()
}
fn success(out: Output) -> Vec<u8> {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
fn refused(out: Output, err: &str) {
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(err),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn canonical_snapshot_preserves_verified_confirmations_when_stdout_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let mut pool = LocalPool::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 80 * B).unwrap();
    pool.create_volume(VOL, 4 * B).unwrap();
    let before = pool.write_volume(VOL, 0, b"snapshot-A").unwrap();
    drop(pool);

    let snap = "dd".repeat(16);
    let on_full = |operation| {
        let full = fs::File::options().write(true).open("/dev/full").unwrap();
        snapshot_command(&path, operation, &snap)
            .stdout(Stdio::from(full))
            .output()
            .unwrap()
    };
    let create = on_full("create");
    let captured = {
        let reader = MemberReader::open(&path, ID).unwrap();
        let view = reader.recover_pool(before.generation.get() + 1).unwrap();
        assert_eq!(view.read_volume_snapshot(VOL, SNAP, 0, 10).unwrap(), b"snapshot-A");
        view.stamp()
    };

    let mut pool = LocalPool::import(&path, ID, captured.generation.get()).unwrap();
    let overwritten = pool.write_volume(VOL, 0, b"current--B").unwrap();
    assert_eq!(pool.view().unwrap().read_volume(VOL, 0, 10).unwrap(), b"current--B");
    drop(pool);
    let rollback = on_full("rollback");
    let reader = MemberReader::open(&path, ID).unwrap();
    let view = reader.recover_pool(overwritten.generation.get() + 1).unwrap();
    assert_eq!(view.read_volume(VOL, 0, 10).unwrap(), b"snapshot-A");
    assert_eq!(view.read_volume_snapshot(VOL, SNAP, 0, 10).unwrap(), b"snapshot-A");

    let target = format!("{}/{}@{snap}", "aa".repeat(16), "cc".repeat(16));
    for (operation, output, stamp) in [("create", create, captured), ("rollback", rollback, view.stamp())] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let digest = blake3::Hash::from_bytes(stamp.digest).to_hex();
        assert_eq!(output.status.code(), Some(1), "{operation}: {stderr}");
        assert!(stderr.contains(&format!("snapshot {operation}:")), "{stderr}");
        assert!(stderr.contains(&target) && stderr.contains(&"bb".repeat(16)), "{stderr}");
        assert!(stderr.contains(&format!("verified generation {}", stamp.generation)), "{stderr}");
        assert!(stderr.contains(digest.as_str()), "{stderr}");
        assert!(stderr.contains("failed to write stdout:") && !stderr.contains("panicked"), "{stderr}");
    }
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn capture_overwrite_reopen_and_rollback_preserve_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 80 * B;
    let mut p = LocalPool::create_new(&path, ID, size).unwrap();
    p.create_volume(VOL, 4 * B).unwrap();
    let offset = size - LABEL_AREA_BYTES - p.view().unwrap().remaining_append_bytes();
    let first = p.write_volume(VOL, 0, b"snapshot-A").unwrap();
    let snap = "dd".repeat(16);
    refused(command(&path, "create", &snap), "MemberBusy");
    drop(p);
    success(command(&path, "create", &snap));
    let s: serde_json::Value = serde_json::from_slice(&success(status(&path))).unwrap();
    assert_eq!(
        s["volume_snapshots"],
        serde_json::json!([{"source_volume_id":"cc".repeat(16),"snapshot_id":snap,"captured_generation":first.generation.get()+1,"volume_capacity_bytes":4*B}])
    );
    let image = fs::read(&path).unwrap();
    refused(command(&path, "create", &snap), "SnapshotExists");
    refused(
        command(&path, "rollback", &"ee".repeat(16)),
        "SnapshotNotFound",
    );
    assert_eq!(fs::read(&path).unwrap(), image);
    let mut p = LocalPool::import(&path, ID, 0).unwrap();
    p.write_volume(VOL, 0, b"current--B").unwrap();
    let b = p.write_volume(VOL, 2 * B, b"now mapped").unwrap();
    drop(p);
    {
        let reader = MemberReader::open(&path, ID).unwrap();
        let v = reader.recover_pool(b.generation.get()).unwrap();
        assert_eq!(v.read_volume(VOL, 0, 10).unwrap(), b"current--B");
        assert_eq!(
            v.read_volume_snapshot(VOL, SNAP, 0, 10).unwrap(),
            b"snapshot-A"
        );
        assert_eq!(
            v.read_volume_snapshot(VOL, SNAP, 2 * B, 10).unwrap(),
            [0; 10]
        );
        refused(command(&path, "rollback", &snap), "MemberBusy");
    }
    let damaged = dir.path().join("damaged");
    fs::copy(&path, &damaged).unwrap();
    let f = fs::OpenOptions::new().write(true).open(&damaged).unwrap();
    f.write_all_at(b"!", offset + HEADER_BYTES as u64).unwrap();
    f.sync_all().unwrap();
    drop(f);
    let bad_bytes = fs::read(&damaged).unwrap();
    let out = status(&damaged);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["command"], "pool", "{report}");
    assert_eq!(report["operation"], "status", "{report}");
    assert!(report["error"].as_str().is_some_and(|error| error.contains("DigestMismatch")), "{report}");
    assert!(report.get("datasets").is_none() && report.get("volume_snapshots").is_none(), "{report}");
    assert_eq!(fs::read(&damaged).unwrap(), bad_bytes);
    refused(command(&damaged, "rollback", &snap), "DigestMismatch");
    assert_eq!(fs::read(&damaged).unwrap(), bad_bytes);
    success(command(&path, "rollback", &snap));
    let reader = MemberReader::open(&path, ID).unwrap();
    let v = reader.recover_pool(b.generation.get() + 1).unwrap();
    assert_eq!(v.read_volume(VOL, 0, 10).unwrap(), b"snapshot-A");
    assert_eq!(v.read_volume(VOL, 2 * B, 10).unwrap(), [0; 10]);
    assert_eq!(
        v.read_volume_snapshot(VOL, SNAP, 0, 10).unwrap(),
        b"snapshot-A"
    );
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn full_member_points_to_the_read_only_append_space_check() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member with spaces");
    // Bootstrap and an empty volume use six frames. Capture uses the last two.
    let mut pool = LocalPool::create_reclaimable(&path, ID, 2 * LABEL_AREA_BYTES + 8 * B).unwrap();
    pool.create_volume(VOL, 4 * B).unwrap();
    drop(pool);
    let snap = "dd".repeat(16);
    success(command(&path, "create", &snap));
    let before = fs::read(&path).unwrap();
    for (op, id) in [("create", "ee".repeat(16)), ("rollback", snap.clone())] {
        let out = command(&path, op, &id);
        assert!(!out.status.success());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.contains("NoSpace"), "{err}");
        // Execute the suggested command, replacing only the member path placeholder.
        let (_, cmd) = err.trim_end().split_once("tidefsctl pool status ").unwrap();
        let args = cmd.strip_suffix(" --devices <path>").unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "status"])
            .args(args.split_ascii_whitespace())
            .arg("--devices")
            .arg(&path)
            .arg("--json")
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&success(out)).unwrap();
        assert_eq!(report["append_recovery"]["post_takeover_append_bytes"], 0);
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    let duplicate = command(&path, "create", &snap);
    assert!(!String::from_utf8_lossy(&duplicate.stderr).contains("--check-append-space"));
    refused(duplicate, "SnapshotExists");
}

#[test]
#[ignore = "requires TMPDIR on an admitted local filesystem"]
fn canonical_list_reads_typed_captures_at_one_verified_root() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let list = |options: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args([
                "snapshot",
                "list",
                &"aa".repeat(16),
                "--canonical-member",
                &"bb".repeat(16),
                "--devices",
            ])
            .arg(&path)
            .args(options)
            .output()
            .unwrap()
    };
    let json = |out| serde_json::from_slice::<serde_json::Value>(&success(out)).unwrap();
    let reject = |out: Output, why: &str| {
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|error| panic!("expected one JSON refusal ({error}): {out:?}"));
        let reason = report["error"].as_str().expect("JSON refusal reason");
        assert!(reason.contains(why), "{report}");
        assert_eq!(
            report,
            serde_json::json!({"ok": false, "operation": "list", "error": reason})
        );
        assert!(out.stderr.is_empty(), "{out:?}");
    };
    let mut pool = LocalPool::create_reclaimable(&path, ID, 2 * LABEL_AREA_BYTES + 80 * B).unwrap();
    let namespace = DatasetId([0xee; 16]);
    pool.create_filesystem(namespace).unwrap();
    let start = pool.create_volume(VOL, 4 * B).unwrap();
    let before = fs::read(&path).unwrap();
    reject(list(&["--json"]), "MemberBusy");
    assert_eq!(fs::read(&path).unwrap(), before);
    drop(pool);
    let empty = json(list(&["--json"]));
    assert_eq!(empty["filesystem_snapshots"], serde_json::json!([]));
    assert_eq!(empty["volume_snapshots"], serde_json::json!([]));
    assert_eq!(empty["generation"], start.generation.get());
    let fs_tip = LocalPool::snapshot_dataset_offline(&path, ID, 0, namespace, SNAP).unwrap();
    let tip = LocalPool::snapshot_volume_offline(&path, ID, 0, VOL, SNAP).unwrap();
    let image = fs::read(&path).unwrap();
    let reader = MemberReader::open(&path, ID).unwrap();
    let leaf = reader.recover_root(0).unwrap().roots.lifecycle;
    let digest = blake3::Hash::from_bytes(tip.digest).to_hex().to_string();
    let report = json(list(&[
        "--json",
        "--expected-root-digest",
        &digest,
        "--minimum-generation",
        &tip.generation.get().to_string(),
    ]));
    assert_eq!(report["root_digest"], digest);
    assert_eq!(report["generation"], tip.generation.get());
    assert_eq!(
        report["filesystem_snapshots"],
        serde_json::json!([{"source_filesystem_id":"ee".repeat(16),"snapshot_id":"dd".repeat(16),"captured_generation":fs_tip.generation.get()-1}])
    );
    assert_eq!(
        report["volume_snapshots"],
        serde_json::json!([{"source_volume_id":"cc".repeat(16),"snapshot_id":"dd".repeat(16),"captured_generation":tip.generation.get()-1,"volume_capacity_bytes":4*B}])
    );
    let status = json(status(&path));
    for k in [
        "pool_id",
        "member_id",
        "generation",
        "root_digest",
        "volume_snapshots",
        "filesystem_snapshots",
    ] {
        assert_eq!(report[k], status[k], "{k}");
    }
    let text = String::from_utf8(success(list(&[]))).unwrap();
    assert!(text.contains(&format!(
        "filesystem snapshot {}@{}",
        "ee".repeat(16),
        "dd".repeat(16)
    )));
    assert!(text.contains(&format!(
        "volume snapshot {}@{}",
        "cc".repeat(16),
        "dd".repeat(16)
    )));
    reject(
        list(&[
            "--json",
            "--minimum-generation",
            &(tip.generation.get() + 1).to_string(),
        ]),
        "RootBelowFloor",
    );
    reject(
        list(&["--json", "--expected-root-digest", &"00".repeat(32)]),
        "RootDigestMismatch",
    );
    let refused_text = list(&["--expected-root-digest", &"00".repeat(32)]);
    assert!(refused_text.stdout.is_empty());
    assert!(refused_text
        .stderr
        .starts_with(b"tidefsctl snapshot list: "));
    refused(refused_text, "RootDigestMismatch");
    reject(
        list(&[path.to_str().unwrap(), "--json"]),
        "exactly one member path",
    );
    assert_eq!(fs::read(&path).unwrap(), image);
    drop(reader);
    let off = (leaf.offset + HEADER_BYTES as u64) as usize;
    let mut damaged = image;
    damaged[off] ^= 1;
    fs::write(&path, &damaged).unwrap();
    reject(list(&["--json"]), "DigestMismatch");
    assert_eq!(fs::read(&path).unwrap(), damaged);
}
