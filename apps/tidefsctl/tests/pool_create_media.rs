// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Command, Output};

const MEMBER_BYTES: u64 = 128 << 20;
const UNUSED_OFFSETS: [u64; 2] = [1 << 20, MEMBER_BYTES - 1_048_576];
const OLD_DATA: [u8; 4096] = [0xa7; 4096];

fn member(path: &Path) -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    file.set_len(MEMBER_BYTES).unwrap();
    for offset in UNUSED_OFFSETS {
        file.write_all_at(&OLD_DATA, offset).unwrap();
    }
    file
}

fn create_command(name: &str, members: &[&Path], zero: bool) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    command.args(["pool", "create", name, "--no-mount", "--file-devices"]);
    if zero {
        command.arg("--zero");
    }
    command.arg("--devices").args(members);
    command
}

fn create(name: &str, members: &[&Path], zero: bool) -> Output {
    create_command(name, members, zero)
        .arg("--json")
        .output()
        .unwrap()
}

#[cfg(target_os = "linux")]
fn digest(path: &Path) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut File::open(path).unwrap(), &mut hasher).unwrap();
    hasher.finalize()
}

#[cfg(target_os = "linux")]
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

#[cfg(target_os = "linux")]
#[test]
fn ordinary_create_preserves_exact_pool_names() {
    use tidefs_types_pool_label_core::POOL_NAME_MAX;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let _member = member(&path);
    let before = digest(&path);
    let modified = path.metadata().unwrap().modified().unwrap();
    let too_long = format!("{}é", "a".repeat(POOL_NAME_MAX - 1));
    let output = create(&too_long, &[&path], false);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["created"], false, "{report}");
    assert_eq!(report["pool_name"], too_long, "{report}");
    assert!(report["error"].as_str().unwrap().contains("256 bytes; maximum is 255"), "{report}");
    assert_eq!(digest(&path), before);
    assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);

    // The automatic-mount path must refuse before creating even the mount directory.
    let mount = dir.path().join("mount");
    let output = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "create", &too_long, "--zero", "--file-devices", "--mountpoint"])
        .arg(&mount).arg("--devices").arg(&path).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("256 bytes; maximum is 255"), "{output:?}");
    assert!(!mount.exists());
    assert_eq!(digest(&path), before);
    assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);

    let exact = format!("{}é", "a".repeat(POOL_NAME_MAX - 2));
    let output = create(&exact, &[&path], false);
    assert!(output.status.success(), "{output:?}");
    let created: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let scan = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "scan", "--json", "--devices"]).arg(&path).output().unwrap();
    assert!(scan.status.success(), "{scan:?}");
    let inventory: serde_json::Value = serde_json::from_slice(&scan.stdout).unwrap();
    assert_eq!(inventory["devices"][0]["pool_name"], exact, "{inventory}");
    let status = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "status", &exact, "--json", "--devices"]).arg(&path).output().unwrap();
    assert!(status.status.success(), "{status:?}");
    let reopened: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(reopened["pool_uuid"], created["pool_guid"], "{reopened}");
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_create_reports_root_key_refusals_in_json() {
    use tidefs_local_filesystem::ROOT_AUTHENTICATION_ENV_VAR;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let mount = dir.path().join("mount");
    let envelope = dir.path().join("pool.envelope");
    let _member = member(&path);
    let before = digest(&path);
    let modified = path.metadata().unwrap().modified().unwrap();
    let pool = "create-root-key";
    let malformed = "not-a-hex-key";
    let run = |options: &[&str], target: Option<&Path>, key: Option<&str>, json: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command
            .args(["pool", "create", pool, "--zero", "--file-devices"])
            .args(options);
        if let Some(target) = target {
            command.arg(target);
        }
        if let Some(key) = key {
            command.env(ROOT_AUTHENTICATION_ENV_VAR, key);
        } else {
            command.env_remove(ROOT_AUTHENTICATION_ENV_VAR);
        }
        if json {
            command.arg("--json");
        }
        command.arg("--devices").arg(&path).output().unwrap()
    };

    for (options, target) in [
        (&["--mountpoint"][..], &mount),
        (
            &[
                "--no-mount",
                "--feature-flags",
                "encryption",
                "--encryption-envelope",
            ][..],
            &envelope,
        ),
    ] {
        for key in [None, Some(malformed)] {
            let output = run(options, Some(target), key, true);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let report: serde_json::Value =
                serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
                    panic!("expected a JSON root-key refusal ({error}): {output:?}")
                });
            assert!(output.stderr.is_empty(), "{output:?}");
            let error = report["error"].as_str().expect("root-key refusal reason");
            assert!(error.contains(ROOT_AUTHENTICATION_ENV_VAR), "{report}");
            assert!(!error.contains(malformed), "{report}");
            assert_eq!(
                report,
                serde_json::json!({"ok": false, "created": false, "pool_name": pool, "error": error})
            );

            let text = run(options, Some(target), key, false);
            assert_eq!(text.status.code(), Some(1), "{text:?}");
            assert!(text.stdout.is_empty(), "{text:?}");
            assert_eq!(String::from_utf8_lossy(&text.stderr), format!("{error}\n"));
            assert_eq!(digest(&path), before);
            assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
            assert!(!envelope.exists() && !mount.exists());
        }
    }

    let output = run(&["--no-mount"], None, None, true);
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["state"], "EXPORTED", "{report}");
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_create_checks_media_policy_before_envelope_or_member_writes() {
    use tidefs_pool_import::create::{PoolCreateConfig, PoolCreator, RedundancyPolicy};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let envelope = dir.path().join("pool.envelope");
    let disk = member(&path);
    let before = (digest(&path), disk.metadata().unwrap().modified().unwrap());
    let devices = [path.clone()];
    let config = PoolCreateConfig {
        pool_name: "block-only".into(),
        pool_guid: None,
        redundancy: RedundancyPolicy::replicated(1),
        encryption_key: Some(tidefs_encryption::StoreKey::generate()),
        clustered: false,
    };
    // At the provisioning boundary, no pathname preflight is required or trusted.
    let error = PoolCreator::create_pool_with_media_policy(
        &devices, &config, false, true, Some((&envelope, &[0x42; 32])),
    ).unwrap_err();
    assert!(error.to_string().contains("opened member is a regular file"), "{error}");
    assert!(!envelope.exists());
    assert_eq!((digest(&path), disk.metadata().unwrap().modified().unwrap()), before);

    // The same disk remains usable with explicit development-file admission.
    let result = PoolCreator::create_pool_with_media_policy(
        &devices, &config, true, true, Some((&envelope, &[0x42; 32])),
    ).unwrap();
    assert!(result.encrypted && envelope.is_file());
    assert_unused(&disk, &[0; OLD_DATA.len()]);
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_create_preflight_reports_json_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let envelope = dir.path().join("pool.envelope");
    let _member = member(&path);
    let before = digest(&path);
    let modified = path.metadata().unwrap().modified().unwrap();
    let pool = "create-preflight";
    for (flags, mount, file_devices, has_envelope, reason, prefix) in [
        (
            &["--feature-flags", "compression"][..],
            false,
            true,
            true,
            "unsupported --feature-flags",
            "tidefsctl pool create",
        ),
        (
            &[],
            false,
            true,
            true,
            "--encryption-envelope requires --feature-flags encryption",
            "tidefsctl pool create",
        ),
        (
            &["--feature-flags", "encryption"],
            true,
            true,
            true,
            "use --no-mount",
            "tidefsctl pool create",
        ),
        (
            &["--feature-flags", "encryption"],
            false,
            true,
            false,
            "requires --encryption-envelope",
            "tidefsctl pool create",
        ),
        (
            &["--redundancy", "bogus"],
            false,
            true,
            false,
            "unknown redundancy policy",
            "tidefsctl",
        ),
        (&[], false, false, false, "use --file-devices", "tidefsctl"),
    ] {
        let run = |json: bool, full_stdout: bool| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
            command.args(["pool", "create", pool, "--zero"]).args(flags);
            if !mount {
                command.arg("--no-mount");
            }
            if file_devices {
                command.arg("--file-devices");
            }
            if has_envelope {
                command.arg("--encryption-envelope").arg(&envelope);
            }
            if json {
                command.arg("--json");
            }
            if full_stdout {
                let full = File::options().write(true).open("/dev/full").unwrap();
                command.stdout(std::process::Stdio::from(full));
            }
            command.arg("--devices").arg(&path).output().unwrap()
        };
        let refused = run(true, false);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let report: serde_json::Value =
            serde_json::from_slice(&refused.stdout).unwrap_or_else(|error| {
                panic!("expected a JSON create refusal ({error}): {refused:?}")
            });
        assert!(refused.stderr.is_empty(), "{refused:?}");
        let error = report["error"].as_str().expect("refusal reason");
        assert!(error.contains(reason), "{error}");
        assert_eq!(
            report,
            serde_json::json!({"ok":false,"created":false,"pool_name":pool,"error":error})
        );
        let text = run(false, false);
        assert_eq!(text.status.code(), Some(1), "{text:?}");
        assert!(text.stdout.is_empty(), "{text:?}");
        assert_eq!(
            String::from_utf8_lossy(&text.stderr),
            format!("{prefix}: {error}\n")
        );
        let undelivered = run(true, true);
        assert_eq!(undelivered.status.code(), Some(1), "{undelivered:?}");
        let stderr = String::from_utf8_lossy(&undelivered.stderr);
        assert!(stderr.contains(error), "{stderr}");
        assert!(stderr.contains("failed to write JSON refusal to stdout:") && stderr.contains("No space left on device"), "{stderr}");
        assert_eq!(digest(&path), before);
        assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
        assert!(!envelope.exists());
    }
    let valid = create(pool, &[&path], false);
    assert!(valid.status.success(), "{valid:?}");
    let created: serde_json::Value = serde_json::from_slice(&valid.stdout).unwrap();
    assert_eq!(created["state"], "EXPORTED", "{created}");
    let reopened = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "status", pool, "--json", "--devices"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(reopened.status.success(), "{reopened:?}");
    let status: serde_json::Value = serde_json::from_slice(&reopened.stdout).unwrap();
    assert_eq!(status["pool_uuid"], created["pool_guid"], "{status}");
}

