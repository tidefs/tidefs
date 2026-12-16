// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn ctl() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    command.env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32));
    command
}

fn success(output: Output) -> Vec<u8> {
    assert!(output.status.success(), "{output:?}");
    output.stdout
}

fn full_stdout() -> Stdio {
    Stdio::from(File::options().write(true).open("/dev/full").unwrap())
}

fn assert_rollback_confirmation_loss(output: Output, pool: &str, outcome: &str) {
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "rollback confirmation stdout failure: {diagnostic}");
    assert!(diagnostic.contains("failed to write rollback confirmation to stdout"), "{diagnostic}");
    assert!(diagnostic.contains(pool) && diagnostic.contains(outcome), "{diagnostic}");
    assert!(!diagnostic.contains("panicked"), "{diagnostic}");
}

fn json(command: &mut Command) -> Value {
    serde_json::from_slice(&success(command.arg("--json").output().unwrap())).unwrap()
}

fn assert_no_member_writes(members: &[PathBuf], run: impl FnOnce()) {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    for member in members {
        inotify::add_watch(&fd, member, WatchFlags::MODIFY).unwrap();
    }
    run();
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    let mut events = inotify::Reader::new(&fd, &mut buffer);
    match events.next() {
        Err(rustix::io::Errno::WOULDBLOCK) => {}
        Ok(_) => panic!("a read-only or refused snapshot operation modified a member"),
        Err(error) => panic!("member write watch: {error}"),
    }
}

#[test]
fn offline_snapshot_setup_failure_does_not_leave_an_import_claim() {
    let work = tempfile::tempdir().unwrap();
    let name = format!(
        "cli-{}-snapshot-setup",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("member.img")];
    File::create(&members[0])
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let created = json(
        ctl()
            .args([
                "pool",
                "create",
                &name,
                "--file-devices",
                "--no-mount",
                "--devices",
            ])
            .args(&members),
    );
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let volume = format!("{name}/vol");
    let snapshot = format!("{volume}@saved");
    let blocked = work.path().join("not-a-directory");
    File::create(&blocked).unwrap();
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").args(&members);
        command
    };
    success(
        offline(&["volume", "create", &volume, "--size", "8MiB"])
            .output()
            .unwrap(),
    );
    assert!(!claim.exists());
    let create = || offline(&["snapshot", "create", &snapshot]);
    let mut stale_claim = false;
    assert_no_member_writes(&members, || {
        let output = create().env("TMPDIR", &blocked).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("cannot create offline pool metadata dir"),
            "{output:?}"
        );
        stale_claim = claim.exists();
    });
    // Retry before asserting so the baseline's ordinary stale claim is cleaned
    // up by the same exported-Pool operation, not by the test unlinking it.
    success(create().output().unwrap());
    assert!(!claim.exists());
    assert!(
        !stale_claim,
        "snapshot metadata setup left a stale import claim"
    );
    let result = json(&mut offline(&[
        "snapshot",
        "get",
        &snapshot,
        "space.capacity",
    ]));
    assert_eq!(result["value"], 8 << 20);
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires a standalone-capable Linux ublk host and writable TideFS runtime directories"]
fn standalone_block_attach_setup_failure_leaves_no_custody() {
    tidefs_block_volume_adapter_daemon::ublk_control_open::check_standalone_export_host()
        .expect("standalone ublk preflight");

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-attach-setup", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let created = json(ctl().args([
        "pool", "create", &pool, "--file-devices", "--no-mount", "--devices",
    ]).args(&members));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let startup = Path::new("/run/tidefs/pools").join(uuid).join("ublk-disk");
    let volume = format!("{pool}/vol");
    success(ctl().args(["volume", "create", &volume, "--size", "8MiB", "--devices"])
        .args(&members).output().unwrap());
    assert!(!claim.exists() && !startup.exists());

    let blocked = work.path().join("not-a-directory");
    File::create(&blocked).unwrap();
    assert_no_member_writes(&members, || {
        let output = ctl().args(["block", "attach", &volume, "--devices"]).args(&members)
            .env("TMPDIR", &blocked).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("tidefsctl block attach: cannot create offline pool metadata dir"), "{diagnostic}");
    });
    assert!(
        !claim.exists() && !startup.exists(),
        "metadata setup left an import claim ({}) or a ublk startup record ({})",
        claim.exists(), startup.exists(),
    );
    let status = json(ctl().args(["pool", "status", &pool, "--devices"]).args(&members));
    assert_eq!(status["state"], "EXPORTED");
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires a standalone-capable Linux ublk host and writable TideFS runtime directories"]
fn standalone_block_attach_missing_volume_retires_pending_record() {
    tidefs_block_volume_adapter_daemon::ublk_control_open::check_standalone_export_host()
        .expect("standalone ublk preflight");

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-attach-missing", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let created = json(ctl().args([
        "pool", "create", &pool, "--file-devices", "--no-mount", "--devices",
    ]).args(&members));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let startup = Path::new("/run/tidefs/pools").join(uuid).join("ublk-disk");
    let volume = format!("{pool}/missing");
    assert!(!claim.exists() && !startup.exists());

    assert_no_member_writes(&members, || {
        let output = ctl().args(["block", "attach", &volume, "--devices"])
            .args(&members).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("tidefsctl block attach: inspect Pool volume 'missing':"), "{diagnostic}");
    });
    assert!(!claim.exists(), "fresh refusal retained its import claim");
    assert!(!startup.exists(), "fresh refusal retained its pending ublk startup record");
    let status = json(ctl().args(["pool", "status", &pool, "--devices"]).args(&members));
    assert_eq!(status["state"], "EXPORTED");
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires real Linux ublk with no other ublk tests or exports and writable TideFS runtime directories"]
fn standalone_block_attach_control_lock_refusal_releases_custody() {
    use rustix::fs::{flock, FlockOperation};

    tidefs_block_volume_adapter_daemon::ublk_control_open::check_standalone_export_host()
        .expect("standalone ublk preflight");
    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-control-lock", work.path().file_name().unwrap().to_string_lossy());
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let created = json(ctl().args([
        "pool", "create", &pool, "--file-devices", "--no-mount", "--devices",
    ]).arg(&member));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let startup = Path::new("/run/tidefs/pools").join(uuid).join("ublk-disk");
    let volume = format!("{pool}/vol");
    success(ctl().args(["volume", "create", &volume, "--size", "8MiB", "--devices"])
        .arg(&member).output().unwrap());
    assert!(!claim.exists() && !startup.exists());

    let control = File::options().read(true).write(true).open("/dev/ublk-control").unwrap();
    flock(&control, FlockOperation::NonBlockingLockExclusive).unwrap();
    let output = Command::new("timeout").args(["--kill-after=5", "30"])
        .arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
        .args(["block", "attach", &volume, "--devices"]).arg(&member)
        .output().unwrap();
    drop(control);
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{diagnostic}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(diagnostic.contains("ublk attach refused:") && diagnostic.contains("ublk slot allocation or numeric detach is in progress"), "{diagnostic}");
    assert!(!claim.exists(), "control-lock refusal retained its import claim");
    assert!(!startup.exists(), "control-lock refusal retained its startup record");
    let status = json(ctl().args(["pool", "status", &pool, "--devices"]).arg(&member));
    assert_eq!(status["state"], "EXPORTED");
}

#[cfg(all(feature = "block-volume", target_env = "gnu"))]
#[test]
#[ignore = "requires real Linux ublk, a C compiler and writable TideFS runtime directories"]
fn standalone_block_attach_late_control_refusal_releases_custody() {
    tidefs_block_volume_adapter_daemon::ublk_control_open::check_standalone_export_host()
        .expect("standalone ublk preflight");

    let work = tempfile::tempdir().unwrap();
    let fault = work.path().join("fail-late-ublk-control-open.so");
    success(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&fault)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fail_late_ublk_control_open.c"))
        .arg("-ldl").output().unwrap());

    let pool = format!("cli-{}-late-control", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let created = json(ctl().args([
        "pool", "create", &pool, "--file-devices", "--no-mount", "--devices",
    ]).args(&members));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let startup = Path::new("/run/tidefs/pools").join(uuid).join("ublk-disk");
    let volume = format!("{pool}/vol");
    success(ctl().args(["volume", "create", &volume, "--size", "8MiB", "--devices"])
        .args(&members).output().unwrap());
    assert!(!claim.exists() && !startup.exists());

    let output = Command::new("timeout").args(["--kill-after=5", "30", "env"])
        .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
        .arg(format!("LD_PRELOAD={}", fault.display()))
        .arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["block", "attach", &volume, "--devices"]).args(&members)
        .output().unwrap();
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{diagnostic}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(diagnostic.contains("injected late ublk control open failure"), "{diagnostic}");
    assert!(diagnostic.contains("ublk attach refused:") && diagnostic.contains("control_open_failed"), "{diagnostic}");
    assert!(!claim.exists(), "pre-allocation refusal retained its import claim");
    assert!(!startup.exists(), "pre-allocation refusal retained its ublk startup record");
    let status = json(ctl().args(["pool", "status", &pool, "--devices"]).args(&members));
    assert_eq!(status["state"], "EXPORTED");
}

#[test]
fn offline_filesystem_hold_setup_failure_does_not_leave_an_import_claim() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-hold-setup", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let created = json(ctl()
        .args(["pool", "create", &pool, "--file-devices", "--no-mount", "--devices"])
        .args(&members));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let open = |policy| LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path(), &members, &pool, PoolRedundancyPolicy::default(), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), policy,
    ).unwrap();
    {
        let mut fs = open(RecoveryPolicy::default());
        fs.create_snapshot("saved").unwrap();
        fs.close_mounted().unwrap();
    }
    assert!(!claim.exists());
    let blocked = work.path().join("not-a-directory");
    File::create(&blocked).unwrap();
    let hold = || {
        let mut command = ctl();
        command.args(["snapshot", "hold", &pool, "saved", "--devices"]).args(&members);
        command
    };
    let mut stale_claim = false;
    assert_no_member_writes(&members, || {
        let output = hold().env("TMPDIR", &blocked).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
        stale_claim = claim.exists();
    });
    // Let the ordinary retry clear even a stale claim before checking the failure.
    success(hold().output().unwrap());
    assert!(!stale_claim, "metadata setup left an import claim");
    assert!(!claim.exists());
    assert_eq!(open(RecoveryPolicy::ReadOnly).hold_info("saved").unwrap().hold_count, 1);
    let scan = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED", "{scan}");
}

