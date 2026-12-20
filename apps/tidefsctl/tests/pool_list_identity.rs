// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tidefs_vfs_engine::{
    LivePoolAdminCommand, LivePoolAdminOutput, LivePoolAdminRequest, LivePoolAdminResponse,
};

const EXACT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WRONG_NAME: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const WRONG_UUID: &str = "cccccccccccccccccccccccccccccccc";
const NO_STATUS: &str = "dddddddddddddddddddddddddddddddd";
const INVALID_JSON: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

fn status(name: &str, uuid: &str) -> LivePoolAdminResponse {
    LivePoolAdminResponse::ok_machine_json(
        json!({"pool_name": name, "pool_uuid": uuid}).to_string(),
    )
}

fn run_list(root: &Path, json: bool) -> Output {
    let mut servers = Vec::new();
    for (name, uuid, response) in [
        ("exact", EXACT, status("exact", &EXACT.to_uppercase())),
        ("wrong-name", WRONG_NAME, status("other", WRONG_NAME)),
        ("wrong-uuid", WRONG_UUID, status("wrong-uuid", EXACT)),
        (
            "no-status",
            NO_STATUS,
            LivePoolAdminResponse::ok_text("no status payload"),
        ),
        (
            "invalid-json",
            INVALID_JSON,
            LivePoolAdminResponse::ok_machine_json("{"),
        ),
    ] {
        servers.push(serve_reply(
            root,
            name,
            uuid,
            LivePoolAdminCommand::PoolStatus,
            LivePoolAdminOutput::MachineJson,
            response,
        ));
    }
    let output = run_command(root, &["pool", "list"], json);
    for server in servers {
        server
            .join()
            .unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
    }
    output
}

fn serve_reply(
    root: &Path,
    name: &'static str,
    uuid: &str,
    expected_command: LivePoolAdminCommand,
    mode: LivePoolAdminOutput,
    response: LivePoolAdminResponse,
) -> thread::JoinHandle<()> {
    let reply = format!("{}\n", serde_json::to_string(&response).unwrap());
    serve_raw_reply(root, name, uuid, expected_command, mode, reply)
}

fn serve_raw_reply(
    root: &Path,
    name: &'static str,
    uuid: &str,
    expected_command: LivePoolAdminCommand,
    mode: LivePoolAdminOutput,
    reply: String,
) -> thread::JoinHandle<()> {
    serve_owner(root, name, uuid, expected_command, mode, move |mut stream| {
        stream.write_all(reply.as_bytes()).unwrap();
    })
}

fn serve_owner(
    root: &Path,
    name: &'static str,
    uuid: &str,
    expected_command: LivePoolAdminCommand,
    mode: LivePoolAdminOutput,
    reply: impl FnOnce(UnixStream) + Send + 'static,
) -> thread::JoinHandle<()> {
    serve_owner_with_accept_budget(root, name, uuid, expected_command, mode, Duration::from_secs(8), reply)
}

fn serve_owner_with_accept_budget(
    root: &Path,
    name: &'static str,
    uuid: &str,
    expected_command: LivePoolAdminCommand,
    mode: impl Into<Option<LivePoolAdminOutput>>,
    accept_budget: Duration,
    reply: impl FnOnce(UnixStream) + Send + 'static,
) -> thread::JoinHandle<()> {
    let directory = root.join(uuid);
    fs::create_dir(&directory).unwrap();
    let socket = directory.join("owner.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    fs::write(
        directory.join("owner.json"),
        json!({
            "pool_name": name, "pool_uuid": uuid, "owner_kind": "fuse", "socket_path": socket,
        })
        .to_string(),
    )
    .unwrap();
    let uuid = uuid.to_owned();
    let mode = mode.into();
    thread::spawn(move || {
        let deadline = Instant::now() + accept_budget;
        loop {
            let (stream, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => {
                        panic!("owner fixture for {name} did not receive request: {error}")
                    }
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).unwrap() == 0 {
                continue; // Manifest discovery can probe reachability without a request.
            }
            let request: LivePoolAdminRequest = serde_json::from_str(&line).unwrap();
            assert_eq!(request.command, expected_command);
            if let Some(mode) = mode {
                assert_eq!(request.output, mode);
            }
            assert_eq!(request.pool, name);
            assert_eq!(request.pool_uuid.as_deref(), Some(uuid.as_str()));
            reply(stream);
            return;
        }
    })
}

fn inventory_command(root: &Path, args: &[&str], json: bool) -> Command {
    inventory_command_with_timeout(root, args, json, "8s")
}

fn inventory_command_with_timeout(root: &Path, args: &[&str], json: bool, deadline: &str) -> Command {
    let mut command = Command::new("timeout");
    command
        .args([
            deadline,
            "unshare",
            "--mount",
            "--propagation",
            "private",
            "sh",
            "-ec",
        ])
        .arg("mount --bind \"$1\" /run/tidefs/pools; shift; exec \"$@\"")
        .arg("sh")
        .arg(root)
        .arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(args);
    if json {
        command.arg("--json");
    }
    command
}