#[cfg(target_os = "linux")]
#[test]
fn pool_create_refuses_an_envelope_without_encryption() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let envelope = dir.path().join("key.envelope");
    let mount = dir.path().join("mount");
    let _member = member(&path);
    let before = digest(&path);

    for offline in [true, false] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args(["pool", "create", "envelope-only", "--file-devices", "--zero"])
            .arg("--encryption-envelope")
            .arg(&envelope);
        if offline {
            command.arg("--no-mount");
        } else {
            command.arg("--mountpoint").arg(&mount);
        }
        let refused = command.arg("--devices").arg(&path).output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr)
                .contains("--encryption-envelope requires --feature-flags encryption"),
            "{refused:?}"
        );
        assert_eq!(digest(&path), before);
        assert!(!envelope.exists());
        assert!(!mount.exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn pool_encryption_requires_an_exact_feature_flag() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let envelope = dir.path().join("key.envelope");
    let _member = member(&path);
    let before = digest(&path);
    let create = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args([
                "pool", "create", "encryption-opt-in", "--no-mount", "--file-devices", "--zero",
            ])
            .arg("--encryption-envelope")
            .arg(&envelope);
        command
    };

    for value in [
        "no-encryption",
        "encryption,compression",
        "compression,encryption",
        "compression",
    ] {
        let refused = create()
            .args(["--feature-flags", value, "--devices"])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("unsupported --feature-flags"),
            "{refused:?}"
        );
        assert_eq!(digest(&path), before);
        assert!(!envelope.exists());
    }

    let exported = create()
        .args(["--feature-flags", "encryption", "--devices"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(exported.status.success(), "{exported:?}");
    assert!(String::from_utf8_lossy(&exported.stdout).contains("EXPORTED"), "{exported:?}");
    assert_ne!(digest(&path), before);
    use std::os::unix::fs::PermissionsExt;
    use tidefs_local_object_store::encrypt::{PoolEncryptionKey, SealedPoolKeyEnvelope};
    assert_eq!(envelope.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let sealed = SealedPoolKeyEnvelope::read_from_file(&envelope).unwrap();
    let key = PoolEncryptionKey::unseal(&sealed, &[0x42; 32]).unwrap();
    let fingerprint = blake3::keyed_hash(key.as_bytes(), b"tidefs-enc-fp").to_hex();
    assert!(
        String::from_utf8_lossy(&exported.stdout).contains(&fingerprint[..16]),
        "{exported:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn encrypted_create_preserves_the_text_receipt_when_stdout_fails() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use tidefs_local_object_store::encrypt::{PoolEncryptionKey, SealedPoolKeyEnvelope};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let envelope = dir.path().join("key.envelope");
    let _member = member(&path);
    let full = File::options().write(true).open("/dev/full").unwrap();
    let out = create_command("text-receipt", &[&path], false)
        .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
        .args(["--feature-flags", "encryption", "--encryption-envelope"])
        .arg(&envelope).stdout(Stdio::from(full)).output().unwrap();
    let scan = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "scan", "--json", "--devices"]).arg(&path).output().unwrap();
    assert!(scan.status.success(), "{scan:?}");
    let labels: serde_json::Value = serde_json::from_slice(&scan.stdout).unwrap();
    let label = &labels["devices"][0];
    assert_eq!(label["pool_name"], "text-receipt", "{label}");
    let guid = label["pool_guid"].as_str().unwrap();
    assert_eq!(envelope.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let sealed = SealedPoolKeyEnvelope::read_from_file(&envelope).unwrap();
    let key = PoolEncryptionKey::unseal(&sealed, &[0x42; 32]).unwrap();
    let fingerprint = blake3::keyed_hash(key.as_bytes(), b"tidefs-enc-fp").to_hex();

    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(&format!("Pool 'text-receipt' ({guid}) was created; state: EXPORTED")), "{stderr}");
    assert!(stderr.contains(&format!("encryption envelope: {envelope:?}")), "{stderr}");
    assert!(stderr.contains(&format!("encryption key fingerprint: {}", &fingerprint[..16])), "{stderr}");
    assert!(stderr.contains("failed to write text receipt to stdout:") && stderr.contains("No space left on device"), "{stderr}");
}

#[cfg(target_os = "linux")]
#[test]
fn encrypted_create_refuses_a_new_key_for_retained_labels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let file = member(&path);
    let original = dir.path().join("original.envelope");
    let second = dir.path().join("second.envelope");
    let create = |envelope: &Path| {
        Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args(["pool", "create", "retained-key", "--no-mount", "--file-devices"])
            .args(["--feature-flags", "encryption", "--encryption-envelope"])
            .arg(envelope)
            .arg("--devices")
            .arg(&path)
            .output()
            .unwrap()
    };

    let first = create(&original);
    assert!(first.status.success(), "{first:?}");
    let original_bytes = std::fs::read(&original).unwrap();
    let before = digest(&path);
    let refuse = |before| {
        let refused = create(&second);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("keep the original envelope"),
            "{refused:?}"
        );
        assert!(!second.exists());
        assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
        assert_eq!(digest(&path), before);
    };
    refuse(before);

    // Keep only the leading label, as after an interrupted label publication.
    let label_size = tidefs_types_pool_label_core::POOL_LABEL_SIZE;
    file.write_all_at(&vec![0; label_size], MEMBER_BYTES - label_size as u64)
        .unwrap();
    file.sync_all().unwrap();
    let partial = digest(&path);
    assert_ne!(partial, before);
    refuse(partial);
}