#[test]
fn offline_volume_rollback_refuses_voter_bound_volume_before_writes() {
    use tidefs_dataset_lifecycle::{DatasetFlags, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-bound-rollback",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("member.img")];
    File::create(&members[0])
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let created = json(
        ctl()
            .args([
                "pool",
                "create",
                &pool,
                "--file-devices",
                "--no-mount",
                "--devices",
            ])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::replicated(1);
    let journal = [42; 32];
    let original = {
        let mut runtime =
            PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options)
                .unwrap();
        for name in ["bound", "local"] {
            runtime
                .create_volume(
                    name,
                    runtime.next_named_dataset_id().unwrap(),
                    4 << 20,
                    Vec::new(),
                    DatasetFlags::NONE,
                    SyncGuarantee::Local,
                )
                .unwrap();
            runtime
                .create_volume_snapshot(&format!("{name}@saved"))
                .unwrap();
            let mut volume = runtime.open_volume(name).unwrap();
            volume.write_blocks(&runtime, 0, &[0x61; 4096]).unwrap();
            volume.flush(&mut runtime).unwrap();
        }
        let id = runtime.dataset_catalog().lookup("bound").unwrap();
        let reference = *runtime.dataset_root(id).unwrap();
        runtime
            .bind_replicated_volume("bound", *id.as_bytes(), reference.digest, journal)
            .unwrap();
        reference
    };

    let rollback = |name| {
        ctl()
            .args([
                "snapshot",
                "rollback",
                &format!("{pool}/{name}@saved"),
                "--devices",
            ])
            .args(&members)
            .output()
            .unwrap()
    };
    assert_no_member_writes(&members, || {
        let refused = rollback("bound");
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr)
                .contains("replicated volume requires the voter quorum"),
            "{refused:?}"
        );
    });
    success(rollback("local"));
    let runtime =
        PoolRuntime::open_block_devices_read_only(work.path(), &members, &pool, policy, &options)
            .unwrap();
    assert_eq!(runtime.dataset_root(original.dataset_id), Some(&original));
    assert_eq!(
        runtime
            .replicated_volume_journal("bound", *original.dataset_id.as_bytes(), original.digest)
            .unwrap(),
        Some(journal)
    );
    let bound = runtime.open_volume("bound").unwrap();
    let local = runtime.open_volume("local").unwrap();
    assert_eq!(bound.read_blocks(&runtime, 0, 1).unwrap(), [0x61; 4096]);
    assert_eq!(local.read_blocks(&runtime, 0, 1).unwrap(), [0; 4096]);
}

#[test]
#[ignore = "requires /dev/full and writable TideFS runtime directories"]
fn offline_volume_rollback_restores_an_exported_mirror() {
    check_offline_mirror_rollback(None, false);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_volume_snapshot_scrub_rejects_one_damaged_copy_of_retained_payload() {
    use std::os::unix::fs::FileExt;
    use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-vol-scrub",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(32 << 20).unwrap();
    }
    let created = json(
        ctl()
            .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
    let mut runtime =
        PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap();
    runtime
        .create_volume(
            "data",
            DatasetId::from_bytes([13; 16]),
            4 << 20,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .unwrap();
    let mut retained = [0; 4096];
    blake3::Hasher::new()
        .update(b"discardable retained volume scrub fixture")
        .finalize_xof()
        .fill(&mut retained);
    let current = [0x62; 4096];
    let mut data = runtime.open_volume("data").unwrap();
    data.write_blocks(&runtime, 0, &retained).unwrap();
    data.flush(&mut runtime).unwrap();
    let saved = runtime.create_volume_snapshot("data@saved").unwrap();
    let mut data = runtime.open_volume("data").unwrap();
    data.write_blocks(&runtime, 0, &current).unwrap();
    data.flush(&mut runtime).unwrap();
    let later = runtime.create_volume_snapshot("data@later").unwrap();
    drop(data);
    drop(runtime);

    let scrub = |name: &str| {
        let target = format!("{pool}/data@{name}");
        let mut command = ctl();
        command
            .args(["snapshot", "scrub", &target, "--devices"])
            .args(&members)
            .env_remove("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX");
        command
    };
    let verify = |name: &str, generation| {
        let report = json(&mut scrub(name));
        assert_eq!(report["snapshot"], format!("{pool}/data@{name}"));
        assert_eq!(report["scope"], "retained-volume-snapshot");
        assert_eq!(report["pass"], true);
        assert_eq!(report["repair_attempted"], false);
        assert_eq!(report["state_source"], "offline-explicit-devices");
        assert_eq!(report["snapshot_generation"], generation);
        assert_eq!(report["payloads"], 1);
    };
    assert_no_member_writes(&members, || {
        verify("saved", saved.snapshot_generation);
        verify("later", later.snapshot_generation);
    });

    // Both members contain the retained-only bytes. Damage exactly one copy
    // after proving the exported verifier accepted the same root.
    let needle = &retained[1103..1167];
    let locate = |member: &Path| {
        let image = std::fs::read(member).unwrap();
        let mut positions = image
            .windows(needle.len())
            .enumerate()
            .filter_map(|(offset, window)| (window == needle).then_some(offset));
        let first = positions.next().expect("retained payload on member");
        assert!(
            positions.next().is_none(),
            "retained payload must be unique"
        );
        first as u64
    };
    let left = locate(&members[0]);
    locate(&members[1]);
    let damaged = File::options().write(true).open(&members[0]).unwrap();
    damaged.write_all_at(&[needle[0] ^ 0x80], left).unwrap();
    damaged.sync_all().unwrap();
    assert_no_member_writes(&members, || {
        let output = scrub("saved").arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["pass"], false, "{report}");
        assert_eq!(report["scope"], "retained-volume-snapshot", "{report}");
        assert_eq!(report["repair_attempted"], false, "{report}");
        for field in ["snapshot_generation", "volume_generation", "map_nodes", "span_leaves", "payloads"] {
            assert!(report.get(field).is_none(), "{report}");
        }
        assert!(
            !report["scan_error"].as_str().unwrap().is_empty(),
            "{report}"
        );
        verify("later", later.snapshot_generation);
        let closed = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
        assert!(
            closed["devices"]
                .as_array()
                .unwrap()
                .iter()
                .all(|member| member["pool_state"] == "EXPORTED")
        );
    });
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_snapshot_properties_use_the_captured_roots_without_writing_members() {
    use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_filesystem::{
        LocalFileSystem, LocalStorageAllocatorPolicy, RecoveryPolicy, RootAuthenticationKey,
    };
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-snap-props",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(
        ctl()
            .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
    let mut runtime =
        PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap();
    runtime
        .create_volume(
            "data",
            DatasetId::from_bytes([13; 16]),
            4 << 20,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .unwrap();
    runtime.create_volume_snapshot("data@saved").unwrap();
    runtime.resize_volume("data", 8 << 20).unwrap();
    let mut fs = LocalFileSystem::open_mounted_on_pool(
        runtime.into_pool(),
        "root",
        options,
        LocalStorageAllocatorPolicy::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]),
        RecoveryPolicy::default(),
    )
    .unwrap();
    fs.create_file("/payload", 0o600).unwrap();
    fs.create_snapshot("saved").unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    let get = |target: &str, property: &str| {
        let mut command = ctl();
        command
            .args(["snapshot", "get", target, property, "--devices"])
            .args(&members);
        command
    };
    let filesystem = format!("{pool}@saved");
    let volume = format!("{pool}/data@saved");
    let scrub = |target: &str| {
        let mut command = ctl();
        command.args(["snapshot", "scrub", target, "--devices"]).args(&members);
        command
    };
    let refused = |command: &mut Command, diagnostic: &str| {
        let output = command.arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error: Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        assert_eq!(error["ok"], false, "{error}");
        assert!(
            error["error"].as_str().unwrap().contains(diagnostic),
            "{error}"
        );
    };
    assert_no_member_writes(&members, || {
        let verified = json(&mut scrub(&filesystem));
        assert_eq!(verified["scope"], "retained-filesystem-snapshot", "{verified}");
        assert_eq!(verified["pass"], true, "{verified}");
        assert!(verified["source_transaction_id"].is_u64(), "{verified}");
        let failed_scrub = |command: &mut Command, diagnostic: &str| {
            let output = command.arg("--json").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["pass"], false, "{report}");
            assert_eq!(report["repair_attempted"], false, "{report}");
            assert!(report["scan_error"].as_str().unwrap().contains(diagnostic), "{report}");
            assert!(report.get("source_transaction_id").is_none(), "{report}");
            assert!(report.get("source_generation").is_none(), "{report}");
            report
        };
        let wrong_key = failed_scrub(
            scrub(&filesystem).env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "43".repeat(32)),
            "root authentication",
        );
        assert_eq!(wrong_key["scope"], "retained-filesystem-snapshot", "{wrong_key}");
        let missing = failed_scrub(&mut scrub(&format!("{pool}/data@missing")), "not found");
        assert!(missing.get("scope").is_none(), "{missing}");
        let capacity =
            json(get(&volume, "space.capacity").env_remove("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX"));
        let pool_uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        assert_eq!(capacity["pool_name"], pool, "{capacity}");
        assert_eq!(capacity["pool_uuid"], pool_uuid, "{capacity}");
        assert_eq!(capacity["value"], 4 << 20);
        assert_eq!(capacity["readonly"], true);
        assert_eq!(capacity["source"], "committed-snapshot");
        assert_eq!(
            json(&mut get(&filesystem, "snapshot.source_type"))["value"],
            "filesystem"
        );
        let rows = json(&mut get(&filesystem, "all"));
        assert_eq!(rows["pool_name"], pool, "{rows}");
        assert_eq!(rows["pool_uuid"], pool_uuid, "{rows}");
        assert_eq!(rows["name"], "root@saved");
        assert!(
            rows["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["property"] != "space.capacity")
        );
        refused(
            get(&filesystem, "all").env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "43".repeat(32)),
            "root authentication",
        );
        refused(
            &mut get(&format!("{pool}/data@missing"), "all"),
            "not found",
        );
        refused(
            &mut get("other/data@saved", "all"),
            "devices belong to pool",
        );

        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        let guid =
            std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
        let locks = Path::new("/run/tidefs/import");
        tidefs_pool_import::with_exported_pool_inspection(&members, locks, guid, |_| {
            let claim = locks.join(&uuid);
            let record = std::fs::read(&claim).unwrap();
            let output = get(&volume, "all").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("no reachable live owner interface"),
                "{output:?}"
            );
            assert_eq!(std::fs::read(&claim).unwrap(), record);
        })
        .unwrap();
        let reopened = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
        assert!(
            reopened["devices"]
                .as_array()
                .unwrap()
                .iter()
                .all(|member| member["pool_state"] == "EXPORTED")
        );
    });
}