fn run_command(root: &Path, args: &[&str], json: bool) -> Output {
    let output = inventory_command(root, args, json).output().unwrap();
    assert_ne!(output.status.code(), Some(124), "{output:?}");
    output
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_list_text_preserves_owner_diagnostics_on_stdout_failure() {
    let delivery = [(false, false), (true, false), (true, true), (false, true)]
        .map(|(populated, refused)| {
            let root = tempfile::tempdir().unwrap();
            let owner = populated.then(|| serve_reply(root.path(), "exact", EXACT,
                LivePoolAdminCommand::PoolStatus, LivePoolAdminOutput::MachineJson, status("exact", EXACT)));
            if refused {
                // This entry sorts after the healthy owner. Discovery must
                // still inspect it after writing the first row fails.
                let directory = root.path().join(WRONG_NAME);
                fs::create_dir(&directory).unwrap();
                fs::write(directory.join("owner.json"), json!({
                    "pool_name": "unconfirmed", "pool_uuid": WRONG_UUID, "owner_kind": "fuse",
                }).to_string()).unwrap();
            }
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), &["pool", "list"], false)
                .stdout(Stdio::from(full)).output().unwrap();
            if let Some(owner) = owner {
                owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            }
            (populated, refused, output)
        });
    for (populated, refused, output) in &delivery {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{delivery:?}");
        assert_eq!(stderr.contains("pool list: failed to write live inventory text to stdout:"),
            *populated || !refused, "{stderr}");
        assert_eq!(stderr.contains(&format!("invalid live-owner manifest identity for {WRONG_NAME}")),
            *refused, "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn aggregate_pool_status_checks_text_delivery_without_losing_owner_errors() {
    let delivery = [(0, false, true), (1, false, true), (2, true, true), (2, false, false)]
        .map(|(count, bad_manifest, full_stdout)| {
            let root = tempfile::tempdir().unwrap();
            let owners: Vec<_> = [("first", EXACT), ("second", WRONG_NAME)].into_iter().take(count)
                .map(|(name, uuid)| {
                    let response = LivePoolAdminResponse::ok_machine_json(
                        json!({"pool_name": name, "pool_uuid": uuid, "text": format!("state:      {name}")}).to_string(),
                    );
                    serve_reply(root.path(), name, uuid, LivePoolAdminCommand::PoolStatus,
                        LivePoolAdminOutput::Human, response)
                }).collect();
            if bad_manifest {
                // This entry sorts after both reports, including the separator.
                let directory = root.path().join(WRONG_UUID);
                fs::create_dir(&directory).unwrap();
                fs::write(directory.join("owner.json"), json!({
                    "pool_name": "unconfirmed", "pool_uuid": NO_STATUS, "owner_kind": "fuse",
                }).to_string()).unwrap();
            }
            let mut command = inventory_command(root.path(), &["pool", "status"], false);
            if full_stdout {
                let full = fs::File::options().write(true).open("/dev/full").unwrap();
                command.stdout(Stdio::from(full));
            }
            let output = command.output().unwrap();
            for owner in owners {
                owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            }
            (bad_manifest, full_stdout, output)
        });
    for (bad_manifest, full_stdout, output) in &delivery {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(i32::from(*full_stdout)), "{delivery:?}");
        if *full_stdout {
            assert_eq!(stderr.matches("pool status: failed to write live inventory text to stdout:").count(), 1, "{stderr}");
            assert_eq!(stderr.contains(&format!("invalid live-owner manifest identity for {WRONG_UUID}")), *bad_manifest, "{stderr}");
            assert!(!stderr.contains("panicked") && !stderr.contains("state:"), "{stderr}");
        } else {
            assert!(stderr.is_empty(), "{stderr}");
            let prefix = "path:       tidefsctl pool status\nscope:      local-pool\nsource_classification: source:live-owner\n";
            assert_eq!(output.stdout, format!("{prefix}state:      first\n\n{prefix}state:      second\n").as_bytes());
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn aggregate_dataset_inventory_checks_text_delivery_without_losing_owner_errors() {
    for surface in ["filesystem", "volume"] {
        let delivery = [(0, false, true), (1, false, true), (2, true, true), (2, false, false)]
            .map(|(count, bad_manifest, full_stdout)| {
                let root = tempfile::tempdir().unwrap();
                let owners: Vec<_> = [("first", EXACT), ("second", WRONG_NAME)]
                    .into_iter().take(count).map(|(name, uuid)| {
                        serve_reply(root.path(), name, uuid, LivePoolAdminCommand::DatasetList,
                            LivePoolAdminOutput::MachineJson,
                            LivePoolAdminResponse::ok_machine_json(json!({
                                "ok": true, "pool": name, "pool_name": name, "pool_uuid": uuid, "items": [{
                                    "pool": name, "pool_uuid": uuid, "name": format!("{name}/fixture-row"),
                                    "path": "fixture-row", "type": surface,
                                    "id": "12345678-0000-0000-0000-000000000001",
                                }],
                            }).to_string()))
                    }).collect();
                if bad_manifest {
                    // This entry sorts after both owner responses, so a failed
                    // write or separator must not prevent its diagnosis.
                    let directory = root.path().join(WRONG_UUID);
                    fs::create_dir(&directory).unwrap();
                    fs::write(directory.join("owner.json"), json!({
                        "pool_name": "unconfirmed", "pool_uuid": NO_STATUS, "owner_kind": "fuse",
                    }).to_string()).unwrap();
                }
                let mut command = inventory_command(root.path(), &[surface, "list"], false);
                if full_stdout {
                    let full = fs::File::options().write(true).open("/dev/full").unwrap();
                    command.stdout(Stdio::from(full));
                }
                let output = command.output().unwrap();
                for owner in owners {
                    owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
                }
                (bad_manifest, full_stdout, output)
            });
        for (bad_manifest, full_stdout, output) in &delivery {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(i32::from(*full_stdout)), "{surface}: {delivery:?}");
            if *full_stdout {
                assert_eq!(stderr.matches("dataset list: failed to write live inventory text to stdout:").count(), 1, "{stderr}");
                assert_eq!(stderr.contains(&format!("invalid live-owner manifest identity for {WRONG_UUID}")), *bad_manifest, "{stderr}");
                assert!(!stderr.contains("panicked") && !stderr.contains("fixture-row"), "{stderr}");
            } else {
                assert!(stderr.is_empty(), "{stderr}");
                let stdout = std::str::from_utf8(&output.stdout).unwrap();
                let (first, second) = stdout.split_once("\n\n").unwrap();
                for (report, pool) in [(first, "first"), (second, "second")] {
                    let mut lines = report.lines();
                    assert!(lines.next().unwrap().starts_with("NAME"), "{report}");
                    let row = format!("{pool}/fixture-row");
                    assert_eq!(lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
                        [row.as_str(), surface, "-", "-", "-"], "{report}");
                    assert_eq!(lines.next(), None, "{report}");
                }
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn aggregate_dataset_text_only_prints_validated_owner_rows() {
    let report = |pool, uuid, items| LivePoolAdminResponse::ok_machine_json(json!({
        "ok": true, "pool": pool, "pool_name": pool, "pool_uuid": uuid, "items": items,
    }).to_string());
    let row = |pool, uuid, path, kind| json!({
        "pool": pool, "pool_uuid": uuid, "name": format!("{pool}/{path}"), "path": path,
        "type": kind, "id": "12345678-0000-0000-0000-000000000001", "used": 2048,
        "available": 1024, "mountpoint": "/mnt/published filesystem",
    });
    let root = tempfile::tempdir().unwrap();
    let duplicate = row("duplicate", INVALID_JSON, "duplicate-row", "filesystem");
    let owners = [
        ("ready", EXACT, report("ready", EXACT, json!([row("ready", EXACT, "verified-row", "filesystem")]))),
        ("empty", NO_STATUS, report("empty", NO_STATUS, json!([]))),
        ("stale", "ffffffffffffffffffffffffffffffff", report("stale", EXACT, json!([
            row("stale", EXACT, "old-row", "filesystem"),
        ]))),
        ("unstructured", WRONG_UUID, LivePoolAdminResponse::ok_text("row without identity")),
        ("mixed", WRONG_NAME, report("mixed", WRONG_NAME, json!([
            row("mixed", WRONG_NAME, "first-row", "filesystem"),
            row("mixed", WRONG_NAME, "wrong-type", "volume"),
        ]))),
        ("duplicate", INVALID_JSON, report("duplicate", INVALID_JSON, json!([duplicate, duplicate]))),
    ].map(|(pool, uuid, reply)| {
        // Observe what the CLI publishes in either protocol mode. The delivery
        // test separately requires that the new client requests MachineJson.
        serve_owner_with_accept_budget(root.path(), pool, uuid, LivePoolAdminCommand::DatasetList,
            None, Duration::from_secs(8), move |mut stream| {
                writeln!(stream, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
            })
    });
    let output = run_command(root.path(), &["filesystem", "list", "--units", "raw"], false);
    for owner in owners {
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
    }
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    assert!(!stdout.contains("row without identity"), "unvalidated owner text reached stdout: {stdout}");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let (table, empty) = stdout.split_once("\n\n").unwrap();
    assert_eq!(empty, "pool 'empty' has no filesystems\n", "{stdout}");
    let mut lines = table.lines();
    assert_eq!(lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
        ["NAME", "TYPE", "USED", "AVAILABLE", "MOUNTPOINT"], "{stdout}");
    assert_eq!(lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
        ["ready/verified-row", "filesystem", "2048", "1024", "/mnt/published", "filesystem"], "{stdout}");
    assert_eq!(lines.next(), None, "{stdout}");
    let stderr = std::str::from_utf8(&output.stderr).unwrap();
    assert_eq!(stderr.lines().count(), 4, "{stderr}");
    for (pool, uuid, reason) in [
        ("unstructured", WRONG_UUID, "expected a machine JSON dataset inventory"),
        ("mixed", WRONG_NAME, "outside the requested Pool or type"),
        ("duplicate", INVALID_JSON, "duplicate dataset path or ID"),
        ("stale", "ffffffffffffffffffffffffffffffff", "did not confirm the requested Pool name and UUID"),
    ] {
        assert!(stderr.lines().any(|line| line.contains(&format!("{pool} ({uuid})")) && line.contains(reason)), "{stderr}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn aggregate_live_inventory_json_reports_stdout_failure_without_panicking() {
    for (surface, operation, request) in [
        ("pool", "list", LivePoolAdminCommand::PoolStatus),
        ("pool", "status", LivePoolAdminCommand::PoolStatus),
        ("dataset", "list", LivePoolAdminCommand::DatasetList),
    ] {
        for owner_refuses in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let response = if owner_refuses {
                LivePoolAdminResponse::error(1, "owner declined inventory")
            } else if surface == "dataset" {
                LivePoolAdminResponse::ok_machine_json(json!({
                    "ok": true, "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT, "items": [],
                }).to_string())
            } else {
                status("exact", EXACT)
            };
            let owner = serve_reply(root.path(), "exact", EXACT, request, LivePoolAdminOutput::MachineJson, response);
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), &[surface, operation], true)
                .stdout(Stdio::from(full))
                .output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains(&format!("tidefsctl {surface} {operation}: failed to write live inventory JSON to stdout:")), "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
            assert_eq!(stderr.contains("owner declined inventory"), owner_refuses, "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires /dev/full, mount namespaces, and an existing /run/tidefs/pools mount target"]
fn scoped_live_inventory_text_reports_delivery_failure_without_copying_rows() {
    for (route, args, request) in [
        ("dataset", &["filesystem", "list", "--pool", "exact"][..], LivePoolAdminCommand::DatasetList),
        ("dataset", &["volume", "list", "--pool", "exact"][..], LivePoolAdminCommand::DatasetList),
        ("snapshot", &["snapshot", "list", "exact"][..], LivePoolAdminCommand::SnapshotList),
    ] {
        let run = |response, fail_stdout| {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request, LivePoolAdminOutput::Human, response);
            let mut command = inventory_command(root.path(), args, false);
            if fail_stdout {
                command.stdout(Stdio::from(fs::File::options().write(true).open("/dev/full").unwrap()));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            output
        };
        for text in ["no items", "NAME\nexact/fixture-row"] {
            let report = || LivePoolAdminResponse::ok_text(text);
            let normal = run(report(), false);
            assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
            assert_eq!(normal.stdout, format!("{text}\n").into_bytes());
            let failed = run(report(), true);
            let error = String::from_utf8_lossy(&failed.stderr);
            assert_eq!(failed.status.code(), Some(1), "{args:?}: {error}");
            assert!(error.starts_with(&format!("tidefsctl {route} list: failed to write live inventory text to stdout:")), "{error}");
            assert_eq!(error.lines().count(), 1, "{error}");
            assert!(!error.contains("fixture-row") && !error.contains("no items"), "{error}");
        }
        let refused = run(LivePoolAdminResponse::error(2, "owner declined scoped inventory"), true);
        let error = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(2), "{error}");
        assert!(error.contains("refused request: owner declined scoped inventory"), "{error}");
        assert!(!error.contains("failed to write"), "{error}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn scoped_live_inventory_json_reports_stdout_failure_without_panicking() {
    let dataset = json!({"ok": true, "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT, "items": []});
    let snapshot = json!({"pool_name": "exact", "pool_uuid": EXACT, "snapshots": [], "volume_snapshots": []});
    for (route, args, request, report) in [
        ("dataset", &["filesystem", "list", "--pool", "exact"][..], LivePoolAdminCommand::DatasetList, &dataset),
        ("dataset", &["volume", "list", "--pool", "exact"][..], LivePoolAdminCommand::DatasetList, &dataset),
        ("snapshot", &["snapshot", "list", "exact"][..], LivePoolAdminCommand::SnapshotList, &snapshot),
    ] {
        let refusal = "owner declined scoped inventory";
        for owner_refuses in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let response = if owner_refuses {
                LivePoolAdminResponse::error(2, refusal)
            } else {
                LivePoolAdminResponse::ok_machine_json(report.to_string())
            };
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::MachineJson, response);
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), args, true)
                .stdout(Stdio::from(full))
                .output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
            assert!(stderr.contains(&format!("tidefsctl {route} list: failed to write live inventory JSON to stdout:")), "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
            assert_eq!(stderr.contains(refusal), owner_refuses, "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires /dev/full, mount namespaces, and an existing /run/tidefs/pools mount target"]
fn live_property_text_reports_delivery_failure_without_copying_values() {
    let guid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    for (surface, route, request, operands) in [
        ("pool", "pool", LivePoolAdminCommand::PoolGet, vec!["exact", "compression.bytes_in"]),
        ("device", "device", LivePoolAdminCommand::DeviceGet, vec!["exact", guid, "state.present"]),
        ("filesystem", "dataset", LivePoolAdminCommand::DatasetGet, vec!["exact", "access.readonly"]),
        ("volume", "dataset", LivePoolAdminCommand::DatasetGet, vec!["exact/vol", "space.capacity"]),
        ("snapshot", "snapshot", LivePoolAdminCommand::SnapshotGet, vec!["exact@saved", "identity.guid"]),
    ] {
        let mut args = vec![surface, "get"];
        args.extend(operands);
        let run = |response, fail_stdout| {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request, LivePoolAdminOutput::Human, response);
            let mut command = inventory_command(root.path(), &args, false);
            if fail_stdout {
                command.stdout(Stdio::from(fs::File::options().write(true).open("/dev/full").unwrap()));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            output
        };
        let text = "NAME  PROPERTY  VALUE\nexact  example  fixture-value";
        let normal = run(LivePoolAdminResponse::ok_text(text), false);
        assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
        assert_eq!(normal.stdout, format!("{text}\n").into_bytes());

        let failed = run(LivePoolAdminResponse::ok_text(text), true);
        let error = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{args:?}: {error}");
        assert!(error.starts_with(&format!("tidefsctl {route} get: failed to write live property text to stdout:")), "{error}");
        assert_eq!(error.lines().count(), 1, "{error}");
        assert!(!error.contains("fixture-value"), "{error}");

        let refused = run(LivePoolAdminResponse::error(2, "owner declined property read"), true);
        let error = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(2), "{error}");
        assert!(error.contains("refused request: owner declined property read"), "{error}");
        assert!(!error.contains("failed to write"), "{error}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_property_json_reports_stdout_failure_without_panicking() {
    let guid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    for (surface, route, request, name, property, operands) in [
        ("pool", "pool", LivePoolAdminCommand::PoolGet, "exact", "compression.bytes_in", vec!["exact"]),
        ("device", "device", LivePoolAdminCommand::DeviceGet, guid, "state.present", vec!["exact", guid]),
        ("filesystem", "dataset", LivePoolAdminCommand::DatasetGet, "root", "access.readonly", vec!["exact"]),
        ("volume", "dataset", LivePoolAdminCommand::DatasetGet, "vol", "space.capacity", vec!["exact/vol"]),
        ("snapshot", "snapshot", LivePoolAdminCommand::SnapshotGet, "root@saved", "identity.guid", vec!["exact@saved"]),
    ] {
        let refusal = "owner declined property read";
        let report = json!({
            "ok": true, "operation": "get", "type": surface, "pool": "exact", "pool_name": "exact",
            "pool_uuid": EXACT, "name": name, "property": property, "value": null,
        });
        let mut args = vec![surface, "get"];
        args.extend(operands);
        args.push(property);
        for owner_refuses in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let response = || if owner_refuses {
                LivePoolAdminResponse::error(2, refusal)
            } else {
                LivePoolAdminResponse::ok_machine_json(report.to_string())
            };
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::MachineJson, response());
            let output = run_command(root.path(), &args, true);
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert!(output.stderr.is_empty(), "{output:?}");
            let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
            if owner_refuses {
                assert_eq!(output.status.code(), Some(2), "{output:?}");
                assert_eq!(printed["error"], refusal, "{printed}");
            } else {
                assert!(output.status.success(), "{output:?}");
                assert_eq!(printed, report);
            }
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::MachineJson, response());
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), &args, true)
                .stdout(Stdio::from(full))
                .output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains(&format!("tidefsctl {route} get: failed to write live property JSON to stdout:")), "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
            assert_eq!(stderr.contains(refusal), owner_refuses, "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_device_get_checks_exact_member_and_property_selection() {
    let guid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let path = "/dev/fixture-member";
    let run = |member, property, response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DeviceGet,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["device", "get", "exact", member, property], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    let one = json!({
        "ok": true, "operation": "get", "type": "device", "pool": "exact", "pool_name": "exact",
        "pool_uuid": EXACT, "name": guid, "member_path": path, "property": "state.present", "value": true,
    });
    for (member, field, wrong, reason) in [
        (guid, "name", json!(WRONG_UUID), "requested member"),
        (path, "member_path", json!("/dev/other"), "requested member"),
        (path, "member_path", Value::Null, "requested member"),
        (guid, "property", json!("state.health"), "requested property selection"),
        (guid, "items", json!([]), "requested property selection"),
    ] {
        let mut reply = one.clone();
        reply[field] = wrong;
        let (output, report) = run(member, "state.present", LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("value").is_none() && report.get("items").is_none(), "{report}");
    }
    for member in [guid, path, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"] {
        let (output, report) = run(member, "state.present", LivePoolAdminResponse::ok_machine_json(one.to_string()));
        assert!(output.status.success(), "{output:?}");
        assert_eq!(report, one);
    }
    let mut all = one.clone();
    all.as_object_mut().unwrap().remove("property");
    all.as_object_mut().unwrap().remove("value");
    all["items"] = json!([{"property": "identity.guid", "value": guid}, {"property": "identity.path", "value": path}]);
    let (output, report) = run(path, "all", LivePoolAdminResponse::ok_machine_json(all.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, all);
    all["items"][0]["value"] = json!(WRONG_UUID);
    let (output, report) = run(path, "all", LivePoolAdminResponse::ok_machine_json(all.to_string()));
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(report.get("items").is_none(), "{report}");
    for reply in [
        LivePoolAdminResponse::command_report_machine_json(1, one.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "get failed", one.to_string()),
    ] {
        let (output, report) = run(guid, "state.present", reply);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("value").is_none(), "{report}");
    }
    let (output, report) = run(path, "state.present", LivePoolAdminResponse::error(1, "member not found"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "member not found", "{report}");
}

#[test]
#[ignore = "requires /dev/full, mount namespaces, and an existing /run/tidefs/pools mount target"]
fn live_dataset_set_text_identifies_the_completed_request_without_the_value() {
    for (kind, target, key, value, displayed) in [
        ("filesystem", "exact", "space.quota", "7MiB", "7 MiB"),
        ("volume", "exact/vol", "access.readonly", "on", "on"),
    ] {
        for clear in [false, true] {
            let assignment = format!("{key}={}", if clear { "-" } else { value });
            let text = if clear {
                format!("cleared '{key}' (now using default/inherited value)")
            } else {
                format!("{key} = {displayed}")
            };
            let run = |response, fail_stdout| {
                let root = tempfile::tempdir().unwrap();
                let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetSet,
                    LivePoolAdminOutput::Human, response);
                let mut command = inventory_command(root.path(), &[kind, "set", target, &assignment], false);
                if fail_stdout {
                    command.stdout(Stdio::from(fs::File::options().write(true).open("/dev/full").unwrap()));
                }
                let output = command.output().unwrap();
                owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
                output
            };
            let normal = run(LivePoolAdminResponse::ok_text(&text), false);
            assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
            assert_eq!(normal.stdout, format!("{text}\n").into_bytes());

            let failed = run(LivePoolAdminResponse::ok_text(&text), true);
            let error = String::from_utf8_lossy(&failed.stderr);
            assert_eq!(failed.status.code(), Some(1), "{error}");
            let (diagnostic, summary) = error.split_once('\n').unwrap();
            let action = if clear { "cleared" } else { "set" };
            assert!(diagnostic.starts_with("tidefsctl dataset set: failed to write live property update text to stdout:"), "{error}");
            assert_eq!(summary, format!("tidefsctl dataset set: property {key:?} {action} on {kind} {target:?}\n"));
            assert!(!error.contains(&text), "{error}");

            let refused = run(LivePoolAdminResponse::error(2, "owner declined update"), true);
            let error = String::from_utf8_lossy(&refused.stderr);
            assert_eq!(refused.status.code(), Some(2), "{error}");
            assert!(error.contains("refused request: owner declined update"), "{error}");
            assert!(!error.contains("failed to write") && !error.contains(summary.trim()), "{error}");
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_dataset_set_preserves_outcome_when_stdout_fails() {
    for (kind, target, name, key, set, value, display) in [
        ("filesystem", "exact", "root", "space.quota", "space.quota=7MiB", json!(7 << 20), "7340032"),
        ("volume", "exact/vol", "vol", "access.readonly", "access.readonly=on", json!(true), "on"),
    ] {
        let refusal = "owner refused the property update";
        for (clear, refused) in [(false, false), (true, false), (false, true)] {
            let response = if refused {
                LivePoolAdminResponse::error(2, refusal)
            } else {
                LivePoolAdminResponse::ok_machine_json(json!({
                    "ok": true, "operation": "set", "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
                    "type": kind, "name": name, "property": key, "clear": clear,
                    "value": if clear { &Value::Null } else { &value },
                    "display_value": if clear { "-" } else { display },
                }).to_string())
            };
            let clear_assignment = format!("{key}=-");
            let assignment = if clear { clear_assignment.as_str() } else { set };
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetSet,
                LivePoolAdminOutput::MachineJson, response);
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), &[kind, "set", target, assignment], true)
                .stdout(Stdio::from(full)).output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains("failed to write live property update JSON to stdout:"), "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
            if refused {
                assert!(stderr.contains(refusal), "{stderr}");
            } else {
                let action = if clear { "cleared" } else { "set" };
                assert!(stderr.contains(&format!("property {key:?} {action} on {kind} {target:?}")), "{stderr}");
            }
            assert!(!stderr.contains("7MiB") && !stderr.contains("7340032"), "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_dataset_set_checks_pool_target_and_typed_assignment() {
    let run = |assignment, response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetSet,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["volume", "set", "exact/child/vol", assignment], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, value)
    };
    let set = json!({
        "ok": true, "operation": "set", "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "name": "child/vol", "type": "volume", "property": "access.readonly",
        "value": true, "display_value": "on", "clear": false,
    });
    for (field, wrong, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("name", json!("vol"), "requested object and property"),
        ("type", json!("filesystem"), "requested object and property"),
        ("property", json!("access.atime"), "requested object and property"),
        ("value", json!("on"), "requested property value and clear mode"),
        ("value", json!(false), "requested property value and clear mode"),
        ("display_value", json!("off"), "requested property value and clear mode"),
        ("clear", json!(true), "requested property value and clear mode"),
    ] {
        let mut reply = set.clone();
        reply[field] = wrong;
        let (output, report) = run("access.readonly=on", LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("value").is_none(), "{report}");
    }
    let mut cleared = set.clone();
    cleared["value"] = Value::Null;
    cleared["display_value"] = json!("-");
    cleared["clear"] = json!(true);
    for (assignment, value) in [("access.readonly=on", &set), ("access.readonly=-", &cleared)] {
        let (output, report) = run(assignment, LivePoolAdminResponse::ok_machine_json(value.to_string()));
        assert!(output.status.success(), "{output:?}");
        assert_eq!(&report, value);
    }
    cleared.as_object_mut().unwrap().remove("value");
    let (output, report) = run("access.readonly=-", LivePoolAdminResponse::ok_machine_json(cleared.to_string()));
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(report["error"].as_str().unwrap().contains("requested property value"), "{report}");
    for response in [
        LivePoolAdminResponse::command_report_machine_json(1, set.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "set failed", set.to_string()),
    ] {
        let (output, report) = run("access.readonly=on", response);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("value").is_none(), "{report}");
    }
    let (output, report) = run("access.readonly=on", LivePoolAdminResponse::error(1, "set refused"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "set refused", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_dataset_rename_preserves_receipt_when_stdout_fails() {
    for kind in ["filesystem", "volume"] {
        let receipt = format!("{kind} 'old' renamed to 'new' in imported pool 'exact'");
        let args = [kind, "rename", "exact/old", "exact/new"];
        for full_stdout in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetRename,
                LivePoolAdminOutput::Human, LivePoolAdminResponse::ok_text(receipt.clone()));
            let mut command = inventory_command(root.path(), &args, false);
            if full_stdout {
                let full = fs::File::options().write(true).open("/dev/full").unwrap();
                command.stdout(Stdio::from(full));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            if full_stdout {
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert_eq!(output.status.code(), Some(1), "{stderr}");
                assert!(stderr.contains("failed to write live rename receipt to stdout:"), "{stderr}");
                assert!(stderr.contains(&receipt) && !stderr.contains("panicked"), "{stderr}");
            } else {
                assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
                assert_eq!(output.stdout, format!("{receipt}\n").into_bytes());
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_filesystem_destroy_checks_exact_pool_and_detached_filesystem() {
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetDestroy,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["filesystem", "destroy", "exact/parent/child", "--force"], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, value)
    };
    let receipt = json!({
        "ok": true, "operation": "destroy", "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "name": "parent/child", "type": "filesystem", "id": "11111111-2222-3333-4444-555555555555",
        "destroyed_entries": 1, "force": true, "child_count": 0, "snapshot_count": 0, "live_mount": false,
    });
    for (field, invalid, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("name", json!("child"), "requested filesystem and operation"),
        ("type", json!("volume"), "requested filesystem and operation"),
        ("id", json!("00000000-0000-0000-0000-000000000000"), "requested filesystem and operation"),
        ("destroyed_entries", json!(2), "one detached filesystem"),
        ("force", json!(false), "one detached filesystem"),
        ("child_count", json!(1), "one detached filesystem"),
        ("snapshot_count", json!(1), "one detached filesystem"),
        ("live_mount", json!(true), "one detached filesystem"),
    ] {
        let mut reply = receipt.clone();
        reply[field] = invalid;
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("id").is_none(), "{report}");
    }
    for response in [
        LivePoolAdminResponse::command_report_machine_json(1, receipt.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "destroy failed", receipt.to_string()),
    ] {
        let (output, report) = run(response);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("destroyed_entries").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::error(1, "filesystem is mounted"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "filesystem is mounted", "{report}");
    let (output, report) = run(LivePoolAdminResponse::ok_machine_json(receipt.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, receipt);
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_volume_destroy_checks_exact_pool_volume_and_logical_removal() {
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetDestroy,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["volume", "destroy", "exact/child/vol"], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, value)
    };
    let destroyed = json!({
        "ok": true, "operation": "destroy", "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "name": "child/vol", "type": "volume", "id": "11111111-2222-3333-4444-555555555555",
        "destroyed_entries": 1,
        "reclaim": {"authority": "pool-delete", "secure_erasure": false, "pending_plans": 1},
    });
    for (field, wrong, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("name", json!("vol"), "requested volume and operation"),
        ("type", json!("filesystem"), "requested volume and operation"),
        ("id", json!("invalid"), "requested volume and operation"),
        ("destroyed_entries", json!(0), "one logical deletion"),
        ("reclaim", json!({"authority": "pool-delete", "secure_erasure": true}), "one logical deletion"),
    ] {
        let mut reply = destroyed.clone();
        reply[field] = wrong;
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("id").is_none() && report.get("reclaim").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::ok_machine_json(destroyed.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, destroyed);
    for response in [
        LivePoolAdminResponse::command_report_machine_json(1, destroyed.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "destroy failed", destroyed.to_string()),
    ] {
        let (output, report) = run(response);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("destroyed_entries").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::error(1, "volume is read-only"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "volume is read-only", "{report}");
}

#[test]
#[ignore = "requires /dev/full, mount namespaces, and an existing /run/tidefs/pools mount target"]
fn live_dataset_create_and_resize_text_preserve_owner_confirmations() {
    for (args, request, text) in [
        (&["filesystem", "create", "exact/child"][..], LivePoolAdminCommand::DatasetCreate,
            "filesystem 'child' created in imported pool 'exact'\n  mountpoint: /mnt/exact/child"),
        (&["volume", "create", "exact/disk", "--size", "8KiB"][..], LivePoolAdminCommand::DatasetCreate,
            "volume 'disk' created in imported pool 'exact'\n  size=8 KiB  block_size=4 KiB"),
        (&["volume", "resize", "exact/disk", "--size", "16KiB"][..], LivePoolAdminCommand::DatasetResize,
            "volume 'disk' resized in imported pool 'exact'\n  size=16 KiB  block_size=4 KiB"),
    ] {
        let run = |response, fail_stdout| {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request, LivePoolAdminOutput::Human, response);
            let mut command = inventory_command(root.path(), args, false);
            if fail_stdout {
                command.stdout(Stdio::from(fs::File::options().write(true).open("/dev/full").unwrap()));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            output
        };
        let normal = run(LivePoolAdminResponse::ok_text(text), false);
        assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
        assert_eq!(normal.stdout, format!("{text}\n").into_bytes());

        let failed = run(LivePoolAdminResponse::ok_text(text), true);
        let error = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{args:?}: {error}");
        let operation = args[1];
        assert!(error.starts_with(&format!("tidefsctl dataset {operation}: failed to write live {operation} text to stdout:")), "{error}");
        assert_eq!(error.split_once('\n').unwrap().1, format!("{text}\n"));

        let refused = run(LivePoolAdminResponse::error(2, "owner declined publication"), true);
        let error = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(2), "{error}");
        assert!(error.contains("refused request: owner declined publication"), "{error}");
        assert!(!error.contains("failed to write") && !error.contains(text), "{error}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_dataset_create_and_resize_preserve_outcomes_on_stdout_failure() {
    for (args, request, kind, operation, outcome) in [
        (&["filesystem", "create", "exact/child"][..], LivePoolAdminCommand::DatasetCreate,
            "filesystem", "create", "filesystem \"child\" created"),
        (&["volume", "create", "exact/child", "--size", "8KiB"][..], LivePoolAdminCommand::DatasetCreate,
            "volume", "create", "volume \"child\" created with 8192 bytes"),
        (&["volume", "resize", "exact/child", "--size", "8KiB"][..], LivePoolAdminCommand::DatasetResize,
            "volume", "resize", "volume \"child\" resized to 8192 bytes"),
    ] {
        let report = json!({
            "ok": true, "operation": operation, "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
            "name": "child", "type": kind, "parent": "root", "id": "11111111-2222-3333-4444-555555555555",
            "mountpoint": (kind == "filesystem").then_some("/mnt/exact/child"),
            "size": (kind == "volume").then_some(8192), "block_size": (kind == "volume").then_some(4096),
            "generation": 7, "resize_generation": 2,
        });
        let refusal = "owner did not complete the request";
        for (response, expected) in [
            (LivePoolAdminResponse::ok_machine_json(report.to_string()), outcome),
            (LivePoolAdminResponse::error(2, refusal), refusal),
        ] {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::MachineJson, response);
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), args, true)
                .stdout(Stdio::from(full)).output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
            assert!(stderr.contains("failed to write live dataset JSON to stdout:"), "{stderr}");
            assert!(stderr.contains(expected) && !stderr.contains("panicked"), "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_volume_resize_checks_exact_pool_volume_and_geometry() {
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetResize,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["volume", "resize", "exact/child/vol", "--size", "8MiB"], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, value)
    };
    let resized = json!({
        "ok": true, "operation": "resize", "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "name": "child/vol", "type": "volume", "size": 8 << 20, "block_size": 4096,
        "generation": 7, "resize_generation": 2,
    });
    for (field, wrong, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("name", json!("vol"), "requested volume and operation"),
        ("type", json!("filesystem"), "requested volume and operation"),
        ("operation", json!("create"), "requested volume and operation"),
        ("size", json!(4 << 20), "requested geometry and valid generations"),
        ("block_size", json!(512), "requested geometry and valid generations"),
        ("resize_generation", json!(8), "requested geometry and valid generations"),
    ] {
        let mut reply = resized.clone();
        reply[field] = wrong;
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("size").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::ok_machine_json(resized.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, resized);
    for response in [
        LivePoolAdminResponse::command_report_machine_json(1, resized.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "resize failed", resized.to_string()),
    ] {
        let (output, report) = run(response);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("resize_generation").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::error(1, "volume is read-only"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "volume is read-only", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_dataset_creation_requires_exact_pool_object_and_shape() {
    let run = |args: &[&str], response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetCreate,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), args, true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    let fs = ["filesystem", "create", "exact/root/child"];
    let mounted = json!({
        "ok": true, "operation": "create", "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "type": "filesystem", "name": "root/child", "parent": "root",
        "id": "11111111-2222-3333-4444-555555555555", "mountpoint": "/mnt/pool/root/child",
        "size": null, "block_size": null,
    });
    for (field, wrong, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("name", json!("child"), "requested object"),
        ("type", json!("volume"), "requested object"),
        ("parent", json!("elsewhere"), "requested object"),
        ("id", json!("not-an-id"), "requested object"),
        ("mountpoint", json!("/mnt/pool/other"), "requested mount or volume geometry"),
        ("mountpoint", json!(null), "requested mount or volume geometry"),
    ] {
        let mut reply = mounted.clone();
        reply[field] = wrong;
        let (output, report) = run(&fs, LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("id").is_none() && report.get("mountpoint").is_none(), "{report}");
    }
    let (output, report) = run(&fs, LivePoolAdminResponse::ok_machine_json(mounted.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, mounted);
    let (output, report) = run(&["filesystem", "create", "exact/root/child", "--no-mount"],
        LivePoolAdminResponse::ok_machine_json(mounted.to_string()));
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(report.get("mountpoint").is_none(), "{report}");

    let vol = ["volume", "create", "exact/root/child", "--size", "8KiB"];
    let mut created = mounted.clone();
    created["type"] = json!("volume");
    created["size"] = json!(8192);
    created["block_size"] = json!(4096);
    created.as_object_mut().unwrap().remove("mountpoint");
    let (output, report) = run(&vol, LivePoolAdminResponse::ok_machine_json(created.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, created);
    let mut wrong_size = created.clone();
    wrong_size["size"] = json!(4096);
    for reply in [
        LivePoolAdminResponse::ok_machine_json(wrong_size.to_string()),
        LivePoolAdminResponse::command_report_machine_json(1, created.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "create failed", created.to_string()),
    ] {
        let (output, report) = run(&vol, reply);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("id").is_none(), "{report}");
    }
    let (output, report) = run(&fs, LivePoolAdminResponse::error(1, "created but could not be mounted"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "created but could not be mounted", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_scrub_json_retains_findings_and_refusals_when_stdout_fails() {
    for (surface, target, request, scope) in [
        ("pool", "exact", LivePoolAdminCommand::PoolScrub, "mounted-filesystem-content"),
        ("volume", "exact/vol", LivePoolAdminCommand::VolumeScrub, "committed-volume"),
        ("snapshot", "exact@saved", LivePoolAdminCommand::SnapshotScrub, "retained-filesystem-snapshot"),
    ] {
        let refusal = "owner declined scrub";
        for (code, owner_refuses) in [(0, false), (2, false), (2, true)] {
            let mut report = json!({
                "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
                "scope": scope, "state_source": "live-owner", "pass": code == 0,
                "repair_attempted": false, "repair_writeback": false,
            });
            if surface == "volume" {
                report["target"] = json!(target);
                report["scan_error"] = if code == 0 { Value::Null } else { json!("could not verify volume") };
            } else if surface == "snapshot" {
                report["snapshot"] = json!(target);
            }
            let response = || if owner_refuses {
                LivePoolAdminResponse::error(code, refusal)
            } else {
                LivePoolAdminResponse::command_report_machine_json(code, report.to_string())
            };
            let args = [surface, "scrub", target];
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::MachineJson, response());
            let output = run_command(root.path(), &args, true);
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert!(output.stderr.is_empty(), "{output:?}");
            assert_eq!(output.status.code(), Some(code), "{output:?}");
            let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
            if owner_refuses {
                assert_eq!(printed["error"], refusal, "{printed}");
            } else {
                assert_eq!(printed, report);
            }
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::MachineJson, response());
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), &args, true)
                .stdout(Stdio::from(full))
                .output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
            assert!(stderr.contains(&format!("tidefsctl {surface} scrub: failed to write live scrub JSON to stdout:")), "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
            assert_eq!(stderr.contains(refusal), owner_refuses, "{stderr}");
            if !owner_refuses {
                let fallback = stderr.lines().nth(1).unwrap_or_default();
                let reproduced: Value = serde_json::from_str(fallback)
                    .unwrap_or_else(|error| panic!("lost {surface} scrub findings: {error}: {stderr}"));
                assert_eq!(reproduced, report);
            }
        }
    }
}

#[test]
#[ignore = "requires /dev/full, mount namespaces, and an existing /run/tidefs/pools mount target"]
fn live_scrub_text_retains_the_original_report_when_stdout_fails() {
    for (surface, target, request) in [
        ("pool", "exact", LivePoolAdminCommand::PoolScrub),
        ("volume", "exact/vol", LivePoolAdminCommand::VolumeScrub),
        ("snapshot", "exact@saved", LivePoolAdminCommand::SnapshotScrub),
    ] {
        let args = [surface, "scrub", target];
        let run = |response, full| {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::Human, response);
            let mut command = inventory_command(root.path(), &args, false);
            if full {
                command.stdout(Stdio::from(fs::File::options().write(true).open("/dev/full").unwrap()));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            output
        };
        for (code, results) in [(0, "pass: yes\n  verified: 2 blocks"), (2, "pass: no\n  scan error: unreadable block")] {
            let text = format!("{surface} scrub: {target}\n  {results}\n  repair: not attempted");
            let report = || LivePoolAdminResponse::command_report_text(code, &text);
            let normal = run(report(), false);
            assert_eq!(normal.status.code(), Some(code), "{normal:?}");
            assert!(normal.stderr.is_empty(), "{normal:?}");
            assert_eq!(normal.stdout, format!("{text}\n").into_bytes());

            let failed = run(report(), true);
            let error = String::from_utf8_lossy(&failed.stderr);
            assert_eq!(failed.status.code(), Some(1), "{surface}: {error}");
            assert!(error.starts_with(&format!("tidefsctl {surface} scrub: failed to write live scrub text to stdout:")), "{error}");
            assert_eq!(error.split_once('\n').unwrap().1, format!("{text}\n"));
        }
        let refused = run(LivePoolAdminResponse::error(2, "owner declined scrub"), true);
        let error = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(2), "{error}");
        assert!(error.contains("refused request: owner declined scrub"), "{error}");
        assert!(!error.contains("failed to write") && !error.contains("pass:"), "{error}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_volume_scrub_checks_pool_target_scope_and_verdict() {
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::VolumeScrub,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["volume", "scrub", "exact/child/vol"], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, value)
    };
    let clean = json!({
        "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "target": "exact/child/vol", "scope": "committed-volume", "state_source": "live-owner",
        "repair_attempted": false, "pass": true, "scan_error": null, "volume_generation": 7,
    });
    let mut failed = clean.clone();
    failed["pass"] = json!(false);
    failed["scan_error"] = json!("could not verify volume");
    failed["volume_generation"] = Value::Null;
    let mut wrong_volume = failed.clone();
    wrong_volume["target"] = json!("exact/child/other");
    let mut wrong_pool = clean.clone();
    wrong_pool["pool_uuid"] = json!(WRONG_UUID);
    let mut wrong_scope = clean.clone();
    wrong_scope["scope"] = json!("retained-volume-snapshot");
    for (reply, code, reason) in [
        (&wrong_pool, 0, "requested Pool name and UUID"),
        (&wrong_volume, 1, "requested volume"),
        (&wrong_scope, 0, "read-only committed-volume scan"),
        (&clean, 1, "verdict did not match"),
        (&failed, 0, "verdict did not match"),
    ] {
        let (output, report) = run(LivePoolAdminResponse::command_report_machine_json(code, reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("pass").is_none(), "{report}");
    }
    for (reply, code) in [(&clean, 0), (&failed, 1)] {
        let (output, report) = run(LivePoolAdminResponse::command_report_machine_json(code, reply.to_string()));
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert_eq!(&report, reply);
    }
    let (output, report) = run(LivePoolAdminResponse::error_machine_json(1, "scan refused", clean.to_string()));
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(report.get("pass").is_none(), "{report}");
    let (output, report) = run(LivePoolAdminResponse::error(1, "scan refused"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "scan refused", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_dataset_get_checks_pool_object_type_and_property() {
    let run = |kind: &str, target: &str, property: &str, response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetGet,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &[kind, "get", target, property], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    let root = json!({
        "ok": true, "operation": "get", "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "type": "filesystem", "name": "root", "property": "access.readonly", "value": false,
    });
    for (field, wrong, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("pool", json!("other"), "requested Pool name and UUID"),
        ("name", json!("other"), "requested dataset name and type"),
        ("type", json!("volume"), "requested dataset name and type"),
        ("property", json!("space.available"), "requested property selection"),
        ("operation", json!("set"), "requested property selection"),
    ] {
        let mut reply = root.clone();
        reply[field] = wrong;
        let (output, report) = run("filesystem", "exact", "access.readonly", LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("value").is_none(), "{report}");
    }
    for response in [
        LivePoolAdminResponse::command_report_machine_json(1, root.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "get failed", root.to_string()),
    ] {
        let (output, report) = run("filesystem", "exact", "access.readonly", response);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("value").is_none(), "{report}");
    }
    let (output, report) = run("filesystem", "exact", "access.readonly", LivePoolAdminResponse::ok_machine_json(root.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, root);

    let mut volume = root;
    volume["type"] = json!("volume");
    volume["name"] = json!("child/vol");
    volume.as_object_mut().unwrap().remove("property");
    volume.as_object_mut().unwrap().remove("value");
    volume["items"] = json!([{"property":"space.capacity","value":4096}, {"property":"identity.guid","value":null}]);
    let (output, report) = run("volume", "exact/child/vol", "all", LivePoolAdminResponse::ok_machine_json(volume.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, volume);
    volume["items"][0].as_object_mut().unwrap().remove("value");
    let (output, report) = run("volume", "exact/child/vol", "all", LivePoolAdminResponse::ok_machine_json(volume.to_string()));
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(report.get("items").is_none(), "{report}");

    let (output, report) = run("volume", "exact/child/vol", "all", LivePoolAdminResponse::error(1, "missing volume"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "missing volume", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_dataset_inventory_checks_each_batch_before_printing_or_merging() {
    let row = |pool: &str, uuid: &str| json!({
        "pool": pool, "pool_uuid": uuid, "name": pool, "path": "", "type": "filesystem",
        "id": "00000000-0000-0000-0000-000000000000",
    });
    let report = |pool: &str, uuid: &str, items: Value| json!({
        "ok": true, "pool": pool, "pool_name": pool, "pool_uuid": uuid, "items": items,
    });
    let root = tempfile::tempdir().unwrap();
    let good = row("exact", EXACT);
    let mut foreign = row("wrong-row", WRONG_NAME);
    foreign["pool_uuid"] = json!(EXACT);
    let owners = [
        ("exact", EXACT, report("exact", EXACT, json!([good]))),
        ("wrong-batch", WRONG_UUID, report("wrong-batch", EXACT, json!([row("wrong-batch", EXACT)]))),
        ("wrong-row", WRONG_NAME, report("wrong-row", WRONG_NAME, json!([row("wrong-row", WRONG_NAME), foreign]))),
        ("empty", NO_STATUS, report("empty", NO_STATUS, json!([]))),
    ].map(|(pool, uuid, reply)| serve_reply(root.path(), pool, uuid, LivePoolAdminCommand::DatasetList,
        LivePoolAdminOutput::MachineJson, LivePoolAdminResponse::ok_machine_json(reply.to_string())));
    let output = run_command(root.path(), &["dataset", "list"], true);
    for owner in owners {
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
    }
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let actual: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(actual["ok"], false, "{actual}");
    assert_eq!(actual["items"], json!([good]), "{actual}");
    let errors = actual["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 2, "{actual}");
    assert!(errors.iter().any(|e| e.as_str().unwrap().contains("wrong-batch")), "{actual}");
    assert!(errors.iter().any(|e| e.as_str().unwrap().contains("wrong-row")), "{actual}");

    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::DatasetList,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["filesystem", "list", "--pool", "exact"], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, result)
    };
    let mut wrong_type = good.clone();
    wrong_type["name"] = json!("exact/vol");
    wrong_type["path"] = json!("vol");
    wrong_type["type"] = json!("volume");
    let mut wrong_name = good.clone();
    wrong_name["name"] = json!("different-pool");
    let completed = report("exact", EXACT, json!([good]));
    for response in [
        LivePoolAdminResponse::ok_machine_json(report("exact", EXACT, json!([wrong_type])).to_string()),
        LivePoolAdminResponse::ok_machine_json(report("exact", EXACT, json!([wrong_name])).to_string()),
        LivePoolAdminResponse::command_report_machine_json(1, completed.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "list failed", completed.to_string()),
    ] {
        let (output, actual) = run(response);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(actual["ok"], false, "{actual}");
        assert!(actual.get("items").is_none(), "{actual}");
    }
    let (output, actual) = run(LivePoolAdminResponse::ok_machine_json(completed.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(actual, completed);
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_dataset_inventory_requires_distinct_paths_and_stable_ids_in_each_pool() {
    let root_id = "00000000-0000-0000-0000-000000000000";
    let child_id = "12345678-0000-0000-0000-000000000001";
    let other_id = "12345678-0000-0000-0000-000000000002";
    let row = |pool: &str, uuid, path: &str, id| json!({
        "pool": pool, "pool_uuid": uuid, "type": "filesystem", "path": path, "id": id,
        "name": if path.is_empty() { pool.to_owned() } else { format!("{pool}/{path}") },
    });
    let serve = |root: &Path, pool, uuid, items| serve_reply(root, pool, uuid, LivePoolAdminCommand::DatasetList,
        LivePoolAdminOutput::MachineJson, LivePoolAdminResponse::ok_machine_json(json!({
            "ok": true, "pool_name": pool, "pool": pool, "pool_uuid": uuid, "items": items,
        }).to_string()));
    let root = tempfile::tempdir().unwrap();
    let primary = row("exact", EXACT, "", root_id);
    let sibling = row("sibling", NO_STATUS, "", root_id);
    let owners = [
        serve(root.path(), "exact", EXACT, json!([primary])),
        serve(root.path(), "sibling", NO_STATUS, json!([sibling])),
        serve(root.path(), "ambiguous", WRONG_UUID, json!([
            row("ambiguous", WRONG_UUID, "one", child_id),
            row("ambiguous", WRONG_UUID, "two", child_id),
        ])),
    ];
    let output = run_command(root.path(), &["dataset", "list"], true);
    for owner in owners {
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
    }
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["items"], json!([primary, sibling]), "{report}");
    assert!(report["errors"][0].as_str().unwrap().contains("duplicate dataset path or ID"), "{report}");

    let child = row("exact", EXACT, "child", child_id);
    let mut missing_id = child.clone();
    missing_id.as_object_mut().unwrap().remove("id");
    for (items, error) in [
        (json!([child, row("exact", EXACT, "child", other_id)]), Some("duplicate dataset path or ID")),
        (json!([primary, primary]), Some("duplicate dataset path or ID")),
        (json!([missing_id]), Some("invalid dataset ID")),
        (json!([row("exact", EXACT, "child", root_id)]), Some("invalid dataset ID")),
        (json!([row("exact", EXACT, "", child_id)]), Some("invalid dataset ID")),
        (json!([row("exact", EXACT, "child", "eeeeeeeeEEEE-00000000-0000-0000-0000")]), Some("invalid dataset ID")),
        (json!([primary, child]), None),
    ] {
        let root = tempfile::tempdir().unwrap();
        let owner = serve(root.path(), "exact", EXACT, items.clone());
        let output = run_command(root.path(), &["filesystem", "list", "--pool", "exact"], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        if let Some(error) = error {
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert!(report.get("items").is_none(), "{report}");
            assert!(report["error"].as_str().unwrap().contains(error), "{report}");
        } else {
            assert!(output.status.success(), "{output:?}");
            assert_eq!(report["items"], items, "{report}");
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_list_refuses_an_unterminated_reply_and_keeps_healthy_rows() {
    const UNTERMINATED: &str = "00000000000000000000000000000005";
    let root = tempfile::tempdir().unwrap();
    let incomplete = serve_raw_reply(
        root.path(),
        "unterminated",
        UNTERMINATED,
        LivePoolAdminCommand::PoolStatus,
        LivePoolAdminOutput::MachineJson,
        serde_json::to_string(&status("unterminated", UNTERMINATED)).unwrap(),
    );
    let healthy = serve_reply(
        root.path(),
        "exact",
        EXACT,
        LivePoolAdminCommand::PoolStatus,
        LivePoolAdminOutput::MachineJson,
        status("exact", EXACT),
    );
    let output = run_command(root.path(), &["pool", "list"], true);
    incomplete.join().unwrap();
    healthy.join().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["pools"], json!([{"pool_name": "exact", "pool_uuid": EXACT}]));
    let errors = report["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{report}");
    let error = errors[0].as_str().unwrap();
    assert!(error.contains(&format!("unterminated ({UNTERMINATED})")), "{error}");
    assert!(error.contains("missing newline terminator"), "{error}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_list_refuses_an_oversized_manifest_and_accepts_an_exact_fit() {
    use tidefs_posix_filesystem_adapter_daemon::live_owner::MAX_LIVE_OWNER_MANIFEST_BYTES;

    const OVERSIZED: &str = "00000000000000000000000000000004";
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join(OVERSIZED);
    fs::create_dir(&directory).unwrap();
    let mut oversized = serde_json::to_vec(&json!({
        "pool_name": "oversized", "pool_uuid": OVERSIZED, "owner_kind": "fuse",
        "socket_path": directory.join("owner.sock"),
    })).unwrap();
    // The entire JSON value fits in the first 64 KiB, but the file does not.
    oversized.resize(MAX_LIVE_OWNER_MANIFEST_BYTES + 1, b' ');
    fs::write(directory.join("owner.json"), oversized).unwrap();

    let healthy = serve_reply(
        root.path(), "exact", EXACT, LivePoolAdminCommand::PoolStatus,
        LivePoolAdminOutput::MachineJson, status("exact", EXACT),
    );
    let manifest = root.path().join(EXACT).join("owner.json");
    let mut exact = fs::read(&manifest).unwrap();
    exact.resize(MAX_LIVE_OWNER_MANIFEST_BYTES, b' ');
    fs::write(&manifest, exact).unwrap();

    let output = run_command(root.path(), &["pool", "list"], true);
    healthy.join().unwrap_or_else(|_| panic!("healthy fixture failed: {output:?}"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["pools"], json!([{"pool_name": "exact", "pool_uuid": EXACT}]));
    let errors = report["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{report}");
    let error = errors[0].as_str().unwrap();
    assert!(error.contains(&format!("{OVERSIZED}/owner.json")), "{error}");
    assert!(error.contains("manifest exceeds 65536 bytes"), "{error}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_list_refuses_a_fifo_manifest_and_keeps_healthy_rows() {
    const FIFO: &str = "00000000000000000000000000000003";
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join(FIFO);
    fs::create_dir(&directory).unwrap();
    let manifest = directory.join("owner.json");
    let created = Command::new("mkfifo").arg(&manifest).output().unwrap();
    assert!(created.status.success(), "{created:?}");

    let healthy = serve_reply(
        root.path(),
        "exact",
        EXACT,
        LivePoolAdminCommand::PoolStatus,
        LivePoolAdminOutput::MachineJson,
        status("exact", EXACT),
    );
    let output = run_command(root.path(), &["pool", "list"], true);
    healthy.join().unwrap_or_else(|_| panic!("healthy fixture failed: {output:?}"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["pools"], json!([{"pool_name": "exact", "pool_uuid": EXACT}]));
    let errors = report["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{report}");
    let error = errors[0].as_str().unwrap();
    assert!(error.contains(&format!("{FIFO}/owner.json")), "{error}");
    assert!(error.contains("manifest must be a regular file"), "{error}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn direct_live_status_json_reports_stdout_failure_without_panicking() {
    for (surface, request) in [
        ("pool", LivePoolAdminCommand::PoolStatus),
        ("device", LivePoolAdminCommand::DeviceStatus),
    ] {
        let refusal = "owner declined direct status";
        for owner_refuses in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let response = if owner_refuses {
                LivePoolAdminResponse::error(2, refusal)
            } else {
                status("exact", EXACT)
            };
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::MachineJson, response);
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), &[surface, "status", "exact"], true)
                .stdout(Stdio::from(full))
                .output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains(&format!("tidefsctl {surface} status: failed to write live status JSON to stdout:")), "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
            assert_eq!(stderr.contains(refusal), owner_refuses, "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn direct_live_status_text_reports_stdout_failure_without_panicking() {
    let text = "state:      Active\nowner:      local";
    for (surface, request, scope) in [
        ("pool", LivePoolAdminCommand::PoolStatus, "scope:      local-pool\n"),
        ("device", LivePoolAdminCommand::DeviceStatus, ""),
    ] {
        for full_stdout in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let response = LivePoolAdminResponse::ok_machine_json(
                json!({"pool_name": "exact", "pool_uuid": EXACT, "text": text}).to_string(),
            );
            let owner = serve_reply(root.path(), "exact", EXACT, request,
                LivePoolAdminOutput::Human, response);
            let mut command = inventory_command(root.path(), &[surface, "status", "exact"], false);
            if full_stdout {
                let full = fs::File::options().write(true).open("/dev/full").unwrap();
                command.stdout(Stdio::from(full));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            if full_stdout {
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert_eq!(output.status.code(), Some(1), "{stderr}");
                assert!(stderr.contains(&format!("tidefsctl {surface} status: failed to write live status text to stdout:")), "{stderr}");
                assert!(!stderr.contains("panicked") && !stderr.contains("state:      Active"), "{stderr}");
            } else {
                assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");
                assert_eq!(String::from_utf8(output.stdout).unwrap(),
                    format!("path:       tidefsctl {surface} status\n{scope}source_classification: source:live-owner\n{text}\n"));
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn direct_status_does_not_wait_for_a_late_partial_reply() {
    for (surface, command, mode) in [
        ("pool", LivePoolAdminCommand::PoolStatus, LivePoolAdminOutput::MachineJson),
        ("device", LivePoolAdminCommand::DeviceStatus, LivePoolAdminOutput::Human),
    ] {
        let json = mode == LivePoolAdminOutput::MachineJson;
        let root = tempfile::tempdir().unwrap();
        let server = serve_owner(root.path(), "exact", EXACT, command, mode, |mut stream| {
            stream.write_all(b" ").unwrap();
            thread::sleep(Duration::from_secs(3));
            stream.write_all(b" ").unwrap();
            // Both gaps are below five seconds. A per-read timeout, or no
            // timeout, would let this otherwise valid reply reach stdout.
            stream.set_read_timeout(Some(Duration::from_millis(3250))).unwrap();
            match stream.read(&mut [0]) {
                Ok(0) => (),
                Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    let response = LivePoolAdminResponse::ok_machine_json(
                        json!({"pool_name": "exact", "pool_uuid": EXACT, "state": "Active", "text": "state: Active"}).to_string(),
                    );
                    writeln!(stream, "{}", serde_json::to_string(&response).unwrap()).unwrap();
                }
                other => panic!("expected a closed or waiting status client, got {other:?}"),
            }
        });
        let output = run_command(root.path(), &[surface, "status", "exact"], json);
        server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let reason = "did not finish its status reply within five seconds";
        if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"], EXACT, "{report}");
            assert!(report.get("state").is_none(), "{report}");
            assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn scoped_live_inventory_refuses_a_late_complete_reply() {
    for (surface, mode) in [
        ("dataset", LivePoolAdminOutput::MachineJson),
        ("filesystem", LivePoolAdminOutput::Human),
        ("volume", LivePoolAdminOutput::MachineJson),
    ] {
        let root = tempfile::tempdir().unwrap();
        let server = serve_owner(
            root.path(),
            "exact",
            EXACT,
            LivePoolAdminCommand::DatasetList,
            mode,
            move |mut stream| {
                stream.write_all(b" ").unwrap();
                thread::sleep(Duration::from_secs(3));
                stream.write_all(b" ").unwrap();
                // A fresh five seconds per read would accept the complete
                // reply. With one budget the CLI closes at five seconds.
                stream
                    .set_read_timeout(Some(Duration::from_millis(3250)))
                    .unwrap();
                match stream.read(&mut [0]) {
                    Ok(0) => (),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        let response = if mode == LivePoolAdminOutput::MachineJson {
                            LivePoolAdminResponse::ok_machine_json(
                                json!({"ok": true, "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT, "items": []}).to_string(),
                            )
                        } else {
                            LivePoolAdminResponse::ok_text("no items")
                        };
                        writeln!(stream, "{}", serde_json::to_string(&response).unwrap()).unwrap();
                    }
                    other => panic!("expected a closed or waiting inventory client, got {other:?}"),
                }
            },
        );
        let json = mode == LivePoolAdminOutput::MachineJson;
        let output = run_command(root.path(), &[surface, "list", "--pool", "exact"], json);
        server
            .join()
            .unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert_eq!(output.status.code(), Some(1), "{surface}: {output:?}");
        let reason = "did not finish its inventory reply within five seconds";
        if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"], EXACT, "{report}");
            assert!(report.get("items").is_none(), "{report}");
            assert!(
                report["error"].as_str().unwrap().contains(reason),
                "{report}"
            );
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(reason),
                "{output:?}"
            );
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_snapshot_list_refuses_a_late_complete_reply() {
    for mode in [LivePoolAdminOutput::Human, LivePoolAdminOutput::MachineJson] {
        let root = tempfile::tempdir().unwrap();
        let json = mode == LivePoolAdminOutput::MachineJson;
        let owner = serve_owner(
            root.path(),
            "exact",
            EXACT,
            LivePoolAdminCommand::SnapshotList,
            mode,
            move |mut stream| {
                stream.write_all(b" ").unwrap();
                thread::sleep(Duration::from_secs(3));
                stream.write_all(b" ").unwrap();
                // A fresh budget per read would accept the complete frame.
                stream
                    .set_read_timeout(Some(Duration::from_millis(3250)))
                    .unwrap();
                match stream.read(&mut [0]) {
                    Ok(0) => (),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        let response = if json {
                            LivePoolAdminResponse::ok_machine_json(
                                json!({
                                    "pool_name": "exact", "pool_uuid": EXACT,
                                    "snapshots": [], "volume_snapshots": [],
                                })
                                .to_string(),
                            )
                        } else {
                            LivePoolAdminResponse::ok_text("no snapshots")
                        };
                        writeln!(stream, "{}", serde_json::to_string(&response).unwrap()).unwrap();
                    }
                    other => {
                        panic!("expected a closed or waiting snapshot list client, got {other:?}")
                    }
                }
            },
        );
        let output = run_command(root.path(), &["snapshot", "list", "exact"], json);
        owner.join().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let reason = "did not finish its snapshot list reply within five seconds";
        if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"], EXACT, "{report}");
            assert!(report.get("snapshots").is_none(), "{report}");
            assert!(report.get("volume_snapshots").is_none(), "{report}");
            assert!(
                report["error"].as_str().unwrap().contains(reason),
                "{report}"
            );
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(reason), "{stderr}");
            assert!(
                stderr.contains(&format!("request identified pool uuid {EXACT}")),
                "{stderr}"
            );
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_snapshot_holds_refuses_a_late_complete_reply() {
    for args in [
        &["snapshot", "holds", "exact"][..],
        &["snapshot", "holds", "exact", "saved"][..],
        &["snapshot", "holds", "exact/named@saved"][..],
    ] {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_owner(
            root.path(),
            "exact",
            EXACT,
            LivePoolAdminCommand::SnapshotHolds,
            LivePoolAdminOutput::Human,
            |mut stream| {
                stream.write_all(b" ").unwrap();
                thread::sleep(Duration::from_secs(3));
                stream.write_all(b" ").unwrap();
                // A per-read timeout would accept this otherwise valid report.
                // A single budget closes the CLI side before the last byte.
                stream
                    .set_read_timeout(Some(Duration::from_millis(3250)))
                    .unwrap();
                match stream.read(&mut [0]) {
                    Ok(0) => (),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        let response = LivePoolAdminResponse::ok_text("no snapshot holds");
                        writeln!(stream, "{}", serde_json::to_string(&response).unwrap()).unwrap();
                    }
                    other => {
                        panic!("expected a closed or waiting snapshot holds client, got {other:?}")
                    }
                }
            },
        );
        let output = run_command(root.path(), args, false);
        owner.join().unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("did not finish its snapshot holds reply within five seconds"),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!("request identified pool uuid {EXACT}")),
            "{stderr}"
        );
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_list_preserves_live_rows_after_an_incomplete_reply_times_out() {
    const STALLED: &str = "00000000000000000000000000000002";
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join(STALLED);
    fs::create_dir(&directory).unwrap();
    let path = directory.join("owner.sock");
    let listener = UnixListener::bind(&path).unwrap();
    fs::write(
        directory.join("owner.json"),
        json!({"pool_name": "stalled", "pool_uuid": STALLED, "owner_kind": "fuse", "socket_path": path})
            .to_string(),
    )
    .unwrap();
    let stalled = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: LivePoolAdminRequest = serde_json::from_str(&line).unwrap();
        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        assert_eq!(request.pool_uuid.as_deref(), Some(STALLED));
        drop(reader);
        stream.write_all(b"{").unwrap();
        // Keep the frame incomplete until the CLI closes the connection.
        assert_eq!(BufReader::new(&stream).read_line(&mut String::new()).unwrap(), 0);
    });
    let healthy = serve_reply(
        root.path(), "exact", EXACT, LivePoolAdminCommand::PoolStatus,
        LivePoolAdminOutput::MachineJson, status("exact", EXACT),
    );
    let output = run_command(root.path(), &["pool", "list"], true);
    stalled.join().unwrap();
    healthy.join().unwrap_or_else(|_| panic!("healthy fixture failed: {output:?}"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["pools"], json!([{"pool_name": "exact", "pool_uuid": EXACT}]));
    let errors = report["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{report}");
    let error = errors[0].as_str().unwrap();
    assert!(error.contains(&format!("stalled ({STALLED})")), "{error}");
    assert!(error.contains("did not finish its inventory reply within five seconds"), "{error}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn name_only_import_refuses_a_full_queue_without_selecting_a_sibling() {
    use rustix::io::Errno;
    use rustix::net::{
        bind, connect, listen, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType,
    };

    let root = tempfile::tempdir().unwrap();
    let busy_uuid = "00000000000000000000000000000006";
    let manifest = |uuid| {
        let directory = root.path().join(uuid);
        fs::create_dir(&directory).unwrap();
        let socket = directory.join("owner.sock");
        fs::write(
            directory.join("owner.json"),
            json!({"pool_name": "exact", "pool_uuid": uuid, "owner_kind": "fuse", "socket_path": socket})
                .to_string(),
        ).unwrap();
        socket
    };
    let busy = manifest(busy_uuid);
    let address = SocketAddrUnix::new(&busy).unwrap();
    let socket = || socket_with(
        AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None,
    ).unwrap();
    let listener = socket();
    bind(&listener, &address).unwrap();
    listen(&listener, 0).unwrap();
    let queued = socket();
    connect(&queued, &address).unwrap();
    assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));

    let sibling = UnixListener::bind(manifest(EXACT)).unwrap();
    sibling.set_nonblocking(true).unwrap();
    let output = run_command(root.path(), &["pool", "import", "exact", "--no-mount"], true);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert!(report.get("pool_uuid").is_none() && report.get("already_owned").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(&format!("{busy_uuid}/owner.sock")), "{error}");
    assert!(error.contains("connection queue is full; retry name-only lookup"), "{error}");
    while let Ok((mut probe, _)) = sibling.accept() {
        let mut line = String::new();
        assert_eq!(BufReader::new(&mut probe).read_line(&mut line).unwrap(), 0, "{line}");
    }
    assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn name_only_preflight_reports_a_full_owner_queue() {
    use rustix::io::Errno;
    use rustix::net::{
        bind, connect, listen, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType,
    };

    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join(EXACT);
    fs::create_dir(&directory).unwrap();
    let path = directory.join("owner.sock");
    let address = SocketAddrUnix::new(&path).unwrap();
    let socket = || {
        socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .unwrap()
    };
    let listener = socket();
    bind(&listener, &address).unwrap();
    listen(&listener, 0).unwrap();
    let queued = socket();
    connect(&queued, &address).unwrap();
    assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));
    fs::write(
        directory.join("owner.json"),
        json!({"pool_name": "exact", "pool_uuid": EXACT, "owner_kind": "fuse", "socket_path": path})
            .to_string(),
    )
    .unwrap();

    let commands: &[&[&str]] = &[
        &["device", "status", "exact"],
        &["device", "remove", "exact", "/dev/not-a-member"],
        &["pool", "integrity-check", "exact"],
        #[cfg(feature = "cluster")]
        &["cluster", "status", "exact"],
    ];
    for args in commands {
        let output = run_command(root.path(), args, true);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["command"], args[0], "{report}");
        assert_eq!(report["operation"], args[1], "{report}");
        assert!(report.get("pool_uuid").is_none(), "{report}");
        assert!(report["error"]
            .as_str()
            .unwrap()
            .contains("connection queue is full; retry the command"), "{report}");
    }
    assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn exact_owner_queue_refusal_blocks_offline_access_and_dispatch() {
    use rustix::io::Errno;
    use rustix::net::{
        bind, connect, listen, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType,
    };

    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(256 << 20).unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "create", "exact", "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member)
        .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
        .output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: Value = serde_json::from_slice(&created.stdout).unwrap();
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let check = |output: Output| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["pool_uuid"], uuid);
        let error = report["error"].as_str().unwrap();
        assert!(error.contains("connection queue is full; retry the command"), "{report}");
    };

    for preflight in [true, false] {
        let registry = tempfile::tempdir().unwrap();
        let directory = registry.path().join(&uuid);
        fs::create_dir(&directory).unwrap();
        let path = directory.join("owner.sock");
        fs::write(directory.join("owner.json"), json!({
            "pool_name": "exact", "pool_uuid": uuid, "owner_kind": "fuse", "socket_path": path,
        }).to_string()).unwrap();
        let address = SocketAddrUnix::new(&path).unwrap();
        let socket = || socket_with(
            AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None,
        ).unwrap();
        let listener = socket();
        bind(&listener, &address).unwrap();
        let queued = if preflight {
            listen(&listener, 0).unwrap();
            let queued = socket();
            connect(&queued, &address).unwrap();
            assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));
            Some(queued)
        } else {
            // Linux admits two probes with backlog 1: the name lookup and
            // exact manifest recheck. The request connection then sees full.
            listen(&listener, 1).unwrap();
            None
        };
        if preflight {
            let member = member.to_str().unwrap();
            check(run_command(registry.path(), &["pool", "status", "exact", "--devices", member], true));
            check(run_command(registry.path(), &["pool", "import", "exact", "--no-mount", "--devices", member], true));
        } else {
            check(run_command(registry.path(), &["pool", "import", "exact", "--no-mount"], true));
        }
        assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));
        drop(queued);
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_list_preserves_live_rows_when_an_owner_queue_is_full() {
    use rustix::io::Errno;
    use rustix::net::{
        bind, connect, listen, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType,
    };

    // The full queue sorts first, so the healthy row must be found afterward.
    const BUSY: &str = "00000000000000000000000000000001";
    for json in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(BUSY);
        fs::create_dir(&directory).unwrap();
        let path = directory.join("owner.sock");
        let address = SocketAddrUnix::new(&path).unwrap();
        let socket = || {
            socket_with(
                AddressFamily::UNIX,
                SocketType::STREAM,
                SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
                None,
            )
            .unwrap()
        };
        let listener = socket();
        bind(&listener, &address).unwrap();
        listen(&listener, 0).unwrap();
        let queued = socket();
        connect(&queued, &address).unwrap();
        assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));
        fs::write(
            directory.join("owner.json"),
            json!({"pool_name": "busy", "pool_uuid": BUSY, "owner_kind": "fuse", "socket_path": path})
                .to_string(),
        )
        .unwrap();

        let healthy = serve_reply(
            root.path(), "exact", EXACT, LivePoolAdminCommand::PoolStatus,
            LivePoolAdminOutput::MachineJson, status("exact", EXACT),
        );
        let output = run_command(root.path(), &["pool", "list"], json);
        healthy.join().unwrap_or_else(|_| panic!("healthy fixture failed: {output:?}"));
        assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false);
            assert_eq!(report["pools"], json!([{"pool_name": "exact", "pool_uuid": EXACT}]));
            let errors = report["errors"].as_array().unwrap();
            assert_eq!(errors.len(), 1, "{report}");
            errors[0].as_str().unwrap().to_owned()
        } else {
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{:<24} POOL UUID\n{:<24} {EXACT}\n", "NAME", "exact"),
            );
            String::from_utf8(output.stderr).unwrap()
        };
        assert!(error.contains(&format!("busy ({BUSY})")), "{error}");
        assert!(error.contains("connection queue is full; retry inventory"), "{error}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn aggregate_inventory_overlaps_silent_owners_and_keeps_verified_rows() {
    const FIRST: &str = "00000000000000000000000000000001";
    const SECOND: &str = "00000000000000000000000000000002";
    for (args, command, key) in [
        (&["pool", "list"][..], LivePoolAdminCommand::PoolStatus, "pools"),
        (&["pool", "status"][..], LivePoolAdminCommand::PoolStatus, "pools"),
        (&["dataset", "list"][..], LivePoolAdminCommand::DatasetList, "items"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let silence = |mut stream: UnixStream| {
            stream.set_read_timeout(Some(Duration::from_secs(14))).unwrap();
            // Hold the real accepted connection until the CLI's readout deadline.
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        };
        let stalled = [("first-stalled", FIRST), ("second-stalled", SECOND)].map(|(name, uuid)| {
            serve_owner(root.path(), name, uuid, command, LivePoolAdminOutput::MachineJson, silence)
        });
        let healthy = [("first-healthy", EXACT), ("second-healthy", WRONG_UUID)].map(|(name, uuid)| {
            let reply = if command == LivePoolAdminCommand::DatasetList {
                LivePoolAdminResponse::ok_machine_json(json!({
                    "ok": true, "pool": name, "pool_name": name, "pool_uuid": uuid,
                    "items": [{"name": name, "path": "", "type": "filesystem", "pool": name,
                        "pool_uuid": uuid, "id": "00000000-0000-0000-0000-000000000000"}],
                }).to_string())
            } else {
                status(name, uuid)
            };
            serve_owner_with_accept_budget(
                root.path(), name, uuid, command, LivePoolAdminOutput::MachineJson,
                Duration::from_secs(16), move |mut stream| {
                    writeln!(stream, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
                },
            )
        });
        // Observe the stock result, not timeout(1)'s eight-second short circuit.
        let mut cli = inventory_command_with_timeout(root.path(), args, true, "18s");
        let start = Instant::now();
        let output = cli.output().unwrap();
        let elapsed = start.elapsed();
        for owner in stalled.into_iter().chain(healthy) {
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        }
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        let rows = report[key].as_array().unwrap();
        let uuids: Vec<_> = rows.iter().map(|row| row["pool_uuid"].as_str().unwrap()).collect();
        assert_eq!(uuids, [EXACT, WRONG_UUID], "{report}");
        let errors = report["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 2, "{report}");
        for (error, (name, uuid)) in errors.iter().zip([("first-stalled", FIRST), ("second-stalled", SECOND)]) {
            let text = error.as_str().unwrap();
            assert!(text.contains(&format!("{name} ({uuid})")) && text.contains("within five seconds"), "{report}");
        }
        eprintln!("{args:?}: {elapsed:?}; two exact refusals and two verified rows");
        assert!(elapsed < Duration::from_secs(8), "inventory waited for serial owner deadlines: {elapsed:?}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_list_requires_a_matching_status_reply() {
    for json in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let output = run_list(root.path(), json);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = if json {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false);
            assert_eq!(
                report["pools"],
                json!([{"pool_name": "exact", "pool_uuid": EXACT}])
            );
            report["errors"]
                .as_array()
                .unwrap()
                .iter()
                .map(|error| error.as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            let stdout = std::str::from_utf8(&output.stdout).unwrap();
            assert_eq!(
                stdout,
                format!("{:<24} POOL UUID\n{:<24} {EXACT}\n", "NAME", "exact")
            );
            String::from_utf8(output.stderr).unwrap()
        };
        for uuid in [WRONG_NAME, WRONG_UUID, NO_STATUS, INVALID_JSON] {
            assert!(errors.contains(uuid), "{errors}");
        }
        assert_eq!(
            errors
                .matches("did not confirm the requested Pool name and UUID")
                .count(),
            2,
            "{errors}"
        );
        assert!(
            errors.contains("expected a machine JSON Pool status reply"),
            "{errors}"
        );
        assert!(
            errors.contains("decode live-owner machine JSON"),
            "{errors}"
        );
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_status_errors_publish_only_typed_diagnostics() {
    let run = |surface, command, detail: Value| {
        let root = tempfile::tempdir().unwrap();
        let server = serve_reply(root.path(), "exact", EXACT, command, LivePoolAdminOutput::MachineJson,
            LivePoolAdminResponse::error_machine_json(1, "owner declined status", detail.to_string()));
        let output = run_command(root.path(), &[surface, "status", "exact"], true);
        server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    for (surface, command) in [
        ("pool", LivePoolAdminCommand::PoolStatus),
        ("device", LivePoolAdminCommand::DeviceStatus),
    ] {
        let busy = json!({
            "kind": "owner_busy", "command": surface, "operation": "status", "retryable": true,
            "pool_name": "other", "pool_uuid": WRONG_UUID, "health": "Online", "members": [],
            "mountpoint": "/tmp/unverified", "error": "unverified", "detail": {"state": "Active"},
        });
        let (output, report) = run(surface, command.clone(), busy);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(report["kind"], "owner_busy", "{report}");
        assert_eq!(report["retryable"], true, "{report}");
        assert_eq!(report["pool_name"], "exact", "{report}");
        assert_eq!(report["pool_uuid"], EXACT, "{report}");
        assert_eq!(report["error"], "owner declined status", "{report}");
        assert_eq!(report["command"], surface, "{report}");
        assert_eq!(report["operation"], "status", "{report}");
        for field in ["health", "members", "mountpoint", "detail"] {
            assert!(report.get(field).is_none(), "{report}");
        }
        for invalid in [
            json!({"kind": "unsupported_command", "command": surface, "operation": "remove"}),
            json!({"kind": "owner_busy", "command": surface, "operation": "status", "retryable": "yes"}),
        ] {
            let (output, report) = run(surface, command.clone(), invalid);
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert!(report["error"].as_str().unwrap().contains("valid diagnostic"), "{report}");
            assert!(report.get("retryable").is_none(), "{report}");
        }
        let (output, report) = run(surface, command, json!({"kind": "unsupported_version", "version": 2}));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(report["kind"], "unsupported_version", "{report}");
        assert_eq!(report["version"], 2, "{report}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn failed_live_status_cannot_print_status_facts() {
    let text = "unverified status: health=Online";
    let report = json!({
        "pool_name": "other", "pool_uuid": WRONG_UUID, "state": "Active",
        "health": "Online", "text": text,
    }).to_string();
    let malformed = "failed live status response must carry an error, not a report";
    let refused = "live owner busy or unavailable; retry status";
    for (surface, command) in [
        ("pool", LivePoolAdminCommand::PoolStatus),
        ("device", LivePoolAdminCommand::DeviceStatus),
    ] {
        let detail = json!({
            "command": surface, "operation": "status", "kind": "owner_busy", "retryable": true,
        });
        for machine in [true, false] {
            let mode = if machine { LivePoolAdminOutput::MachineJson } else { LivePoolAdminOutput::Human };
            for (response, code, reason) in [
                (LivePoolAdminResponse::command_report_machine_json(1, &report), 2, malformed),
                (LivePoolAdminResponse::command_report_text(1, text), 2, malformed),
                (LivePoolAdminResponse::error_machine_json(1, refused, detail.to_string()), 1, refused),
            ] {
                let root = tempfile::tempdir().unwrap();
                let server = serve_reply(root.path(), "exact", EXACT, command, mode, response);
                let output = run_command(root.path(), &[surface, "status", "exact"], machine);
                server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
                assert_eq!(output.status.code(), Some(code), "{output:?}");
                if machine {
                    assert!(output.stderr.is_empty(), "{output:?}");
                    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
                    assert_eq!(value["ok"], false, "{value}");
                    assert_eq!(value["pool_uuid"], EXACT, "{value}");
                    assert_eq!(value["error"], reason, "{value}");
                    for field in ["text", "state", "health"] {
                        assert!(value.get(field).is_none(), "{value}");
                    }
                    if code == 1 {
                        assert_eq!(value["kind"], "owner_busy", "{value}");
                        assert_eq!(value["retryable"], true, "{value}");
                        if surface == "pool" {
                            assert_eq!(value["status_facts_accepted"], false, "{value}");
                            assert_eq!(value["owner_response"], "refused", "{value}");
                        }
                    }
                } else {
                    assert!(output.stdout.is_empty(), "{output:?}");
                    let error = String::from_utf8_lossy(&output.stderr);
                    assert!(error.contains(reason) && !error.contains(text), "{error}");
                }
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_pool_check_json_preserves_outcome_when_stdout_fails() {
    let findings = |pass| json!({
        "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "scope": "filesystem-dataset", "state_source": "live-owner", "pass": pass,
    });
    let repair = |outcome, completed| json!({
        "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "state_source": "live-owner", "outcome": outcome,
        "pass": completed, "repair_completed": completed,
        "refusal": {"message": "no repair needed"},
        "failure": {"message": "could not reconcile repair"},
    });
    for (operation, request, report, code, outcome) in [
        ("integrity-check", LivePoolAdminCommand::PoolIntegrityCheck, Some(findings(true)), 0, "live integrity check passed"),
        ("integrity-check", LivePoolAdminCommand::PoolIntegrityCheck, Some(findings(false)), 2, "live integrity check reported issues"),
        ("integrity-check", LivePoolAdminCommand::PoolIntegrityCheck, None, 2, "owner declined request"),
        ("repair", LivePoolAdminCommand::PoolRepair, Some(repair("completed", true)), 0, "live repair completed"),
        ("repair", LivePoolAdminCommand::PoolRepair, Some(repair("refused", false)), 2, "live repair refused: no repair needed"),
        ("repair", LivePoolAdminCommand::PoolRepair, Some(repair("incomplete", false)), 2, "live repair incomplete: could not reconcile repair"),
        ("repair", LivePoolAdminCommand::PoolRepair, None, 2, "owner declined request"),
    ] {
        let response = || match &report {
            Some(value) => LivePoolAdminResponse::command_report_machine_json(code, value.to_string()),
            None => LivePoolAdminResponse::error(code, "owner declined request"),
        };
        let args = ["pool", operation, "exact"];
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, request,
            LivePoolAdminOutput::MachineJson, response());
        let output = run_command(root.path(), &args, true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
        if let Some(expected) = &report {
            assert_eq!(&printed, expected);
        } else {
            assert_eq!(printed["error"], outcome, "{printed}");
        }

        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, request,
            LivePoolAdminOutput::MachineJson, response());
        let full = fs::File::options().write(true).open("/dev/full").unwrap();
        let output = inventory_command(root.path(), &args, true)
            .stdout(Stdio::from(full))
            .output().unwrap();
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains(&format!("tidefsctl pool {operation}: failed to write live {operation} JSON to stdout:")), "{stderr}");
        assert!(stderr.contains(outcome), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
    }
}

#[test]
#[ignore = "requires /dev/full, mount namespaces, and an existing /run/tidefs/pools mount target"]
fn live_pool_check_text_preserves_outcome_when_stdout_fails() {
    use LivePoolAdminCommand::{PoolIntegrityCheck, PoolRepair};

    for (operation, request, code, findings) in [
        ("integrity-check", PoolIntegrityCheck, 0, Some("pass: yes\n  scope: named filesystem")),
        ("integrity-check", PoolIntegrityCheck, 2, Some("pass: no\n  issues: unreadable checked content")),
        ("repair", PoolRepair, 0, Some("outcome: completed\n  writeback: completed")),
        ("repair", PoolRepair, 2, Some("outcome: incomplete\n  writeback: started\n  failure: could not reconcile repair")),
        ("repair", PoolRepair, 2, Some("outcome: refused\n  writeback: none\n  refusal: no repair needed")),
        ("integrity-check", PoolIntegrityCheck, 2, None),
        ("repair", PoolRepair, 2, None),
    ] {
        let report = findings.map(|findings| format!("pool {operation}: exact\n  {findings}\n"));
        let run = |fail_stdout| {
            let root = tempfile::tempdir().unwrap();
            let response = match &report {
                Some(text) => LivePoolAdminResponse::command_report_text(code, text.strip_suffix('\n').unwrap()),
                None => LivePoolAdminResponse::error(code, "owner declined request"),
            };
            let owner = serve_reply(root.path(), "exact", EXACT, request, LivePoolAdminOutput::Human, response);
            let mut command = inventory_command(root.path(), &["pool", operation, "exact"], false);
            if fail_stdout {
                command.stdout(Stdio::from(fs::File::options().write(true).open("/dev/full").unwrap()));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            output
        };
        let normal = run(false);
        let failed = run(true);
        let error = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(normal.status.code(), Some(code), "{normal:?}");
        if let Some(report) = report {
            assert!(normal.stderr.is_empty(), "{normal:?}");
            assert_eq!(normal.stdout, report.as_bytes());
            assert_eq!(failed.status.code(), Some(1), "{error}");
            assert!(error.starts_with(&format!("tidefsctl pool {operation}: failed to write live {operation} text to stdout:")), "{error}");
            assert_eq!(error.split_once('\n').unwrap().1, report);
        } else {
            assert!(normal.stdout.is_empty(), "{normal:?}");
            assert_eq!(failed.status.code(), Some(code), "{error}");
            assert!(error.contains("refused request: owner declined request"), "{error}");
            assert_eq!(normal.stderr, failed.stderr);
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_integrity_json_checks_failed_findings_before_printing() {
    let findings = json!({
        "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "scope": "filesystem-dataset", "state_source": "live-owner", "pass": false,
        "verifier": {"issues": [{"reason": "unreadable checked content"}]},
    });
    let mut passing = findings.clone();
    passing["pass"] = json!(true);
    passing["verifier"]["issues"] = json!([]);
    let mut wrong_uuid = findings.clone();
    wrong_uuid["pool_uuid"] = json!(WRONG_UUID);
    let mut wrong_name = findings.clone();
    wrong_name["pool"] = json!("other");
    let mut wrong_scope = findings.clone();
    wrong_scope["scope"] = json!("whole-pool");
    let mut wrong_source = findings.clone();
    wrong_source["state_source"] = json!("offline");
    let identity = "did not confirm the requested Pool name and UUID";
    let scope = "did not confirm a live filesystem check";
    let verdict = "verdict did not match the exit code";
    for (reply, code, error) in [
        (&wrong_uuid, 1, Some(identity)),
        (&wrong_name, 1, Some(identity)),
        (&wrong_scope, 1, Some(scope)),
        (&wrong_source, 1, Some(scope)),
        (&passing, 1, Some(verdict)),
        (&findings, 0, Some(verdict)),
        (&findings, 1, None),
        (&passing, 0, None),
    ] {
        let response = LivePoolAdminResponse::command_report_machine_json(code, reply.to_string());
        let (output, report) = run_integrity_reply(response);
        assert_eq!(output.status.code(), Some(if error.is_some() { 2 } else { code }), "{output:?}");
        if let Some(error) = error {
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"], EXACT, "{report}");
            assert!(report["error"].as_str().unwrap().contains(error), "{report}");
            assert!(report.get("verifier").is_none() && report.get("pass").is_none(), "{report}");
        } else {
            assert_eq!(&report, reply);
        }
    }
    let refused = "live integrity check was refused";
    let response = LivePoolAdminResponse::error_machine_json(1, refused, r#"{"kind":"check_refused"}"#);
    let (output, report) = run_integrity_reply(response);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], refused, "{report}");
    assert_eq!(report["kind"], "check_refused", "{report}");
}

fn run_integrity_reply(response: LivePoolAdminResponse) -> (Output, Value) {
    let root = tempfile::tempdir().unwrap();
    let server = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolIntegrityCheck,
        LivePoolAdminOutput::MachineJson, response);
    let output = run_command(root.path(), &["pool", "integrity-check", "exact"], true);
    server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
    assert!(output.stderr.is_empty(), "{output:?}");
    let report = serde_json::from_slice(&output.stdout).unwrap();
    (output, report)
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_repair_json_requires_exact_pool_and_truthful_completion() {
    let completed = json!({
        "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT,
        "state_source": "live-owner", "outcome": "completed",
        "pass": true, "repair_completed": true, "replacement_receipt_generation": 8,
    });
    let mut wrong_uuid = completed.clone();
    wrong_uuid["pool_uuid"] = json!(WRONG_UUID);
    let mut missing_uuid = completed.clone();
    missing_uuid.as_object_mut().unwrap().remove("pool_uuid");
    let mut refused = completed.clone();
    refused["outcome"] = json!("refused");
    refused["pass"] = json!(false);
    refused["repair_completed"] = json!(false);
    refused["replacement_receipt_generation"] = Value::Null;
    refused["refusal"] = json!({"code": "no-repair-needed"});
    let mut incomplete = refused.clone();
    incomplete["outcome"] = json!("incomplete");
    incomplete["refusal"] = Value::Null;
    incomplete["repair_writeback"] = json!(true);
    incomplete["failure"] = json!({"code": "repair-reconciliation-failed"});
    let mut wrong_name = incomplete.clone();
    wrong_name["pool"] = json!("other");
    let mut contradictory = incomplete.clone();
    contradictory["repair_completed"] = json!(true);
    let identity = "did not confirm the requested Pool name and UUID";
    let verdict = "did not confirm an outcome matching the exit code";
    for (reply, code, error) in [
        (&wrong_uuid, 0, Some(identity)),
        (&missing_uuid, 0, Some(identity)),
        (&wrong_name, 1, Some(identity)),
        (&contradictory, 1, Some(verdict)),
        (&completed, 1, Some(verdict)),
        (&completed, 0, None),
        (&refused, 1, None),
        (&incomplete, 1, None),
    ] {
        let response = LivePoolAdminResponse::command_report_machine_json(code, reply.to_string());
        let (output, report) = run_repair_reply(response);
        assert_eq!(output.status.code(), Some(if error.is_some() { 2 } else { code }), "{output:?}");
        if let Some(error) = error {
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"], EXACT, "{report}");
            assert!(report["error"].as_str().unwrap().contains(error), "{report}");
            assert!(report.get("outcome").is_none() && report.get("repair_completed").is_none(), "{report}");
        } else {
            assert_eq!(&report, reply);
        }
    }
    let (output, report) = run_repair_reply(LivePoolAdminResponse::error(1, "repair refused"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "repair refused", "{report}");
}

fn run_repair_reply(response: LivePoolAdminResponse) -> (Output, Value) {
    let root = tempfile::tempdir().unwrap();
    let server = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolRepair,
        LivePoolAdminOutput::MachineJson, response);
    let output = run_command(root.path(), &["pool", "repair", "exact"], true);
    server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
    assert!(output.stderr.is_empty(), "{output:?}");
    let report = serde_json::from_slice(&output.stdout).unwrap();
    (output, report)
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_pool_destroy_reports_only_an_exact_refusal() {
    let run = |response, machine| {
        let root = tempfile::tempdir().unwrap();
        let mode = if machine { LivePoolAdminOutput::MachineJson } else { LivePoolAdminOutput::Human };
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolDestroy, mode, response);
        let output = run_command(root.path(), &["pool", "destroy", "exact", "--force"], machine);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        output
    };
    let positive = "unverified offline destruction";
    for machine in [true, false] {
        for response in [
            LivePoolAdminResponse::ok_text(positive),
            LivePoolAdminResponse::ok_empty(),
            LivePoolAdminResponse::command_report_text(1, positive),
        ] {
            let output = run(response, machine);
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            let message = if machine {
                let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["ok"], false, "{report}");
                report["error"].as_str().unwrap().to_owned()
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                String::from_utf8(output.stderr).unwrap()
            };
            assert!(message.contains("must report a refusal"), "{message}");
            assert!(!message.contains(positive), "{message}");
        }
    }

    let refusal = json!({
        "ok": false, "code": "live-owner-pool-destroy-refused", "operation": "destroy",
        "pool_name": "exact", "pool_uuid": EXACT, "state": "DestroyRefusedLiveOwner",
        "force_requested": true, "zero_superblock_requested": false,
        "mounted_dataset_refusal": null, "shutdown_requested": false,
        "label_superblock_action": "none", "safe_path": "export then inspect the exact Pool",
    });
    for (field, invalid, reason) in [
        ("pool_name", json!("other"), "requested Pool and operation"),
        ("pool_uuid", json!(WRONG_UUID), "requested Pool and operation"),
        ("operation", json!("export"), "requested Pool and operation"),
        ("force_requested", json!(false), "requested flags"),
        ("zero_superblock_requested", json!(true), "requested flags"),
        ("shutdown_requested", json!(true), "no teardown was started"),
        ("label_superblock_action", json!("zeroed"), "no teardown was started"),
        ("mounted_dataset_refusal", json!(true), "no teardown was started"),
    ] {
        let mut detail = refusal.clone();
        detail[field] = invalid;
        let output = run(LivePoolAdminResponse::error_machine_json(1, "destroy refused", detail.to_string()), true);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(report.get("safe_path").is_none(), "{report}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
    }
    let output = run(LivePoolAdminResponse::error_machine_json(1, "destroy refused", refusal.to_string()), true);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["safe_path"], refusal["safe_path"], "{report}");
    assert_eq!(report["error"], "destroy refused", "{report}");
    assert!(report["mounted_dataset_refusal"].is_null(), "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_status_refuses_a_mismatched_live_reply() {
    check_status_identity("pool", LivePoolAdminCommand::PoolStatus);
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_device_topology_json_preserves_outcome_when_stdout_fails() {
    let old = "/dev/old-test-member";
    let new = "/dev/new-test-member";
    let missing = "aabbccdd00112233aabbccdd00112233";
    let replacement_guid = "22222222222222222222222222222222";
    for (operation, command, subject, operands, fields, outcome) in [
        ("remove", LivePoolAdminCommand::DeviceRemove, "device removal", vec![old], json!({
            "device_path": old, "status": "removed", "remanence_guarantee": false,
        }), format!("member \"{old}\" removed; topology committed")),
        ("replace", LivePoolAdminCommand::DeviceReplace, "device replacement", vec![old, new], json!({
            "old_device_path": old, "new_device_path": new, "status": "completed",
            "old_device_guid": "11111111111111111111111111111111", "new_device_guid": replacement_guid,
            "old_device_detach_allowed": true, "media_privacy_claimed": false,
            "secure_erase_claimed": false, "sanitization_claimed": false, "decommissioning_claimed": false,
        }), format!("member \"{old}\" replaced by \"{new}\"; old member may be detached; topology committed")),
        ("rebuild", LivePoolAdminCommand::DeviceRebuild, "device rebuild", vec![missing, new], json!({
            "missing_device_guid": missing, "new_device_path": new, "new_device_guid": replacement_guid,
            "status": "completed", "recovery_mode": "device-rebuild-only", "namespace_read_only": true,
        }), format!("missing member \"{missing}\" rebuilt onto \"{replacement_guid}\" at \"{new}\"; topology committed")),
    ] {
        let mut completed = fields;
        completed["pool_name"] = json!("exact");
        completed["pool_uuid"] = json!(EXACT);
        completed["operation"] = json!(operation);
        completed["topology_committed"] = json!(true);
        completed["objects_failed"] = json!(0);
        let mut incomplete = completed.clone();
        incomplete["topology_committed"] = json!(false);
        incomplete["objects_failed"] = json!(1);
        incomplete["status"] = json!(if operation == "remove" { "evacuation_incomplete" } else { "incomplete" });
        if operation == "remove" {
            incomplete["target_attached"] = json!(true);
            incomplete["target_allocation_fenced"] = json!(true);
            incomplete["marker_retained"] = json!(true);
        } else if operation == "replace" {
            incomplete["old_device_detach_allowed"] = json!(false);
        }
        let refusal = "owner did not commit the topology change";
        let mut args = vec!["device", operation, "exact"];
        args.extend(operands);
        for (response, expected) in [
            (LivePoolAdminResponse::ok_machine_json(completed.to_string()), outcome.as_str()),
            (LivePoolAdminResponse::error_machine_json(2, refusal, incomplete.to_string()), refusal),
        ] {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, command,
                LivePoolAdminOutput::MachineJson, response);
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), &args, true)
                .stdout(Stdio::from(full)).output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains(&format!("failed to write live {subject} JSON to stdout:")), "{stderr}");
            assert!(stderr.contains(expected), "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires /dev/full, mount namespaces, and an existing /run/tidefs/pools mount target"]
fn live_device_topology_text_preserves_the_owner_confirmation() {
    let old = "/dev/old-test-member";
    let new = "/dev/new-test-member";
    let missing = "aabbccdd00112233aabbccdd00112233";
    for (operation, request, operands, outcome) in [
        ("remove", LivePoolAdminCommand::DeviceRemove, vec![old], "removed member; no secure erase guarantee"),
        ("replace", LivePoolAdminCommand::DeviceReplace, vec![old, new], "replaced member; old-device detach is allowed"),
        ("rebuild", LivePoolAdminCommand::DeviceRebuild, vec![missing, new], "rebuilt missing member; namespace remains read-only"),
    ] {
        let text = format!("device {operation}: {outcome}");
        let mut args = vec!["device", operation, "exact"];
        args.extend(operands);
        let run = |response, fail_stdout| {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request, LivePoolAdminOutput::Human, response);
            let mut command = inventory_command(root.path(), &args, false);
            if fail_stdout {
                command.stdout(Stdio::from(fs::File::options().write(true).open("/dev/full").unwrap()));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            output
        };
        let normal = run(LivePoolAdminResponse::ok_text(&text), false);
        assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
        assert_eq!(normal.stdout, format!("{text}\n").into_bytes());

        let failed = run(LivePoolAdminResponse::ok_text(&text), true);
        let error = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{error}");
        assert!(error.starts_with(&format!("tidefsctl device {operation}: failed to write live {operation} text to stdout:")), "{error}");
        assert_eq!(error.split_once('\n').unwrap().1, format!("{text}\n"));

        let refused = run(LivePoolAdminResponse::error(2, "owner did not commit the topology change"), true);
        let error = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(2), "{error}");
        assert!(error.contains("refused request: owner did not commit the topology change"), "{error}");
        assert!(!error.contains("failed to write") && !error.contains(outcome), "{error}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_device_rebuild_json_checks_member_path_and_recovery_outcome() {
    let missing = "aabbccdd00112233aabbccdd00112233";
    let path = "/dev/rebuild-test-member";
    let completed = json!({
        "pool_name": "exact", "pool_uuid": EXACT, "operation": "rebuild",
        "status": "completed", "missing_device_guid": missing, "new_device_path": path,
        "new_device_guid": "22222222222222222222222222222222", "objects_failed": 0,
        "recovery_mode": "device-rebuild-only", "namespace_read_only": true,
        "topology_committed": true,
    });
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(
            root.path(), "exact", EXACT, LivePoolAdminCommand::DeviceRebuild,
            LivePoolAdminOutput::MachineJson, response,
        );
        let output = run_command(root.path(), &["device", "rebuild", "exact", &missing.to_uppercase(), path], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    for (field, wrong, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("missing_device_guid", completed["new_device_guid"].clone(), "requested missing member and replacement path"),
        ("new_device_path", json!("/dev/other-member"), "requested missing member and replacement path"),
        ("new_device_guid", json!(missing), "outcome matching the exit code"),
        ("recovery_mode", json!("ordinary"), "rebuild-only, read-only namespace"),
        ("namespace_read_only", json!(false), "rebuild-only, read-only namespace"),
        ("topology_committed", json!(false), "outcome matching the exit code"),
    ] {
        let mut reply = completed.clone();
        reply[field] = wrong;
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("topology_committed").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::ok_machine_json(completed.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, completed);

    let mut incomplete = completed.clone();
    incomplete["status"] = json!("incomplete");
    incomplete["topology_committed"] = json!(false);
    incomplete["objects_failed"] = json!(2);
    let (output, report) = run(LivePoolAdminResponse::error_machine_json(1, "rebuild did not finish", incomplete.to_string()));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "rebuild did not finish", "{report}");
    for (field, expected) in incomplete.as_object().unwrap() {
        assert_eq!(&report[field], expected, "{report}");
    }
    for failed in [
        LivePoolAdminResponse::command_report_machine_json(1, completed.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "rebuild did not finish", completed.to_string()),
    ] {
        let (output, report) = run(failed);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("topology_committed").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::error(1, "no recovery owner"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "no recovery owner", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_device_replacement_json_checks_both_paths_and_detach() {
    let old = "/dev/old-test-member";
    let new = "/dev/new-test-member";
    let completed = json!({
        "pool_name": "exact", "pool_uuid": EXACT, "operation": "replace",
        "status": "completed", "old_device_path": old, "new_device_path": new,
        "old_device_guid": "11111111111111111111111111111111",
        "new_device_guid": "22222222222222222222222222222222",
        "topology_committed": true, "old_device_detach_allowed": true, "objects_failed": 0,
        "media_privacy_claimed": false, "secure_erase_claimed": false,
        "sanitization_claimed": false, "decommissioning_claimed": false,
    });
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(
            root.path(), "exact", EXACT, LivePoolAdminCommand::DeviceReplace,
            LivePoolAdminOutput::MachineJson, response,
        );
        let output = run_command(root.path(), &["device", "replace", "exact", old, new], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    for (field, wrong, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("old_device_path", json!(new), "both requested paths and operation"),
        ("new_device_path", json!(old), "both requested paths and operation"),
        ("old_device_detach_allowed", json!(false), "outcome matching the exit code"),
        ("topology_committed", json!(false), "outcome matching the exit code"),
        ("new_device_guid", completed["old_device_guid"].clone(), "outcome matching the exit code"),
        ("secure_erase_claimed", json!(true), "outcome matching the exit code"),
    ] {
        let mut reply = completed.clone();
        reply[field] = wrong;
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("old_device_detach_allowed").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::ok_machine_json(completed.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, completed);

    let mut refused = completed.clone();
    refused["status"] = json!("refused");
    refused["topology_committed"] = json!(false);
    refused["old_device_detach_allowed"] = json!(false);
    let mut incomplete = refused.clone();
    incomplete["status"] = json!("incomplete");
    incomplete["objects_failed"] = json!(1);
    incomplete.as_object_mut().unwrap().remove("secure_erase_claimed");
    for detail in [&refused, &incomplete] {
        let (output, report) = run(LivePoolAdminResponse::error_machine_json(1, "replacement did not finish", detail.to_string()));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(report["error"], "replacement did not finish", "{report}");
        for (field, expected) in detail.as_object().unwrap() {
            assert_eq!(&report[field], expected, "{report}");
        }
    }
    for failed in [
        LivePoolAdminResponse::command_report_machine_json(1, completed.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "replacement did not finish", completed.to_string()),
    ] {
        let (output, report) = run(failed);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("old_device_detach_allowed").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::error(1, "owner is read-only"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "owner is read-only", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_device_removal_json_checks_identity_and_committed_outcome() {
    let path = "/dev/requested-member";
    let completed = json!({
        "pool_name": "exact", "pool_uuid": EXACT, "operation": "remove",
        "device_path": path, "status": "removed", "topology_committed": true,
        "objects_failed": 0, "remanence_guarantee": false,
    });
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(
            root.path(), "exact", EXACT, LivePoolAdminCommand::DeviceRemove,
            LivePoolAdminOutput::MachineJson, response,
        );
        let output = run_command(root.path(), &["device", "remove", "exact", path], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    for (field, wrong, reason) in [
        ("pool_uuid", json!(WRONG_UUID), "requested Pool name and UUID"),
        ("pool_name", json!("other"), "requested Pool name and UUID"),
        ("device_path", json!("/dev/other-member"), "requested member path and operation"),
        ("operation", json!("replace"), "requested member path and operation"),
        ("topology_committed", json!(false), "outcome matching the exit code"),
        ("objects_failed", json!(1), "outcome matching the exit code"),
        ("remanence_guarantee", json!(true), "outcome matching the exit code"),
    ] {
        let mut reply = completed.clone();
        reply[field] = wrong;
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(report["pool_uuid"], EXACT, "{report}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("topology_committed").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::ok_machine_json(completed.to_string()));
    assert!(output.status.success(), "{output:?}");
    assert_eq!(report, completed);

    let incomplete = json!({
        "pool_name": "exact", "pool_uuid": EXACT, "operation": "remove", "device_path": path,
        "status": "evacuation_incomplete", "topology_committed": false, "objects_failed": 1,
        "marker_retained": true, "target_attached": true, "target_allocation_fenced": true,
    });
    let mut wrong_pool = incomplete.clone();
    wrong_pool["pool_uuid"] = json!(WRONG_UUID);
    let mut unfenced = incomplete.clone();
    unfenced["target_allocation_fenced"] = json!(false);
    let message = "evacuation did not complete";
    for fraudulent in [&wrong_pool, &unfenced, &completed] {
        let (output, report) = run(LivePoolAdminResponse::error_machine_json(1, message, fraudulent.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("topology_committed").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::error_machine_json(1, message, incomplete.to_string()));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], message, "{report}");
    for (field, expected) in incomplete.as_object().unwrap() {
        assert_eq!(&report[field], expected, "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::command_report_machine_json(1, completed.to_string()));
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(report.get("topology_committed").is_none(), "{report}");
    let (output, report) = run(LivePoolAdminResponse::error(1, "member is busy"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "member is busy", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_device_state_json_preserves_outcome_when_stdout_fails() {
    const MEMBER: &str = "112233445566778899aabbccddeeff00";
    for (operation, command, state) in [
        ("offline", LivePoolAdminCommand::DeviceOffline, "Offline"),
        ("online", LivePoolAdminCommand::DeviceOnline, "Online"),
        ("online", LivePoolAdminCommand::DeviceOnline, "Degraded"),
    ] {
        let receipt = json!({
            "pool_name": "exact", "pool_uuid": EXACT, "device_guid": MEMBER,
            "operation": operation, "operational_state": state, "status": "completed",
            "topology_generation": 7,
        });
        let refusal = json!({
            "pool_name": "exact", "pool_uuid": EXACT, "device_guid": MEMBER,
            "operation": operation, "status": "refused",
        });
        for (response, outcome) in [
            (LivePoolAdminResponse::ok_machine_json(receipt.to_string()),
                format!("Pool 'exact': member {MEMBER} is {state}; transition completed")),
            (LivePoolAdminResponse::error_machine_json(2, "member transition refused", refusal.to_string()),
                "member transition refused".to_owned()),
        ] {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, command,
                LivePoolAdminOutput::MachineJson, response);
            let full = fs::File::options().write(true).open("/dev/full").unwrap();
            let output = inventory_command(root.path(), &["device", operation, "exact", MEMBER], true)
                .stdout(Stdio::from(full))
                .output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains(&format!("tidefsctl device {operation}: failed to write live device state JSON to stdout:")), "{stderr}");
            assert!(stderr.contains(&outcome), "{stderr}");
            assert!(!stderr.contains("panicked"), "{stderr}");
        }
    }
}

#[test]
#[ignore = "requires /dev/full, mount namespaces, and an existing /run/tidefs/pools mount target"]
fn live_device_state_text_preserves_the_owner_confirmation() {
    const MEMBER: &str = "112233445566778899aabbccddeeff00";
    for (operation, request, state, health) in [
        ("offline", LivePoolAdminCommand::DeviceOffline, "Offline", "Degraded"),
        ("online", LivePoolAdminCommand::DeviceOnline, "Online", "Online"),
        ("online", LivePoolAdminCommand::DeviceOnline, "Degraded", "Degraded"),
    ] {
        let text = format!("device {operation}: member {MEMBER} at durable index 0 is {state} (pool_health={health}, topology_generation=7, verified_receipts=2)");
        let run = |response, fail_stdout| {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(root.path(), "exact", EXACT, request, LivePoolAdminOutput::Human, response);
            let mut command = inventory_command(root.path(), &["device", operation, "exact", MEMBER], false);
            if fail_stdout {
                command.stdout(Stdio::from(fs::File::options().write(true).open("/dev/full").unwrap()));
            }
            let output = command.output().unwrap();
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            output
        };
        let normal = run(LivePoolAdminResponse::ok_text(&text), false);
        assert!(normal.status.success() && normal.stderr.is_empty(), "{normal:?}");
        assert_eq!(normal.stdout, format!("{text}\n").into_bytes());

        let failed = run(LivePoolAdminResponse::ok_text(&text), true);
        let error = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{error}");
        assert!(error.starts_with(&format!("tidefsctl device {operation}: failed to write live {operation} text to stdout:")), "{error}");
        assert_eq!(error.split_once('\n').unwrap().1, format!("{text}\n"));

        let refused = run(LivePoolAdminResponse::error(2, "member transition refused"), true);
        let error = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(2), "{error}");
        assert!(error.contains("refused request: member transition refused"), "{error}");
        assert!(!error.contains("failed to write") && !error.contains("durable index"), "{error}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_device_state_json_requires_the_exact_pool_member_and_transition() {
    const MEMBER: &str = "112233445566778899aabbccddeeff00";
    const OTHER_MEMBER: &str = "ffffffffffffffffffffffffffffffff";
    for (operation, command, state) in [
        ("offline", LivePoolAdminCommand::DeviceOffline, "Offline"),
        ("online", LivePoolAdminCommand::DeviceOnline, "Online"),
    ] {
        let run = |response| {
            let root = tempfile::tempdir().unwrap();
            let owner = serve_reply(
                root.path(), "exact", EXACT, command, LivePoolAdminOutput::MachineJson, response,
            );
            let output = run_command(root.path(), &["device", operation, "exact", &MEMBER.to_uppercase()], true);
            owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            (output, report)
        };
        let exact = json!({
            "pool_name": "exact", "pool_uuid": EXACT, "device_guid": MEMBER,
            "operation": operation, "operational_state": state, "status": "completed",
            "topology_generation": 7,
        });
        for (field, wrong, reason) in [
            ("pool_uuid", WRONG_UUID, "requested Pool name and UUID"),
            ("pool_name", "other", "requested Pool name and UUID"),
            ("device_guid", OTHER_MEMBER, "requested member GUID"),
            ("operation", "status", "requested transition"),
            ("operational_state", "Removed", "requested transition"),
            ("status", "refused", "requested transition"),
        ] {
            let mut receipt = exact.clone();
            receipt[field] = json!(wrong);
            let (output, report) = run(LivePoolAdminResponse::ok_machine_json(receipt.to_string()));
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"], EXACT, "{report}");
            assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
            assert!(report.get("operational_state").is_none(), "{report}");
        }
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(exact.to_string()));
        assert!(output.status.success(), "{output:?}");
        assert_eq!(report, exact);
        if operation == "online" {
            let mut degraded = exact.clone();
            degraded["operational_state"] = json!("Degraded");
            let (output, report) = run(LivePoolAdminResponse::ok_machine_json(degraded.to_string()));
            assert!(output.status.success(), "{output:?}");
            assert_eq!(report, degraded);
        }
        let (output, report) = run(LivePoolAdminResponse::command_report_machine_json(1, exact.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains("must carry an error, not a receipt"), "{report}");
        let refusal = json!({
            "status": "refused", "operation": operation, "device_guid": MEMBER,
            "pool_name": "exact", "pool_uuid": EXACT,
        });
        let error = |detail: &Value| LivePoolAdminResponse::error_machine_json(
            1, "member transition refused", detail.to_string(),
        );
        for (field, wrong, reason) in [
            ("pool_uuid", WRONG_UUID, "requested Pool name and UUID"),
            ("pool_name", "other", "requested Pool name and UUID"),
            ("device_guid", OTHER_MEMBER, "requested member GUID"),
            ("operation", "status", "refusal of the requested operation"),
            ("status", "completed", "refusal of the requested operation"),
        ] {
            let mut detail = refusal.clone();
            detail[field] = json!(wrong);
            let (output, report) = run(error(&detail));
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
            assert!(report.get("device_guid").is_none() && report.get("status").is_none(), "{report}");
        }
        let mut detail = refusal;
        detail["operational_state"] = json!(state);
        detail["topology_generation"] = json!(7);
        detail["error"] = json!("unverified completion message");
        let (output, report) = run(error(&detail));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(report["status"], "refused", "{report}");
        assert_eq!(report["pool_uuid"], EXACT, "{report}");
        assert_eq!(report["operation"], operation, "{report}");
        assert_eq!(report["device_guid"], MEMBER, "{report}");
        assert_eq!(report["error"], "member transition refused", "{report}");
        for field in ["operational_state", "topology_generation"] {
            assert!(report.get(field).is_none(), "{report}");
        }
        let (output, report) = run(LivePoolAdminResponse::error(1, "plain refusal"));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(report["error"], "plain refusal", "{report}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn device_status_refuses_a_mismatched_live_reply() {
    check_status_identity("device", LivePoolAdminCommand::DeviceStatus);
}

fn check_status_identity(surface: &str, command: LivePoolAdminCommand) {
    for json in [true, false] {
        let mode = if json {
            LivePoolAdminOutput::MachineJson
        } else {
            LivePoolAdminOutput::Human
        };
        let text = "pool: exact\n  state: Active\n  physical bytes: total=1 GiB";
        for (name, uuid, matching) in [
            ("other", EXACT, false),
            ("exact", WRONG_UUID, false),
            ("exact", EXACT, true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let response = LivePoolAdminResponse::ok_machine_json(
                json!({"pool_name": name, "pool_uuid": uuid, "state": "Active", "text": text})
                    .to_string(),
            );
            let server = serve_reply(root.path(), "exact", EXACT, command, mode, response);
            let output = run_command(root.path(), &[surface, "status", "exact"], json);
            server
                .join()
                .unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert_eq!(
                output.status.code(),
                Some(if matching { 0 } else { 2 }),
                "{output:?}"
            );
            if json {
                let value: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(value["pool_uuid"], EXACT);
                assert!(output.stderr.is_empty(), "{output:?}");
                if matching {
                    assert_eq!(value["state"], "Active");
                } else {
                    assert_eq!(value["ok"], false);
                    assert!(value.get("state").is_none());
                    assert!(value["error"]
                        .as_str()
                        .unwrap()
                        .contains("did not confirm the requested Pool name and UUID"));
                }
            } else if matching {
                let output = String::from_utf8(output.stdout).unwrap();
                assert!(output.ends_with(&format!("{text}\n")), "{output}");
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("did not confirm the requested Pool name and UUID"),
                    "{output:?}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_import_reuse_preserves_outcome_when_stdout_fails() {
    let active = json!({
        "pool_name": "exact", "pool_uuid": EXACT, "state": "Active", "operation": "import",
        "already_owned": true, "owner_kind": "headless", "pid": 4800, "read_only": false,
        "mountpoint": null,
    });
    let refusal = "existing owner does not match the requested mode";
    for (response, outcome) in [
        (LivePoolAdminResponse::ok_machine_json(active.to_string()),
            "already imported; reused \"headless\" owner (pid 4800), read-write, mountpoint \"not mounted\""),
        (LivePoolAdminResponse::error(2, refusal), refusal),
    ] {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolImport,
            LivePoolAdminOutput::MachineJson, response);
        let full = fs::File::options().write(true).open("/dev/full").unwrap();
        let output = inventory_command(root.path(), &["pool", "import", "exact", "--no-mount"], true)
            .stdout(Stdio::from(full)).output().unwrap();
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write live Pool import JSON to stdout:"), "{stderr}");
        assert!(stderr.contains(&format!("Pool 'exact' ({EXACT}): {outcome}")), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_import_reuse_requires_an_exact_receipt() {
    for json in [true, false] {
        for (name, uuid, operation, reason) in [
            ("other", EXACT, "import", Some("requested Pool name and UUID")),
            ("exact", WRONG_UUID, "import", Some("requested Pool name and UUID")),
            ("exact", EXACT, "status", Some("reuse of an active Pool owner")),
            ("exact", EXACT, "import", None),
        ] {
            let root = tempfile::tempdir().unwrap();
            let response = LivePoolAdminResponse::ok_machine_json(json!({
                "pool_name": name, "pool_uuid": uuid, "state": "Active", "operation": operation,
                "already_owned": true, "owner_kind": "fuse", "pid": 4800, "read_only": false,
                "mountpoint": null, "backing_dir": "/owner/metadata",
            }).to_string());
            let server = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolImport,
                LivePoolAdminOutput::MachineJson, response);
            let output = run_command(root.path(), &["pool", "import", "exact", "--no-mount"], json);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert_eq!(output.status.code(), Some(if reason.is_none() { 0 } else { 2 }), "{output:?}");
            if json {
                assert!(output.stderr.is_empty(), "{output:?}");
                let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(receipt["pool_uuid"], EXACT);
                if let Some(reason) = reason {
                    assert_eq!(receipt["ok"], false, "{receipt}");
                    assert!(receipt.get("already_owned").is_none(), "{receipt}");
                    assert!(receipt["error"].as_str().unwrap().contains(reason), "{receipt}");
                } else {
                    assert_eq!(receipt["already_owned"], true);
                    assert_eq!(receipt["backing_dir"], "/owner/metadata");
                }
            } else if let Some(reason) = reason {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
            } else {
                assert!(output.stderr.is_empty(), "{output:?}");
                assert_eq!(String::from_utf8(output.stdout).unwrap(),
                    "pool already imported: exact\n  owner:      fuse (pid 4800)\n  mountpoint: not mounted\n  import mode: read-write\n");
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_import_failure_cannot_print_a_reuse_receipt() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(256 << 20).unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "create", "exact", "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member)
        .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
        .output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let receipt = json!({
        "pool_name": "exact", "pool_uuid": uuid, "state": "Active", "operation": "import",
        "already_owned": true, "owner_kind": "fuse", "pid": 4800, "read_only": false,
        "mountpoint": null,
    }).to_string();
    let malformed = "failed live Pool import response must carry an error, not a report";
    let refused = "pool is already imported with a writable owner";
    for machine in [true, false] {
        for (response, code, reason) in [
            (LivePoolAdminResponse::command_report_machine_json(1, &receipt), 2, malformed),
            (LivePoolAdminResponse::command_report_text(1, "pool already imported: exact"), 2, malformed),
            (LivePoolAdminResponse::error(1, refused), 1, refused),
        ] {
            let root = tempfile::tempdir().unwrap();
            let server = serve_reply(root.path(), "exact", &uuid, LivePoolAdminCommand::PoolImport,
                LivePoolAdminOutput::MachineJson, response);
            let output = run_command(root.path(), &[
                "pool", "import", "exact", "--read-only", "--no-mount", "--devices", member.to_str().unwrap(),
            ], machine);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert_eq!(output.status.code(), Some(code), "{output:?}");
            if machine {
                assert!(output.stderr.is_empty(), "{output:?}");
                let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["ok"], false, "{report}");
                assert_eq!(report["pool_uuid"], uuid, "{report}");
                assert_eq!(report["error"], reason, "{report}");
                for field in ["already_owned", "state", "pid", "mountpoint"] {
                    assert!(report.get(field).is_none(), "{report}");
                }
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_import_reuse_requires_the_requested_modes() {
    for json in [true, false] {
        for (flag, read_only, mountpoint, error) in [
            ("--read-only", false, None, Some("requested read-only mode")),
            ("--no-mount", false, Some("/owner/mount"), Some("requested no-mount mode")),
            ("--read-only", true, Some("/owner/mount"), None),
            ("--no-mount", false, None, None),
        ] {
            let root = tempfile::tempdir().unwrap();
            let response = LivePoolAdminResponse::ok_machine_json(json!({
                "pool_name": "exact", "pool_uuid": EXACT, "state": "Active", "operation": "import",
                "already_owned": true, "owner_kind": "fuse", "pid": 4800, "read_only": read_only,
                "mountpoint": mountpoint,
            }).to_string());
            let server = serve_reply(
                root.path(), "exact", EXACT, LivePoolAdminCommand::PoolImport,
                LivePoolAdminOutput::MachineJson, response,
            );
            let output = run_command(root.path(), &["pool", "import", "exact", flag], json);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert_eq!(output.status.code(), Some(if error.is_some() { 2 } else { 0 }), "{output:?}");
            if json {
                assert!(output.stderr.is_empty(), "{output:?}");
                let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
                if let Some(error) = error {
                    assert_eq!(receipt["ok"], false, "{receipt}");
                    assert!(receipt.get("already_owned").is_none(), "{receipt}");
                    assert!(receipt["error"].as_str().unwrap().contains(error), "{receipt}");
                } else {
                    assert_eq!(receipt["already_owned"], true);
                    assert_eq!(receipt["read_only"], read_only);
                    assert_eq!(receipt["mountpoint"], json!(mountpoint));
                }
            } else if let Some(error) = error {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains(error), "{output:?}");
            } else {
                assert!(output.stderr.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stdout).starts_with("pool already imported: exact\n"), "{output:?}");
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_import_reuse_requires_the_requested_mountpoint() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    fs::File::create(&member).unwrap().set_len(256 << 20).unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "create", "exact", "--no-mount", "--file-devices", "--json", "--devices"])
        .arg(&member)
        .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
        .output().unwrap();
    assert!(created.status.success(), "{created:?}");
    let created: Value = serde_json::from_slice(&created.stdout).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");

    let mount = work.path().join("mount");
    let other = work.path().join("other");
    fs::create_dir(&mount).unwrap();
    fs::create_dir(&other).unwrap();
    let alias = work.path().join("alias");
    std::os::unix::fs::symlink(&mount, &alias).unwrap();
    let mount = fs::canonicalize(mount).unwrap();
    let reason = "live import receipt did not confirm the requested mountpoint";
    for machine in [true, false] {
        for (reported, matching) in [(Some(other.as_path()), false), (None, false), (Some(mount.as_path()), true)] {
            let root = tempfile::tempdir().unwrap();
            let response = LivePoolAdminResponse::ok_machine_json(json!({
                "pool_name": "exact", "pool_uuid": uuid, "state": "Active", "operation": "import",
                "already_owned": true, "owner_kind": "fuse", "pid": 4800, "read_only": false,
                "mountpoint": reported,
            }).to_string());
            let server = serve_reply(root.path(), "exact", &uuid, LivePoolAdminCommand::PoolImport,
                LivePoolAdminOutput::MachineJson, response);
            let output = run_command(root.path(), &[
                "pool", "import", "exact", "--mountpoint", alias.to_str().unwrap(),
                "--devices", member.to_str().unwrap(),
            ], machine);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert_eq!(output.status.code(), Some(if matching { 0 } else { 2 }), "{output:?}");
            if machine {
                assert!(output.stderr.is_empty(), "{output:?}");
                let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(receipt["pool_uuid"], uuid, "{receipt}");
                if matching {
                    assert_eq!(receipt["already_owned"], true);
                    assert_eq!(receipt["mountpoint"], json!(mount));
                } else {
                    assert_eq!(receipt["ok"], false, "{receipt}");
                    assert!(receipt.get("already_owned").is_none(), "{receipt}");
                    assert_eq!(receipt["error"], reason, "{receipt}");
                }
            } else if matching {
                assert!(output.stderr.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stdout).contains(mount.to_str().unwrap()), "{output:?}");
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_export_failure_cannot_print_a_completion_receipt() {
    let receipt = json!({
        "pool_name": "exact", "pool_uuid": EXACT, "state": "Exported",
        "operation": "export", "shutdown_requested": true, "shutdown_completed": true,
        "owner_kind": "fuse", "pid": 4800, "mountpoint": "/owner/mount",
    }).to_string();
    let malformed = "failed live Pool export response must carry an error, not a report";
    let refused = "pool 'exact' export refused: mount is busy";
    for machine in [true, false] {
        for (response, code, reason) in [
            (LivePoolAdminResponse::command_report_machine_json(1, &receipt), 2, malformed),
            (LivePoolAdminResponse::command_report_text(1, "pool exported: exact"), 2, malformed),
            (LivePoolAdminResponse::error(1, refused), 1, refused),
        ] {
            let root = tempfile::tempdir().unwrap();
            let server = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolExport,
                LivePoolAdminOutput::MachineJson, response);
            let output = run_command(root.path(), &["pool", "export", "exact"], machine);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert_eq!(output.status.code(), Some(code), "{output:?}");
            if machine {
                assert!(output.stderr.is_empty(), "{output:?}");
                let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["ok"], false, "{report}");
                assert_eq!(report["pool_uuid"], EXACT, "{report}");
                assert_eq!(report["error"], reason, "{report}");
                for field in ["state", "shutdown_requested", "shutdown_completed", "pid", "mountpoint"] {
                    assert!(report.get(field).is_none(), "{report}");
                }
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_filesystem_mount_and_unmount_errors_publish_only_typed_diagnostics() {
    for (subcommand, operation, other, command) in [
        ("mount", "mount", "unmount", LivePoolAdminCommand::FilesystemMount),
        ("umount", "unmount", "mount", LivePoolAdminCommand::FilesystemUnmount),
    ] {
        let run = |response| {
            let root = tempfile::tempdir().unwrap();
            let mountpoint = root.path().join("mounted");
            fs::create_dir(&mountpoint).unwrap();
            let mut args = vec!["filesystem", subcommand, "exact/child"];
            if operation == "mount" {
                args.push(mountpoint.to_str().unwrap());
            }
            let server = serve_reply(root.path(), "exact", EXACT, command, LivePoolAdminOutput::MachineJson, response);
            let output = run_command(root.path(), &args, true);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            (output.status.code(), report)
        };
        let mut detail = json!({
            "kind": "owner_busy", "command": "filesystem", "operation": operation, "retryable": true,
            "ok": true, "pool_name": "other", "pool_uuid": WRONG_UUID, "dataset": "other/child",
            "mountpoint": "/owner/mount", "read_only": false, "error": "unverified", "detail": {"state": "Active"},
        });
        let refusal = |detail: &Value| LivePoolAdminResponse::error_machine_json(1, "owner declined request", detail.to_string());
        let (code, report) = run(refusal(&detail));
        assert_eq!(code, Some(1), "{report}");
        assert_eq!(report["pool_name"], "exact", "{report}");
        assert_eq!(report["pool_uuid"], EXACT, "{report}");
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["error"], "owner declined request", "{report}");
        assert_eq!(report["kind"], "owner_busy", "{report}");
        assert_eq!(report["retryable"], true, "{report}");
        assert_eq!(report["operation"], operation, "{report}");
        for field in ["dataset", "mountpoint", "read_only", "detail"] {
            assert!(report.get(field).is_none(), "{report}");
        }
        detail["operation"] = json!(other);
        let (code, report) = run(refusal(&detail));
        assert_eq!(code, Some(2), "{report}");
        assert_eq!(report["operation"], operation, "{report}");
        assert!(report["error"].as_str().unwrap().contains("valid diagnostic"), "{report}");
        let (code, report) = run(LivePoolAdminResponse::error(1, "plain refusal"));
        assert_eq!(code, Some(1), "{report}");
        assert_eq!(report["error"], "plain refusal", "{report}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_pool_import_and_export_errors_publish_only_typed_diagnostics() {
    for (operation, command) in [
        ("import", LivePoolAdminCommand::PoolImport),
        ("export", LivePoolAdminCommand::PoolExport),
    ] {
        let run = |detail: Value| {
            let root = tempfile::tempdir().unwrap();
            let response = LivePoolAdminResponse::error_machine_json(1, "owner declined request", detail.to_string());
            let server = serve_reply(root.path(), "exact", EXACT, command, LivePoolAdminOutput::MachineJson, response);
            let output = run_command(root.path(), &["pool", operation, "exact"], true);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            (output.status.code(), report)
        };
        let (code, report) = run(json!({
            "kind": "owner_busy", "command": "pool", "operation": operation, "retryable": true,
            "pool_name": "other", "pool_uuid": WRONG_UUID, "state": "Exported",
            "already_owned": true, "shutdown_requested": true, "shutdown_completed": true,
            "pid": 4800, "mountpoint": "/owner/mount", "error": "unverified", "detail": {"state": "Active"},
        }));
        assert_eq!(code, Some(1), "{report}");
        for field in ["state", "already_owned", "shutdown_requested", "shutdown_completed", "pid", "mountpoint", "detail"] {
            assert!(report.get(field).is_none(), "unexpected {field}: {report}");
        }
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["pool_name"], "exact", "{report}");
        assert_eq!(report["pool_uuid"], EXACT, "{report}");
        assert_eq!(report["error"], "owner declined request", "{report}");
        assert_eq!(report["kind"], "owner_busy", "{report}");
        assert_eq!(report["retryable"], true, "{report}");

        let (code, report) = run(json!({"kind": "unsupported_command", "command": "pool", "operation": "destroy"}));
        assert_eq!(code, Some(2), "{report}");
        assert_eq!(report["kind"], "malformed", "{report}");
        assert_eq!(report["operation"], operation, "{report}");
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_export_requires_an_exact_completed_receipt() {
    let identity = Some("requested Pool name and UUID");
    let incomplete = Some("completed shutdown and export");
    for json in [true, false] {
        for (name, uuid, operation, requested, completed, reason) in [
            ("other", EXACT, "export", true, true, identity),
            ("exact", WRONG_UUID, "export", true, true, identity),
            ("exact", EXACT, "status", true, true, incomplete),
            ("exact", EXACT, "export", false, true, incomplete),
            ("exact", EXACT, "export", true, false, incomplete),
            ("exact", EXACT, "export", true, true, None),
        ] {
            let root = tempfile::tempdir().unwrap();
            let response = LivePoolAdminResponse::ok_machine_json(json!({
                "pool_name": name, "pool_uuid": uuid, "state": "Exported",
                "operation": operation, "shutdown_requested": requested,
                "shutdown_completed": completed, "owner_kind": "fuse", "pid": 4800,
                "mountpoint": "/owner/mount", "backing_dir": "/owner/metadata",
            }).to_string());
            let server = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolExport,
                LivePoolAdminOutput::MachineJson, response);
            let output = run_command(root.path(), &["pool", "export", "exact"], json);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert_eq!(output.status.code(), Some(if reason.is_none() { 0 } else { 2 }), "{output:?}");
            if json {
                assert!(output.stderr.is_empty(), "{output:?}");
                let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(receipt["pool_uuid"], EXACT);
                if let Some(reason) = reason {
                    assert_eq!(receipt["ok"], false, "{receipt}");
                    assert!(receipt.get("shutdown_completed").is_none(), "{receipt}");
                    assert!(receipt["error"].as_str().unwrap().contains(reason), "{receipt}");
                } else {
                    assert_eq!(receipt["shutdown_completed"], true);
                    assert_eq!(receipt["backing_dir"], "/owner/metadata");
                }
            } else if let Some(reason) = reason {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
            } else {
                assert!(output.stderr.is_empty(), "{output:?}");
                assert_eq!(String::from_utf8(output.stdout).unwrap(),
                    "pool exported: exact\n  owner:      fuse (pid 4800)\n  mountpoint: /owner/mount\n  action:     live owner shutdown and Pool export completed\n");
            }
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_get_json_requires_the_exact_pool_and_property() {
    let property = "perf.write-workers";
    for (uuid, name, selector, reported, valid) in [
        (None, "exact", property, property, false),
        (Some(WRONG_UUID), "exact", property, property, false),
        (Some(EXACT), "other", property, property, false),
        (Some(EXACT), "exact", property, "members.present", false),
        (Some(EXACT), "exact", "all", property, false),
        (Some(EXACT), "exact", property, property, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut reply = json!({
            "pool": "exact", "pool_name": "exact", "name": name, "type": "pool",
            "ok": true, "operation": "get", "property": reported, "value": 2,
        });
        if let Some(uuid) = uuid {
            reply["pool_uuid"] = json!(uuid);
        }
        let server = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolGet,
            LivePoolAdminOutput::MachineJson, LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        let output = run_command(root.path(), &["pool", "get", "exact", selector], true);
        server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert_eq!(output.status.code(), Some(if valid { 0 } else { 2 }), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        if valid {
            assert_eq!(report, reply);
        } else {
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("value").is_none(), "{report}");
        }
    }
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_snapshot_list_requires_valid_rows_and_success() {
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let owner = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::SnapshotList,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["snapshot", "list", "exact"], true);
        owner.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, value)
    };
    let complete = json!({
        "pool_name": "exact", "pool_uuid": EXACT,
        "snapshots": [{"name": "first@saved", "kind": "snapshot", "origin": null, "hold_count": 1,
            "source_transaction_id": 4, "source_generation": 7, "created_at_generation": 8}],
        "volume_snapshots": [{"path": "parent/vol@saved", "source": "parent/vol", "source_kind": "volume",
            "id": "11111111-2222-3333-4444-555555555555", "source_id": "11111111-2222-3333-4444-666666666666",
            "source_generation": 5, "snapshot_generation": 2, "size": 8192, "block_size": 4096}],
    });
    for (column, field, wrong, reason) in [
        ("snapshots", "kind", json!("volume"), "filesystem snapshot row"),
        ("snapshots", "hold_count", json!(-1), "filesystem snapshot row"),
        ("volume_snapshots", "source", json!("sibling/vol"), "volume snapshot row"),
        ("volume_snapshots", "block_size", json!(512), "volume snapshot row"),
        ("volume_snapshots", "id", json!("invalid"), "volume snapshot row"),
    ] {
        let mut reply = complete.clone();
        reply[column][0][field] = wrong;
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("snapshots").is_none() && report.get("volume_snapshots").is_none(), "{report}");
    }
    let mut second_filesystem = complete["snapshots"][0].clone();
    second_filesystem["name"] = json!("second@saved");
    let mut second_volume_snapshot = complete["volume_snapshots"][0].clone();
    second_volume_snapshot["path"] = json!("parent/vol@later");
    let mut same_path = complete["volume_snapshots"][0].clone();
    same_path["id"] = json!("11111111-2222-3333-4444-777777777777");
    for (column, duplicate, reason) in [
        ("snapshots", complete["snapshots"][0].clone(), "duplicate filesystem snapshot name"),
        ("volume_snapshots", second_volume_snapshot.clone(), "duplicate volume snapshot path or ID"),
        ("volume_snapshots", same_path, "duplicate volume snapshot path or ID"),
    ] {
        let mut reply = complete.clone();
        reply[column].as_array_mut().unwrap().push(duplicate);
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(reply.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(report.get("snapshots").is_none() && report.get("volume_snapshots").is_none(), "{report}");
    }
    let mut distinct = complete.clone();
    distinct["snapshots"].as_array_mut().unwrap().push(second_filesystem);
    second_volume_snapshot["id"] = json!("11111111-2222-3333-4444-777777777777");
    distinct["volume_snapshots"].as_array_mut().unwrap().push(second_volume_snapshot);
    let empty = json!({"pool_name": "exact", "pool_uuid": EXACT, "snapshots": [], "volume_snapshots": []});
    for valid in [&complete, &distinct, &empty] {
        let (output, report) = run(LivePoolAdminResponse::ok_machine_json(valid.to_string()));
        assert!(output.status.success(), "{output:?}");
        assert_eq!(&report, valid);
    }
    for response in [
        LivePoolAdminResponse::command_report_machine_json(1, complete.to_string()),
        LivePoolAdminResponse::error_machine_json(1, "list failed", complete.to_string()),
    ] {
        let (output, report) = run(response);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(report.get("snapshots").is_none() && report.get("volume_snapshots").is_none(), "{report}");
    }
    let (output, report) = run(LivePoolAdminResponse::error(1, "inventory unavailable"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "inventory unavailable", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn live_pool_get_only_prints_complete_properties_on_success() {
    let run = |selector, response| {
        let root = tempfile::tempdir().unwrap();
        let server = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolGet,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["pool", "get", "exact", selector], true);
        server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    let property = "compression.bytes_in";
    let single = json!({
        "ok": true, "operation": "get", "type": "pool", "pool": "exact", "name": "exact",
        "pool_name": "exact", "pool_uuid": EXACT, "property": property, "value": null,
    });
    let mut missing = single.clone();
    missing.as_object_mut().unwrap().remove("value");
    let mut all = missing.clone();
    all.as_object_mut().unwrap().remove("property");
    all["items"] = json!([{"property": property, "value": null}, {"property": "perf.write-workers", "value": 2}]);
    let mut incomplete = all.clone();
    incomplete["items"][0].as_object_mut().unwrap().remove("value");
    let mut mixed = all.clone();
    mixed["value"] = json!(2);
    for (selector, reply) in [
        (property, LivePoolAdminResponse::ok_machine_json(missing.to_string())),
        ("all", LivePoolAdminResponse::ok_machine_json(incomplete.to_string())),
        ("all", LivePoolAdminResponse::ok_machine_json(mixed.to_string())),
        (property, LivePoolAdminResponse::command_report_machine_json(1, single.to_string())),
        ("all", LivePoolAdminResponse::error_machine_json(1, "get failed", all.to_string())),
    ] {
        let (output, report) = run(selector, reply);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("value").is_none() && report.get("items").is_none(), "{report}");
    }
    for (selector, value) in [(property, single), ("all", all)] {
        let (output, report) = run(selector, LivePoolAdminResponse::ok_machine_json(value.to_string()));
        assert!(output.status.success(), "{output:?}");
        assert_eq!(report, value);
    }
    let (output, report) = run("unknown", LivePoolAdminResponse::error(1, "unknown property"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(report["error"], "unknown property", "{report}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_scrub_json_requires_a_read_only_scope_and_matching_verdict() {
    let run = |response| {
        let root = tempfile::tempdir().unwrap();
        let server = serve_reply(root.path(), "exact", EXACT, LivePoolAdminCommand::PoolScrub,
            LivePoolAdminOutput::MachineJson, response);
        let output = run_command(root.path(), &["pool", "scrub", "exact"], true);
        server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output, report)
    };
    let failed = json!({
        "pool": "exact", "pool_name": "exact", "pool_uuid": EXACT, "pass": false,
        "scope": "mounted-filesystem-content", "state_source": "live-owner",
        "repair_attempted": false, "repair_writeback": false,
        "findings": [{"outcome": {"kind": "corrupt"}}],
    });
    let scope_error = "did not confirm a read-only mounted-content scan";
    let verdict_error = "verdict did not match the exit status";
    for (field, invalid, exit, reason) in [
        ("scope", json!("whole-pool"), 1, scope_error),
        ("state_source", json!("offline"), 1, scope_error),
        ("repair_attempted", json!(true), 1, scope_error),
        ("repair_writeback", json!(true), 1, scope_error),
        ("pass", json!(true), 1, verdict_error),
        ("pass", json!(false), 0, verdict_error),
    ] {
        let mut report = failed.clone();
        report[field] = invalid;
        let (output, actual) = run(LivePoolAdminResponse::command_report_machine_json(exit, report.to_string()));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(actual.get("findings").is_none(), "{actual}");
        assert!(actual["error"].as_str().unwrap().contains(reason), "{actual}");
    }
    let (output, actual) = run(LivePoolAdminResponse::error_machine_json(1, "scan refused", failed.to_string()));
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(actual.get("findings").is_none(), "{actual}");
    assert!(actual["error"].as_str().unwrap().contains("valid diagnostic"), "{actual}");

    let (output, actual) = run(LivePoolAdminResponse::error(1, "scan refused"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(actual["error"], "scan refused", "{actual}");
}

#[test]
#[ignore = "requires mount namespaces and an existing /run/tidefs/pools mount target"]
fn pool_scrub_json_attributes_clean_and_failed_reports_to_the_exact_pool() {
    for exit in [0, 1] {
        for (name, uuid, legacy, exact) in [
            ("other", EXACT, "exact", false),
            ("exact", WRONG_UUID, "exact", false),
            ("exact", EXACT, "other", false),
            ("exact", EXACT, "exact", true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let report = json!({
                "pool": legacy, "pool_name": name, "pool_uuid": uuid,
                "pass": exit == 0, "scope": "mounted-filesystem-content",
                "state_source": "live-owner", "repair_attempted": false, "repair_writeback": false,
                "findings": if exit == 0 { json!([]) } else { json!([{"outcome": {"kind": "corrupt"}}]) },
            });
            let server = serve_reply(
                root.path(), "exact", EXACT, LivePoolAdminCommand::PoolScrub,
                LivePoolAdminOutput::MachineJson,
                LivePoolAdminResponse::command_report_machine_json(exit, report.to_string()),
            );
            let output = run_command(root.path(), &["pool", "scrub", "exact"], true);
            server.join().unwrap_or_else(|_| panic!("owner fixture failed: {output:?}"));
            assert_eq!(output.status.code(), Some(if exact { exit } else { 2 }), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let result: Value = serde_json::from_slice(&output.stdout).unwrap();
            if exact {
                assert_eq!(result, report);
            } else {
                assert_eq!(result["ok"], false, "{result}");
                assert!(result.get("findings").is_none(), "{result}");
                assert!(result["error"].as_str().unwrap()
                    .contains("did not confirm the requested Pool name and UUID"), "{result}");
            }
        }
    }
}