#[cfg(target_os = "linux")]
#[test]
fn encrypted_create_does_not_replace_envelope_names_or_mutate_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let _member = member(&path);
    let before = digest(&path);
    let existing = dir.path().join("original.envelope");
    std::fs::write(&existing, b"existing envelope").unwrap();
    let alias = dir.path().join("member-link");
    std::fs::hard_link(&path, &alias).unwrap();
    let missing = dir.path().join("missing-target");
    let symlink = dir.path().join("symlink");
    std::os::unix::fs::symlink(&missing, &symlink).unwrap();
    let missing_parent = dir.path().join("absent-dir").join("envelope");
    let create = |envelope: &Path| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args([
                "pool",
                "create",
                "envelope-custody",
                "--no-mount",
                "--file-devices",
                "--zero",
            ])
            .args(["--feature-flags", "encryption", "--encryption-envelope"])
            .arg(envelope)
            .arg("--devices");
        command
    };
    for envelope in [&existing, &alias, &symlink, &missing_parent] {
        let refused = create(envelope).arg(&path).output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("publish new encryption envelope"),
            "{refused:?}"
        );
        assert_eq!(digest(&path), before);
        assert_eq!(std::fs::read(&existing).unwrap(), b"existing envelope");
        assert_eq!(std::fs::read_link(&symlink).unwrap(), missing);
        assert!(!missing.exists());
        assert!(!missing_parent.exists());
    }

    let too_small = dir.path().join("too-small.img");
    File::create(&too_small).unwrap().set_len(4096).unwrap();
    let new_envelope = dir.path().join("new.envelope");
    let short_before = digest(&too_small);
    let refused = create(&new_envelope)
        .args([&path, &too_small])
        .arg("--json")
        .output()
        .unwrap();
    let error = assert_create_admission_refusal(refused, "envelope-custody", "is too small");
    let text = create(&new_envelope)
        .args([&path, &too_small])
        .output()
        .unwrap();
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    assert_eq!(
        String::from_utf8_lossy(&text.stderr),
        format!("tidefsctl: pool create failed: {error}\n")
    );
    assert!(error.contains(too_small.to_str().unwrap()), "{error}");
    assert!(!new_envelope.exists());
    assert_eq!(digest(&path), before);
    assert_eq!(digest(&too_small), short_before);

    let assert_report =
        |output: Output, envelope: &Path, created: bool, kind: &str, reason: &str| {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let report: serde_json::Value =
                serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
                    panic!("expected a JSON envelope publication report ({error}): {output:?}")
                });
            assert!(output.stderr.is_empty(), "{output:?}");
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["created"], false, "{report}");
            assert_eq!(report["kind"], kind, "{report}");
            assert_eq!(report["envelope_created_by_attempt"], created, "{report}");
            assert_eq!(
                report["envelope_path"],
                envelope.to_str().unwrap(),
                "{report}"
            );
            assert!(
                report["error"].as_str().unwrap().contains(reason),
                "{report}"
            );
            assert_eq!(report.get("recovery").is_some(), created, "{report}");
        };
    // Write only a prefix of the exclusive envelope, before --zero may touch media.
    let modified = path.metadata().unwrap().modified().unwrap();
    let mut command = create(&new_envelope);
    command.arg(&path).arg("--json");
    limit_child_file_size(&mut command, 16);
    let interrupted = command.output().unwrap();
    assert_eq!(new_envelope.metadata().unwrap().len(), 16);
    assert_eq!(digest(&path), before);
    assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
    assert_report(
        interrupted,
        &new_envelope,
        true,
        "envelope_publication_unconfirmed",
        "File too large",
    );

    for envelope in [&new_envelope, &existing] {
        let collision = create(envelope).arg(&path).arg("--json").output().unwrap();
        assert_report(
            collision,
            envelope,
            false,
            "envelope_publication_refused",
            "File exists",
        );
    }
    assert_eq!(new_envelope.metadata().unwrap().len(), 16);
    assert_eq!(std::fs::read(&existing).unwrap(), b"existing envelope");
    assert_eq!(digest(&path), before);
    assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);

    let text_path = dir.path().join("text.envelope");
    let mut command = create(&text_path);
    command.arg(&path);
    limit_child_file_size(&mut command, 16);
    let text = command.output().unwrap();
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    let error = String::from_utf8_lossy(&text.stderr);
    assert!(
        error.contains("File too large") && error.contains("member initialization did not start"),
        "{text:?}"
    );
    assert!(
        error.contains("publication could not be confirmed"),
        "{text:?}"
    );
    assert_eq!(text_path.metadata().unwrap().len(), 16);
    assert_eq!(digest(&path), before);

    let full_path = dir.path().join("full.envelope");
    for (envelope, interrupted) in [(&full_path, true), (&existing, false)] {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let mut command = create(envelope);
        command.arg(&path).arg("--json").stdout(std::process::Stdio::from(full));
        if interrupted {
            limit_child_file_size(&mut command, 16);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(envelope.to_str().unwrap()), "{error}");
        assert!(error.contains("failed to write JSON report to stdout:") && error.contains("No space left on device"), "{error}");
        assert!(error.contains("member initialization did not start"), "{error}");
        if interrupted {
            assert!(error.contains("File too large"), "{error}");
            assert!(error.contains("publication could not be confirmed") && error.contains("inspect it before retrying"), "{error}");
            assert_eq!(envelope.metadata().unwrap().len(), 16);
        } else {
            assert!(error.contains("File exists"), "{error}");
            assert!(error.contains("Envelope publication was refused"), "{error}");
            assert!(!error.contains("a new envelope file was created"), "{error}");
            assert_eq!(std::fs::read(envelope).unwrap(), b"existing envelope");
        }
        assert_eq!(digest(&path), before);
        assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn encrypted_create_refuses_automatic_mount_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member.img");
    let envelope = dir.path().join("key.envelope");
    let mount = dir.path().join("mount");
    let _member = member(&path);
    let before = digest(&path);
    for explicit_mountpoint in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        command
            .env("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "42".repeat(32))
            .args(["pool", "create", "encrypted-create", "--file-devices", "--zero"])
            .args(["--feature-flags", "encryption", "--encryption-envelope"])
            .arg(&envelope);
        if explicit_mountpoint {
            command.arg("--mountpoint").arg(&mount);
        }
        let refused = command.arg("--devices").arg(&path).output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        let error = String::from_utf8_lossy(&refused.stderr);
        assert!(
            error.contains("device-level encryption is not supported on mounted filesystems"),
            "{refused:?}"
        );
        assert!(error.contains("--no-mount"), "{refused:?}");
        assert_eq!(digest(&path), before);
        assert!(!envelope.exists());
        assert!(!mount.exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_create_reports_unconfirmed_member_initialization() {
    use tidefs_local_filesystem::ROOT_AUTHENTICATION_ENV_VAR;
    use tidefs_types_pool_label_core::POOL_LABEL_SIZE;

    let dir = tempfile::tempdir().unwrap();
    let pool = "create-unconfirmed";
    for (name, json, encrypted, full_stdout) in [
        ("plain", true, false, false),
        ("plain-full", true, false, true),
        ("encrypted", true, true, false),
        ("encrypted-full", true, true, true),
        ("text", false, false, false),
    ] {
        let path = dir.path().join(format!("{name}.img"));
        let envelope = dir.path().join(format!("{name}.envelope"));
        let file = member(&path);
        let before = digest(&path);
        let mut command = create_command(pool, &[&path], false);
        if json {
            command.arg("--json");
        }
        if encrypted {
            command
                .args(["--feature-flags", "encryption", "--encryption-envelope"])
                .arg(&envelope)
                .env(ROOT_AUTHENTICATION_ENV_VAR, "42".repeat(32));
        }
        // The leading label write fits; the trailing write returns EFBIG.
        limit_child_file_size(&mut command, 1 << 20);
        if full_stdout {
            let full = File::options().write(true).open("/dev/full").unwrap();
            command.stdout(std::process::Stdio::from(full));
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_ne!(digest(&path), before);
        let mut trailing = vec![0; POOL_LABEL_SIZE];
        file.read_exact_at(&mut trailing, MEMBER_BYTES - POOL_LABEL_SIZE as u64)
            .unwrap();
        assert!(trailing.iter().all(|&byte| byte == 0));
        let scan = Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "scan", "--json", "--devices"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(scan.status.success(), "{scan:?}");
        let scan: serde_json::Value = serde_json::from_slice(&scan.stdout).unwrap();
        let selected = &scan["devices"][0];
        assert_eq!(selected["label_valid"], true, "{scan}");
        assert_eq!(selected["pool_name"], pool, "{scan}");
        let guid = selected["pool_guid"].as_str().unwrap();

        if json && !full_stdout {
            let report: serde_json::Value =
                serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
                    panic!("expected a JSON unconfirmed creation report ({error}): {output:?}")
                });
            assert!(output.stderr.is_empty(), "{output:?}");
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(
                report["kind"], "member_initialization_unconfirmed",
                "{report}"
            );
            assert_eq!(report["pool_name"], pool, "{report}");
            assert_eq!(report["attempted_pool_guid"], guid, "{report}");
            assert_eq!(report["members_may_have_changed"], true, "{report}");
            assert!(
                report.get("created").is_none() && report.get("state").is_none(),
                "{report}"
            );
            assert!(
                report["error"].as_str().unwrap().contains("File too large"),
                "{report}"
            );
            let recovery = report["recovery"].as_str().unwrap();
            assert!(
                recovery.contains("inspect the supplied members before retrying"),
                "{report}"
            );
            if encrypted {
                assert!(
                    recovery.contains("retain the encryption envelope"),
                    "{report}"
                );
                assert!(envelope.is_file());
            }
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("File too large") && error.contains(guid),
                "{output:?}"
            );
            assert!(error.contains("members may have changed"), "{output:?}");
            assert!(error.contains("creation is unconfirmed"), "{output:?}");
            assert!(error.contains("inspect the supplied members before retrying"), "{output:?}");
            if full_stdout {
                assert!(error.contains("failed to write JSON report to stdout:") && error.contains("No space left on device"), "{output:?}");
            }
            if encrypted {
                assert!(error.contains("retain the encryption envelope"), "{output:?}");
                assert!(envelope.is_file());
            }
        }
        if !encrypted {
            let retry = create(pool, &[&path], false);
            assert!(retry.status.success(), "{retry:?}");
            let report: serde_json::Value = serde_json::from_slice(&retry.stdout).unwrap();
            assert_eq!(report["pool_guid"], guid, "{report}");
            assert_eq!(report["state"], "EXPORTED", "{report}");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn create_reports_external_lock_without_mutating_other_members() {
    use rustix::fs::{flock, FlockOperation};

    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.img");
    let second = dir.path().join("second.img");
    let first_file = member(&first);
    let held = member(&second);
    flock(&held, FlockOperation::NonBlockingLockExclusive).unwrap();
    let before = (digest(&first), digest(&second));
    let modified = |path: &Path| path.metadata().unwrap().modified().unwrap();
    let before_mtime = (modified(&first), modified(&second));

    let expected = format!("device {} is locked by another holder", second.display());
    for zero in [false, true] {
        let refused = create("contended", &[&first, &second], zero);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let report: serde_json::Value =
            serde_json::from_slice(&refused.stdout).unwrap_or_else(|error| {
                panic!("expected a JSON member-lock refusal ({error}): {refused:?}")
            });
        assert!(refused.stderr.is_empty(), "{refused:?}");
        assert_eq!(
            report,
            serde_json::json!({"ok": false, "created": false, "pool_name": "contended", "error": expected})
        );

        let text = create_command("contended", &[&first, &second], zero)
            .output()
            .unwrap();
        assert_eq!(text.status.code(), Some(1), "{text:?}");
        assert!(text.stdout.is_empty(), "{text:?}");
        assert_eq!(
            String::from_utf8_lossy(&text.stderr),
            format!("tidefsctl: pool create failed: {expected}\n")
        );
        let full = File::options().write(true).open("/dev/full").unwrap();
        let undelivered = create_command("contended", &[&first, &second], zero)
            .arg("--json")
            .stdout(std::process::Stdio::from(full))
            .output()
            .unwrap();
        assert_eq!(undelivered.status.code(), Some(1), "{undelivered:?}");
        let stderr = String::from_utf8_lossy(&undelivered.stderr);
        assert!(stderr.contains(&expected), "{stderr}");
        assert!(stderr.contains("failed to write JSON refusal to stdout:") && stderr.contains("No space left on device"), "{stderr}");
        assert_eq!((digest(&first), digest(&second)), before);
        assert_eq!((modified(&first), modified(&second)), before_mtime);
        // The rejected command dropped its earlier member lock.
        flock(&first_file, FlockOperation::NonBlockingLockExclusive).unwrap();
        flock(&first_file, FlockOperation::Unlock).unwrap();
    }

    drop(held);
    let retry = create("contended", &[&first, &second], false);
    assert!(retry.status.success(), "{retry:?}");
    assert_ne!((digest(&first), digest(&second)), before);
}

fn assert_unused(file: &File, expected: &[u8; OLD_DATA.len()]) {
    for offset in UNUSED_OFFSETS {
        let mut actual = [0; OLD_DATA.len()];
        file.read_exact_at(&mut actual, offset).unwrap();
        assert_eq!(&actual[..], &expected[..], "unused bytes at {offset}");
    }
}

#[test]
fn create_preserves_unused_media_unless_zero_is_requested() {
    let dir = tempfile::tempdir().unwrap();
    let untouched = dir.path().join("untouched.img");
    let zeroed = dir.path().join("zeroed.img");
    let untouched_file = member(&untouched);
    let zeroed_file = member(&zeroed);

    let normal = create("normal", &[&untouched], false);
    assert!(normal.status.success(), "{normal:?}");
    assert_unused(&untouched_file, &OLD_DATA);
    let retry = create("normal", &[&untouched], false);
    assert!(retry.status.success(), "{retry:?}");
    assert_unused(&untouched_file, &OLD_DATA);

    // A conflicting member must be noticed before the first member is wiped.
    let refused = create("refused", &[&zeroed, &untouched], true);
    assert_create_admission_refusal(refused, "refused", "already have TideFS labels");
    assert_unused(&untouched_file, &OLD_DATA);
    assert_unused(&zeroed_file, &OLD_DATA);

    let explicit = create("zeroed", &[&zeroed], true);
    assert!(explicit.status.success(), "{explicit:?}");
    assert_unused(&zeroed_file, &[0; OLD_DATA.len()]);
}

fn assert_create_admission_refusal(output: Output, pool: &str, reason: &str) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("expected a JSON admission refusal ({error}): {output:?}"));
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["created"], false, "{report}");
    assert_eq!(report["pool_name"], pool, "{report}");
    for field in ["pool_guid", "attempted_pool_guid", "envelope_created_by_attempt"] {
        assert!(report.get(field).is_none(), "{report}");
    }
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(reason), "{report}");
    error.to_owned()
}