#[test]
#[ignore = "requires /dev/full and writable TideFS runtime directories"]
fn offline_volume_snapshot_lifecycle_checks_the_selected_catalog_before_writes() {
    use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-vol-snap",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(32 << 20).unwrap();
    }
    let created = json(
        ctl()
            .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");
    let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
    let options = StoreOptions::default();
    let open =
        || PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap();
    let mut runtime = open();
    runtime
        .create_volume(
            "data",
            DatasetId::from_bytes([13; 16]),
            4 << 20,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .unwrap();
    let mut data = runtime.open_volume("data").unwrap();
    data.write_blocks(&runtime, 0, &[0x51; 4096]).unwrap();
    data.flush(&mut runtime).unwrap();
    drop(data);
    drop(runtime);

    let command = |op, dataset| {
        let target = format!("{pool}/{dataset}");
        let mut command = ctl();
        command.args(["snapshot", op, &target, "--devices"]).args(&members);
        command
    };
    let captured = command("create", "data@saved").stdout(full_stdout()).output().unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    assert!(!Path::new("/run/tidefs/import").join(uuid).exists());
    let rows = success(command("create", "data@disposable").output().unwrap());
    let rows = String::from_utf8(rows).unwrap();
    assert!(rows.starts_with("volume snapshot 'data@disposable' source='data' kind=volume ") && rows.ends_with(" created\n"), "{rows}");
    let mut runtime = open();
    runtime.create_volume_clone("clone", "data@saved").unwrap();
    drop(runtime);
    let refuse = |output: Output, diagnostic: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(diagnostic),
            "{output:?}"
        );
    };
    assert_no_member_writes(&members, || {
        refuse(command("create", "data@saved").output().unwrap(), "already exists");
        refuse(command("destroy", "data@missing").output().unwrap(), "not found");
        refuse(
            command("destroy", "data@saved").output().unwrap(),
            "retained by published clone",
        );
    });
    let removed = command("destroy", "data@disposable").stdout(full_stdout()).output().unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    assert!(!Path::new("/run/tidefs/import").join(uuid).exists());
    let closed = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    assert!(
        closed["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|member| member["pool_state"] == "EXPORTED")
    );
    let reopened =
        PoolRuntime::open_block_devices_read_only(work.path(), &members, &pool, policy, &options)
            .unwrap();
    let snapshots = reopened.list_volume_snapshots().unwrap();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].path, "data@saved");
    for name in ["data", "clone"] {
        assert_eq!(
            reopened
                .open_volume(name)
                .unwrap()
                .read_blocks(&reopened, 0, 1)
                .unwrap(),
            [0x51; 4096]
        );
    }
    let diagnostic = String::from_utf8_lossy(&captured.stderr);
    assert_eq!(captured.status.code(), Some(1), "creation confirmation stdout failure: {diagnostic}");
    assert!(diagnostic.contains("failed to write creation confirmation to stdout"), "{diagnostic}");
    assert!(diagnostic.contains(&format!("Pool '{pool}' exported after creation of '{pool}/data@saved'")), "{diagnostic}");
    assert!(diagnostic.lines().any(|line| line.contains("volume snapshot 'data@saved' source='data' kind=volume ") && line.ends_with(" created")), "{diagnostic}");
    assert!(!diagnostic.contains("panicked"), "{diagnostic}");

    let diagnostic = String::from_utf8_lossy(&removed.stderr);
    assert_eq!(removed.status.code(), Some(1), "deletion confirmation stdout failure: {diagnostic}");
    assert!(diagnostic.contains("failed to write deletion confirmation to stdout"), "{diagnostic}");
    assert!(diagnostic.contains(&format!("exported after deletion of '{pool}/data@disposable': volume snapshot 'data@disposable'")), "{diagnostic}");
    assert!(diagnostic.lines().any(|line| line.ends_with(" logically destroyed")), "{diagnostic}");
    let reclaim = diagnostic.lines().find(|line| line.starts_with("reclaim authority=pool-delete ")).expect(&diagnostic);
    assert!(reclaim.contains("pending_objects=") && reclaim.contains("pending_plans=") && reclaim.contains("secure_erasure=false"), "{reclaim}");
    assert!(!diagnostic.contains("panicked"), "{diagnostic}");
}

#[test]
#[ignore = "requires /dev/full and writable TideFS runtime directories"]
fn offline_filesystem_rollback_authenticates_the_saved_root_before_writes() {
    use tidefs_local_filesystem::{
        LocalFileSystem, LocalStorageAllocatorPolicy, RecoveryPolicy, RootAuthenticationKey,
    };
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-fs-rollback",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("member.img")];
    File::create(&members[0])
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    assert_eq!(
        json(
            ctl()
                .args([
                    "pool",
                    "create",
                    &pool,
                    "--file-devices",
                    "--no-mount",
                    "--devices"
                ])
                .args(&members)
        )["state"],
        "EXPORTED"
    );
    let policy = PoolRedundancyPolicy::default();
    let options = StoreOptions::default();
    let key = RootAuthenticationKey::from_bytes32([0x42; 32]);
    let filesystem = |runtime: PoolRuntime, recovery| {
        LocalFileSystem::open_mounted_on_pool(
            runtime.into_pool(),
            "root",
            options.clone(),
            LocalStorageAllocatorPolicy::default(),
            key,
            recovery,
        )
        .unwrap()
    };
    let mut fs = filesystem(
        PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap(),
        RecoveryPolicy::default(),
    );
    fs.create_file("/payload", 0o600).unwrap();
    fs.write_file("/payload", 0, &[0x51; 4096]).unwrap();
    fs.sync_all().unwrap();
    fs.create_snapshot("saved").unwrap();
    fs.write_file("/payload", 0, &[0x62; 4096]).unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    let rollback = |name| {
        let target = format!("{pool}@{name}");
        let mut command = ctl();
        command
            .args(["snapshot", "rollback", &target, "--devices"])
            .args(&members);
        command
    };
    assert_no_member_writes(&members, || {
        let missing = rollback("missing").output().unwrap();
        assert_eq!(missing.status.code(), Some(1), "{missing:?}");
        assert!(missing.stdout.is_empty(), "{missing:?}");
        assert!(
            String::from_utf8_lossy(&missing.stderr).contains("no filesystem snapshot"),
            "{missing:?}"
        );
        let wrong_key = rollback("saved")
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "43".repeat(32))
            .output()
            .unwrap();
        assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
        assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
        assert!(
            String::from_utf8_lossy(&wrong_key.stderr).contains("root authentication"),
            "{wrong_key:?}"
        );
    });
    let result = rollback("saved").stdout(full_stdout()).output().unwrap();
    let reopened = filesystem(
        PoolRuntime::open_block_devices_read_only(work.path(), &members, &pool, policy, &options)
            .unwrap(),
        RecoveryPolicy::ReadOnly,
    );
    assert_eq!(reopened.read_file("/payload").unwrap(), [0x51; 4096]);
    let scan = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let member = &scan["devices"][0];
    assert_eq!(member["pool_state"], "EXPORTED", "{scan}");
    let uuid = member["pool_guid"]
        .as_str().unwrap().replace('-', "");
    assert!(!Path::new("/run/tidefs/import").join(uuid).exists());
    assert_rollback_confirmation_loss(result, &pool, "rolled back to snapshot 'saved'");
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_volume_rollback_reuses_a_full_mirrored_append_window() {
    check_offline_mirror_rollback(None, true);
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_rollback_with_a_split_selector_withholds_export() {
    check_faulted_rollback(false);
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_rollback_with_a_failed_inventory_keeps_the_predecessor() {
    check_faulted_rollback(true);
}

fn check_faulted_rollback(fill: bool) {
    let work = tempfile::tempdir().unwrap();
    let fault = compile_selector_fault(work.path());
    check_offline_mirror_rollback(Some(&fault), fill);
}

fn compile_selector_fault(dir: &Path) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/local_operator_lifecycle/rollback_selector_fault.c");
    let fault = dir.join("rollback_selector_fault.so");
    success(
        Command::new("cc")
            .args(["-O2", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC"])
            .arg(&source)
            .arg("-o")
            .arg(&fault)
            .arg("-ldl")
            .output()
            .unwrap(),
    );
    fault
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_snapshot_hold_selector_failure_releases_the_claim_without_export() {
    check_faulted_offline_snapshot_hold(
        "TIDEFS_TEST_ROLLBACK_MEMBER",
        "injected mirrored rollback selector EIO",
        None,
    );
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_snapshot_hold_export_label_failure_releases_the_claim_without_export() {
    check_faulted_offline_snapshot_hold(
        "TIDEFS_TEST_EXPORT_LABEL_MEMBER",
        "injected mirrored export label EIO",
        Some(1),
    );
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_snapshot_prune_reports_commit_when_claim_removal_fails() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-prune-claim", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let created = json(ctl()
        .args(["pool", "create", &pool, "--file-devices", "--no-mount", "--devices"])
        .args(&members));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let open = |policy| LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path(), &members, &pool, PoolRedundancyPolicy::default(), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), policy,
    ).unwrap();
    let kept = {
        let mut fs = open(RecoveryPolicy::default());
        fs.create_file("/payload", 0o600).unwrap();
        fs.write_file("/payload", 0, b"old!").unwrap();
        fs.create_snapshot("old").unwrap();
        fs.replace_file("/payload", b"keep").unwrap();
        let kept = fs.create_snapshot("keep").unwrap();
        fs.replace_file("/payload", b"live").unwrap();
        fs.close_mounted().unwrap();
        kept
    };
    let fault = work.path().join("fail-import-claim.so");
    success(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&fault)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fail_import_claim_unlink.c"))
        .output().unwrap());
    let prune = |keep| {
        let mut command = ctl();
        command.args(["snapshot", "prune", &pool, "--keep-latest", keep, "--devices"]).args(&members);
        command
    };
    let fail_release = |keep| {
        assert!(!claim.exists());
        let failure = prune(keep).env("LD_PRELOAD", &fault).env("TIDEFS_TEST_IMPORT_CLAIM", &claim)
            .output().unwrap();
        assert!(std::fs::symlink_metadata(&claim).unwrap().is_file(), "{failure:?}");
        // The failed test process has exited. Remove only its exact retained claim.
        std::fs::remove_file(&claim).unwrap();
        assert_eq!(failure.status.code(), Some(1), "{failure:?}");
        assert!(failure.stdout.is_empty(), "{failure:?}");
        String::from_utf8(failure.stderr).unwrap()
    };
    let member_state = || {
        let before = blake3::Hasher::new().update_reader(File::open(&members[0]).unwrap()).unwrap().finalize();
        (before, std::fs::metadata(&members[0]).unwrap().modified().unwrap())
    };
    let before = member_state();
    let no_change = String::from_utf8(success(prune("2").output().unwrap())).unwrap();
    assert!(no_change.contains("pruned=0") && no_change.contains("retained=2"), "{no_change}");
    let error = fail_release("2");
    assert!(error.contains("release read-only import claim") && error.contains("Input/output error"), "{error}");
    assert!(error.contains("no snapshots pruned") && error.contains(no_change.trim_end()), "{error}");
    assert!(!error.contains("committed") && !error.contains("reopen to establish"), "{error}");
    assert_eq!(member_state(), before);

    let error = fail_release("1");
    let scan = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let devices = scan["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1, "{scan}");
    assert_eq!(devices[0]["pool_state"], "EXPORTED", "{scan}");
    let mut reopened = open(RecoveryPolicy::ReadOnly);
    assert_eq!(reopened.list_snapshots_checked().unwrap(), vec![kept]);
    assert_eq!(reopened.extract_snapshot_file_from_open_pool("keep", "/payload").unwrap(), b"keep");
    assert_eq!(reopened.read_file("/payload").unwrap(), b"live");
    assert!(error.contains("snapshot change committed: snapshot retention prune evaluated gen "), "{error}");
    assert!(error.contains(" -> published gen ") && error.contains("pruned=1, retained=1"), "{error}");
    assert!(error.lines().any(|line| line == "pruned snapshots: old"), "{error}");
    assert!(error.lines().any(|line| line == "retained snapshots: keep"), "{error}");
    assert!(error.contains("labels verified as Exported"), "{error}");
    assert!(error.contains("release import claim"), "{error}");
    assert!(!error.contains("reopen to establish the durable outcome"), "{error}");
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_snapshot_edits_keep_exact_receipts_when_claim_removal_fails() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-snapshot-receipt", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let command = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").args(&members);
        command
    };
    let created = json(&mut command(&["pool", "create", &pool, "--file-devices", "--no-mount"]));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let fault = work.path().join("fail-import-claim.so");
    success(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&fault)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fail_import_claim_unlink.c"))
        .output().unwrap());
    let fail_release = |op, target| {
        assert!(!claim.exists());
        let output = command(&["snapshot", op, target]).env("LD_PRELOAD", &fault)
            .env("TIDEFS_TEST_IMPORT_CLAIM", &claim).output().unwrap();
        assert!(std::fs::symlink_metadata(&claim).unwrap().is_file(), "{output:?}");
        // The child has exited; remove only its retained test claim.
        std::fs::remove_file(&claim).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let scan = json(&mut command(&["pool", "scan"]));
        assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED", "{scan}");
        String::from_utf8(output.stderr).unwrap()
    };
    let committed = |op, target, expected: &[&str]| {
        let error = fail_release(op, target);
        assert!(error.contains("snapshot change committed:") && error.contains("Pool labels verified as Exported"), "{error}");
        assert!(error.contains("release import claim") && error.contains("inspect the local import claim"), "{error}");
        assert!(!error.contains("reopen to establish the durable outcome"), "{error}");
        for field in expected {
            assert!(error.contains(field), "missing {field:?}: {error}");
        }
    };

    let open = |policy| LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path(), &members, &pool, PoolRedundancyPolicy::default(), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), policy,
    ).unwrap();
    let write = |bytes: &[u8], create| {
        let mut fs = open(RecoveryPolicy::default());
        if create {
            fs.create_file("/payload", 0o600).unwrap();
        }
        fs.replace_file("/payload", bytes).unwrap();
        fs.close_mounted().unwrap();
    };
    let root_snapshot = format!("{pool}@saved");
    write(b"original", true);
    committed("create", &root_snapshot, &["snapshot 'saved' (source tx=", "source gen=", "created gen="]);
    let duplicate = fail_release("create", &root_snapshot);
    assert!(duplicate.contains("already exists") && duplicate.contains("release refused import claim"), "{duplicate}");
    assert!(!duplicate.contains("snapshot change committed"), "{duplicate}");
    write(b"changed", false);
    committed("rollback", &root_snapshot, &["rolled back to snapshot 'saved'", "restored source gen"]);
    assert_eq!(open(RecoveryPolicy::ReadOnly).read_file("/payload").unwrap(), b"original");
    committed("destroy", &root_snapshot, &["filesystem snapshot 'root@saved' destroyed"]);
    assert!(open(RecoveryPolicy::ReadOnly).list_snapshots_checked().unwrap().is_empty());

    let volume = format!("{pool}/data");
    let volume_snapshot = format!("{volume}@saved");
    json(&mut command(&["volume", "create", &volume, "--size", "4MiB"]));
    committed("create", &volume_snapshot, &["volume snapshot 'data@saved' source='data' kind=volume", "snapshot_generation="]);
    json(&mut command(&["volume", "resize", &volume, "--size", "8MiB"]));
    committed("rollback", &volume_snapshot, &["volume snapshot 'data@saved' restored to 'data'", "resize_generation=", "snapshot_generation="]);
    assert_eq!(json(&mut command(&["volume", "get", &volume, "space.capacity"]))["value"], 4 << 20);
    committed("destroy", &volume_snapshot, &["volume snapshot 'data@saved'", "logically destroyed", "reclaim authority=pool-delete"]);
    let output = command(&["snapshot", "list", &pool, "--json"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&success(output)).contains("data@saved"));
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_snapshot_hold_and_release_keep_count_when_claim_removal_fails() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-hold-claim", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let command = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").args(&members);
        command
    };
    let created = json(&mut command(&["pool", "create", &pool, "--file-devices", "--no-mount"]));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let mut root = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path(), &members, &pool, PoolRedundancyPolicy::default(), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    root.close_mounted().unwrap();
    drop(root);
    let child = format!("{pool}/child");
    json(&mut command(&["filesystem", "create", &child]));
    let named = format!("{child}@saved");
    for target in [format!("{pool}@saved"), named.clone()] {
        success(command(&["snapshot", "create", &target]).output().unwrap());
    }
    let fault = work.path().join("fail-import-claim.so");
    success(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&fault)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fail_import_claim_unlink.c"))
        .output().unwrap());
    let inspect = || json(&mut command(&["snapshot", "list", &pool]));
    let before = inspect();
    let root = format!("{pool}/root@saved");
    for (operands, target, entry) in [
        (&[pool.as_str(), "saved"][..], &root, "saved"),
        (&[named.as_str()][..], &named, "child@saved"),
    ] {
        let fail_release = |op| {
            assert!(!claim.exists());
            let mut args = vec!["snapshot", op];
            args.extend_from_slice(operands);
            let output = command(&args).env("LD_PRELOAD", &fault)
                .env("TIDEFS_TEST_IMPORT_CLAIM", &claim).output().unwrap();
            assert!(std::fs::symlink_metadata(&claim).unwrap().is_file(), "{output:?}");
            // The child has exited; remove only its retained test claim.
            std::fs::remove_file(&claim).unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            let scan = json(&mut command(&["pool", "scan"]));
            assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED", "{scan}");
            String::from_utf8(output.stderr).unwrap()
        };
        // Check a repeated hold and releases to both a nonzero and a zero count.
        for (op, action, count) in [("hold", "held", 1), ("hold", "held", 2),
            ("release", "released", 1), ("release", "released", 0)] {
            let error = fail_release(op);
            let mut expected = before.clone();
            let row = expected["snapshots"].as_array_mut().unwrap().iter_mut()
                .find(|row| row["name"] == entry).unwrap();
            row["hold_count"] = Value::from(count);
            assert_eq!(inspect(), expected);
            let receipt = format!("snapshot change committed: '{target}' {action} (holds={count}); Pool labels verified as Exported; release import claim:");
            assert!(error.contains(&receipt), "{error}");
            assert!(error.contains("inspect the local import claim"), "{error}");
        }
        assert_no_member_writes(&members, || {
            let error = fail_release("release");
            assert!(error.contains("no active holds to release") && error.contains("release refused import claim"), "{error}");
            assert!(!error.contains("snapshot change committed"), "{error}");
        });
        assert_eq!(inspect(), before);
        assert!(!claim.exists());
    }
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_bookmarks_keep_exact_receipts_when_claim_removal_fails() {
    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-bookmark-claim", work.path().file_name().unwrap().to_string_lossy());
    let member = work.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let command = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&member);
        command
    };
    let created = json(&mut command(&["pool", "create", &pool, "--file-devices", "--no-mount"]));
    let claim = Path::new("/run/tidefs/import").join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    // A blank, unmounted Pool does not yet have a root filesystem record.
    let mut fs = tidefs_local_filesystem::LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path(), std::slice::from_ref(&member), &pool,
        tidefs_local_object_store::PoolRedundancyPolicy::default(),
        tidefs_local_object_store::StoreOptions::default(),
        tidefs_local_filesystem::RootAuthenticationKey::from_bytes32([0x42; 32]),
        tidefs_local_filesystem::RecoveryPolicy::default(),
    ).unwrap();
    fs.close_mounted().unwrap();
    drop(fs);
    let child = format!("{pool}/child");
    json(&mut command(&["filesystem", "create", &child]));
    for dataset in [&pool, &child] {
        success(command(&["snapshot", "create", &format!("{dataset}@saved")]).output().unwrap());
    }
    let fault = work.path().join("fail-import-claim.so");
    success(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&fault)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fail_import_claim_unlink.c"))
        .output().unwrap());
    let inspect = || json(&mut command(&["snapshot", "list", &pool]));
    let before = inspect();
    let named = format!("{child}@anchor");
    for (operands, entry, origin) in [
        (vec![pool.as_str(), "anchor"], "anchor", "saved"),
        (vec![named.as_str()], "child@anchor", "child@saved"),
    ] {
        let run = |operation, fail_release| {
            let mut args = vec!["snapshot", "bookmark", operation];
            args.extend_from_slice(&operands);
            if operation == "create" {
                args.push("saved");
            }
            let mut cmd = command(&args);
            if fail_release {
                cmd.env("LD_PRELOAD", &fault).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
            }
            cmd.output().unwrap()
        };
        let check_release = |output: Output| {
            assert!(std::fs::symlink_metadata(&claim).unwrap().is_file(), "{output:?}");
            // The child has exited; remove only its retained test claim.
            std::fs::remove_file(&claim).unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            let scan = json(&mut command(&["pool", "scan"]));
            assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED", "{scan}");
            String::from_utf8(output.stderr).unwrap()
        };

        let error = check_release(run("create", true));
        let mut inventory = inspect();
        let rows = inventory["snapshots"].as_array_mut().unwrap();
        let bookmark = rows.remove(rows.iter().position(|row| row["name"] == entry).unwrap());
        assert_eq!(bookmark["kind"], "bookmark", "{bookmark}");
        assert_eq!(bookmark["origin"], origin, "{bookmark}");
        assert_eq!(inventory, before);
        let generations = format!("source tx={}, source gen={}, created gen={}",
            bookmark["source_transaction_id"], bookmark["source_generation"], bookmark["created_at_generation"]);
        assert!(error.contains(&format!("snapshot change committed: bookmark '{entry}' created from 'saved' ({generations}); Pool labels verified as Exported; release import claim:")), "{error}");

        let duplicate = check_release(run("create", true));
        assert!(duplicate.contains("snapshot already exists") && duplicate.contains("release refused import claim"), "{duplicate}");
        assert!(!duplicate.contains("snapshot change committed"), "{duplicate}");

        let error = check_release(run("delete", true));
        assert_eq!(inspect(), before);
        assert!(error.contains(&format!("snapshot change committed: bookmark '{entry}' deleted ({generations}); Pool labels verified as Exported; release import claim:")), "{error}");
        assert!(error.contains("inspect the local import claim"), "{error}");

        let text = String::from_utf8(success(run("create", false))).unwrap();
        assert!(text.starts_with(&format!("bookmark '{entry}' created from 'saved' (source tx=")), "{text}");
        let text = String::from_utf8(success(run("delete", false))).unwrap();
        assert!(text.starts_with(&format!("bookmark '{entry}' deleted (source tx=")), "{text}");
        assert_eq!(inspect(), before);
        assert!(!claim.exists());
    }
}

#[test]
#[ignore = "requires /dev/full and writable TideFS runtime directories"]
fn offline_snapshot_prune_full_stdout_preserves_commit_and_noop() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-prune-stdout", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let created = json(ctl()
        .args(["pool", "create", &pool, "--file-devices", "--no-mount", "--devices"])
        .args(&members));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path(), &members, &pool, PoolRedundancyPolicy::default(), StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
        ).unwrap();
        fs.create_file("/payload", 0o600).unwrap();
        fs.write_file("/payload", 0, b"old!").unwrap();
        fs.create_snapshot("held").unwrap();
        fs.hold_snapshot("held").unwrap();
        fs.create_snapshot("old").unwrap();
        fs.replace_file("/payload", b"keep").unwrap();
        fs.create_snapshot("keep").unwrap();
        fs.close_mounted().unwrap();
    }
    let prune = || {
        let mut command = ctl();
        command.args(["snapshot", "prune", &pool, "--keep-latest", "1", "--devices"])
            .args(&members);
        command
    };
    let full_stdout = |expected| {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let failure = prune().stdout(full).output().unwrap();
        assert_eq!(failure.status.code(), Some(1), "{failure:?}");
        let error = String::from_utf8_lossy(&failure.stderr);
        assert!(error.contains("failed to write report to stdout"), "{error}");
        assert!(error.contains(expected), "{error}");
        assert!(!claim.exists(), "prune retained the import claim: {error}");
        error.into_owned()
    };
    let committed = full_stdout("deletions committed (count=1, generation=");
    let scan = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED", "{scan}");
    let mut noop = String::new();
    assert_no_member_writes(&members, || noop = full_stdout("no snapshots pruned"));
    let report = String::from_utf8(success(prune().output().unwrap())).unwrap();
    let names = |pruned| format!("pruned snapshots: {pruned}\nretained snapshots: held,keep\nskipped held snapshots: held\n");
    assert!(report.ends_with(&names("-")), "{report}");
    assert!(committed.ends_with(&names("old")), "missing committed prune report: {committed}");
    assert!(noop.ends_with(&report), "missing no-op prune report: {noop}");
    assert!(!claim.exists());
}

fn check_faulted_offline_snapshot_hold(fault_env: &str, marker: &str, expected_holds: Option<u32>) {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-hold-fault",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(
        ctl()
            .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");
    let open = |recovery| {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path(),
            &members,
            &pool,
            PoolRedundancyPolicy::Replicated { copies: 2 },
            StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]),
            recovery,
        )
        .unwrap()
    };
    let mut fs = open(RecoveryPolicy::default());
    fs.create_file("/payload", 0o600).unwrap();
    fs.replace_file("/payload", b"retained across hold refusal")
        .unwrap();
    let saved = fs.create_snapshot("saved").unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    let fault = compile_selector_fault(work.path());
    let failure = ctl()
        .args(["snapshot", "hold", &pool, "saved", "--devices"])
        .args(&members)
        .env("LD_PRELOAD", &fault)
        .env(fault_env, &members[1])
        .output()
        .unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    assert!(failure.stdout.is_empty(), "{failure:?}");
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(error.contains(marker), "{error}");
    assert!(
        error.contains("Pool not cleanly exported; reopen"),
        "{error}"
    );
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let probe = std::fs::symlink_metadata(&claim);
    assert!(
        matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "uncertain hold left an import claim after exit: {probe:?}"
    );

    let labels = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let labels = labels["devices"].as_array().unwrap();
    assert_eq!(labels.len(), 2);
    assert!(
        labels.iter().all(|member| member["pool_state"] == "ACTIVE"),
        "{labels:?}"
    );
    let reopened = open(RecoveryPolicy::ReadOnly);
    assert_eq!(reopened.list_snapshots_checked().unwrap(), vec![saved]);
    // A selector failure can leave publication uncertain. The export-label
    // failure is later and must preserve the already committed hold.
    if let Some(expected) = expected_holds {
        assert_eq!(reopened.hold_info("saved").unwrap().hold_count, expected);
    }
    assert_eq!(
        reopened.read_file("/payload").unwrap(),
        b"retained across hold refusal"
    );
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_rename_selector_failure_releases_the_claim_without_export() {
    check_faulted_volume_rename(
        "TIDEFS_TEST_ROLLBACK_MEMBER",
        "injected mirrored rollback selector EIO",
        "Pool not cleanly exported; reopen",
    );
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_dataset_create_export_label_failure_releases_the_claim_after_commit() {
    check_faulted_dataset_create(
        "TIDEFS_TEST_EXPORT_LABEL_MEMBER",
        "injected mirrored export label EIO",
        "dataset creation committed but Pool export failed",
    );
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_dataset_create_selector_failure_releases_the_claim_without_export() {
    check_faulted_dataset_create(
        "TIDEFS_TEST_ROLLBACK_MEMBER",
        "injected mirrored rollback selector EIO",
        "Pool not cleanly exported; reopen",
    );
}

fn check_faulted_dataset_create(fault_env: &str, marker: &str, diagnostic: &str) {
    use tidefs_dataset_lifecycle::DatasetType;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let faults = tempfile::tempdir().unwrap();
    let fault = compile_selector_fault(faults.path());
    for (kind, expected_type) in [
        ("filesystem", DatasetType::Filesystem),
        ("volume", DatasetType::Volume),
    ] {
        let work = tempfile::tempdir().unwrap();
        let pool = format!("cli-{}-create-fault", work.path().file_name().unwrap().to_string_lossy());
        let members = [work.path().join("left.img"), work.path().join("right.img")];
        for member in &members {
            File::create(member).unwrap().set_len(64 << 20).unwrap();
        }
        let created = json(ctl()
            .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"]).args(&members));
        assert_eq!(created["state"], "EXPORTED");
        let mut command = ctl();
        command.args([kind, "create", &format!("{pool}/data"), "--json"]);
        if expected_type == DatasetType::Volume {
            command.args(["--size", "4MiB"]);
        }
        let failure = command.arg("--devices").args(&members)
            .env("LD_PRELOAD", &fault)
            .env(fault_env, &members[1])
            .output().unwrap();
        assert_eq!(failure.status.code(), Some(1), "{failure:?}");
        let report: Value = serde_json::from_slice(&failure.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["command"], format!("{kind} create"), "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(diagnostic), "{report}");
        assert!(String::from_utf8_lossy(&failure.stderr).contains(marker), "{failure:?}");
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        let probe = std::fs::symlink_metadata(Path::new("/run/tidefs/import").join(uuid));
        assert!(matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
            "failed {kind} create left an import claim after exit: {probe:?}");
        let scan = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
        let labels = scan["devices"].as_array().unwrap();
        assert_eq!(labels.len(), 2, "{scan}");
        assert!(labels.iter().all(|member| member["pool_state"] == "ACTIVE"), "{scan}");

        let options = StoreOptions::default();
        let runtime = PoolRuntime::open_block_devices_read_only(
            work.path(), &members, &pool, PoolRedundancyPolicy::Replicated { copies: 2 }, &options,
        ).unwrap();
        let catalog = runtime.dataset_catalog();
        assert_eq!(catalog.dataset_type("data").unwrap(), expected_type);
        let id = catalog.lookup("data").unwrap();
        assert!(!catalog.contains("root"));
        if fault_env == "TIDEFS_TEST_EXPORT_LABEL_MEMBER" {
            assert!(error.contains(&format!("{kind} '{pool}/data' ({id})")), "{report}");
            if expected_type == DatasetType::Volume {
                assert!(error.contains("size_bytes=4194304 block_size_bytes=4096"), "{report}");
            } else {
                assert!(!error.contains("size_bytes="), "{report}");
            }
        } else {
            assert!(!error.contains("dataset creation committed"), "{report}");
        }
        if expected_type == DatasetType::Volume {
            let volume = runtime.open_volume("data").unwrap();
            assert_eq!(volume.geometry().capacity_bytes, 4 << 20);
            assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), [0; 4096]);
        } else {
            let filesystem = LocalFileSystem::open_mounted_on_pool(
                runtime.into_pool(), "data", options, Default::default(),
                RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::ReadOnly,
            ).unwrap();
            assert_eq!(filesystem.mounted_dataset_id(), *id.as_bytes());
        }
    }
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_filesystem_destroy_selector_failure_preserves_the_predecessor() {
    check_faulted_filesystem_destroy(false);
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_filesystem_destroy_confirms_deletion_when_export_fails() {
    check_faulted_filesystem_destroy(true);
}

fn check_faulted_filesystem_destroy(fail_export: bool) {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let name = format!(
        "cli-{}-fs-destroy",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(
        ctl()
            .args(["pool", "create", &name, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");
    let target = format!("{name}/victim");
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::replicated(2);
    let key = RootAuthenticationKey::from_bytes32([0x42; 32]);
    let open = || {
        PoolRuntime::open_block_devices_read_only(work.path(), &members, &name, policy, &options)
            .unwrap()
    };
    for (dataset, payload) in [
        ("victim", b"victim data".as_slice()),
        ("sibling", b"sibling data".as_slice()),
    ] {
        json(
            ctl()
                .args([
                    "filesystem",
                    "create",
                    &format!("{name}/{dataset}"),
                    "--devices",
                ])
                .args(&members),
        );
        let writer =
            PoolRuntime::open_block_devices(work.path(), &members, &name, policy, &options)
                .unwrap();
        let mut fs = LocalFileSystem::open_mounted_on_pool(
            writer.into_pool(),
            dataset,
            options.clone(),
            Default::default(),
            key,
            RecoveryPolicy::default(),
        )
        .unwrap();
        fs.create_file("/payload", 0o644).unwrap();
        fs.write_file("/payload", 0, payload).unwrap();
        fs.sync_all().unwrap();
        fs.close_mounted().unwrap();
    }
    let (victim, victim_root, sibling, sibling_root) = {
        let opened = open();
        let victim = opened.dataset_catalog().lookup("victim").unwrap();
        let sibling = opened.dataset_catalog().lookup("sibling").unwrap();
        (
            victim,
            *opened.dataset_root(victim).unwrap(),
            sibling,
            *opened.dataset_root(sibling).unwrap(),
        )
    };

    let fault = compile_selector_fault(work.path());
    let mut destroy = ctl();
    destroy
        .args(["filesystem", "destroy", &target, "--json", "--devices"])
        .args(&members)
        .env("LD_PRELOAD", fault);
    let (marker, diagnostic) = if fail_export {
        destroy.env("TIDEFS_TEST_EXPORT_LABEL_MEMBER", &members[1]);
        (
            "injected mirrored export label EIO",
            format!("filesystem '{target}' ({victim}) logically destroyed but Pool export failed"),
        )
    } else {
        destroy.env("TIDEFS_TEST_ROLLBACK_MEMBER", &members[0]);
        (
            "injected mirrored rollback selector EIO",
            "Pool not cleanly exported; reopen".to_owned(),
        )
    };
    let failure = destroy.output().unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    assert!(
        String::from_utf8_lossy(&failure.stderr).contains(marker),
        "{failure:?}"
    );
    let report: Value = serde_json::from_slice(&failure.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["command"], "filesystem destroy", "{report}");
    assert!(report.get("destroyed_entries").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(&diagnostic), "{report}");
    if !fail_export {
        assert!(!error.contains(&victim.to_string()), "{report}");
        assert!(!error.contains("logically destroyed"), "{report}");
    }
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let probe = std::fs::symlink_metadata(Path::new("/run/tidefs/import").join(uuid));
    assert!(
        matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "{probe:?}"
    );

    let scan = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let labels = scan["devices"].as_array().unwrap();
    assert_eq!(labels.len(), 2);
    assert!(
        labels.iter().all(|member| member["pool_state"] == "ACTIVE"),
        "{scan}"
    );
    let reopened = open();
    if fail_export {
        assert!(!reopened.dataset_catalog().contains("victim"));
        assert!(reopened.dataset_root(victim).is_none());
    } else {
        assert_eq!(reopened.dataset_catalog().lookup("victim").unwrap(), victim);
        assert_eq!(reopened.dataset_root(victim), Some(&victim_root));
    }
    assert_eq!(
        reopened.dataset_catalog().lookup("sibling").unwrap(),
        sibling
    );
    assert_eq!(reopened.dataset_root(sibling), Some(&sibling_root));
    let sibling_fs = LocalFileSystem::open_mounted_on_pool(
        reopened.into_pool(),
        "sibling",
        options,
        Default::default(),
        key,
        RecoveryPolicy::ReadOnly,
    )
    .unwrap();
    assert_eq!(sibling_fs.read_file("/payload").unwrap(), b"sibling data");
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_destroy_confirms_identity_and_reclaim_when_export_fails() {
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let name = format!("cli-{}-vol-destroy", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(ctl()
        .args(["pool", "create", &name, "--file-devices", "--no-mount"])
        .args(["--redundancy", "replicated=2", "--devices"]).args(&members));
    let target = format!("{name}/victim");
    for path in [&target, &format!("{name}/sibling")] {
        json(ctl().args(["volume", "create", path, "--size", "1MiB", "--devices"]).args(&members));
    }
    let open = || PoolRuntime::open_block_devices_read_only(
        work.path(), &members, &name, PoolRedundancyPolicy::replicated(2), &StoreOptions::default(),
    ).unwrap();
    let (victim, sibling, sibling_root) = {
        let opened = open();
        let victim = opened.dataset_catalog().lookup("victim").unwrap();
        let sibling = opened.dataset_catalog().lookup("sibling").unwrap();
        (victim, sibling, *opened.dataset_root(sibling).unwrap())
    };

    let failure = ctl().args(["volume", "destroy", &target, "--devices"]).args(&members)
        .env("LD_PRELOAD", compile_selector_fault(work.path()))
        .env("TIDEFS_TEST_EXPORT_LABEL_MEMBER", &members[1]).output().unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    assert!(failure.stdout.is_empty(), "{failure:?}");
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(error.contains("injected mirrored export label EIO"), "{error}");
    assert!(error.contains(&format!("volume '{target}' ({victim}) logically destroyed")), "{error}");
    assert!(error.contains("reclaim authority=pool-delete") && error.contains("secure_erasure=false"), "{error}");
    assert!(error.contains("but Pool export failed"), "{error}");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    assert!(!Path::new("/run/tidefs/import").join(uuid).exists());
    let reopened = open();
    assert!(!reopened.dataset_catalog().contains("victim"));
    assert!(reopened.dataset_root(victim).is_none());
    assert_eq!(reopened.dataset_catalog().lookup("sibling").unwrap(), sibling);
    assert_eq!(reopened.dataset_root(sibling), Some(&sibling_root));
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_filesystem_set_export_label_failure_releases_the_claim_after_commit() {
    use tidefs_dataset_properties::{PropertyKey, PropertyValue};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-fs-set-export", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(ctl()
        .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
        .args(["--redundancy", "replicated=2", "--devices"]).args(&members));
    assert_eq!(created["state"], "EXPORTED");
    let target = format!("{pool}/data");
    for name in [&target, &format!("{pool}/sibling")] {
        json(ctl().args(["filesystem", "create", name, "--devices"]).args(&members));
    }
    let open = || PoolRuntime::open_block_devices_read_only(
        work.path(), &members, &pool, PoolRedundancyPolicy::Replicated { copies: 2 },
        &StoreOptions::default(),
    ).unwrap();
    let key = PropertyKey::new("access.atime");
    let (id, sibling, sibling_root) = {
        let runtime = open();
        let catalog = runtime.dataset_catalog();
        let id = catalog.lookup("data").unwrap();
        let sibling = catalog.lookup("sibling").unwrap();
        assert_eq!(catalog.get_properties("data").unwrap().get_local(&key), None);
        (id, sibling, *runtime.dataset_root(sibling).unwrap())
    };

    let fault = compile_selector_fault(work.path());
    let failure = ctl()
        .args(["filesystem", "set", &target, "access.atime=off", "--json", "--devices"])
        .args(&members)
        .env("LD_PRELOAD", &fault)
        .env("TIDEFS_TEST_EXPORT_LABEL_MEMBER", &members[1])
        .output().unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    let report: Value = serde_json::from_slice(&failure.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["command"], "filesystem set", "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(&format!(
        "filesystem '{target}' ({id}): access.atime=off; filesystem set committed but Pool export failed",
    )), "{report}");
    assert!(String::from_utf8_lossy(&failure.stderr).contains("injected mirrored export label EIO"), "{failure:?}");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let probe = std::fs::symlink_metadata(Path::new("/run/tidefs/import").join(uuid));
    assert!(matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "failed filesystem set left an import claim after exit: {probe:?}");

    let labels = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let devices = labels["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2, "{labels}");
    assert!(devices.iter().all(|member| member["pool_state"] == "ACTIVE"), "{labels}");
    let reopened = open();
    let catalog = reopened.dataset_catalog();
    assert_eq!(catalog.lookup("data").unwrap(), id);
    assert_eq!(catalog.get_properties("data").unwrap().get_local(&key), Some(&PropertyValue::Bool(false)));
    assert_eq!(catalog.lookup("sibling").unwrap(), sibling);
    assert_eq!(reopened.dataset_root(sibling), Some(&sibling_root));
    assert_eq!(catalog.get_properties("sibling").unwrap().get_local(&key), None);
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_rename_export_label_failure_releases_the_claim_after_commit() {
    check_faulted_volume_rename(
        "TIDEFS_TEST_EXPORT_LABEL_MEMBER",
        "injected mirrored export label EIO",
        "rename committed but Pool export failed",
    );
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_volume_resize_preserves_the_receipt_on_stdout_failure() {
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = "offline-resize-receipt";
    let members = [work.path().join("member.img")];
    File::create_new(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let created = json(ctl()
        .args(["pool", "create", pool, "--file-devices", "--no-mount", "--devices"])
        .args(&members));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let target = format!("{pool}/data");
    json(ctl().args(["volume", "create", &target, "--size", "4MiB", "--devices"]).args(&members));
    let resize = |size| {
        let mut command = ctl();
        command.args(["volume", "resize", &target, "--size", size, "--units", "raw", "--devices"])
            .args(&members);
        command
    };
    let control = json(&mut resize("8MiB"));
    assert_eq!(control["size"], 8 << 20, "{control}");
    assert!(control["generation"].as_u64().unwrap() > 0);
    let policy = PoolRedundancyPolicy::default();
    let options = StoreOptions::default();
    let mut generation = control["generation"].as_u64().unwrap();
    let mut resize_generation = control["resize_generation"].as_u64().unwrap();
    for (size, capacity, machine) in [("12MiB", 12 << 20, true), ("16MiB", 16 << 20, false)] {
        generation += 1;
        resize_generation += 1;
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = resize(size).args(machine.then_some("--json")).stdout(full).output().unwrap();
        assert!(!claim.exists(), "{}", claim.display());
        let status = json(ctl().args(["pool", "status", pool, "--devices"]).args(&members));
        assert_eq!(status["state"], "EXPORTED", "{status}");
        let runtime = PoolRuntime::open_block_devices_read_only(work.path(), &members, pool, policy, &options).unwrap();
        assert_eq!(runtime.open_volume("data").unwrap().geometry().capacity_bytes, capacity);
        drop(runtime);

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(&format!("volume 'data' resized in pool '{pool}'")), "{stderr}");
        assert!(stderr.contains(&format!("size={capacity}  block_size=4096  generation={generation}  resize_generation={resize_generation}")), "{stderr}");
        assert!(stderr.contains("failed to write stdout:") && !stderr.contains("panicked"), "{stderr}");

        assert_no_member_writes(&members, || {
            let retry = resize(size).arg("--json").output().unwrap();
            assert_eq!(retry.status.code(), Some(1), "{retry:?}");
            assert!(retry.stderr.is_empty(), "{retry:?}");
            let report: Value = serde_json::from_slice(&retry.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            let reason = report["error"].as_str().unwrap();
            assert!(reason.contains("already matches committed capacity"), "{report}");
            let full = File::options().write(true).open("/dev/full").unwrap();
            let retry = resize(size).arg("--json").stdout(full).output().unwrap();
            let stderr = String::from_utf8_lossy(&retry.stderr);
            assert_eq!(retry.status.code(), Some(1), "{stderr}");
            assert!(stderr.contains(&format!("tidefsctl volume resize: {reason}")), "{stderr}");
            assert!(stderr.contains("failed to write stdout:") && !stderr.contains("panicked"), "{stderr}");
            assert!(!stderr.contains("resized in pool"), "{stderr}");
            assert!(!claim.exists(), "{}", claim.display());
        });
    }
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_resize_export_label_failure_releases_the_claim_after_commit() {
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-resize-export", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(ctl()
        .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
        .args(["--redundancy", "replicated=2", "--devices"]).args(&members));
    assert_eq!(created["state"], "EXPORTED");
    let target = format!("{pool}/data");
    json(ctl().args(["volume", "create", &target, "--size", "4MiB", "--devices"]).args(&members));
    let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
    let options = StoreOptions::default();
    let witness = [0x51; 4096];
    let id = {
        let mut runtime = PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap();
        let mut data = runtime.open_volume("data").unwrap();
        data.write_blocks(&runtime, 0, &witness).unwrap();
        data.flush(&mut runtime).unwrap();
        runtime.dataset_catalog().lookup("data").unwrap()
    };

    let fault = compile_selector_fault(work.path());
    let failure = ctl()
        .args(["volume", "resize", &target, "--size", "8MiB", "--json", "--devices"])
        .args(&members)
        .env("LD_PRELOAD", &fault)
        .env("TIDEFS_TEST_EXPORT_LABEL_MEMBER", &members[1])
        .output().unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    let report: Value = serde_json::from_slice(&failure.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["command"], "volume resize", "{report}");
    let diagnostic = report["error"].as_str().unwrap();
    assert!(diagnostic.contains("resize committed but Pool export failed"), "{report}");
    assert!(String::from_utf8_lossy(&failure.stderr).contains("injected mirrored export label EIO"), "{failure:?}");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let probe = std::fs::symlink_metadata(Path::new("/run/tidefs/import").join(uuid));
    assert!(matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "failed resize left an import claim after exit: {probe:?}");
    let labels = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let devices = labels["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2, "{labels}");
    assert!(devices.iter().all(|member| member["pool_state"] == "ACTIVE"), "{labels}");

    let reopened = PoolRuntime::open_block_devices_read_only(work.path(), &members, &pool, policy, &options).unwrap();
    assert_eq!(reopened.dataset_catalog().lookup("data").unwrap(), id);
    let volume = reopened.open_volume("data").unwrap();
    assert_eq!(volume.geometry().capacity_bytes, 8 << 20);
    let generation = reopened.dataset_root(id).unwrap().semantic_generation;
    assert!(diagnostic.contains(&format!(
        "volume '{target}' ({id}): size_bytes={} block_size_bytes={} generation={generation} resize_generation=2",
        volume.geometry().capacity_bytes, volume.geometry().block_size_bytes,
    )), "{report}");
    assert_eq!(volume.read_blocks(&reopened, 0, 1).unwrap(), witness);
    assert_eq!(volume.read_blocks(&reopened, 1024, 1).unwrap(), [0; 4096]);
}

fn check_faulted_volume_rename(fault_env: &str, marker: &str, diagnostic: &str) {
    use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-rename-recovery", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(ctl()
        .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
        .args(["--redundancy", "replicated=2", "--devices"]).args(&members));
    assert_eq!(created["state"], "EXPORTED");
    let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
    let options = StoreOptions::default();
    let id = DatasetId::from_bytes([13; 16]);
    let mut runtime = PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap();
    runtime.create_volume("data", id, 4 << 20, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
    let mut data = runtime.open_volume("data").unwrap();
    data.write_blocks(&runtime, 0, &[0x51; 4096]).unwrap();
    data.flush(&mut runtime).unwrap();
    let retained = runtime.create_volume_snapshot("data@saved").unwrap();
    drop(data);
    drop(runtime);

    let fault = compile_selector_fault(work.path());
    let failure = ctl()
        .args(["volume", "rename", &format!("{pool}/data"), &format!("{pool}/renamed"), "--devices"])
        .args(&members)
        .env("LD_PRELOAD", &fault)
        .env(fault_env, &members[1])
        .output().unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    assert!(failure.stdout.is_empty(), "{failure:?}");
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(error.contains(marker), "{error}");
    assert!(error.contains(diagnostic), "{error}");
    let confirmed = format!("volume '{pool}/data' ({id}) to '{pool}/renamed': rename committed");
    if fault_env == "TIDEFS_TEST_EXPORT_LABEL_MEMBER" {
        assert!(error.contains(&confirmed), "{error}");
    } else {
        assert!(!error.contains("rename committed"), "{error}");
    }
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let probe = std::fs::symlink_metadata(Path::new("/run/tidefs/import").join(uuid));
    assert!(matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "failed rename command left an import claim after exit: {probe:?}");

    let labels = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let devices = labels["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2, "{labels}");
    assert!(devices.iter().all(|member| member["pool_state"] == "ACTIVE"), "{labels}");
    let reopened = PoolRuntime::open_block_devices_read_only(work.path(), &members, &pool, policy, &options).unwrap();
    // Both injected faults recover the successor, not the old name.
    assert!(!reopened.dataset_catalog().contains("data"));
    assert_eq!(reopened.dataset_catalog().lookup("renamed").unwrap(), id);
    let mut renamed = retained;
    renamed.path = "renamed@saved".into();
    renamed.source_path = "renamed".into();
    assert_eq!(reopened.list_volume_snapshots().unwrap(), vec![renamed]);
    assert_eq!(reopened.open_volume("renamed").unwrap().read_blocks(&reopened, 0, 1).unwrap(), [0x51; 4096]);
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_set_export_label_failure_releases_the_claim_after_commit() {
    use tidefs_dataset_properties::{PropertyValue, access_readonly_property_key};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-set-export", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(ctl()
        .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
        .args(["--redundancy", "replicated=2", "--devices"]).args(&members));
    assert_eq!(created["state"], "EXPORTED");
    let name = format!("{pool}/data");
    json(ctl().args(["volume", "create", &name, "--size", "4MiB", "--devices"]).args(&members));
    let key = access_readonly_property_key();
    let reopen = || PoolRuntime::open_block_devices_read_only(
        work.path(), &members, &pool, PoolRedundancyPolicy::Replicated { copies: 2 },
        &StoreOptions::default(),
    ).unwrap();
    let before = reopen();
    let id = before.dataset_catalog().lookup("data").unwrap();
    assert_eq!(before.dataset_catalog().get_properties("data").unwrap().get_local(&key), None);
    drop(before);

    let fault = compile_selector_fault(work.path());
    let failure = ctl()
        .args(["volume", "set", &name, "access.readonly=on", "--devices"])
        .args(&members)
        .arg("--json")
        .env("LD_PRELOAD", &fault)
        .env("TIDEFS_TEST_EXPORT_LABEL_MEMBER", &members[1])
        .output().unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    assert!(String::from_utf8_lossy(&failure.stderr).contains("injected mirrored export label EIO"), "{failure:?}");
    let report: Value = serde_json::from_slice(&failure.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["command"], "volume set", "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(&format!(
        "volume '{name}' ({id}): access.readonly=on; property committed but Pool export failed",
    )), "{report}");

    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let probe = std::fs::symlink_metadata(Path::new("/run/tidefs/import").join(uuid));
    assert!(matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "failed volume property export left an import claim after exit: {probe:?}");
    let labels = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let devices = labels["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2, "{labels}");
    assert!(devices.iter().all(|member| member["pool_state"] == "ACTIVE"), "{labels}");
    let reopened = reopen();
    assert_eq!(reopened.dataset_catalog().lookup("data").unwrap(), id);
    assert_eq!(reopened.dataset_catalog().get_properties("data").unwrap().get_local(&key),
        Some(&PropertyValue::Bool(true)));
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_clone_edits_keep_receipts_when_claim_removal_fails() {
    use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!("cli-{}-clone-claim", work.path().file_name().unwrap().to_string_lossy());
    let members = [work.path().join("member.img")];
    File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
    let command = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").args(&members);
        command
    };
    let created = json(&mut command(&["pool", "create", &pool, "--file-devices", "--no-mount"]));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let policy = PoolRedundancyPolicy::default();
    let options = StoreOptions::default();
    let mut runtime = PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap();
    runtime.create_volume("data", DatasetId::from_bytes([13; 16]), 4 << 20,
        Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
    let mut data = runtime.open_volume("data").unwrap();
    data.write_blocks(&runtime, 0, &[0x51; 4096]).unwrap();
    data.flush(&mut runtime).unwrap();
    drop(data);
    drop(runtime);
    let snapshot = format!("{pool}/data@saved");
    let kept = format!("{pool}/kept");
    let removed = format!("{pool}/removed");
    success(command(&["snapshot", "create", &snapshot]).output().unwrap());
    let fault = work.path().join("fail-import-claim.so");
    success(Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
        .arg(&fault)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fail_import_claim_unlink.c"))
        .output().unwrap());
    let fail_release = |op, target| {
        assert!(!claim.exists());
        let mut args = vec!["snapshot", "clone", op, target];
        if op == "create" {
            args.push(snapshot.as_str());
        }
        let output = command(&args).env("LD_PRELOAD", &fault)
            .env("TIDEFS_TEST_IMPORT_CLAIM", &claim).output().unwrap();
        assert!(std::fs::symlink_metadata(&claim).unwrap().is_file(), "{output:?}");
        // The child has exited; remove only its retained test claim.
        std::fs::remove_file(&claim).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let scan = json(&mut command(&["pool", "scan"]));
        assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED", "{scan}");
        String::from_utf8(output.stderr).unwrap()
    };
    let committed = |op, target, receipt: &[&str]| {
        let error = fail_release(op, target);
        assert!(error.contains("snapshot change committed: volume clone '") && error.contains("Pool labels verified as Exported"), "{error}");
        assert!(error.contains("release import claim") && error.contains("inspect the local import claim"), "{error}");
        for field in receipt {
            assert!(error.contains(field), "missing {field:?}: {error}");
        }
    };
    let check_kept = || {
        let runtime = PoolRuntime::open_block_devices_read_only(work.path(), &members, &pool, policy, &options).unwrap();
        assert_eq!(runtime.open_volume("kept").unwrap().read_blocks(&runtime, 0, 1).unwrap(), [0x51; 4096]);
        runtime.dataset_catalog().lookup("kept").unwrap()
    };
    committed("create", &kept, &["'kept' source_snapshot='data@saved'", "promoted=false", " created;"]);
    let id = check_kept();
    success(command(&["snapshot", "clone", "create", &removed, &snapshot]).output().unwrap());
    committed("delete", &removed, &["'removed' source_snapshot='data@saved'", "logically destroyed", "reclaim authority=pool-delete", "secure_erasure=false"]);
    assert!(!command(&["volume", "get", &removed, "identity.guid"]).output().unwrap().status.success());
    committed("promote", &kept, &["'kept' source_snapshot='data@saved'", "promoted=true", " promoted;"]);
    assert_no_member_writes(&members, || {
        let error = fail_release("delete", &kept);
        assert!(error.contains("not an unpromoted volume clone") && error.contains("release refused import claim"), "{error}");
        assert!(!error.contains("snapshot change committed"), "{error}");
    });
    success(command(&["snapshot", "destroy", &snapshot]).output().unwrap());
    assert_eq!(check_kept(), id);
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_volume_clone_selector_failure_releases_the_claim_without_export() {
    use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-clone-recovery",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(
        ctl()
            .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");
    let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
    let options = StoreOptions::default();
    let mut runtime =
        PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap();
    runtime
        .create_volume(
            "data",
            DatasetId::from_bytes([13; 16]),
            4 << 20,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .unwrap();
    let mut data = runtime.open_volume("data").unwrap();
    data.write_blocks(&runtime, 0, &[0x51; 4096]).unwrap();
    data.flush(&mut runtime).unwrap();
    let retained = runtime.create_volume_snapshot("data@saved").unwrap();
    drop(data);
    drop(runtime);

    let fault = compile_selector_fault(work.path());
    let failure = ctl()
        .args([
            "snapshot",
            "clone",
            "create",
            &format!("{pool}/copy"),
            &format!("{pool}/data@saved"),
            "--devices",
        ])
        .args(&members)
        .env("LD_PRELOAD", &fault)
        .env("TIDEFS_TEST_ROLLBACK_MEMBER", &members[1])
        .output()
        .unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    assert!(failure.stdout.is_empty(), "{failure:?}");
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(
        error.contains("injected mirrored rollback selector EIO"),
        "{error}"
    );
    assert!(
        error.contains("Pool not cleanly exported; reopen"),
        "{error}"
    );
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let probe = std::fs::symlink_metadata(&claim);
    assert!(
        matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "uncertain clone creation left an import claim after exit: {probe:?}"
    );

    let labels = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    assert!(
        labels["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|member| member["pool_state"] == "ACTIVE"),
        "{labels}"
    );
    let reopened =
        PoolRuntime::open_block_devices_read_only(work.path(), &members, &pool, policy, &options)
            .unwrap();
    assert_eq!(
        reopened.volume_snapshot_summary_at("data@saved").unwrap(),
        retained
    );
    assert_eq!(
        reopened
            .open_volume("data")
            .unwrap()
            .read_blocks(&reopened, 0, 1)
            .unwrap(),
        [0x51; 4096]
    );
}

fn check_offline_mirror_rollback(selector_fault: Option<&Path>, fill: bool) {
    use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::{PoolRuntime, PoolRuntimeError};

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-vol-rollback",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    let sizes = if fill { [64, 64] } else { [32, 24] };
    for (member, size) in members.iter().zip(sizes) {
        File::create(member).unwrap().set_len(size << 20).unwrap();
    }
    let created = json(
        ctl()
            .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");

    let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
    let options = StoreOptions::default();
    let mut runtime =
        PoolRuntime::open_block_devices(work.path(), &members, &pool, policy, &options).unwrap();
    runtime
        .create_volume(
            "data",
            DatasetId::from_bytes([13; 16]),
            4 << 20,
            Vec::new(),
            DatasetFlags::NONE,
            SyncGuarantee::Local,
        )
        .unwrap();
    let saved = [0x51; 4096];
    let later = [0x62; 4096];
    let mut data = runtime.open_volume("data").unwrap();
    data.write_blocks(&runtime, 0, &saved).unwrap();
    data.flush(&mut runtime).unwrap();
    let snapshot = runtime.create_volume_snapshot("data@saved").unwrap();
    runtime.create_volume_clone("clone", "data@saved").unwrap();
    let mut data = runtime.open_volume("data").unwrap();
    data.write_blocks(&runtime, 0, &later).unwrap();
    data.write_blocks(&runtime, 1, &later).unwrap();
    data.flush(&mut runtime).unwrap();
    let tail_before = if fill {
        // Keep the saved object and all history; this does not run an idle
        // retirement turn. Pay for every overwrite through the real Pool.
        let mut exhausted = false;
        for generation in 1u32..1000 {
            let credit = runtime.pool().raw_data_append_credit().unwrap().unwrap();
            let blocks = if credit > 256 << 10 { 32 } else { 1 };
            let bytes = generation.to_le_bytes().repeat(blocks * 4096 / 4);
            match data.write_blocks(&runtime, 0, &bytes) {
                Err(PoolRuntimeError::PhysicalNoSpace { .. }) if blocks == 1 => {
                    exhausted = true;
                    break;
                }
                result => result.unwrap(),
            }
            data.flush(&mut runtime).unwrap();
        }
        assert!(exhausted, "fixture did not exhaust the append tail");
        Some(runtime.pool().raw_data_append_credit().unwrap().unwrap())
    } else {
        None
    };
    let before = tail_before.map(|_| data.read_blocks(&runtime, 0, 32).unwrap());
    drop(data);
    drop(runtime);

    let target = format!("{}/data@saved", pool);
    if selector_fault.is_none() && !fill {
        let run = |target: &str| {
            ctl()
                .args(["snapshot", "rollback", target, "--devices"])
                .args(&members)
                .output()
                .unwrap()
        };
        let refuse = |output: Output, diagnostic: &str| {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(diagnostic),
                "{output:?}"
            );
        };
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        let guid =
            std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
        let locks = Path::new("/run/tidefs/import");
        assert_no_member_writes(&members, || {
            refuse(run(&format!("{pool}/data@missing")), "not found");
            let held =
                tidefs_pool_import::with_exported_pool_inspection(&members, locks, guid, |_| {
                    let claim = locks.join(&uuid);
                    let record = std::fs::read(&claim).unwrap();
                    let result = run(&target);
                    assert_eq!(std::fs::read(&claim).unwrap(), record);
                    result
                })
                .unwrap();
            refuse(held, "no reachable live owner interface");
        });
    }
    let mut rollback = ctl();
    rollback
        .args(["snapshot", "rollback", &target, "--devices"])
        .args(&members);
    let mut lost_confirmation = None;
    if let Some(fault) = selector_fault {
        rollback
            .env("LD_PRELOAD", fault)
            .env("TIDEFS_TEST_ROLLBACK_MEMBER", &members[1]);
        if fill {
            rollback.env("TIDEFS_TEST_ROLLBACK_INVENTORY", "1");
        }
        let failed = rollback.output().unwrap();
        assert_eq!(failed.status.code(), Some(1), "{failed:?}");
        assert!(failed.stdout.is_empty(), "{failed:?}");
        let error = String::from_utf8_lossy(&failed.stderr);
        assert!(
            error.contains("injected mirrored rollback selector EIO"),
            "{error}"
        );
        assert!(
            error.contains("Pool not cleanly exported; reopen"),
            "{error}"
        );
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        let claim = Path::new("/run/tidefs/import").join(uuid);
        let probe = std::fs::symlink_metadata(&claim);
        assert!(
            matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
            "uncertain rollback left an import claim after exit: {probe:?}"
        );
    } else if fill {
        let result = success(rollback.output().unwrap());
        assert!(String::from_utf8_lossy(&result).contains("restored to 'data'"));
    } else {
        lost_confirmation = Some(rollback.stdout(full_stdout()).output().unwrap());
    }
    let labels = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let labels = labels["devices"].as_array().unwrap();
    assert_eq!(labels.len(), 2);
    let state = if selector_fault.is_some() {
        "ACTIVE"
    } else {
        "EXPORTED"
    };
    assert!(
        labels.iter().all(|member| member["pool_state"] == state),
        "{labels:?}"
    );
    let reopened =
        PoolRuntime::open_block_devices_read_only(work.path(), &members, &pool, policy, &options)
            .unwrap();
    if let Some(before) = tail_before.filter(|_| selector_fault.is_none()) {
        let after = reopened.pool().raw_data_append_credit().unwrap().unwrap();
        // The size of one large overwrite from the fill loop must fit
        // again; success alone would not demonstrate physical reuse.
        assert!(
            after >= before + 32 * 4096,
            "append credit: {before} -> {after}"
        );
    }
    assert_eq!(reopened.list_volume_snapshots().unwrap(), vec![snapshot]);
    for path in ["data", "clone"] {
        let volume = reopened.open_volume(path).unwrap();
        if fill && selector_fault.is_some() && path == "data" {
            assert_eq!(
                volume.read_blocks(&reopened, 0, 32).unwrap(),
                *before.as_ref().unwrap()
            );
            continue;
        }
        assert_eq!(volume.read_blocks(&reopened, 0, 1).unwrap(), saved);
        assert_eq!(
            volume.read_blocks(&reopened, 1, 31).unwrap(),
            [0; 31 * 4096]
        );
    }
    if let Some(output) = lost_confirmation {
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        assert!(!Path::new("/run/tidefs/import").join(uuid).exists());
        assert_rollback_confirmation_loss(output, &pool, "volume snapshot 'data@saved' restored to 'data'");
    }
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_pool_set_export_label_failure_releases_the_claim_after_commit() {
    check_offline_pool_set_export_failure(false);
}

#[test]
#[ignore = "requires a C compiler and writable TideFS runtime directories"]
fn offline_pool_set_reports_exported_labels_when_claim_release_fails() {
    check_offline_pool_set_export_failure(true);
}

fn check_offline_pool_set_export_failure(fail_claim_release: bool) {
    use tidefs_dataset_properties::{PropertyKey, PropertyValue};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = format!(
        "cli-{}-pool-set-export",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let members = [work.path().join("left.img"), work.path().join("right.img")];
    for member in &members {
        File::create(member).unwrap().set_len(64 << 20).unwrap();
    }
    let created = json(
        ctl()
            .args(["pool", "create", &pool, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args(&members),
    );
    assert_eq!(created["state"], "EXPORTED");
    for path in ["data", "sibling"] {
        json(
            ctl()
                .args([
                    "filesystem",
                    "create",
                    &format!("{pool}/{path}"),
                    "--devices",
                ])
                .args(&members),
        );
    }
    let open = || {
        PoolRuntime::open_block_devices_read_only(
            work.path(),
            &members,
            &pool,
            PoolRedundancyPolicy::Replicated { copies: 2 },
            &StoreOptions::default(),
        )
        .unwrap()
    };
    let worker_key = PropertyKey::new("perf.write-workers");
    let (generation, roots) = {
        let runtime = open();
        assert_eq!(runtime.pool_properties().get_local(&worker_key), None);
        let roots = ["data", "sibling"].map(|path| {
            let id = runtime.dataset_catalog().lookup(path).unwrap();
            (id, *runtime.dataset_root(id).unwrap())
        });
        (runtime.generation(), roots)
    };
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let mut set = ctl();
    set.args(["pool", "set", &pool, "perf.write-workers=3", "--devices"])
        .args(&members);
    if fail_claim_release {
        let fault = work.path().join("fail-import-claim.so");
        assert!(Command::new("cc")
            .args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
            .arg(&fault)
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fail_import_claim_unlink.c"))
            .status().unwrap().success());
        set.env("LD_PRELOAD", fault).env("TIDEFS_TEST_IMPORT_CLAIM", &claim);
    } else {
        set.env("LD_PRELOAD", compile_selector_fault(work.path()))
            .env("TIDEFS_TEST_EXPORT_LABEL_MEMBER", &members[1]);
    }
    let failure = set.output().unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    assert!(failure.stdout.is_empty(), "{failure:?}");
    let error = String::from_utf8_lossy(&failure.stderr);
    let probe = std::fs::symlink_metadata(&claim);
    if fail_claim_release {
        assert!(probe.unwrap().is_file());
        std::fs::remove_file(&claim).unwrap();
    } else {
        assert!(
            matches!(&probe, Err(error) if error.kind() == std::io::ErrorKind::NotFound),
            "failed Pool set left an import claim after exit: {probe:?}"
        );
    }

    let scan = json(ctl().args(["pool", "scan", "--devices"]).args(&members));
    let devices = scan["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2, "{scan}");
    let state = if fail_claim_release { "EXPORTED" } else { "ACTIVE" };
    assert!(devices.iter().all(|member| member["pool_state"] == state), "{scan}");
    let reopened = open();
    assert!(reopened.generation() > generation);
    assert_eq!(
        reopened.pool_properties().get_local(&worker_key),
        Some(&PropertyValue::U64(3))
    );
    assert!(!reopened.dataset_catalog().contains("root"));
    for (path, (id, root)) in ["data", "sibling"].into_iter().zip(roots) {
        assert_eq!(reopened.dataset_catalog().lookup(path).unwrap(), id);
        assert_eq!(reopened.dataset_root(id), Some(&root));
    }
    if fail_claim_release {
        assert!(error.contains("property committed"), "{error}");
        assert!(error.contains("labels verified as Exported"), "{error}");
        assert!(error.contains("import claim was not released"), "{error}");
        assert!(!error.contains("Pool export failed"), "{error}");
    } else {
        assert!(error.contains("injected mirrored export label EIO"), "{error}");
        assert!(error.contains("property committed but Pool export failed"), "{error}");
    }
}
