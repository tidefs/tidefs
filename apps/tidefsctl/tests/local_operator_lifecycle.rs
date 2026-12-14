// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const KEY: &str = "TIDEFS_ROOT_AUTHENTICATION_KEY_HEX";

fn ctl() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
    command.env(KEY, "42".repeat(32));
    command
}

fn success(output: Output) -> Vec<u8> {
    assert!(output.status.success(), "{output:?}");
    output.stdout
}

fn json(command: &mut Command) -> Value {
    let stdout = success(command.arg("--json").output().unwrap());
    serde_json::from_slice(&stdout)
        .unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&stdout)))
}

fn ready_pool_status(name: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let output = ctl().args(["pool", "status", name, "--json"]).output().unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).expect("pool status JSON");
        if output.status.success() {
            return report;
        }
        assert!(report["kind"] == "owner_busy" && Instant::now() < deadline, "{output:?}");
        thread::sleep(Duration::from_millis(25));
    }
}

struct Pool<'a> {
    name: String,
    member: PathBuf,
    mount: PathBuf,
    temp: &'a Path,
    child: Option<Child>,
}

impl<'a> Pool<'a> {
    fn new(temp: &'a Path, suffix: &str) -> Self {
        let name = format!(
            "cli-{}-{suffix}",
            temp.file_name().unwrap().to_string_lossy()
        );
        let member = temp.join(format!("{suffix}.img"));
        let mount = temp.join(format!("{suffix}-mnt"));
        File::create(&member).unwrap().set_len(256 << 20).unwrap();
        Self {
            name,
            member,
            mount,
            temp,
            child: None,
        }
    }

    fn create(&self) -> Command {
        let mut command = ctl();
        command
            .args(["pool", "create", &self.name, "--file-devices", "--devices"])
            .arg(&self.member);
        command
    }

    fn export(&self) {
        success(ctl().args(["pool", "export", &self.name]).output().unwrap());
    }

    fn mount_again(&mut self, options: &[&str]) {
        self.mount_again_on(options, &[]);
    }

    fn mount_again_on(&mut self, options: &[&str], extra_members: &[&Path]) {
        self.mount_dataset_again(None, options, extra_members);
    }

    fn mount_dataset_again(
        &mut self,
        dataset: Option<&str>,
        options: &[&str],
        extra_members: &[&Path],
    ) {
        self.mount_dataset_again_from(dataset, options, extra_members, None);
    }

    fn mount_dataset_again_from(
        &mut self,
        dataset: Option<&str>,
        options: &[&str],
        extra_members: &[&Path],
        directory: Option<&Path>,
    ) {
        let log_path = self.start_mount_dataset(dataset, options, extra_members, directory);
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let status = ctl().args(["pool", "status", &self.name]).output().unwrap();
            if status.status.success() {
                return;
            }
            assert!(
                self.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                "mount with {options:?} exited: {}",
                fs::read_to_string(&log_path).unwrap(),
            );
            assert!(
                Instant::now() < deadline,
                "remount did not become ready: {status:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn start_mount_dataset(
        &mut self,
        dataset: Option<&str>,
        options: &[&str],
        extra_members: &[&Path],
        directory: Option<&Path>,
    ) -> PathBuf {
        let target =
            dataset.map_or_else(|| self.name.clone(), |name| format!("{}/{name}", self.name));
        if let Some(mut child) = self.child.take() {
            assert!(child.wait().unwrap().success());
        }
        fs::create_dir_all(&self.mount).unwrap();
        let log_path = self.temp.join("remount.log");
        let log = File::create(&log_path).unwrap();
        let mut command = ctl();
        if let Some(directory) = directory {
            command.current_dir(directory);
        }
        if dataset.is_none() && !options.contains(&"--background-scrub-interval")
        {
            command.args(["pool", "import", &target, "--foreground", "--exit-on-unmount", "--mountpoint"]);
        } else {
            command.args(["filesystem", "probe-selected-root", &target]);
        }
        self.child = Some(
            command.arg(&self.mount)
                .args(options)
                .arg("--devices")
                .arg(&self.member)
                .args(extra_members)
                .stdout(Stdio::from(log.try_clone().unwrap()))
                .stderr(Stdio::from(log))
                .spawn()
                .unwrap(),
        );
        log_path
    }
}

impl Drop for Pool<'_> {
    fn drop(&mut self) {
        let _ = ctl().args(["pool", "export", &self.name]).output();
        if let Some(mut child) = self.child.take() {
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        if Command::new("mountpoint")
            .arg("-q")
            .arg(&self.mount)
            .status()
            .is_ok_and(|status| status.success())
        {
            let result = Command::new("umount").arg(&self.mount).status();
            assert!(
                result.is_ok_and(|status| status.success()),
                "cannot unmount {}",
                self.mount.display()
            );
        }
        let _ = fs::remove_dir(&self.mount);
    }
}

#[test]
#[ignore = "requires /dev/fuse, strace, mount permissions, and writable TideFS runtime directories"]
fn background_import_refuses_a_same_name_pool_substituted_at_launch() {
    use std::os::unix::fs::symlink;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "launch-identity");
    let selected = json(pool.create().arg("--no-mount"));
    let replacement = work.path().join("replacement.img");
    File::create(&replacement).unwrap().set_len(256 << 20).unwrap();
    let other = json(ctl()
        .args(["pool", "create", &pool.name, "--no-mount", "--file-devices", "--devices"])
        .arg(&replacement));
    assert_ne!(selected["pool_guid"], other["pool_guid"]);
    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let before = [digest(&pool.member), digest(&replacement)];
    let path = work.path().join("selected");
    let next = work.path().join("next");
    symlink(&pool.member, &path).unwrap();
    symlink(&replacement, &next).unwrap();

    // The launcher prepares this directory after scanning the member. Delay
    // exec so the foreground child starts only after the path is substituted.
    let trace = work.path().join("launch.trace");
    let mut child = Command::new("strace")
        .args(["--kill-on-exit", "-f", "-e", "trace=execve", "-e", "inject=execve:delay_enter=2s", "-o"])
        .arg(&trace).arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "import", &pool.name, "--json", "--mountpoint"])
        .arg(&pool.mount).arg("--devices").arg(&path).env(KEY, "42".repeat(32))
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !pool.mount.is_dir() {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let result = child.wait_with_output().unwrap();
            panic!("launcher did not prepare a mountpoint: {result:?}");
        }
        thread::sleep(Duration::from_millis(5));
    }
    fs::rename(&next, &path).unwrap();
    let moved_mountpoint = work.path().join("moved-mountpoint");
    fs::rename(&pool.mount, &moved_mountpoint).unwrap();
    fs::create_dir(&pool.mount).unwrap();
    use std::os::unix::fs::MetadataExt;
    let replacement_inode = fs::metadata(&pool.mount).unwrap().ino();
    let refused = child.wait_with_output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["pool_uuid"], selected["pool_guid"].as_str().unwrap().replace('-', ""));
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    let (_, log) = error.rsplit_once("; log: ").expect("launched child log");
    let log = fs::read_to_string(log).unwrap();
    assert_eq!([digest(&pool.member), digest(&replacement)], before, "substituted Pool was written: {log}");
    assert!(log.contains("selected Pool UUID") && log.contains("differs from opened Pool UUID"), "{log}");
    assert_eq!(fs::metadata(&pool.mount).map(|metadata| metadata.ino()).ok(),
        Some(replacement_inode), "failed launch removed the replacement mountpoint");
    for metadata in [selected, other] {
        let uuid = metadata["pool_guid"].as_str().unwrap().replace('-', "");
        assert!(!Path::new("/run/tidefs/import").join(uuid).exists());
    }

    let mounted = json(ctl().args(["pool", "import", &pool.name, "--mountpoint"])
        .arg(&pool.mount).arg("--devices").arg(&pool.member));
    assert_eq!(mounted["state"], "Active");
    assert!(pool.mount.is_dir());
    pool.export();

    let refused = ctl().args(["pool", "import", &pool.name, "--json", "--devices"])
        .arg(&pool.member).env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    let error = report["error"].as_str().unwrap();
    let (_, log) = error.rsplit_once("; log: ").expect("launched child log");
    let log = Path::new(log);
    let diagnostic = fs::read_to_string(log).unwrap();
    assert!(diagnostic.contains("root authentication code does not validate root commit"), "{diagnostic}");
    assert!(!log.parent().unwrap().join("root").exists(), "private mountpoint was not cleaned up");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn background_import_reports_invalid_key_before_launch() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "import-key");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let manifest = Path::new("/run/tidefs/pools").join(&uuid).join("owner.json");
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let import = || {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member);
        command
    };
    for (key, error) in [(None, "missing root authentication key"), (Some("not-a-key"), "invalid root authentication key")] {
        for read_only in [None, Some("--read-only")] {
            let mut command = import();
            command.arg("--json").args(read_only).arg("--mountpoint").arg(&pool.mount);
            match key {
                Some(key) => { command.env(KEY, key); }
                None => { command.env_remove(KEY); }
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["pool_uuid"], uuid, "{report}");
            assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
            let diagnostic = report["error"].as_str().unwrap();
            assert!(diagnostic.contains(error) && diagnostic.contains(KEY), "{report}");
            assert!(!diagnostic.contains("; log: ") && !diagnostic.contains("not-a-key"), "{report}");
            assert!(!pool.mount.exists() && !claim.exists() && !manifest.exists());
            assert_eq!(digest(), before);
        }
    }

    let mounted = json(import().arg("--mountpoint").arg(&pool.mount));
    assert_eq!(mounted["already_owned"], false);
    let reused = json(import().env_remove(KEY));
    assert_eq!(reused["already_owned"], true);
    assert_eq!(reused["pid"], mounted["pid"]);
    pool.export();
}

#[test]
#[ignore = "requires /dev/full and writable TideFS runtime directories"]
fn background_import_keeps_the_refusal_when_json_stdout_fails() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "import-refusal-output");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let manifest = Path::new("/run/tidefs/pools").join(&uuid).join("owner.json");
    let blank = work.path().join("blank.img");
    File::create_new(&blank).unwrap().set_len(64 << 20).unwrap();
    let digest = |path: &Path| {
        blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize()
    };
    let before = (digest(&pool.member), digest(&blank));
    for (member, expected_uuid, reason) in [
        (&blank, None, "no label"),
        (&pool.member, Some(uuid.as_str()), "missing root authentication key"),
    ] {
        let import = || {
            let mut command = ctl();
            command.args(["pool", "import", &pool.name, "--json", "--no-mount", "--devices"])
                .arg(member).env_remove(KEY);
            command
        };
        let healthy = import().output().unwrap();
        assert_eq!(healthy.status.code(), Some(1), "{healthy:?}");
        assert!(healthy.stderr.is_empty(), "{healthy:?}");
        let report: Value = serde_json::from_slice(&healthy.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["command"], "pool import", "{report}");
        assert_eq!(report["pool_name"], pool.name, "{report}");
        assert_eq!(report.get("pool_uuid").map(|value| value.as_str().unwrap()), expected_uuid, "{report}");
        assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(reason), "{report}");

        let full = File::options().write(true).open("/dev/full").unwrap();
        let failed = import().stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(error), "{stderr}");
        assert!(stderr.contains("failed to write JSON refusal to stdout") && stderr.contains("No space left on device"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert!(!claim.exists() && !manifest.exists());
        assert_eq!((digest(&pool.member), digest(&blank)), before);
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn background_import_identifies_members_without_selected_labels() {
    use std::os::unix::fs::FileExt;
    use tidefs_types_pool_label_core::{POOL_LABEL_SIZE, POOL_LABEL_V1_CHECKSUM_OFFSET};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "import-member-diagnostic");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let blank = work.path().join("blank\nmember.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let damaged = work.path().join("damaged.img");
    let size = fs::copy(&pool.member, &damaged).unwrap();
    let file = File::options().read(true).write(true).open(&damaged).unwrap();
    for label in [0, size - POOL_LABEL_SIZE as u64] {
        let checksum = label + POOL_LABEL_V1_CHECKSUM_OFFSET as u64;
        let mut byte = [0];
        file.read_exact_at(&mut byte, checksum).unwrap();
        byte[0] ^= 1;
        file.write_all_at(&byte, checksum).unwrap();
    }
    file.sync_all().unwrap();

    let fingerprint = |path: &Path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let before = fingerprint(&pool.member);
    let damaged_before = fingerprint(&damaged);
    let blank_before = fingerprint(&blank);
    let import = |devices: &[&Path]| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--devices"]).args(devices);
        command
    };
    let refuse = |command: &mut Command, machine: bool, expect_damaged: bool| {
        if machine {
            command.arg("--json");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let diagnostic = if machine {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
            report["error"].as_str().unwrap().to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            String::from_utf8(output.stderr).unwrap()
        };
        assert!(diagnostic.contains(&format!("{blank:?}: no label")), "{diagnostic}");
        if expect_damaged {
            assert!(diagnostic.contains(&format!("{damaged:?}: invalid TideFS label at offset 0")), "{diagnostic}");
        }
        assert!(!diagnostic.contains("; log: "), "{diagnostic}");
    };

    refuse(import(&[&blank]).arg("--mountpoint").arg(&pool.mount), true, false);
    refuse(import(&[&pool.member, &blank, &damaged]).arg("--mountpoint").arg(&pool.mount), true, true);
    assert!(!pool.mount.exists() && !claim.exists());
    assert_eq!(fingerprint(&pool.member), before);

    let owned = json(import(&[&pool.member]).arg("--no-mount"));
    let held = fs::read(&claim).unwrap();
    refuse(import(&[&damaged, &blank, &pool.member]).arg("--no-mount"), false, true);
    assert_eq!(fs::read(&claim).unwrap(), held);
    let reused = json(import(&[&pool.member]).arg("--no-mount"));
    assert_eq!(reused["pid"], owned["pid"]);
    assert_eq!(reused["already_owned"], true);
    assert_eq!(fingerprint(&blank), blank_before);
    assert_eq!(fingerprint(&damaged), damaged_before);
    pool.export();
}

#[cfg(all(feature = "virtiofs", target_endian = "little"))]
#[test]
#[ignore = "requires strace to simulate a missing local process identity"]
fn filesystem_guest_checks_local_identity_before_receiving_handoff() {
    let args = [
        "filesystem",
        "guest",
        "tank/fs",
        "--vmm-pid",
        "1",
        "--guest-base",
        "0",
        "--ram-bytes",
        "4096",
        "--devices",
        "/dev/null",
    ];
    let denied = Command::new("strace")
        .args(["-qq", "-e", "trace=getpid", "-e", "inject=getpid:retval=0"])
        .arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(denied.status.code(), Some(1), "{denied:?}");
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        stderr.contains("requires a local process identity"),
        "{denied:?}"
    );
    assert!(!stderr.contains("receive VMM handoff"), "{denied:?}");

    let local = ctl().args(args).stdin(Stdio::null()).output().unwrap();
    assert_eq!(local.status.code(), Some(1), "{local:?}");
    assert!(
        String::from_utf8_lossy(&local.stderr).contains("receive VMM handoff"),
        "{local:?}"
    );
}

fn copy_member_with_pool_name(member: &Path, replacement: &Path, other: &str) {
    copy_member_with_label_edit(member, replacement, |label| {
        label.pool_name.fill(0);
        label.pool_name[..other.len()].copy_from_slice(other.as_bytes());
        label.pool_name_len = other.len() as u16;
    });
}

fn copy_member_with_label_edit(
    member: &Path,
    replacement: &Path,
    edit: impl Fn(&mut tidefs_types_pool_label_core::PoolLabelV1),
) {
    use std::os::unix::fs::FileExt;
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions, seal_label_with_all_extensions,
        POOL_LABEL_SIZE,
    };

    fs::copy(member, replacement).unwrap();
    let file = File::options().read(true).write(true).open(replacement).unwrap();
    let mut bytes = vec![0; POOL_LABEL_SIZE];
    let mut edited = vec![0; POOL_LABEL_SIZE];
    for offset in [0, file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64] {
        file.read_exact_at(&mut bytes, offset).unwrap();
        let mut label = decode_label(&bytes).unwrap();
        let layout = decode_device_layout_v1_bytes(&bytes).unwrap();
        let roster = decode_topology_roster_v1(&bytes).unwrap().map(|roster| {
            (0..roster.len()).map(|index| roster.member_guid(index).unwrap()).collect::<Vec<_>>()
        });
        let lifecycle = decode_pool_lifecycle_v1(&bytes).unwrap();
        edit(&mut label);
        let sealed = seal_label_with_all_extensions(label, layout.as_ref(), roster.as_deref(), lifecycle).unwrap();
        encode_label_with_all_extensions(&sealed, layout.as_ref(), roster.as_deref(), lifecycle, &mut edited).unwrap();
        file.write_all_at(&edited, offset).unwrap();
    }
    file.sync_all().unwrap();
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires strace and writable TideFS runtime directories"]
fn block_guest_refuses_a_same_uuid_member_renamed_before_custody() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use tidefs_types_pool_label_core::POOL_LABEL_SIZE;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "guest-name");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let target = format!("{}/guest", pool.name);
    success(ctl().args(["volume", "create", &target, "--size", "8MiB", "--devices"])
        .arg(&pool.member).output().unwrap());

    let replacement = work.path().join("renamed.img");
    let original = work.path().join("original.img");
    fs::hard_link(&pool.member, &original).unwrap();
    let other = "renamed-guest-pool";
    copy_member_with_pool_name(&pool.member, &replacement, other);
    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let original_digest = digest(&original);
    let replacement_digest = digest(&replacement);

    let sockets = work.path().join("sockets");
    fs::create_dir(&sockets).unwrap();
    fs::set_permissions(&sockets, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = sockets.join("guest.sock");
    let trace = work.path().join("guest-name.trace");
    // Let both discovery scans and the agreement read see the original.
    // Delay the agreement descriptor's close, then substitute before the
    // retained read/write open. Occupy the socket late so a regressed guest
    // reports reservation, rather than hanging in accept or modifying media.
    let mut child = Command::new("timeout")
        .args(["--kill-after=2s", "9s", "strace", "--kill-on-exit", "-f", "-P"])
        .arg(&pool.member)
        .args(["-e", "trace=openat,read,close", "-e", "inject=close:delay_enter=2s:when=3", "-o"])
        .arg(&trace).arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["block", "guest", &target, "--devices"]).arg(&pool.member)
        .arg("--socket").arg(&socket).env(KEY, "42".repeat(32))
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let full_label = format!(", {POOL_LABEL_SIZE}) = {POOL_LABEL_SIZE}");
    while !fs::read_to_string(&trace).is_ok_and(|log| {
        // Discovery reads each copy in header and extension chunks. The first
        // full-label read is the agreement descriptor whose close is delayed.
        log.lines().any(|row| row.contains("read(") && row.contains(&full_label))
    }) {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            panic!("guest did not read the original agreement label: {:?}; trace: {}",
                child.wait_with_output().unwrap(), fs::read_to_string(&trace).unwrap_or_default());
        }
        thread::sleep(Duration::from_millis(5));
    }
    let collision = UnixListener::bind(&socket).unwrap();
    fs::rename(&replacement, &pool.member).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let reason = String::from_utf8_lossy(&output.stderr);
    let expected = format!("opened member {} belongs to Pool {other:?}, not {:?}", pool.member.display(), pool.name);
    assert!(reason.contains(&expected), "{output:?}");
    assert!(!claim.exists(), "name refusal left the import claim: {output:?}");
    assert!(socket.exists(), "name refusal removed the other listener");
    assert_eq!(digest(&original), original_digest);
    assert_eq!(digest(&pool.member), replacement_digest);
    drop(collision);
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires strace and writable TideFS runtime directories"]
fn block_guest_reserves_its_socket_before_writable_pool_activation() {
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::UNIX_EPOCH;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "guest-socket");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let target = format!("{}/guest", pool.name);
    success(
        ctl()
            .args(["volume", "create", &target, "--size", "8MiB", "--devices"])
            .arg(&pool.member)
            .output()
            .unwrap(),
    );

    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(86_400))
        .unwrap();
    let state = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new()
            .update_reader(file)
            .unwrap()
            .finalize();
        (digest, modified)
    };
    let before = state();
    let sockets = work.path().join("sockets");
    fs::create_dir(&sockets).unwrap();
    fs::set_permissions(&sockets, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = sockets.join("guest.sock");
    let trace = work.path().join("guest.trace");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let blocked = work.path().join("blocked");
    File::create_new(&blocked).unwrap();
    let metadata = blocked.join("tidefs-offline-pools").join(&uuid);
    let refusal = ctl()
        .args(["block", "guest", &target, "--devices"])
        .arg(&pool.member)
        .arg("--socket")
        .arg(&socket)
        .env("TMPDIR", &blocked)
        .output()
        .unwrap();
    assert_eq!(refusal.status.code(), Some(1), "{refusal:?}");
    assert!(refusal.stdout.is_empty(), "{refusal:?}");
    let error = String::from_utf8_lossy(&refusal.stderr);
    let prefix = format!("tidefsctl block guest: cannot create offline pool metadata dir {}: ", metadata.display());
    assert!(error.starts_with(&prefix), "{refusal:?}");
    assert!(!socket.exists());
    assert_eq!(state(), before);
    assert!(!claim.exists(), "metadata refusal retained the import claim: {}", claim.display());
    let mut child = Command::new("strace")
        .args([
            "--kill-on-exit",
            "-f",
            "-e",
            "trace=flock,bind",
            "-e",
            "inject=flock:delay_enter=3s:when=1",
            "-o",
        ])
        .arg(&trace)
        .arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["block", "guest", &target, "--devices"])
        .arg(&pool.member)
        .arg("--socket")
        .arg(&socket)
        .env(KEY, "42".repeat(32))
        .env("TMPDIR", work.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_secs(1));
    if let Some(status) = child.try_wait().unwrap() {
        let mut stdout = String::new();
        let mut stderr = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        let trace = fs::read_to_string(&trace).unwrap_or_default();
        panic!("guest exited before the delayed claim: {status}; stdout={stdout:?}; stderr={stderr:?}; trace={trace:?}");
    }
    let collision = UnixListener::bind(&socket).unwrap();
    let output = child.wait_with_output().unwrap();
    drop(collision);
    assert!(
        !output.status.success(),
        "late socket collision did not refuse"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Address already in use"),
        "unexpected guest refusal: {output:?}"
    );
    let trace = fs::read_to_string(trace).unwrap();
    assert!(
        trace.contains("flock("),
        "claim injection did not run: {trace}"
    );
    assert!(
        trace.contains("bind(") && trace.contains("EADDRINUSE"),
        "guest did not reach its final socket bind: {trace}"
    );
    assert_eq!(
        state(),
        before,
        "late socket refusal changed the Pool member"
    );
    assert!(socket.exists(), "refusal removed the other listener's name");
    assert!(!claim.exists(), "refusal retained the import claim");

    fs::remove_file(&socket).unwrap();
    pool.child = Some(
        ctl()
            .args(["block", "guest", &target, "--devices"])
            .arg(&pool.member)
            .arg("--socket")
            .arg(&socket)
            .env("TMPDIR", work.path())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut peer = loop {
        match UnixStream::connect(&socket) {
            Ok(peer) => break peer,
            Err(error) if Instant::now() < deadline => {
                assert!(
                    pool.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                    "guest exited while waiting for its socket: {error}"
                );
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("guest socket did not come up: {error}"),
        }
    };
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    // GET_FEATURES on the control connection is only answered by the ready backend.
    let request = [1u32, 1, 0].map(u32::to_le_bytes).concat();
    peer.write_all(&request).unwrap();
    let mut reply = [0; 20];
    peer.read_exact(&mut reply).unwrap();
    assert_eq!(reply[..12], [1u32, 5, 8].map(u32::to_le_bytes).concat());
    drop(peer);
    assert!(pool.child.as_mut().unwrap().wait().unwrap().success());
    assert!(!socket.exists());
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn background_import_waits_for_provider_custody_after_owner_loss() {
    use rustix::fs::{flock, FlockOperation};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::ExitStatusExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "background-recovery");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    pool.mount_again(&[]);
    let witness = pool.mount.join("synced");
    let payload: Vec<u8> = (0..256 * 1024 + 171).map(|i| (i % 251) as u8).collect();
    fs::write(&witness, &payload).unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();

    let provider = File::open(&claim).unwrap();
    flock(&provider, FlockOperation::NonBlockingLockShared).unwrap();
    let old_inode = provider.metadata().unwrap().ino();
    let old_record = fs::read(&claim).unwrap();
    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    success(Command::new("umount").arg(&pool.mount).output().unwrap());

    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let before = digest();
    let import = |read_only| {
        let mut cmd = ctl();
        cmd.args(["pool", "import", &pool.name, "--json", "--mountpoint"]).arg(&pool.mount);
        if read_only {
            cmd.arg("--read-only");
        }
        cmd.arg("--devices").arg(&pool.member).output().unwrap()
    };
    let refusals = [false, true].map(|read_only| {
        let output = import(read_only);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(fs::metadata(&claim).unwrap().ino(), old_inode);
        assert_eq!(fs::read(&claim).unwrap(), old_record);
        assert_eq!(digest(), before);
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    });
    drop(provider);

    let recovered = import(true);
    assert!(recovered.status.success(), "background recovery after provider release: {recovered:?}");
    let recovered: Value = serde_json::from_slice(&recovered.stdout).unwrap();
    assert_eq!(recovered["pool_uuid"], uuid, "{recovered}");
    assert_ne!(fs::metadata(&claim).unwrap().ino(), old_inode);
    assert_eq!(fs::read(&witness).unwrap(), payload);
    pool.export();
    assert!(!claim.exists());
    assert_eq!(digest(), before);

    for refusal in refusals {
        let error = refusal["error"].as_str().unwrap();
        let (_, log) = error.rsplit_once("; log: ").expect("launched child log");
        let log = fs::read_to_string(log).unwrap();
        assert!(log.contains("delegated member I/O in flight"), "{log}");
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn foreground_import_checks_selected_pool_states_before_runtime_setup() {
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-pool-states");
    let peer = work.path().join("mirror.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let created = json(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"]));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let runtime = Path::new("/run/tidefs/pools").join(&uuid);
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    assert!(!runtime.exists() && !claim.exists());

    let active = work.path().join("active-member.img");
    copy_member_with_label_edit(&peer, &active, |label| {
        assert_eq!(label.pool_state, PoolState::Exported);
        label.pool_state = PoolState::Active;
    });
    let digest = |path: &Path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let members = [pool.member.as_path(), peer.as_path(), active.as_path()];
    let before = members.map(digest);
    for paths in [[&pool.member, &active], [&active, &pool.member]] {
        let output = Command::new("timeout").args(["--kill-after=2s", "8s"])
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "import", &pool.name, "--foreground", "--no-mount", "--devices"])
            .args(paths).env(KEY, "42".repeat(32)).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!runtime.exists(), "conflicting Pool states created {}: {output:?}", runtime.display());
        assert!(!claim.exists() && output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        for expected in ["pool_state", "ACTIVE", "EXPORTED"] {
            assert!(error.contains(expected), "{output:?}");
        }
    }
    assert_eq!(members.map(digest), before);
    let imported = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .args([&pool.member, &peer]));
    assert_eq!(imported["pool_uuid"], uuid, "{imported}");
    pool.export();
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn foreground_import_checks_selected_commit_groups_before_runtime_setup() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-commit-groups");
    let peer = work.path().join("mirror.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let created = json(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"]));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let runtime = Path::new("/run/tidefs/pools").join(&uuid);
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    assert!(!runtime.exists() && !claim.exists());

    let altered = work.path().join("different-group.img");
    copy_member_with_label_edit(&peer, &altered, |label| {
        label.commit_group = label.commit_group.checked_add(1).unwrap();
    });
    let digest = |path: &Path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let members = [pool.member.as_path(), peer.as_path(), altered.as_path()];
    let before = members.map(digest);
    for paths in [[&pool.member, &altered], [&altered, &pool.member]] {
        let output = Command::new("timeout").args(["--kill-after=2s", "8s"])
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "import", &pool.name, "--foreground", "--no-mount", "--devices"])
            .args(paths).env(KEY, "42".repeat(32)).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!runtime.exists(), "mismatched transaction groups created {}: {output:?}", runtime.display());
        assert!(!claim.exists() && output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("committed transaction group: stale committed root"), "{output:?}");
    }
    assert_eq!(members.map(digest), before);
    let imported = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .args([&pool.member, &peer]));
    assert_eq!(imported["pool_uuid"], uuid, "{imported}");
    pool.export();
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn foreground_import_checks_root_extent_before_runtime_setup() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-root-extent");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let runtime = Path::new("/run/tidefs/pools").join(&uuid);
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    assert!(!runtime.exists() && !claim.exists());

    let altered = work.path().join("extent-outside-system-area.img");
    copy_member_with_label_edit(&pool.member, &altered, |label| {
        assert_ne!(label.system_area_size, 0);
        label.system_area_pointer = label.device_capacity_bytes;
    });
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&altered).unwrap()).unwrap().finalize()
    };
    let before = digest();
    for read_only in [Some("--read-only"), None] {
        let output = Command::new("timeout").args(["--kill-after=2s", "8s"])
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "import", &pool.name, "--foreground", "--no-mount"])
            .args(read_only).arg("--devices").arg(&altered)
            .env(KEY, "42".repeat(32)).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!runtime.exists(), "invalid extent created {}: {output:?}", runtime.display());
        assert!(!claim.exists(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(altered.to_str().unwrap()), "{output:?}");
        assert!(error.contains("committed-root extent lies outside DeviceLayoutV1 system area"), "{output:?}");
        assert_eq!(digest(), before);
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn foreground_import_checks_label_features_before_runtime_setup() {
    use tidefs_types_pool_label_core::features::ENCRYPTION_INCOMPAT;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-features");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let runtime = Path::new("/run/tidefs/pools").join(&uuid);
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    assert!(!runtime.exists() && !claim.exists());
    let altered = work.path().join("altered.img");
    let digest = |path: &Path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let original = digest(&pool.member);
    for (flag, read_only, reason) in [
        (1 << 63, None, "unsupported feature flags 0x8000000000000000"),
        (ENCRYPTION_INCOMPAT, Some("--read-only"), "device-level encryption is not supported on mounted filesystems"),
    ] {
        copy_member_with_label_edit(&pool.member, &altered, |label| label.features_incompat |= flag);
        let before = digest(&altered);
        let output = Command::new("timeout").args(["--kill-after=2s", "8s"])
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "import", &pool.name, "--foreground", "--no-mount"])
            .args(read_only).arg("--devices").arg(&altered)
            .env(KEY, "42".repeat(32)).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!runtime.exists(), "invalid feature created {}: {output:?}", runtime.display());
        assert!(!claim.exists(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        assert_eq!(digest(&altered), before);
        assert_eq!(digest(&pool.member), original);
    }
    let imported = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    assert_eq!(imported["pool_uuid"], uuid, "{imported}");
    pool.export();
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn foreground_import_refuses_unused_paths_before_runtime_setup() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-unused");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let runtime = Path::new("/run/tidefs/pools").join(&uuid);
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    assert!(!runtime.exists() && !claim.exists());
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let digest = || [&pool.member, &blank].map(|path| {
        blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize()
    });
    let before = digest();
    for read_only in [None, Some("--read-only")] {
        let output = Command::new("timeout").args(["--kill-after=2s", "8s"])
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "import", &pool.name, "--foreground", "--no-mount"])
            .args(read_only).arg("--devices").args([&pool.member, &blank])
            .env(KEY, "42".repeat(32)).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!runtime.exists(), "invalid input created {}: {output:?}", runtime.display());
        assert!(!claim.exists(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("every supplied device to be a selected Pool member")
            && error.contains(blank.to_str().unwrap()), "{output:?}");
        assert_eq!(digest(), before);
    }
    let imported = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    assert_eq!(imported["pool_uuid"], uuid, "{imported}");
    pool.export();
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn foreground_import_refuses_a_fifo_at_the_label_agreement_reopen() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "fifo-import");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let original = work.path().join("original.img");
    fs::hard_link(&pool.member, &original).unwrap();
    let replacement = work.path().join("replacement");
    success(Command::new("mkfifo").arg(&replacement).output().unwrap());
    let digest = || blake3::Hasher::new().update_reader(File::open(&original).unwrap()).unwrap().finalize();
    let before = digest();

    // Both label scans seek to the end of the member they already opened.
    // Delay the second close so the next open sees the replacement.
    let trace = work.path().join("probe.trace");
    let mut child = Command::new("strace")
        .args(["--kill-on-exit", "-f", "-P"]).arg(&pool.member)
        .args(["-e", "trace=lseek,close", "-e", "inject=close:delay_enter=2s:when=2", "-o"])
        .arg(&trace).arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "import", &pool.name, "--foreground", "--no-mount", "--devices"])
        .arg(&pool.member).env(KEY, "42".repeat(32))
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !fs::read_to_string(&trace).is_ok_and(|log| {
        log.lines().filter(|row| row.contains("lseek(") && row.contains("SEEK_END)")).count() >= 2
    }) {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            panic!("import did not open the member for both label scans: {:?}", child.wait_with_output().unwrap());
        }
        thread::sleep(Duration::from_millis(5));
    }
    if let Err(error) = fs::rename(&replacement, &pool.member) {
        let _ = child.kill();
        let _ = child.wait();
        panic!("substitute the import member: {error}");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut blocked = false;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            blocked = true;
            child.kill().unwrap();
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!claim.exists(), "{output:?}; trace: {}", fs::read_to_string(&trace).unwrap());
    assert_eq!(digest(), before);
    assert!(!blocked, "label-agreement open blocked on the FIFO: {output:?}");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostic.contains("pool import failed") && diagnostic.contains("not a block device or regular file"), "{output:?}");

    fs::rename(&original, &pool.member).unwrap();
    let imported = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    pool.export();
    assert_eq!(imported["state"], "Active", "{imported}");
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn foreground_import_refuses_a_fifo_at_the_writable_member_open() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "fifo-writer");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let original = work.path().join("original.img");
    fs::hard_link(&pool.member, &original).unwrap();
    let replacement = work.path().join("replacement");
    success(Command::new("mkfifo").arg(&replacement).output().unwrap());
    let digest = || blake3::Hasher::new().update_reader(File::open(&original).unwrap()).unwrap().finalize();
    let before = digest();

    // The third read-only open checks agreement after two label scans.
    // Delay its close, then substitute the path before the retained write open.
    let trace = work.path().join("writer.trace");
    let mut child = Command::new("strace")
        .args(["--kill-on-exit", "-f", "-P"]).arg(&pool.member)
        .arg("-P").arg(&claim)
        .args(["-e", "trace=open,openat,read,lseek,close,rename,renameat,renameat2", "-e", "inject=close:delay_enter=2s:when=3", "-o"])
        .arg(&trace).arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["pool", "import", &pool.name, "--foreground", "--no-mount", "--devices"])
        .arg(&pool.member).env(KEY, "42".repeat(32))
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let agreement_read = format!(", {0}) = {0}", tidefs_types_pool_label_core::POOL_LABEL_SIZE);
    while !fs::read_to_string(&trace).is_ok_and(|log| {
        log.lines().any(|row| row.contains("read(") && row.contains(&agreement_read))
    }) {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            panic!("import did not read the agreement label: {:?}; trace: {}",
                child.wait_with_output().unwrap(), fs::read_to_string(&trace).unwrap_or_default());
        }
        thread::sleep(Duration::from_millis(5));
    }
    if let Err(error) = fs::rename(&replacement, &pool.member) {
        let _ = child.kill();
        let _ = child.wait();
        panic!("substitute the writable member: {error}");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    let trace = fs::read_to_string(trace).unwrap();
    assert!(!claim.exists(), "{output:?}; trace: {trace}");
    assert_eq!(digest(), before);
    assert_eq!(output.status.code(), Some(1), "{output:?}; trace: {trace}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("not a block device or regular file"),
        "{output:?}; trace: {trace}"
    );
    assert!(!trace.contains(&uuid), "attempted to open an import claim: {trace}");
    assert!(!trace.contains("ESPIPE"), "attempted label I/O on the FIFO: {trace}");

    fs::rename(&original, &pool.member).unwrap();
    let imported = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    assert_eq!(imported["state"], "Active", "{imported}");
    pool.export();
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn foreground_import_refuses_a_renamed_retained_member() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-name");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let import = || {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member);
        command
    };
    assert_eq!(json(&mut import())["state"], "Active");
    pool.export();

    let original = work.path().join("original.img");
    fs::hard_link(&pool.member, &original).unwrap();
    let renamed = work.path().join("renamed.img");
    let other = "renamed-foreground-pool";
    copy_member_with_pool_name(&original, &renamed, other);
    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let original_digest = digest(&original);
    let renamed_digest = digest(&renamed);
    let replacement = work.path().join("replacement.img");
    let trace = work.path().join("foreground-name.trace");
    let label_size = tidefs_types_pool_label_core::POOL_LABEL_SIZE;
    let full_label = format!(", {label_size}) = {label_size}");
    let expected = format!("opened member {} belongs to Pool {other:?}, not {:?}", pool.member.display(), pool.name);
    for read_only in [None, Some("--read-only")] {
        fs::hard_link(&renamed, &replacement).unwrap();
        File::create(&trace).unwrap();
        // Both discovery scans and label agreement read the original. The
        // retained open after the delayed close sees the renamed member.
        let mut child = Command::new("timeout")
            .args(["--kill-after=2s", "9s", "strace", "--kill-on-exit", "-f", "-P"]).arg(&pool.member)
            .args(["-e", "trace=openat,read,close", "-e", "inject=close:delay_enter=2s:when=3", "-o"]).arg(&trace)
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "import", &pool.name, "--foreground", "--no-mount", "--devices"]).arg(&pool.member)
            .args(read_only).env(KEY, "42".repeat(32))
            .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fs::read_to_string(&trace).is_ok_and(|log| {
            log.lines().any(|row| row.contains("read(") && row.contains(&full_label))
        }) {
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                panic!("import did not read the original agreement label: {:?}; trace: {}",
                    child.wait_with_output().unwrap(), fs::read_to_string(&trace).unwrap_or_default());
            }
            thread::sleep(Duration::from_millis(5));
        }
        if let Err(error) = fs::rename(&replacement, &pool.member) {
            let output = child.wait_with_output().unwrap();
            panic!("substitute the retained member: {error}: {output:?}");
        }
        let output = child.wait_with_output().unwrap();
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains(&expected), "{output:?}");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("import claim acquired"), "{output:?}");
        assert!(!claim.exists(), "{output:?}");
        assert_eq!(digest(&original), original_digest);
        assert_eq!(digest(&renamed), renamed_digest);
        fs::hard_link(&original, &replacement).unwrap();
        fs::rename(&replacement, &pool.member).unwrap();
    }
    let reopened = json(&mut import().arg("--read-only"));
    assert_eq!(reopened["pool_uuid"], uuid);
    pool.export();
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn foreground_import_refuses_short_members_before_claiming_the_pool() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-short");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let runtime = Path::new("/run/tidefs/pools").join(&uuid);
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(&uuid);
    assert!(!runtime.exists() && !claim.exists());
    let short = work.path().join("short-member.img");
    let full_size = fs::copy(&pool.member, &short).unwrap();
    let short_size = full_size / 2;
    File::options().write(true).open(&short).unwrap().set_len(short_size).unwrap();
    let digest = || blake3::Hasher::new().update_reader(File::open(&short).unwrap()).unwrap().finalize();
    let before = digest();
    let expected_error = format!("member has {short_size} bytes, label declares {full_size}");
    for read_only in [None, Some("--read-only")] {
        let trace_path = work.path().join("short-import.trace");
        let output = Command::new("timeout").args(["--kill-after=2s", "8s", "strace", "--kill-on-exit", "-f", "-P"])
            .arg(lock_dir).arg("-P").arg(&claim).args(["-e", "trace=%file", "-o"]).arg(&trace_path)
            .arg(env!("CARGO_BIN_EXE_tidefsctl")).args(["pool", "import", &pool.name, "--foreground", "--no-mount"])
            .args(read_only).arg("--devices").arg(&short).env(KEY, "42".repeat(32)).output().unwrap();
        let trace = fs::read_to_string(trace_path).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}; trace: {trace}");
        assert!(!runtime.exists(), "short member created {}: {output:?}", runtime.display());
        assert!(!trace.contains("/run/tidefs/import"), "touched import custody: {output:?}; trace: {trace}");
        assert!(!claim.exists(), "{output:?}; trace: {trace}");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains(short.to_str().unwrap()) && diagnostic.contains(&expected_error), "{output:?}");
        assert_eq!(digest(), before);
    }

    let output = ctl().args(["pool", "import", &pool.name, "--no-mount", "--json", "--devices"])
        .arg(&short).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["pool_uuid"], uuid, "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(short.to_str().unwrap()) && error.contains(&expected_error), "{report}");
    assert!(!error.contains("; log: ") && !runtime.exists() && !claim.exists(), "{report}");
    assert_eq!(digest(), before);

    let imported = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    assert_eq!(imported["pool_uuid"], uuid);
    assert_eq!(imported["state"], "Active");
    pool.export();
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires Linux FUSE, strace and writable TideFS runtime directories"]
fn foreground_import_checks_key_before_claiming_the_pool() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-key");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(&uuid);
    let runtime = Path::new("/run/tidefs/pools").join(&uuid);
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    for (key, diagnostic) in [(None, "missing root authentication key"), (Some("not-a-key"), "invalid root authentication key")] {
        for read_only in [None, Some("--read-only")] {
            let trace_path = work.path().join("claim.trace");
            let mut command = Command::new("timeout");
            command.args(["--kill-after=2s", "8s", "strace", "--kill-on-exit", "-f", "-P"])
                .arg(lock_dir).arg("-P").arg(&claim).args(["-e", "trace=%file", "-o"]).arg(&trace_path)
                .arg(env!("CARGO_BIN_EXE_tidefsctl")).args(["pool", "import", &pool.name, "--foreground", "--no-mount"])
                .args(read_only).arg("--devices").arg(&pool.member);
            match key {
                Some(key) => { command.env(KEY, key); }
                None => { command.env_remove(KEY); }
            }
            let output = command.output().unwrap();
            let trace = fs::read_to_string(trace_path).unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{output:?}; trace: {trace}");
            assert!(error.contains(diagnostic) && !error.contains("not-a-key"), "{output:?}");
            assert!(!trace.contains("/run/tidefs/import"), "touched import custody: {output:?}; trace: {trace}");
            assert!(!runtime.exists() && !claim.exists(), "{output:?}; trace: {trace}");
            assert_eq!(digest(), before);
        }
    }

    let imported = json(ctl().args(["pool", "import", &pool.name, "--mountpoint"]).arg(&pool.mount)
        .arg("--devices").arg(&pool.member));
    assert_eq!(imported["pool_uuid"], uuid);
    pool.export();
    let before = digest();
    let wrong = ctl().args(["pool", "import", &pool.name, "--foreground", "--read-only", "--no-mount", "--devices"])
        .arg(&pool.member).env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(wrong.status.code(), Some(1), "{wrong:?}");
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("root authentication code does not validate root commit"), "{wrong:?}");
    let progress = String::from_utf8(wrong.stdout).unwrap();
    assert!(progress.lines().any(|line| line == "preparing Pool owner without mounting a filesystem"), "{progress}");
    assert!(!progress.contains("mounting pool at"), "{progress}");
    assert!(progress.contains("import claim acquired; starting owner"), "{progress}");
    assert!(!claim.exists());
    assert_eq!(digest(), before);
}

#[test]
fn foreground_import_checks_mountpoint_bytes_before_member_discovery() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let work = tempfile::tempdir().unwrap();
    let invalid = work.path().join(OsStr::from_bytes(b"mount-\xff"));
    let exact = work.path().join("mount-\u{fffd}");
    fs::create_dir(&invalid).unwrap();
    fs::create_dir(&exact).unwrap();
    let absent = work.path().join("missing-member.img");
    let import = |path: &Path| {
        ctl().args(["pool", "import", "exact-mountpoint", "--foreground", "--mountpoint"])
            .arg(path).arg("--devices").arg(&absent).output().unwrap()
    };
    let refused = import(&invalid);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    let diagnostic = String::from_utf8(refused.stderr).unwrap();
    assert!(diagnostic.contains("not valid UTF-8"), "{diagnostic}");
    assert!(diagnostic.to_lowercase().contains(r"mount-\xff"), "{diagnostic}");
    assert!(!diagnostic.contains("missing-member.img"), "{diagnostic}");

    let control = import(&exact);
    assert_eq!(control.status.code(), Some(1), "{control:?}");
    assert!(String::from_utf8_lossy(&control.stderr).contains("missing-member.img"), "{control:?}");
    assert!(fs::read_dir(&invalid).unwrap().next().is_none());
    assert!(fs::read_dir(&exact).unwrap().next().is_none());
    assert!(!absent.exists());
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn foreground_import_checks_mount_directory_before_claiming_the_pool() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "foreground-directory");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(&uuid);
    let runtime_dir = Path::new("/run/tidefs/pools").join(&uuid);
    let nonempty = work.path().join("nonempty");
    fs::create_dir(&nonempty).unwrap();
    let payload = nonempty.join("keep");
    fs::write(&payload, b"host data").unwrap();
    let alias = work.path().join("alias");
    std::os::unix::fs::symlink(&nonempty, &alias).unwrap();
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    for (directory, mode, reason) in [
        (&nonempty, None, "mountpoint must be an empty directory"),
        (&alias, Some("--read-only"), "mount path is not a plain directory"),
        (&pool.mount, None, "No such file or directory"),
    ] {
        let trace_path = work.path().join("mount-claim.trace");
        let output = Command::new("timeout")
            .args(["--kill-after=2s", "8s", "strace", "--kill-on-exit", "-f", "-P"])
            .arg(lock_dir).arg("-P").arg(&claim).args(["-e", "trace=%file", "-o"]).arg(&trace_path)
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "import", &pool.name, "--foreground", "--mountpoint"]).arg(directory)
            .args(mode).arg("--devices").arg(&pool.member).env(KEY, "42".repeat(32)).output().unwrap();
        let trace = fs::read_to_string(trace_path).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}; trace: {trace}");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains(reason) && diagnostic.contains(directory.to_str().unwrap()), "{output:?}");
        assert!(!trace.contains("/run/tidefs/import"), "touched import custody: {output:?}; trace: {trace}");
        assert!(!claim.exists() && !runtime_dir.exists() && !pool.mount.exists(), "{output:?}");
        assert_eq!(fs::read(&payload).unwrap(), b"host data");
        assert_eq!(fs::read_link(&alias).unwrap(), nonempty);
        assert_eq!(digest(), before);
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn supervised_import_exits_only_after_external_unmount_or_export() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "supervised-import");
    pool.mount = work.path().join("supervised-mount-\u{fffd}");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let runtime_dir = Path::new("/run/tidefs/pools").join(&uuid);
    let import_claim = Path::new("/run/tidefs/import").join(uuid);
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    for (flag, value) in [
        ("--encryption-passphrase", "unused-test-input"),
        ("--encryption-salt", "6d6d6d6d6d6d6d6d6d6d6d6d6d6d6d6d"),
    ] {
        let public = ctl()
            .args(["pool", "import", &pool.name, "--foreground", "--mountpoint"])
            .arg(&pool.mount)
            .args([flag, value, "--devices"])
            .arg(&pool.member)
            .output()
            .unwrap();
        let probe = ctl()
            .args(["filesystem", "probe-selected-root", &pool.name])
            .arg(&pool.mount)
            .args([flag, value, "--devices"])
            .arg(&pool.member)
            .output()
            .unwrap();
        for output in [public, probe] {
            assert_eq!(output.status.code(), Some(2), "mount accepted {flag}");
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains(flag));
        }
        assert!(!runtime_dir.exists());
        assert!(!import_claim.exists());
    }
    assert_eq!(digest(), before);
    fs::create_dir(&pool.mount).unwrap();
    let log_path = work.path().join("foreground.log");
    let log = File::create(&log_path).unwrap();
    pool.child = Some(ctl()
        .args(["pool", "import", &pool.name, "--foreground", "--exit-on-unmount", "--mountpoint"])
        .arg(&pool.mount)
        .args(["--fs-name", "tidefs-supervised", "--options", "relatime,dev", "--devices"])
        .arg(&pool.member)
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn().unwrap());
    let pid = pool.child.as_ref().unwrap().id();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let output = ctl().args(["pool", "status", &pool.name, "--json"]).output().unwrap();
        if output.status.success() {
            let status: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(status["pid"], pid);
            break;
        }
        assert!(pool.child.as_mut().unwrap().try_wait().unwrap().is_none() && Instant::now() < deadline,
            "foreground import did not serve: {}", fs::read_to_string(&log_path).unwrap());
        thread::sleep(Duration::from_millis(50));
    }
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(mounts.lines().any(|line| line.contains(&format!(" {} ", pool.mount.display())) && line.contains(" tidefs-supervised ")));
    let payload = pool.mount.join("first");
    fs::write(&payload, b"foreground root data").unwrap();
    success(ctl().args(["fs", "umount", &pool.name]).output().unwrap());
    thread::sleep(Duration::from_millis(600));
    assert!(pool.child.as_mut().unwrap().try_wait().unwrap().is_none());
    assert_eq!(json(ctl().args(["pool", "status", &pool.name]))["pid"], pid);
    success(ctl().args(["fs", "mount", &pool.name]).arg(&pool.mount).output().unwrap());
    assert_eq!(fs::read(&payload).unwrap(), b"foreground root data");
    assert!(Command::new("umount").arg(&pool.mount).status().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = pool.child.as_mut().unwrap().try_wait().unwrap() {
            assert!(status.success(), "{}", fs::read_to_string(&log_path).unwrap());
            break;
        }
        assert!(Instant::now() < deadline, "external unmount did not stop the owner");
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member))["state"], "EXPORTED");
    json(ctl().args(["pool", "import", &pool.name, "--mountpoint"]).arg(&pool.mount)
        .arg("--devices").arg(&pool.member));
    assert_eq!(fs::read(payload).unwrap(), b"foreground root data");
    pool.export();
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires FUSE, /dev/full, and ublk safe stop on an isolated Linux guest"]
fn named_volume_detach_preserves_owner_sibling_and_data() {
    use std::os::unix::fs::FileExt;

    struct Attachment(Child);
    impl Drop for Attachment {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "vol-detach");
    json(pool.create().arg("--no-mount"));
    let status = || ready_pool_status(&pool.name);
    let imported = json(ctl()
        .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    let targets = ["first", "second"].map(|name| format!("{}/{name}", pool.name));
    for target in &targets {
        json(ctl().args(["vol", "create", target, "--size", "16MiB"]));
    }
    let attach = |name: &str, target: &str, family: &str, full: bool| {
        let log = File::create(work.path().join(format!("{name}.log"))).unwrap();
        let output = if full {
            File::options().write(true).open("/dev/full").unwrap()
        } else {
            File::create(work.path().join(format!("{name}.out"))).unwrap()
        };
        let mut child = Attachment(ctl().args([family, "attach", target, "--queue-depth", "8"])
            .stdout(Stdio::from(output)).stderr(Stdio::from(log)).spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if let Some(device) = status()["block_attachments"].as_array().unwrap().iter()
                .find(|row| row["volume"] == name).and_then(|row| row["device"].as_str())
            {
                if Path::new(device).exists() {
                    return (child, PathBuf::from(device));
                }
            }
            assert!(child.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "vol attach {name}: {}", fs::read_to_string(work.path().join(format!("{name}.log"))).unwrap());
            thread::sleep(Duration::from_millis(50));
        }
    };
    let (mut first, first_device) = attach("first", &targets[0], "vol", true);
    let (mut second, second_device) = attach("second", &targets[1], "block", true);
    fs::create_dir(&pool.mount).unwrap();
    json(ctl().args(["fs", "mount", &pool.name]).arg(&pool.mount));
    let root_marker = pool.mount.join("marker");
    fs::write(&root_marker, b"FUSE stays live while volumes detach").unwrap();
    let export = ctl().args(["pool", "export", &pool.name]).output().unwrap();
    assert!(!export.status.success(), "{export:?}");
    assert!(
        String::from_utf8_lossy(&export.stderr).contains("tidefsctl volume detach"),
        "{export:?}"
    );
    assert_eq!(status()["pid"], imported["pid"]);
    assert_eq!(fs::read(&root_marker).unwrap(), b"FUSE stays live while volumes detach");
    let bytes = [0x56; 4096];
    let open = |path: &Path| fs::OpenOptions::new().read(true).write(true).open(path).unwrap();
    let held = open(&first_device);
    held.write_all_at(&bytes, 0).unwrap();
    held.sync_all().unwrap();
    let busy = ctl().args(["vol", "detach", &targets[0]]).output().unwrap();
    assert!(!busy.status.success(), "{busy:?}");
    assert!(String::from_utf8_lossy(&busy.stderr).to_ascii_lowercase().contains("busy"), "{busy:?}");
    let mut readback = [0; 4096];
    held.read_exact_at(&mut readback, 0).unwrap();
    assert_eq!(readback, bytes);
    drop(held);
    let full = File::options().write(true).open("/dev/full").unwrap();
    let lost = ctl().args(["vol", "detach", &targets[0]])
        .stdout(Stdio::from(full)).output().unwrap();
    let first_exit = first.0.wait().unwrap();
    assert_eq!(status()["pid"], imported["pid"]);
    assert_eq!(status()["block_attachments"].as_array().unwrap().len(), 1);
    assert_eq!(status()["block_attachments"][0]["device"], second_device.to_string_lossy().as_ref());
    let sibling = open(&second_device);
    sibling.write_all_at(&[0x35; 4096], 0).unwrap();
    sibling.sync_all().unwrap();
    drop(sibling);
    let first_log = fs::read_to_string(work.path().join("first.log")).unwrap();
    let (mut first_again, first_reopened) = attach("first", &targets[0], "vol", false);
    File::open(first_reopened).unwrap().read_exact_at(&mut readback, 0).unwrap();
    assert_eq!(readback, bytes);
    for target in &targets {
        let receipt = success(ctl().args(["vol", "detach", target]).output().unwrap());
        assert_eq!(receipt, format!("Detached {target}\n").into_bytes());
    }
    assert!(first_again.0.wait().unwrap().success());
    let second_exit = second.0.wait().unwrap();
    assert_eq!(fs::read_to_string(work.path().join("first.out")).unwrap(),
        format!("block export stopped: {}\n", targets[0]));
    assert!(status()["block_attachments"].as_array().unwrap().is_empty());
    assert_eq!(fs::read(root_marker).unwrap(), b"FUSE stays live while volumes detach");
    pool.export();
    let diagnostic = String::from_utf8_lossy(&lost.stderr);
    assert_eq!(lost.status.code(), Some(1), "detach confirmation stdout failure: {diagnostic}");
    assert!(diagnostic.contains("failed to write detach confirmation to stdout"), "{diagnostic}");
    assert!(diagnostic.contains(&format!("Detached {}", targets[0])), "{diagnostic}");
    assert!(!diagnostic.contains("panicked"), "{diagnostic}");
    let second_log = fs::read_to_string(work.path().join("second.log")).unwrap();
    for (exit, log, target) in [(first_exit, first_log, &targets[0]), (second_exit, second_log, &targets[1])] {
        assert_eq!(exit.code(), Some(1), "attach completion stdout failure: {log}");
        assert!(log.contains("failed to write attach completion to stdout"), "{log}");
        assert!(log.contains(&format!("block export stopped: {target}")), "{log}");
        assert!(!log.contains("panicked"), "{log}");
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_pool_status_reports_only_the_visible_direct_primary_mount() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "direct-primary-status");
    let parent = work.path().join("parent");
    pool.mount = parent.join("direct");
    json(pool.create().arg("--no-mount"));
    let named = format!("{}/named", pool.name);
    json(ctl().args(["filesystem", "create", &named, "--devices"]).arg(&pool.member));
    pool.mount_dataset_again(Some("named"), &[], &[]);
    let file = pool.mount.join("file");
    fs::write(&file, b"named primary data").unwrap();
    File::open(&file).unwrap().sync_all().unwrap();
    let before = ready_pool_status(&pool.name);
    assert_eq!(before["pid"], pool.child.as_ref().unwrap().id());
    assert_eq!(before["mountpoint"], serde_json::json!(&pool.mount), "{before}");
    assert!(before["carrier_statfs"].is_object(), "{before}");

    let import = || {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
            .arg("--mountpoint").arg(&pool.mount);
        command
    };
    let reused = json(&mut import());
    assert_eq!(reused["pid"], before["pid"], "{reused}");
    assert_eq!(reused["already_owned"], true, "{reused}");

    let cover = TestTmpfs::mount(&parent, "1m");
    fs::create_dir(&pool.mount).unwrap();
    fs::write(&file, b"host-owned data").unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"host-owned data");
    let covered = ready_pool_status(&pool.name);
    assert_eq!(covered["pid"], before["pid"], "{covered}");
    assert_eq!(covered["pool_uuid"], before["pool_uuid"], "{covered}");
    assert!(covered["physical_capacity"].is_object(), "{covered}");
    assert!(covered["mountpoint"].is_null(), "status reported a hidden direct primary mount: {covered}");
    assert!(covered["carrier_statfs"].is_null(), "{covered}");
    let refusal = import().arg("--json").output().unwrap();
    assert_eq!(refusal.status.code(), Some(1), "import reused a hidden direct primary mount: {refusal:?}");
    assert!(refusal.stderr.is_empty(), "{refusal:?}");
    let report: Value = serde_json::from_slice(&refusal.stdout).unwrap();
    assert_eq!(report["pool_uuid"], before["pool_uuid"], "{report}");
    assert!(report.get("already_owned").is_none() && report.get("pid").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains("import does not move its mount"), "{report}");
    let name_only = json(ctl().args(["pool", "import", &pool.name]));
    assert_eq!(name_only["already_owned"], true, "{name_only}");
    assert_eq!(name_only["pid"], before["pid"], "{name_only}");
    assert!(name_only["mountpoint"].is_null(), "reuse reported a hidden direct primary mount: {name_only}");

    drop(cover);
    let restored_reuse = json(ctl().args(["pool", "import", &pool.name]));
    assert_eq!(restored_reuse["pid"], before["pid"], "{restored_reuse}");
    assert_eq!(restored_reuse["mountpoint"], before["mountpoint"], "{restored_reuse}");
    let reused = json(&mut import());
    assert_eq!(reused["pid"], before["pid"], "{reused}");
    assert_eq!(reused["mountpoint"], before["mountpoint"], "{reused}");
    let restored = ready_pool_status(&pool.name);
    assert_eq!(restored["pid"], before["pid"], "{restored}");
    assert_eq!(restored["mountpoint"], before["mountpoint"], "{restored}");
    assert!(restored["carrier_statfs"].is_object(), "{restored}");
    assert_eq!(fs::read(file).unwrap(), b"named primary data");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_pool_status_reports_only_the_visible_root_mount() {
    struct Cover<'a>(Option<&'a Path>);
    impl Drop for Cover<'_> {
        fn drop(&mut self) {
            if let Some(path) = self.0 {
                let _ = Command::new("umount").arg(path).status();
            }
        }
    }

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "visible-root-status");
    json(pool.create().arg("--no-mount"));
    fs::create_dir(&pool.mount).unwrap();
    let imported = json(ctl().args(["pool", "import", &pool.name, "--devices"])
        .arg(&pool.member).arg("--mountpoint").arg(&pool.mount));
    let payload = pool.mount.join("file");
    fs::write(&payload, b"visible root data").unwrap();
    let held = File::open(&payload).unwrap();
    held.sync_all().unwrap();
    let check = |visible: bool| {
        let report = ready_pool_status(&pool.name);
        assert_eq!(report["pid"], imported["pid"], "{report}");
        assert_eq!(report["pool_uuid"], imported["pool_uuid"], "{report}");
        assert!(report["physical_capacity"].is_object(), "{report}");
        assert_eq!(report["mountpoint"], serde_json::json!(visible.then_some(&pool.mount)),
            "status reported a root mount that is not visible: {report}");
        assert_eq!(report["carrier_statfs"].is_object(), visible, "{report}");
    };
    check(true);

    let source = work.path().join("cover");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file"), b"not TideFS data").unwrap();
    success(Command::new("mount").arg("--bind").arg(&source).arg(&pool.mount).output().unwrap());
    let mut cover = Cover(Some(&pool.mount));
    assert_eq!(fs::read(&payload).unwrap(), b"not TideFS data");
    check(false);
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    cover.0 = None;
    check(true);
    assert_eq!(fs::read(&payload).unwrap(), b"visible root data");

    success(Command::new("umount").arg("--lazy").arg(&pool.mount).output().unwrap());
    assert!(!payload.exists());
    check(false);
    drop(held);
    pool.export();

    let _ = json(ctl().args(["pool", "import", &pool.name, "--read-only", "--devices"])
        .arg(&pool.member).arg("--mountpoint").arg(&pool.mount));
    assert_eq!(fs::read(&payload).unwrap(), b"visible root data");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn explicit_pool_import_requires_the_visible_root_mount() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "visible-root-import");
    json(pool.create().arg("--no-mount"));
    fs::create_dir(&pool.mount).unwrap();
    let import = || {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
            .arg("--mountpoint").arg(&pool.mount);
        command
    };
    let owner = json(&mut import());
    let payload = pool.mount.join("file");
    fs::write(&payload, b"TideFS contents").unwrap();
    let held = File::open(&payload).unwrap();
    held.sync_all().unwrap();

    let cover = TestTmpfs::mount(&pool.mount, "1m");
    fs::write(&payload, b"not TideFS contents").unwrap();
    let covered = import().arg("--json").output().unwrap();
    let name_only = json(ctl().args(["pool", "import", &pool.name]));
    let text_reuse = success(ctl().args(["pool", "import", &pool.name]).output().unwrap());
    assert_eq!(fs::read(&payload).unwrap(), b"not TideFS contents");
    drop(cover);
    let restored = json(&mut import());
    assert_eq!(fs::read(&payload).unwrap(), b"TideFS contents");

    success(Command::new("umount").arg("--lazy").arg(&pool.mount).output().unwrap());
    assert!(!payload.exists());
    let detached = import().output().unwrap();
    let detached_reuse = json(ctl().args(["pool", "import", &pool.name]));
    drop(held);
    pool.export();

    let reason = "import does not move its mount";
    assert_eq!(covered.status.code(), Some(1), "{covered:?}");
    assert!(covered.stderr.is_empty(), "{covered:?}");
    let refusal: Value = serde_json::from_slice(&covered.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    assert_eq!(refusal["pool_uuid"], owner["pool_uuid"], "{refusal}");
    assert!(refusal.get("already_owned").is_none() && refusal.get("pid").is_none(), "{refusal}");
    assert!(refusal["error"].as_str().unwrap().contains(reason), "{refusal}");
    assert_eq!(detached.status.code(), Some(1), "{detached:?}");
    assert!(detached.stdout.is_empty(), "{detached:?}");
    assert!(String::from_utf8_lossy(&detached.stderr).contains(reason), "{detached:?}");
    assert_eq!(name_only["pid"], owner["pid"]);
    assert_eq!(name_only["already_owned"], true);
    assert!(name_only["mountpoint"].is_null(), "reuse reported a hidden managed root mount: {name_only}");
    assert!(String::from_utf8_lossy(&text_reuse).contains("mountpoint: not mounted"), "{text_reuse:?}");
    assert_eq!(detached_reuse["pid"], owner["pid"], "{detached_reuse}");
    assert_eq!(detached_reuse["already_owned"], true, "{detached_reuse}");
    assert!(detached_reuse["mountpoint"].is_null(), "reuse reported a detached root: {detached_reuse}");
    assert_eq!(restored["pid"], owner["pid"]);
    assert_eq!(restored["already_owned"], true);

    pool.mount_again(&[]);
    assert_eq!(fs::read(payload).unwrap(), b"TideFS contents");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, mount permissions, and writable TideFS runtime directories"]
fn explicit_fuse_abort_withholds_clean_pool_export() {
    use std::os::unix::fs::FileExt;
    use tidefs_types_pool_label_core::POOL_LABEL_SIZE;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "aborted-carrier");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let member = File::open(&pool.member).unwrap();
    let read_labels = || {
        [0, member.metadata().unwrap().len() - POOL_LABEL_SIZE as u64].map(|offset| {
            let mut label = vec![0; POOL_LABEL_SIZE];
            member.read_exact_at(&mut label, offset).unwrap();
            blake3::hash(&label)
        })
    };
    let before = read_labels();
    let device = success(Command::new("findmnt")
        .args(["-nr", "-o", "MAJ:MIN,FSTYPE", "--mountpoint"])
        .arg(&pool.mount).output().unwrap());
    let device = std::str::from_utf8(&device).unwrap();
    let (device, kind) = device.trim().split_once(' ').unwrap();
    assert!(kind == "fuse" || kind.starts_with("fuse."));
    let minor: u32 = device.strip_prefix("0:").unwrap().parse().unwrap();
    fs::write(format!("/sys/fs/fuse/connections/{minor}/abort"), b"1").unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    let child = pool.child.as_mut().unwrap();
    let exit = loop {
        if let Some(exit) = child.try_wait().unwrap() {
            break exit;
        }
        assert!(Instant::now() < deadline, "owner did not stop after FUSE abort");
        thread::sleep(Duration::from_millis(25));
    };
    let log = fs::read_to_string(work.path().join("remount.log")).unwrap();
    assert!(!exit.success(), "{log}");
    let abort = std::io::Error::from_raw_os_error(libc::ECONNABORTED).to_string();
    assert!(log.contains(&abort), "{log}");
    assert!(log.contains("Pool label export withheld because the mounted carriers did not drain cleanly"), "{log}");
    assert_eq!(read_labels(), before, "failed carrier rewrote Pool labels");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_mount_inventory_hides_paths_below_a_covered_parent() {
    struct Cover<'a>(&'a Path);
    impl Drop for Cover<'_> {
        fn drop(&mut self) {
            let _ = Command::new("umount").arg(self.0).status();
        }
    }

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "covered-parent");
    let parent = work.path().join("parent");
    pool.mount = parent.join("root");
    fs::create_dir_all(&pool.mount).unwrap();
    json(pool.create().arg("--no-mount"));
    let import = || {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--devices"])
            .arg(&pool.member).arg("--mountpoint").arg(&pool.mount);
        command
    };
    let imported = json(&mut import());
    let child = format!("{}/child", pool.name);
    json(ctl().args(["filesystem", "create", &child]));
    let child_mount = pool.mount.join("child");
    let payload = child_mount.join("file");
    fs::write(&payload, b"TideFS child data").unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();

    let snapshots = [format!("{}@saved", pool.name), format!("{child}@saved")];
    for snapshot in &snapshots {
        success(ctl().args(["snapshot", "create", snapshot]).output().unwrap());
    }
    let volume = format!("{}/vol", pool.name);
    json(ctl().args(["volume", "create", &volume, "--size", "1MiB"]));
    let volume_snapshot = format!("{volume}@saved");
    success(ctl().args(["snapshot", "create", &volume_snapshot]).output().unwrap());
    let scrub = |snapshot: &str| {
        let mut command = ctl();
        command.args(["snapshot", "scrub", snapshot, "--devices"]).arg(&pool.member);
        command
    };
    let check_scrub = || {
        for snapshot in &snapshots {
            let report = json(&mut scrub(snapshot));
            assert_eq!(report["pass"], true, "{report}");
            assert_eq!(report["snapshot"], *snapshot, "{report}");
        }
    };
    check_scrub();
    let defrag = |target: &str| ctl().args(["dataset", "defrag", target]).output().unwrap();
    let check_defrag = || {
        for target in [&pool.name, &child] {
            let report = String::from_utf8(success(defrag(target))).unwrap();
            assert!(report.starts_with(&format!("dataset defrag: {target}\n")), "{report}");
        }
    };
    check_defrag();

    let check = |visible: bool| {
        let report = ready_pool_status(&pool.name);
        let inventory = json(ctl().args(["filesystem", "list", "--pool", &pool.name]));
        let rows = inventory["items"].as_array().unwrap();
        let path = |name| &rows.iter().find(|row| row["name"] == name).unwrap()["mountpoint"];
        assert_eq!(report["pid"], imported["pid"], "{report}");
        assert_eq!(report["pool_uuid"], imported["pool_uuid"], "{report}");
        assert!(report["physical_capacity"].is_object(), "{report}");
        assert_eq!(
            [&report["mountpoint"], path(pool.name.as_str()), path(child.as_str())],
            [&serde_json::json!(visible.then_some(&pool.mount)),
             &serde_json::json!(visible.then_some(&pool.mount)),
             &serde_json::json!(visible.then_some(&child_mount))],
            "inventory reported a path below a covered parent",
        );
        assert_eq!(report["carrier_statfs"].is_object(), visible, "{report}");
    };
    check(true);

    let source = work.path().join("cover");
    let foreign_child = source.join("root/child");
    fs::create_dir_all(&foreign_child).unwrap();
    fs::write(foreign_child.join("file"), b"covered by host data").unwrap();
    success(Command::new("mount").arg("--bind").arg(&source).arg(&parent).output().unwrap());
    let cover = Cover(&parent);
    assert_eq!(fs::read(&payload).unwrap(), b"covered by host data");
    check(false);
    for snapshot in &snapshots {
        let output = scrub(snapshot).arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let post: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(post["ok"], false, "{post}");
        assert_eq!(post["pool_uuid"], imported["pool_uuid"], "{post}");
        assert!(post.get("pass").is_none(), "a hidden mount must not produce a scan report: {post}");
        assert!(post["error"].as_str().is_some_and(|error| error.contains("is not mounted by this live owner")), "{post}");
    }
    let volume_report = json(&mut scrub(&volume_snapshot));
    assert_eq!(volume_report["scope"], "retained-volume-snapshot", "{volume_report}");
    assert_eq!(volume_report["pass"], true, "{volume_report}");
    for (target, reason) in [
        (pool.name.as_str(), "is not mounted"),
        (child.as_str(), "is not mounted"),
        (volume.as_str(), "is not a filesystem"),
    ] {
        let output = defrag(target);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
    }
    let refused = import().arg("--json").output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "import reused a root hidden by an ancestor: {refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let refusal: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    assert_eq!(refusal["pool_uuid"], imported["pool_uuid"], "{refusal}");
    assert!(refusal.get("already_owned").is_none() && refusal.get("pid").is_none(), "{refusal}");
    assert!(refusal["error"].as_str().unwrap().contains("import does not move its mount"), "{refusal}");
    let name_only = json(ctl().args(["pool", "import", &pool.name]));
    assert_eq!(name_only["already_owned"], true, "{name_only}");
    assert_eq!(name_only["pid"], imported["pid"], "{name_only}");
    drop(cover);
    check(true);
    check_scrub();
    check_defrag();
    let reused = json(&mut import());
    assert_eq!(reused["already_owned"], true, "{reused}");
    assert_eq!(reused["pid"], imported["pid"], "{reused}");
    assert_eq!(reused["mountpoint"], serde_json::json!(&pool.mount), "{reused}");
    assert_eq!(fs::read(&payload).unwrap(), b"TideFS child data");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn root_filesystem_remount_does_not_replace_the_imported_owner() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "root-carrier");
    json(pool.create().arg("--no-mount"));
    fs::create_dir(&pool.mount).unwrap();
    let other = work.path().join("new-root");
    fs::create_dir(&other).unwrap();
    let imported = json(ctl().args(["pool", "import", &pool.name, "--devices"])
        .arg(&pool.member).arg("--mountpoint").arg(&pool.mount));
    let status = || ready_pool_status(&pool.name);
    let headless = |explicit: bool| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount", "--json"]);
        if explicit {
            command.arg("--devices").arg(&pool.member);
        }
        command.output().unwrap()
    };
    let refuses_headless = || {
        for explicit in [false, true] {
            let output = headless(explicit);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("already_owned").is_none(), "{report}");
            assert!(report["error"].as_str().unwrap().contains("filesystems are mounted"), "{report}");
        }
        assert_eq!(status()["pid"], imported["pid"]);
    };
    let root_inventory = || {
        let list = json(ctl().args(["fs", "list", "--pool", &pool.name]));
        list["items"].as_array().unwrap().iter()
            .find(|row| row["name"] == pool.name).unwrap()["mountpoint"].clone()
    };
    assert_eq!(root_inventory(), pool.mount.to_string_lossy().as_ref());
    refuses_headless();
    assert_eq!(root_inventory(), pool.mount.to_string_lossy().as_ref());
    let child = format!("{}/child", pool.name);
    json(ctl().args(["fs", "create", &child]));
    assert!(!ctl().args(["fs", "umount", &pool.name]).output().unwrap().status.success());
    json(ctl().args(["fs", "umount", &child]));
    let payload = pool.mount.join("data");
    fs::write(&payload, b"root carrier lifetime is independent").unwrap();
    let held = File::open(&payload).unwrap();
    let busy = ctl().args(["fs", "umount", &pool.name]).output().unwrap();
    assert!(!busy.status.success(), "{busy:?}");
    assert!(String::from_utf8_lossy(&busy.stderr).to_ascii_lowercase().contains("busy"), "{busy:?}");
    drop(held);
    json(ctl().args(["fs", "umount", &pool.name]));
    assert_eq!(status()["pid"], imported["pid"]);
    assert!(status()["mountpoint"].is_null());
    assert!(root_inventory().is_null());
    assert!(!payload.exists());
    json(ctl().args(["fs", "mount", &child]).arg(&other));
    let child_payload = other.join("child-data");
    fs::write(&child_payload, b"child-only mount remains available").unwrap();
    refuses_headless();
    assert_eq!(fs::read(&child_payload).unwrap(), b"child-only mount remains available");
    json(ctl().args(["fs", "umount", &child]));
    for explicit in [false, true] {
        let reply: Value = serde_json::from_slice(&success(headless(explicit))).unwrap();
        assert_eq!(reply["already_owned"], true, "{reply}");
        assert_eq!(reply["pid"], imported["pid"]);
        assert!(reply["mountpoint"].is_null());
    }
    let mounted = json(ctl().args(["fs", "mount", &pool.name]).arg(&other));
    assert_eq!(mounted["read_only"], false, "{mounted}");
    assert_eq!(status()["pid"], imported["pid"]);
    assert_eq!(root_inventory(), other.to_string_lossy().as_ref());
    assert_eq!(status()["mountpoint"], other.to_string_lossy().as_ref());
    assert_eq!(fs::read(other.join("data")).unwrap(), b"root carrier lifetime is independent");
    pool.export();
    assert!(!other.join("data").exists());

    let imported = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    assert!(root_inventory().is_null());
    json(ctl().args(["fs", "mount", &pool.name]).arg(&pool.mount));
    assert_eq!(status()["pid"], imported["pid"]);
    assert_eq!(fs::read(payload).unwrap(), b"root carrier lifetime is independent");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, /dev/full, mount permissions, and writable TideFS runtime directories"]
fn live_filesystem_carrier_preserves_outcomes_when_json_stdout_fails() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "carrier-output");
    json(pool.create().arg("--no-mount"));
    let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let target = format!("{}/child", pool.name);
    json(ctl().args(["filesystem", "create", &target, "--no-mount"]));
    fs::create_dir(&pool.mount).unwrap();
    let at = pool.mount.to_str().unwrap();
    let full = |argv: &[&str]| {
        let full = File::options().write(true).open("/dev/full").unwrap();
        ctl().args(argv).arg("--json").stdout(Stdio::from(full)).output().unwrap()
    };

    let mount = full(&["filesystem", "mount", &target, at]);
    let payload = pool.mount.join("payload");
    fs::write(&payload, b"receipt delivery does not change mounts").unwrap();
    let held = File::open(&payload).unwrap();
    held.sync_all().unwrap();
    let busy = full(&["filesystem", "umount", &target]);
    assert!(payload.exists());
    drop(held);
    let unmount = full(&["filesystem", "umount", &target]);
    assert!(!payload.exists());
    assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);
    let remount = json(ctl().args(["filesystem", "mount", &target, at, "--read-only"]));
    assert_eq!(remount["read_only"], true);
    assert_eq!(fs::read(payload).unwrap(), b"receipt delivery does not change mounts");
    pool.export();

    for (out, operation, outcome) in [(mount, "mount", "mounted at"),
        (busy, "unmount", "Device or resource busy"), (unmount, "unmount", "unmounted")] {
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "live filesystem carrier stdout failure: {error}");
        assert!(error.contains(&format!("filesystem {operation}: failed to write live filesystem {operation} JSON to stdout")), "{error}");
        assert!(error.contains(&target) && error.contains(outcome), "{error}");
        assert!(!error.contains("panicked"), "{error}");
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn explicit_mount_reports_effective_access() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "mount-access");
    json(pool.create().arg("--no-mount"));
    fs::create_dir(&pool.mount).unwrap();
    let import = |args: &[&str]| {
        json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"])
            .arg(&pool.member).args(args))
    };
    let mount = |target: &str, args: &[&str]| {
        let mut command = ctl();
        command.args(["filesystem", "mount", target]).arg(&pool.mount).args(args);
        command
    };
    let check = |target: &str, args: &[&str], read_only: bool| {
        let report = json(&mut mount(target, args));
        assert_eq!(report["mountpoint"], pool.mount.to_str().unwrap(), "{report}");
        assert_eq!(report["read_only"], read_only, "mount did not report effective access: {report}");
    };
    let unmount = |target: &str| {
        json(ctl().args(["filesystem", "umount", target]));
    };
    let refuse_write = || {
        let result = fs::write(pool.mount.join("must-not-exist"), b"not allowed");
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EROFS));
    };

    import(&[]);
    let read_only = format!("{}/read-only", pool.name);
    let writable = format!("{}/writable", pool.name);
    json(ctl().args(["filesystem", "create", &read_only, "--no-mount", "--property", "access.readonly=on"]));
    json(ctl().args(["filesystem", "create", &writable, "--no-mount"]));

    check(&read_only, &[], true);
    refuse_write();
    unmount(&read_only);
    check(&writable, &["--read-only"], true);
    refuse_write();
    unmount(&writable);
    check(&writable, &[], false);
    let data = pool.mount.join("data");
    fs::write(&data, b"writable mount data").unwrap();
    File::open(&data).unwrap().sync_all().unwrap();
    unmount(&writable);
    pool.export();

    import(&["--read-only"]);
    check(&writable, &[], true);
    assert_eq!(fs::read(&data).unwrap(), b"writable mount data");
    refuse_write();
    unmount(&writable);
    let text = String::from_utf8(success(mount(&writable, &[]).output().unwrap())).unwrap();
    assert!(text.contains("(read-only)"), "{text}");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn named_filesystem_mounts_cycle_under_the_same_imported_owner() {
    use std::os::unix::ffi::OsStrExt;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "fs-mount");
    json(pool.create().arg("--no-mount"));
    let child = format!("{}/parent/child", pool.name);
    let parent = format!("{}/parent", pool.name);
    let mount = work.path().join("child");
    fs::create_dir(&mount).unwrap();
    let mount_child = || json(ctl().args(["fs", "mount", &child]).arg(&mount));
    let offline = ctl().args(["fs", "mount", &child]).arg(&mount).output().unwrap();
    assert!(!offline.status.success());
    let imported = json(ctl()
        .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    for target in [&parent, &child] {
        json(ctl().args(["fs", "create", target, "--no-mount"]));
    }
    let non_utf8 = work
        .path()
        .join(std::ffi::OsStr::from_bytes(b"child-\xff"));
    fs::create_dir(&non_utf8).unwrap();
    let refuse = |path: &Path, flags: &[&str], reason: &str| {
        let request = || {
            let mut cmd = ctl();
            cmd.args(["fs", "mount", &child]).arg(path).args(flags);
            cmd
        };
        let out = request().arg("--json").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|error| panic!("expected a JSON mount refusal ({error}): {out:?}"));
        assert_eq!(
            report,
            serde_json::json!({"ok":false,"command":"filesystem mount","operation":"mount","error":reason})
        );
        assert!(out.stderr.is_empty(), "{out:?}");
        let text = request().output().unwrap();
        assert_eq!(text.status.code(), Some(1), "{text:?}");
        assert!(text.stdout.is_empty(), "{text:?}");
        assert_eq!(
            String::from_utf8_lossy(&text.stderr),
            format!("tidefsctl filesystem mount: {reason}\n")
        );
        assert_eq!(
            Command::new("mountpoint")
                .arg("-q")
                .arg(path)
                .status()
                .unwrap()
                .code(),
            Some(32)
        );
    };
    refuse(
        &mount,
        &["--range-writes"],
        "--range-writes requires --owner kernel",
    );
    refuse(&non_utf8, &[], "mountpoint must be valid UTF-8");
    let status = json(ctl().args(["pool", "status", &pool.name]));
    assert_eq!(status["pid"], imported["pid"]);
    let mounted = mount_child();
    assert_eq!(mounted["mountpoint"], mount.to_string_lossy().as_ref());
    assert_eq!(mounted["pool_uuid"], imported["pool_uuid"], "mount receipt omitted the selected Pool UUID");
    assert_eq!(mounted["pool_name"], pool.name);
    assert_eq!(mounted["operation"], "mount");
    assert_eq!(mounted["dataset"], "parent/child");
    let payload = mount.join("data");
    fs::write(&payload, b"owned child filesystem").unwrap();
    let other = work.path().join("other");
    fs::create_dir(&other).unwrap();
    let invalid = format!("{child}/");
    let reason = "object path must be relative and must not contain empty components";
    for (subcommand, operation) in [("mount", "mount"), ("umount", "unmount")] {
        let surface = format!("filesystem {operation}");
        let request = || {
            let mut cmd = ctl();
            cmd.args(["fs", subcommand, &invalid]);
            if subcommand == "mount" {
                cmd.arg(&other);
            }
            cmd
        };
        let text = request().output().unwrap();
        assert_eq!(text.status.code(), Some(1), "{text:?}");
        assert!(text.stdout.is_empty(), "{text:?}");
        assert_eq!(text.stderr, format!("tidefsctl {surface}: {reason}\n").as_bytes());
        let out = request().arg("--json").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|error| panic!("expected a JSON {subcommand} refusal ({error}): {out:?}"));
        assert_eq!(report, serde_json::json!({
            "ok": false, "command": surface, "operation": operation, "error": reason,
        }));
        assert!(out.stderr.is_empty(), "{out:?}");
    }
    assert_eq!(fs::read(&payload).unwrap(), b"owned child filesystem");
    assert_eq!(Command::new("mountpoint").arg("-q").arg(other).status().unwrap().code(), Some(32));
    let held = File::open(&payload).unwrap();
    held.sync_all().unwrap();
    let busy = ctl().args(["fs", "umount", &child]).output().unwrap();
    assert!(!busy.status.success(), "{busy:?}");
    assert!(String::from_utf8_lossy(&busy.stderr).to_ascii_lowercase().contains("busy"), "{busy:?}");
    assert_eq!(fs::read(&payload).unwrap(), b"owned child filesystem");
    drop(held);
    let unmounted = json(ctl().args(["fs", "umount", &child]));
    assert_eq!(unmounted["dataset"], child);
    assert_eq!(unmounted["pool_uuid"], imported["pool_uuid"]);
    assert_eq!(unmounted["pool_name"], pool.name);
    assert_eq!(unmounted["operation"], "unmount");
    assert!(!payload.exists());
    let status = json(ctl().args(["pool", "status", &pool.name]));
    assert_eq!(status["pid"], imported["pid"]);
    assert_eq!(status["state"], "Active");
    mount_child();
    assert_eq!(fs::read(&payload).unwrap(), b"owned child filesystem");
    pool.export();
    assert!(!payload.exists(), "export did not drain the child mount");
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn live_import_refuses_a_blank_member_substituted_after_discovery() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-member-reopen");
    json(pool.create().arg("--no-mount"));
    let selected = work.path().join("selected.img");
    let size = fs::copy(&pool.member, &selected).unwrap();
    let replacement = work.path().join("replacement.img");
    File::create(&replacement).unwrap().set_len(size).unwrap();
    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let blank = digest(&replacement);

    let import = |path: &Path| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(path);
        command
    };
    let owner = json(&mut import(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let exact = json(&mut import(&selected));
    assert_eq!(exact["already_owned"], true);
    assert_eq!(exact["pid"], owner["pid"]);

    let output = replace_discovered_pool_member(
        &work.path().join("discovery.trace"), &[&selected], &replacement,
        &["pool", "import", &pool.name, "--no-mount", "--json"],
    );
    let status = json(ctl().args(["pool", "status", &pool.name]));
    assert_eq!(status["pid"], owner["pid"]);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(digest(&selected), blank);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains("decode label"), "{report}");
    pool.export();
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn explicit_live_requests_refuse_a_same_uuid_member_renamed_after_discovery() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-member-name");
    json(pool.create().arg("--no-mount"));
    let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let selected = work.path().join("selected.img");
    let renamed = work.path().join("renamed.img");
    let replacement = work.path().join("replacement.img");
    let trace = work.path().join("discovery.trace");
    let other = "renamed-live-pool";
    copy_member_with_pool_name(&pool.member, &renamed, other);
    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let foreign = digest(&renamed);
    let original = digest(&pool.member);
    let exact = || {
        fs::copy(&pool.member, &selected).unwrap();
        json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&selected))
    };
    assert_eq!(exact()["pid"], owner["pid"]);

    fs::hard_link(&renamed, &replacement).unwrap();
    let import = replace_discovered_pool_member(
        &trace, &[&selected], &replacement, &["pool", "import", &pool.name, "--no-mount", "--json"],
    );
    assert_eq!(digest(&selected), foreign);
    fs::remove_file(&selected).unwrap();
    fs::copy(&pool.member, &selected).unwrap();
    fs::hard_link(&renamed, &replacement).unwrap();
    let status = replace_discovered_pool_member(&trace, &[&selected], &replacement, &["pool", "status", &pool.name]);
    assert_eq!(digest(&selected), foreign);
    fs::remove_file(&selected).unwrap();
    assert_eq!(exact()["pid"], owner["pid"]);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(digest(&pool.member), original);
    pool.export();

    let expected = format!("opened member {} belongs to Pool {other:?}, not {:?}", selected.display(), pool.name);
    assert_eq!(import.status.code(), Some(1), "{import:?}");
    assert!(import.stderr.is_empty(), "{import:?}");
    let report: Value = serde_json::from_slice(&import.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains(&expected), "{report}");
    assert_eq!(status.status.code(), Some(1), "{status:?}");
    assert!(status.stdout.is_empty(), "{status:?}");
    assert!(String::from_utf8_lossy(&status.stderr).contains(&expected), "{status:?}");
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn live_import_refuses_a_bad_root_extent_on_a_reopened_member() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-member-extent");
    json(pool.create().arg("--no-mount"));
    let import = |path: &Path| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(path);
        command
    };
    let owner = json(&mut import(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let selected = work.path().join("selected.img");
    let replacement = work.path().join("extent-outside-system-area.img");
    fs::copy(&pool.member, &selected).unwrap();
    assert_eq!(json(&mut import(&selected))["pid"], owner["pid"]);
    copy_member_with_label_edit(&pool.member, &replacement, |label| {
        // Keep the label checksum, layout and identity valid, but move its
        // nonempty root extent past the end of the declared device.
        assert_ne!(label.system_area_size, 0);
        label.system_area_pointer = label.device_capacity_bytes;
    });
    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let invalid = digest(&replacement);
    let original = digest(&pool.member);
    let output = replace_discovered_pool_member(
        &work.path().join("discovery.trace"), &[&selected], &replacement,
        &["pool", "import", &pool.name, "--no-mount", "--json"],
    );
    assert_eq!(digest(&selected), invalid);
    assert_eq!(digest(&pool.member), original);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(json(&mut import(&pool.member))["pid"], owner["pid"]);
    pool.export();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    let reason = report["error"].as_str().unwrap();
    assert!(reason.contains(selected.to_str().unwrap()), "{report}");
    assert!(reason.contains("committed-root extent lies outside DeviceLayoutV1 system area"), "{report}");
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn live_import_refuses_a_reopened_member_marked_destroyed() {
    use tidefs_types_pool_label_core::PoolState;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-member-state");
    json(pool.create().arg("--no-mount"));
    let import = |path: &Path| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(path);
        command
    };
    let selected = work.path().join("selected.img");
    fs::copy(&pool.member, &selected).unwrap();
    let owner = json(&mut import(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    // Both an exported copy and the active original can select this owner.
    assert_eq!(json(&mut import(&selected))["pid"], owner["pid"]);
    let replacement = work.path().join("destroyed.img");
    copy_member_with_label_edit(&selected, &replacement, |label| label.pool_state = PoolState::Destroyed);
    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let retired = digest(&replacement);
    let original = digest(&pool.member);
    let output = replace_discovered_pool_member(
        &work.path().join("discovery.trace"), &[&selected], &replacement,
        &["pool", "import", &pool.name, "--no-mount", "--json"],
    );
    assert_eq!(digest(&selected), retired);
    assert_eq!(digest(&pool.member), original);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(json(&mut import(&pool.member))["pid"], owner["pid"]);
    pool.export();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    assert_eq!(report["error"], "pool state DESTROYED does not permit import", "{report}");
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn live_import_refuses_disagreeing_commit_groups_on_reopened_members() {
    check_reopened_mirror_label_disagreement("commit-group", "stale committed root", |label| {
        label.commit_group = label.commit_group.checked_add(1).unwrap();
    });
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn live_import_refuses_disagreeing_feature_flags_on_reopened_members() {
    use tidefs_types_pool_label_core::features::SPARE_POLICY_SUPPORTED;

    check_reopened_mirror_label_disagreement("feature-flags", "feature_flags", |label| {
        assert_eq!(label.features_compat & SPARE_POLICY_SUPPORTED, 0);
        label.features_compat |= SPARE_POLICY_SUPPORTED;
    });
}

fn check_reopened_mirror_label_disagreement(
    case: &str,
    reason: &str,
    edit: impl Fn(&mut tidefs_types_pool_label_core::PoolLabelV1),
) {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), &format!("live-label-{case}"));
    let peer = work.path().join("mirror.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.as_path(), peer.as_path()];
    json(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"]));
    let copies = [work.path().join("copy-0.img"), work.path().join("copy-1.img")];
    for (member, copy) in members.into_iter().zip(&copies) {
        fs::copy(member, copy).unwrap();
    }
    let detached = [copies[0].as_path(), copies[1].as_path()];
    let import = |paths: [&Path; 2]| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount", "--devices"]).args(paths);
        command
    };
    let owner = json(&mut import(members));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    assert_eq!(json(&mut import(detached))["pid"], owner["pid"]);
    let replacement = work.path().join("different-label.img");
    copy_member_with_label_edit(detached[0], &replacement, edit);
    let digest = |path: &Path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let expected = [digest(&replacement), digest(detached[1])];
    let originals = members.map(digest);
    let output = replace_discovered_pool_member(
        &work.path().join("discovery.trace"), &detached, &replacement,
        &["pool", "import", &pool.name, "--no-mount", "--json"],
    );
    assert_eq!(detached.map(digest), expected);
    assert_eq!(members.map(digest), originals);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(json(&mut import(members))["pid"], owner["pid"]);
    pool.export();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
}

#[test]
#[ignore = "requires Linux FUSE, strace and writable TideFS runtime directories"]
fn live_filesystem_requests_refuse_reopened_device_encryption() {
    use tidefs_types_pool_label_core::features::ENCRYPTION_INCOMPAT;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-member-transform");
    json(pool.create().arg("--no-mount"));
    fs::create_dir(&pool.mount).unwrap();
    let mountpoint = pool.mount.to_str().unwrap();
    let import = ["pool", "import", &pool.name, "--mountpoint", mountpoint];
    let owner = json(ctl().args(import).arg("--devices").arg(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let snapshot = format!("{}@retained", pool.name);
    success(ctl().args(["snapshot", "create", &snapshot]).output().unwrap());

    let selected = work.path().join("selected.img");
    let altered = work.path().join("encrypted-label.img");
    let replacement = work.path().join("replacement.img");
    let trace = work.path().join("discovery.trace");
    let hold = ["snapshot", "hold", &pool.name, "retained"];
    let holds = || String::from_utf8(success(ctl().args(["snapshot", "holds", &pool.name, "retained"]).output().unwrap())).unwrap();
    copy_member_with_label_edit(&pool.member, &altered, |label| {
        assert_eq!(label.features_incompat & ENCRYPTION_INCOMPAT, 0);
        label.features_incompat |= ENCRYPTION_INCOMPAT;
    });
    let digest = |path: &Path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let altered_digest = digest(&altered);
    let substitute = |args: &[&str]| {
        fs::copy(&pool.member, &selected).unwrap();
        fs::hard_link(&altered, &replacement).unwrap();
        let output = replace_discovered_pool_member(&trace, &[&selected], &replacement, args);
        assert_eq!(digest(&selected), altered_digest);
        fs::remove_file(&selected).unwrap();
        output
    };
    let rejected_import = substitute(&[&import[..], &["--json"]].concat());
    let rejected_hold = substitute(&hold);
    let count = holds();
    assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);
    assert_eq!(fs::read(&claim).unwrap(), held);
    fs::copy(&pool.member, &selected).unwrap();
    let exact = json(ctl().args(import).arg("--devices").arg(&selected));
    pool.export();

    let reason = "device-level encryption is not supported on mounted filesystems (TFR-006)";
    assert_eq!(rejected_import.status.code(), Some(1), "{rejected_import:?}");
    assert!(rejected_import.stderr.is_empty(), "{rejected_import:?}");
    let report: Value = serde_json::from_slice(&rejected_import.stdout).unwrap();
    assert_eq!(report["error"], reason, "{report}");
    assert_eq!(report["pool_uuid"], owner["pool_uuid"], "{report}");
    assert!(report.get("already_owned").is_none() && report.get("pid").is_none(), "{report}");
    assert_eq!(rejected_hold.status.code(), Some(1), "{rejected_hold:?}");
    assert!(rejected_hold.stdout.is_empty(), "{rejected_hold:?}");
    assert!(String::from_utf8_lossy(&rejected_hold.stderr).contains(reason), "{rejected_hold:?}");
    assert!(count.contains("holds=0"), "{count}");
    assert_eq!(exact["pid"], owner["pid"]);
    assert_eq!(exact["already_owned"], true);
}

fn replace_discovered_pool_member(
    trace: &Path, devices: &[&Path], replacement: &Path, args: &[&str],
) -> Output {
    let selected = devices[0];
    // Let discovery read both label locations of the first supplied member,
    // then replace the name before the next open can check its geometry.
    File::create(trace).unwrap();
    let mut child = Command::new("timeout").args(["--kill-after=2s", "9s", "strace", "--kill-on-exit", "-f", "-P"])
        .arg(selected).args(["-e", "trace=lseek,close", "-e", "inject=close:delay_enter=2s:when=1", "-o"])
        .arg(trace).arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(args).arg("--devices").args(devices).env(KEY, "42".repeat(32))
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fs::read_to_string(&trace).is_ok_and(|log| log.contains("SEEK_END")) {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            panic!("discovery did not read the originally selected member: {:?}; trace: {}",
                child.wait_with_output().unwrap(), fs::read_to_string(&trace).unwrap_or_default());
        }
        thread::sleep(Duration::from_millis(5));
    }
    if let Err(error) = fs::rename(replacement, selected) {
        let _ = child.wait();
        panic!("replace the discovery path: {error}");
    }
    child.wait_with_output().unwrap()
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn explicit_live_pool_commands_refuse_a_blank_member_substituted_after_discovery() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-admin-member-reopen");
    let created = json(pool.create().arg("--no-mount"));
    let selected = work.path().join("selected.img");
    let replacement = work.path().join("replacement.img");
    let trace = work.path().join("discovery.trace");
    let copy = || fs::copy(&pool.member, &selected).unwrap();
    let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let held = fs::read(&claim).unwrap();
    let get_workers = || json(ctl().args(["pool", "get", &pool.name, "perf.write-workers"]));
    copy();
    success(ctl().args(["pool", "set", &pool.name, "perf.write-workers=2", "--devices"]).arg(&selected).output().unwrap());
    assert_eq!(get_workers()["value"], 2);
    let status = json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&selected));
    assert_eq!(status["pid"], owner["pid"]);

    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let substitute = |args: &[&str]| {
        let size = copy();
        File::create(&replacement).unwrap().set_len(size).unwrap();
        let before = digest(&replacement);
        let output = replace_discovered_pool_member(&trace, &[&selected], &replacement, args);
        assert_eq!(digest(&selected), before);
        output
    };
    let status = substitute(&["pool", "status", &pool.name, "--json"]);
    let set = substitute(&["pool", "set", &pool.name, "perf.write-workers=3"]);
    let workers = get_workers();
    let export = substitute(&["pool", "export", &pool.name, "--force"]);
    assert_eq!([&status, &set, &export].map(|output| output.status.code()), [Some(1); 3],
        "status={status:?}, set={set:?}, workers={workers}, export={export:?}, claim_exists={}", claim.exists());
    assert!(status.stderr.is_empty(), "{status:?}");
    let report: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains("decode label"), "{report}");
    for output in [set, export] {
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("decode label"), "{output:?}");
    }
    assert_eq!(workers["value"], 2);
    assert_eq!(json(ctl().args(["pool", "status", &pool.name]))["pid"], owner["pid"]);
    assert_eq!(fs::read(&claim).unwrap(), held);
    copy();
    success(ctl().args(["pool", "export", &pool.name, "--devices"]).arg(&selected).output().unwrap());
}

#[test]
#[ignore = "requires Linux FUSE, strace and writable TideFS runtime directories"]
fn explicit_snapshot_commands_refuse_a_blank_member_substituted_after_discovery() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "snapshot-member-reopen");
    json(pool.create().arg("--no-mount"));
    fs::create_dir(&pool.mount).unwrap();
    let owner = json(ctl().args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
        .arg("--mountpoint").arg(&pool.mount));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let target = format!("{}@retained", pool.name);
    success(ctl().args(["snapshot", "create", &target]).output().unwrap());

    let selected = work.path().join("selected.img");
    let replacement = work.path().join("replacement.img");
    let trace = work.path().join("discovery.trace");
    let list = ["snapshot", "list", &pool.name];
    let hold = ["snapshot", "hold", &pool.name, "retained"];
    let holds = || success(ctl().args(["snapshot", "holds", &pool.name, "retained"]).output().unwrap());
    fs::copy(&pool.member, &selected).unwrap();
    let inventory = success(ctl().args(list).arg("--devices").arg(&selected).output().unwrap());
    assert!(String::from_utf8_lossy(&inventory).contains("snapshot 'retained'"));
    assert!(String::from_utf8_lossy(&holds()).contains("holds=0"));

    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let substitute = |args: &[&str]| {
        let size = fs::copy(&pool.member, &selected).unwrap();
        File::create(&replacement).unwrap().set_len(size).unwrap();
        let blank = digest(&replacement);
        let output = replace_discovered_pool_member(&trace, &[&selected], &replacement, args);
        assert_eq!(digest(&selected), blank);
        output
    };
    let listed = substitute(&list);
    let changed = substitute(&hold);
    let count = String::from_utf8(holds()).unwrap();
    assert_eq!([listed.status.code(), changed.status.code()], [Some(1); 2],
        "list={listed:?}, hold={changed:?}, observed holds={count}");
    for output in [listed, changed] {
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("decode label"), "{output:?}");
    }
    assert!(count.contains("holds=0"), "{count}");
    assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);
    assert_eq!(fs::read(&claim).unwrap(), held);

    fs::copy(&pool.member, &selected).unwrap();
    success(ctl().args(hold).arg("--devices").arg(&selected).output().unwrap());
    assert!(String::from_utf8_lossy(&holds()).contains("holds=1"));
    pool.export();
    let exported = success(ctl().args(["snapshot", "holds", &pool.name, "retained", "--devices"])
        .arg(&pool.member).output().unwrap());
    assert!(String::from_utf8_lossy(&exported).contains("holds=1"));
}

#[test]
#[ignore = "requires /dev/full, /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn fresh_import_preserves_ready_owner_when_json_stdout_fails() {
    let work = tempfile::tempdir().unwrap();
    for (mounted, read_only) in [(false, true), (true, false)] {
        let suffix = if mounted { "import-stdout-mounted" } else { "import-stdout-headless" };
        let pool = Pool::new(work.path(), suffix);
        let created = json(pool.create().arg("--no-mount"));
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        json(ctl().args(["filesystem", "create", &pool.name, "--devices"]).arg(&pool.member));
        if read_only {
            success(ctl().args(["filesystem", "set", &pool.name, "access.readonly=on", "--devices"])
                .arg(&pool.member).output().unwrap());
        }
        let mut import = ctl();
        import.args(["pool", "import", &pool.name, "--json", "--devices"]).arg(&pool.member);
        if mounted {
            import.arg("--mountpoint").arg(&pool.mount);
        } else {
            import.arg("--no-mount");
        }
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = import.stdout(Stdio::from(full)).output().unwrap();
        let owner = ready_pool_status(&pool.name);
        assert_eq!(owner["pool_uuid"], uuid, "{owner}");
        assert_eq!(owner["state"], "Active", "{owner}");
        assert_eq!(owner["access"], if read_only { "ReadOnly" } else { "ReadWrite" }, "{owner}");
        let pid = owner["pid"].as_u64().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write JSON receipt to stdout:") && stderr.contains("No space left on device"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert!(stderr.contains(&format!("Pool '{}' ({uuid}) was imported", pool.name)), "{stderr}");
        let mode = if read_only { "read-only" } else { "read-write" };
        assert!(stderr.contains(&format!("owner PID: {pid}; import mode: {mode}")), "{stderr}");
        if mounted {
            assert_eq!(owner["mountpoint"], pool.mount.to_str().unwrap(), "{owner}");
            assert!(stderr.contains(pool.mount.to_str().unwrap()), "{stderr}");
            fs::write(pool.mount.join("still-available"), b"ok").unwrap();
        } else {
            assert!(owner["mountpoint"].is_null(), "{owner}");
            assert!(stderr.contains("not mounted"), "{stderr}");
        }
        pool.export();
        assert!(!Path::new("/run/tidefs/import").join(&uuid).exists());
        let offline = json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member));
        assert_eq!(offline["state"], "EXPORTED", "{offline}");
        assert_eq!(offline["pool_uuid"], created["pool_guid"], "{offline}");
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn background_import_reports_persisted_read_only_access() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "headless-readonly");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    json(ctl().args(["filesystem", "create", &pool.name, "--devices"]).arg(&pool.member));
    success(ctl()
        .args(["filesystem", "set", &pool.name, "access.readonly=on", "--devices"])
        .arg(&pool.member).output().unwrap());

    let import = || {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member);
        command
    };
    let report = json(&mut import());
    assert_eq!(report["already_owned"], false);
    let status = json(ctl().args(["pool", "status", &pool.name]));
    pool.export();
    assert_eq!(status["pid"], report["pid"]);
    assert_eq!(status["access"], "ReadOnly", "{status}");
    assert_eq!(report["read_only"], true, "{report}");

    let text = String::from_utf8(success(import().output().unwrap())).unwrap();
    pool.export();
    assert!(text.contains("import mode: read-only\n"), "{text}");
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn headless_owner_requires_a_complete_bounded_status_request() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use tidefs_vfs_engine::{
        LivePoolAdminCommand, LivePoolAdminOutput, LivePoolAdminRequest, LivePoolAdminResponse,
        LivePoolAdminResponseBody, MAX_LIVE_POOL_ADMIN_REQUEST_BYTES,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "headless-request-framing");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let imported = json(ctl()
        .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    let uuid = imported["pool_uuid"].as_str().unwrap();
    let socket = Path::new("/run/tidefs/pools").join(uuid).join("owner.sock");
    let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolStatus, &pool.name);
    request.pool_uuid = Some(uuid.to_owned());
    request.output = LivePoolAdminOutput::MachineJson;
    let request = serde_json::to_string(&request).unwrap();
    let exchange = |frame: &str| {
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(8))).unwrap();
        stream.write_all(frame.as_bytes()).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        assert!(reply.ends_with('\n'), "{reply:?}");
        serde_json::from_str::<LivePoolAdminResponse>(&reply).unwrap()
    };
    let incomplete = exchange(&request);
    let complete = exchange(&format!("{request}\n"));
    let padding = MAX_LIVE_POOL_ADMIN_REQUEST_BYTES - request.len() - 1;
    let exact = exchange(&format!("{request}{}\n", " ".repeat(padding)));
    let oversized = exchange(&format!("{request}{}\n", " ".repeat(padding + 1)));
    pool.export();

    assert_eq!(oversized.exit_code, 2, "oversized request returned success");
    let LivePoolAdminResponseBody::Error { message, .. } = oversized.body else {
        panic!("expected a malformed request error: {oversized:?}");
    };
    assert!(message.contains("request exceeds 1048576 bytes"), "{message}");
    assert_eq!(exact.exit_code, 0, "{exact:?}");
    assert_eq!(incomplete.exit_code, 2, "{incomplete:?}");
    let LivePoolAdminResponseBody::Error { message, .. } = incomplete.body else {
        panic!("expected a malformed request error: {incomplete:?}");
    };
    assert!(message.contains("missing newline terminator"), "{message}");
    assert_eq!(complete.exit_code, 0, "{complete:?}");
    let LivePoolAdminResponseBody::MachineJson(status) = complete.body else {
        panic!("expected a Pool status report: {complete:?}");
    };
    let status: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["pool_name"], pool.name);
    assert_eq!(status["pool_uuid"], uuid);
    assert_eq!(status["pid"], imported["pid"]);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn headless_owner_bounds_the_whole_status_request_read() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use tidefs_vfs_engine::{
        LivePoolAdminCommand, LivePoolAdminRequest, LivePoolAdminResponse,
        LivePoolAdminResponseBody,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "headless-request-deadline");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let imported = json(ctl()
        .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    let uuid = imported["pool_uuid"].as_str().unwrap();
    let socket = Path::new("/run/tidefs/pools").join(uuid).join("owner.sock");
    let mut stream = UnixStream::connect(socket).unwrap();
    let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolStatus, &pool.name);
    request.pool_uuid = Some(uuid.to_owned());
    let request = serde_json::to_string(&request).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    stream.write_all(&request.as_bytes()[..1]).unwrap();
    // Both waits are shorter than the per-read timeout, but together they
    // exceed the budget for the complete frame.
    thread::sleep(Duration::from_secs(3));
    stream.write_all(&request.as_bytes()[1..]).unwrap();
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    let result = reader.read_line(&mut reply);
    drop(reader);
    let status = json(ctl().args(["pool", "status", &pool.name]));
    pool.export();

    assert!(result.is_ok(), "owner kept waiting after partial progress: {result:?}");
    let response: LivePoolAdminResponse = serde_json::from_str(&reply).unwrap();
    assert_eq!(response.exit_code, 2);
    let LivePoolAdminResponseBody::Error { message, .. } = response.body else {
        panic!("expected a timed-out request error: {response:?}");
    };
    assert_eq!(message, "live-owner request deadline elapsed");
    assert_eq!(status["pid"], imported["pid"]);
    assert_eq!(status["pool_uuid"], uuid);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn live_import_keeps_explicit_member_paths_off_the_owner_request() {
    use std::ffi::OsStr;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::{ffi::OsStrExt, fs::symlink, net::UnixStream};
    use tidefs_vfs_engine::{
        LivePoolAdminArg, LivePoolAdminCommand, LivePoolAdminOutput, LivePoolAdminRequest,
        LivePoolAdminResponse, LivePoolAdminResponseBody,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "headless-local-member-path");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let import = |member: &Path| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(member);
        command
    };
    let owner = json(&mut import(&pool.member));
    let uuid = owner["pool_uuid"].as_str().unwrap();
    let alias = work.path().join(OsStr::from_bytes(b"selected-\xff.img"));
    symlink(&pool.member, &alias).unwrap();
    let full = File::options().write(true).open("/dev/full").unwrap();
    let lost = import(&alias).arg("--json").stdout(Stdio::from(full)).output().unwrap();
    let reused = json(&mut import(&alias));
    let blank = work.path().join(OsStr::from_bytes(b"selected-\xfe.img"));
    File::create(&blank).unwrap().set_len(fs::metadata(&pool.member).unwrap().len()).unwrap();
    let refused = import(&blank).arg("--json").output().unwrap();

    // The running daemon rejects the retired field. Successful reuse above
    // therefore cannot depend on sending either path over the owner socket.
    let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::PoolImport, &pool.name);
    request.pool_uuid = Some(uuid.to_owned());
    request.output = LivePoolAdminOutput::MachineJson;
    request.args.0.insert("no_mount".into(), LivePoolAdminArg::Bool(true));
    request.args.0.insert("devices".into(), LivePoolAdminArg::Array(vec![
        LivePoolAdminArg::String(pool.member.to_str().unwrap().to_owned()),
    ]));
    let socket = Path::new("/run/tidefs/pools").join(uuid).join("owner.sock");
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(8))).unwrap();
    writeln!(stream, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).unwrap();
    assert!(reply.ends_with('\n'), "{reply:?}");
    let rejected: LivePoolAdminResponse = serde_json::from_str(&reply).unwrap();
    pool.export();

    assert_eq!(reused["pid"], owner["pid"]);
    assert_eq!(reused["pool_uuid"], uuid);
    assert_eq!(reused["already_owned"], true);
    let stderr = String::from_utf8_lossy(&lost.stderr);
    assert_eq!(lost.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("failed to write live Pool import JSON to stdout:"), "{stderr}");
    assert!(stderr.contains(&format!("Pool '{}' ({uuid}): already imported; reused", pool.name)), "{stderr}");
    assert!(stderr.contains(&format!("owner (pid {})", reused["pid"])), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("already_owned").is_none(), "{report}");
    assert_eq!(rejected.exit_code, 2, "{rejected:?}");
    let LivePoolAdminResponseBody::Error { message, .. } = rejected.body else {
        panic!("expected a malformed request error: {rejected:?}");
    };
    assert!(message.contains("unsupported argument 'devices'"), "{message}");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_repair_refusals_report_the_serving_pool_identity() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "mounted-repair-identity");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let digest = |member: &Path| {
        blake3::Hasher::new()
            .update_reader(File::open(member).unwrap())
            .unwrap()
            .finalize()
    };

    for (mode, reason) in [(None, "no-repair-needed"), (Some("--read-only"), "read-only-owner")] {
        let options: Vec<_> = mode.into_iter().collect();
        pool.mount_again(&options);
        assert_eq!(ready_pool_status(&pool.name)["pool_uuid"], uuid);
        let before = digest(&pool.member);
        let output = ctl().args(["pool", "repair", &pool.name, "--json"]).output().unwrap();
        let after = digest(&pool.member);
        pool.export();

        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["pool"], pool.name, "{report}");
        assert_eq!(report["pool_name"], pool.name, "{report}");
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["outcome"], "refused", "{report}");
        assert_eq!(report["refusal"]["code"], reason, "{report}");
        assert_eq!(report["repair_writeback"], false, "{report}");
        assert_eq!(before, after, "repair refusal changed the member");
    }
}

fn assert_repair_admission_refusal(pool: &str, owner: &Value, code: &str, message: &str) {
    let output = ctl().args(["pool", "repair", pool, "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pool_uuid"], owner["pool_uuid"], "repair admission did not identify the Pool: {report}");
    assert_eq!(report["pool"], pool, "missing structured repair refusal: {report}");
    assert_eq!(report["owner_state"], "PoolDatasetOwner", "{report}");
    assert_eq!(report["pool_name"], pool, "{report}");
    assert_eq!(report["state_source"], "live-owner", "{report}");
    assert_eq!(report["outcome"], "refused", "{report}");
    assert_eq!(report["refusal"]["code"], code, "{report}");
    assert!(report["refusal"]["message"].as_str().unwrap().contains(message), "{report}");
    for field in ["pass", "repair_attempted", "repair_completed", "repair_writeback", "authenticated_root_published"] {
        assert_eq!(report[field], false, "{report}");
    }
    assert_eq!(report["receipt_publication"], "not-attempted", "{report}");
    assert_eq!(report["authenticated_root_state"], "not-started", "{report}");
    assert_eq!(report.get("initial_scrub"), Some(&Value::Null), "{report}");
}

#[test]
#[ignore = "requires mount permissions and writable TideFS runtime directories"]
fn headless_pool_repair_reports_admission_refusal() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "headless-repair-admission");
    json(pool.create().arg("--no-mount"));
    json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let owner = ready_pool_status(&pool.name);
    let fingerprint = || {
        let member = File::open(&pool.member).unwrap();
        let modified = member.metadata().unwrap().modified().unwrap();
        (modified, blake3::Hasher::new().update_reader(member).unwrap().finalize())
    };
    let before = fingerprint();
    assert_repair_admission_refusal(&pool.name, &owner, "writable-root-required", "needs the live writable root");
    assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);
    assert_eq!(fingerprint(), before);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_pool_destroy_reports_headless_and_child_only_imports() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "headless-destroy");
    json(pool.create().arg("--no-mount"));
    let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let dataset = format!("{}/child", pool.name);
    json(ctl().args(["filesystem", "create", &dataset, "--no-mount"]));
    let uuid = owner["pool_uuid"].as_str().unwrap();
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let member_state = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        (blake3::Hasher::new().update_reader(file).unwrap().finalize(), modified)
    };
    let refuse = |mounted| {
        let before = member_state();
        let held = fs::read(&claim).unwrap();
        let mut command = ctl();
        command.args(["pool", "destroy", &pool.name, "--force", "--zero-superblock"]);
        let text = command.output().unwrap();
        let output = command.arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["code"], "live-owner-pool-destroy-refused", "{report}");
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["pid"], owner["pid"], "{report}");
        assert_eq!(report["mounted_dataset_refusal"], mounted, "destroy misreported mounted filesystems: {report}");
        let (state, reason) = if mounted {
            ("DestroyRefusedLiveOwnerMounted", "filesystems are mounted")
        } else {
            ("DestroyRefusedLiveOwner", "no filesystems are mounted")
        };
        assert_eq!(report["state"], state, "{report}");
        assert!(report["mountpoint"].is_null(), "{report}");
        assert_eq!(report["shutdown_requested"], false, "{report}");
        assert_eq!(report["label_superblock_action"], "none", "{report}");
        assert_eq!(text.status.code(), Some(1), "{text:?}");
        assert!(text.stdout.is_empty(), "{text:?}");
        assert!(String::from_utf8_lossy(&text.stderr).contains(reason), "{text:?}");
        let full = File::options().write(true).open("/dev/full").unwrap();
        let lost = command.stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&lost.stderr);
        assert_eq!(lost.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write live Pool destroy JSON to stdout:"), "{stderr}");
        assert!(stderr.contains(&format!("Pool '{}' ({uuid}):", pool.name)), "{stderr}");
        assert!(stderr.contains(reason) && !stderr.contains("panicked"), "{stderr}");
        assert_eq!(member_state(), before);
        assert_eq!(fs::read(&claim).unwrap(), held);
        assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);
    };

    refuse(false);
    let child = work.path().join("child");
    fs::create_dir(&child).unwrap();
    json(ctl().args(["filesystem", "mount", &dataset]).arg(&child));
    refuse(true);
    assert!(Command::new("mountpoint").arg("-q").arg(&child).status().unwrap().success());
    pool.export();
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn pool_import_no_mount_keeps_a_live_owner_until_export() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "headless");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let short = work.path().join("short-member.img");
    let full_size = fs::copy(&pool.member, &short).unwrap();
    let short_size = full_size / 2;
    File::options().write(true).open(&short).unwrap().set_len(short_size).unwrap();
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let manifest = Path::new("/run/tidefs/pools").join(&uuid).join("owner.json");
    let digest_short = || blake3::Hasher::new().update_reader(File::open(&short).unwrap()).unwrap().finalize();
    let short_before = digest_short();
    let short_error = format!("member has {short_size} bytes, label declares {full_size}");
    for read_only in [None, Some("--read-only")] {
        let output = ctl().args(["pool", "import", &pool.name, "--no-mount", "--json", "--devices"])
            .arg(&short).args(read_only).output().unwrap();
        if output.status.success() {
            pool.export();
            panic!("shortened member started a fresh owner: {output:?}");
        }
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
        assert!(report["error"].as_str().unwrap().contains(&short_error), "{report}");
        assert!(!claim.exists() && !manifest.exists());
        assert_eq!(digest_short(), short_before);
    }
    let imported = json(ctl()
        .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    assert_eq!(imported["state"], "Active");
    assert_eq!(imported["owner_kind"], "fuse");
    assert!(imported["mountpoint"].is_null());
    assert!(!pool.mount.exists());
    let refused = ctl().args(["pool", "import", &pool.name, "--no-mount", "--json", "--devices"])
        .arg(&short).output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains(&short_error), "{report}");
    let pid = imported["pid"].as_u64().unwrap();
    for fd in fs::read_dir(format!("/proc/{pid}/fd")).unwrap() {
        match fs::read_link(fd.unwrap().path()) {
            Ok(path) => assert_ne!(path, Path::new("/dev/fuse")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => panic!("inspect unmounted owner file descriptor: {error}"),
        }
    }
    let status = json(ctl().args(["pool", "status", &pool.name]));
    assert_eq!(status["pid"], imported["pid"]);
    assert!(status["mountpoint"].is_null());
    assert!(status["carrier_statfs"].is_null());
    assert!(status["physical_capacity"]["total_bytes"].as_u64().unwrap() > 0);
    let custom_lock = work.path().join("custom-locks");
    let envelope = work.path().join("missing-envelope");
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    for (flag, value, reason) in [
        ("--lock-dir", Some(&custom_lock), "standard /run/tidefs/import lock directory"),
        ("--encryption-envelope", Some(&envelope), "device-level encryption is not supported"),
        ("--range-writes", None, "--range-writes requires --owner kernel"),
    ] {
        for explicit in [false, true] {
            let mut cmd = ctl();
            cmd.args(["pool", "import", &pool.name, "--json", flag]);
            if let Some(value) = value {
                cmd.arg(value);
            }
            if explicit {
                cmd.arg("--devices").arg(&pool.member);
            }
            let output = cmd.output().unwrap();
            if output.status.success() {
                pool.export();
                panic!("unsupported import option {flag} reported success: {output:?}");
            }
            assert_eq!(output.status.code(), Some(1), "{flag}: {output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
            assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        }
    }
    let text = ctl().args(["pool", "import", &pool.name, "--range-writes", "--devices"])
        .arg(&pool.member).output().unwrap();
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    assert_eq!(text.stderr, b"tidefsctl pool import: --range-writes requires --owner kernel\n");
    assert!(!custom_lock.exists() && !envelope.exists());
    assert_eq!(digest(), before);
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let blank_state = || {
        let file = File::open(&blank).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new()
            .update_reader(file)
            .unwrap()
            .finalize();
        (digest, modified)
    };
    let blank_before = blank_state();
    for paths in [[&pool.member, &blank], [&blank, &pool.member]] {
        let output = ctl()
            .args([
                "pool",
                "import",
                &pool.name,
                "--no-mount",
                "--json",
                "--devices",
            ])
            .args(paths)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "unused import path: {output:?}"
        );
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("pid").is_none() && report.get("already_owned").is_none());
        assert!(
            report["error"]
                .as_str()
                .unwrap()
                .contains("every supplied device"),
            "{report}"
        );
    }
    assert_eq!(digest(), before);
    assert_eq!(blank_state(), blank_before);
    let named = json(ctl().args(["pool", "import", &pool.name]));
    assert_eq!(named["pid"], imported["pid"]);
    assert_eq!(named["already_owned"], true);
    let again = json(ctl()
        .args(["pool", "import", &pool.name, "--lock-dir", "/run/tidefs/import", "--devices"])
        .arg(&pool.member));
    assert_eq!(again["pid"], imported["pid"]);
    assert_eq!(again["already_owned"], true);
    assert!(again["mountpoint"].is_null());
    assert_eq!(again["pool_name"], pool.name);
    assert_eq!(again["pool_uuid"], uuid);
    for explicit in [false, true] {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--no-mount"]);
        if explicit {
            command.arg("--devices").arg(&pool.member);
        }
        let text = String::from_utf8(success(command.output().unwrap())).unwrap();
        assert_eq!(text, format!(
            "pool already imported: {}\n  owner:      fuse (pid {pid})\n  mountpoint: not mounted\n  import mode: read-write\n",
            pool.name,
        ));
    }
    let child = format!("{}/child", pool.name);
    json(ctl().args(["fs", "create", &child, "--no-mount"]));
    let listed = json(ctl().args(["pool", "list"]));
    assert!(listed["pools"].as_array().unwrap().iter()
        .any(|row| row["pool_name"] == pool.name && row["pool_uuid"] == uuid));
    let status = json(ctl().args(["pool", "status"]));
    assert!(status["pools"].as_array().unwrap().iter()
        .any(|row| row["pool_uuid"] == uuid && row["status"]["pid"] == pid));
    let datasets = json(ctl().args(["dataset", "list"]));
    assert!(datasets["items"].as_array().unwrap().iter().any(|row| row["name"] == child));
    let text = String::from_utf8(success(ctl().args(["pool", "export", &pool.name]).output().unwrap())).unwrap();
    assert_eq!(text, format!(
        "pool exported: {}\n  owner:      fuse (pid {pid})\n  mountpoint: \n  action:     live owner shutdown and Pool export completed\n",
        pool.name,
    ));
    assert!(!claim.exists() && !manifest.exists());
    let reopened = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    assert_eq!(reopened["pool_uuid"], uuid);
    let exported = json(ctl().args(["pool", "export", &pool.name, "--devices"]).arg(&pool.member));
    assert_eq!(exported["pool_name"], pool.name);
    assert_eq!(exported["pool_uuid"], uuid);
    assert_eq!(exported["shutdown_completed"], true);
    assert!(!claim.exists() && !manifest.exists());
    let scan = json(ctl().args(["pool", "scan", "--devices"]).arg(&pool.member));
    assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED");
    assert!(!ctl().args(["pool", "status", &pool.name]).output().unwrap().status.success());
}

#[test]
fn pool_import_invalid_mount_options_preserve_output_format() {
    let work = tempfile::tempdir().unwrap();
    let mount = work.path().join("mount");
    let member = work.path().join("missing.img");
    let conflict = "--no-mount and --mountpoint cannot be used together";
    for owner in ["userspace", "kernel"] {
        for (no_mount, devices, reason) in [
            (true, true, conflict),
            (true, false, conflict),
            (false, false, "--mountpoint requires --devices"),
        ] {
            for machine in [true, false] {
                let mut command = ctl();
                command.args(["pool", "import", "exact", "--owner", owner, "--read-only", "--mountpoint"])
                    .arg(&mount).args(no_mount.then_some("--no-mount"));
                if devices {
                    command.arg("--devices").arg(&member);
                }
                let result = command.args(machine.then_some("--json")).output().unwrap();
                if machine {
                    assert!(result.stderr.is_empty(), "{result:?}");
                    let report: Value = serde_json::from_slice(&result.stdout)
                        .unwrap_or_else(|error| panic!("expected a JSON refusal: {error}: {result:?}"));
                    assert_eq!(report["ok"], false, "{report}");
                    assert_eq!(report["pool_name"], "exact", "{report}");
                    assert_eq!(report["error"], reason, "{report}");
                    if owner == "kernel" {
                        assert_eq!(report["owner"], "kernel", "{report}");
                    }
                    for field in ["pid", "mountpoint", "pool_uuid", "already_owned"] {
                        assert!(report.get(field).is_none(), "{report}");
                    }
                } else {
                    assert!(result.stdout.is_empty(), "{result:?}");
                    assert!(String::from_utf8_lossy(&result.stderr).starts_with(&format!("tidefsctl pool import: {reason}")), "{result:?}");
                }
                assert_eq!(result.status.code(), Some(1), "{result:?}");
                assert!(!mount.exists(), "{result:?}");
            }
        }
    }
}

#[test]
fn kernel_access_flags_conflict_is_reported_in_the_requested_format() {
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("not-opened");
    let path = path.to_str().unwrap();
    let reason = "--read-only and --range-writes cannot be used together";
    for (surface, subject_field, subject, argv) in [
        ("pool import", "pool_name", "exact", vec!["pool", "import", "exact", "--no-mount", "--devices", path]),
        ("filesystem mount", "target", "exact/root", vec!["filesystem", "mount", "exact/root", path]),
    ] {
        for machine in [true, false] {
            let result = ctl().args(&argv).args(["--owner", "kernel", "--read-only", "--range-writes"])
                .args(machine.then_some("--json")).output().unwrap();
            assert!(!result.status.success(), "{result:?}");
            if machine {
                assert!(result.stderr.is_empty(), "{result:?}");
                let report: Value = serde_json::from_slice(&result.stdout)
                    .unwrap_or_else(|error| panic!("expected a JSON refusal: {error}: {result:?}"));
                assert_eq!(report["ok"], false, "{report}");
                assert_eq!(report["owner"], "kernel", "{report}");
                assert_eq!(report[subject_field], subject, "{report}");
                assert_eq!(report["error"], reason, "{report}");
                assert!(report.get("read_only").is_none(), "{report}");
            } else {
                assert!(result.stdout.is_empty(), "{result:?}");
                assert!(String::from_utf8_lossy(&result.stderr).starts_with(&format!("tidefsctl {surface}: {reason}")), "{result:?}");
            }
            assert_eq!(result.status.code(), Some(1), "{result:?}");
        }
        for mode in ["--read-only", "--range-writes"] {
            let result = ctl().args(&argv).args(["--owner", "kernel", mode, "--json"]).output().unwrap();
            let report: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(result.status.code(), Some(1), "{result:?}");
            assert_eq!(report["ok"], false, "{report}");
            assert!(report["error"].as_str().unwrap().contains("No such file or directory"), "{report}");
        }
    }
}

#[test]
#[ignore = "requires /dev/full, /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn kernel_import_refuses_before_changing_exported_or_live_pool() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "kernelrefusal");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let assert_full_stdout_refusal = |mut command: Command, reason: &str| {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let result = command.arg("--json").stdout(Stdio::from(full)).output().unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(reason), "{stderr}");
        assert!(stderr.contains("failed to write JSON kernel import refusal to stdout:") && stderr.contains("No space left on device"), "{stderr}");
    };
    for (mode, flags, reason) in [
        ("kernel", &[][..], "kernel Pool import requires --no-mount"),
        ("native", &["--no-mount"][..], "kernel Pool import requires --no-mount"),
        ("native", &["--no-mount", "--read-only", "--range-writes"][..], "--read-only and --range-writes cannot be used together"),
        ("kernel", &["--no-mount", "--read-only"][..], "kernel Pool import requires one whole block device"),
    ] {
        let command = || {
            let mut command = ctl();
            command.args(["pool", "import", &pool.name, "--owner", mode])
                .args(flags).arg("--devices").arg(&pool.member);
            command
        };
        let result = command().arg("--json").output().unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let error: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(error["owner"], "kernel");
        assert_eq!(error["ok"], false);
        assert!(error["error"].as_str().unwrap().contains(reason), "{error}");
        assert!(result.stderr.is_empty(), "{result:?}");
        assert_full_stdout_refusal(command(), error["error"].as_str().unwrap());
        assert_eq!(digest(), before);
        assert!(!pool.mount.exists());
    }
    let imported = json(ctl().args(["pool", "import", &pool.name, "--owner", "userspace", "--devices"])
        .arg(&pool.member).arg("--mountpoint").arg(&pool.mount));
    assert_eq!(imported["owner_kind"], "fuse");
    let result = ctl().args(["pool", "import", &pool.name, "--owner", "kernel"])
        .output().unwrap();
    let mut command = ctl();
    command.args(["pool", "import", &pool.name, "--owner", "kernel"]);
    assert_full_stdout_refusal(command, "kernel Pool import requires --no-mount");
    let status = json(ctl().args(["pool", "status", &pool.name]));
    pool.export();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr)
        .contains("kernel Pool import requires --no-mount and either --read-only or --range-writes"), "{result:?}");
    assert_eq!(status["pid"], imported["pid"]);
    assert_eq!(status["mountpoint"], imported["mountpoint"]);
}

#[cfg(feature = "replication-io")]
#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn live_full_vfssend1_does_not_buffer_the_stream() {
    use std::io::Read;

    const MIB: usize = 1 << 20;
    const PAYLOAD: usize = 80 * MIB;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-send-bounded");
    File::options().write(true).open(&pool.member).unwrap().set_len(512 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    {
        use std::io::Write;
        let mut data = File::create(pool.mount.join("data")).unwrap();
        let mut chunk = vec![0; MIB];
        for i in 0..(PAYLOAD / MIB) {
            blake3::Hasher::new().update(&i.to_le_bytes()).finalize_xof().fill(&mut chunk);
            data.write_all(&chunk).unwrap();
            data.sync_all().unwrap();
        }
    }
    let snapshot = format!("{}@retained", pool.name);
    success(ctl().args(["snapshot", "create", &snapshot]).output().unwrap());
    let witness = pool.mount.join("current");
    fs::write(&witness, b"live full send witness").unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    pool.export();
    pool.mount_again(&[]);

    let proc = PathBuf::from(format!("/proc/{}", pool.child.as_ref().unwrap().id()));
    let memory_kib = |field: &str| -> u64 {
        let status = fs::read_to_string(proc.join("status")).unwrap();
        status.lines().find_map(|line| line.strip_prefix(field))
            .unwrap().split_whitespace().next().unwrap().parse().unwrap()
    };
    fs::write(proc.join("clear_refs"), b"5").unwrap();
    let before = memory_kib("VmHWM:");
    let output = work.path().join("stream.vfs");
    let send = |dest: &Path| bounded_mount_ctl(
        &pool.mount, &["snapshot", "send", &pool.name, "--output", dest.to_str().unwrap()],
    );
    success(send(&output));
    let after = memory_kib("VmHWM:");
    let bytes = fs::metadata(&output).unwrap().len();
    assert!(bytes >= (2 * PAYLOAD) as u64, "retained root or current payload missing: {bytes}");
    let mut magic = [0; 8];
    File::open(&output).unwrap().read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"VFSSEND1");
    assert!(after.saturating_sub(before) < 64 * 1024,
        "live owner buffered the stream: {bytes} bytes, peak RSS {before} -> {after} KiB");

    let full = work.path().join("small-output");
    fs::create_dir(&full).unwrap();
    let _mount = TestTmpfs::mount(&full, "2m");
    let refused = send(&full.join("no-space.vfs"));
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("No space left on device"), "{refused:?}");
    assert_eq!(fs::read_dir(&full).unwrap().count(), 0);
    assert_eq!(fs::read(witness).unwrap(), b"live full send witness");
    pool.export();
}

#[cfg(feature = "replication-io")]
#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn live_vfssend2_writes_without_collecting_encoded_bytes() {
    use std::io::{Read, Write};

    const MIB: usize = 1 << 20;
    const PAYLOAD: usize = 56 * MIB;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-v2-send-stage");
    File::options().write(true).open(&pool.member).unwrap().set_len(512 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    {
        let mut data = File::create(pool.mount.join("data")).unwrap();
        let mut chunk = vec![0; MIB];
        for i in 0..(PAYLOAD / MIB) {
            blake3::Hasher::new().update(&i.to_le_bytes()).finalize_xof().fill(&mut chunk);
            data.write_all(&chunk).unwrap();
            data.sync_all().unwrap();
        }
    }
    let snapshot = format!("{}@retained", pool.name);
    success(ctl().args(["snapshot", "create", &snapshot]).output().unwrap());
    let witness = pool.mount.join("current");
    fs::write(&witness, b"live VFSSEND2 witness").unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    pool.export();
    pool.mount_again(&[]);

    let proc = PathBuf::from(format!("/proc/{}", pool.child.as_ref().unwrap().id()));
    let peak = || -> u64 {
        let status = fs::read_to_string(proc.join("status")).unwrap();
        status.lines().find_map(|line| line.strip_prefix("VmHWM:"))
            .unwrap().split_whitespace().next().unwrap().parse().unwrap()
    };
    fs::write(proc.join("clear_refs"), b"5").unwrap();
    let before = peak();
    let send = |dest: &Path| bounded_mount_ctl(
        &pool.mount, &["snapshot", "send", &pool.name, "--format", "vfssend2",
            "--output", dest.to_str().unwrap()],
    );
    let host = work.path().join("stream.vfs");
    success(send(&host));
    let after = peak();
    let bytes = fs::metadata(&host).unwrap().len();
    assert!(bytes >= (2 * PAYLOAD) as u64, "retained root or current payload missing: {bytes}");
    let mut magic = [0; 8];
    File::open(&host).unwrap().read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"VFSSEND2");
    let growth_kib = after.saturating_sub(before);
    eprintln!("live VFSSEND2: {bytes} bytes, peak RSS {before} -> {after} KiB");
    assert!(growth_kib < 184 * 1024, "live owner retained duplicate VFSSEND2 payloads");

    let output_dir = work.path().join("small-output");
    fs::create_dir(&output_dir).unwrap();
    let _mount = TestTmpfs::mount(&output_dir, "2m");
    let refused = send(&output_dir.join("no-space.vfs"));
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("No space left on device"), "{refused:?}");
    assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
    let same_mount = pool.mount.join("stream.vfs");
    success(send(&same_mount));
    let digest = |path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    assert_eq!(digest(&same_mount), digest(&host));
    let refused = send(&same_mount);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(digest(&same_mount), digest(&host));
    assert_eq!(fs::read(witness).unwrap(), b"live VFSSEND2 witness");
    pool.export();
}

#[cfg(feature = "replication-io")]
#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn live_incremental_vfssend1_does_not_buffer_the_stream() {
    use std::io::Write;
    use tidefs_local_filesystem::{ChangedRecordExport, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};

    const MIB: usize = 1 << 20;
    const PAYLOAD: usize = 80 * MIB;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-incremental-bounded");
    File::options().write(true).open(&pool.member).unwrap().set_len(512 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let base = {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path().join("fixture-root"), std::slice::from_ref(&pool.member), &pool.name,
            PoolRedundancyPolicy::default(), StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
        ).unwrap();
        fs.create_file("/unchanged", 0o644).unwrap();
        fs.write_file("/unchanged", 0, b"unchanged base witness").unwrap();
        fs.sync_all().unwrap();
        let base = fs.create_snapshot("base").unwrap().source_root;
        fs.close_mounted().unwrap();
        base
    };
    let key = [base.transaction_id, base.generation, base.superblock_checksum.get()]
        .into_iter().flat_map(u64::to_le_bytes).map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    pool.mount_again(&[]);
    {
        let mut data = File::create(pool.mount.join("delta")).unwrap();
        let mut chunk = vec![0; MIB];
        for i in 0..(PAYLOAD / MIB) {
            blake3::Hasher::new().update(&i.to_le_bytes()).finalize_xof().fill(&mut chunk);
            data.write_all(&chunk).unwrap();
            data.sync_all().unwrap();
        }
    }
    pool.export();
    pool.mount_again(&[]);

    let proc = PathBuf::from(format!("/proc/{}", pool.child.as_ref().unwrap().id()));
    let peak = || -> u64 {
        let status = fs::read_to_string(proc.join("status")).unwrap();
        status.lines().find_map(|line| line.strip_prefix("VmHWM:"))
            .unwrap().split_whitespace().next().unwrap().parse().unwrap()
    };
    fs::write(proc.join("clear_refs"), b"5").unwrap();
    let before = peak();
    let send = |dest: &Path, key: &str| bounded_mount_ctl(
        &pool.mount, &["snapshot", "send", &pool.name, "--incremental", "--from-root", key,
            "--output", dest.to_str().unwrap()],
    );
    let output = work.path().join("delta.vfs");
    success(send(&output, &key));
    let after = peak();
    let bytes = fs::metadata(&output).unwrap().len();
    assert!(bytes >= PAYLOAD as u64, "changed payload missing: {bytes}");
    assert!(after.saturating_sub(before) < 64 * 1024,
        "live owner buffered the incremental stream: {bytes} bytes, peak RSS {before} -> {after} KiB");

    let wire = fs::read(&output).unwrap();
    let decoded = ChangedRecordExport::decode(&wire).unwrap();
    assert!(decoded.incremental);
    assert_eq!(decoded.from_root, Some(base));
    assert!(!decoded.roots.iter().flat_map(|root| &root.records).any(|record|
        record.payload.windows(b"unchanged base witness".len()).any(|window| window == b"unchanged base witness")));
    let same_mount = pool.mount.join("delta.vfs");
    success(send(&same_mount, &key));
    let digest = |file: File| blake3::Hasher::new().update_reader(file).unwrap().finalize();
    assert_eq!(digest(File::open(&same_mount).unwrap()), blake3::hash(&wire));
    let absent = work.path().join("absent-base.vfs");
    let refused = send(&absent, &"0".repeat(48));
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("from_root not found"), "{refused:?}");
    assert!(!absent.exists());
    pool.export();
}

#[cfg(feature = "replication-io")]
#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn live_snapshot_send_refuses_a_base_without_incremental_mode() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use tidefs_vfs_engine::{
        LivePoolAdminArg, LivePoolAdminCommand, LivePoolAdminRequest, LivePoolAdminResponse,
        LivePoolAdminResponseBody,
    };

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "send-base-without-mode");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let witness = b"source payload for a valid full send";
    let payload = pool.mount.join("payload");
    fs::write(&payload, witness).unwrap();
    File::open(payload).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let status = ready_pool_status(&pool.name);
    let uuid = status["pool_uuid"].as_str().unwrap();
    let socket = Path::new("/run/tidefs/pools").join(uuid).join("owner.sock");
    let output_dir = work.path().join("output");
    fs::create_dir(&output_dir).unwrap();
    let output = output_dir.join("send.vfs");
    let send = |incremental, from_root| {
        let mut request = LivePoolAdminRequest::new(LivePoolAdminCommand::SnapshotSend, &pool.name);
        request.pool_uuid = Some(uuid.to_owned());
        request.args.0.insert("output".into(), LivePoolAdminArg::String(output.to_str().unwrap().into()));
        if let Some(value) = incremental {
            request.args.0.insert("incremental".into(), value);
        }
        if let Some(value) = from_root {
            request.args.0.insert("from_root".into(), value);
        }
        let mut socket = UnixStream::connect(&socket).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        socket.set_write_timeout(Some(Duration::from_secs(8))).unwrap();
        writeln!(socket, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        serde_json::from_str::<LivePoolAdminResponse>(&line).unwrap()
    };
    let key = LivePoolAdminArg::String("00".repeat(24));
    for (mode, base, expected) in [
        (None, Some(key.clone()), "--from-root requires --incremental"),
        (Some(LivePoolAdminArg::Bool(false)), Some(key), "--from-root requires --incremental"),
        (Some(LivePoolAdminArg::String("true".into())), None, "incremental must be a boolean"),
        (Some(LivePoolAdminArg::Bool(true)), Some(LivePoolAdminArg::U64(7)), "--from-root must be a hexadecimal string"),
    ] {
        let refused = send(mode, base);
        assert_eq!(refused.exit_code, 1, "invalid mode admitted: {refused:?}");
        assert!(matches!(refused.body, LivePoolAdminResponseBody::Error { ref message, .. }
            if message.contains(expected)), "{refused:?}");
        assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
    }
    let full = send(Some(LivePoolAdminArg::Bool(false)), Some(LivePoolAdminArg::Null));
    assert_eq!(full.exit_code, 0, "{full:?}");
    let bytes = fs::read(output).unwrap();
    let stream = tidefs_local_filesystem::ChangedRecordExport::decode(&bytes).unwrap();
    assert!(!stream.incremental && stream.from_root.is_none());
    assert!(bytes.windows(witness.len()).any(|part| part == witness));
    pool.export();
}

#[cfg(feature = "replication-io")]
#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn live_snapshot_send_refuses_a_covered_root_mount() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "send-covered-root");
    let parent = work.path().join("parent");
    pool.mount = parent.join("root");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let file = pool.mount.join("payload");
    let witness = b"payload from the exact selected root";
    fs::write(&file, witness).unwrap();
    File::open(&file).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();

    let send = |format: &str, output: &Path, explicit: bool| {
        let mut command = ctl();
        command.args(["snapshot", "send", &pool.name, "--format", format, "--output"])
            .arg(output);
        if explicit {
            command.arg("--devices").arg(&pool.member);
        }
        command.output().unwrap()
    };
    let formats = ["vfssend1", "vfssend2"];
    let before: Vec<_> = formats.iter().map(|format| {
        let path = work.path().join(format!("before-{format}"));
        success(send(format, &path, false));
        fs::read(path).unwrap()
    }).collect();

    let destination = work.path().join("output");
    fs::create_dir(&destination).unwrap();
    let output = destination.join("stream");
    {
        let _cover = TestTmpfs::mount(&parent, "1m");
        assert!(!pool.mount.exists(), "ancestor cover did not hide the root");
        for format in formats {
            for explicit in [false, true] {
                let refused = send(format, &output, explicit);
                assert_eq!(refused.status.code(), Some(1), "{format} explicit={explicit}: {refused:?}");
                assert!(refused.stdout.is_empty(), "{refused:?}");
                assert!(String::from_utf8_lossy(&refused.stderr).contains("'root' is not mounted"), "{refused:?}");
                assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
            }
        }
    }
    assert_eq!(fs::read(&file).unwrap(), witness);
    for (format, expected) in formats.into_iter().zip(before) {
        success(send(format, &output, true));
        assert_eq!(fs::read(&output).unwrap(), expected);
        fs::remove_file(&output).unwrap();
    }
    pool.export();
}

#[cfg(feature = "replication-io")]
#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn live_snapshot_send_refuses_existing_destinations() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-send-destination");
    let capacity = 64 << 20;
    File::options().write(true).open(&pool.member).unwrap().set_len(capacity).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let payload = b"synced live send destination witness";
    let witness = pool.mount.join("witness");
    fs::write(&witness, payload).unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();

    let existing = work.path().join("existing.vfs");
    let alias = work.path().join("member-link");
    fs::write(&existing, b"existing output").unwrap();
    fs::hard_link(&pool.member, &alias).unwrap();
    let send = |destination: &Path| {
        ctl().args(["snapshot", "send", &pool.name, "--output"])
            .arg(destination).output().unwrap()
    };
    for path in [&existing, &alias] {
        let output = send(path);
        assert_eq!(output.status.code(), Some(1), "{path:?}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("requires a new output file"), "{output:?}");
    }
    assert_eq!(fs::read(existing).unwrap(), b"existing output");
    assert_eq!(fs::metadata(&pool.member).unwrap().len(), capacity);
    let output_dir = work.path().join("output");
    let linked_dir = work.path().join("output-link");
    fs::create_dir(&output_dir).unwrap();
    std::os::unix::fs::symlink(&output_dir, &linked_dir).unwrap();
    success(send(&linked_dir.join("fresh.vfs")));
    let stream = fs::read(output_dir.join("fresh.vfs")).unwrap();
    assert!(stream.starts_with(b"VFSSEND1"));
    assert!(stream.windows(payload.len()).any(|bytes| bytes == payload));

    let bad_format_output = work.path().join("unknown-format.vfs");
    assert_unknown_snapshot_send_format(ctl().args([
        "snapshot", "send", &pool.name, "--output",
    ]).arg(&bad_format_output), &bad_format_output);
    assert_missing_snapshot_send_destination(ctl().args(["snapshot", "send", &pool.name]));
    assert_invalid_snapshot_send_base(
        ctl().args(["snapshot", "send", &pool.name, "--output"]).arg(&bad_format_output),
        &bad_format_output,
    );

    let on_mount = pool.mount.join("same-pool.vfs");
    let send_on_mount = || {
        bounded_mount_ctl(
            &pool.mount,
            &["snapshot", "send", &pool.name, "--output", on_mount.to_str().unwrap()],
        )
    };
    success(send_on_mount());
    assert_eq!(fs::read(&on_mount).unwrap(), stream);
    let refused = send_on_mount();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("requires a new output file"));
    assert_eq!(fs::read(&on_mount).unwrap(), stream);
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(witness).unwrap(), payload);
    assert_eq!(fs::read(on_mount).unwrap(), stream);
    pool.export();
}

#[cfg(feature = "replication-io")]
fn assert_unknown_snapshot_send_format(command: &mut Command, destination: &Path) {
    let output = command.args(["--format", "vfssend3"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("invalid value 'vfssend3' for '--format"), "{error}");
    assert!(error.contains("vfssend1, vfssend2"), "{error}");
    assert!(!destination.exists(), "invalid format created a stream");
}

#[cfg(feature = "replication-io")]
fn assert_missing_snapshot_send_destination(command: &mut Command) {
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    let requirement = if cfg!(feature = "remote-snapshot") {
        "--output or --target-addr required"
    } else {
        "--output required"
    };
    assert_eq!(error.trim(), format!("tidefsctl snapshot send: {requirement}"));
}

#[cfg(feature = "replication-io")]
fn assert_invalid_snapshot_send_base(command: &mut Command, destination: &Path) {
    command.arg("--incremental");
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "tidefsctl snapshot send: --from-root required for incremental send"
    );
    assert!(!destination.exists());

    command.args(["--from-root", "0000"]);
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "tidefsctl snapshot send: invalid --from-root: expected 48 hex chars (24 bytes), got 4 hex chars"
    );
    assert!(!destination.exists());
}

#[cfg(feature = "replication-io")]
#[test]
#[ignore = "requires strace syscall injection and writable TideFS runtime directories"]
fn snapshot_output_directory_sync_failure_leaves_the_named_file() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "snapshot-directory-sync");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let saved = b"complete snapshot output before the directory sync";
    {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path().join("fixture-root"), std::slice::from_ref(&pool.member), &pool.name,
            PoolRedundancyPolicy::default(), StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
        ).unwrap();
        fs.create_file("/file", 0o644).unwrap();
        fs.write_file("/file", 0, saved).unwrap();
        fs.sync_all().unwrap();
        fs.create_snapshot("saved").unwrap();
        fs.close_mounted().unwrap();
    }
    let target = format!("{}@saved", pool.name);
    for (operation, args) in [
        ("extract", vec!["snapshot", "extract", target.as_str(), "file"]),
        ("send", vec!["snapshot", "send", pool.name.as_str(), "--format", "vfssend2"]),
    ] {
        let parent = work.path().join(operation);
        fs::create_dir(&parent).unwrap();
        let output = parent.join("output");
        let trace = work.path().join(format!("{operation}.trace"));
        let result = Command::new("strace")
            .args(["-y", "-e", "trace=fsync", "-e", "inject=fsync:error=EIO", "-P"])
            .arg(&parent).arg("-o").arg(&trace)
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(&args).arg("--devices").arg(&pool.member)
            .arg("--output").arg(&output).env(KEY, "42".repeat(32))
            .output().unwrap();
        let calls = fs::read_to_string(trace).unwrap();
        assert_eq!(result.status.code(), Some(1), "{operation}: {result:?}; {calls}");
        assert!(calls.contains("EIO") && calls.contains("(INJECTED)"), "{calls}");
        assert!(result.stdout.is_empty(), "{result:?}");
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("output was named but directory sync failed")
            && error.contains(output.to_str().unwrap()), "{error}");
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
        let bytes = fs::read(&output).unwrap();
        let expected = parent.join("expected");
        success(ctl().args(&args).arg("--devices").arg(&pool.member)
            .arg("--output").arg(&expected).output().unwrap());
        assert_eq!(bytes, fs::read(expected).unwrap());
        if operation == "extract" {
            assert_eq!(bytes, saved);
        } else {
            assert!(bytes.starts_with(b"VFSSEND2"));
        }
    }
}

#[cfg(feature = "replication-io")]
#[test]
fn snapshot_file_output_requires_a_parent_before_source_selection() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "missing-output-parent");
    let selector = format!("{}@saved", pool.name);
    let member = work.path().join("missing-member");
    let missing = work.path().join("missing-parent");
    let dangling = work.path().join("dangling-parent");
    std::os::unix::fs::symlink(&missing, &dangling).unwrap();
    let regular = work.path().join("regular-parent");
    fs::write(&regular, b"not a directory").unwrap();

    for (parent, reason) in [(&missing, "output directory"), (&dangling, "output directory"),
        (&regular, "Not a directory")]
    {
        let destination = parent.join("stream");
        for (operation, args) in [
            ("send", vec!["snapshot", "send", pool.name.as_str()]),
            ("extract", vec!["snapshot", "extract", selector.as_str(), "file"]),
        ] {
            for explicit in [false, true] {
                let mut command = ctl();
                command.args(&args).arg("--output").arg(&destination);
                if explicit {
                    command.arg("--devices").arg(&member);
                }
                let outcome = command.output().unwrap();
                assert_eq!(outcome.status.code(), Some(1), "{outcome:?}");
                assert!(outcome.stdout.is_empty(), "{outcome:?}");
                let error = String::from_utf8_lossy(&outcome.stderr);
                assert!(error.starts_with(&format!("tidefsctl snapshot {operation}: "))
                    && error.contains(destination.to_str().unwrap())
                    && error.contains(reason), "explicit={explicit}, {error}");
            }
        }
    }
    assert!(!missing.exists());
    assert!(fs::symlink_metadata(&dangling).unwrap().is_symlink());
    assert_eq!(fs::read(regular).unwrap(), b"not a directory");
}

#[cfg(feature = "replication-io")]
#[test]
fn snapshot_send_refuses_v2_header_ids_before_discovery_on_v1() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "send-v1-id-options");
    let member = work.path().join("missing-member");
    let destination = work.path().join("stream.vfs");
    for (flag, id) in [
        ("--pool-id", "00112233445566778899aabbccddeeff"),
        ("--dataset-id", "00000000000000000000000000000000"),
    ] {
        for explicit_devices in [false, true] {
            let mut command = ctl();
            command.args(["snapshot", "send", &pool.name, "--output"]).arg(&destination);
            if explicit_devices {
                command.arg("--devices").arg(&member).args(["--format", "vfssend1"]);
            }
            let output = command.args([flag, id]).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr)
                .contains(&format!("{flag} requires --format vfssend2")), "{output:?}");
            assert!(!destination.exists());
        }
    }
}

#[cfg(feature = "replication-io")]
#[test]
fn offline_snapshot_send_stages_below_the_payload_memory_limit() {
    use std::os::unix::process::CommandExt;
    use tidefs_local_filesystem::{ChangedRecordExport, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};

    const MIB: usize = 1 << 20;
    const PAYLOAD: usize = 56 * MIB;
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "send-offline-bounded");
    File::options().write(true).open(&pool.member).unwrap().set_len(512 << 20).unwrap();
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let members = std::slice::from_ref(&pool.member);
    let base = {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path().join("fixture-root"), members, &pool.name, PoolRedundancyPolicy::default(),
            StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
        ).unwrap();
        fs.create_file("/anchor", 0o644).unwrap();
        fs.write_file("/anchor", 0, b"small unchanged base payload").unwrap();
        fs.sync_all().unwrap();
        let base = fs.create_snapshot("base").unwrap().source_root;
        fs.create_file("/delta", 0o644).unwrap();
        let mut chunk = vec![0; MIB];
        for i in 0..(PAYLOAD / MIB) {
            blake3::Hasher::new().update(&i.to_le_bytes()).finalize_xof().fill(&mut chunk);
            fs.write_file("/delta", (i * MIB) as u64, &chunk).unwrap();
            fs.sync_all().unwrap();
        }
        fs.close_mounted().unwrap();
        base
    };
    let key = [base.transaction_id, base.generation, base.superblock_checksum.get()]
        .into_iter().flat_map(u64::to_le_bytes).map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let claim = Path::new("/run/tidefs/import")
        .join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let output_dir = work.path().join("output");
    fs::create_dir(&output_dir).unwrap();
    let destination = output_dir.join("stream.vfs");
    let send = |format: &str, memory_mib: libc::rlim_t, incremental, fail_write| {
        let mut command = ctl();
        // Keep allocator address reservations from dominating the process limit.
        command.env("MALLOC_ARENA_MAX", "1");
        command.args(["snapshot", "send", &pool.name, "--format", format, "--devices"]).args(members)
            .arg("--output").arg(&destination);
        if incremental {
            command.args(["--incremental", "--from-root", &key]);
        }
        // SAFETY: this changes only the child's limits and signal disposition before exec.
        unsafe {
            command.pre_exec(move || {
                let resource = if fail_write { libc::RLIMIT_FSIZE } else { libc::RLIMIT_AS };
                let n = if fail_write { (2 << 20) + 17 } else { memory_mib << 20 };
                let limit = libc::rlimit { rlim_cur: n, rlim_max: n };
                if (fail_write && libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR)
                    || libc::setrlimit(resource, &limit) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.output().unwrap()
    };
    for (format, memory_mib, incremental) in [
        ("vfssend1", 96, false), ("vfssend1", 96, true),
        ("vfssend2", 120, false), ("vfssend2", 120, true),
    ] {
        let output = send(format, memory_mib, incremental, false);
        assert!(output.status.success(), "{format} incremental={incremental} under {memory_mib} MiB: {output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains(&format!("format={format}")));
        let bytes = fs::read(&destination).unwrap();
        let stream = if format == "vfssend1" {
            ChangedRecordExport::decode(&bytes).unwrap()
        } else {
            tidefs_local_filesystem::vfssend2_bridge::receive_vfssend2_to_changed_records(&bytes).unwrap()
        };
        assert_eq!(stream.incremental, incremental);
        assert_eq!(stream.from_root.as_ref(), incremental.then_some(&base));
        assert!(stream.payload_bytes >= PAYLOAD as u64);
        assert!(!claim.exists() && !pool.mount.exists());
        assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 1);
        fs::remove_file(&destination).unwrap();
        let refused = send(format, memory_mib, incremental, true);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("File too large"), "{refused:?}");
        assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
        assert!(!claim.exists());
        assert_eq!(digest(), before);
    }
}

#[cfg(feature = "replication-io")]
#[test]
fn offline_snapshot_send_reads_committed_roots_without_writing() {
    use tidefs_local_filesystem::{ChangedRecordExport, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "send-read-only");
    assert_missing_snapshot_send_destination(
        ctl().args(["snapshot", "send", &pool.name, "--devices"])
            .arg(work.path().join("missing-member")),
    );
    let invalid_base_output = work.path().join("invalid-base.vfs");
    assert_invalid_snapshot_send_base(
        ctl().args(["snapshot", "send", &pool.name, "--output"])
            .arg(&invalid_base_output)
            .arg("--devices").arg(work.path().join("missing-member")),
        &invalid_base_output,
    );
    let occupied = work.path().join("occupied.vfs");
    let dangling = work.path().join("dangling.vfs");
    let missing_target = work.path().join("absent-target");
    fs::write(&occupied, b"existing stream").unwrap();
    std::os::unix::fs::symlink(&missing_target, &dangling).unwrap();
    for path in [&occupied, &dangling] {
        let output = ctl()
            .args(["snapshot", "send", &pool.name, "--output"])
            .arg(path)
            .arg("--devices")
            .arg(work.path().join("missing-member"))
            .output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("requires a new output file"), "{output:?}");
        assert!(!error.contains("missing-member"), "{output:?}");
    }
    assert_eq!(fs::read(&occupied).unwrap(), b"existing stream");
    assert_eq!(fs::read_link(&dangling).unwrap(), missing_target);
    assert!(!missing_target.exists());
    #[cfg(feature = "remote-snapshot")]
    {
        // A remote-only destination passes admission; the missing source
        // then stops the request before any network work.
        let output = ctl()
            .args(["snapshot", "send", &pool.name, "--devices"])
            .arg(work.path().join("missing-member"))
            .args(["--target-addr", "127.0.0.1:1", "--node-id", "1", "--server-node-id", "2"])
            .output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("missing-member"), "{output:?}");
    }
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let output_path = work.path().join("stream.vfs");
    let send_to = |path: &Path| {
        let mut command = ctl();
        command.args(["snapshot", "send", &pool.name, "--output"])
            .arg(path).arg("--devices").arg(&pool.member);
        command
    };
    let send = || send_to(&output_path);
    let refuse = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        assert!(!output_path.exists(), "a refused send created a stream");
    };
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    refuse(send().output().unwrap(), "read-only open requires an existing canonical filesystem root");
    assert_eq!(digest(), before);

    let members = std::slice::from_ref(&pool.member);
    let base = {
        let mut root = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path().join("fixture-root"), members, &pool.name, PoolRedundancyPolicy::default(),
            StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]),
            RecoveryPolicy::default(),
        ).unwrap();
        root.create_file("/file", 0o644).unwrap();
        root.write_file("/file", 0, b"before").unwrap();
        root.sync_all().unwrap();
        let base = root.create_snapshot("base").unwrap().source_root;
        root.write_file("/file", 0, b"new committed data for the offline sender").unwrap();
        root.sync_all().unwrap();
        root.close_mounted().unwrap();
        base
    };
    let before = digest();
    let key = [base.transaction_id, base.generation, base.superblock_checksum.get()]
        .into_iter().flat_map(u64::to_le_bytes).map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let non_hex_key = format!("g{}", "0".repeat(47));
    refuse(
        send().args(["--incremental", "--from-root", &non_hex_key]).output().unwrap(),
        "invalid --from-root: expected only hexadecimal digits",
    );
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| {
            let output = send().output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(!output_path.exists());
        },
    ).unwrap();
    assert_eq!(digest(), before);

    let hard_link = work.path().join("member-hard-link");
    let symlink = work.path().join("member-symlink");
    let previous_stream = work.path().join("previous-stream");
    fs::hard_link(&pool.member, &hard_link).unwrap();
    std::os::unix::fs::symlink(&pool.member, &symlink).unwrap();
    fs::write(&previous_stream, b"leave this stream unchanged").unwrap();
    for path in [&pool.member, &hard_link, &symlink, &previous_stream] {
        let output = send_to(path).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{path:?}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("requires a new output file"), "{output:?}");
        assert_eq!(digest(), before, "refusing {path:?} changed a member");
    }
    assert_eq!(fs::read(previous_stream).unwrap(), b"leave this stream unchanged");
    assert_eq!(fs::read_link(symlink).unwrap(), pool.member);

    assert_unknown_snapshot_send_format(&mut send(), &output_path);
    assert_eq!(digest(), before);

    for (flag, value) in [
        ("--pool-id", "001122"),
        ("--pool-id", "gg00112233445566778899aabbccddee"),
        ("--dataset-id", ""),
        ("--dataset-id", "+100112233445566778899aabbccddee"),
    ] {
        let output = send().args(["--format", "vfssend2", flag, value]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{flag}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(&format!("invalid {flag}:")),
            "{output:?}"
        );
        assert!(!output_path.exists(), "invalid {flag} created a stream");
    }
    assert_eq!(digest(), before);

    let mut captured = Vec::new();
    for (format, incremental) in [("vfssend1", false), ("vfssend1", true), ("vfssend2", false), ("vfssend2", true)] {
        let mut command = send();
        command.args(["--format", format]);
        if incremental {
            command.args(["--incremental", "--from-root", &key]);
        }
        if format == "vfssend2" && incremental {
            command.args([
                "--pool-id", "0x00112233445566778899AaBbCcDdEeFf",
                "--dataset-id", "ffeeddccbbaa99887766554433221100",
            ]);
        }
        success(command.output().unwrap());
        let stream = fs::read(&output_path).unwrap();
        let payload = b"new committed data for the offline sender";
        assert!(stream.windows(payload.len()).any(|bytes| bytes == payload));
        if format == "vfssend1" {
            let decoded = ChangedRecordExport::decode(&stream).unwrap();
            assert_eq!(decoded.incremental, incremental);
            assert_eq!(decoded.from_root, incremental.then_some(base.clone()));
            assert!(decoded.current_root.generation > base.generation);
            captured.push(decoded);
        } else {
            use tidefs_local_filesystem::vfssend2_bridge::{
                export_incremental_vfssend2_from_changed_records, export_vfssend2_from_changed_records,
            };
            assert_eq!(&stream[..8], b"VFSSEND2");
            assert_eq!(u16::from_le_bytes(stream[10..12].try_into().unwrap()) & 1, u16::from(incremental));
            if incremental {
                let expected_pool = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
                    0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
                let mut expected_dataset = expected_pool;
                expected_dataset.reverse();
                assert_eq!(&stream[12..28], &expected_pool);
                assert_eq!(&stream[28..44], &expected_dataset);
                assert_eq!(&stream[44..52], &base.transaction_id.to_le_bytes());
                assert_eq!(&stream[52..60], &base.generation.to_le_bytes());
                assert_eq!(stream, export_incremental_vfssend2_from_changed_records(
                    &captured[1], expected_pool, expected_dataset,
                ).unwrap());
            } else {
                assert_eq!(&stream[12..44], &[0; 32]);
                assert_eq!(stream, export_vfssend2_from_changed_records(
                    &captured[0], [0; 16], [0; 16],
                ).unwrap());
            }
        }
        fs::remove_file(&output_path).unwrap();
        assert_eq!(digest(), before);
    }

    // Exported send writes directly from the CLI, not through the UTF-8
    // live-owner request. Preserve a native filename byte for this path.
    use std::os::unix::ffi::OsStrExt as _;
    let name = std::ffi::OsStr::from_bytes(b"offline-stream-\xff");
    success(send_to(Path::new(name)).current_dir(work.path()).output().unwrap());
    assert!(fs::read(work.path().join(name)).unwrap().starts_with(b"VFSSEND1"));
    assert_eq!(digest(), before);
}

#[test]
fn offline_snapshot_list_reads_exported_members_without_activation() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    for (suffix, mixed) in [("volume-snapshots", false), ("mixed-snapshots", true)] {
        let pool = Pool::new(work.path(), suffix);
        let mut members = vec![pool.member.clone()];
        let mut create = pool.create();
        if mixed {
            let peer = work.path().join("snapshot-peer.img");
            File::create(&peer).unwrap().set_len(256 << 20).unwrap();
            create.arg(&peer).args(["--redundancy", "replicated=2"]);
            members.push(peer);
        }
        let created = json(create.arg("--no-mount"));
        assert_eq!(created["state"], "EXPORTED");
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        let empty = json(ctl().args(["snapshot", "list", &pool.name, "--devices"]).args(&members));
        assert_eq!(empty["pool_name"], pool.name, "{empty}");
        assert_eq!(empty["pool_uuid"], uuid, "{empty}");
        assert_eq!(empty["snapshots"], serde_json::json!([]), "{empty}");
        assert_eq!(empty["volume_snapshots"], serde_json::json!([]), "{empty}");
        let volume = format!("{}/vol", pool.name);
        let snapshot = format!("{volume}@vol-saved");
        success(ctl().args(["volume", "create", &volume, "--size", "1MiB", "--devices"])
            .args(&members).output().unwrap());
        success(ctl().args(["snapshot", "create", &snapshot, "--devices"])
            .args(&members).output().unwrap());
        if mixed {
            // Prepare one authenticated root-filesystem snapshot without FUSE.
            let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                work.path().join("filesystem-authority"),
                &members,
                &pool.name,
                PoolRedundancyPolicy::Replicated { copies: 2 },
                StoreOptions::default(),
                RootAuthenticationKey::from_bytes32([0x42; 32]),
                RecoveryPolicy::default(),
            ).unwrap();
            filesystem.create_snapshot("fs-saved").unwrap();
            filesystem.close_mounted().unwrap();
        }
        let digest = || members.iter().map(|member| {
            blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
        }).collect::<Vec<_>>();
        let before = digest();
        let list = || {
            let mut command = ctl();
            command.env("TMPDIR", work.path())
                .args(["snapshot", "list", &pool.name, "--devices"]).args(&members);
            command
        };
        // A regular file cannot act as TMPDIR, even when the CLI runs as root.
        let blocked = work.path().join(format!("{suffix}-blocked"));
        File::create_new(&blocked).unwrap();
        let expected_path = blocked.join("tidefs-offline-pools").join(&uuid);
        let claim = Path::new("/run/tidefs/import").join(&uuid);
        for machine in [true, false] {
            let refused = list().env("TMPDIR", &blocked).args(machine.then_some("--json"))
                .output().unwrap();
            assert_eq!(refused.status.code(), Some(1), "{refused:?}");
            let error = if machine {
                assert!(refused.stderr.is_empty(), "{refused:?}");
                let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
                assert_eq!(report["ok"], false, "{report}");
                assert_eq!(report["operation"], "list", "{report}");
                assert!(report.get("snapshots").is_none() && report.get("volume_snapshots").is_none(), "{report}");
                report["error"].as_str().unwrap().to_owned()
            } else {
                assert!(refused.stdout.is_empty(), "{refused:?}");
                let text = String::from_utf8(refused.stderr).unwrap();
                assert!(text.starts_with("tidefsctl snapshot list: "), "{text}");
                text
            };
            assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
            assert!(error.contains(expected_path.to_str().unwrap()), "{error}");
            assert!(!claim.exists(), "{error}");
        }
        assert_eq!(digest(), before);
        let text = String::from_utf8(success(list().output().unwrap())).unwrap();
        assert!(text.contains("volume snapshot 'vol@vol-saved'"), "{text}");
        assert_eq!(text.contains("snapshot entry 'fs-saved'"), mixed, "{text}");
        let report = json(&mut list());
        assert_eq!(report["pool_name"], pool.name, "{report}");
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        let snapshots = report["snapshots"].as_array().unwrap();
        assert_eq!(snapshots.len(), usize::from(mixed), "{report}");
        if mixed {
            assert_eq!(snapshots[0]["name"], "fs-saved");
            assert_eq!(snapshots[0]["kind"], "snapshot");
            assert_eq!(snapshots[0]["hold_count"], 0);
        }
        assert_eq!(report["volume_snapshots"].as_array().unwrap().len(), 1);
        assert_eq!(report["volume_snapshots"][0]["path"], "vol@vol-saved");
        assert_eq!(report["volume_snapshots"][0]["size"], 1 << 20);
        assert_eq!(digest(), before);
        let unused = work.path().join(format!("{suffix}-unused.img"));
        File::create(&unused).unwrap().set_len(64 << 20).unwrap();
        let unused_digest = || {
            blake3::Hasher::new()
                .update_reader(File::open(&unused).unwrap())
                .unwrap()
                .finalize()
        };
        let unused_before = unused_digest();
        for extra_first in [false, true] {
            let mut supplied = members.clone();
            let position = if extra_first { 0 } else { supplied.len() };
            supplied.insert(position, unused.clone());
            let refused = ctl()
                .args(["snapshot", "list", &pool.name, "--devices"])
                .args(&supplied)
                .output()
                .unwrap();
            assert_eq!(refused.status.code(), Some(1), "unused device: {refused:?}");
            assert!(refused.stdout.is_empty(), "{refused:?}");
            assert!(
                String::from_utf8_lossy(&refused.stderr).contains("every supplied device"),
                "{refused:?}"
            );
            let refused = ctl()
                .args(["snapshot", "list", &pool.name, "--json", "--devices"])
                .args(&supplied).output().unwrap();
            assert_eq!(refused.status.code(), Some(1), "{refused:?}");
            assert!(refused.stderr.is_empty(), "{refused:?}");
            let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report["error"].as_str().unwrap().contains("every supplied device"), "{report}");
            assert!(report.get("snapshots").is_none() && report.get("volume_snapshots").is_none(), "{report}");
        }
        assert_eq!(digest(), before);
        assert_eq!(unused_digest(), unused_before);
        let labels = json(ctl()
            .args(["pool", "status", &pool.name, "--devices"])
            .args(&members));
        assert_eq!(labels["state"], "EXPORTED");
        let uuid = labels["pool_uuid"].as_str().unwrap().replace('-', "");
        assert!(!Path::new("/run/tidefs/import").join(&uuid).exists());
        assert_eq!(success(list().output().unwrap()), text.as_bytes());
        let mut pool_guid = [0; 16];
        for (index, pair) in uuid.as_bytes().chunks_exact(2).enumerate() {
            pool_guid[index] = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
        }
        tidefs_pool_import::with_exported_pool_inspection(
            &members,
            Path::new("/run/tidefs/import"),
            pool_guid,
            |_| {
                // An absent live owner cannot satisfy a held offline claim.
                let output = list().output().unwrap();
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(output.stdout.is_empty(), "{output:?}");
            },
        ).unwrap();
        assert_eq!(digest(), before);

        let wrong_key = list().env(KEY, "43".repeat(32)).output().unwrap();
        if mixed {
            assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
            assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
            assert!(String::from_utf8_lossy(&wrong_key.stderr).contains("read-only filesystem open failed"), "{wrong_key:?}");
        } else {
            assert_eq!(success(wrong_key), text.as_bytes());
        }
        assert_eq!(digest(), before);
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_strategy_refusal_does_not_leave_a_partial_flag_change() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "filesys-live-strategy");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let strategy = |options: &[&str]| {
        ctl().args(["filesystem", "set-strategy", &pool.name]).args(options).output().unwrap()
    };
    let feature = "org.tidefs:posix_acl";
    let absent = "org.tidefs:snapshot_v2";
    let before = success(strategy(&["--list"]));
    let refused = strategy(&["--enable", feature, "--disable", absent]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("failed to disable"));
    assert_eq!(success(strategy(&["--list"])), before);

    // Persist a different edit through the live owner; it must not carry the
    // rejected candidate from the first request into the reopened flag set.
    let accepted = "org.tidefs:xattr_support";
    success(strategy(&["--enable", accepted]));
    let live = success(strategy(&["--list"]));
    assert!(String::from_utf8_lossy(&live).contains(accepted));
    assert!(!String::from_utf8_lossy(&live).contains(feature));
    pool.export();
    let cold = success(ctl().args(["filesystem", "set-strategy", &pool.name, "--list", "--devices"])
        .arg(&pool.member).output().unwrap());
    assert_eq!(cold, live);
}

#[test]
fn offline_strategy_without_an_edit_never_opens_writable() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "filesys-strategy-no-op");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let strategy = |options: &[&str]| {
        ctl().args(["filesystem", "set-strategy", &pool.name]).args(options)
            .arg("--devices").arg(&pool.member).output().unwrap()
    };
    let before = digest();
    for options in [&[][..], &["--enable", " ", "--class", "compat"][..]] {
        let refused = strategy(options);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("existing canonical filesystem root"));
    }
    assert_eq!(digest(), before);
    success(ctl().args(["pool", "set", &pool.name, "perf.write-workers=2", "--devices"])
        .arg(&pool.member).output().unwrap());
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    let before = digest();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| {
            let out = strategy(&[]);
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            assert!(out.stdout.is_empty(), "{out:?}");
        },
    ).unwrap();
    assert!(success(strategy(&[])).is_empty());
    assert!(success(strategy(&["--disable", " "])).is_empty());
    assert_eq!(digest(), before);
}

#[test]
fn offline_filesystem_strategy_validates_the_whole_edit_under_the_claim() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "filesys-strategy-claim");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let strategy = |options: &[&str]| {
        ctl().args(["filesystem", "set-strategy", &pool.name]).args(options)
            .arg("--devices").arg(&pool.member).output().unwrap()
    };
    let refused = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
    };
    let feature = "org.tidefs:posix_acl";
    let before = digest();
    refused(strategy(&["--enable", feature, "--class", "invalid"]), "existing canonical filesystem root");
    assert_eq!(digest(), before);
    success(ctl().args(["pool", "set", &pool.name, "perf.write-workers=2", "--devices"])
        .arg(&pool.member).output().unwrap());
    let before = digest();
    refused(strategy(&["--enable", feature, "--class", "invalid"]), "unknown feature class");
    refused(strategy(&["--enable", feature, "--disable", "org.tidefs:snapshot_v2"]), "failed to disable");
    assert_eq!(digest(), before);
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| {
            let output = strategy(&["--enable", feature]);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
        },
    ).unwrap();
    assert_eq!(digest(), before);
    success(strategy(&["--enable", feature]));
    // A cold disable can only succeed if the preceding enable survived export.
    success(strategy(&["--disable", feature]));
    refused(strategy(&["--disable", feature]), "failed to disable");
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member))["state"], "EXPORTED");
}

#[test]
fn offline_strategy_edits_the_selected_named_filesystem_without_bootstrapping_root() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "filesys-named-strategy");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let selected = format!("{}/selected", pool.name);
    let sibling = format!("{}/sibling", pool.name);
    for name in [&selected, &sibling] {
        json(ctl().args(["filesystem", "create", name, "--devices"]).arg(&pool.member));
    }
    let strategy = |name: &str, options: &[&str]| {
        let mut command = ctl();
        command.args(["filesystem", "set-strategy", name]).args(options)
            .arg("--devices").arg(&pool.member);
        command
    };
    let feature = "org.tidefs:posix_acl";
    success(strategy(&selected, &["--enable", feature]).output().unwrap());
    let rows = success(strategy(&selected, &["--list"]).output().unwrap());
    assert!(String::from_utf8_lossy(&rows).contains(feature), "{rows:?}");
    let assert_refused = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
    };
    let assert_untouched_neighbors = || {
        assert_eq!(success(strategy(&sibling, &["--list"]).output().unwrap()),
            b"filesystem 'sibling' has no feature flags enabled\n");
        assert_refused(strategy(&pool.name, &["--list"]).output().unwrap(),
            "existing canonical filesystem root");
    };
    assert_untouched_neighbors();

    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let before = digest();
    let mut cancelled = strategy(&selected, &[
        "--enable", "org.tidefs:xattr_support", "--disable", "org.tidefs:xattr_support",
    ]);
    let modified = fs::metadata(&pool.member).unwrap().modified().unwrap();
    let output = String::from_utf8(success(cancelled.output().unwrap())).unwrap();
    assert!(output.contains("enabled feature 'org.tidefs:xattr_support'"), "{output}");
    assert!(output.contains("disabled feature 'org.tidefs:xattr_support'"), "{output}");
    assert_eq!(fs::metadata(&pool.member).unwrap().modified().unwrap(), modified,
        "strategy edits that cancel must not write members");
    assert_eq!(digest(), before);
    assert_eq!(success(strategy(&selected, &["--list"]).output().unwrap()), rows);
    assert_refused(strategy(&selected, &["--enable", "org.tidefs:xattr_support",
        "--disable", "org.tidefs:snapshot_v2"]).output().unwrap(), "failed to disable");
    assert_refused(strategy(&selected, &["--disable", feature]).env(KEY, "43".repeat(32))
        .output().unwrap(), "authentication");
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| assert_refused(strategy(&selected, &["--disable", feature]).output().unwrap(),
            "no reachable live owner interface"),
    ).unwrap();
    assert_eq!(digest(), before);
    assert_eq!(success(strategy(&selected, &["--list"]).output().unwrap()), rows);

    success(strategy(&selected, &["--disable", feature]).output().unwrap());
    assert_eq!(success(strategy(&selected, &["--list"]).output().unwrap()),
        b"filesystem 'selected' has no feature flags enabled\n");
    assert_untouched_neighbors();
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member))["state"],
        "EXPORTED");
}

#[test]
fn offline_filesystem_upgrade_targets_a_named_only_pool() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "filesys-named-upgrade");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let target = |name| format!("{}/{name}", pool.name);
    for name in ["selected", "sibling"] {
        json(ctl().args(["filesystem", "create", &target(name), "--devices"]).arg(&pool.member));
    }
    let feature_command = |operation, name| {
        let mut command = ctl();
        command.args(["filesystem", operation, &target(name), "--devices"])
            .arg(&pool.member);
        command
    };
    let upgrade = || feature_command("upgrade", "selected");
    let updated = success(upgrade().output().unwrap());
    assert!(String::from_utf8_lossy(&updated).contains("upgrade complete"), "{updated:?}");
    let list = |name| feature_command("set-strategy", name).arg("--list").output().unwrap();
    let selected = success(list("selected"));
    assert!(String::from_utf8_lossy(&selected).contains("org.tidefs:posix_acl"), "{selected:?}");
    assert_eq!(success(list("sibling")), b"filesystem 'sibling' has no feature flags enabled\n");
    let refused = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
    };
    refused(list("root"), "existing canonical filesystem root");
    let member_state = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new().update_reader(file).unwrap().finalize();
        (digest, modified)
    };
    let before = member_state();
    refused(upgrade().env(KEY, "43".repeat(32)).output().unwrap(), "authentication");
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| refused(upgrade().output().unwrap(), "no reachable live owner interface"),
    ).unwrap();
    assert_eq!(member_state(), before);
    assert_eq!(success(list("selected")), selected);
    let reopened = success(upgrade().output().unwrap());
    assert!(String::from_utf8_lossy(&reopened).contains("are already enabled"), "{reopened:?}");
    assert_eq!(member_state(), before, "repeat upgrade must not write the member");
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member))["state"],
        "EXPORTED");
}

#[test]
fn offline_filesystem_upgrade_holds_the_exact_claim_and_requires_an_existing_root() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "filesys-upgrade-claim");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let upgrade = |name, key: &str| {
        ctl().args(["filesystem", "upgrade", &format!("{}/{name}", pool.name), "--devices"])
            .arg(&pool.member).env(KEY, key).output().unwrap()
    };
    let key = "42".repeat(32);
    let refused = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
    };
    let before = digest();
    refused(upgrade("root", &key), "existing canonical filesystem root");
    assert_eq!(digest(), before);
    success(ctl().args(["pool", "set", &pool.name, "perf.write-workers=2", "--devices"])
        .arg(&pool.member).output().unwrap());
    let before = digest();
    refused(upgrade("missing", &key), "absent from the canonical catalog");
    refused(upgrade("root", &"43".repeat(32)), "authentication");
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| {
            let output = upgrade("root", &key);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
        },
    ).unwrap();
    assert_eq!(digest(), before);
    let updated = success(upgrade("root", &key));
    assert!(String::from_utf8_lossy(&updated).contains("upgrade complete"));
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member))["state"], "EXPORTED");
    let reopened = success(upgrade("root", &key));
    assert!(String::from_utf8_lossy(&reopened).contains("are already enabled"));
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_hold_inventory_includes_visible_secondary_filesystems() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "secondary-hold-list");
    let parent = work.path().join("parent");
    let named_mount = parent.join("named");
    fs::create_dir_all(&named_mount).unwrap();
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let root_snapshot = format!("{}@saved", pool.name);
    success(ctl().args(["snapshot", "create", &root_snapshot]).output().unwrap());
    success(ctl().args(["snapshot", "hold", &pool.name, "saved"]).output().unwrap());
    for path in ["first", "second"] {
        let dataset = format!("{}/{path}", pool.name);
        let created = json(ctl().args(["filesystem", "create", &dataset]));
        assert_eq!(created["mountpoint"], pool.mount.join(path).to_str().unwrap());
        let snapshot = format!("{dataset}@saved");
        success(ctl().args(["snapshot", "create", &snapshot]).output().unwrap());
        success(ctl().args(["snapshot", "hold", &snapshot]).output().unwrap());
    }
    let list = |explicit: bool| {
        let mut command = ctl();
        command.args(["snapshot", "holds", &pool.name]);
        if explicit {
            command.arg("--devices").arg(&pool.member);
        }
        String::from_utf8(success(command.output().unwrap())).unwrap()
    };
    let check = |names: &[&str]| {
        let expected: String = names.iter().map(|name| {
            format!("snapshot hold '{name}' kind=snapshot holds=1\n")
        }).collect();
        for explicit in [false, true] {
            assert_eq!(list(explicit), expected);
        }
    };
    check(&["first@saved", "saved", "second@saved"]);

    let first = format!("{}/first", pool.name);
    success(ctl().args(["filesystem", "unmount", &first]).output().unwrap());
    json(ctl().args(["filesystem", "mount", &first]).arg(&named_mount));
    let cover = TestTmpfs::mount(&parent, "1m");
    assert!(!named_mount.exists());
    check(&["saved", "second@saved"]);
    drop(cover);
    check(&["first@saved", "saved", "second@saved"]);
    let second = format!("{}/second@saved", pool.name);
    success(ctl().args(["filesystem", "unmount", &first]).output().unwrap());
    check(&["saved", "second@saved"]);
    success(ctl().args(["snapshot", "release", &second]).output().unwrap());
    check(&["saved"]);
    json(ctl().args(["filesystem", "mount", &first]).arg(pool.mount.join("first")));
    check(&["first@saved", "saved"]);
    pool.export();
    check_exported_holds(&pool, b"snapshot hold 'first@saved' kind=snapshot holds=1\nsnapshot hold 'saved' kind=snapshot holds=1\n");
}

fn check_exported_holds(pool: &Pool<'_>, expected: &[u8]) {
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let read = |key| {
        ctl().args(["snapshot", "holds", &pool.name, "--devices"]).arg(&pool.member)
            .env(KEY, key).output().unwrap()
    };
    let rows = success(read("42".repeat(32)));
    assert_eq!(String::from_utf8_lossy(&rows), String::from_utf8_lossy(expected));
    let refused = read("43".repeat(32));
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_list_includes_visible_secondary_filesystems() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "secondary-snapshot-list");
    let parent = work.path().join("parent");
    let named_mount = parent.join("named");
    fs::create_dir_all(&named_mount).unwrap();
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let target = |path| format!("{}/{}", pool.name, path);
    let make_snapshot = |source: &str| {
        success(ctl().args(["snapshot", "create", &format!("{source}@saved")])
            .output().unwrap());
    };
    make_snapshot(pool.name.as_str());
    for path in ["first", "second"] {
        let dataset = target(path);
        let created = json(ctl().args(["filesystem", "create", &dataset]));
        assert_eq!(created["mountpoint"], pool.mount.join(path).to_str().unwrap());
        make_snapshot(&dataset);
    }
    success(ctl().args(["snapshot", "hold", &format!("{}@saved", target("first"))]).output().unwrap());
    success(ctl().args(["snapshot", "bookmark", "create", &pool.name, "anchor", "saved"])
        .output().unwrap());
    let volume = target("vol");
    json(ctl().args(["volume", "create", &volume, "--size", "1MiB"]));
    make_snapshot(&volume);

    let list_json = |explicit: bool| {
        let mut command = ctl();
        command.args(["snapshot", "list", &pool.name]);
        if explicit {
            command.arg("--devices").arg(&pool.member);
        }
        json(&mut command)
    };
    let live_json = list_json(false);
    assert_eq!(list_json(true), live_json);
    let snapshots = live_json["snapshots"].as_array().unwrap();
    let row = |name| snapshots.iter().find(|row| row["name"] == name).unwrap();
    assert_eq!(row("anchor")["kind"], "bookmark");
    assert_eq!(row("anchor")["origin"], "saved");
    assert_eq!(row("first@saved")["hold_count"], 1);
    let captured = &live_json["volume_snapshots"][0];
    assert_eq!(captured["path"], "vol@saved", "{captured}");
    assert_eq!(captured["source"], "vol", "{captured}");
    assert_eq!(captured["size"], 1 << 20, "{captured}");
    assert_eq!(captured["block_size"], 4096, "{captured}");

    let check = |explicit: bool, names: &[&str]| {
        let mut list = ctl();
        list.args(["snapshot", "list", &pool.name]);
        if explicit {
            list.arg("--devices").arg(&pool.member);
        }
        let rows = String::from_utf8(success(list.output().unwrap())).unwrap();
        for &name in names {
            let prefix = format!("snapshot '{name}' (source tx=");
            let matching: Vec<_> = rows.lines().filter(|row| row.starts_with(&prefix)).collect();
            assert_eq!(matching.len(), 1, "expected exactly one row for {name}: {rows}");
            let metadata = match name {
                "anchor" => "kind=bookmark origin='saved' holds=0",
                "first@saved" => "kind=snapshot origin=- holds=1",
                _ => "kind=snapshot origin=- holds=0",
            };
            assert!(matching[0].ends_with(metadata), "{}", matching[0]);
        }
        assert_eq!(rows.lines().filter(|row| row.starts_with("volume snapshot 'vol@saved' ")).count(), 1, "{rows}");
        assert_eq!(rows.lines().count(), names.len() + 1, "{rows}");
    };
    for explicit in [false, true] {
        check(explicit, &["saved", "anchor", "first@saved", "second@saved"]);
    }
    success(ctl().args(["filesystem", "unmount", &target("first")]).output().unwrap());
    json(ctl().args(["filesystem", "mount", &target("first")]).arg(&named_mount));
    let cover = TestTmpfs::mount(&parent, "1m");
    assert!(!named_mount.exists());
    for explicit in [false, true] {
        let report = list_json(explicit);
        let rows = report["snapshots"].as_array().unwrap();
        assert!(!rows.iter().any(|row| row["name"] == "first@saved"), "inventory listed a covered filesystem: {report}");
        assert_eq!(report["volume_snapshots"], live_json["volume_snapshots"]);
        check(explicit, &["saved", "anchor", "second@saved"]);
    }
    drop(cover);
    assert_eq!(list_json(false), live_json);
    success(ctl().args(["filesystem", "unmount", &target("first")]).output().unwrap());
    for explicit in [false, true] {
        check(explicit, &["saved", "anchor", "second@saved"]);
    }
    let reduced = list_json(false);
    assert_eq!(reduced, list_json(true));
    assert_eq!(reduced["snapshots"].as_array().unwrap().len(), 3);
    assert!(!reduced["snapshots"].as_array().unwrap().iter().any(|row| row["name"] == "first@saved"));
    pool.export();
    assert_eq!(list_json(true), live_json);
    let offline = String::from_utf8(success(ctl().args(["snapshot", "list", &pool.name, "--devices"])
        .arg(&pool.member).output().unwrap())).unwrap();
    assert!(offline.lines().any(|row| row.starts_with("snapshot entry 'first@saved' ")), "{offline}");
    assert!(offline.lines().any(|row| row.starts_with("snapshot entry 'anchor' kind=bookmark origin='saved' holds=0 ")), "{offline}");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn exported_snapshot_create_captures_the_selected_filesystem() {
    let work = tempfile::tempdir().unwrap();
    for (pool_name, filesystem) in [("exported-root-capture", None), ("exported-child-capture", Some("child"))] {
        let mut pool = Pool::new(work.path(), pool_name);
        assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
        let source = if let Some(path) = filesystem {
            let source = format!("{}/{path}", pool.name);
            json(ctl().args(["filesystem", "create", &source, "--devices"]).arg(&pool.member));
            source
        } else {
            pool.name.clone()
        };
        pool.mount_dataset_again(filesystem, &[], &[]);
        let payload = pool.mount.join("payload");
        fs::write(&payload, pool_name).unwrap();
        File::open(&payload).unwrap().sync_all().unwrap();
        pool.export();

        let target = format!("{source}@saved");
        let member = pool.member.clone();
        let create = || {
            let mut command = ctl();
            command.args(["snapshot", "create", &target, "--devices"]).arg(&member);
            command
        };
        let digest = || blake3::Hasher::new().update_reader(File::open(&member).unwrap()).unwrap().finalize();
        let refused = |out: Output| {
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            assert!(out.stdout.is_empty(), "{out:?}");
        };
        let before = digest();
        refused(create().env(KEY, "43".repeat(32)).output().unwrap());
        if filesystem.is_some() {
            refused(ctl().args(["snapshot", "create", &format!("{}@saved", pool.name), "--devices"])
                .arg(&member).output().unwrap());
        }
        assert_eq!(digest(), before);

        let set = |property| success(ctl().args(["filesystem", "set", &source, property, "--devices"])
            .arg(&member).output().unwrap());
        set("access.readonly=true");
        let before = digest();
        let denied = create().output().unwrap();
        assert!(String::from_utf8_lossy(&denied.stderr).contains("read-only"), "{denied:?}");
        refused(denied);
        assert_eq!(digest(), before);
        set("access.readonly=false");

        let created = success(create().output().unwrap());
        assert!(String::from_utf8_lossy(&created).contains(" created"), "{created:?}");
        let before = digest();
        let duplicate = create().output().unwrap();
        assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already exists"), "{duplicate:?}");
        refused(duplicate);
        let inventory = json(ctl().args(["snapshot", "list", &pool.name, "--devices"]).arg(&member));
        let rows = inventory["snapshots"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{inventory}");
        assert_eq!(rows[0]["name"], if filesystem.is_some() { "child@saved" } else { "saved" });
        let extracted = success(ctl().args(["snapshot", "extract", &target, "payload", "--devices"])
            .arg(&member).output().unwrap());
        assert_eq!(extracted, pool_name.as_bytes());
        assert_eq!(digest(), before);
        let labels = tidefs_pool_scan::scan_labels(&[member]).unwrap();
        let exported = tidefs_pool_scan::PoolAssembler::assemble(&labels, None).unwrap();
        assert_eq!(exported.state, tidefs_types_pool_label_core::PoolState::Exported);
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn snapshot_list_qualifies_named_filesystems_before_and_after_export() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "named-snapshot-list");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    for path in ["first", "second"] {
        let target = format!("{}/{path}", pool.name);
        json(
            ctl()
                .args(["filesystem", "create", &target, "--devices"])
                .arg(&pool.member),
        );
        pool.mount_dataset_again(Some(path), &[], &[]);
        fs::write(pool.mount.join("payload"), path.as_bytes()).unwrap();
        File::open(pool.mount.join("payload"))
            .unwrap()
            .sync_all()
            .unwrap();
        success(
            ctl()
                .args(["snapshot", "create", &format!("{target}@saved")])
                .output()
                .unwrap(),
        );
        success(ctl().args(["snapshot", "hold", &format!("{target}@saved")]).output().unwrap());
        for explicit in [false, true] {
            let mut list = ctl();
            list.args(["snapshot", "list", &pool.name]);
            if explicit {
                list.arg("--devices").arg(&pool.member);
            }
            let rows = String::from_utf8(success(list.output().unwrap())).unwrap();
            assert!(rows.starts_with(&format!("snapshot '{path}@saved' (source tx=")), "{rows}");
            assert_eq!(rows.lines().count(), 1, "{rows}");
        }
        pool.export();
    }
    let list = || {
        let mut command = ctl();
        command
            .args(["snapshot", "list", &pool.name, "--devices"])
            .arg(&pool.member);
        command
    };
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    let rows = String::from_utf8(success(list().output().unwrap())).unwrap();
    for path in ["first", "second"] {
        assert!(
            rows.lines()
                .any(|line| line.starts_with(&format!("snapshot entry '{path}@saved'"))),
            "{rows}"
        );
    }
    assert_eq!(rows.lines().count(), 2, "{rows}");
    let output = list().env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(digest(), before);
    check_exported_holds(&pool, b"snapshot hold 'first@saved' kind=snapshot holds=1\nsnapshot hold 'second@saved' kind=snapshot holds=1\n");

    let edit = |operation: &str, name: &str, source: Option<&str>| {
        let target = format!("{}/first@{name}", pool.name);
        let mut command = ctl();
        command.args(["snapshot", "bookmark", operation, &target]);
        if let Some(source) = source {
            command.arg(source);
        }
        command.arg("--devices").arg(&pool.member);
        command
    };
    let refused = |output: Output| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
    };
    refused(edit("create", "anchor", Some("missing")).output().unwrap());
    refused(edit("delete", "saved", None).output().unwrap());
    refused(edit("create", "anchor", Some("saved")).env(KEY, "43".repeat(32)).output().unwrap());
    assert_eq!(digest(), before);

    let initial = json(&mut list());
    let made = success(edit("create", "anchor", Some("saved")).output().unwrap());
    assert!(String::from_utf8_lossy(&made).contains("bookmark 'first@anchor' created from 'saved'"), "{made:?}");
    let with_bookmark = json(&mut list());
    let mut without = with_bookmark.clone();
    let entries = without["snapshots"].as_array_mut().unwrap();
    let anchor = entries.iter().position(|row| row["name"] == "first@anchor").unwrap();
    assert_eq!(entries[anchor]["kind"], "bookmark");
    assert_eq!(entries[anchor]["origin"], "first@saved");
    entries.remove(anchor);
    assert_eq!(without, initial);

    let first = format!("{}/first", pool.name);
    let set = |property| success(ctl().args(["filesystem", "set", &first, property, "--devices"])
        .arg(&pool.member).output().unwrap());
    set("access.readonly=true");
    let read_only = digest();
    let denied = edit("delete", "anchor", None).output().unwrap();
    assert!(String::from_utf8_lossy(&denied.stderr).contains("read-only"), "{denied:?}");
    refused(denied);
    assert_eq!(digest(), read_only);
    assert_eq!(json(&mut list()), with_bookmark);
    set("access.readonly=false");
    let deleted = success(edit("delete", "anchor", None).output().unwrap());
    assert!(String::from_utf8_lossy(&deleted).contains("bookmark 'first@anchor' deleted"), "{deleted:?}");
    assert_eq!(json(&mut list()), initial);
    let labels = tidefs_pool_scan::scan_labels(std::slice::from_ref(&pool.member)).unwrap();
    let exported = tidefs_pool_scan::PoolAssembler::assemble(&labels, None).unwrap();
    assert_eq!(exported.state, tidefs_types_pool_label_core::PoolState::Exported);
}

#[test]
fn offline_pool_set_honors_the_import_claim_before_any_publication() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "property-set-claim");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    let lock_dir = Path::new("/run/tidefs/import");
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let set = |assignment, key| {
        ctl().args(["pool", "set", &pool.name, assignment, "--devices"])
            .arg(&pool.member).env(KEY, key).output().unwrap()
    };
    let check_busy = || {
        let before = digest();
        tidefs_pool_import::with_exported_pool_inspection(
            members, lock_dir, config.pool_uuid,
            |_| {
                let output = set("perf.write-workers=7", "42".repeat(32));
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(output.stdout.is_empty(), "{output:?}");
                assert_eq!(digest(), before);
            },
        ).unwrap();
    };
    check_busy();
    success(set("perf.write-workers=2", "42".repeat(32)));
    let before = digest();
    let wrong_key = set("perf.write-workers=7", "43".repeat(32));
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert_eq!(digest(), before);
    check_busy();
    let configured = || json(ctl()
        .args(["pool", "get", &pool.name, "perf.write-workers", "--devices"])
        .arg(&pool.member))["value"].clone();
    assert_eq!(configured(), 2);
    success(set("perf.write-workers=3", "42".repeat(32)));
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member))["state"], "EXPORTED");
    assert_eq!(configured(), 3);
}

#[test]
fn offline_dataset_rename_admits_the_source_under_the_exact_claim() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "dataset-rename-claim");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let qualified = |name| format!("{}/{name}", pool.name);
    success(ctl().args(["volume", "create", &qualified("volume"), "--size", "1MiB", "--devices"])
        .arg(&pool.member).output().unwrap());
    success(ctl().args(["filesystem", "create", &qualified("file"), "--devices"])
        .arg(&pool.member).output().unwrap());
    let rename = |kind, before, after, full| {
        let mut command = ctl();
        command.args([kind, "rename", &qualified(before), &qualified(after), "--devices"])
            .arg(&pool.member);
        if full {
            let sink = File::options().write(true).open("/dev/full").unwrap();
            command.stdout(Stdio::from(sink));
        }
        command.output().unwrap()
    };
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let before = digest();
    for (kind, source, reason) in [
        ("volume", "missing", "does not exist"),
        ("volume", "file", "not a volume"),
        ("filesystem", "volume", "not a filesystem"),
    ] {
        let output = rename(kind, source, "refused", true);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("renamed to"), "{output:?}");
        assert_eq!(digest(), before);
    }
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| {
            let output = rename("volume", "volume", "refused", false);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert_eq!(digest(), before);
        },
    ).unwrap();
    let list = || json(ctl().args(["dataset", "list", "--pool", &pool.name, "--devices"]).arg(&pool.member));
    for (kind, old, new) in [("volume", "volume", "renamed-volume"), ("filesystem", "file", "renamed-file")] {
        let output = rename(kind, old, new, true);
        assert!(!claim.exists(), "{}", claim.display());
        let catalog = list();
        let rows = catalog["items"].as_array().unwrap();
        assert!(rows.iter().any(|row| row["name"] == qualified(new)), "{catalog}");
        assert!(!rows.iter().any(|row| row["name"] == qualified(old)), "{catalog}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        let receipt = format!("{kind} '{old}' renamed to '{new}' in pool '{}'", pool.name);
        assert!(stderr.contains(&receipt), "{stderr}");
        assert!(stderr.contains("failed to write stdout:") && !stderr.contains("panicked"), "{stderr}");
        let normal = rename(kind, new, old, false);
        assert!(normal.stderr.is_empty(), "{normal:?}");
        assert!(String::from_utf8(success(normal)).unwrap().contains(&format!("'{new}' renamed to '{old}'")));
    }
    let catalog = list();
    assert!(!catalog["items"].as_array().unwrap().iter().any(|row| row["name"] == qualified("refused")), "{catalog}");
}

#[test]
#[ignore = "requires strace and writable TideFS runtime directories"]
fn offline_dataset_rename_refuses_invalid_destinations_without_member_writes() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "rename-destination");
    json(pool.create().arg("--no-mount"));
    let qualified = |name| format!("{}/{name}", pool.name);
    for (kind, path, extra) in [
        ("volume", "volume", &["--size", "1MiB"][..]),
        ("filesystem", "file", &[][..]),
        ("snapshot", "volume@s", &[][..]),
    ] {
        success(
            ctl()
                .args([kind, "create", &qualified(path)])
                .args(extra)
                .arg("--devices")
                .arg(&pool.member)
                .output()
                .unwrap(),
        );
    }
    let dataset_id = |name| {
        let report = json(ctl()
            .args(["volume", "get", &qualified(name), "identity.guid", "--devices"])
            .arg(&pool.member));
        report["value"].as_str().unwrap().to_owned()
    };
    let original = dataset_id("volume");
    let trace = work.path().join("member-writes");
    let rename = |kind, source, destination| {
        let output = Command::new("strace")
            .args(["-f", "-qq", "-e", "trace=write,writev,pwrite64,pwritev,pwritev2"])
            .arg("-P")
            .arg(&pool.member)
            .arg("-o")
            .arg(&trace)
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args([kind, "rename", &qualified(source), &qualified(destination), "--devices"])
            .arg(&pool.member)
            .env(KEY, "42".repeat(32))
            .output()
            .unwrap();
        (output, fs::read_to_string(&trace).unwrap())
    };
    let oversized_snapshot = "n".repeat(254);
    for (kind, source, destination, why) in [
        ("volume", "volume", "file", "already exists"),
        ("filesystem", "file", "missing/new", "parent"),
        ("filesystem", "file", "volume/new", "parent dataset is not a filesystem"),
        ("volume", "volume", oversized_snapshot.as_str(), "invalid"),
    ] {
        let (output, writes) = rename(kind, source, destination);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(why), "{output:?}");
        assert!(writes.is_empty(), "refused {kind} rename wrote the member: {writes}");
    }
    // Verify that the same tracer sees member writes when a rename commits.
    let (output, writes) = rename("volume", "volume", "file/approved");
    success(output);
    assert!(!writes.is_empty());
    assert_eq!(dataset_id("file/approved"), original);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_dataset_rename_survives_failed_receipt_delivery() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-rename-receipt");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let pool_name = pool.name.clone();
    let read = |kind: &str, leaf: &str| {
        ctl().args([kind, "get", &format!("{pool_name}/{leaf}"), "identity.guid", "--json"])
            .output().unwrap()
    };
    let guid = |kind: &str, leaf: &str| -> Value {
        serde_json::from_slice::<Value>(&success(read(kind, leaf))).unwrap()["value"].clone()
    };
    let mut ids = Vec::new();
    for (kind, old, new) in [("filesystem", "old-fs", "new-fs"), ("volume", "old-vol", "new-vol")] {
        let source = format!("{pool_name}/{old}");
        let target = format!("{pool_name}/{new}");
        let mut create = ctl();
        create.args([kind, "create", &source]);
        if kind == "filesystem" {
            create.arg("--no-mount");
        } else {
            create.args(["--size", "1MiB"]);
        }
        let created = json(&mut create);
        assert!(created["id"].is_string(), "{created}");
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = ctl().args([kind, "rename", &source, &target])
            .stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write live rename receipt to stdout:"), "{stderr}");
        assert!(stderr.contains(&format!("{kind} '{old}' renamed to '{new}' in imported pool '{pool_name}'")), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        assert_eq!(guid(kind, new), created["id"]);
        assert!(!read(kind, old).status.success());
        ids.push((kind, old, new, created["id"].clone()));
    }
    pool.export();
    pool.mount_again(&[]);
    for (kind, old, new, id) in ids {
        assert_eq!(guid(kind, new), id);
        assert!(!read(kind, old).status.success());
    }
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_dataset_rename_requires_a_filesystem_destination_parent() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-rename-parent");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let target = |name| format!("{}/{name}", pool.name);
    for name in ["fixed", "moving"] {
        json(ctl().args(["volume", "create", &target(name), "--size", "1MiB"]));
    }
    json(ctl().args(["filesystem", "create", &target("directory"), "--no-mount"]));
    let volume_id = |name| json(ctl().args(["volume", "get", &target(name), "identity.guid"]))["value"].clone();
    let id = volume_id("moving");
    let rename = |destination| ctl().args(["volume", "rename", &target("moving"), &target(destination)])
        .output().unwrap();
    let refused = rename("fixed/nested");
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("parent dataset is not a filesystem"), "{refused:?}");
    assert_eq!(volume_id("moving"), id);
    success(rename("directory/nested"));
    assert_eq!(volume_id("directory/nested"), id);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, strace, mount permissions, and writable TideFS runtime directories"]
fn offline_dataset_create_admits_before_any_member_write() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "create-claim");
    let member = pool.member.clone();
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let name = pool.name.clone();
    let select = |leaf| format!("{name}/{leaf}");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let member_fd = format!("<{}>", member.display());
    let claim_path = format!("\"{}\"", claim.display());
    let trace_path = work.path().join("create.trace");
    let run = |kind, leaf, key: Option<&str>, tmp: &Path, json: bool| {
        let mut cmd = Command::new("strace");
        cmd.args(["-f", "-yy", "-e", "trace=write,writev,pwrite64,pwritev,pwritev2,rename,renameat,renameat2,unlink,unlinkat", "-o"])
            .arg(&trace_path).arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args([kind, "create", &select(leaf)]).env("TMPDIR", tmp)
            .args(json.then_some("--json"));
        if kind == "volume" {
            cmd.args(["--size", "1MiB"]);
        } else {
            cmd.arg("--no-mount");
        }
        if let Some(key) = key {
            cmd.env(KEY, key);
        } else {
            cmd.env_remove(KEY);
        }
        let result = cmd.arg("--devices").arg(&member).output().unwrap();
        (result, fs::read_to_string(&trace_path).unwrap())
    };
    let mut before = blake3::Hasher::new().update_reader(File::open(&member).unwrap()).unwrap().finalize();
    let key = "42".repeat(32);
    let refuse = |kind, leaf, key, reason: &str, before| {
        let (output, trace) = run(kind, leaf, key, work.path(), true);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(!trace.contains(&member_fd), "refusal wrote a member: {kind} {leaf}");
        assert!(!claim.exists());
        assert_eq!(blake3::Hasher::new().update_reader(File::open(&member).unwrap()).unwrap().finalize(), before);
    };
    for kind in ["filesystem", "volume"] {
        refuse(kind, "missing/child", Some(&key), "parent object", before);
    }
    refuse("filesystem", "key-required", None, "root authentication key is required", before);
    let blocked = work.path().join("create-metadata-blocked");
    File::create_new(&blocked).unwrap();
    let metadata = blocked.join("tidefs-offline-pools").join(&uuid);
    for (kind, leaf, key) in [("volume", "disk", None), ("filesystem", "files", Some(key.as_str()))] {
        let surface = format!("{kind} create");
        for machine in [true, false] {
            let (output, trace) = run(kind, leaf, key, &blocked, machine);
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(!claim.exists(), "{surface} left claim {}: {output:?}", claim.display());
            assert!(!trace.contains(&claim_path), "{surface} touched the claim: {trace}");
            assert!(!trace.contains(&member_fd), "{surface} wrote the member: {trace}");
            let error = if machine {
                assert!(output.stderr.is_empty(), "{output:?}");
                let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["ok"], false, "{report}");
                assert_eq!(report["command"], surface, "{report}");
                assert_eq!(report["operation"], "create", "{report}");
                assert!(report.get("id").is_none(), "{report}");
                report["error"].as_str().unwrap().to_owned()
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                let error = String::from_utf8(output.stderr).unwrap();
                assert!(error.starts_with(&format!("tidefsctl {surface}: ")), "{error}");
                error
            };
            assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
            assert!(error.contains(metadata.to_str().unwrap()), "{error}");
        }
        assert_eq!(blake3::Hasher::new().update_reader(File::open(&member).unwrap()).unwrap().finalize(), before);
        let (output, trace) = run(kind, leaf, key, work.path(), true);
        let report: Value = serde_json::from_slice(&success(output)).unwrap();
        assert_eq!(report["name"], leaf, "{report}");
        assert_eq!(report["type"], kind, "{report}");
        let mut held = false;
        let mut wrote = false;
        for row in trace.lines() {
            if row.contains(&claim_path) && row.ends_with("= 0") {
                held = row.contains("rename");
            }
            if row.contains(&member_fd) {
                assert!(held, "member write outside import claim: {row}");
                wrote = true;
            }
        }
        assert!(wrote && !held && !claim.exists());
        before = blake3::Hasher::new().update_reader(File::open(&member).unwrap()).unwrap().finalize();
        refuse(kind, leaf, key, "already exists", before);
    }

    for kind in ["filesystem", "volume"] {
        refuse(kind, "disk/child", Some(&key), "parent object 'disk' is not a filesystem", before);
    }
    let (output, _) = run("volume", "files/child", None, work.path(), true);
    let nested: Value = serde_json::from_slice(&success(output)).unwrap();
    assert_eq!(nested["name"], "files/child", "{nested}");
    assert_eq!(nested["type"], "volume", "{nested}");
    let nested = json(ctl().args(["volume", "get", &select("files/child"), "space.capacity", "--devices"]).arg(&member));
    assert_eq!(nested["value"], 1 << 20, "{nested}");

    let status = json(ctl().args(["pool", "status", &name, "--devices"]).arg(&member));
    assert_eq!(status["state"], "EXPORTED");
    let prop = json(ctl().args(["volume", "get", &select("disk"), "space.capacity", "--devices"]).arg(&member));
    assert_eq!(prop["value"], 1 << 20, "{prop}");
    pool.mount_dataset_again(Some("files"), &["--read-only"], &[]);
    assert!(fs::read_dir(&pool.mount).unwrap().next().is_none());
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn explicit_offline_root_create_preserves_named_filesystem() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "explicit-root-bootstrap");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let named = format!("{}/files", pool.name);
    let create = |target: &str, member: &Path| {
        json(
            ctl()
                .args(["filesystem", "create", target, "--no-mount", "--devices"])
                .arg(member),
        )
    };
    let original = create(&named, &pool.member);
    pool.mount_dataset_again(Some("files"), &[], &[]);
    let witness = pool.mount.join("witness");
    let payload = b"synced before creating the canonical root";
    fs::write(&witness, payload).unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    // The Pool name alone and <pool>/root select the same canonical ID.
    let root = create(&pool.name, &pool.member);
    let root_id = tidefs_pool_runtime::ROOT_DATASET_ID.to_string();
    assert_eq!(root["id"], root_id, "{root}");
    pool.mount_again(&["--read-only"]);
    assert!(!witness.exists(), "named data must not appear in the root");
    let inventory = json(ctl().args(["filesystem", "list", "--pool", &pool.name]));
    let items = inventory["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|row| row["name"] == pool.name && row["id"] == root_id),
        "{inventory}"
    );
    assert!(
        items
            .iter()
            .any(|row| row["name"] == named && row["id"] == original["id"]),
        "{inventory}"
    );
    pool.export();
    pool.mount_dataset_again(Some("files"), &["--read-only"], &[]);
    assert_eq!(fs::read(&witness).unwrap(), payload);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_mount_refuses_root_bound_to_a_named_dataset_id() {
    use tidefs_dataset_lifecycle::{DatasetFlags, SyncGuarantee};
    use tidefs_local_filesystem::{
        create_filesystem_dataset_in_pool_runtime, RootAuthenticationKey,
    };
    use tidefs_local_object_store::{pool::AdmittedPoolOpen, StoreOptions};
    use tidefs_pool_runtime::{PoolRuntime, ROOT_DATASET_ID};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "wrong-root-id");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let guid = std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
    let locks = Path::new("/run/tidefs/import");
    let claim = locks.join(uuid);
    let options = StoreOptions::default();
    let mut owner = tidefs_pool_import::pool_import_owned_for_fixed_roster(
        std::slice::from_ref(&pool.member),
        locks,
        guid,
    )
    .unwrap();
    let metadata = work.path().join("fixture-runtime");
    fs::create_dir(&metadata).unwrap();
    let opened = owner
        .open_fixed_roster_pool(&metadata, &options, AdmittedPoolOpen::Writable)
        .unwrap();
    owner.activate_admitted_labels().unwrap();
    let mut runtime = PoolRuntime::open(opened).unwrap();
    // Reproduce the old offline create path: a signed root under a named ID.
    for path in ["root", "files"] {
        let id = runtime.next_named_dataset_id().unwrap();
        assert_ne!(id, ROOT_DATASET_ID);
        create_filesystem_dataset_in_pool_runtime(
            &mut runtime,
            path,
            id,
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
            RootAuthenticationKey::from_bytes32([0x42; 32]),
        )
        .unwrap();
    }
    drop(runtime);
    owner.export_offline().unwrap();
    assert!(!claim.exists());
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    let modified = pool.member.metadata().unwrap().modified().unwrap();
    fs::create_dir(&pool.mount).unwrap();
    let is_mounted = |path: &Path| {
        Command::new("mountpoint")
            .arg("-q")
            .arg(path)
            .status()
            .unwrap()
            .success()
    };
    for access in [Some("--read-only"), None] {
        let output = work.path().join("root-mount.log");
        let log = File::create(&output).unwrap();
        pool.child = Some(
            ctl()
                .args(["pool", "import", &pool.name, "--foreground", "--mountpoint"])
                .arg(&pool.mount)
                .args(access)
                .arg("--devices")
                .arg(&pool.member)
                .stdout(Stdio::from(log.try_clone().unwrap()))
                .stderr(Stdio::from(log))
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(8);
        let status = loop {
            if let Some(status) = pool.child.as_mut().unwrap().try_wait().unwrap() {
                break status;
            }
            assert!(
                !is_mounted(&pool.mount),
                "mounted root bound to a named dataset ID"
            );
            assert!(
                Instant::now() < deadline,
                "root mount did not finish: {}",
                fs::read_to_string(&output).unwrap()
            );
            thread::sleep(Duration::from_millis(25));
        };
        pool.child.take();
        let log = fs::read_to_string(output).unwrap();
        assert_eq!(status.code(), Some(1), "{log}");
        assert!(
            log.contains("canonical root filesystem has a non-reserved dataset ID"),
            "{log}"
        );
        assert!(!is_mounted(&pool.mount) && !claim.exists());
        assert_eq!(digest(), before);
        assert_eq!(
            pool.member.metadata().unwrap().modified().unwrap(),
            modified
        );
    }
    pool.mount_dataset_again(Some("files"), &["--read-only"], &[]);
    assert!(fs::read_dir(&pool.mount).unwrap().next().is_none());
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, strace, mount permissions, and writable TideFS runtime directories"]
fn offline_filesystem_destroy_keeps_member_writes_inside_the_claim() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "destroy-claim");
    let peer = work.path().join("member-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.clone(), peer.clone()];
    let created = json(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"]));
    assert_eq!(created["state"], "EXPORTED");
    pool.mount_again_on(&[], &[&peer]);
    let name = pool.name.clone();
    let target = |leaf| format!("{name}/{leaf}");
    for leaf in ["victim", "parent", "parent/child"] {
        success(ctl().args(["filesystem", "create", &target(leaf), "--no-mount"]).output().unwrap());
    }
    let witness = pool.mount.join("witness");
    fs::write(&witness, b"surviving file bytes").unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let child_mount = work.path().join("child-mount");
    fs::create_dir(&child_mount).unwrap();
    json(ctl().args(["filesystem", "mount", &target("parent/child")]).arg(&child_mount));
    let retained = format!("{}@retained", target("parent/child"));
    success(ctl().args(["snapshot", "create", &retained]).output().unwrap());
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let digest = || members.each_ref().map(|member| {
        blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
    });
    let member_write = |row: &str| {
        ["write(", "writev(", "pwrite64(", "pwritev(", "pwritev2("].iter().any(|op| row.contains(op))
            && members.iter().any(|member| row.contains(&format!("<{}>", member.display())))
    };
    let trace = work.path().join("destroy.trace");
    let run = |leaf, key: &str| {
        let output = Command::new("strace")
            .args(["-f", "-yy", "-e", "trace=write,writev,pwrite64,pwritev,pwritev2,rename,renameat,renameat2,unlink,unlinkat", "-o"])
            .arg(&trace)
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["filesystem", "destroy", &target(leaf), "--force", "--json", "--devices"])
            .args(&members)
            .env(KEY, key)
            .output().unwrap();
        (output, fs::read_to_string(&trace).unwrap())
    };
    let before = digest();
    for (leaf, key, reason) in [
        ("missing", "42", "does not exist"),
        ("parent", "42", "recursive or live filesystem destruction"),
        ("parent/child", "42", "recursive or live filesystem destruction"),
        ("victim", "43", "root authentication"),
    ] {
        let (output, trace) = run(leaf, &key.repeat(32));
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(!trace.lines().any(member_write), "refusal wrote a member: {leaf}");
        assert!(!claim.exists());
        assert_eq!(digest(), before);
    }

    let (output, trace) = run("victim", &"42".repeat(32));
    let report: Value = serde_json::from_slice(&success(output)).unwrap();
    assert_eq!(report["destroyed_entries"], 1, "{report}");
    let mut under_claim = false;
    let mut saw_writes = false;
    for row in trace.lines() {
        if row.contains(&format!("\"{}\"", claim.display())) && row.ends_with("= 0") {
            under_claim = row.contains("rename");
        }
        if member_write(row) {
            assert!(under_claim, "member write outside import claim: {row}");
            saw_writes = true;
        }
    }
    assert!(saw_writes && !under_claim && !claim.exists());
    pool.mount_again_on(&["--read-only"], &[&peer]);
    assert_eq!(fs::read(witness).unwrap(), b"surviving file bytes");
    let catalog = json(ctl().args(["filesystem", "list", "--pool", &name]));
    let rows = catalog["items"].as_array().unwrap();
    for leaf in ["parent", "parent/child"] {
        assert!(rows.iter().any(|row| row["name"] == target(leaf)), "{catalog}");
    }
    assert!(!rows.iter().any(|row| row["name"] == target("victim")), "{catalog}");
    pool.export();
}

#[test]
fn offline_filesystem_destroy_does_not_require_a_default_root() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "named-destroy");
    let member = &pool.member;
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let target = |name| format!("{}/{name}", pool.name);
    for name in ["victim", "sibling", "parent", "parent/child"] {
        json(ctl().args(["filesystem", "create", &target(name), "--devices"]).arg(member));
    }
    let destroy = |name| {
        let mut command = ctl();
        command.args(["filesystem", "destroy", &target(name), "--force", "--devices"])
            .arg(member).env("TMPDIR", work.path());
        command
    };
    let list = || json(ctl().args(["filesystem", "list", "--pool", &pool.name, "--devices"]).arg(member));
    let sibling_id = || {
        json(ctl().args(["filesystem", "get", &target("sibling"), "identity.guid", "--devices"])
            .arg(member))["value"].as_str().expect("sibling identity").to_owned()
    };
    let before = list();
    let expected_sibling = sibling_id();
    assert!(before["items"].as_array().unwrap().iter().any(|row| row["name"] == target("victim")));
    let state = || {
        let file = File::open(member).unwrap();
        let mtime = file.metadata().unwrap().modified().unwrap();
        (blake3::Hasher::new().update_reader(file).unwrap().finalize(), mtime)
    };
    let before_refusal = state();
    let blocked = work.path().join("blocked");
    File::create_new(&blocked).unwrap();
    assert_dataset_metadata_refusal(|| destroy("victim"), "filesystem destroy", &blocked, &uuid);
    assert_eq!(state(), before_refusal);
    assert_eq!(list(), before);
    let reply = json(&mut destroy("victim"));
    assert_eq!(reply["destroyed_entries"], 1, "{reply}");
    assert_eq!(reply["admission"]["live_mount"], false, "{reply}");
    let after = list();
    let unaffected = |report: &Value| report["items"].as_array().unwrap().iter()
        .filter(|row| row["name"] != target("victim")).cloned().collect::<Vec<_>>();
    assert_eq!(after["items"], Value::Array(unaffected(&before)));
    assert!(after["items"].as_array().unwrap().iter().all(|row| row["name"] != pool.name));
    assert_eq!(sibling_id(), expected_sibling);

    let unchanged = state();
    let refuse = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(reply["error"].as_str().unwrap().contains(reason), "{reply}");
    };
    refuse(destroy("victim").arg("--json").output().unwrap(), "does not exist");
    refuse(destroy("parent").arg("--json").output().unwrap(), "recursive or live filesystem destruction");
    refuse(destroy("sibling").arg("--json").env(KEY, "43".repeat(32)).output().unwrap(), "root authentication");
    let members = std::slice::from_ref(member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| {
            let output = destroy("sibling").arg("--json").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(reply["ok"], false, "{reply}");
            assert_eq!(reply["owner_required"], true, "{reply}");
        },
    ).unwrap();
    assert_eq!(state(), unchanged);
    assert_eq!(list(), after);
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(member))["state"],
        "EXPORTED");
}

#[test]
fn offline_filesystem_destroy_preserves_an_unreadable_reclaim_index() {
    check_offline_filesystem_destroy_preserves_an_unreadable_reclaim_object(false);
}

#[test]
fn offline_filesystem_destroy_preserves_an_unreadable_reclaim_page() {
    check_offline_filesystem_destroy_preserves_an_unreadable_reclaim_object(true);
}

fn check_offline_filesystem_destroy_preserves_an_unreadable_reclaim_object(corrupt_page: bool) {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use std::os::unix::fs::FileExt;
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::{
        filesystem_reclaim_index, FilesystemReclaimQueueUpdate, PoolRuntime,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "destroy-reclaim-index");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let target = |name| format!("{}/{name}", pool.name);
    for name in ["victim", "sibling"] {
        success(
            ctl()
                .args([
                    "filesystem",
                    "create",
                    &target(name),
                    "--no-mount",
                    "--devices",
                ])
                .arg(&pool.member)
                .output()
                .unwrap(),
        );
    }
    let metadata = work.path().join("reader");
    fs::create_dir(&metadata).unwrap();
    let members = std::slice::from_ref(&pool.member);
    let policy = PoolRedundancyPolicy::replicated(1);
    let options = StoreOptions::default();
    // One extent entry: object key, signed delta -1, queue family 0.
    let mut page = [0; 42];
    page[..32].copy_from_slice(blake3::hash(b"reclaim-destroy-fixture").as_bytes());
    page[32..40].copy_from_slice(&(-1i64).to_le_bytes());
    let digest = blake3::hash(&page);
    let mut index = filesystem_reclaim_index::MAGIC.to_vec();
    if corrupt_page {
        index.extend_from_slice(&1u16.to_le_bytes());
        index.extend_from_slice(digest.as_bytes());
    }
    let inspect = || {
        PoolRuntime::open_block_devices_read_only(&metadata, members, &pool.name, policy, &options)
            .unwrap()
    };
    let (id, index_key, page_key, victim_root, sibling_id) = {
        let mut runtime =
            PoolRuntime::open_block_devices(&metadata, members, &pool.name, policy, &options)
                .unwrap();
        let id = runtime.dataset_catalog().lookup("victim").unwrap();
        let page_key = filesystem_reclaim_index::page_key(id, digest.as_bytes());
        let pages = corrupt_page.then(|| (page_key, page.to_vec()));
        runtime
            .publish_filesystem_reclaim_queue(FilesystemReclaimQueueUpdate {
                dataset_id: id,
                index: &index,
                pages: pages.as_slice(),
            })
            .unwrap();
        let key = runtime.filesystem_reclaim_index_reference(id).unwrap().0;
        (
            id,
            key,
            page_key,
            *runtime.dataset_root(id).unwrap(),
            runtime.dataset_catalog().lookup("sibling").unwrap(),
        )
    };
    let (key, payload) = if corrupt_page {
        (page_key, page.as_slice())
    } else {
        (index_key, index.as_slice())
    };
    let offset = record_payload_offset(&pool.member, &key.as_bytes32(), payload);
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(&[payload[0] ^ 1], offset).unwrap();
    raw.sync_all().unwrap();
    let reclaim_failure = if corrupt_page {
        let runtime = inspect();
        assert_eq!(
            runtime.filesystem_reclaim_index(id).unwrap(),
            Some(index.clone())
        );
        runtime
            .pool()
            .get_with_current_receipt(tidefs_local_object_store::DeviceIoClass::Data, page_key)
            .unwrap_err()
            .to_string()
    } else {
        inspect()
            .filesystem_reclaim_index(id)
            .unwrap_err()
            .to_string()
    };
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&watch, &pool.member, WatchFlags::MODIFY).unwrap();
    let destroy = |name| {
        ctl()
            .args([
                "filesystem",
                "destroy",
                &target(name),
                "--force",
                "--devices",
            ])
            .arg(&pool.member)
            .output()
            .unwrap()
    };
    let refused = destroy("victim");
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    let no_write = matches!(
        inotify::Reader::new(&watch, &mut buffer).next(),
        Err(rustix::io::Errno::WOULDBLOCK)
    );
    raw.write_all_at(&payload[..1], offset).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(
        refused.status.code(),
        Some(1),
        "destroy discarded an unreadable reclaim object: {refused:?}"
    );
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(&reclaim_failure),
        "{refused:?}"
    );
    assert!(no_write, "refused destroy wrote to the Pool member");

    {
        let runtime = inspect();
        assert_eq!(runtime.dataset_root(id), Some(&victim_root));
        assert_eq!(
            runtime.filesystem_reclaim_index(id).unwrap().as_deref(),
            Some(index.as_slice())
        );
    }
    success(destroy("victim"));
    let runtime = inspect();
    assert!(!runtime.dataset_catalog().contains("victim"));
    assert_eq!(
        runtime.dataset_catalog().lookup("sibling").unwrap(),
        sibling_id
    );
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_filesystem_destroy_refuses_an_unreadable_detached_root() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-destroy-detached-root");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let victim = format!("{}/victim", pool.name);
    for path in [&pool.name, &victim] {
        success(
            ctl()
                .args(["filesystem", "create", path, "--no-mount", "--devices"])
                .arg(&pool.member)
                .output()
                .unwrap(),
        );
    }
    let metadata = work.path().join("reader");
    fs::create_dir(&metadata).unwrap();
    let inspect = |member: &PathBuf, pool_name: &str| {
        PoolRuntime::open_block_devices_read_only(
            &metadata,
            std::slice::from_ref(member),
            pool_name,
            PoolRedundancyPolicy::replicated(1),
            &StoreOptions::default(),
        )
        .unwrap()
    };
    let (victim_id, reference, bytes) = {
        let runtime = inspect(&pool.member, &pool.name);
        let id = runtime.dataset_catalog().lookup("victim").unwrap();
        let reference = *runtime.dataset_root(id).unwrap();
        (id, reference, runtime.load_root_reference(reference).unwrap())
    };
    let offset = record_payload_offset(&pool.member, &reference.object_key.as_bytes32(), &bytes);

    pool.mount_again(&[]);
    let payload = pool.mount.join("live.txt");
    fs::write(&payload, b"surviving live data").unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    let destroy = || {
        ctl()
            .args(["filesystem", "destroy", &victim, "--force"])
            .output()
            .unwrap()
    };
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(&[bytes[0] ^ 1], offset).unwrap();
    raw.sync_all().unwrap();
    let refused = destroy();
    raw.write_all_at(&bytes[..1], offset).unwrap();
    raw.sync_all().unwrap();

    assert_eq!(
        refused.status.code(),
        Some(1),
        "destroy removed an unreadable detached filesystem: {refused:?}"
    );
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("referenced immutable object is missing"),
        "{refused:?}"
    );
    assert_eq!(fs::read(&payload).unwrap(), b"surviving live data");
    let receipt = json(ctl().args(["filesystem", "destroy", &victim, "--force"]));
    assert_eq!(receipt["pool_uuid"], ready_pool_status(&pool.name)["pool_uuid"], "{receipt}");
    assert_eq!(receipt["pool_name"], pool.name, "{receipt}");
    assert_eq!(receipt["name"], "victim", "{receipt}");
    assert_eq!(receipt["id"], victim_id.to_string(), "{receipt}");
    assert_eq!(receipt["destroyed_entries"], 1, "{receipt}");
    assert_eq!(receipt["live_mount"], false, "{receipt}");
    pool.export();
    let runtime = inspect(&pool.member, &pool.name);
    assert!(!runtime.dataset_catalog().contains("victim"));
    assert!(runtime.dataset_catalog().contains("root"));
}

#[test]
fn offline_volume_destroy_admits_the_exact_volume_before_writes() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "volume-destroy-claim");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let qualified = |name| format!("{}/{name}", pool.name);
    for name in ["victim", "retained"] {
        success(ctl().args(["volume", "create", &qualified(name), "--size", "1MiB", "--devices"])
            .arg(&pool.member).output().unwrap());
    }
    success(ctl().args(["filesystem", "create", &qualified("file"), "--devices"])
        .arg(&pool.member).output().unwrap());
    let destroy = |name| {
        let mut command = ctl();
        command.args(["volume", "destroy", &qualified(name), "--devices"])
            .arg(&pool.member).env("TMPDIR", work.path());
        command
    };
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let before = digest();
    let modified = || fs::metadata(&pool.member).unwrap().modified().unwrap();
    let before_modified = modified();
    let blocked = work.path().join("blocked");
    File::create_new(&blocked).unwrap();
    assert_dataset_metadata_refusal(|| destroy("victim"), "volume destroy", &blocked, &uuid);
    assert_eq!(digest(), before);
    assert_eq!(modified(), before_modified);
    assert_eq!(json(ctl().args(["volume", "get", &qualified("victim"), "space.capacity", "--devices"])
        .arg(&pool.member))["value"], 1 << 20);
    for (name, reason) in [("missing", "does not exist"), ("file", "not a volume")] {
        let refused = destroy(name).arg("--force").arg("--json").output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert_eq!(digest(), before);
        // Activation followed by export can restore the same label bytes.
        assert_eq!(modified(), before_modified);
    }
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| {
            let refused = destroy("victim").output().unwrap();
            assert_eq!(refused.status.code(), Some(1), "{refused:?}");
            assert_eq!(digest(), before);
            assert_eq!(modified(), before_modified);
        },
    ).unwrap();
    let result = json(&mut destroy("victim"));
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["destroyed_entries"], 1, "{result}");
    let status = json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member));
    assert_eq!(status["state"], "EXPORTED", "{status}");
    let catalog = json(ctl().args(["dataset", "list", "--pool", &pool.name, "--devices"]).arg(&pool.member));
    let rows = catalog["items"].as_array().unwrap();
    assert!(!rows.iter().any(|row| row["name"] == qualified("victim")), "{catalog}");
    for name in ["retained", "file"] {
        assert!(rows.iter().any(|row| row["name"] == qualified(name)), "{catalog}");
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_volume_destroy_preserves_the_receipt_on_stdout_failure() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "volume-destroy-output");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let create = |name| {
        let target = format!("{}/{name}", pool.name);
        json(ctl().args(["volume", "create", &target, "--size", "1MiB", "--devices"])
            .arg(&pool.member))["id"].as_str().unwrap().to_owned()
    };
    let retained = format!("{}/retained", pool.name);
    create("retained");
    for (name, machine) in [("json-victim", true), ("text-victim", false)] {
        let id = create(name);
        let target = format!("{}/{name}", pool.name);
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = ctl().args(["volume", "destroy", &target, "--devices"])
            .arg(&pool.member).args(machine.then_some("--json"))
            .stdout(Stdio::from(full)).output().unwrap();
        assert!(!claim.exists(), "{}", claim.display());
        let status = json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member));
        assert_eq!(status["state"], "EXPORTED", "{status}");
        let catalog = json(ctl().args(["dataset", "list", "--pool", &pool.name, "--devices"]).arg(&pool.member));
        let rows = catalog["items"].as_array().unwrap();
        assert!(!rows.iter().any(|row| row["name"] == target), "{catalog}");
        assert!(rows.iter().any(|row| row["name"] == retained), "{catalog}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("logically destroyed") && stderr.contains(&target) && stderr.contains(&id), "{stderr}");
        assert!(stderr.contains("reclaim authority=pool-delete") && stderr.contains("pending_objects=") && stderr.contains("secure_erasure=false"), "{stderr}");
        assert!(stderr.contains("failed to write stdout:") && !stderr.contains("panicked"), "{stderr}");
    }
}

#[test]
#[ignore = "requires tidefs-local-object-store/distributed-repair and writable TideFS runtime directories"]
fn offline_erasure_volume_snapshot_scrub_refuses_a_reconstructible_shard() {
    check_offline_redundant_volume_snapshot_scrub(true);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_three_copy_volume_snapshot_scrub_refuses_a_corrupt_replica() {
    check_offline_redundant_volume_snapshot_scrub(false);
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and TIDEFS_TEST_NAMED_PACK_MOUNT on fs-verity ext4"]
fn mounted_volume_snapshot_scrub_refuses_replaced_pack_directory() {
    use std::os::unix::fs::DirBuilderExt;
    use tidefs_dataset_catalog::{DatasetFlags, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let mount = std::env::var_os("TIDEFS_TEST_NAMED_PACK_MOUNT").expect("fs-verity mount");
    let work = tempfile::tempdir().unwrap();
    let backing = tempfile::tempdir_in(mount).unwrap();
    let packs = backing.path().join("packs");
    let detached = backing.path().join("detached");
    let make_pack_dir = || fs::DirBuilder::new().mode(0o700).create(&packs).unwrap();
    make_pack_dir();
    let mut pool = Pool::new(work.path(), "packed-volume-scrub");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let packed = (0..16).flat_map(|page| vec![0x40 + page; 4096]).collect::<Vec<u8>>();
    let pack_name = {
        let metadata = work.path().join("runtime");
        fs::create_dir(&metadata).unwrap();
        let mut runtime = PoolRuntime::open_block_devices(
            &metadata, std::slice::from_ref(&pool.member), &pool.name,
            PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        runtime.configure_named_pack_directory(&packs).unwrap();
        for name in ["raw", "packed"] {
            runtime.create_volume(
                name, runtime.next_named_dataset_id().unwrap(), 4 << 20,
                Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
            ).unwrap();
            let mut volume = runtime.open_volume(name).unwrap();
            volume.write_blocks(&runtime, 0, &packed).unwrap();
            volume.flush(&mut runtime).unwrap();
            if name == "packed" {
                assert!(volume.move_named_pack(&mut runtime, 0).unwrap());
            }
            drop(volume);
            runtime.create_volume_snapshot(&format!("{name}@saved")).unwrap();
        }
        runtime.pool_mut().sync_all().unwrap();
        runtime.pool().named_pack_content_key(&packed).to_string()
    };
    success(ctl().args([
        "filesystem", "create", &pool.name, "--no-mount", "--devices",
    ]).arg(&pool.member).output().unwrap());

    pool.mount_again(&["--read-only"]);
    let scrub = |name| {
        let target = format!("{}/{name}@saved", pool.name);
        let output = ctl().args(["snapshot", "scrub", &target, "--json"]).output().unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        assert_eq!(report["target"], target, "{report}");
        assert_eq!(report["scope"], "retained-volume-snapshot", "{report}");
        assert_eq!(report["state_source"], "live-owner", "{report}");
        assert_eq!(report["repair_attempted"], false, "{report}");
        (output.status, report)
    };
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let pristine = digest();
    let (status, healthy) = scrub("packed");
    assert!(status.success(), "{healthy}");
    assert_eq!(healthy["pass"], true);
    assert_eq!(healthy["payloads"], 1);

    fs::rename(&packs, &detached).unwrap();
    make_pack_dir();
    assert_eq!(fs::read(detached.join(".selected").join(pack_name)).unwrap(), packed);
    let (status, raw) = scrub("raw");
    assert!(status.success(), "{raw}");
    assert_eq!(raw["pass"], true);
    assert_eq!(raw["payloads"], 1);
    let (status, failed) = scrub("packed");
    assert_eq!(status.code(), Some(1), "{failed}");
    assert_eq!(failed["pass"], false);
    assert!(failed["payloads"].is_null(), "{failed}");
    assert!(failed["scan_error"].as_str().unwrap().contains("no longer names the locked pack directory"), "{failed}");
    assert_eq!(digest(), pristine);

    pool.export();
    let target = format!("{}/packed@saved", pool.name);
    let cold_scrub = || ctl().args(["snapshot", "scrub", &target, "--json", "--devices"])
        .arg(&pool.member).output().unwrap();
    assert_eq!(cold_scrub().status.code(), Some(1));
    fs::remove_dir(&packs).unwrap();
    fs::rename(&detached, &packs).unwrap();
    let restored = cold_scrub();
    assert!(restored.status.success(), "{restored:?}");
    let report: Value = serde_json::from_slice(&restored.stdout).unwrap();
    assert_eq!(report["pass"], true);
    assert_eq!(report["payloads"], healthy["payloads"]);
    assert_eq!(report["snapshot_generation"], healthy["snapshot_generation"]);
    assert_eq!(digest(), pristine);
}

fn check_offline_redundant_volume_snapshot_scrub(erasure: bool) {
    use std::os::unix::fs::FileExt;
    use tidefs_dataset_catalog::{DatasetFlags, SyncGuarantee};
    use tidefs_local_object_store::constants::{RECORD_HEADER_LEN, RECORD_MAGIC_BYTES};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let (pool_name, label_policy, policy, damage_error) = if erasure {
        ("erasure-volume-scrub", "erasure=2+1", PoolRedundancyPolicy::erasure(2, 1), "erasure placement target")
    } else {
        ("three-copy-volume-scrub", "replicated=3", PoolRedundancyPolicy::Replicated { copies: 3 }, "replicated placement target")
    };
    let pool = Pool::new(work.path(), pool_name);
    let members = [pool.member.clone(), work.path().join("member-1"), work.path().join("member-2")];
    for member in &members[1..] {
        File::create(member).unwrap().set_len(256 << 20).unwrap();
    }
    let created = json(pool.create().args(&members[1..]).args([
        "--redundancy", label_policy, "--no-mount",
    ]));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = &created["pool_guid"];

    let metadata = work.path().join("runtime");
    fs::create_dir(&metadata).unwrap();
    let options = StoreOptions::default();
    let mut payload = vec![0; 64 << 10];
    blake3::Hasher::new_derive_key("TideFS retained volume scrub fixture")
        .finalize_xof().fill(&mut payload);
    let saved = {
        let mut runtime = PoolRuntime::open_block_devices(&metadata, &members, &pool.name, policy, &options).unwrap();
        runtime.create_volume(
            "vol", runtime.next_named_dataset_id().unwrap(), 4 << 20, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let mut volume = runtime.open_volume("vol").unwrap();
        volume.write_blocks(&runtime, 0, &payload).unwrap();
        volume.flush(&mut runtime).unwrap();
        drop(volume);
        let saved = runtime.create_volume_snapshot("vol@saved").unwrap();
        runtime.pool_mut().sync_all().unwrap();
        saved
    };

    let selector = format!("{}/vol@saved", pool.name);
    let scrub = || {
        let output = ctl().args(["snapshot", "scrub", &selector, "--json", "--devices"])
            .args(&members).output().unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        assert_eq!(report["snapshot"], selector, "{report}");
        assert_eq!(&report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["state_source"], "offline-explicit-devices", "{report}");
        assert_eq!(report["repair_attempted"], false, "{report}");
        (output.status, report)
    };
    let digest = || members.each_ref().map(|member| {
        blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
    });
    let pristine = digest();
    let (status, healthy) = scrub();
    assert!(status.success(), "{healthy}");
    assert_eq!(healthy["pass"], true);
    assert_eq!(healthy["snapshot_generation"], saved.snapshot_generation);
    assert_eq!(healthy["payloads"], 1);
    assert_eq!(digest(), pristine);

    // Locate the exact record by its complete bytes, not a record ordinal.
    // Damage one body without altering the receipt or the other targets.
    let stored_payload = if erasure { &payload[..payload.len() / 2] } else { payload.as_slice() };
    let search_members = if erasure { &members[..] } else { &members[2..] };
    let mut located = None;
    for member in search_members {
        let bytes = fs::read(member).unwrap();
        for (at, prefix) in bytes.windows(32).enumerate() {
            if prefix == &stored_payload[..32] && bytes.get(at..at + stored_payload.len()) == Some(stored_payload) {
                assert!(at >= RECORD_HEADER_LEN);
                assert_eq!(&bytes[at - RECORD_HEADER_LEN..at - RECORD_HEADER_LEN + 8], &RECORD_MAGIC_BYTES);
                assert!(located.replace((member, at as u64)).is_none(), "duplicate record");
            }
        }
    }
    let (member, at) = located.expect("retained volume payload target");
    let raw = File::options().write(true).open(member).unwrap();
    raw.write_all_at(&[stored_payload[0] ^ 1], at).unwrap();
    raw.sync_all().unwrap();
    let damaged = digest();
    assert_eq!(pristine.iter().zip(&damaged).filter(|(before, after)| before != after).count(), 1);

    {
        let runtime = PoolRuntime::open_block_devices_read_only(&metadata, &members, &pool.name, policy, &options).unwrap();
        let volume = runtime.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&runtime, 0, 16).unwrap(), payload);
    }
    let (status, failed) = scrub();
    assert_eq!(status.code(), Some(1), "{failed}");
    assert_eq!(failed["pass"], false, "{failed}");
    assert!(failed["scan_error"].as_str().is_some_and(|error| error.contains(damage_error)), "{failed}");
    assert_eq!(digest(), damaged);

    raw.write_all_at(&stored_payload[..1], at).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(digest(), pristine);
    let (status, restored) = scrub();
    assert!(status.success(), "{restored}");
    assert_eq!(restored, healthy);
    assert_eq!(digest(), pristine);
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, writable TideFS runtime directories, and tidefs-local-object-store/distributed-repair"]
fn erasure_filesystem_snapshot_scrub_refuses_reconstructed_metadata() {
    check_redundant_filesystem_snapshot_scrub(
        tidefs_local_object_store::PoolRedundancyPolicy::erasure(2, 1),
    );
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn offline_snapshot_scrub_identifies_same_name_pools() {
    use std::io::Write;

    let work = tempfile::tempdir().unwrap();
    let mut first = Pool::new(work.path(), "scrub-identity-first");
    let mut second = Pool::new(work.path(), "scrub-identity-second");
    second.name = first.name.clone();
    let target = format!("{}@saved", first.name);
    let absent = format!("{}@absent", first.name);
    let blocked = work.path().join("blocked");
    File::create_new(&blocked).unwrap();
    let mut previous_uuid = None;
    for pool in [&mut first, &mut second] {
        let created = json(pool.create().arg("--no-mount"));
        let uuid = created["pool_guid"].as_str().unwrap();
        assert_ne!(previous_uuid.as_deref(), Some(uuid));
        pool.mount_again(&[]);
        let mut file = File::create(pool.mount.join("file")).unwrap();
        file.write_all(b"content retained in both Pools").unwrap();
        file.sync_all().unwrap();
        drop(file);
        success(ctl().args(["snapshot", "create", &target]).output().unwrap());
        pool.export();
        assert!(pool.child.take().unwrap().wait().unwrap().success());

        let inspect = |operation: &str, target: &str| {
            let mut command = ctl();
            command.env("TMPDIR", work.path()).args(["snapshot", operation, target]);
            if operation == "get" {
                command.arg("snapshot.source_type");
            }
            command.arg("--devices").arg(&pool.member);
            command
        };
        let scrub = |target: &str| {
            inspect("scrub", target).arg("--json").output().unwrap()
        };
        let digest = || blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
        let before = digest();
        let uuid_hex = uuid.replace('-', "");
        let claim = Path::new("/run/tidefs/import").join(&uuid_hex);
        let expected_path = blocked.join("tidefs-offline-pools").join(&uuid_hex);
        for operation in ["get", "scrub"] {
            for machine in [true, false] {
                let output = inspect(operation, &target).env("TMPDIR", &blocked)
                    .args(machine.then_some("--json")).output().unwrap();
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                let error = if machine {
                    assert!(output.stderr.is_empty(), "{output:?}");
                    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                    if operation == "get" {
                        assert_eq!(report["ok"], false, "{report}");
                        assert_eq!(report["operation"], "get", "{report}");
                        assert!(report.get("value").is_none() && report.get("items").is_none(), "{report}");
                        report["error"].as_str().unwrap().to_owned()
                    } else {
                        assert_eq!(report["pass"], false, "{report}");
                        assert_eq!(report["snapshot"], target, "{report}");
                        assert_eq!(report["repair_attempted"], false, "{report}");
                        for field in ["pool_uuid", "scope", "source_generation", "snapshot_generation"] {
                            assert!(report.get(field).is_none(), "{report}");
                        }
                        report["scan_error"].as_str().unwrap().to_owned()
                    }
                } else {
                    assert!(output.stdout.is_empty(), "{output:?}");
                    String::from_utf8(output.stderr).unwrap()
                };
                assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
                assert!(error.contains(expected_path.to_str().unwrap()), "{error}");
                assert!(!claim.exists(), "{error}");
            }
        }
        assert_eq!(digest(), before);
        let property = json(&mut inspect("get", &target));
        assert_eq!(property["value"], "filesystem", "{property}");
        let result: Value = serde_json::from_slice(&success(scrub(&target))).unwrap();
        assert_eq!(result["pass"], true);
        assert_eq!(result["snapshot"], target);
        assert_eq!(result["pool"], pool.name);
        assert_eq!(result["pool_uuid"], uuid, "offline scrub did not identify the opened Pool");

        let missing = scrub(&absent);
        assert_eq!(missing.status.code(), Some(1), "{missing:?}");
        let result: Value = serde_json::from_slice(&missing.stdout).unwrap();
        assert_eq!(result["pass"], false);
        assert!(result.get("pool_uuid").is_none(), "{result}");
        assert!(result["scan_error"].as_str().unwrap().contains("not found"), "{result}");
        assert_eq!(digest(), before);
        assert!(!Path::new("/run/tidefs/import").join(uuid.replace('-', "")).exists());
        previous_uuid = Some(uuid.to_owned());
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn mirror_filesystem_snapshot_scrub_refuses_a_corrupt_metadata_copy() {
    check_redundant_filesystem_snapshot_scrub(
        tidefs_local_object_store::PoolRedundancyPolicy::replicated(2),
    );
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn three_copy_filesystem_snapshot_scrub_refuses_a_corrupt_metadata_replica() {
    check_redundant_filesystem_snapshot_scrub(
        tidefs_local_object_store::PoolRedundancyPolicy::replicated(3),
    );
}

#[derive(Clone, Copy)]
enum RetainedScrubObject {
    Superblock,
    SnapshotDescriptor,
    CapturedFilesystem,
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn live_committed_volume_scrub_reports_the_exact_volume_without_writes() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "committed-volume-scrub");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let volume = format!("{}/data", pool.name);
    json(ctl().args(["filesystem", "create", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    json(ctl().args(["volume", "create", &volume, "--size", "4MiB", "--devices"]).arg(&pool.member));
    pool.mount_again(&["--read-only"]);
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let check = |target: &str, pass: bool| {
        let output = ctl().args(["volume", "scrub", target, "--json"]).output().unwrap();
        assert_eq!(output.status.code(), Some(i32::from(!pass)), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["pool_name"], pool.name, "{report}");
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["target"], target, "{report}");
        assert_eq!(report["scope"], "committed-volume", "{report}");
        assert_eq!(report["pass"], pass, "{report}");
        assert_eq!(report["repair_attempted"], false, "{report}");
        if pass {
            assert!(report["scan_error"].is_null() && report["volume_generation"].is_u64(), "{report}");
        } else {
            assert!(report["scan_error"].as_str().is_some_and(|error| !error.is_empty()), "{report}");
        }
    };
    check(&volume, true);
    check(&format!("{}/missing", pool.name), false);
    assert_eq!(digest(), before);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn snapshot_get_requires_the_captured_volume_root_for_every_property() {
    use std::os::unix::fs::FileExt;
    use tidefs_dataset_catalog::{DatasetFlags, SyncGuarantee};
    use tidefs_local_filesystem::{LocalFileSystem, LocalStorageAllocatorPolicy, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "snapshot-get-volume-root");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let metadata = work.path().join("runtime");
    fs::create_dir(&metadata).unwrap();
    let options = StoreOptions::default();
    let mut runtime = PoolRuntime::open_block_devices(
        &metadata, std::slice::from_ref(&pool.member), &pool.name,
        PoolRedundancyPolicy::replicated(1), &options,
    ).unwrap();
    let id = runtime.next_named_dataset_id().unwrap();
    runtime.create_volume("data", id, 4 << 20, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
    let saved = runtime.create_volume_snapshot("data@saved").unwrap();
    runtime.resize_volume("data", 8 << 20).unwrap();
    let captured = runtime.load_snapshot_root(saved.snapshot_id).unwrap().source_reference;
    assert_ne!(runtime.dataset_root(id), Some(&captured));
    let old = runtime.load_root_reference(captured).unwrap();
    let mut root = LocalFileSystem::open_mounted_on_pool(
        runtime.into_pool(), "root", options, LocalStorageAllocatorPolicy::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    root.close_mounted().unwrap();
    drop(root);
    let at = record_payload_offset(&pool.member, &captured.object_key.as_bytes32(), &old);

    let volume = format!("{}/data", pool.name);
    let target = format!("{volume}@saved");
    let member = pool.member.clone();
    let get = |property, offline| {
        let mut command = ctl();
        command.args(["snapshot", "get", &target, property, "--json"]);
        if offline {
            command.arg("--devices").arg(&member);
        }
        command.output().unwrap()
    };
    let raw = File::options().write(true).open(&member).unwrap();
    let damage = |byte| {
        raw.write_all_at(&[byte], at).unwrap();
        raw.sync_all().unwrap();
    };
    let sample = |offline| {
        let properties = ["all", "space.capacity", "snapshot.source_generation", "identity.guid"];
        let healthy = properties.map(|property| success(get(property, offline)));
        let capacity: Value = serde_json::from_slice(&healthy[1]).unwrap();
        assert_eq!(capacity["value"], 4 << 20, "{capacity}");
        let generation: Value = serde_json::from_slice(&healthy[2]).unwrap();
        assert_eq!(generation["value"], saved.source_generation, "{generation}");
        damage(old[0] ^ 1);
        let damaged = properties.map(|property| get(property, offline));
        damage(old[0]);
        assert_eq!(properties.map(|property| success(get(property, offline))), healthy);
        properties.into_iter().zip(damaged)
    };
    pool.mount_again(&["--read-only"]);
    let mounted = sample(false);
    let live = json(ctl().args(["volume", "get", &volume, "space.capacity"]));
    assert_eq!(live["value"], 8 << 20, "{live}");
    pool.export();
    let exported = sample(true);
    let runs = [(false, mounted), (true, exported)];
    let unexpected: Vec<_> = runs.clone().into_iter().flat_map(|(offline, outputs)| {
        outputs.filter_map(move |(property, report)| {
            (report.status.code() != Some(1)).then_some((offline, property, report))
        })
    }).collect();
    assert!(unexpected.is_empty(), "wrong exit status for (offline, property, output): {unexpected:?}");
    for (offline, outputs) in runs {
        for (property, report) in outputs {
            let report: Value = serde_json::from_slice(&report.stdout).unwrap();
            assert_eq!(report["ok"], false, "{property}: {report}");
            assert!(report.get("items").is_none() && report.get("value").is_none(), "{report}");
            let error = report["error"].as_str().expect("snapshot get refusal diagnostic");
            // The exported opener verifies retained roots before property rendering.
            assert!(if offline { !error.is_empty() } else { error.contains("captured volume root") }, "{report}");
        }
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn live_snapshot_get_requires_the_captured_filesystem_root() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::ROOT_DATASET_ID;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "snapshot-get-root");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let metadata = work.path().join("runtime");
    fs::create_dir(&metadata).unwrap();
    let mut root = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        &metadata, std::slice::from_ref(&pool.member), &pool.name,
        PoolRedundancyPolicy::replicated(1), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    root.create_file("/payload", 0o644).unwrap();
    root.write_file("/payload", 0, b"retained").unwrap();
    root.sync_all().unwrap();
    root.create_snapshot("saved").unwrap();
    root.write_file("/payload", 0, b"new data").unwrap();
    root.sync_all().unwrap();
    let runtime = root.pool_runtime();
    let id = runtime.dataset_catalog().snapshot_lookup("root@saved").unwrap();
    let captured = runtime.load_snapshot_root(id).unwrap().source_reference;
    assert_ne!(runtime.dataset_root(ROOT_DATASET_ID), Some(&captured));
    let old = runtime.load_root_reference(captured).unwrap();
    root.close_mounted().unwrap();
    drop(root);

    let at = record_payload_offset(&pool.member, &captured.object_key.as_bytes32(), &old);
    let target = format!("{}@saved", pool.name);
    let get = || ctl().args(["snapshot", "get", &target, "all", "--json"]).output().unwrap();
    pool.mount_again(&["--read-only"]);
    let healthy = success(get());
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(&[old[0] ^ 1], at).unwrap();
    raw.sync_all().unwrap();
    let damaged = get();
    let live = fs::read(pool.mount.join("payload"));
    raw.write_all_at(&old[..1], at).unwrap();
    raw.sync_all().unwrap();
    let restored = get();
    pool.export();

    assert_eq!(live.unwrap(), b"new data");
    assert_eq!(damaged.status.code(), Some(1), "{damaged:?}");
    let report: Value = serde_json::from_slice(&damaged.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("items").is_none(), "{report}");
    assert!(report["error"].as_str().is_some_and(|error| error.contains("captured filesystem root")), "{report}");
    assert_eq!(success(restored), healthy);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_holds_require_a_readable_captured_root() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::ROOT_DATASET_ID;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-holds-captured-root");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let mut root = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("runtime"), std::slice::from_ref(&pool.member), &pool.name,
        PoolRedundancyPolicy::replicated(1), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    root.create_snapshot("saved").unwrap();
    root.hold_snapshot("saved").unwrap();
    root.create_snapshot("other").unwrap();
    root.hold_snapshot("other").unwrap();
    let runtime = root.pool_runtime();
    let saved = runtime.dataset_catalog().snapshot_lookup("root@saved").unwrap();
    let other = runtime.dataset_catalog().snapshot_lookup("root@other").unwrap();
    let captured = runtime.load_snapshot_root(saved).unwrap().source_reference;
    assert_ne!(runtime.load_snapshot_root(other).unwrap().source_reference, captured);
    assert_ne!(runtime.dataset_root(ROOT_DATASET_ID), Some(&captured));
    let bytes = runtime.load_root_reference(captured).unwrap();
    root.close_mounted().unwrap();
    drop(root);

    let offset = record_payload_offset(&pool.member, &captured.object_key.as_bytes32(), &bytes);
    pool.mount_again(&["--read-only"]);
    let holds = |name| {
        ctl().args(["snapshot", "holds", &pool.name]).args(name).output().unwrap()
    };
    let names = [None, Some("saved"), Some("other")];
    let healthy = names.map(|name| success(holds(name)));
    assert_eq!(healthy[0], b"snapshot hold 'other' kind=snapshot holds=1\nsnapshot hold 'saved' kind=snapshot holds=1\n");

    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(&[bytes[0] ^ 1], offset).unwrap();
    raw.sync_all().unwrap();
    let [all, saved, other] = names.map(holds);
    raw.write_all_at(&bytes[..1], offset).unwrap();
    raw.sync_all().unwrap();
    let restored = names.map(|name| success(holds(name)));
    pool.export();

    for refused in [all, saved] {
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        let error = String::from_utf8_lossy(&refused.stderr);
        assert!(error.contains("could not verify retained snapshot authority"), "{refused:?}");
    }
    assert_eq!(success(other), healthy[2]);
    assert_eq!(restored, healthy);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_hold_and_release_refuse_an_unreadable_captured_root() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::ROOT_DATASET_ID;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-hold-placement");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let mut root = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("runtime"), std::slice::from_ref(&pool.member), &pool.name,
        PoolRedundancyPolicy::replicated(1), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    root.create_snapshot("saved").unwrap();
    root.create_file("/current", 0o644).unwrap();
    root.sync_all().unwrap();
    let runtime = root.pool_runtime();
    let id = runtime.dataset_catalog().snapshot_lookup("root@saved").unwrap();
    let captured = runtime.load_snapshot_root(id).unwrap().source_reference;
    assert_ne!(runtime.dataset_root(ROOT_DATASET_ID), Some(&captured));
    let bytes = runtime.load_root_reference(captured).unwrap();
    root.close_mounted().unwrap();
    drop(root);

    let offset = record_payload_offset(&pool.member, &captured.object_key.as_bytes32(), &bytes);
    pool.mount_again(&[]);
    let admin = |operation| ctl().args(["snapshot", operation, &pool.name, "saved"]).output().unwrap();
    let before = b"snapshot hold 'saved' kind=snapshot holds=0\n";
    assert_eq!(success(admin("holds")), before);
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(&[bytes[0] ^ 1], offset).unwrap();
    raw.sync_all().unwrap();
    let refused = admin("hold");
    raw.write_all_at(&bytes[..1], offset).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("referenced immutable object is missing"), "{refused:?}");
    assert_eq!(success(admin("holds")), before);
    assert_eq!(success(admin("hold")), b"snapshot hold 'saved' kind=snapshot holds=1 held\n");

    let release = || ctl().args(["snapshot", "release", &pool.name, "saved", "--devices"])
        .arg(&pool.member).output().unwrap();
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    raw.write_all_at(&[bytes[0] ^ 1], offset).unwrap();
    raw.sync_all().unwrap();
    let damaged = digest();
    let refused = release();
    let after_refusal = digest();
    raw.write_all_at(&bytes[..1], offset).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("referenced immutable object is missing"), "{refused:?}");
    assert_eq!(after_refusal, damaged);
    assert_eq!(success(admin("holds")), b"snapshot hold 'saved' kind=snapshot holds=1\n");
    assert_eq!(success(release()), b"snapshot hold 'saved' kind=snapshot holds=0 released\n");

    pool.export();
    let exported = ctl().args(["snapshot", "holds", &pool.name, "saved", "--devices"])
        .arg(&pool.member).output().unwrap();
    assert_eq!(success(exported), before);
}

#[test]
fn offline_snapshot_holds_require_a_readable_captured_root() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::ROOT_DATASET_ID;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "holds-captured-root");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("runtime"), std::slice::from_ref(&pool.member), &pool.name,
        PoolRedundancyPolicy::replicated(1), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    fs.create_snapshot("saved").unwrap();
    fs.hold_snapshot("saved").unwrap();
    fs.create_snapshot("other").unwrap();
    let runtime = fs.pool_runtime();
    let id = runtime.dataset_catalog().snapshot_lookup("root@saved").unwrap();
    let captured = runtime.load_snapshot_root(id).unwrap().source_reference;
    assert_ne!(runtime.dataset_root(ROOT_DATASET_ID), Some(&captured));
    let bytes = runtime.load_root_reference(captured).unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    let holds = |name| {
        let mut command = ctl();
        command.args(["snapshot", "holds", &pool.name]);
        command.args(name).arg("--devices").arg(&pool.member).output().unwrap()
    };
    let saved = b"snapshot hold 'saved' kind=snapshot holds=1\n";
    assert_eq!(success(holds(None)), saved);
    assert_eq!(success(holds(Some("saved"))), saved);
    let other = success(holds(Some("other")));
    let offset = record_payload_offset(&pool.member, &captured.object_key.as_bytes32(), &bytes);
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(&[bytes[0] ^ 1], offset).unwrap();
    raw.sync_all().unwrap();
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let refused = [
        (holds(None), "read-only Pool open failed"),
        (holds(Some("saved")), "read-only filesystem open failed"),
        (holds(Some("other")), "read-only filesystem open failed"),
    ];
    let after = digest();
    raw.write_all_at(&bytes[..1], offset).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(before, after, "offline hold inspection changed the damaged member");
    for (output, phase) in refused {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(phase), "{output:?}");
        assert!(error.contains("referenced immutable object is missing"), "{output:?}");
    }
    assert_eq!(success(holds(None)), saved);
    assert_eq!(success(holds(Some("other"))), other);
}

#[test]
fn offline_volume_snapshot_destroy_refuses_damaged_payload_before_writes() {
    check_offline_volume_destroy_payload(VolumeDeletionTarget::Snapshot);
}

#[test]
fn offline_volume_destroy_refuses_damaged_payload_before_writes() {
    check_offline_volume_destroy_payload(VolumeDeletionTarget::Volume);
}

#[test]
fn offline_volume_clone_delete_refuses_damaged_payload_before_writes() {
    check_offline_volume_destroy_payload(VolumeDeletionTarget::Clone);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VolumeDeletionTarget {
    Volume,
    Snapshot,
    Clone,
}

fn check_offline_volume_destroy_payload(target: VolumeDeletionTarget) {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use std::os::unix::fs::FileExt;
    use tidefs_dataset_catalog::{DatasetFlags, SyncGuarantee};
    use tidefs_local_object_store::constants::{RECORD_HEADER_LEN, RECORD_MAGIC_BYTES};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "destroy-damaged-volume-data");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let metadata = work.path().join("runtime");
    fs::create_dir(&metadata).unwrap();
    let members = std::slice::from_ref(&pool.member);
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::replicated(1);
    let latest = [0x53; 4096];
    let mut saved = [0; 4096];
    blake3::Hasher::new_derive_key("TideFS retained deletion fixture")
        .finalize_xof()
        .fill(&mut saved);
    {
        let mut runtime =
            PoolRuntime::open_block_devices(&metadata, members, &pool.name, policy, &options)
                .unwrap();
        runtime
            .create_volume(
                "vol",
                runtime.next_named_dataset_id().unwrap(),
                4 << 20,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        let mut volume = runtime.open_volume("vol").unwrap();
        let payload = if target == VolumeDeletionTarget::Clone {
            &latest
        } else {
            &saved
        };
        volume.write_blocks(&runtime, 0, payload).unwrap();
        volume.flush(&mut runtime).unwrap();
        drop(volume);
        match target {
            VolumeDeletionTarget::Volume => {}
            VolumeDeletionTarget::Snapshot => {
                runtime.create_volume_snapshot("vol@saved").unwrap();
                let mut volume = runtime.open_volume("vol").unwrap();
                volume.write_blocks(&runtime, 0, &latest).unwrap();
                volume.flush(&mut runtime).unwrap();
            }
            VolumeDeletionTarget::Clone => {
                runtime.create_volume_snapshot("vol@saved").unwrap();
                runtime.create_volume_clone("clone", "vol@saved").unwrap();
                let mut clone = runtime.open_volume("clone").unwrap();
                clone.write_blocks(&runtime, 0, &saved).unwrap();
                clone.flush(&mut runtime).unwrap();
            }
        }
    }

    let offset = {
        let image = fs::read(&pool.member).unwrap();
        let mut matches = image.windows(32).enumerate().filter_map(|(at, prefix)| {
            (prefix == &saved[..32] && image.get(at..at + saved.len()) == Some(saved.as_slice()))
                .then_some(at)
        });
        let at = matches.next().expect("selected volume payload");
        assert!(matches.next().is_none(), "duplicate volume payload");
        assert!(at >= RECORD_HEADER_LEN);
        assert_eq!(
            &image[at - RECORD_HEADER_LEN..at - RECORD_HEADER_LEN + 8],
            &RECORD_MAGIC_BYTES
        );
        at as u64
    };
    let (args, path): (&[&str], &str) = match target {
        VolumeDeletionTarget::Volume => (&["volume", "destroy"], "vol"),
        VolumeDeletionTarget::Snapshot => (&["snapshot", "destroy"], "vol@saved"),
        VolumeDeletionTarget::Clone => (&["snapshot", "clone", "delete"], "clone"),
    };
    let selector = format!("{}/{path}", pool.name);
    let destroy = || {
        ctl()
            .args(args)
            .args([&selector, "--devices"])
            .arg(&pool.member)
            .output()
            .unwrap()
    };
    let inspect = || {
        PoolRuntime::open_block_devices_read_only(&metadata, members, &pool.name, policy, &options)
            .unwrap()
    };
    let selected = || {
        let runtime = inspect();
        let id = if target == VolumeDeletionTarget::Snapshot {
            runtime.dataset_catalog().snapshot_lookup(path).unwrap()
        } else {
            runtime.dataset_catalog().lookup(path).unwrap()
        };
        *runtime.dataset_root(id).unwrap()
    };
    let original = selected();
    let origin = (target == VolumeDeletionTarget::Clone)
        .then(|| inspect().volume_snapshot_summary_at("vol@saved").unwrap());
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(&[saved[0] ^ 1], offset).unwrap();
    raw.sync_all().unwrap();
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&watch, &pool.member, WatchFlags::MODIFY).unwrap();
    let output = destroy();
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    let no_write = matches!(
        inotify::Reader::new(&watch, &mut buffer).next(),
        Err(rustix::io::Errno::WOULDBLOCK)
    );
    raw.write_all_at(&saved[..1], offset).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("referenced immutable object is missing"),
        "{output:?}"
    );
    assert!(
        no_write,
        "refused deletion wrote the Pool member: {output:?}"
    );
    assert_eq!(selected(), original);

    let output = String::from_utf8(success(destroy())).unwrap();
    assert!(output.contains("logically destroyed"), "{output}");
    let runtime = inspect();
    assert!(!runtime.dataset_catalog().contains(path));
    if target != VolumeDeletionTarget::Volume {
        let volume = runtime.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), latest);
    }
    if let Some(origin) = origin {
        assert_eq!(
            runtime.volume_snapshot_summary_at("vol@saved").unwrap(),
            origin
        );
    }
}

fn record_payload_offset(member: &Path, key: &[u8; 32], payload: &[u8]) -> u64 {
    use tidefs_local_object_store::constants::{RECORD_HEADER_LEN, RECORD_MAGIC_BYTES};

    let image = fs::read(member).unwrap();
    let mut offsets = image.windows(key.len()).enumerate().filter_map(|(start, candidate)| {
        if candidate != key || start < 56 {
            return None;
        }
        let header = start - 56;
        let at = header + RECORD_HEADER_LEN;
        (image[header..header + 8] == RECORD_MAGIC_BYTES
            && image.get(at..at + payload.len()) == Some(payload)).then_some(at as u64)
    });
    let at = offsets.next().expect("retained root record");
    assert!(offsets.next().is_none(), "duplicate retained root record");
    at
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn mirror_filesystem_snapshot_scrub_refuses_a_corrupt_snapshot_descriptor_copy() {
    check_redundant_filesystem_snapshot_scrub_object(
        tidefs_local_object_store::PoolRedundancyPolicy::replicated(2),
        RetainedScrubObject::SnapshotDescriptor,
    );
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn mirror_filesystem_snapshot_scrub_refuses_a_corrupt_captured_root_copy() {
    check_redundant_filesystem_snapshot_scrub_object(
        tidefs_local_object_store::PoolRedundancyPolicy::replicated(2),
        RetainedScrubObject::CapturedFilesystem,
    );
}

fn check_redundant_filesystem_snapshot_scrub(policy: tidefs_local_object_store::PoolRedundancyPolicy) {
    check_redundant_filesystem_snapshot_scrub_object(policy, RetainedScrubObject::Superblock);
}

fn check_redundant_filesystem_snapshot_scrub_object(
    policy: tidefs_local_object_store::PoolRedundancyPolicy,
    target: RetainedScrubObject,
) {
    use std::os::unix::fs::FileExt;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey, transaction_superblock_object_key};
    use tidefs_local_object_store::constants::{RECORD_HEADER_LEN, RECORD_MAGIC_BYTES};
    use tidefs_local_object_store::{DeviceIoClass, StoreOptions, pool::PoolRedundancyPolicy};
    use tidefs_pool_runtime::{ROOT_DATASET_ID, filesystem_object_key};

    let work = tempfile::tempdir().unwrap();
    let (pool_name, label_policy, width, damage_error) = match policy {
        PoolRedundancyPolicy::Erasure { data_shards: 2, parity_shards: 1 } =>
            ("erasure-filesystem-scrub", "erasure=2+1", 3, "erasure placement target"),
        PoolRedundancyPolicy::Replicated { copies: 2 } =>
            ("mirror-filesystem-scrub", "replicated=2", 2, "corrupt target copy"),
        PoolRedundancyPolicy::Replicated { copies: 3 } =>
            ("three-copy-filesystem-scrub", "replicated=3", 3, "replicated placement target"),
        _ => panic!("unsupported fixture policy: {policy:?}"),
    };
    let mut pool = Pool::new(work.path(), pool_name);
    let roster = [pool.member.clone(), work.path().join("member-1"), work.path().join("member-2")];
    let members = &roster[..width];
    for member in &members[1..] {
        File::create(member).unwrap().set_len(256 << 20).unwrap();
    }
    let created = json(pool.create().args(&members[1..]).args([
        "--redundancy", label_policy, "--no-mount",
    ]));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = &created["pool_guid"];

    let metadata = work.path().join("runtime");
    fs::create_dir(&metadata).unwrap();
    let open = |recovery| LocalFileSystem::open_with_block_devices_and_recovery_policy(
        &metadata, members, &pool.name, policy,
        StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]), recovery,
    ).unwrap();
    let saved = b"old content retained by the snapshot";
    let live = vec![0x61; saved.len()];
    let (transaction, object, receipt) = {
        let mut fs = open(RecoveryPolicy::default());
        fs.create_file("/payload", 0o644).unwrap();
        fs.write_file("/payload", 0, saved).unwrap();
        fs.sync_all().unwrap();
        let transaction = fs.create_snapshot("saved").unwrap().source_transaction_id;
        fs.write_file("/payload", 0, &live).unwrap();
        fs.sync_all().unwrap();
        let runtime = fs.pool_runtime();
        let (class, key) = match target {
            RetainedScrubObject::Superblock => (
                DeviceIoClass::Metadata,
                filesystem_object_key(ROOT_DATASET_ID, transaction_superblock_object_key(transaction)),
            ),
            RetainedScrubObject::SnapshotDescriptor => {
                let id = runtime.dataset_catalog().snapshot_lookup("root@saved").unwrap();
                (DeviceIoClass::Data, runtime.dataset_root(id).unwrap().object_key)
            }
            RetainedScrubObject::CapturedFilesystem => {
                let id = runtime.dataset_catalog().snapshot_lookup("root@saved").unwrap();
                (DeviceIoClass::Data, runtime.load_snapshot_root(id).unwrap().source_reference.object_key)
            }
        };
        let (bytes, receipt) = runtime.pool().get_with_current_receipt(class, key).unwrap().unwrap();
        fs.close_mounted().unwrap();
        (transaction, bytes, receipt)
    };
    assert_eq!(receipt.policy, policy);
    let (key, stored_payload, damage_members) = if matches!(policy, PoolRedundancyPolicy::Erasure { .. }) {
        let target = receipt.targets.iter().find(|target| target.shard_index == 0).unwrap();
        let mut shard = object[..object.len().min(receipt.shard_len as usize)].to_vec();
        shard.resize(receipt.shard_len as usize, 0);
        assert_eq!(blake3::hash(&shard).as_bytes(), &target.stored_digest);
        let mut key = blake3::Hasher::new_derive_key("TideFS pool placement receipt object key v1");
        key.update(b"shard");
        key.update(receipt.object_key.as_bytes());
        key.update(&target.shard_index.to_le_bytes());
        let mut key = *key.finalize().as_bytes();
        key[..8].copy_from_slice(b"TFSPSHRD");
        (key, shard, members)
    } else {
        (receipt.object_key.as_bytes32(), object, &members[width - 1..])
    };

    let selector = format!("{}@saved", pool.name);
    let scrub = || {
        let output = ctl().args(["snapshot", "scrub", &selector, "--json", "--devices"])
            .args(members).output().unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        assert_eq!(report["snapshot"], selector, "{report}");
        assert_eq!(&report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["state_source"], "offline-explicit-devices", "{report}");
        assert_eq!(report["repair_attempted"], false, "{report}");
        (output.status, report)
    };
    let digest = || members.iter().map(|member| {
        blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
    }).collect::<Vec<_>>();
    let pristine = digest();
    let (status, healthy) = scrub();
    assert!(status.success(), "{healthy}");
    assert_eq!(healthy["pass"], true);
    assert_eq!(healthy["source_transaction_id"], transaction);
    assert_eq!(healthy["scope"], "retained-filesystem-snapshot");
    assert_eq!(digest(), pristine);

    // Locate the receipt-named record, not another transaction with equal bytes.
    let mut located = None;
    for member in damage_members {
        let bytes = fs::read(member).unwrap();
        for (start, candidate) in bytes.windows(key.len()).enumerate() {
            if candidate != key || start < 56 {
                continue;
            }
            let header = start - 56;
            let at = header + RECORD_HEADER_LEN;
            if bytes[header..header + 8] == RECORD_MAGIC_BYTES
                && bytes.get(at..at + stored_payload.len()) == Some(stored_payload.as_slice())
            {
                assert!(located.replace((member, at as u64)).is_none(), "duplicate record");
            }
        }
    }
    let (member, at) = located.expect("exact retained metadata target");
    let raw = File::options().write(true).open(member).unwrap();
    raw.write_all_at(&[stored_payload[0] ^ 1], at).unwrap();
    raw.sync_all().unwrap();
    let damaged = digest();
    assert_eq!(pristine.iter().zip(&damaged).filter(|(before, after)| before != after).count(), 1);

    let mut fs = open(RecoveryPolicy::ReadOnly);
    assert_eq!(fs.extract_snapshot_file_from_open_pool("saved", "/payload").unwrap(), saved);
    drop(fs);
    success(ctl().args(["snapshot", "get", &selector, "snapshot.source_type", "--devices"])
        .args(members).output().unwrap());
    let (status, failed) = scrub();
    assert_eq!(status.code(), Some(1), "{failed}");
    assert_eq!(failed["pass"], false, "{failed}");
    assert_eq!(failed["scope"], "retained-filesystem-snapshot");
    assert!(failed.get("source_transaction_id").is_none(), "{failed}");
    assert!(failed["scan_error"].as_str().is_some_and(|error| error.contains(damage_error)), "{failed}");
    assert_eq!(digest(), damaged);

    let peers: Vec<_> = members[1..].iter().map(PathBuf::as_path).collect();
    pool.mount_again_on(&["--read-only"], &peers);
    assert_eq!(fs::read(pool.mount.join("payload")).unwrap(), live);
    let output = ctl().args(["snapshot", "scrub", &selector, "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["state_source"], "live-owner", "{report}");
    assert_eq!(report["pass"], false, "{report}");
    assert_eq!(report["repair_attempted"], false, "{report}");
    assert!(report["scan_error"].as_str().is_some_and(|error| error.contains(damage_error)), "{report}");
    pool.export();
    assert_eq!(digest(), damaged);

    raw.write_all_at(&stored_payload[..1], at).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(digest(), pristine);
    let (status, restored) = scrub();
    assert!(status.success(), "{restored}");
    assert_eq!(restored, healthy);
    assert_eq!(digest(), pristine);
}

#[test]
#[ignore = "requires strace and writable TideFS runtime directories"]
fn offline_volume_destroy_refuses_retained_snapshots_before_member_writes() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "volume-destroy-snapshot");
    let peer = work.path().join("member-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [&pool.member, &peer];
    assert_eq!(json(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"]))["state"], "EXPORTED");
    let volume = format!("{}/volume", pool.name);
    let snapshot = format!("{volume}@retained");
    success(ctl().args(["volume", "create", &volume, "--size", "1MiB", "--devices"])
        .args(members).output().unwrap());
    success(ctl().args(["snapshot", "create", &snapshot, "--devices"])
        .args(members).output().unwrap());

    let digest = || members.map(|path| {
        blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize()
    });
    let trace = work.path().join("member-writes");
    let destroy = |force| {
        let mut command = Command::new("strace");
        command.args(["-f", "-qq", "-e", "trace=write,writev,pwrite64,pwritev,pwritev2"]);
        for path in members {
            command.arg("-P").arg(path);
        }
        command.arg("-o").arg(&trace).arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["volume", "destroy", &volume, "--json"]);
        if force {
            command.arg("--force");
        }
        command.arg("--devices").args(members);
        let output = command.output().unwrap();
        (output, fs::read_to_string(&trace).unwrap())
    };
    let before = digest();
    for force in [false, true] {
        let (output, writes) = destroy(force);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report["error"].as_str().unwrap().contains("volume has snapshots"), "{report}");
        assert!(writes.is_empty(), "refused destroy wrote a member: {writes}");
        assert_eq!(digest(), before);
    }

    success(ctl().args(["snapshot", "destroy", &snapshot, "--devices"])
        .args(members).output().unwrap());
    let (output, writes) = destroy(false);
    let report: Value = serde_json::from_slice(&success(output)).unwrap();
    assert_eq!(report["destroyed_entries"], 1, "{report}");
    assert!(!writes.is_empty(), "the tracer must see successful member writes");
    let status = json(ctl().args(["pool", "status", &pool.name, "--devices"]).args(members));
    assert_eq!(status["state"], "EXPORTED", "{status}");
    let catalog = json(ctl().args(["dataset", "list", "--pool", &pool.name, "--devices"]).args(members));
    assert!(!catalog["items"].as_array().unwrap().iter().any(|row| row["name"] == volume), "{catalog}");
}

#[test]
fn offline_pool_properties_read_a_block_only_catalog() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "block-only-properties");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let volume = format!("{}/volume", pool.name);
    success(ctl().args(["volume", "create", &volume, "--size", "1MiB", "--devices"])
        .arg(&pool.member).output().unwrap());
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let get = |property| {
        let mut command = ctl();
        command.args(["pool", "get", &pool.name, property, "--devices"])
            .arg(&pool.member).env_remove(KEY);
        command
    };
    let before = digest();
    assert_eq!(json(&mut get("members.present"))["value"], 1);
    assert!(json(&mut get("state.generation"))["value"].as_u64().unwrap() > 0);
    let rows = success(ctl().args(["pool", "list-props", &pool.name, "--devices"])
        .arg(&pool.member).env_remove(KEY).output().unwrap());
    assert!(String::from_utf8_lossy(&rows).contains("members.present"));
    assert_eq!(digest(), before);

    let set = |assignment| {
        let mut command = ctl();
        command
            .args(["pool", "set", &pool.name, assignment, "--devices"])
            .arg(&pool.member);
        command
    };
    let catalog = || {
        json(ctl()
            .args(["dataset", "list", "--pool", &pool.name, "--devices"])
            .arg(&pool.member))
    };
    let original_catalog = catalog();
    let modified = pool.member.metadata().unwrap().modified().unwrap();
    let refused = set("perf.write-workers=-").env_remove(KEY).output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(digest(), before, "missing key changed a member");
    success(set("perf.write-workers=-").output().unwrap());
    assert_eq!(digest(), before, "clearing a missing override wrote the member");
    assert_eq!(pool.member.metadata().unwrap().modified().unwrap(), modified);
    assert_eq!(catalog(), original_catalog, "no-op changed the catalog");
    assert_eq!(json(&mut get("perf.write-workers"))["source"], "default");

    // A real change still bootstraps the filesystem and needs the proper key.
    success(set("perf.write-workers=2").output().unwrap());
    let configured = json(get("perf.write-workers").env(KEY, "42".repeat(32)));
    assert_eq!(configured["value"], 2, "{configured}");
    assert_eq!(configured["source"], "local", "{configured}");
    let rows = catalog();
    let rows = rows["items"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["name"] == volume), "{rows:?}");
    assert!(rows.iter().any(|row| row["type"] == "filesystem"), "{rows:?}");
    let before = digest();
    let missing_key = get("members.present").output().unwrap();
    assert_eq!(missing_key.status.code(), Some(1), "{missing_key:?}");
    assert!(missing_key.stdout.is_empty(), "{missing_key:?}");
    let wrong_key = get("members.present").env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
    assert_eq!(json(get("members.present").env(KEY, "42".repeat(32)))["value"], 1);
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires Linux procfs and writable TideFS runtime directories"]
fn offline_read_only_pool_preserves_a_dead_owners_record() {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "readonly-custody");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap();
    let volume = format!("{}/vol", pool.name);
    let snapshot = format!("{volume}@saved");
    for args in [
        vec!["filesystem", "create", &pool.name],
        vec!["volume", "create", &volume, "--size", "8MiB"],
        vec!["snapshot", "create", &snapshot],
    ] {
        success(
            ctl()
                .args(args)
                .arg("--devices")
                .arg(&pool.member)
                .output()
                .unwrap(),
        );
    }
    let request = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&pool.member);
        command
    };
    let pool_get = ["pool", "get", &pool.name, "members.present"];
    let fs_get = ["filesystem", "get", &pool.name, "access.readonly"];
    let list = ["snapshot", "list", &pool.name];
    #[cfg(feature = "replication-io")]
    let stream = work.path().join("source.vfs");
    #[cfg(feature = "replication-io")]
    let send = || {
        let mut command = request(&["snapshot", "send", &pool.name]);
        command.arg("--output").arg(&stream);
        command
    };
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    let claim = Path::new("/run/tidefs/import").join(uuid.replace('-', ""));
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    // Same observation scope, with a PID above Linux's pid_max.
    let record = format!(
        "{} 1 {} {} {}\n",
        i32::MAX,
        boot.trim(),
        fs::metadata("/proc/self/ns/pid").unwrap().ino(),
        fs::metadata("/proc/self/ns/time").unwrap().ino()
    );
    let mut file = File::create_new(&claim).unwrap();
    file.write_all(record.as_bytes()).unwrap();
    let inode = file.metadata().unwrap().ino();
    drop(file);

    let refused = [pool_get.as_slice(), fs_get.as_slice(), list.as_slice()]
        .map(|args| request(args).arg("--json").output().unwrap());
    #[cfg(feature = "replication-io")]
    let refused_send = send().output().unwrap();
    let retained = fs::read_to_string(&claim).ok();
    let retained_inode = fs::metadata(&claim).ok().map(|metadata| metadata.ino());
    if retained_inode == Some(inode) {
        fs::remove_file(&claim).unwrap();
    }
    assert_eq!(
        retained.as_deref(),
        Some(record.as_str()),
        "{:?}",
        refused[0]
    );
    assert_eq!(retained_inode, Some(inode));
    assert_eq!(digest(), before);

    let reason = "retains a dead import owner's record";
    for output in refused {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(
            report.get("value").is_none() && report.get("snapshots").is_none(),
            "{report}"
        );
        assert!(
            report["error"].as_str().unwrap().contains(reason),
            "{report}"
        );
    }
    #[cfg(feature = "replication-io")]
    {
        assert_eq!(refused_send.status.code(), Some(1), "{refused_send:?}");
        assert!(
            String::from_utf8_lossy(&refused_send.stderr).contains(reason),
            "{refused_send:?}"
        );
        assert!(!stream.exists());
    }

    assert_eq!(json(&mut request(&pool_get))["value"], 1);
    assert_eq!(json(&mut request(&fs_get))["value"], false);
    let listed = json(&mut request(&list));
    assert_eq!(
        listed["volume_snapshots"].as_array().unwrap().len(),
        1,
        "{listed}"
    );
    assert_eq!(
        listed["volume_snapshots"][0]["path"], "vol@saved",
        "{listed}"
    );
    #[cfg(feature = "replication-io")]
    {
        success(send().output().unwrap());
        assert!(fs::metadata(&stream).unwrap().len() > 0);
    }
    assert!(!claim.exists());
    assert_eq!(digest(), before);
}

#[test]
fn offline_pool_property_reads_honor_the_import_claim() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "property-read-claim");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    success(ctl()
        .args(["pool", "set", &pool.name, "perf.write-workers=2", "--devices"])
        .arg(&pool.member)
        .output()
        .unwrap());
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let before = digest();
    let get = || {
        let mut command = ctl();
        command.args(["pool", "get", &pool.name, "perf.write-workers", "--devices"])
            .arg(&pool.member);
        command
    };
    let list = || {
        let mut command = ctl();
        command.args(["pool", "list-props", &pool.name, "--devices"]).arg(&pool.member);
        command
    };
    assert_eq!(json(&mut get())["value"], 2);
    let rows = String::from_utf8(success(list().output().unwrap())).unwrap();
    assert!(rows.contains("perf.write-workers"), "{rows}");
    let rejected_key = get().env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(rejected_key.status.code(), Some(1), "{rejected_key:?}");
    assert!(rejected_key.stdout.is_empty(), "{rejected_key:?}");
    assert_eq!(digest(), before);

    tidefs_pool_import::with_exported_pool_inspection(
        members,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |_| {
            for output in [get().output().unwrap(), list().output().unwrap()] {
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(output.stdout.is_empty(), "{output:?}");
            }
        },
    ).unwrap();
    assert_eq!(digest(), before);
    assert_eq!(json(&mut get())["value"], 2);
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn offline_pool_export_refuses_an_unused_device_before_label_writes() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "exact-export");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let digest = || [&pool.member, &blank].map(|path| {
        blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize()
    });
    let before = digest();
    let trace = work.path().join("export.trace");
    let run = |force, unused| {
        let mut cmd = Command::new("strace");
        cmd.args(["-f", "-yy", "-e", "trace=write,writev,pwrite64,pwritev,pwritev2", "-o"])
            .arg(&trace).arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", "export", &pool.name, "--json"]);
        if force {
            cmd.arg("--force");
        }
        cmd.arg("--devices").arg(&pool.member);
        if unused {
            cmd.arg(&blank);
        }
        let output = cmd.output().unwrap();
        assert!(!claim.exists(), "{output:?}");
        let writes_member = fs::read_to_string(&trace).unwrap().lines().any(|row| {
            row.contains(&format!("<{}>", pool.member.display()))
                || row.contains(&format!("<{}>", blank.display()))
        });
        (output, writes_member)
    };
    for force in [true, false] {
        let (output, writes_member) = run(force, true);
        assert_eq!(output.status.code(), Some(1), "unused path; force={force}; label write={writes_member}: {output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["operation"], "export", "{report}");
        assert!(report.get("state").is_none(), "{report}");
        assert!(report.get("attempted_pool_uuid").is_none(), "{report}");
        assert!(report["error"].as_str().unwrap().contains("every supplied device must be a selected Pool member"), "{report}");
        assert!(!writes_member);
        assert_eq!(digest(), before);
    }
    let (output, rewrote_labels) = run(true, false);
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&success(output)).unwrap();
    assert_eq!(report["pool_uuid"], created["pool_guid"].as_str().unwrap().replace('-', ""));
    assert_eq!(report["state"], "Exported", "{report}");
    assert_eq!(report["state_source"], "offline-explicit-devices", "{report}");
    assert_eq!(report["force_requested"], true, "{report}");
    assert!(report.get("shutdown_completed").is_none(), "{report}");
    assert!(rewrote_labels);
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_commands_refuse_unused_supplied_devices() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-snapshot-roster");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let blank_digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&blank).unwrap())
            .unwrap()
            .finalize()
    };
    let before = blank_digest();
    let status = || json(ctl().args(["pool", "status", &pool.name]));
    let owner = status();
    let claim = Path::new("/run/tidefs/import")
        .join(owner["pool_uuid"].as_str().unwrap().replace('-', ""));
    let held = fs::read(&claim).unwrap();
    let payload = pool.mount.join("payload");
    let data = b"synced file survives refused snapshot routing";
    fs::write(&payload, data).unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    success(ctl().args(["snapshot", "create", &format!("{}@retained", pool.name)])
        .output().unwrap());

    let command = |op, target, paths: &[&Path]| {
        let mut command = ctl();
        command.args(["snapshot", op, &pool.name]);
        if let Some(target) = target {
            command.arg(target);
        }
        if !paths.is_empty() {
            command.arg("--devices").args(paths);
        }
        command.output().unwrap()
    };
    let table = |output| String::from_utf8(success(output)).unwrap();
    let exact = [pool.member.as_path()];
    let inventory = table(command("list", None, &exact));
    assert!(inventory.contains("snapshot 'retained'"), "{inventory}");
    let holds = |paths: &[&Path]| table(command("holds", Some("retained"), paths));
    assert_eq!(holds(&[]), "snapshot hold 'retained' kind=snapshot holds=0\n");
    for paths in [[pool.member.as_path(), blank.as_path()], [&blank, &pool.member]] {
        for (op, target) in [("list", None), ("hold", Some("retained"))] {
            let refused = command(op, target, &paths);
            assert_eq!(refused.status.code(), Some(1), "{op}: {refused:?}");
            assert!(refused.stdout.is_empty(), "{op}: {refused:?}");
            assert!(String::from_utf8_lossy(&refused.stderr)
                .contains("every supplied device must be a selected Pool member"), "{op}: {refused:?}");
        }
    }
    assert_eq!(holds(&[]), "snapshot hold 'retained' kind=snapshot holds=0\n");
    success(command("hold", Some("retained"), &exact));
    assert_eq!(holds(&exact), "snapshot hold 'retained' kind=snapshot holds=1\n");
    assert_eq!(status()["pid"], owner["pid"]);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(fs::read(&payload).unwrap(), data);
    assert_eq!(blank_digest(), before);
    pool.export();
    assert_eq!(holds(&exact), "snapshot hold 'retained' kind=snapshot holds=1\n");
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_pool_export_refuses_unused_paths_without_stopping_the_owner() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-exact-export");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let blank_digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&blank).unwrap()).unwrap().finalize()
    };
    let before = blank_digest();
    let status = || json(ctl().args(["pool", "status", &pool.name]));
    let owner = status();
    let claim = Path::new("/run/tidefs/import")
        .join(owner["pool_uuid"].as_str().unwrap().replace('-', ""));
    let held = fs::read(&claim).unwrap();
    let payload = pool.mount.join("payload");
    let data = b"synced file survives rejected explicit export";
    fs::write(&payload, data).unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    for (force, paths) in [(true, [&blank, &pool.member]), (false, [&pool.member, &blank])] {
        let mut cmd = ctl();
        cmd.args(["pool", "export", &pool.name]);
        if force {
            cmd.arg("--force");
        }
        let output = cmd.arg("--devices").args(paths).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("every supplied device must be a selected Pool member"), "{output:?}");
        let current = status();
        assert_eq!(current["pid"], owner["pid"]);
        assert_eq!(current["mountpoint"], owner["mountpoint"]);
        assert_eq!(fs::read(&claim).unwrap(), held);
        assert_eq!(fs::read(&payload).unwrap(), data);
        assert_eq!(blank_digest(), before);
    }
    success(ctl().args(["pool", "export", &pool.name, "--devices"])
        .arg(&pool.member).output().unwrap());
    assert!(!payload.exists());
    assert!(!claim.exists());
    json(ctl().args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
        .arg("--mountpoint").arg(&pool.mount));
    assert_eq!(fs::read(&payload).unwrap(), data);
    pool.export();
}

#[test]
#[ignore = "requires an isolated Linux guest with writable TideFS runtime directories"]
fn offline_pool_status_refuses_fifo_substituted_after_discovery() {
    use rustix::fs::{flock, FlockOperation};
    use std::os::unix::fs::symlink;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "fifo-after-scan");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let path = work.path().join("member-link");
    let fifo = work.path().join("replacement");
    symlink(&pool.member, &path).unwrap();
    success(Command::new("mkfifo").arg(&fifo).output().unwrap());

    let requests = || {
        let mut cmd = ctl();
        cmd.args(["pool", "status", &pool.name, "--devices"]).arg(&path);
        cmd
    };
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    assert_eq!(json(&mut requests())["health"], "ONLINE");
    let before = digest();
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(uuid);
    let gate = File::open(lock_dir).unwrap();
    flock(&gate, FlockOperation::LockExclusive).unwrap();
    let mut child = requests().arg("--json").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let fds = format!("/proc/{}/fd", child.id());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fs::read_dir(&fds).is_ok_and(|fds| fds.flatten().any(|fd| {
            fs::read_link(fd.path()).is_ok_and(|target| target == lock_dir)
        })) {
            break;
        }
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            panic!("pool status did not reach import admission: {:?}", child.wait_with_output().unwrap());
        }
        thread::sleep(Duration::from_millis(5));
    }
    // Discovery is complete. A subsequent lookup now finds a FIFO with no writer.
    let substitution = fs::rename(&fifo, &path);
    drop(gate);
    if let Err(error) = substitution {
        let _ = child.kill();
        let _ = child.wait();
        panic!("replace member link: {error}");
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut blocked = None;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            blocked = Some(claim.exists());
            child.kill().unwrap();
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let result = child.wait_with_output().unwrap();
    let claim_released = !claim.exists();

    fs::remove_file(&path).unwrap();
    symlink(&pool.member, &path).unwrap();
    assert_eq!(json(&mut requests())["health"], "ONLINE");
    assert_eq!(digest(), before);
    assert!(blocked.is_none(), "FIFO reopen blocked (claim held: {blocked:?}): {result:?}");
    assert!(claim_released);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("health").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains("not a block device or regular file"), "{report}");
}

#[test]
fn offline_snapshot_holds_requires_the_exported_roster_claim() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "offline-holds");
    let peer = work.path().join("holds-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [&pool.member, &peer];
    let created =
        json(
            pool.create()
                .arg(&peer)
                .args(["--redundancy", "replicated=2", "--no-mount"]),
        );
    assert_eq!(created["state"], "EXPORTED");
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("hold-state"),
        &[pool.member.clone(), peer.clone()],
        &pool.name,
        PoolRedundancyPolicy::Replicated { copies: 2 },
        StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]),
        RecoveryPolicy::default(),
    )
    .unwrap();
    fs.create_snapshot("retained").unwrap();
    fs.hold_snapshot("retained").unwrap();
    fs.close_mounted().unwrap();

    let digest = || {
        members.map(|path| {
            blake3::Hasher::new()
                .update_reader(File::open(path).unwrap())
                .unwrap()
                .finalize()
        })
    };
    let before = digest();
    let holds = |name| {
        let mut command = ctl();
        command.args(["snapshot", "holds", &pool.name]);
        if let Some(name) = name {
            command.arg(name);
        }
        command.arg("--devices").args(members);
        command
    };
    let expected = b"snapshot hold 'retained' kind=snapshot holds=1\n";
    assert_eq!(success(holds(None).output().unwrap()), expected);
    assert_eq!(success(holds(Some("retained")).output().unwrap()), expected);

    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let guid = std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
    let locks = Path::new("/run/tidefs/import");
    let claim = locks.join(uuid);
    tidefs_pool_import::with_exported_pool_inspection(
        &[pool.member.clone(), peer.clone()],
        locks,
        guid,
        |_| {
            let before = fs::read(&claim).unwrap();
            let refused = holds(None).output().unwrap();
            assert_eq!(
                refused.status.code(),
                Some(1),
                "hold inventory ignored the import claim: {refused:?}"
            );
            assert!(refused.stdout.is_empty(), "{refused:?}");
            assert!(
                String::from_utf8_lossy(&refused.stderr)
                    .contains("no reachable live owner interface"),
                "{refused:?}"
            );
            assert_eq!(fs::read(&claim).unwrap(), before);
        },
    )
    .unwrap();
    let absent = holds(Some("missing")).output().unwrap();
    assert_eq!(absent.status.code(), Some(1), "{absent:?}");
    assert!(absent.stdout.is_empty(), "{absent:?}");
    assert!(
        String::from_utf8_lossy(&absent.stderr).contains("failed to inspect 'missing'"),
        "{absent:?}"
    );
    assert!(!claim.exists());
    let wrong_key = holds(None).env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
    assert!(
        String::from_utf8_lossy(&wrong_key.stderr).contains("root authentication"),
        "{wrong_key:?}"
    );
    assert!(!claim.exists());
    assert_eq!(success(holds(None).output().unwrap()), expected);
    assert_eq!(digest(), before);
}

#[test]
fn offline_snapshot_hold_and_release_require_exclusive_admission() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "hold-writer");
    let peer = work.path().join("hold-writer-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.clone(), peer];
    let created =
        json(
            pool.create()
                .arg(&members[1])
                .args(["--redundancy", "replicated=2", "--no-mount"]),
        );
    assert_eq!(created["state"], "EXPORTED");
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("initial-filesystem"),
        &members,
        &pool.name,
        PoolRedundancyPolicy::Replicated { copies: 2 },
        StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]),
        RecoveryPolicy::default(),
    )
    .unwrap();
    fs.create_snapshot("retained").unwrap();
    fs.hold_snapshot("retained").unwrap();
    fs.create_bookmark("anchor", "retained").unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    let command_for = |operation, target| {
        let mut cmd = ctl();
        cmd.args(["snapshot", operation, &pool.name, target, "--devices"])
            .args(&members);
        cmd
    };
    let command = |operation| command_for(operation, "retained");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let guid = std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
    let locks = Path::new("/run/tidefs/import");
    let claim = locks.join(uuid);
    let digest = || {
        members.each_ref().map(|member| {
            blake3::Hasher::new()
                .update_reader(File::open(member).unwrap())
                .unwrap()
                .finalize()
        })
    };
    let modified = || {
        members.each_ref().map(|member| fs::metadata(member).unwrap().modified().unwrap())
    };
    let refuse = |operation, target, reason| {
        let before = modified();
        let output = command_for(operation, target).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        // A writable import can restore the same label bytes on export.
        assert_eq!(modified(), before, "{operation} {target} wrote a member");
        assert!(!claim.exists());
    };
    let before = digest();
    for operation in ["hold", "release"] {
        refuse(operation, "missing", "snapshot not found");
        refuse(operation, "anchor", "cannot hold a bookmark");
    }
    assert_eq!(digest(), before);
    // Collect the old command outcomes for both mutations before asserting.
    let refused = tidefs_pool_import::with_exported_pool_inspection(&members, locks, guid, |_| {
        let record = fs::read(&claim).unwrap();
        let outputs = ["hold", "release"].map(|op| command(op).output().unwrap());
        assert_eq!(fs::read(&claim).unwrap(), record);
        outputs
    })
    .unwrap();
    assert!(
        refused.iter().all(|out| out.status.code() == Some(1)),
        "hold mutation bypassed the Pool claim: {refused:?}"
    );
    for output in refused {
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no reachable live owner interface"),
            "{output:?}"
        );
    }
    assert_eq!(digest(), before);
    assert!(!claim.exists());

    let wrong_key = command("hold").env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
    assert!(
        String::from_utf8_lossy(&wrong_key.stderr).contains("root authentication"),
        "{wrong_key:?}"
    );
    assert_eq!(digest(), before);
    assert!(!claim.exists());

    let check = |count, operation, reply| {
        let expected = format!("snapshot hold 'retained' kind=snapshot holds={count}");
        assert_eq!(
            success(command(operation).output().unwrap()),
            format!("{expected} {reply}\n").as_bytes()
        );
        assert!(!claim.exists());
        assert_eq!(
            success(command("holds").output().unwrap()),
            format!("{expected}\n").as_bytes()
        );
        assert!(!claim.exists());
    };
    check(2, "hold", "held");
    check(1, "release", "released");
    check(0, "release", "released");
    let target = format!("{}/root@retained", pool.name);
    let delivery = [("hold", 1), ("release", 0)].map(|(operation, count)| {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = command(operation).stdout(Stdio::from(full)).output().unwrap();
        // Reopen the exported Pool. The mutation must not be retried just
        // because the CLI could not deliver its receipt.
        assert!(!claim.exists());
        let expected = format!("snapshot hold 'retained' kind=snapshot holds={count}\n");
        assert_eq!(success(command("holds").output().unwrap()), expected.as_bytes());
        (operation, count, output)
    });
    for (operation, count, output) in &delivery {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{operation}: {delivery:?}");
        assert!(stderr.contains(&format!("hold count committed for '{target}' (holds={count})")), "{stderr}");
        assert!(stderr.contains("failed to write receipt to stdout:"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
    }
    let unheld = digest();
    refuse("release", "retained", "no active holds to release");
    assert_eq!(digest(), unheld);
    assert_eq!(
        json(
            ctl()
                .args(["pool", "status", &pool.name, "--devices"])
                .args(&members)
        )["state"],
        "EXPORTED"
    );
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_filesystem_property_reads_honor_the_import_claim() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "fs-property-claim");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let child = format!("{}/child", pool.name);
    json(ctl().args(["filesystem", "create", &child, "--no-mount"]));
    let property = "access.readonly";
    let get = || {
        let mut command = ctl();
        command
            .args(["filesystem", "get", &child, property, "--devices"])
            .arg(&pool.member);
        command
    };
    let list = || {
        let mut command = ctl();
        command
            .args(["filesystem", "list-props", &child, "--devices"])
            .arg(&pool.member);
        command
    };
    let bad_key = "43".repeat(32);
    assert_eq!(json(get().env(KEY, &bad_key))["value"], false);
    let live_rows = String::from_utf8(success(list().env(KEY, &bad_key).output().unwrap())).unwrap();
    assert!(live_rows.contains(property), "{live_rows}");
    pool.export();

    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    assert_eq!(json(&mut get())["value"], false);
    let offline_rows = String::from_utf8(success(list().output().unwrap())).unwrap();
    assert!(offline_rows.contains(property), "{offline_rows}");
    assert_eq!(get().env(KEY, &bad_key).output().unwrap().status.code(), Some(1));

    tidefs_pool_import::with_exported_pool_inspection(
        members,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |_| {
            for output in [get().output().unwrap(), list().output().unwrap()] {
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(output.stdout.is_empty(), "{output:?}");
            }
        },
    )
    .unwrap();
    assert_eq!(json(&mut get())["value"], false);
    assert_eq!(digest(), before);
}

#[test]
fn offline_filesystem_feature_listing_requires_the_exported_roster_claim() {
    use std::time::{Duration, UNIX_EPOCH};
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_types_dataset_feature_flags_core::{FeatureClass, FeatureName};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "feature-list");
    let peer = work.path().join("feature-list-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.clone(), peer];
    let created =
        json(
            pool.create()
                .arg(&members[1])
                .args(["--redundancy", "replicated=2", "--no-mount"]),
        );
    assert_eq!(created["state"], "EXPORTED");
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("feature-filesystem"),
        &members,
        &pool.name,
        PoolRedundancyPolicy::Replicated { copies: 2 },
        StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]),
        RecoveryPolicy::default(),
    )
    .unwrap();
    fs.create_snapshot("committed").unwrap();
    fs.feature_flags_mut()
        .unwrap()
        .enable_feature(
            FeatureName::from_str("org.tidefs:posix_acl").unwrap(),
            FeatureClass::Compat,
        )
        .unwrap();
    fs.persist_feature_flags().unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    for member in &members {
        File::options()
            .write(true)
            .open(member)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(86_400))
            .unwrap();
    }
    let state = || {
        members.each_ref().map(|member| {
            let file = File::open(member).unwrap();
            let modified = file.metadata().unwrap().modified().unwrap();
            let digest = blake3::Hasher::new()
                .update_reader(file)
                .unwrap()
                .finalize();
            (digest, modified)
        })
    };
    let before = state();
    let list = || {
        let mut command = ctl();
        command
            .args([
                "filesystem",
                "set-strategy",
                &pool.name,
                "--list",
                "--devices",
            ])
            .args(&members);
        command
    };
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let guid = std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
    let locks = Path::new("/run/tidefs/import");
    let claim = locks.join(uuid);
    let refused = tidefs_pool_import::with_exported_pool_inspection(&members, locks, guid, |_| {
        let record = fs::read(&claim).unwrap();
        let output = list().output().unwrap();
        assert_eq!(fs::read(&claim).unwrap(), record);
        output
    })
    .unwrap();
    assert_eq!(
        refused.status.code(),
        Some(1),
        "feature listing bypassed the Pool claim: {refused:?}"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(
        stderr.contains("no reachable live owner interface")
            || stderr.contains("refusing to fall back to direct device access"),
        "{refused:?}"
    );
    assert_eq!(state(), before);
    assert!(!claim.exists());

    let wrong_key = list().env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
    assert!(
        String::from_utf8_lossy(&wrong_key.stderr).contains("root authentication"),
        "{wrong_key:?}"
    );
    assert_eq!(state(), before);
    assert!(!claim.exists());

    let output = String::from_utf8(success(list().output().unwrap())).unwrap();
    assert!(
        output.starts_with("filesystem 'root' feature flags:\n"),
        "{output}"
    );
    assert!(
        output
            .lines()
            .any(|line| line == "  compat  org.tidefs:posix_acl  (1)"),
        "{output}"
    );
    assert_eq!(state(), before);
    assert!(!claim.exists());
}

#[test]
fn offline_pool_rotate_key_neither_creates_nor_rewraps_a_host_keystore() {
    use std::time::{Duration, UNIX_EPOCH};
    use tidefs_encryption::key_hierarchy::{DatasetDEK, PoolWrappingKey};
    use tidefs_encryption::key_manager::{KeyManager, KeyStore};
    use tidefs_local_object_store::StoreOptions;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "rotate-key");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let empty = work.path().join("empty");
    let seeded = work.path().join("seeded");
    fs::create_dir(&empty).unwrap();
    let host_store = seeded.join("tidefs-offline-pools").join(uuid);
    fs::create_dir_all(&host_store).unwrap();

    let old_passphrase = "rotation-fixture-old";
    let new_passphrase = "rotation-fixture-new";
    let old_salt = [0x6d; 16];
    let old_salt_hex = "6d".repeat(16);
    let before_key = {
        // Model the leftover host object created by the removed seal backend.
        let wrapping = PoolWrappingKey::derive(old_passphrase, &old_salt).unwrap();
        let sealed = KeyManager::seal_dek(&DatasetDEK::generate(), &wrapping, "root", 1).unwrap();
        let mut store =
            KeyStore::open_with_options(&host_store, StoreOptions::default(), old_salt).unwrap();
        store.store_sealed_dek(&sealed).unwrap();
        sealed
    };
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(86_400))
        .unwrap();
    let member_state = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new()
            .update_reader(file)
            .unwrap()
            .finalize();
        (digest, modified)
    };
    let before_member = member_state();
    let run = |tmp: &Path| {
        ctl()
            .env("TMPDIR", tmp)
            .args([
                "pool",
                "rotate-key",
                &pool.name,
                "--old-passphrase",
                old_passphrase,
                "--old-salt",
                &old_salt_hex,
                "--new-passphrase",
                new_passphrase,
                "--devices",
            ])
            .arg(&pool.member)
            .output()
            .unwrap()
    };
    let refused = [run(&seeded), run(&empty)];
    let after_key = KeyStore::open_with_options(&host_store, StoreOptions::default(), old_salt)
        .unwrap()
        .load_sealed_dek("root")
        .unwrap()
        .unwrap();
    let unchanged_host = before_key == after_key;
    let statuses = refused.each_ref().map(|output| output.status.code());
    let reported_rotation =
        String::from_utf8_lossy(&refused[0].stdout).contains("key rotation complete");
    assert_eq!(statuses, [Some(1); 2], "offline rotation did not refuse: statuses={statuses:?}, reported_rotation={reported_rotation}, unchanged_host={unchanged_host}, unchanged_member={}", member_state() == before_member);
    for output in refused {
        assert!(
            output.stdout.is_empty(),
            "offline rotation emitted an acknowledgement"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("offline key rotation is unavailable")
        );
    }
    assert!(
        unchanged_host,
        "offline rotation changed detached key bytes"
    );
    assert!(!empty.join("tidefs-offline-pools").exists());
    assert_eq!(member_state(), before_member);
}

#[test]
fn offline_dataset_seal_key_refuses_before_creating_a_host_keystore() {
    use std::time::{Duration, UNIX_EPOCH};
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "seal-key");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let members = std::slice::from_ref(&pool.member);
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("root-filesystem"),
        members,
        &pool.name,
        PoolRedundancyPolicy::Replicated { copies: 1 },
        StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]),
        RecoveryPolicy::default(),
    )
    .unwrap();
    fs.create_snapshot("committed").unwrap();
    fs.close_mounted().unwrap();
    drop(fs);
    let volume_name = format!("{}/vol", pool.name);
    success(
        ctl()
            .args([
                "volume",
                "create",
                &volume_name,
                "--size",
                "1MiB",
                "--devices",
            ])
            .arg(&pool.member)
            .output()
            .unwrap(),
    );

    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(86_400))
        .unwrap();
    let state = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new()
            .update_reader(file)
            .unwrap()
            .finalize();
        (digest, modified)
    };
    let before = state();
    let tmp = work.path().join("scratch");
    fs::create_dir(&tmp).unwrap();
    let outputs = [
        ("filesystem", pool.name.as_str()),
        ("volume", volume_name.as_str()),
    ]
    .map(|(kind, name)| {
        ctl()
            .env("TMPDIR", &tmp)
            .args([
                kind,
                "seal-key",
                name,
                "--passphrase",
                "disposable-fixture-only",
                "--devices",
            ])
            .arg(&pool.member)
            .output()
            .unwrap()
    });
    let host_keystore_created = tmp.join("tidefs-offline-pools").exists();
    let statuses = outputs.each_ref().map(|output| output.status.code());
    let reported_success = outputs
        .each_ref()
        .map(|output| String::from_utf8_lossy(&output.stdout).contains("encryption key sealed"));
    assert_eq!(statuses, [Some(1); 2], "offline sealing did not refuse: statuses={statuses:?}, reported_success={reported_success:?}, host_keystore_created={host_keystore_created}, unchanged_member={}", state() == before);
    for output in outputs {
        assert!(
            output.stdout.is_empty(),
            "offline sealing emitted an acknowledgement"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("offline key sealing is unavailable")
        );
    }
    assert!(!host_keystore_created);
    assert_eq!(state(), before);
}

#[test]
fn offline_snapshot_bookmark_changes_require_exclusive_admission() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "bookmark-writer");
    let peer = work.path().join("bookmark-writer-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.clone(), peer];
    let created =
        json(
            pool.create()
                .arg(&members[1])
                .args(["--redundancy", "replicated=2", "--no-mount"]),
        );
    assert_eq!(created["state"], "EXPORTED");
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("bookmark-filesystem"),
        &members,
        &pool.name,
        PoolRedundancyPolicy::Replicated { copies: 2 },
        StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]),
        RecoveryPolicy::default(),
    )
    .unwrap();
    fs.create_snapshot("source").unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    let bookmark_for = |operation, target, source| {
        let mut command = ctl();
        command.args(["snapshot", "bookmark", operation, &pool.name, target]);
        if let Some(source) = source {
            command.arg(source);
        }
        command.arg("--devices").args(&members);
        command
    };
    let bookmark = |operation| {
        bookmark_for(operation, "anchor", (operation == "create").then_some("source"))
    };
    let list = || {
        let mut command = ctl();
        command
            .args(["snapshot", "list", &pool.name, "--devices"])
            .args(&members);
        command
    };
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let guid = std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
    let locks = Path::new("/run/tidefs/import");
    let claim = locks.join(uuid);
    let digest = || {
        members.each_ref().map(|member| {
            blake3::Hasher::new()
                .update_reader(File::open(member).unwrap())
                .unwrap()
                .finalize()
        })
    };
    let modified = || {
        members.each_ref().map(|member| fs::metadata(member).unwrap().modified().unwrap())
    };
    let refuse = |mut command: Command, reason: &str| {
        let before = modified();
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        // Activation followed by export can leave the label bytes equal.
        assert_eq!(modified(), before, "refused bookmark edit wrote a member");
        assert!(!claim.exists());
    };
    let before = digest();
    refuse(bookmark_for("create", "anchor", Some("missing")), "snapshot not found");
    refuse(bookmark_for("create", "source", Some("source")), "snapshot already exists");
    refuse(bookmark_for("delete", "source", None), "bookmark not found");
    refuse(bookmark("delete"), "bookmark not found");
    assert_eq!(digest(), before);
    let refused = tidefs_pool_import::with_exported_pool_inspection(&members, locks, guid, |_| {
        let record = fs::read(&claim).unwrap();
        let outputs = ["create", "delete"].map(|op| bookmark(op).output().unwrap());
        assert_eq!(fs::read(&claim).unwrap(), record);
        outputs
    })
    .unwrap();
    assert!(
        refused.iter().all(|output| output.status.code() == Some(1)),
        "bookmark mutation bypassed the Pool claim: {refused:?}"
    );
    for output in refused {
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("no reachable live owner interface")
                || error.contains("refusing to fall back to direct device access"),
            "{output:?}"
        );
    }
    assert_eq!(digest(), before);
    assert!(!claim.exists());

    let wrong_key = bookmark("create")
        .env(KEY, "43".repeat(32))
        .output()
        .unwrap();
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
    assert!(
        String::from_utf8_lossy(&wrong_key.stderr).contains("root authentication"),
        "{wrong_key:?}"
    );
    assert_eq!(digest(), before);
    assert!(!claim.exists());

    let made = String::from_utf8(success(bookmark("create").output().unwrap())).unwrap();
    assert!(
        made.contains("bookmark 'anchor' created from 'source'"),
        "{made}"
    );
    assert!(!claim.exists());
    let listed = String::from_utf8(success(list().output().unwrap())).unwrap();
    assert!(
        listed.contains("snapshot entry 'anchor' kind=bookmark"),
        "{listed}"
    );
    assert!(listed.contains("origin='source'"), "{listed}");
    assert!(!claim.exists());

    let created_bytes = digest();
    refuse(bookmark("create"), "snapshot already exists");
    assert_eq!(digest(), created_bytes);
    let deleted = String::from_utf8(success(bookmark("delete").output().unwrap())).unwrap();
    assert!(deleted.contains("bookmark 'anchor' deleted"), "{deleted}");
    assert!(!claim.exists());
    let listed = String::from_utf8(success(list().output().unwrap())).unwrap();
    assert!(!listed.contains("snapshot entry 'anchor'"), "{listed}");
    assert_eq!(
        json(
            ctl()
                .args(["pool", "status", &pool.name, "--devices"])
                .args(&members)
        )["state"],
        "EXPORTED"
    );
}

#[test]
fn invalid_offline_pool_assignments_leave_the_member_unchanged() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "property-refusal");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    for (assignment, detail) in [
        ("typo", "expected key=value"),
        ("=1", "property name must not be empty"),
        ("not-a-property=1", "unknown property"),
        ("perf.write-workers=bad", "validation failed"),
        ("perf.write-workers=9999", "validation failed"),
    ] {
        let output = ctl()
            .args(["pool", "set", &pool.name, assignment, "--devices"])
            .arg(&pool.member)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(detail), "{output:?}");
        assert_eq!(digest(), before, "refusing {assignment:?} changed a member");
    }

    success(ctl()
        .args(["pool", "set", &pool.name, "perf.write-workers=2", "--devices"])
        .arg(&pool.member)
        .output()
        .unwrap());
    let report = json(ctl()
        .args(["pool", "get", &pool.name, "perf.write-workers", "--devices"])
        .arg(&pool.member));
    assert_eq!(report["property"], "perf.write-workers");
    assert_eq!(report["value"], 2);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_import_refuses_unsupported_selected_labels_before_owner_reuse() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_object_store::device_layout::{decode_device_layout_v1, encode_device_layout_v1};
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions, seal_label_with_all_extensions,
        features, DeviceLayoutV1Bytes, POOL_LABEL_SIZE,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-label-features");
    json(pool.create().arg("--no-mount"));
    let altered = work.path().join("member-with-refused-label.img");
    // Keep the live owner's actual member untouched. Supply a separate member
    // image with the same Pool identity and a checksummed label.
    fs::copy(&pool.member, &altered).unwrap();
    let file = File::options().read(true).write(true).open(&altered).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap();
    let roster = decode_topology_roster_v1(&original).unwrap().map(|roster| {
        (0..roster.len()).map(|index| roster.member_guid(index).unwrap()).collect::<Vec<_>>()
    });
    let lifecycle = decode_pool_lifecycle_v1(&original).unwrap();
    let offsets = [0, file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64];

    let import = |path: &Path| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--devices"]).arg(path)
            .arg("--mountpoint").arg(&pool.mount);
        command
    };
    let unknown = "unsupported feature flags 0x8000000000000000";
    let valid_layout = layout.unwrap();
    let write_labels = |label, layout: &DeviceLayoutV1Bytes| {
        let label = seal_label_with_all_extensions(label, Some(layout), roster.as_deref(), lifecycle).unwrap();
        let mut bytes = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&label, Some(layout), roster.as_deref(), lifecycle, &mut bytes).unwrap();
        for offset in offsets {
            file.write_all_at(&bytes, offset).unwrap();
        }
        file.sync_all().unwrap();
        bytes
    };
    let feature_cases = [
        (1 << 63, 0, 0, unknown),
        (0, 1 << 63, 0, unknown),
        (0, 0, 1 << 63, unknown),
        (features::ENCRYPTION_INCOMPAT, 0, 0, "device-level encryption is not supported on mounted filesystems"),
    ];
    let make_label = |incompat, ro_compat, compat| {
        let mut label = decode_label(&original).unwrap();
        label.features_incompat |= incompat;
        label.features_ro_compat |= ro_compat;
        label.features_compat |= compat;
        label
    };
    let claim = Path::new("/run/tidefs/import")
        .join(decode_label(&original).unwrap().pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
    let digest_altered = || blake3::Hasher::new().update_reader(File::open(&altered).unwrap()).unwrap().finalize();
    let refuse_before_launch = |label, layout, reason| {
        write_labels(label, layout);
        let before = digest_altered();
        let output = import(&altered).arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        assert!(!claim.exists() && !pool.mount.exists());
        assert_eq!(digest_altered(), before);
    };
    let mut outside_system = make_label(0, 0, 0);
    let system = decode_device_layout_v1(&valid_layout).unwrap();
    outside_system.system_area_pointer = system.system_area_offset + system.system_area_len;
    refuse_before_launch(outside_system, &valid_layout, "committed-root extent lies outside DeviceLayoutV1 system area");
    let mut bad_crc = valid_layout;
    bad_crc[bad_crc.len() - 1] ^= 1;
    refuse_before_launch(make_label(0, 0, 0), &bad_crc, "decode DeviceLayoutV1 from label");
    for (incompat, ro_compat, compat, reason) in feature_cases {
        refuse_before_launch(make_label(incompat, ro_compat, compat), &valid_layout, reason);
    }
    fs::create_dir(&pool.mount).unwrap();
    let owner = json(&mut import(&pool.member));
    let payload = pool.mount.join("data");
    let synced = b"live owner remains readable";
    fs::write(&payload, synced).unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    let snapshot = format!("{}@retained", pool.name);
    success(ctl().args(["snapshot", "create", &snapshot]).output().unwrap());
    let list_snapshots = |path: &Path| {
        ctl().args(["snapshot", "list", &pool.name, "--devices"]).arg(path).output().unwrap()
    };
    let hold_snapshot = |path: &Path| {
        ctl().args(["snapshot", "hold", &pool.name, "retained", "--devices"])
            .arg(path).output().unwrap()
    };
    let holds = || success(ctl().args(["snapshot", "holds", &pool.name, "retained"]).output().unwrap());
    let inventory = success(list_snapshots(&pool.member));
    assert!(String::from_utf8_lossy(&inventory).contains("snapshot 'retained'"));
    assert!(String::from_utf8_lossy(&holds()).contains("holds=0"));
    let inspect = |operation: &str, path: Option<&Path>| {
        let mut command = ctl();
        command.args(["pool", operation, &pool.name]);
        if let Some(path) = path {
            command.arg("--devices").arg(path);
        }
        command
    };
    let fingerprint = |path: &Path| {
        let file = File::open(path).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        (blake3::Hasher::new().update_reader(file).unwrap().finalize(), modified)
    };
    let held = fs::read(&claim).unwrap();
    let property = |operation: &str, operand: Option<&str>, path: Option<&Path>| {
        let mut command = ctl();
        command.args(["pool", operation, &pool.name]).args(operand);
        if let Some(path) = path {
            command.arg("--devices").arg(path);
        }
        command
    };
    let get_workers = |path| json(&mut property("get", Some("perf.write-workers"), path));
    let set_workers = |value, path| property("set", Some(value), path).output().unwrap();
    success(set_workers("perf.write-workers=2", Some(&pool.member)));
    assert_eq!(get_workers(None)["value"], 2);
    let assert_snapshot_refusal = |reason: &str| {
        let before = [&pool.member, &altered].map(|path| fingerprint(path));
        for (command, output) in [("list", list_snapshots(&altered)), ("hold", hold_snapshot(&altered))] {
            assert_eq!(output.status.code(), Some(1), "snapshot {command}: expected {reason}: {output:?}");
            assert!(output.stdout.is_empty(), "snapshot {command}: {output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        }
        assert_eq!([&pool.member, &altered].map(|path| fingerprint(path)), before);
    };
    let refuse = |label, layout: &DeviceLayoutV1Bytes, reason: &str| {
        let bytes = write_labels(label, layout);
        assert_snapshot_refusal(reason);
        assert_eq!(fs::read(&claim).unwrap(), held);
        let output = import(&altered).arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "expected {reason}: {output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("pid").is_none() && report.get("already_owned").is_none());
        assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        if reason == unknown || layout != &valid_layout {
            let before = [&pool.member, &altered].map(|path| fingerprint(path));
            let [status, integrity] = ["status", "integrity-check"].map(|operation| {
                inspect(operation, Some(&altered)).arg("--json").output().unwrap()
            });
            let get = property("get", Some("perf.write-workers"), Some(&altered))
                .arg("--json").output().unwrap();
            let list = property("list-props", None, Some(&altered)).output().unwrap();
            let set = set_workers("perf.write-workers=3", Some(&altered));
            let value = get_workers(None)["value"].as_u64();
            assert_eq!(
                ([status.status.code(), integrity.status.code(), get.status.code(), list.status.code(), set.status.code()], value),
                ([Some(1); 5], Some(2)),
                "{reason}: status={status:?}, integrity={integrity:?}, get={get:?}, list={list:?}, set={set:?}"
            );
            assert!(status.stderr.is_empty() && integrity.stderr.is_empty());
            let status: Value = serde_json::from_slice(&status.stdout).unwrap();
            let integrity: Value = serde_json::from_slice(&integrity.stdout).unwrap();
            assert_eq!(status["ok"], false, "{status}");
            assert!(status.get("pid").is_none() && status.get("health").is_none(), "{status}");
            assert_eq!(integrity["pass"], false, "{integrity}");
            assert!(integrity.get("verifier").is_none(), "{integrity}");
            for report in [status, integrity] {
                assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
            }
            assert!(get.stderr.is_empty(), "{get:?}");
            let report: Value = serde_json::from_slice(&get.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["operation"], "get", "{report}");
            assert!(report.get("value").is_none(), "{report}");
            assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
            for output in [list, set] {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
            }
            for force in [false, true] {
                let mut export = inspect("export", Some(&altered));
                if force {
                    export.arg("--force");
                }
                let output = export.output().unwrap();
                assert_eq!(output.status.code(), Some(1), "live Pool export accepted {reason}: {output:?}");
                assert!(output.stdout.is_empty(), "{output:?}");
                let error = String::from_utf8_lossy(&output.stderr);
                assert!(error.contains(reason), "{output:?}");
                if layout != &valid_layout {
                    assert!(error.contains(altered.to_str().unwrap()), "{output:?}");
                }
            }
            assert_eq!(json(&mut inspect("status", None))["pid"], owner["pid"]);
            assert_eq!([&pool.member, &altered].map(|path| fingerprint(path)), before);
            assert_eq!(fs::read(&claim).unwrap(), held);
        }
        let mut found = vec![0; POOL_LABEL_SIZE];
        for offset in offsets {
            file.read_exact_at(&mut found, offset).unwrap();
            assert!(found == bytes, "import changed the label at {offset}");
        }
    };
    for (incompat, ro_compat, compat, reason) in feature_cases {
        refuse(make_label(incompat, ro_compat, compat), &valid_layout, reason);
    }
    let mut bad_crc = valid_layout;
    bad_crc[bad_crc.len() - 1] ^= 1;
    refuse(decode_label(&original).unwrap(), &bad_crc, "decode DeviceLayoutV1 from label");

    let mut wrong_size = decode_device_layout_v1(&valid_layout).unwrap();
    wrong_size.device_size_bytes += 4096;
    let mut encoded_wrong_size = valid_layout;
    encode_device_layout_v1(&wrong_size, &mut encoded_wrong_size);
    let wrong_size_reason = "DeviceLayoutV1 device size mismatch";
    refuse(decode_label(&original).unwrap(), &encoded_wrong_size, wrong_size_reason);

    let exact = json(&mut import(&pool.member));
    assert_eq!(exact["already_owned"], true);
    assert_eq!(exact["pid"], owner["pid"]);
    for path in [None, Some(pool.member.as_path())] {
        let status = json(&mut inspect("status", path));
        assert_eq!(status["pid"], owner["pid"], "{status}");
        let integrity = json(&mut inspect("integrity-check", path));
        assert_eq!(integrity["state_source"], "live-owner", "{integrity}");
        assert_eq!(integrity["pass"], true, "{integrity}");
        assert_eq!(get_workers(path)["value"], 2);
        let listed = success(property("list-props", None, path).output().unwrap());
        assert!(String::from_utf8_lossy(&listed).contains("perf.write-workers"));
    }
    success(set_workers("perf.write-workers=4", None));
    assert_eq!(get_workers(Some(&pool.member))["value"], 4);
    assert_eq!(fs::read(payload).unwrap(), synced);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(success(list_snapshots(&pool.member)), inventory);
    assert!(String::from_utf8_lossy(&holds()).contains("holds=0"));
    success(hold_snapshot(&pool.member));
    assert!(String::from_utf8_lossy(&holds()).contains("holds=1"));
    success(inspect("export", Some(&pool.member)).output().unwrap());
    assert!(!claim.exists());
    assert_eq!(get_workers(Some(&pool.member))["value"], 4);
    let exported_inventory = success(list_snapshots(&pool.member));
    let exported_text = String::from_utf8_lossy(&exported_inventory);
    assert!(exported_text.contains("snapshot entry 'retained'"), "{exported_text}");
    assert!(exported_text.contains("holds=1"), "{exported_text}");
    assert!(!claim.exists());
    assert_snapshot_refusal(wrong_size_reason);
    assert!(!claim.exists());
    assert_eq!(success(list_snapshots(&pool.member)), exported_inventory);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_import_refuses_disagreeing_member_labels_before_owner_reuse() {
    use std::os::unix::fs::FileExt;
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions, seal_label_with_all_extensions,
        features, DeviceClass, PoolLabelV1, PoolLifecycleKindV1, PoolLifecycleRecordV1, PoolState,
        POOL_LABEL_SIZE,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-label-agreement");
    let peer = work.path().join("mirror.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.as_path(), peer.as_path()];
    let created = json(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"]));
    assert_eq!(created["state"], "EXPORTED");
    let copied = [work.path().join("copy-0.img"), work.path().join("copy-1.img")];
    for (member, copy) in members.into_iter().zip(&copied) {
        fs::copy(member, copy).unwrap();
    }
    let mut first = vec![0; POOL_LABEL_SIZE];
    let mut second = vec![0; POOL_LABEL_SIZE];
    File::open(&copied[0]).unwrap().read_exact_at(&mut first, 0).unwrap();
    File::open(&copied[1]).unwrap().read_exact_at(&mut second, 0).unwrap();
    let first_layout = decode_device_layout_v1_bytes(&first).unwrap();
    let original = decode_label(&first).unwrap();
    let label = decode_label(&second).unwrap();
    assert_eq!(label.commit_group, original.commit_group);
    assert_eq!(label.features_compat, original.features_compat);
    let layout = decode_device_layout_v1_bytes(&second).unwrap();
    let roster = decode_topology_roster_v1(&second).unwrap().map(|roster| {
        (0..roster.len()).map(|index| roster.member_guid(index).unwrap()).collect::<Vec<_>>()
    });
    let lifecycle = decode_pool_lifecycle_v1(&second).unwrap();
    let file = File::options().read(true).write(true).open(&copied[1]).unwrap();
    let write_second_label = |label: PoolLabelV1| {
        let label = seal_label_with_all_extensions(label, layout.as_ref(), roster.as_deref(), lifecycle).unwrap();
        let mut changed = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&label, layout.as_ref(), roster.as_deref(), lifecycle, &mut changed).unwrap();
        for offset in [0, file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64] {
            file.write_all_at(&changed, offset).unwrap();
        }
        file.sync_all().unwrap();
    };

    let import = |paths: [&Path; 2]| {
        let mut command = ctl();
        command.args(["pool", "import", &pool.name, "--devices"]).args(paths)
            .arg("--mountpoint").arg(&pool.mount);
        command
    };
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    let fingerprint = |path: &Path| {
        blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize()
    };
    // The mounted owner may write to its own members. Only the detached
    // request inputs must remain byte-identical while the owner is running.
    let fingerprints = || copied.each_ref().map(|path| fingerprint(path));
    let commit_group_error = "committed transaction group";
    let stale_group_report = format!(
        "stale committed root: recovered epoch {} is below min epoch {}",
        original.commit_group,
        original.commit_group + 1,
    );
    let divergent_group = PoolLabelV1 { commit_group: label.commit_group + 1, ..label.clone() };
    assert_eq!(label.features_compat & features::SPARE_POLICY_SUPPORTED, 0);
    let divergent_features = PoolLabelV1 { features_compat: label.features_compat | features::SPARE_POLICY_SUPPORTED, ..label.clone() };
    let feature_words = [original.features_compat, divergent_features.features_compat]
        .map(|word| format!("compat=0x{word:016x}"));
    let refuse_before_launch = |expected: &[&str]| {
        let before = fingerprints();
        for paths in [[copied[0].as_path(), copied[1].as_path()], [copied[1].as_path(), copied[0].as_path()]] {
            let output = import(paths).arg("--json").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
            let error = report["error"].as_str().unwrap();
            assert!(expected.iter().all(|&message| error.contains(message)), "{report}");
            assert!(!claim.exists() && !pool.mount.exists());
            assert_eq!(fingerprints(), before);
        }
    };
    let runtime = Path::new("/run/tidefs/pools").join(&uuid);
    let refuse_before_foreground_setup = |expected: &[&str]| {
        assert!(!runtime.exists() && !claim.exists());
        let before = fingerprints();
        for paths in [[&copied[0], &copied[1]], [&copied[1], &copied[0]]] {
            let output = Command::new("timeout").args(["--kill-after=2s", "8s"])
                .arg(env!("CARGO_BIN_EXE_tidefsctl"))
                .args(["pool", "import", &pool.name, "--foreground", "--no-mount", "--devices"])
                .args(paths).env(KEY, "42".repeat(32)).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(!runtime.exists(), "conflicting member labels created {}: {output:?}", runtime.display());
            assert!(!claim.exists() && output.stdout.is_empty(), "{output:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(expected.iter().all(|&message| error.contains(message)), "{output:?}");
            assert_eq!(fingerprints(), before);
        }
    };
    assert_eq!(original.pool_state, PoolState::Exported);
    assert_eq!(label.pool_state, original.pool_state);
    write_second_label(PoolLabelV1 { pool_state: PoolState::Active, ..label.clone() });
    refuse_before_launch(&["pool_state", "ACTIVE", "EXPORTED"]);
    assert_eq!(original.device_class, DeviceClass::Hdd);
    assert_eq!(label.device_class, original.device_class);
    write_second_label(PoolLabelV1 { device_class: DeviceClass::Ssd, ..label.clone() });
    refuse_before_foreground_setup(&["device_class", "HDD", "SSD"]);
    refuse_before_launch(&["device_class", "HDD", "SSD"]);

    let first_member = File::options().read(true).write(true).open(&copied[0]).unwrap();
    let first_tail = first_member.metadata().unwrap().len() - POOL_LABEL_SIZE as u64;
    let mut original_tail = vec![0; POOL_LABEL_SIZE];
    first_member.read_exact_at(&mut original_tail, first_tail).unwrap();
    let member_guids = [original.device_guid, label.device_guid];
    // Both records name the same roster. Rewrite both copies of each member
    // so no complete lifecycle family can win selection.
    let write_lifecycle_conflict = || {
        for (index, (label, layout)) in [(original.clone(), first_layout), (label.clone(), layout)].into_iter().enumerate() {
            assert_eq!(label.device_index as usize, index);
            let lifecycle = Some(PoolLifecycleRecordV1::new(
                index as u64 + 1, label.topology_generation, PoolLifecycleKindV1::Clear, &[],
            ).unwrap());
            let label = seal_label_with_all_extensions(label, layout.as_ref(), Some(&member_guids), lifecycle).unwrap();
            let mut bytes = vec![0; POOL_LABEL_SIZE];
            encode_label_with_all_extensions(&label, layout.as_ref(), Some(&member_guids), lifecycle, &mut bytes).unwrap();
            let member = File::options().write(true).open(&copied[index]).unwrap();
            for offset in [0, member.metadata().unwrap().len() - POOL_LABEL_SIZE as u64] {
                member.write_all_at(&bytes, offset).unwrap();
            }
            member.sync_all().unwrap();
        }
    };
    let restore_first_member = || {
        first_member.write_all_at(&first, 0).unwrap();
        first_member.write_all_at(&original_tail, first_tail).unwrap();
        first_member.sync_all().unwrap();
    };
    write_lifecycle_conflict();
    refuse_before_foreground_setup(&["pool_lifecycle_v1", copied[0].to_str().unwrap(), copied[1].to_str().unwrap()]);
    refuse_before_launch(&["pool_lifecycle_v1", copied[0].to_str().unwrap(), copied[1].to_str().unwrap()]);
    restore_first_member();
    write_second_label(divergent_group.clone());
    refuse_before_launch(&[commit_group_error, &stale_group_report]);
    write_second_label(divergent_features.clone());
    refuse_before_foreground_setup(&["feature_flags", &feature_words[0], &feature_words[1]]);
    refuse_before_launch(&["feature_flags", &feature_words[0], &feature_words[1]]);

    fs::create_dir(&pool.mount).unwrap();
    let owner = json(&mut import(members));
    let witness = pool.mount.join("witness");
    let synced = b"mirrored owner remains readable";
    fs::write(&witness, synced).unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    let target = format!("{}@retained", pool.name);
    success(ctl().args(["snapshot", "create", &target]).output().unwrap());
    let list_snapshots = |paths: [&Path; 2]| {
        ctl().args(["snapshot", "list", &pool.name, "--devices"]).args(paths).output().unwrap()
    };
    let hold_snapshot = |paths: [&Path; 2]| {
        ctl().args(["snapshot", "hold", &pool.name, "retained", "--devices"]).args(paths).output().unwrap()
    };
    let holds = || success(ctl().args(["snapshot", "holds", &pool.name, "retained"]).output().unwrap());
    let inventory = success(list_snapshots(members));
    assert!(String::from_utf8_lossy(&inventory).contains("snapshot 'retained'"));
    let inspect = |operation: &str, operand: Option<&str>, paths: &[&Path]| {
        let mut command = ctl();
        command.args(["pool", operation, &pool.name]).args(operand);
        if !paths.is_empty() {
            command.arg("--devices").args(paths);
        }
        command
    };
    let workers = Some("perf.write-workers");
    let get_workers = |paths: &[&Path]| json(&mut inspect("get", workers, paths));
    success(inspect("set", Some("perf.write-workers=2"), &members).output().unwrap());
    assert_eq!(get_workers(&[])["value"], 2);
    assert_eq!(owner["pool_uuid"], uuid);
    let held = fs::read(&claim).unwrap();
    let refuse_snapshot = |expected: &str| {
        let before = fingerprints();
        for paths in [[copied[0].as_path(), copied[1].as_path()], [copied[1].as_path(), copied[0].as_path()]] {
            let listed = list_snapshots(paths);
            assert_eq!(listed.status.code(), Some(1), "snapshot list: expected {expected}: {listed:?}");
            let held = hold_snapshot(paths);
            assert_eq!(held.status.code(), Some(1), "snapshot hold: expected {expected}: {held:?}");
            for output in [listed, held] {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains(expected), "{output:?}");
            }
        }
        assert_eq!(fingerprints(), before);
    };
    let refuse = |expected: &str| {
        let before = fingerprints();
        for paths in [[copied[0].as_path(), copied[1].as_path()], [copied[1].as_path(), copied[0].as_path()]] {
            let output = import(paths).arg("--json").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "expected {expected}: {output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
            assert!(report["error"].as_str().unwrap().contains(expected), "{report}");
            let live_error = match expected {
                "feature_flags" | "device_class" | "pool_state" | "pool_lifecycle_v1" => {
                    Some(expected)
                }
                _ if expected == commit_group_error => Some(stale_group_report.as_str()),
                _ => None,
            };
            if let Some(live_error) = live_error {
                let [status, integrity, get] = ["status", "integrity-check", "get"].map(|operation| {
                    let operand = if operation == "get" { workers } else { None };
                    inspect(operation, operand, &paths).arg("--json").output().unwrap()
                });
                let list = inspect("list-props", None, &paths).output().unwrap();
                let set = inspect("set", Some("perf.write-workers=3"), &paths).output().unwrap();
                let value = get_workers(&[])["value"].as_u64();
                assert_eq!(
                    ([&status, &integrity, &get, &list, &set].map(|out| out.status.code()), value),
                    ([Some(1); 5], Some(2)),
                    "{expected}: status={status:?}, integrity={integrity:?}, get={get:?}, list={list:?}, set={set:?}"
                );
                assert!(status.stderr.is_empty() && integrity.stderr.is_empty() && get.stderr.is_empty());
                let [status, integrity, get]: [Value; 3] = [status, integrity, get]
                    .map(|out| serde_json::from_slice(&out.stdout).unwrap());
                assert_eq!(status["ok"], false, "{status}");
                assert!(status.get("pid").is_none() && status.get("health").is_none(), "{status}");
                assert_eq!(integrity["pass"], false, "{integrity}");
                assert!(integrity.get("verifier").is_none(), "{integrity}");
                assert_eq!(get["ok"], false, "{get}");
                assert!(get.get("value").is_none(), "{get}");
                for report in [status, integrity, get] {
                    assert!(report["error"].as_str().unwrap().contains(live_error), "{report}");
                }
                for output in [list, set] {
                    assert!(output.stdout.is_empty(), "{output:?}");
                    assert!(String::from_utf8_lossy(&output.stderr).contains(live_error), "{output:?}");
                }
            }
        }
        assert_eq!(fingerprints(), before);
        assert_eq!(fs::read(&claim).unwrap(), held);
    };
    write_second_label(divergent_group);
    refuse(commit_group_error);
    refuse_snapshot(commit_group_error);
    write_second_label(divergent_features);
    refuse("feature_flags");
    refuse_snapshot("feature_flags");
    let mut label = decode_label(&second).unwrap();
    assert_eq!(label.device_class, tidefs_types_pool_label_core::DeviceClass::Hdd);
    label.device_class = tidefs_types_pool_label_core::DeviceClass::Ssd;
    write_second_label(label);
    refuse("device_class");
    refuse_snapshot("device_class");
    let mut label = decode_label(&second).unwrap();
    assert_eq!(original.pool_state, tidefs_types_pool_label_core::PoolState::Exported);
    assert_eq!(label.pool_state, original.pool_state);
    label.pool_state = tidefs_types_pool_label_core::PoolState::Active;
    write_second_label(label);
    refuse("pool_state");
    refuse_snapshot("pool_state");

    write_lifecycle_conflict();
    refuse("pool_lifecycle_v1");
    refuse_snapshot("pool_lifecycle_v1");
    // The exported snapshot check below changes only the second member.
    restore_first_member();
    write_second_label(decode_label(&second).unwrap());
    // Keep the valid primary but remove part of the second copied member.
    // The genuine live member stays whole and is not changed by the probe.
    let full_size = file.metadata().unwrap().len();
    let shortened = full_size / 2;
    file.set_len(shortened).unwrap();
    file.sync_all().unwrap();
    let short_error = format!("member has {shortened} bytes, label declares {full_size}");
    refuse(&short_error);
    refuse_snapshot(&short_error);
    let short_before = fingerprints();
    for paths in [[copied[0].as_path(), copied[1].as_path()], [copied[1].as_path(), copied[0].as_path()]] {
        let [status, integrity, get] = ["status", "integrity-check", "get"].map(|operation| {
            let operand = if operation == "get" { workers } else { None };
            inspect(operation, operand, &paths).arg("--json").output().unwrap()
        });
        let list = inspect("list-props", None, &paths).output().unwrap();
        let set = inspect("set", Some("perf.write-workers=3"), &paths).output().unwrap();
        let export = inspect("export", None, &paths).output().unwrap();
        assert_eq!([&status, &integrity, &get, &list, &set, &export].map(|out| out.status.code()), [Some(1); 6],
            "short member: status={status:?}, integrity={integrity:?}, get={get:?}, list={list:?}, set={set:?}, export={export:?}");
        for (output, failed, evidence) in [(status, "ok", "health"), (integrity, "pass", "verifier"), (get, "ok", "value")] {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report[failed], false, "{report}");
            assert!(report.get(evidence).is_none(), "{report}");
            assert!(report["error"].as_str().unwrap().contains(&short_error), "{report}");
        }
        for output in [list, set, export, inspect("export", None, &paths).arg("--force").output().unwrap()] {
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains(&short_error), "{output:?}");
        }
        assert_eq!(get_workers(&[])["value"], 2);
        assert_eq!(fs::read(&claim).unwrap(), held);
    }
    assert_eq!(fingerprints(), short_before);
    file.set_len(full_size).unwrap();
    write_second_label(decode_label(&second).unwrap());
    let repeated = json(&mut import(members));
    assert_eq!(repeated["already_owned"], true);
    assert_eq!(repeated["pid"], owner["pid"]);
    for paths in [&[][..], &members] {
        let status = json(&mut inspect("status", None, paths));
        assert_eq!(status["pid"], owner["pid"], "{status}");
        let integrity = json(&mut inspect("integrity-check", None, paths));
        assert_eq!(integrity["state_source"], "live-owner", "{integrity}");
        assert_eq!(integrity["pass"], true, "{integrity}");
        assert_eq!(get_workers(paths)["value"], 2);
        let listed = success(inspect("list-props", None, paths).output().unwrap());
        assert!(String::from_utf8_lossy(&listed).contains("perf.write-workers"));
    }
    success(inspect("set", Some("perf.write-workers=4"), &[]).output().unwrap());
    assert_eq!(fs::read(witness).unwrap(), synced);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(success(list_snapshots(members)), inventory);
    assert!(String::from_utf8_lossy(&holds()).contains("holds=0"));
    success(hold_snapshot(members));
    success(inspect("export", None, &members).output().unwrap());
    assert_eq!(get_workers(&members)["value"], 4);
    assert!(!claim.exists());
    let exported_members = members.map(fingerprint);
    let mut label = decode_label(&second).unwrap();
    label.device_class = tidefs_types_pool_label_core::DeviceClass::Ssd;
    write_second_label(label);
    refuse_snapshot("device_class");
    assert!(!claim.exists());
    write_second_label(decode_label(&second).unwrap());
    file.set_len(shortened).unwrap();
    file.sync_all().unwrap();
    refuse_snapshot(&short_error);
    assert!(!claim.exists());
    let exported = success(list_snapshots(members));
    assert!(String::from_utf8_lossy(&exported).contains("snapshot entry 'retained'"));
    assert!(String::from_utf8_lossy(&exported).contains("holds=1"));
    assert_eq!(members.map(fingerprint), exported_members);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_import_starts_the_root_owner_and_reopens_data() {
    use std::os::unix::ffi::OsStrExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "import");
    pool.mount = work.path().join("mount-\u{fffd}");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    fs::create_dir(&pool.mount).unwrap();
    let check_import = || {
        let imported = json(ctl()
            .current_dir(work.path())
            .args(["pool", "import", &pool.name, "--devices"])
            .arg(&pool.member)
            .arg("--mountpoint")
            .arg(&pool.mount));
        assert_eq!(imported["mountpoint"], pool.mount.to_string_lossy().as_ref());
        assert_eq!(imported["state"], "Active");
        assert_eq!(imported["already_owned"], false);
        assert_eq!(imported["read_only"], false, "{imported}");
        assert_eq!(imported["owner_kind"], "fuse");
        imported["pid"].as_u64().unwrap()
    };
    fs::write(pool.mount.join("guard"), b"not a pool file").unwrap();
    let refusal = ctl().args(["pool", "import", &pool.name, "--devices"])
        .arg(&pool.member).arg("--mountpoint").arg(&pool.mount).output().unwrap();
    assert!(!refusal.status.success());
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("empty directory"), "{refusal:?}");
    assert_eq!(fs::read(pool.mount.join("guard")).unwrap(), b"not a pool file");
    let scan = json(ctl().args(["pool", "scan", "--devices"]).arg(&pool.member));
    assert_eq!(scan["devices"][0]["pool_state"], "EXPORTED");
    fs::remove_file(pool.mount.join("guard")).unwrap();

    let pid = check_import();
    let repeated = json(ctl().args(["pool", "import", &pool.name]));
    assert_eq!(repeated["already_owned"], true);
    assert_eq!(repeated["pid"], pid);
    assert_eq!(repeated["read_only"], false, "{repeated}");
    let repeat_at = |path: &Path| {
        let mut cmd = ctl();
        cmd.args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
            .arg("--mountpoint").arg(path);
        cmd
    };
    let exact = json(&mut repeat_at(&pool.mount));
    assert_eq!(exact["already_owned"], true);
    assert_eq!(exact["pid"], pid);

    let relative = Path::new(pool.mount.file_name().unwrap());
    let same = json(repeat_at(relative).current_dir(work.path()));
    assert_eq!(same["already_owned"], true);
    assert_eq!(same["pid"], pid);
    let other_cwd = work.path().join("other-caller");
    let other_mount = other_cwd.join(relative);
    fs::create_dir_all(&other_mount).unwrap();
    let marker = other_mount.join("guard");
    fs::write(&marker, b"caller directory, not the Pool mount").unwrap();
    let refused = repeat_at(relative).current_dir(&other_cwd).arg("--json").output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains("import does not move its mount"), "{report}");
    assert_eq!(fs::read(marker).unwrap(), b"caller directory, not the Pool mount");
    let through_parent = json(repeat_at(&Path::new("..").join(relative)).current_dir(&other_cwd));
    assert_eq!(through_parent["already_owned"], true);
    assert_eq!(through_parent["pid"], pid);

    let other = work.path().join(std::ffi::OsStr::from_bytes(b"mount-\xff"));
    fs::create_dir(&other).unwrap();
    let before = fs::metadata(&other).unwrap();
    let refused = repeat_at(&other).arg("--json").output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("pid").is_none() && report.get("already_owned").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains("not valid UTF-8"), "{report}");
    use std::os::unix::fs::MetadataExt;
    assert_eq!(fs::metadata(&other).unwrap().ino(), before.ino());
    assert!(fs::read_dir(&other).unwrap().next().is_none());
    let payload = pool.mount.join("payload");
    fs::write(&payload, b"persisted across owner changes").unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    pool.export();
    assert!(!payload.exists());
    assert_ne!(check_import(), pid);
    assert_eq!(fs::read(&payload).unwrap(), b"persisted across owner changes");
    let refused = repeat_at(&pool.mount).args(["--read-only", "--json"]).output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert!(report["error"].as_str().unwrap().contains("writable owner"), "{report}");
    assert!(report.get("read_only").is_none(), "{report}");
    pool.export();

    let imported = json(repeat_at(&pool.mount).arg("--read-only"));
    assert_eq!(imported["already_owned"], false, "{imported}");
    assert_eq!(imported["read_only"], true, "{imported}");
    let repeated = json(ctl().args(["pool", "import", &pool.name]));
    assert_eq!(repeated["already_owned"], true, "{repeated}");
    assert_eq!(repeated["pid"], imported["pid"], "{repeated}");
    assert_eq!(repeated["read_only"], true, "{repeated}");
    let text = success(repeat_at(&pool.mount).output().unwrap());
    assert!(String::from_utf8_lossy(&text).contains("import mode: read-only"));
    assert_eq!(fs::read(&payload).unwrap(), b"persisted across owner changes");
    let new_file = pool.mount.join("must-not-be-created");
    assert_eq!(fs::write(&new_file, b"refused").unwrap_err().raw_os_error(), Some(libc::EROFS));
    assert!(!new_file.exists());
    pool.export();

    let text = success(repeat_at(&pool.mount).arg("--read-only").output().unwrap());
    assert!(String::from_utf8_lossy(&text).contains("import mode: read-only"));
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn get_all_projects_configured_and_read_only_properties() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "getall");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let dormant = format!("{}/dormant", pool.name);
    let volume = format!("{}/volume", pool.name);
    let mounted_child = format!("{}/child", pool.name);
    json(ctl().args(["fs", "mk", &mounted_child]));
    let child_path = pool.mount.join("child");
    fs::write(child_path.join("file"), b"content counted only in the child").unwrap();
    fs::create_dir(child_path.join("dir")).unwrap();
    std::os::unix::fs::symlink("file", child_path.join("link")).unwrap();
    json(ctl().args(["fs", "mk", &dormant, "--no-mount"]));
    json(ctl().args(["vol", "mk", &volume, "--size", "1MiB"]));
    let row = |report: &Value, key| report["items"].as_array().unwrap().iter()
        .find(|row| row["property"] == key).unwrap().clone();
    let root = json(ctl().args(["fs", "get", "all", &pool.name]));
    assert_eq!(row(&root, "space.used")["value"], 0);
    assert_eq!(row(&root, "space.used")["readonly"], true);
    assert_eq!(row(&root, "access.readonly")["source"], "default");
    assert_eq!(row(&root, "objects.files")["value"], 0);
    let child = json(ctl().args(["fs", "get", &mounted_child, "all"]));
    assert_eq!(row(&child, "objects.files")["value"], 1);
    assert_eq!(row(&child, "objects.directories")["value"], 2);
    assert_eq!(row(&child, "objects.symlinks")["value"], 1);
    assert_eq!(row(&root, "space.logical_used")["value"], 0);
    assert_eq!(row(&root, "space.accounted_physical")["source"], "dataset-accounting");
    let refused = ctl().args(["fs", "set", &pool.name, "space.used=1G"]).output().unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    let one = json(ctl().args(["fs", "get", &pool.name, "space.used"]));
    for key in ["property", "value", "source", "readonly", "value_type"] {
        assert_eq!(one[key], row(&root, "space.used")[key]);
    }
    let dormant = json(ctl().args(["fs", "get", &dormant, "all"]));
    assert_eq!(row(&dormant, "space.used")["value"], Value::Null);
    assert_eq!(row(&dormant, "space.used")["source"], "unavailable");
    assert_eq!(row(&dormant, "objects.files")["value"], Value::Null);
    let volume = json(ctl().args(["vol", "get", &volume, "all"]));
    assert_eq!(row(&volume, "space.capacity")["value"], 1 << 20);
    let measured_pool = json(ctl().args(["pool", "get", &pool.name, "all"]));
    let stats = json(ctl().args(["pool", "status", &pool.name]));
    assert_eq!(row(&measured_pool, "members.present")["value"], stats["members_present"]);
    assert_eq!(row(&measured_pool, "objects.count")["value"], stats["physical_capacity"]["object_count"]);
    let status = json(ctl().args(["device", "status", &pool.name]));
    let guid = status["members"][0]["device_guid"].as_str().unwrap();
    let locator = status["members"][0]["runtime_locator"].as_str().unwrap();
    let device = json(ctl().args(["device", "get", &pool.name, guid, "all"]));
    assert_eq!(device["pool_uuid"], status["pool_uuid"], "device property report did not identify its Pool");
    assert_eq!(device["pool_name"], pool.name);
    assert_eq!(device["name"], guid);
    assert_eq!(row(&device, "identity.guid")["value"], guid);
    assert_eq!(row(&device, "identity.path")["value"], locator);
    assert_eq!(row(&device, "state.present")["value"], true);
    assert_eq!(row(&device, "space.capacity")["readonly"], true);
    assert_eq!(row(&device, "compression.bytes_in")["value"], Value::Null);
    let located = json(ctl().args(["device", "get", &pool.name, locator, "identity.guid"]));
    assert_eq!(located["value"], guid);
    assert_eq!(located["name"], guid);
    assert_eq!(located["pool_uuid"], status["pool_uuid"]);
    assert_eq!(located["pool_name"], pool.name);
    let unknown = ctl().args(["device", "get", &pool.name, "ffffffffffffffffffffffffffffffff", "all"]).output().unwrap();
    assert!(!unknown.status.success(), "{unknown:?}");
    let filesystem_snapshot = format!("{}@retained", pool.name);
    let volume_snapshot = format!("{}/volume@retained", pool.name);
    success(ctl().args(["snap", "mk", &filesystem_snapshot]).output().unwrap());
    success(ctl().args(["snap", "mk", &volume_snapshot]).output().unwrap());
    let fs_snap = json(ctl().args(["snap", "get", &filesystem_snapshot, "all"]));
    assert_eq!(row(&fs_snap, "snapshot.source")["value"], pool.name);
    assert_eq!(row(&fs_snap, "snapshot.source_type")["value"], "filesystem");
    let vol_snap = json(ctl().args(["snap", "get", &volume_snapshot, "all"]));
    assert_eq!(row(&vol_snap, "space.capacity")["value"], 1 << 20);
    assert_eq!(row(&vol_snap, "snapshot.source_type")["value"], "volume");
    let wrong = format!("{}/child@retained", pool.name);
    let refused = ctl().args(["snap", "get", &wrong, "all"]).output().unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_dataset_used_tracks_last_unlink_before_publication() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-used");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let kept = pool.mount.join("kept");
    let removed = pool.mount.join("removed");
    let alias = pool.mount.join("alias");
    let child = format!("{}/child", pool.name);
    let used = |pool: &Pool<'_>, dataset: &str, expected: u64| {
        let rows = json(ctl().args(["ds", "ls", "--pool", &pool.name]));
        let row = rows["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == dataset)
            .unwrap();
        assert_eq!(row["used"], expected, "ds ls: {row}");
        let report = json(ctl().args(["fs", "get", dataset, "space.used"]));
        assert_eq!(report["value"], expected, "fs get: {report}");
    };

    fs::write(&kept, b"canary").unwrap();
    File::open(&kept).unwrap().sync_all().unwrap();
    fs::write(&removed, [7; 33]).unwrap();
    let mut held = File::open(&removed).unwrap();
    held.sync_all().unwrap();
    fs::hard_link(&removed, &alias).unwrap();
    fs::remove_file(&removed).unwrap();
    used(&pool, &pool.name, 39);
    fs::remove_file(&alias).unwrap();
    used(&pool, &pool.name, 39);
    let mut readback = Vec::new();
    std::io::Read::read_to_end(&mut held, &mut readback).unwrap();
    assert_eq!(readback, [7; 33]);
    drop(held);
    used(&pool, &pool.name, 6);
    success(ctl().args(["ds", "mk", "fs", &child]).output().unwrap());
    used(&pool, &pool.name, 6);
    used(&pool, &child, 0);
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    used(&pool, &pool.name, 6);
    assert_eq!(fs::read(&kept).unwrap(), b"canary");
    pool.export();
    pool.mount_again(&[]);
    used(&pool, &pool.name, 6);
    assert_eq!(fs::read(&kept).unwrap(), b"canary");
    assert!(!removed.exists() && !alias.exists());
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn rm_alias_preserves_live_volume_removal_and_refusals() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "rm");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let target = format!("{}/vol", pool.name);
    success(ctl().args(["vol", "mk", &target, "--size", "1MiB"]).output().unwrap());
    let wrong_type = ctl().args(["fs", "rm", &target]).output().unwrap();
    assert!(!wrong_type.status.success(), "{wrong_type:?}");
    success(ctl().args(["vol", "rm", &target]).output().unwrap());
    let listed = json(ctl().args(["dataset", "list", "--pool", &pool.name]));
    assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
#[cfg(feature = "cluster")]
fn cluster_status_distinguishes_an_unsupported_request_from_no_owner() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "cluster-status");
    let status = |json: bool| {
        let output = ctl().args(["cluster", "status", &pool.name])
            .args(json.then_some("--json")).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        output
    };
    let machine_refusal = |output: Output| {
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["command"], "cluster", "{report}");
        assert_eq!(report["operation"], "status", "{report}");
        assert_eq!(report["pool_name"], pool.name, "{report}");
        assert!(report.get("health").is_none() && report.get("members").is_none(), "{report}");
        report
    };
    let absent = machine_refusal(status(true));
    assert_eq!(absent["source:status"], "source:unavailable-live-owner", "{absent}");

    let owner = json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let live = json(ctl().args(["device", "status", &pool.name]));
    assert!(!live["members"].as_array().unwrap().is_empty(), "{live}");
    let held = Path::new("/run/tidefs/import")
        .join(owner["pool_guid"].as_str().unwrap().replace('-', ""));
    let before = fs::read(&held).unwrap();
    let machine = status(true);
    let human = status(false);
    assert_eq!(fs::read(&held).unwrap(), before);
    assert_eq!(json(ctl().args(["device", "status", &pool.name]))["members"], live["members"]);
    pool.export();
    assert_eq!(machine_refusal(status(true)), absent);

    let report = machine_refusal(machine);
    assert_eq!(report["kind"], "unsupported_command", "{report}");
    assert_eq!(report["source:status"], "source:unsupported-or-offline", "{report}");
    assert_eq!(report["source_classification"], report["source:status"], "{report}");
    assert!(report["error"].as_str().unwrap().contains("this CLI cannot request live cluster status"), "{report}");
    assert!(report.get("recovery").is_none(), "{report}");
    assert!(human.stdout.is_empty(), "{human:?}");
    let diagnostic = String::from_utf8_lossy(&human.stderr);
    assert!(diagnostic.contains("this CLI cannot request live cluster status"), "{diagnostic}");
    assert!(!diagnostic.contains("refused request"), "{diagnostic}");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_device_get_reports_the_selected_mirror_member() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "device-property-member");
    let mirror = work.path().join("mirror.img");
    File::create(&mirror).unwrap().set_len(256 << 20).unwrap();
    json(pool.create().arg(&mirror).args(["--redundancy", "replicated=2", "--no-mount"]));
    pool.mount_again_on(&[], &[&mirror]);
    let status = json(ctl().args(["device", "status", &pool.name]));
    let members = status["members"].as_array().unwrap();
    assert_eq!(members.len(), 2, "{status}");
    assert_ne!(members[0]["device_guid"], members[1]["device_guid"], "{status}");
    for member in members {
        let guid = member["device_guid"].as_str().unwrap();
        let locator = member["runtime_locator"].as_str().unwrap();
        let get = |selector, property| json(ctl().args(["device", "get", &pool.name, selector, property]));
        for selector in [guid, locator] {
            let identity = get(selector, "identity.guid");
            assert_eq!(identity["value"], guid, "{identity}");
            assert_eq!(identity["name"], guid, "{identity}");
            assert_eq!(identity["pool_uuid"], status["pool_uuid"], "{identity}");
            assert_eq!(identity["member_path"], locator, "{identity}");
        }
        let all = get(locator, "all");
        assert_eq!(all["member_path"], locator, "{all}");
        assert!(all["items"].as_array().unwrap().iter()
            .any(|row| row["property"] == "identity.path" && row["value"] == locator), "{all}");
    }
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_device_commands_refuse_two_owners_with_the_same_name() {
    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "device-first");
    let mut second = Pool::new(work.path(), "device-second");
    second.name.clone_from(&first.name);
    let mirrors = [work.path().join("mirror-first.img"), work.path().join("mirror-second.img")];
    let mount = |pool: &Pool<'_>, mirror: &Path| {
        File::create(mirror).unwrap().set_len(256 << 20).unwrap();
        json(pool.create().arg(mirror).args(["--redundancy", "replicated=2", "--no-mount"]));
        let imported = json(ctl().args(["pool", "import", &pool.name, "--devices"])
            .arg(&pool.member).arg(mirror).arg("--mountpoint").arg(&pool.mount));
        let witness = pool.mount.join("witness");
        fs::write(&witness, pool.member.as_os_str().as_encoded_bytes()).unwrap();
        File::open(&witness).unwrap().sync_all().unwrap();
        let report = json(ctl().args(["pool", "status", &pool.name, "--devices"])
            .arg(&pool.member).arg(mirror));
        let guid = report["members"][0]["guid"].as_str().unwrap().to_owned();
        (imported["pool_uuid"].as_str().unwrap().to_owned(), guid)
    };
    let device = |operation: &str| {
        let mut command = ctl();
        command.args(["device", operation, &first.name]);
        command
    };
    let check_unique = |guid: &str| {
        let status = json(&mut device("status"));
        let member = status["members"].as_array().unwrap().iter()
            .find(|member| member["device_guid"] == guid).unwrap();
        let locator = member["runtime_locator"].as_str().unwrap();
        for selector in [guid, locator] {
            assert_eq!(json(device("get").args([selector, "identity.guid"]))["value"], guid);
        }
    };
    let (first_uuid, first_guid) = mount(&first, &mirrors[0]);
    check_unique(&first_guid);
    assert_eq!(json(device("offline").arg(&first_guid))["operational_state"], "Offline");
    assert_eq!(json(device("online").arg(&first_guid))["operational_state"], "Online");
    let (second_uuid, second_guid) = mount(&second, &mirrors[1]);
    assert_ne!(first_uuid, second_uuid);
    assert_ne!(first_guid, second_guid);
    let claims = || [&first_uuid, &second_uuid]
        .map(|uuid| fs::read(Path::new("/run/tidefs/import").join(uuid)).unwrap());
    let replacement = work.path().join("blank-replacement.img");
    File::create(&replacement).unwrap().set_len(256 << 20).unwrap();
    let unknown = work.path().join("not-a-member.img");
    let fingerprints = || [&first.member, &second.member, &mirrors[0], &mirrors[1], &replacement]
        .map(|path| {
            let file = File::open(path).unwrap();
            (file.metadata().unwrap().modified().unwrap(),
             blake3::Hasher::new().update_reader(file).unwrap().finalize())
        });
    let before = (claims(), fingerprints());
    let mut refusals = vec![("status", device("status").arg("--json").output().unwrap())];
    refusals.push(("replace", device("replace").arg(&unknown).arg(&replacement).arg("--json").output().unwrap()));
    for guid in [&first_guid, &second_guid] {
        // The baseline can reach either owner; both GUIDs are real members.
        refusals.push(("get", device("get").args([guid.as_str(), "identity.guid", "--json"]).output().unwrap()));
        refusals.push(("rebuild", device("rebuild").arg(guid).arg(&replacement).arg("--json").output().unwrap()));
        for operation in ["online", "offline"] {
            refusals.push((operation, device(operation).arg(guid).arg("--json").output().unwrap()));
        }
    }
    let text = device("status").output().unwrap();
    let after = (claims(), fingerprints());
    for pool in [&first, &second] {
        assert_eq!(fs::read(pool.mount.join("witness")).unwrap(), pool.member.as_os_str().as_encoded_bytes());
    }
    success(ctl().args(["pool", "export", &first.name, "--devices"])
        .arg(&first.member).arg(&mirrors[0]).output().unwrap());
    check_unique(&second_guid);
    second.export();
    let observation = refusals.iter().map(|(operation, output)| {
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (*operation, output.status.code(), report["error"].as_str().is_some_and(|error| {
            error.contains("ambiguous live-owner identity") && error.contains(&first_uuid)
                && error.contains(&second_uuid)
        }), report["operational_state"].as_str().map(str::to_owned))
    }).collect::<Vec<_>>();
    assert_eq!(observation, refusals.iter().map(|(op, _)| (*op, Some(1), true, None)).collect::<Vec<_>>());
    for (operation, output) in refusals {
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["command"], "device", "{report}");
        assert_eq!(report["operation"], operation, "{report}");
        for field in ["pool_uuid", "members", "value", "operational_state"] {
            assert!(report.get(field).is_none(), "{report}");
        }
    }
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    let diagnostic = String::from_utf8_lossy(&text.stderr);
    assert!(diagnostic.contains("ambiguous live-owner identity")
        && diagnostic.contains(&first_uuid) && diagnostic.contains(&second_uuid), "{diagnostic}");
    assert_eq!(after, before);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn administrative_mirror_member_survives_export_and_returns_online() {
    use std::io::Write;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "member-maintenance");
    let second = work.path().join("mirror.img");
    File::create(&second).unwrap().set_len(256 << 20).unwrap();
    success(
        ctl()
            .args(["pool", "create", &pool.name, "--file-devices", "--no-mount"])
            .args(["--redundancy", "replicated=2", "--devices"])
            .args([&pool.member, &second])
            .output()
            .unwrap(),
    );
    pool.mount_again_on(&[], &[&second]);
    let durable_file = |mount: &Path, name: &str, data: &[u8]| {
        let mut file = File::create(mount.join(name)).unwrap();
        file.write_all(data).unwrap();
        file.sync_all().unwrap();
        File::open(mount).unwrap().sync_all().unwrap();
    };
    let old = [0x53; 8192];
    let new = [0x4c; 8192];
    durable_file(&pool.mount, "before", &old);
    // Leave ordinary reclaim debt as well as a retained, acknowledged file.
    durable_file(&pool.mount, "removed", &new);
    fs::remove_file(pool.mount.join("removed")).unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();

    let devices = json(ctl().args(["device", "status", &pool.name]));
    let guid = devices["members"][0]["device_guid"].as_str().unwrap();
    let survivor = devices["members"][1]["device_guid"].as_str().unwrap();
    let assert_identity = |report: &Value, pool_name: &str, operation: &str| {
        assert_eq!(report["pool_name"], pool_name, "{report}");
        assert_eq!(report["pool_uuid"], devices["pool_uuid"], "{report}");
        assert_eq!(report["device_guid"], guid, "{report}");
        assert_eq!(report["operation"], operation, "{report}");
    };
    let status = |pool_name: &str, health: &str, member_state: &str| {
        let report = json(ctl().args(["pool", "status", pool_name]));
        assert_eq!(report["health"], health);
        assert_eq!(report["members_present"], 2);
        assert_eq!(report["members_missing"], 0);
        let member = report["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|member| member["guid"] == guid)
            .unwrap();
        assert_eq!(member["presence"], "Present");
        assert_eq!(member["operational_state"], member_state);
        let text = String::from_utf8(success(
            ctl().args(["pool", "status", pool_name]).output().unwrap(),
        ))
        .unwrap();
        assert!(
            text.lines().any(|line| {
                line.contains(guid)
                    && line.contains(" Present ")
                    && line.ends_with(&format!("state={member_state}"))
            }),
            "{text}"
        );
    };
    let absent = ["11111111111111111111111111111111", "22222222222222222222222222222222", "33333333333333333333333333333333"]
        .into_iter().find(|candidate| *candidate != guid && *candidate != survivor).unwrap();
    let refused = ctl().args(["device", "online", &pool.name, absent, "--json"])
        .output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refused["status"], "refused", "{refused}");
    assert_eq!(refused["operation"], "online", "{refused}");
    assert_eq!(refused["pool_name"], pool.name, "{refused}");
    assert_eq!(refused["pool_uuid"], devices["pool_uuid"], "{refused}");
    assert_eq!(refused["device_guid"], absent, "{refused}");
    assert!(refused.get("operational_state").is_none(), "{refused}");

    let full = File::options().write(true).open("/dev/full").unwrap();
    let result = ctl().args(["device", "offline", &pool.name, guid, "--json"])
        .stdout(Stdio::from(full))
        .output().unwrap();
    // The failed write is not a failed transition: read the actual member state.
    status(&pool.name, "Degraded", "Offline");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("failed to write live device state JSON to stdout:"), "{stderr}");
    assert!(stderr.contains(&format!("member {guid} is Offline; transition completed")), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert_eq!(fs::read(pool.mount.join("before")).unwrap(), old);
    assert!(!ctl()
        .args(["device", "offline", &pool.name, survivor])
        .output()
        .unwrap()
        .status
        .success());
    assert!(File::create(pool.mount.join("underwidth")).is_err());
    pool.export();

    pool.mount_again_on(&[], &[&second]);
    status(&pool.name, "Degraded", "Offline");
    assert_eq!(fs::read(pool.mount.join("before")).unwrap(), old);
    let result = json(ctl().args(["device", "online", &pool.name, guid]));
    assert_identity(&result, &pool.name, "online");
    assert_eq!(result["operational_state"], "Online");
    assert!(result["verified_receipts"].as_u64().unwrap() > 0);
    status(&pool.name, "Online", "Online");
    durable_file(&pool.mount, "after", &new);
    pool.export();

    pool.mount_again_on(&["--read-only"], &[&second]);
    status(&pool.name, "Online", "Online");
    assert_eq!(fs::read(pool.mount.join("before")).unwrap(), old);
    assert_eq!(fs::read(pool.mount.join("after")).unwrap(), new);
    for absent in ["removed", "underwidth"] {
        assert_eq!(
            fs::metadata(pool.mount.join(absent)).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn units_are_global_and_live_human_reports_do_not_change_json() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "units");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let child = format!("{}/a-dataset-with-a-name-that-exceeds-the-old-column-width", pool.name);
    json(ctl().args(["filesystem", "create", &child, "--no-mount"]));
    let list = |prefix: &[&str], suffix: &[&str]| {
        let output = ctl().args(prefix).args(["ds", "ls", "--pool", &pool.name]).args(suffix).output().unwrap();
        String::from_utf8(success(output)).unwrap()
    };
    let binary = list(&[], &[]);
    assert!(binary.contains(" MiB "));
    for table in [&binary, &list(&["--units=decimal"], &[]), &list(&["--units=raw"], &[])] {
        let mut lines = table.lines();
        let header = lines.next().unwrap();
        let type_column = header.find("TYPE").unwrap();
        let mount_column = header.find("MOUNTPOINT").unwrap();
        let rows: Vec<_> = lines.collect();
        assert_eq!(rows.len(), 2, "{table}");
        assert!(rows.iter().all(|line| line.find("filesystem") == Some(type_column)), "{table}");
        assert!(rows.iter().any(|line| line.starts_with(&child) && &line[mount_column..] == "-"), "{table}");
        assert!(rows.iter().any(|line| line.find(pool.mount.to_str().unwrap()) == Some(mount_column)), "{table}");
    }
    assert!(list(&["--units=decimal"], &[]).contains(" MB "));
    let exact = list(&["--units=decimal"], &["--units", "raw"]);
    let binary_json = list(&[], &["--json"]);
    let decimal_json = list(&["--units=decimal"], &["--json"]);
    assert_eq!(binary_json, decimal_json);
    let rows = serde_json::from_str::<Value>(&binary_json).unwrap();
    let row = rows["items"].as_array().unwrap().iter()
        .find(|row| row["name"] == pool.name).unwrap();
    assert_eq!(row["used"], 0);
    assert!(exact.contains(&row["available"].as_u64().unwrap().to_string()), "{exact}");
    let status = ctl().args(["pool", "--units", "decimal", "status", &pool.name]).output().unwrap();
    let status = String::from_utf8(success(status)).unwrap();
    assert!(status.lines().any(|line| line.contains("physical bytes:") && line.contains(" MB")), "{status}");
    let binary_volume = format!("{}/binary-volume", pool.name);
    let decimal_volume = format!("{}/decimal-volume", pool.name);
    let created = json(ctl().args(["vol", "mk", "--size", "1G", &binary_volume]));
    assert_eq!(created["size"], 1_u64 << 30);
    let created = json(ctl().args(["--units", "binary", "vol", "mk", "--size", "8G", &decimal_volume, "--units", "decimal"]));
    assert_eq!(created["size"], 8_000_000_000_u64);
    let resized = json(ctl().args(["vol", "resize", &binary_volume, "--size", "2GiB", "--units", "raw"]));
    assert_eq!(resized["size"], 2_u64 << 30);
    let refused = ctl().args(["--units", "raw", "vol", "resize", &binary_volume, "--size", "3G"]).output().unwrap();
    assert!(!refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains("short size suffix"), "{refused:?}");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn missing_mirror_rebuild_preserves_mounted_files_and_retained_snapshot() {
    use std::io::Write;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "missing-mirror");
    let survivor = work.path().join("survivor.img");
    let replacement = work.path().join("replacement.img");
    for path in [&survivor, &replacement] {
        File::create(path).unwrap().set_len(256 << 20).unwrap();
    }
    let create =
        json(
            pool.create()
                .arg(&survivor)
                .args(["--redundancy", "replicated=2", "--no-mount"]),
        );
    assert_eq!(create["state"], "EXPORTED");
    pool.mount_again_on(&[], &[&survivor]);
    let file = pool.mount.join("file");
    let saved = work.path().join("extracted");
    let old = vec![0x4a; 8193];
    let new = vec![0x7c; 8193];
    let durable = |path: &Path, bytes: &[u8]| {
        let mut f = File::create(path).unwrap();
        f.write_all(bytes).unwrap();
        f.sync_all().unwrap();
        File::open(path.parent().unwrap())
            .unwrap()
            .sync_all()
            .unwrap();
    };
    durable(&file, &old);
    success(
        ctl()
            .args([
                "snapshot",
                "create",
                &format!("{}/root@retained", pool.name),
            ])
            .output()
            .unwrap(),
    );
    durable(&file, &new);
    let retained = format!("{}@retained", pool.name);
    let scrub_retained = || {
        ctl().args(["snapshot", "scrub", &retained, "--json"]).output().unwrap()
    };
    let complete: Value = serde_json::from_slice(&success(scrub_retained())).unwrap();
    assert_eq!(complete["pass"], true);
    let devices = json(ctl().args(["device", "status", &pool.name]));
    let mut guids = devices["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["device_guid"].as_str().unwrap());
    let missing_guid = guids.next().unwrap();
    let survivor_guid = guids.next().unwrap();
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());
    fs::rename(&pool.member, work.path().join("detached.img")).unwrap();
    pool.member = survivor;
    pool.mount_again(&["--read-only", "--rebuild-only"]);
    assert_eq!(fs::read(&file).unwrap(), new);
    let digest = || blake3::Hasher::new()
        .update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let refused = scrub_retained();
    assert_eq!(refused.status.code(), Some(1), "degraded snapshot scrub: {refused:?}");
    let degraded: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(degraded["pass"], false);
    assert_eq!(degraded["repair_attempted"], false);
    assert!(degraded["scan_error"].as_str().unwrap().contains("both mirror members"), "{degraded}");
    assert!(degraded.get("source_transaction_id").is_none(), "{degraded}");
    assert_eq!(digest(), before);
    assert_eq!(fs::read(&file).unwrap(), new);
    let denied = File::create(pool.mount.join("forbidden")).unwrap_err();
    assert_eq!(denied.raw_os_error(), Some(libc::EROFS));
    let rebuild = |guid: &str| {
        let mut command = ctl();
        command
            .args(["device", "rebuild", &pool.name, guid])
            .arg(&replacement);
        command
    };
    let refused = rebuild(survivor_guid).arg("--json").output().unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    let refusal: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refusal["status"], "refused");
    assert_eq!(refusal["topology_committed"], false);
    let full = File::options().write(true).open("/dev/full").unwrap();
    let result = rebuild(missing_guid).arg("--json")
        .stdout(Stdio::from(full)).output().unwrap();
    assert_eq!(fs::read(&file).unwrap(), new);
    let denied = File::create(pool.mount.join("forbidden")).unwrap_err();
    assert_eq!(denied.raw_os_error(), Some(libc::EROFS));
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    pool.mount_again_on(&[], &[&replacement]);
    let devices = json(ctl().args(["device", "status", &pool.name]));
    assert_eq!(devices["health"], "Online");
    assert_eq!(devices["access"], "ReadWrite");
    let guids: Vec<_> = devices["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["device_guid"].as_str().unwrap())
        .collect();
    assert_eq!(guids.len(), 2);
    assert!(guids.contains(&survivor_guid));
    assert!(!guids.contains(&missing_guid));
    let rebuilt_guid = guids.into_iter().find(|guid| *guid != survivor_guid).unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("failed to write live device rebuild JSON to stdout:"), "{stderr}");
    assert!(stderr.contains(&format!("missing member \"{missing_guid}\" rebuilt onto \"{rebuilt_guid}\"")), "{stderr}");
    assert!(stderr.contains("topology committed") && !stderr.contains("panicked"), "{stderr}");
    assert_eq!(fs::read(&file).unwrap(), new);
    success(
        ctl()
            .args([
                "snapshot",
                "extract",
                &format!("{}@retained", pool.name),
                "file",
                "-o",
            ])
            .arg(&saved)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(&saved).unwrap(), old);
    let rebuilt: Value = serde_json::from_slice(&success(scrub_retained())).unwrap();
    assert_eq!(rebuilt["pass"], true);
    durable(&pool.mount.join("after"), b"new mirrored write");
    let scrub = json(ctl().args(["pool", "scrub", &pool.name]));
    assert_eq!(scrub["pass"], true);
    assert!(scrub["blocks_scanned"].as_u64().unwrap() > 0);
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());
    pool.mount_again_on(&["--read-only"], &[&replacement]);
    assert_eq!(fs::read(&file).unwrap(), new);
    assert_eq!(
        fs::read(pool.mount.join("after")).unwrap(),
        b"new mirrored write"
    );
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_strictatime_distinguishes_unread_handles_from_reads() {
    use rustix::fs::{futimens, utimensat, AtFlags, Timespec, Timestamps, CWD, UTIME_OMIT};
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{FileExt as _, MetadataExt as _, OpenOptionsExt as _};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "strictatime-writeback-close");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&["--options", "strictatime", "--writeback-cache"]);
    let unread = pool.mount.join("unread");
    let accessed = pool.mount.join("accessed");
    let payload = [0x5a; 4096];
    let times = Timestamps {
        last_access: Timespec { tv_sec: 1_200_000_000, tv_nsec: 5678 },
        last_modification: Timespec { tv_sec: 0, tv_nsec: UTIME_OMIT },
    };
    let exact = (1_200_000_000, 5678);
    let atime = |path: &Path| {
        let attr = fs::metadata(path).unwrap();
        (attr.atime(), attr.atime_nsec())
    };

    fs::write(&unread, payload).unwrap();
    utimensat(CWD, &unread, &times, AtFlags::empty()).unwrap();
    let first = File::open(&unread).unwrap();
    assert_eq!(atime(&unread), exact, "open alone advanced atime");
    let second = File::open(&unread).unwrap();
    futimens(&first, &times).unwrap();
    assert_eq!(atime(&unread), exact);
    drop(first);
    drop(second);

    let mut writer = File::create(&accessed).unwrap();
    writer.write_all(&payload).unwrap();
    writer.sync_all().unwrap();
    drop(writer);
    let noatime = File::options().read(true).custom_flags(libc::O_NOATIME).open(&accessed).unwrap();
    let fd = noatime.as_raw_fd();
    let original_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert!(original_flags >= 0 && original_flags & libc::O_NOATIME != 0);
    let evict = |fd| {
        assert_eq!(unsafe { libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED) }, 0);
    };
    let mut bytes = [0; 4096];
    // Alternate on the same descriptor so using just the OPEN flags fails.
    for suppress in [true, false, true] {
        let flags = if suppress { original_flags } else { original_flags & !libc::O_NOATIME };
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) }, 0);
        futimens(&noatime, &times).unwrap();
        evict(fd);
        noatime.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(bytes, payload);
        let observed = atime(&accessed);
        if suppress {
            assert_eq!(observed, exact, "O_NOATIME read advanced atime");
        } else {
            assert!(observed > exact, "clearing O_NOATIME did not restore atime updates");
        }
    }
    drop(noatime);

    let mut reader = File::open(&accessed).unwrap();
    utimensat(CWD, &accessed, &times, AtFlags::empty()).unwrap();
    let before = fs::metadata(&accessed).unwrap();
    // The test requires an actual daemon READ, not a Linux page-cache hit.
    evict(reader.as_raw_fd());
    reader.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes, payload);
    drop(reader);
    let after = fs::metadata(&accessed).unwrap();
    assert!(atime(&accessed) > exact, "an actual read did not advance atime");
    assert_eq!(
        (after.ctime(), after.ctime_nsec()),
        (before.ctime(), before.ctime_nsec())
    );
    assert_eq!(atime(&unread), exact, "closing unread handles overwrote explicit atime");
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();

    pool.mount_again(&["--read-only"]);
    assert_eq!(atime(&unread), exact, "reopen lost the explicit atime");
    assert_eq!(fs::read(&accessed).unwrap(), payload);
    assert!(atime(&accessed) > exact, "reopen lost the observed read atime");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_noatime_applies_explicit_atime_without_changing_mtime() {
    check_mounted_explicit_atime(&[], false);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_readlink_updates_only_the_link_atime_when_admitted() {
    use rustix::fs::{utimensat, AtFlags, Timespec, Timestamps, CWD};
    use std::os::unix::fs::{symlink, MetadataExt};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "readlink-atime");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&["--options", "strictatime"]);
    let mount = pool.mount.clone();
    let target = mount.join("target");
    fs::write(&target, b"symlink referent").unwrap();
    let times = Timestamps {
        last_access: Timespec { tv_sec: 1_100_000_000, tv_nsec: 123 },
        last_modification: Timespec { tv_sec: 1_100_000_002, tv_nsec: 456 },
    };
    for name in ["strict", "disabled", "readonly"] {
        let link = mount.join(name);
        symlink("target", &link).unwrap();
        utimensat(CWD, &link, &times, AtFlags::SYMLINK_NOFOLLOW).unwrap();
    }
    let attrs = |path: &Path| {
        let meta = fs::symlink_metadata(path).unwrap();
        ((meta.atime(), meta.atime_nsec()), (meta.mtime(), meta.mtime_nsec()), (meta.ctime(), meta.ctime_nsec()))
    };
    let check = |name, advances| {
        let link = mount.join(name);
        let before = attrs(&link);
        assert_eq!(before.0, (1_100_000_000, 123), "{name}");
        let referent = attrs(&target);
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("target"));
        let after = attrs(&link);
        if advances {
            assert!(after.0 > before.0, "{name}: readlink did not advance atime: {after:?}");
        } else {
            assert_eq!(after.0, before.0, "{name}: readlink changed atime");
        }
        assert_eq!((after.1, after.2), (before.1, before.2), "{name}");
        assert_eq!(attrs(&target), referent, "{name}: readlink touched the referent");
        after
    };
    let strict = check("strict", true);
    pool.export();
    pool.mount_again(&["--options", "noatime"]);
    check("disabled", false);
    pool.export();
    pool.mount_again(&["--read-only", "--options", "strictatime"]);
    check("readonly", false);
    assert_eq!(attrs(&pool.mount.join("strict")), strict);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_read_atime_policies_preserve_explicit_atime() {
    for policy in ["relatime", "strictatime"] {
        check_mounted_explicit_atime(&["--options", policy], true);
        check_mounted_explicit_atime(&["--options", policy, "--writeback-cache"], true);
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_writeback_directory_reads_honor_relatime() {
    use rustix::fs::{utimensat, AtFlags, Timespec, Timestamps, CWD};
    use std::os::unix::fs::MetadataExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "directory-relatime");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&["--options", "relatime", "--writeback-cache"]);
    let attrs = |dir: &Path| {
        let meta = fs::metadata(dir).unwrap();
        ((meta.atime(), meta.atime_nsec()), (meta.mtime(), meta.mtime_nsec()), (meta.ctime(), meta.ctime_nsec()))
    };
    let times = Timestamps {
        last_access: Timespec { tv_sec: 1_100_000_000, tv_nsec: 123 },
        last_modification: Timespec { tv_sec: 1_100_000_002, tv_nsec: 456 },
    };
    for name in ["visited", "suppressed", "readonly"] {
        let dir = pool.mount.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("entry"), b"retained directory entry").unwrap();
        utimensat(CWD, &dir, &times, AtFlags::empty()).unwrap();
    }
    let list = |dir: &Path| {
        let mut rows = fs::read_dir(dir).unwrap();
        assert_eq!(rows.next().unwrap().unwrap().file_name(), "entry");
        assert!(rows.next().is_none());
    };
    let visited = pool.mount.join("visited");
    let before = attrs(&visited);
    assert_eq!(before.0, (1_100_000_000, 123));
    assert!(visited.join("entry").is_file());
    assert_eq!(attrs(&visited), before, "pathname lookup recorded a read");
    list(&visited);
    let after = attrs(&visited);
    assert!(after.0 > before.0, "directory read did not advance atime: {after:?}");
    assert_eq!((after.1, after.2), (before.1, before.2));
    list(&visited);
    assert_eq!(attrs(&visited), after, "relatime advanced twice without a change");
    File::open(&visited).unwrap().sync_all().unwrap();
    pool.export();

    pool.mount_again(&["--options", "relatime,nodiratime", "--writeback-cache"]);
    let suppressed = pool.mount.join("suppressed");
    let before = attrs(&suppressed);
    assert_eq!(before.0, (1_100_000_000, 123));
    list(&suppressed);
    assert_eq!(attrs(&suppressed), before);
    pool.export();

    pool.mount_again(&["--options", "relatime", "--read-only"]);
    let readonly = pool.mount.join("readonly");
    let before = attrs(&readonly);
    assert_eq!(before.0, (1_100_000_000, 123));
    list(&readonly);
    assert_eq!(attrs(&readonly), before);
    assert_eq!(attrs(&visited), after);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_directory_reads_honor_current_noatime_flag() {
    use rustix::fs::{utimensat, AtFlags, RawDir, Timespec, Timestamps, CWD};
    use std::io::{Seek, SeekFrom};
    use std::mem::MaybeUninit;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "directory-noatime");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&["--options", "strictatime"]);
    let dir = pool.mount.join("directory");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("entry"), b"content").unwrap();

    let mut handle = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOATIME)
        .open(&dir)
        .unwrap();
    let fd = handle.as_raw_fd();
    let original_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert!(original_flags >= 0 && original_flags & libc::O_NOATIME != 0);
    let times = Timestamps {
        last_access: Timespec { tv_sec: 1_100_000_000, tv_nsec: 123 },
        last_modification: Timespec { tv_sec: 1_100_000_002, tv_nsec: 456 },
    };
    let attrs = || {
        let attr = fs::metadata(&dir).unwrap();
        (
            (attr.atime(), attr.atime_nsec()),
            (attr.mtime(), attr.mtime_nsec()),
            (attr.ctime(), attr.ctime_nsec()),
        )
    };
    let mut expected = attrs();
    for (index, suppress) in [true, false, true].into_iter().enumerate() {
        let flags = if suppress { original_flags } else { original_flags & !libc::O_NOATIME };
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) }, 0);
        handle.seek(SeekFrom::Start(0)).unwrap();
        utimensat(CWD, &dir, &times, AtFlags::empty()).unwrap();
        let before = attrs();
        assert_eq!(before.0, (1_100_000_000, 123));
        let mut buf = [MaybeUninit::uninit(); 512];
        let mut rows = RawDir::new(&handle, &mut buf);
        assert_eq!(rows.next().unwrap().unwrap().file_name().to_bytes(), b".");
        assert_eq!(rows.next().unwrap().unwrap().file_name().to_bytes(), b"..");
        assert_eq!(rows.next().unwrap().unwrap().file_name().to_bytes(), b"entry");
        assert!(rows.next().is_none());
        let after = attrs();
        if suppress {
            assert_eq!(after, before, "O_NOATIME directory read advanced atime on pass {index}");
        } else {
            assert!(after.0 > before.0, "clearing O_NOATIME did not restore directory atime");
            assert_eq!((after.1, after.2), (before.1, before.2));
        }
        expected = after;
    }
    drop(handle);
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(attrs(), expected);
    pool.export();
}

fn check_mounted_explicit_atime(options: &[&str], updates_on_read: bool) {
    use rustix::fs::{futimens, utimensat, AtFlags, Timespec, Timestamps, CWD, UTIME_OMIT};
    use std::os::unix::fs::MetadataExt as _;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "explicit-atime");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(options);
    let path = pool.mount.join("file");
    fs::write(&path, b"unchanged payload").unwrap();
    // Test the explicit setter without a read-capable descriptor's close
    // reconciliation. The separate file below exercises read-driven atime.
    let open = File::options().write(true).open(&path).unwrap();
    let original = Timestamps {
        last_access: Timespec { tv_sec: 1_100_000_000, tv_nsec: 100 },
        last_modification: Timespec { tv_sec: 1_100_000_002, tv_nsec: 200 },
    };
    utimensat(CWD, &path, &original, AtFlags::empty()).unwrap();
    let mut explicit = Timestamps {
        last_access: Timespec { tv_sec: 1_200_000_000, tv_nsec: 1234 },
        last_modification: Timespec { tv_sec: 0, tv_nsec: UTIME_OMIT },
    };
    let check = |atime_nsec| {
        let attr = fs::metadata(&path).unwrap();
        assert_eq!(
            (attr.atime(), attr.atime_nsec()),
            (1_200_000_000, atime_nsec),
            "explicit atime did not take effect with {options:?}"
        );
        assert_eq!((attr.mtime(), attr.mtime_nsec()), (1_100_000_002, 200));
    };
    utimensat(CWD, &path, &explicit, AtFlags::empty()).unwrap();
    check(1234);
    explicit.last_access.tv_nsec = 5678;
    futimens(&open, &explicit).unwrap();
    check(5678);
    if updates_on_read {
        let reader = pool.mount.join("reader");
        fs::write(&reader, b"read-driven atime").unwrap();
        utimensat(CWD, &reader, &original, AtFlags::empty()).unwrap();
        let before = fs::metadata(&reader).unwrap();
        assert_eq!(fs::read(&reader).unwrap(), b"read-driven atime");
        let after = fs::metadata(&reader).unwrap();
        assert!(after.atime() > before.atime(), "read did not update atime with {options:?}");
        assert_eq!((after.ctime(), after.ctime_nsec()), (before.ctime(), before.ctime_nsec()));
    } else {
        assert_eq!(fs::read(&path).unwrap(), b"unchanged payload");
    }
    check(5678);
    open.sync_all().unwrap();
    drop(open);
    pool.export();

    pool.mount_again(&["--read-only"]);
    check(5678);
    explicit.last_access.tv_nsec = 9999;
    assert_eq!(
        utimensat(CWD, &path, &explicit, AtFlags::empty()),
        Err(rustix::io::Errno::ROFS)
    );
    check(5678);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_symlink_mode_ignores_umask() {
    use std::os::unix::fs::PermissionsExt as _;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "symlink-mode");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let rows = [("000", 0o666), ("077", 0o600)];
    let mode = |path: &Path| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777;
    let create = |directory: &Path, mask: &str| {
        success(
            Command::new("sh")
                .args(["-ec", "umask \"$1\"; ln -s target \"$2\"; : > \"$3\"", "sh", mask])
                .arg(directory.join(format!("link-{mask}")))
                .arg(directory.join(format!("file-{mask}")))
                .output()
                .unwrap(),
        );
    };
    let mount = pool.mount.clone();
    for (mask, _) in rows {
        create(work.path(), mask);
        create(&mount, mask);
    }
    let check = || {
        for (mask, file_mode) in rows {
            let link = format!("link-{mask}");
            assert_eq!(mode(&work.path().join(&link)), 0o777);
            assert_eq!(mode(&mount.join(link)), 0o777, "mounted symlink under umask {mask}");
            assert_eq!(mode(&mount.join(format!("file-{mask}"))), file_mode);
        }
    };
    check();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    pool.mount_again(&["--read-only"]);
    check();
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_symlink_preserves_non_utf8_target_bytes() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::symlink;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "symlink-target-bytes");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let target = b"../native-\xff";
    let source = work.path().join(OsStr::from_bytes(b"native-\xff"));
    let link = pool.mount.join("link");
    let payload = b"the original target";
    fs::write(source, payload).unwrap();
    symlink(OsStr::from_bytes(target), &link).expect("create a symlink with native target bytes");
    let check = || {
        assert_eq!(fs::read_link(&link).unwrap().as_os_str().as_bytes(), target);
        assert_eq!(fs::symlink_metadata(&link).unwrap().len(), target.len() as u64);
        assert_eq!(fs::read(&link).unwrap(), payload);
    };
    check();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    pool.mount_again(&["--read-only"]);
    check();
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_reopen_reads_from_the_selected_raw_checkpoint() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap().keep();
    {
        let mut pool = Pool::new(&work, "inventory");
        assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
        pool.mount_again(&[]);
        let mut data = vec![0_u8; 1 << 20];
        let mut word = 0xb55a_a51e_b451_0eff_u64;
        let mut files = Vec::new();
        for i in 0..12 {
            for chunk in data.chunks_exact_mut(8) {
                word ^= word << 13;
                word ^= word >> 7;
                word ^= word << 17;
                chunk.copy_from_slice(&word.to_le_bytes());
            }
            let path = pool.mount.join(format!("acknowledged-{i}"));
            fs::write(&path, &data).unwrap();
            File::open(&path).unwrap().sync_all().unwrap();
            File::open(&pool.mount).unwrap().sync_all().unwrap();
            files.push((path, data.clone()));
        }
        pool.export();
        assert!(pool.child.take().unwrap().wait().unwrap().success());

        let raw = File::options()
            .read(true)
            .write(true)
            .open(&pool.member)
            .unwrap();
        let mut prefix = vec![0; 1 << 20];
        raw.read_exact_at(&mut prefix, 0).unwrap();
        let old = prefix
            .chunks_exact(4096)
            .rfind(|block| &block[..8] == b"TFRAWSEL")
            .unwrap();
        let old_descriptor = u64::from_le_bytes(old[16..24].try_into().unwrap());
        assert!(old_descriptor > 8 << 20, "workload must have sealed a span");
        let inspect_dir = work.join("before-damage");
        fs::create_dir(&inspect_dir).unwrap();
        let owner = PoolRuntime::open_block_devices_read_only(
            &inspect_dir,
            std::slice::from_ref(&pool.member),
            &pool.name,
            PoolRedundancyPolicy::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        let versions = owner.pool().raw_primary_store().version_locations_of(
            tidefs_local_object_store::ObjectKey::from_name(b"tidefs:canonical-pool-root:v1"),
        );
        let first = versions.first().unwrap();
        let footer_offset = first.payload_offset + first.payload_len;
        assert!(footer_offset + 16 < old_descriptor);
        drop(owner);
        let mut footer = [0; 16];
        raw.read_exact_at(&mut footer, footer_offset).unwrap();
        raw.write_all_at(&[0; 16], footer_offset).unwrap();
        raw.sync_all().unwrap();
        let rejected = ctl()
            .args(["pool", "import", &pool.name, "--foreground", "--mountpoint"])
            .arg(&pool.mount)
            .args(["--read-only", "--devices"])
            .arg(&pool.member)
            .output()
            .unwrap();
        assert!(!rejected.status.success(), "damaged sealed record admitted");
        assert!(
            String::from_utf8_lossy(&rejected.stderr).contains("record footer"),
            "{rejected:?}"
        );
        raw.write_all_at(&footer, footer_offset).unwrap();
        raw.sync_all().unwrap();

        let mut owner = PoolRuntime::open_block_devices(
            &work.join("maintenance"),
            std::slice::from_ref(&pool.member),
            &pool.name,
            PoolRedundancyPolicy::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        let protected = owner.canonical_root_object_keys().unwrap();
        let generation = owner.generation();
        let report = owner.pool_mut().compact_retaining(&protected, &[]).unwrap();
        assert!(report.raw_checkpoint_bytes > 0);
        assert!(report.raw_omitted_reclaim_rows > 0);
        assert!(report.retired_segments.is_empty());
        assert_eq!(owner.generation(), generation);
        drop(owner);

        // A selected checkpoint must not consult the superseded descriptor.
        raw.write_all_at(&[0; 8], old_descriptor).unwrap();
        raw.sync_all().unwrap();

        pool.mount_again(&[]);
        for (path, expected) in &files {
            assert_eq!(fs::read(path).unwrap(), *expected, "{}", path.display());
        }
        let later = pool.mount.join("after-checkpoint");
        fs::write(&later, b"new committed record stream").unwrap();
        File::open(&later).unwrap().sync_all().unwrap();
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        pool.export();
        pool.mount_again(&["--read-only"]);
        assert_eq!(fs::read(later).unwrap(), b"new committed record stream");
        assert_eq!(fs::read(&files[0].0).unwrap(), files[0].1);
        pool.export();
        eprintln!(
            "recovered all 12 acknowledged MiB without the older descriptor ({} checkpoint bytes, {} obsolete reclaim records omitted)",
            report.raw_checkpoint_bytes, report.raw_omitted_reclaim_rows
        );
    }
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires root, Linux device-mapper linear/error targets, and /dev/fuse"]
fn mounted_read_only_recovers_with_one_unreadable_raw_selector() {
    use std::os::unix::fs::FileExt;

    const BYTES: u64 = 128 << 20;
    struct LoopDevice(String);
    impl Drop for LoopDevice {
        fn drop(&mut self) {
            success(
                Command::new("losetup")
                    .args(["-d", &self.0])
                    .output()
                    .unwrap(),
            );
        }
    }
    struct Mapping(String);
    impl Mapping {
        fn table(&self, action: &str, table: &str) {
            success(
                Command::new("dmsetup")
                    .args([action, &self.0, "--table", table])
                    .output()
                    .unwrap(),
            );
            if action == "reload" {
                success(
                    Command::new("dmsetup")
                        .args(["resume", &self.0])
                        .output()
                        .unwrap(),
                );
            }
        }
    }
    impl Drop for Mapping {
        fn drop(&mut self) {
            success(
                Command::new("dmsetup")
                    .args(["remove", &self.0])
                    .output()
                    .unwrap(),
            );
        }
    }

    let work = tempfile::tempdir().unwrap();
    let image = work.path().join("member.img");
    File::create_new(&image).unwrap().set_len(BYTES).unwrap();
    let device = LoopDevice(
        String::from_utf8(success(
            Command::new("losetup")
                .args(["--find", "--show"])
                .arg(&image)
                .output()
                .unwrap(),
        ))
        .unwrap()
        .trim()
        .to_owned(),
    );
    let name = format!(
        "tidefs-selector-{}",
        work.path().file_name().unwrap().to_string_lossy()
    );
    let path = PathBuf::from("/dev/mapper").join(&name);
    let sectors = BYTES / 512;
    let table = |first: u64, count: u64| format!("{first} {count} linear {} {first}", device.0);
    success(
        Command::new("dmsetup")
            .args(["create", &name, "--table", &table(0, sectors)])
            .output()
            .unwrap(),
    );
    let mapping = Mapping(name);
    success(
        Command::new("blockdev")
            .args(["--setra", "0"])
            .arg(&path)
            .output()
            .unwrap(),
    );
    let mut pool = Pool::new(work.path(), "selector");
    pool.member = path.clone();
    let created = json(
        ctl()
            .args(["pool", "create", &pool.name, "--no-mount", "--devices"])
            .arg(&path),
    );
    assert_eq!(created["state"], "EXPORTED");
    pool.mount_again(&[]);

    let guard = pool.mount.join("guard");
    let mut data = vec![0_u8; 12 << 20];
    let mut word = 0xb55a_a51e_b451_0eff_u64;
    for chunk in data.chunks_exact_mut(8) {
        word ^= word << 13;
        word ^= word >> 7;
        word ^= word << 17;
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    fs::write(&guard, &data).unwrap();
    File::open(&guard).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let recent = pool.mount.join("after-selector");
    fs::write(&recent, b"committed after span change").unwrap();
    File::open(&recent).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    // Find both sectors in the disposable image, then fault 4 KiB at a time.
    let raw = File::open(&image).unwrap();
    let mut prefix = vec![0; 1 << 20];
    raw.read_exact_at(&mut prefix, 0).unwrap();
    let copies = prefix
        .chunks_exact(4096)
        .enumerate()
        .filter(|(_, block)| &block[..8] == b"TFRAWSEL")
        .map(|(index, block)| (index as u64 * 8, &block[8..88]))
        .collect::<Vec<_>>();
    let [(first, left), (second, right)] = copies.as_slice() else {
        panic!("expected two raw selector copies")
    };
    assert_eq!(second - first, 8);
    assert_eq!(left, right);
    assert!(
        u64::from_le_bytes(left[..8].try_into().unwrap()) > 1,
        "test did not seal a span"
    );

    for failed in [*first, *second] {
        let next = failed + 8;
        mapping.table(
            "reload",
            &format!(
                "{}\n{failed} 8 error\n{}",
                table(0, failed),
                table(next, sectors - next)
            ),
        );
        let dm = File::open(&path).unwrap();
        let mut bytes = [0; 88];
        assert_eq!(
            dm.read_exact_at(&mut bytes, failed * 512)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EIO)
        );
        let good = if failed == *first { *second } else { *first };
        dm.read_exact_at(&mut bytes, good * 512).unwrap();
        assert_eq!(&bytes[..8], b"TFRAWSEL");
        drop(dm);
        pool.mount_again(&["--read-only"]);
        assert_eq!(fs::read(&guard).unwrap(), data);
        assert_eq!(fs::read(&recent).unwrap(), b"committed after span change");
        pool.export();
        assert!(pool.child.take().unwrap().wait().unwrap().success());
    }
}

#[test]
#[ignore = "requires /dev/full, /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_create_reports_completed_creation_when_json_stdout_fails() {
    let work = tempfile::tempdir().unwrap();
    for mounted in [false, true] {
        let pool = Pool::new(work.path(), if mounted { "stdout-mounted" } else { "stdout-exported" });
        let mut command = pool.create();
        if mounted {
            command.arg("--mountpoint").arg(&pool.mount);
        } else {
            command.arg("--no-mount");
        }
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = command.arg("--json").stdout(Stdio::from(full)).output().unwrap();
        let scan = json(ctl().args(["pool", "scan", "--devices"]).arg(&pool.member));
        assert_eq!(scan["devices"][0]["pool_name"], pool.name, "{scan}");
        let guid = scan["devices"][0]["pool_guid"].as_str().unwrap();
        let uuid = guid.replace('-', "");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let state = if mounted { "ACTIVE" } else { "EXPORTED" };
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write JSON receipt to stdout:"), "{stderr}");
        assert!(stderr.contains("No space left on device") && !stderr.contains("panicked"), "{stderr}");
        assert!(stderr.contains(&format!("Pool '{}' ({guid}) was created; state: {state}", pool.name)), "{stderr}");
        if mounted {
            let live = ready_pool_status(&pool.name);
            assert_eq!(live["pool_uuid"], uuid, "{live}");
            assert_eq!(live["state"], "Active", "{live}");
            let pid = live["pid"].as_u64().unwrap();
            assert!(stderr.contains(&format!("owner PID: {pid}")), "{stderr}");
            assert!(stderr.contains(pool.mount.to_str().unwrap()), "{stderr}");
            let marker = pool.mount.join("still-mounted");
            fs::write(&marker, b"ok").unwrap();
            assert_eq!(fs::read(marker).unwrap(), b"ok");
            pool.export();
        } else {
            assert!(!pool.mount.exists());
            assert!(!Path::new("/run/tidefs/pools").join(&uuid).join("owner.json").exists());
        }
        let status = json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member));
        assert_eq!(status["pool_uuid"], guid, "{status}");
        assert_eq!(status["state"], "EXPORTED", "{status}");
        assert!(!Path::new("/run/tidefs/import").join(&uuid).exists());
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn create_mounts_and_unqualified_inventory_follows_live_owners() {
    // Never recursively delete the contents of a stuck test mount on failure.
    let work = tempfile::tempdir().unwrap().keep();
    {
        let mut a = Pool::new(&work, "a");
        let mut b = Pool::new(&work, "b");
        let offline = Pool::new(&work, "offline");
        assert_eq!(
            json(offline.create().arg("--no-mount"))["state"],
            "EXPORTED"
        );
        let refused = b
            .create()
            .arg("--mountpoint")
            .arg(&b.mount)
            .env_remove(KEY)
            .output()
            .unwrap();
        assert!(!refused.status.success(), "{refused:?}");
        assert!(!b.mount.exists());
        let scan = json(ctl().args(["pool", "scan", "--devices"]).arg(&b.member));
        assert_eq!(scan["devices"][0]["has_tidefs_label"], false);

        // A caller-owned path must survive refusal before any Pool member write.
        fs::create_dir(&a.mount).unwrap();
        let sentinel = a.mount.join("keep");
        fs::write(&sentinel, b"caller-owned content").unwrap();
        let digest = || {
            blake3::Hasher::new()
                .update_reader(File::open(&a.member).unwrap())
                .unwrap()
                .finalize()
        };
        let before = digest();
        let modified = a.member.metadata().unwrap().modified().unwrap();
        let run = |json: bool| {
            let mut command = a.create();
            command.arg("--zero").arg("--mountpoint").arg(&a.mount);
            if json {
                command.arg("--json");
            }
            command.output().unwrap()
        };
        let refused = run(true);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let report: Value = serde_json::from_slice(&refused.stdout).unwrap_or_else(|error| {
            panic!("expected a JSON mountpoint refusal ({error}): {refused:?}")
        });
        assert!(refused.stderr.is_empty(), "{refused:?}");
        let error = report["error"].as_str().unwrap();
        assert!(
            error.contains("create mountpoint") && error.contains(a.mount.to_str().unwrap()),
            "{report}"
        );
        assert_eq!(
            report,
            serde_json::json!({"ok": false, "created": false, "pool_name": a.name, "error": error})
        );
        let refused = run(false);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert_eq!(
            String::from_utf8_lossy(&refused.stderr),
            format!("tidefsctl pool create: {error}\n")
        );
        assert_eq!(digest(), before);
        assert_eq!(a.member.metadata().unwrap().modified().unwrap(), modified);
        assert_eq!(fs::read(&sentinel).unwrap(), b"caller-owned content");
        fs::remove_file(sentinel).unwrap();
        fs::remove_dir(&a.mount).unwrap();

        let created = json(a.create().arg("--mountpoint").arg(&a.mount));
        assert_eq!(created["state"], "ACTIVE");
        assert_eq!(created["mountpoint"], a.mount.to_str().unwrap());
        assert!(created["owner_pid"].as_u64().unwrap() > 0);
        let live = json(ctl().args(["pool", "status", &a.name]));
        let total = live["physical_capacity"]["total_bytes"].as_u64().unwrap();
        let stats = rustix::fs::statvfs(&a.mount).unwrap();
        assert_eq!(stats.f_blocks, total / stats.f_frsize);
        assert!(stats.f_bavail * stats.f_frsize > 64 << 20);
        let extent = File::create(a.mount.join("larger-than-old-limit")).unwrap();
        rustix::fs::fallocate(&extent, rustix::fs::FallocateFlags::empty(), 0, 80 << 20).unwrap();
        extent.sync_all().unwrap();
        assert_eq!(extent.metadata().unwrap().len(), 80 << 20);
        drop(extent);
        let created = json(&mut b.create());
        assert_eq!(created["state"], "ACTIVE");
        b.mount = PathBuf::from(created["mountpoint"].as_str().unwrap());
        assert!(b.mount.starts_with("/run/tidefs/automatic-mounts"));
        let file = File::create(a.mount.join("fixture")).unwrap();
        std::io::Write::write_all(&mut &file, b"persisted").unwrap();
        file.sync_all().unwrap();
        drop(file);
        let volume_created = json(ctl().args([
            "volume", "create", &format!("{}/vol", a.name), "--size", "1048576",
        ]));
        assert_eq!(volume_created["pool_name"], a.name, "{volume_created}");
        assert_eq!(volume_created["pool_uuid"], ready_pool_status(&a.name)["pool_uuid"], "{volume_created}");
        assert_eq!(volume_created["size"], 1048576, "{volume_created}");
        assert_eq!(volume_created["block_size"], 4096, "{volume_created}");
        let listed = json(ctl().args(["pool", "list"]));
        let status = json(ctl().args(["pool", "status"]));
        let dataset = json(ctl().args(["ds", "ls"]));
        for pool in [&a, &b] {
            let pool_status = ready_pool_status(&pool.name);
            let uuid = &pool_status["pool_uuid"];
            assert!(listed["pools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["pool_name"] == pool.name));
            assert!(status["pools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["pool_name"] == pool.name && row["status"]["owner_kind"] == "fuse"));
            assert!(dataset["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == pool.name && row["path"] == "" && &row["pool_uuid"] == uuid));
            let qualified = json(ctl().args(["filesystem", "list", "--pool", &pool.name]));
            assert_eq!(qualified["pool_name"], pool.name, "{qualified}");
            assert_eq!(&qualified["pool_uuid"], uuid, "{qualified}");
            assert!(qualified["items"].as_array().unwrap().iter()
                .any(|row| row["path"] == "" && row["type"] == "filesystem" && &row["pool_uuid"] == uuid));
        }
        assert!(dataset["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == format!("{}/vol", a.name) && row["id"] == volume_created["id"]));
        assert!(!listed["pools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["pool_name"] == offline.name));
        let volumes = json(ctl().args(["vol", "ls"]));
        assert!(volumes["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == format!("{}/vol", a.name)));
        a.export();
        let listed = json(ctl().args(["pool", "list"]));
        assert!(!listed["pools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["pool_name"] == a.name));
        let after = json(ctl().args(["dataset", "list"]));
        assert!(after["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["pool"] != a.name));
        a.mount_again(&[]);
        assert_eq!(fs::read(a.mount.join("fixture")).unwrap(), b"persisted");
        a.export();
        b.export();
    }
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_owner_process_label_names_the_pool() {
    let work = tempfile::tempdir().unwrap();
    let automatic = Pool::new(work.path(), "process-title-long");
    let created = json(automatic.create().arg("--mountpoint").arg(&automatic.mount));
    let pid = created["owner_pid"].as_u64().unwrap();
    let args = fs::read(format!("/proc/{pid}/cmdline")).unwrap();
    assert_eq!(
        args.split(|&byte| byte == 0).next().unwrap(),
        format!("tidefsd {}", automatic.name).as_bytes(),
    );
    assert_eq!(
        fs::read_to_string(format!("/proc/{pid}/comm")).unwrap(),
        format!("tidefsd {}\n", &automatic.name[..7]),
    );
    automatic.export();

    let mut manual = Pool::new(work.path(), "process-title-short");
    manual.name = format!("t{:06x}", std::process::id());
    json(manual.create().arg("--no-mount"));
    manual.mount_again(&[]);
    let pid = manual.child.as_ref().unwrap().id().to_string();
    let label = success(
        Command::new("ps")
            .args(["-p", &pid, "-o", "comm="])
            .output()
            .unwrap(),
    );
    assert_eq!(
        String::from_utf8(label).unwrap().trim(),
        format!("tidefsd {}", manual.name),
    );
    manual.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn automatic_mount_directory_survives_owner_loss_for_read_only_import() {
    use std::os::unix::process::ExitStatusExt;

    let work = tempfile::tempdir().unwrap();
    for (name, path) in [("direct", "data"), ("explicit-root", "root/data")] {
        let mut pool = Pool::new(work.path(), name);
        json(pool.create().arg("--no-mount"));
        pool.mount_again(&[]);
        let target = format!("{}/{path}", pool.name);
        let mount = pool.mount.join(path);
        let created = json(ctl().args(["filesystem", "create", &target]));
        assert_eq!(created["mountpoint"], mount.to_str().unwrap());

        // Do not sync the parent or cleanly export after the create reply.
        let mut owner = pool.child.take().unwrap();
        owner.kill().unwrap();
        assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
        for path in [&mount, &pool.mount] {
            success(Command::new("umount").arg(path).output().unwrap());
        }

        let before = blake3::hash(&fs::read(&pool.member).unwrap());
        pool.mount_again(&["--read-only"]);
        assert_eq!(
            json(ctl().args(["pool", "status", &pool.name]))["pid"],
            pool.child.as_ref().unwrap().id()
        );
        let listed = json(ctl().args(["dataset", "list", "--pool", &pool.name]));
        assert!(
            listed["items"].as_array().unwrap().iter().any(|row| {
                row["name"] == target && row["mountpoint"] == mount.to_str().unwrap()
            }),
            "{listed}"
        );
        assert_eq!(
            File::create(mount.join("must-not-write"))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
        pool.export();
        assert!(pool.child.take().unwrap().wait().unwrap().success());
        assert_eq!(blake3::hash(&fs::read(&pool.member).unwrap()), before);
    }
}

struct TestTmpfs<'a>(&'a Path);

impl<'a> TestTmpfs<'a> {
    fn mount(path: &'a Path, size: &str) -> Self {
        success(
            Command::new("mount")
                .args(["-t", "tmpfs", "-o", &format!("size={size}"), "tmpfs"])
                .arg(path)
                .output()
                .unwrap(),
        );
        Self(path)
    }
}

impl Drop for TestTmpfs<'_> {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg(self.0).output();
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn automatic_child_mount_refuses_a_duplicate_before_preparing_directories() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "duplicate-auto-child");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let nested = format!("{}/root/data", pool.name);
    let original = json(ctl().args(["filesystem", "create", &nested, "--no-mount"]));
    let namespace = pool.mount.join("root");
    assert!(!namespace.exists(), "unmounted create prepared {namespace:?}");

    let refusal = ctl().args(["filesystem", "create", &nested, "--json"]).output().unwrap();
    assert_eq!(refusal.status.code(), Some(1), "{refusal:?}");
    assert!(refusal.stderr.is_empty(), "{refusal:?}");
    let report: Value = serde_json::from_slice(&refusal.stdout).unwrap();
    assert!(report["error"].as_str().unwrap().contains("object 'root/data' already exists in the catalog"), "{report}");
    assert!(!namespace.exists(), "duplicate create prepared {namespace:?}");

    let child = format!("{}/data", pool.name);
    let created = json(ctl().args(["filesystem", "create", &child]));
    assert_eq!(created["mountpoint"], serde_json::json!(pool.mount.join("data")), "{created}");
    assert_ne!(created["id"], original["id"], "{created}");
    let catalog = json(ctl().args(["filesystem", "list", "--pool", &pool.name]));
    let row = catalog["items"].as_array().unwrap().iter()
        .find(|row| row["name"] == nested).unwrap_or_else(|| panic!("{catalog}"));
    assert_eq!(row["id"], original["id"], "{row}");
    assert!(row["mountpoint"].is_null(), "{row}");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_dataset_creation_reserves_only_the_exact_pool_root() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "nested-root");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let target = |path| format!("{}/{path}", pool.name);
    let root = pool.mount.join("pool-root-file");
    fs::write(&root, b"canonical root").unwrap();
    File::open(&root).unwrap().sync_all().unwrap();
    let root_id = json(ctl().args(["filesystem", "get", &pool.name, "identity.guid"]));
    let canonical = target("root");
    for args in [
        ["filesystem", "create", &canonical, "--no-mount", "--json"],
        ["volume", "create", &canonical, "--size=4MiB", "--json"],
    ] {
        let out = ctl().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(report["error"].as_str().unwrap().contains("root"), "{report}");
    }
    assert!(!pool.mount.join("root").exists());

    let parent = target("parent");
    let block_parent = target("block-parent");
    json(ctl().args(["filesystem", "create", &parent]));
    json(ctl().args(["filesystem", "create", &block_parent, "--no-mount"]));
    let filesystem = target("parent/root");
    let volume = target("block-parent/root");
    let mount = pool.mount.join("parent/root");
    let created = json(ctl().args(["filesystem", "create", &filesystem]));
    assert_eq!(created["name"], "parent/root", "{created}");
    assert_eq!(created["mountpoint"], serde_json::json!(&mount), "{created}");
    let block = json(ctl().args(["volume", "create", &volume, "--size", "4MiB"]));
    assert_eq!(block["name"], "block-parent/root", "{block}");
    let file = mount.join("data");
    fs::write(&file, b"nested filesystem").unwrap();
    File::open(&file).unwrap().sync_all().unwrap();
    pool.export();

    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&file).unwrap(), b"nested filesystem");
    assert_eq!(fs::read(&root).unwrap(), b"canonical root");
    for (kind, target, id) in [
        ("filesystem", pool.name.as_str(), &root_id["value"]),
        ("filesystem", filesystem.as_str(), &created["id"]),
        ("volume", volume.as_str(), &block["id"]),
    ] {
        assert_eq!(json(ctl().args([kind, "get", target, "identity.guid"]))["value"], *id);
    }
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn automatic_child_mount_refuses_a_covered_parent_before_create() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "covered-auto-child");
    let ancestor = work.path().join("ancestor");
    pool.mount = ancestor.join("root");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let root_file = pool.mount.join("file");
    fs::write(&root_file, b"TideFS contents").unwrap();
    File::open(&root_file).unwrap().sync_all().unwrap();
    let target = format!("{}/child", pool.name);
    let child = pool.mount.join("child");
    let create = || {
        let mut command = ctl();
        command.args(["filesystem", "create", &target]);
        command
    };

    let cover = TestTmpfs::mount(&ancestor, "1m");
    fs::create_dir(&pool.mount).unwrap();
    fs::write(&root_file, b"host contents").unwrap();
    let refusal = create().arg("--json").output().unwrap();
    // Uncover even on regression: export can then retire the captured mounts.
    let touched_cover = child.exists();
    if touched_cover {
        // The old implementation may have attached a child to tmpfs.
        let _ = Command::new("umount").arg(&child).output();
    }
    assert_eq!(fs::read(&root_file).unwrap(), b"host contents");
    drop(cover);
    assert_eq!(refusal.status.code(), Some(1), "automatic child create used a covered parent: {refusal:?}");
    assert!(refusal.stderr.is_empty(), "{refusal:?}");
    let report: Value = serde_json::from_slice(&refusal.stdout).unwrap();
    assert!(report["error"].as_str().unwrap().contains("parent filesystem 'root' is no longer mounted"), "{report}");
    assert!(!touched_cover && !child.exists(), "refused create touched a mount directory");
    let catalog = json(ctl().args(["filesystem", "list", "--pool", &pool.name]));
    assert!(catalog["items"].as_array().unwrap().iter().all(|row| row["name"] != target), "{catalog}");
    assert_eq!(fs::read(&root_file).unwrap(), b"TideFS contents");

    let created = json(&mut create());
    assert_eq!(created["mountpoint"], serde_json::json!(&child), "{created}");
    fs::write(child.join("payload"), b"new child").unwrap();
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(child.join("payload")).unwrap(), b"new child");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, /dev/full, mount permissions, and writable TideFS runtime directories"]
fn live_pool_export_preserves_the_outcome_when_json_stdout_fails() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "export-output");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let owner = ready_pool_status(&pool.name);
    let uuid = owner["pool_uuid"].as_str().unwrap();
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let before = fs::read(&claim).unwrap();
    let file = pool.mount.join("file");
    fs::write(&file, b"synced before export").unwrap();
    let held = File::open(&file).unwrap();
    held.sync_all().unwrap();
    let export = || ctl().args(["pool", "export", &pool.name, "--json"]).stdout(Stdio::from(
        File::options().write(true).open("/dev/full").unwrap(),
    )).output().unwrap();

    let refused = export();
    let completed = {
        drop(held);
        assert_eq!(fs::read(&claim).unwrap(), before);
        assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);
        export()
    };
    let status = json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member));
    assert_eq!(status["state"], "EXPORTED", "{status}");
    assert!(!claim.exists());
    assert!(!file.exists());

    for (out, outcome) in [(refused, "export refused"), (completed, "export completed")] {
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "live Pool export stdout failure: {error}");
        assert!(error.contains("failed to write live Pool export JSON to stdout"), "{error}");
        assert!(error.contains(&pool.name) && error.contains(uuid) && error.contains(outcome), "{error}");
        assert!(!error.contains("panicked"), "{error}");
        if outcome == "export refused" {
            assert!(error.contains("Device or resource busy"), "{error}");
        }
    }
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(file).unwrap(), b"synced before export");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_pool_export_reports_mounts_drained_before_a_busy_sibling() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "partial-export-drain");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    for name in ["busy", "first-to-close"] {
        let target = format!("{}/{name}", pool.name);
        json(ctl().args(["filesystem", "create", &target]));
        let file = pool.mount.join(name).join("file");
        fs::write(&file, name).unwrap();
        File::open(file).unwrap().sync_all().unwrap();
        File::open(pool.mount.join(name)).unwrap().sync_all().unwrap();
    }
    let owner = ready_pool_status(&pool.name);
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let before = fs::read(&claim).unwrap();
    let busy_mount = pool.mount.join("busy");
    let busy_file = busy_mount.join("file");
    let closed_file = pool.mount.join("first-to-close/file");
    let held = File::open(&busy_file).unwrap();

    let output = ctl().args(["pool", "export", &pool.name, "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["operation"], "export", "{report}");
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("shutdown_completed").is_none(), "{report}");
    let message = report["error"].as_str().unwrap();
    assert!(message.contains(busy_mount.to_str().unwrap()) && message.to_ascii_lowercase().contains("busy"), "{report}");
    assert!(!closed_file.exists(), "export had not already drained the other mount: {report}");
    assert_eq!(fs::read(&busy_file).unwrap(), b"busy");
    assert_eq!(fs::read(&claim).unwrap(), before);
    assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);
    assert!(message.contains("removed 1 filesystem mount from the owner's registry") && message.contains("shutdown was not requested"),
        "export hid partial filesystem drain: {report}");

    let retry = ctl().args(["pool", "export", &pool.name, "--json"]).output().unwrap();
    assert_eq!(retry.status.code(), Some(1), "{retry:?}");
    let report: Value = serde_json::from_slice(&retry.stdout).unwrap();
    let message = report["error"].as_str().unwrap();
    assert!(message.contains(busy_mount.to_str().unwrap()) && !message.contains("owner's registry"), "{report}");

    drop(held);
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(busy_file).unwrap(), b"busy");
    assert_eq!(fs::read(closed_file).unwrap(), b"first-to-close");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_export_leaves_siblings_mounted_when_an_unmanaged_child_is_present() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "export-submount");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    for path in ["early", "early/managed", "later"] {
        let name = format!("{}/{path}", pool.name);
        json(ctl().args(["filesystem", "create", &name]));
    }
    let blocked = pool.mount.join("early/host");
    let paths = [
        pool.mount.join("later/file"),
        pool.mount.join("early/managed/file"),
    ];
    let marker = b"synced TideFS contents";
    for path in &paths {
        fs::write(path, marker).unwrap();
        File::open(path).unwrap().sync_all().unwrap();
        File::open(path.parent().unwrap()).unwrap().sync_all().unwrap();
    }
    fs::create_dir(&blocked).unwrap();
    let mounted = TestTmpfs::mount(&blocked, "1m");
    fs::write(blocked.join("anchor"), b"host-owned").unwrap();
    let refusal = ctl().args(["pool", "export", &pool.name, "--json"]).output().unwrap();
    assert_eq!(refusal.status.code(), Some(1), "{refusal:?}");
    assert!(refusal.stderr.is_empty(), "{refusal:?}");
    let report: Value = serde_json::from_slice(&refusal.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["operation"], "export", "{report}");
    assert!(report.get("shutdown_completed").is_none(), "{report}");
    for path in &paths {
        let contents = fs::read(path)
            .unwrap_or_else(|e| panic!("{}: {e}; {refusal:?}", path.display()));
        assert_eq!(contents, marker);
    }
    let error = report["error"].as_str().unwrap();
    assert!(
        error.contains("unmanaged mount") && error.contains(blocked.to_str().unwrap()),
        "{error}"
    );
    assert_eq!(fs::read(blocked.join("anchor")).unwrap(), b"host-owned");
    assert_eq!(
        json(ctl().args(["pool", "status", &pool.name]))["pid"],
        pool.child.as_ref().unwrap().id()
    );

    drop(mounted);
    assert!(!blocked.join("anchor").exists());
    let pid = pool.child.as_ref().unwrap().id();
    let kernel = ctl().args(["pool", "export", &pool.name, "--owner", "kernel", "--force", "--json"])
        .output().unwrap();
    assert_eq!(kernel.status.code(), Some(1), "{kernel:?}");
    assert!(kernel.stderr.is_empty(), "{kernel:?}");
    let report: Value = serde_json::from_slice(&kernel.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["operation"], "export", "{report}");
    assert!(report["error"].as_str().unwrap().contains("kernel Pool export does not accept"), "{report}");
    assert_eq!(ready_pool_status(&pool.name)["pid"], pid);

    let report = json(ctl().args(["pool", "export", &pool.name, "--devices"]).arg(&pool.member));
    assert_eq!(report["pid"], pid, "{report}");
    assert_eq!(report["state"], "Exported", "{report}");
    assert_eq!(report["shutdown_completed"], true, "{report}");
    assert!(paths.iter().all(|path| !path.exists()), "{paths:?}");
    pool.mount_again(&["--read-only"]);
    for path in paths {
        assert_eq!(fs::read(path).unwrap(), marker);
    }
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_device_removal_requires_an_uncovered_writable_root() {
    use std::os::unix::fs::FileExt;
    use tidefs_types_pool_label_core::POOL_LABEL_SIZE;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "covered-removal-root");
    let parent = work.path().join("parent");
    pool.mount = parent.join("root");
    let peer = work.path().join("survivor.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    json(pool.create().arg(&peer).args(["--no-mount", "--redundancy", "replicated=1"]));
    pool.mount_again_on(&[], &[&peer]);

    let payload = pool.mount.join("file");
    let bytes = b"synced TideFS contents before member removal";
    fs::write(&payload, bytes).unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let owner = ready_pool_status(&pool.name);
    assert_eq!(owner["members_present"], 2, "{owner}");
    let labels = || [&pool.member, &peer].map(|path| {
        let member = File::open(path).unwrap();
        [0, member.metadata().unwrap().len() - POOL_LABEL_SIZE as u64].map(|offset| {
            let mut label = vec![0; POOL_LABEL_SIZE];
            member.read_exact_at(&mut label, offset).unwrap();
            label
        })
    });
    let remove = || ctl().args(["device", "remove", &pool.name]).arg(&pool.member).output().unwrap();
    let before = labels();
    let cover = TestTmpfs::mount(&parent, "1m");
    assert!(!payload.exists(), "parent cover did not hide the root");
    let refused = remove();
    assert_eq!(refused.status.code(), Some(1), "removal admitted a covered root: {refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(error.contains("removal needs the live writable root"), "{refused:?}");
    assert!(labels() == before, "refused removal changed a member label");
    assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);

    drop(cover);
    assert_eq!(fs::read(&payload).unwrap(), bytes);
    assert!(String::from_utf8_lossy(&success(remove())).contains("durable survivor topology commit"));
    let status = ready_pool_status(&pool.name);
    assert_eq!(status["pid"], owner["pid"], "{status}");
    assert_eq!(status["members_present"], 1, "{status}");
    pool.export();
    pool.member = peer;
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(payload).unwrap(), bytes);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_topology_edits_refuse_a_covered_direct_primary() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "covered-direct-topology");
    let parent = work.path().join("parent");
    pool.mount = parent.join("direct");
    json(pool.create().arg("--no-mount"));
    let named = format!("{}/named", pool.name);
    json(ctl().args(["filesystem", "create", &named, "--devices"]).arg(&pool.member));
    pool.mount_dataset_again(Some("named"), &[], &[]);
    let payload = pool.mount.join("file");
    fs::write(&payload, b"direct mounted filesystem").unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let owner = ready_pool_status(&pool.name);
    let absent = work.path().join("not-a-member.img");
    let candidate = work.path().join("candidate.img");
    let remove = || ctl().args(["device", "remove", &pool.name]).arg(&absent).output().unwrap();
    let replace = || ctl().args(["device", "replace", &pool.name]).arg(&absent).arg(&candidate).output().unwrap();
    let repair = || ctl().args(["pool", "repair", &pool.name]).output().unwrap();
    let refusal = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{reason}: {output:?}");
    };
    let cover = TestTmpfs::mount(&parent, "1m");
    assert!(!payload.exists(), "parent cover did not hide the direct mount");
    refusal(remove(), "device removal requires a visible direct filesystem mount");
    refusal(replace(), "device replacement requires a visible direct filesystem mount");
    refusal(repair(), "repair requires a visible direct filesystem mount");
    assert_repair_admission_refusal(&pool.name, &owner, "visible-direct-mount-required", "requires a visible direct filesystem mount");
    let covered = ready_pool_status(&pool.name);
    assert_eq!(covered["pid"], owner["pid"], "{covered}");
    assert_eq!(covered["members"], owner["members"], "{covered}");
    assert!(!candidate.exists());

    drop(cover);
    assert_eq!(fs::read(payload).unwrap(), b"direct mounted filesystem");
    refusal(remove(), "mounted pool owner could not remove");
    refusal(replace(), "the old device path is not an exact current Pool member");
    let output = ctl().args(["pool", "repair", &pool.name, "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["refusal"]["code"], "no-repair-needed", "{report}");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, mount permissions, and writable TideFS runtime directories"]
fn live_topology_edits_refuse_a_direct_primary_after_a_failed_child_close() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "direct-topology-failed-close");
    json(pool.create().arg("--no-mount"));
    for dataset in ["primary", "child"] {
        let target = format!("{}/{dataset}", pool.name);
        json(ctl().args(["filesystem", "create", &target, "--devices"]).arg(&pool.member));
    }
    pool.mount_dataset_again(Some("primary"), &[], &[]);
    let payload = pool.mount.join("file");
    fs::write(&payload, b"direct primary data").unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    let child = work.path().join("child");
    fs::create_dir(&child).unwrap();
    let target = format!("{}/child", pool.name);
    json(ctl().args(["filesystem", "mount", &target]).arg(&child));
    let owner = ready_pool_status(&pool.name);

    let device = success(Command::new("findmnt")
        .args(["-nr", "-o", "MAJ:MIN,FSTYPE", "--mountpoint"])
        .arg(&child).output().unwrap());
    let (device, kind) = std::str::from_utf8(&device).unwrap().trim().split_once(' ').unwrap();
    assert!(kind == "fuse" || kind.starts_with("fuse."));
    let minor: u32 = device.strip_prefix("0:").unwrap().parse().unwrap();
    fs::write(format!("/sys/fs/fuse/connections/{minor}/abort"), b"1").unwrap();
    let close = ctl().args(["filesystem", "unmount", &target]).output().unwrap();
    assert_eq!(close.status.code(), Some(1), "{close:?}");
    let abort = std::io::Error::from_raw_os_error(libc::ECONNABORTED).to_string();
    let close = String::from_utf8(close.stderr).unwrap();
    assert!(close.contains("close filesystem 'child': FUSE carrier:") && close.contains(&abort), "{close}");

    let absent = work.path().join("not-a-member.img");
    let candidate = work.path().join("candidate.img");
    for (operation, output) in [
        ("device removal", ctl().args(["device", "remove", &pool.name]).arg(&absent).output().unwrap()),
        ("device replacement", ctl().args(["device", "replace", &pool.name]).arg(&absent).arg(&candidate).output().unwrap()),
        ("repair", ctl().args(["pool", "repair", &pool.name]).output().unwrap()),
    ] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(&format!("{operation} requires all filesystems to close cleanly")),
            "topology request bypassed the recorded child close failure: {error}");
        assert!(error.contains(&abort), "{error}");
    }
    assert_repair_admission_refusal(&pool.name, &owner, "filesystem-close-failed", &abort);
    let after = ready_pool_status(&pool.name);
    assert_eq!(after["pid"], owner["pid"], "{after}");
    assert_eq!(after["members"], owner["members"], "{after}");
    assert_eq!(fs::read(payload).unwrap(), b"direct primary data");
    assert!(!candidate.exists());
    let export = ctl().args(["pool", "export", &pool.name]).output().unwrap();
    assert_eq!(export.status.code(), Some(1), "{export:?}");
    assert!(String::from_utf8_lossy(&export.stderr).contains("Pool label export withheld"), "{export:?}");
}

#[test]
#[cfg(feature = "block-volume")]
#[ignore = "requires FUSE and ublk safe stop on an isolated Linux guest"]
fn live_topology_edits_require_block_detach_from_a_direct_primary() {
    use std::os::unix::fs::FileExt;

    struct Attachment(Child);
    impl Drop for Attachment {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "direct-topology-block");
    json(pool.create().arg("--no-mount"));
    let primary = format!("{}/primary", pool.name);
    json(ctl().args(["filesystem", "create", &primary, "--devices"]).arg(&pool.member));
    pool.mount_dataset_again(Some("primary"), &[], &[]);
    let target = format!("{}/disk", pool.name);
    json(ctl().args(["volume", "create", &target, "--size", "16MiB"]));
    let attach_log = work.path().join("attach.log");
    let log = File::create(&attach_log).unwrap();
    let mut attach = Attachment(ctl().args(["volume", "attach", &target, "--queue-depth", "8"])
        .stdout(Stdio::from(log.try_clone().unwrap())).stderr(Stdio::from(log)).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(12);
    let (owner, device) = loop {
        let status = ready_pool_status(&pool.name);
        if let Some(device) = status["block_attachments"].as_array().unwrap().iter()
            .find(|row| row["volume"] == "disk").and_then(|row| row["device"].as_str())
        {
            if Path::new(device).exists() {
                let device = PathBuf::from(device);
                break (status, device);
            }
        }
        assert!(attach.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "{}\n{}", fs::read_to_string(&attach_log).unwrap(), fs::read_to_string(work.path().join("remount.log")).unwrap());
        thread::sleep(Duration::from_millis(50));
    };

    let disk = fs::OpenOptions::new().read(true).write(true).open(&device).unwrap();
    let bytes = [0x73; 4096];
    disk.write_all_at(&bytes, 0).unwrap();
    disk.sync_all().unwrap();
    let absent = work.path().join("not-a-member.img");
    let candidate = work.path().join("candidate.img");
    let remove = || ctl().args(["device", "remove", &pool.name]).arg(&absent).output().unwrap();
    let replace = || ctl().args(["device", "replace", &pool.name]).arg(&absent).arg(&candidate).output().unwrap();
    let repair = || ctl().args(["pool", "repair", &pool.name]).output().unwrap();
    let refusal = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{reason}: {output:?}");
    };
    for (operation, output) in [("device removal", remove()), ("device replacement", replace()), ("repair", repair())] {
        refusal(output, &format!("{operation} requires all block attachments to be closed cleanly"));
    }
    assert_repair_admission_refusal(&pool.name, &owner, "block-attachments-not-quiescent", "requires all block attachments to be closed cleanly");
    let mut readback = [0; 4096];
    disk.read_exact_at(&mut readback, 0).unwrap();
    assert_eq!(readback, bytes);
    drop(disk);
    success(ctl().args(["volume", "detach", &target]).output().unwrap());
    assert!(attach.0.wait().unwrap().success());
    assert!(!device.exists());
    let after = ready_pool_status(&pool.name);
    assert_eq!(after["pid"], owner["pid"], "{after}");
    assert_eq!(after["members"], owner["members"], "{after}");
    assert!(after["block_attachments"].as_array().unwrap().is_empty(), "{after}");
    refusal(remove(), "mounted pool owner could not remove");
    refusal(replace(), "the old device path is not an exact current Pool member");
    let output = ctl().args(["pool", "repair", &pool.name, "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["refusal"]["code"], "no-repair-needed", "{report}");
    assert!(!candidate.exists());
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_export_leaves_siblings_mounted_when_the_direct_primary_is_detached() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "export-detached-primary");
    json(pool.create().arg("--no-mount"));
    for dataset in ["primary", "sibling"] {
        let target = format!("{}/{dataset}", pool.name);
        json(ctl().args(["filesystem", "create", &target, "--devices"]).arg(&pool.member));
    }
    pool.mount_dataset_again(Some("primary"), &[], &[]);
    let sibling = work.path().join("sibling");
    fs::create_dir(&sibling).unwrap();
    let sibling_target = format!("{}/sibling", pool.name);
    json(ctl().args(["filesystem", "mount", &sibling_target]).arg(&sibling));

    let primary_file = pool.mount.join("file");
    let sibling_file = sibling.join("file");
    fs::write(&primary_file, b"primary content").unwrap();
    fs::write(&sibling_file, b"sibling content").unwrap();
    let held = File::open(&primary_file).unwrap();
    held.sync_all().unwrap();
    File::open(&sibling_file).unwrap().sync_all().unwrap();

    success(Command::new("umount").arg("--lazy").arg(&pool.mount).output().unwrap());
    assert!(!primary_file.exists());
    let refusal = ctl().args(["pool", "export", &pool.name, "--json"]).output().unwrap();
    assert_eq!(refusal.status.code(), Some(1), "{refusal:?}");
    assert_eq!(fs::read(&sibling_file).unwrap_or_else(|error| {
        panic!("export detached the visible sibling: {error}; {refusal:?}")
    }), b"sibling content");
    assert!(refusal.stderr.is_empty(), "{refusal:?}");
    let report: Value = serde_json::from_slice(&refusal.stdout).unwrap();
    assert!(report["error"].as_str().unwrap().contains("not a single visible FUSE mount"), "{report}");
    assert!(report.get("shutdown_completed").is_none(), "{report}");
    assert_eq!(ready_pool_status(&pool.name)["pid"], pool.child.as_ref().unwrap().id());

    // The direct primary owns shutdown once its last reference closes.
    drop(held);
    let deadline = Instant::now() + Duration::from_secs(8);
    let owner = pool.child.as_mut().unwrap();
    loop {
        if let Some(exit) = owner.try_wait().unwrap() {
            assert!(exit.success(), "{}", fs::read_to_string(work.path().join("remount.log")).unwrap());
            break;
        }
        assert!(Instant::now() < deadline, "owner did not stop after the primary drained");
        thread::sleep(Duration::from_millis(25));
    }
    pool.mount_dataset_again(Some("primary"), &["--read-only"], &[]);
    assert_eq!(fs::read(&primary_file).unwrap(), b"primary content");
    json(ctl().args(["filesystem", "mount", &sibling_target]).arg(&sibling));
    assert_eq!(fs::read(&sibling_file).unwrap(), b"sibling content");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_export_leaves_siblings_mounted_when_an_ancestor_covers_a_mount() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "export-covered-parent");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let parent = work.path().join("parent");
    let explicit = parent.join("explicit");
    fs::create_dir_all(&explicit).unwrap();
    let early = format!("{}/early", pool.name);
    let late = format!("{}/late", pool.name);
    json(ctl().args(["filesystem", "create", &early, "--no-mount"]));
    json(ctl().args(["filesystem", "mount", &early]).arg(&explicit));
    json(ctl().args(["filesystem", "create", &late]));

    let sibling_file = pool.mount.join("late/file");
    let explicit_file = explicit.join("file");
    for (path, contents) in [(&sibling_file, b"late"), (&explicit_file, b"seed")] {
        fs::write(path, contents).unwrap();
        File::open(path).unwrap().sync_all().unwrap();
        File::open(path.parent().unwrap()).unwrap().sync_all().unwrap();
    }

    let cover = TestTmpfs::mount(&parent, "1m");
    fs::create_dir(&explicit).unwrap();
    fs::write(&explicit_file, b"host-owned").unwrap();
    let refused = ctl().args(["pool", "export", &pool.name, "--json"]).output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(fs::read(&sibling_file).unwrap_or_else(|error| {
        panic!("export detached the visible sibling: {error}; {refused:?}")
    }), b"late");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("shutdown_completed").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("hidden by an ancestor mount") && error.contains(explicit.to_str().unwrap()), "{error}");
    assert_eq!(ready_pool_status(&pool.name)["pid"], pool.child.as_ref().unwrap().id());
    assert_eq!(fs::read(&explicit_file).unwrap(), b"host-owned");

    drop(cover);
    assert_eq!(fs::read(&explicit_file).unwrap(), b"seed");
    let exported = json(ctl().args(["pool", "export", &pool.name]));
    assert_eq!(exported["shutdown_completed"], true, "{exported}");
    pool.mount_again(&["--read-only"]);
    json(ctl().args(["filesystem", "mount", &early]).arg(&explicit));
    assert_eq!(fs::read(sibling_file).unwrap(), b"late");
    assert_eq!(fs::read(explicit_file).unwrap(), b"seed");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn pool_export_leaves_siblings_mounted_when_an_explicit_path_is_replaced() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "export-replaced-path");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let explicit = work.path().join("explicit");
    fs::create_dir(&explicit).unwrap();
    let early = format!("{}/early", pool.name);
    let late = format!("{}/late", pool.name);
    json(ctl().args(["filesystem", "create", &early, "--no-mount"]));
    json(ctl().args(["filesystem", "mount", &early]).arg(&explicit));
    json(ctl().args(["filesystem", "create", &late]));

    let sibling_file = pool.mount.join("late/file");
    let explicit_file = explicit.join("file");
    for (path, bytes) in [(&sibling_file, b"late"), (&explicit_file, b"seed")] {
        fs::write(path, bytes).unwrap();
        File::open(path).unwrap().sync_all().unwrap();
        File::open(path.parent().unwrap()).unwrap().sync_all().unwrap();
    }
    success(Command::new("umount").arg(&explicit).output().unwrap());
    // Outside the Pool root: this is a path replacement, not a submount.
    let replacement = TestTmpfs::mount(&explicit, "1m");
    let anchor = explicit.join("anchor");
    fs::write(&anchor, b"host-owned").unwrap();

    let refusal = ctl().args(["pool", "export", &pool.name]).output().unwrap();
    assert!(!refusal.status.success(), "{refusal:?}");
    let contents = fs::read(&sibling_file)
        .unwrap_or_else(|e| panic!("{}: {e}; {refusal:?}", sibling_file.display()));
    assert_eq!(contents, b"late");
    let error = String::from_utf8_lossy(&refusal.stderr);
    assert!(
        error.contains("was replaced") && error.contains(explicit.to_str().unwrap()),
        "{error}"
    );
    assert_eq!(fs::read(&anchor).unwrap(), b"host-owned");
    assert_eq!(
        json(ctl().args(["pool", "status", &pool.name]))["pid"],
        pool.child.as_ref().unwrap().id()
    );

    drop(replacement);
    assert!(!anchor.exists());
    pool.export();
    pool.mount_again(&["--read-only"]);
    json(ctl().args(["filesystem", "mount", &early]).arg(&explicit));
    assert_eq!(fs::read(sibling_file).unwrap(), b"late");
    assert_eq!(fs::read(explicit_file).unwrap(), b"seed");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn writable_import_persists_recreated_automatic_mount_directories() {
    use std::os::unix::process::ExitStatusExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "restore-dirs");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let old_name = format!("{}/old", pool.name);
    let new_name = format!("{}/root/renamed", pool.name);
    let created = json(ctl().args(["filesystem", "create", &old_name]));
    let old_mount = pool.mount.join("old");
    let file = old_mount.join("file");
    fs::write(&file, b"named filesystem contents").unwrap();
    File::open(&file).unwrap().sync_all().unwrap();
    File::open(&old_mount).unwrap().sync_all().unwrap();
    json(ctl().args(["filesystem", "umount", &old_name]));
    success(
        ctl()
            .args(["filesystem", "rename", &old_name, &new_name])
            .output()
            .unwrap(),
    );
    assert!(!pool.mount.join("root").exists());
    pool.export();

    let mount = pool.mount.join("root/renamed");
    pool.mount_again(&[]);
    // Both directory edges were just recreated. No client sync or export.
    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    for path in [&mount, &pool.mount] {
        success(Command::new("umount").arg(path).output().unwrap());
    }

    let before = blake3::hash(&fs::read(&pool.member).unwrap());
    pool.mount_again(&["--read-only"]);
    let listed = json(ctl().args(["dataset", "list", "--pool", &pool.name]));
    assert!(
        listed["items"].as_array().unwrap().iter().any(|row| {
            row["name"] == new_name
                && row["id"] == created["id"]
                && row["mountpoint"] == mount.to_str().unwrap()
        }),
        "{listed}"
    );
    assert_eq!(
        fs::read(mount.join("file")).unwrap(),
        b"named filesystem contents"
    );
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());
    assert_eq!(blake3::hash(&fs::read(&pool.member).unwrap()), before);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn read_only_import_reports_how_to_attach_a_renamed_filesystem() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "renamed-readonly");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let old_name = format!("{}/old", pool.name);
    let new_name = format!("{}/renamed", pool.name);
    let created = json(ctl().args(["filesystem", "create", &old_name]));
    let old_mount = pool.mount.join("old");
    let file = old_mount.join("file");
    fs::write(&file, b"named filesystem contents").unwrap();
    File::open(&file).unwrap().sync_all().unwrap();
    File::open(&old_mount).unwrap().sync_all().unwrap();
    json(ctl().args(["filesystem", "umount", &old_name]));
    success(
        ctl()
            .args(["filesystem", "rename", &old_name, &new_name])
            .output()
            .unwrap(),
    );
    assert!(!pool.mount.join("renamed").exists());
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    let digest = || blake3::hash(&fs::read(&pool.member).unwrap());
    let before = digest();
    let refusal = ctl()
        .args(["pool", "import", &pool.name, "--read-only", "--mountpoint"])
        .arg(&pool.mount)
        .arg("--devices")
        .arg(&pool.member)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&refusal.stderr);
    assert!(!refusal.status.success(), "{refusal:?}");
    let (_, log) = error.rsplit_once("; log: ").expect("owner startup log");
    let error = fs::read_to_string(log.trim()).unwrap();
    assert!(
        error.contains(&new_name) && error.contains("automatic mount directory"),
        "{error}"
    );
    assert!(
        error.contains("--read-only --no-mount") && error.contains("filesystem mount"),
        "{error}"
    );
    assert_eq!(digest(), before);

    let explicit = work.path().join("explicit");
    fs::create_dir(&explicit).unwrap();
    json(ctl()
        .args(["pool", "import", &pool.name, "--read-only", "--no-mount", "--devices"])
        .arg(&pool.member));
    json(ctl().args(["filesystem", "mount", &new_name]).arg(&explicit));
    let listed = json(ctl().args(["dataset", "list", "--pool", &pool.name]));
    assert!(
        listed["items"].as_array().unwrap().iter().any(|row| {
            row["name"] == new_name
                && row["id"] == created["id"]
                && row["mountpoint"] == explicit.to_str().unwrap()
        }),
        "{listed}"
    );
    assert_eq!(
        fs::read(explicit.join("file")).unwrap(),
        b"named filesystem contents"
    );
    assert_eq!(
        File::create(explicit.join("must-not-write"))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EROFS)
    );
    pool.export();
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn dataset_names_preserve_exact_children_and_expose_the_pool_root() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "names");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let uuid = ready_pool_status(&pool.name)["pool_uuid"].clone();
    let child = format!("{}/root/abc", pool.name);
    let created = json(ctl().args(["filesystem", "create", &child]));
    assert_eq!(created["pool_name"], pool.name, "{created}");
    assert_eq!(created["pool_uuid"], uuid, "{created}");
    assert_eq!(created["name"], "root/abc", "{created}");
    let mount = PathBuf::from(created["mountpoint"].as_str().expect("mounted on create"));
    assert_eq!(mount, pool.mount.join("root/abc"));
    let nested = format!("{}/root/abc/nested", pool.name);
    let nested_mount = mount.join("nested");
    let created_nested = json(ctl().args(["filesystem", "create", &nested]));
    assert_eq!(created_nested["mountpoint"], nested_mount.to_str().unwrap());
    let listed = json(ctl().args(["dataset", "list", "--pool", &pool.name]));
    let rows = listed["items"].as_array().unwrap();
    let fresh = rows
        .iter()
        .find(|row| row["path"] == "root/abc/nested")
        .unwrap();
    assert_eq!(fresh["used"], 0, "{fresh}");
    assert!(fresh["available"].as_u64().unwrap() > 0, "{fresh}");
    let nested_marker = nested_mount.join("nested.txt");
    fs::write(&nested_marker, b"nested").unwrap();
    File::open(&nested_marker).unwrap().sync_all().unwrap();

    let marker = mount.join("child.txt");
    fs::write(&marker, b"independent child").unwrap();
    File::open(&marker).unwrap().sync_all().unwrap();
    assert!(!pool.mount.join("child.txt").exists());
    assert_eq!(fs::read(&marker).unwrap(), b"independent child");
    for path in ["abc", "root/abc/grandchild"] {
        let target = format!("{}/{path}", pool.name);
        let unmounted = json(ctl().args(["filesystem", "create", &target, "--no-mount"]));
        assert_eq!(unmounted["pool_uuid"], uuid, "{unmounted}");
        assert_eq!(unmounted["name"], path, "{unmounted}");
        assert!(unmounted["mountpoint"].is_null());
    }
    let root = json(ctl().args(["filesystem", "get", &pool.name, "access.readonly"]));
    assert_eq!(root["pool_uuid"], uuid, "{root}");
    assert_eq!(root["pool_name"], pool.name, "{root}");
    assert_eq!(root["name"], "root", "{root}");
    let properties = json(ctl().args(["filesystem", "get", &nested, "all"]));
    assert_eq!(properties["pool_uuid"], uuid, "{properties}");
    assert_eq!(properties["name"], "root/abc/nested", "{properties}");
    assert!(properties["items"].as_array().unwrap().iter()
        .any(|row| row["property"] == "access.readonly"), "{properties}");
    let verify_names = |pool: &Pool, devices: bool| {
        let mut command = ctl();
        command.args(["dataset", "list", "--pool", &pool.name]);
        if devices {
            command.arg("--devices").arg(&pool.member);
        }
        let listed = json(&mut command);
        let rows = listed["items"].as_array().unwrap();
        assert_eq!(rows.len(), 5, "{listed}");
        for path in [
            "",
            "abc",
            "root/abc",
            "root/abc/grandchild",
            "root/abc/nested",
        ] {
            let expected = if path.is_empty() {
                pool.name.clone()
            } else {
                format!("{}/{path}", pool.name)
            };
            assert!(
                rows.iter()
                    .any(|row| row["name"] == expected && row["path"] == path),
                "{listed}"
            );
        }
        assert!(
            rows.iter()
                .any(|row| row["path"] == "abc" && row["mountpoint"].is_null()),
            "{listed}"
        );
        if !devices {
            for (relative, mountpoint) in [("root/abc", &mount), ("root/abc/nested", &nested_mount)]
            {
                let row = rows.iter().find(|row| row["path"] == relative).unwrap();
                assert_eq!(row["mountpoint"], mountpoint.to_str().unwrap());
                assert!(row["used"].as_u64().unwrap() > 0, "{row}");
                let stats = rustix::fs::statvfs(mountpoint).unwrap();
                assert_eq!(row["available"], stats.f_frsize * stats.f_bavail, "{row}");
            }
        }
    };
    verify_names(&pool, false);
    let occupied = pool.mount.join("occupied");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("keep"), b"ordinary data").unwrap();
    let refused = ctl()
        .args(["filesystem", "create", &format!("{}/occupied", pool.name)])
        .output()
        .unwrap();
    assert!(
        !refused.status.success()
            && String::from_utf8_lossy(&refused.stderr).contains("empty directory"),
        "{refused:?}"
    );
    assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"ordinary data");
    let manual = work.path().join("manual");
    fs::create_dir(&manual).unwrap();
    let mounted = success(
        ctl()
            .args(["fs", "mount", &format!("{}/abc", pool.name)])
            .arg(&manual)
            .output()
            .unwrap(),
    );
    assert!(String::from_utf8_lossy(&mounted).contains(manual.to_str().unwrap()));
    let manual_marker = manual.join("manual.txt");
    fs::write(&manual_marker, b"another child").unwrap();
    File::open(&manual_marker).unwrap().sync_all().unwrap();
    assert!(!mount.join("manual.txt").exists());
    pool.export();
    assert!(!marker.exists());
    assert!(!manual_marker.exists());
    verify_names(&pool, true);
    pool.mount_again(&[]);
    verify_names(&pool, false);
    assert_eq!(fs::read(&marker).unwrap(), b"independent child");
    assert_eq!(fs::read(&nested_marker).unwrap(), b"nested");
    assert!(!manual_marker.exists());
    pool.export();
    pool.mount_dataset_again(Some("root/abc"), &[], &[]);
    assert_eq!(
        fs::read(pool.mount.join("child.txt")).unwrap(),
        b"independent child"
    );
    let listed = json(ctl().args(["dataset", "list", "--pool", &pool.name]));
    let rows = listed["items"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["path"] == "root/abc"
                && row["mountpoint"] == pool.mount.to_str().unwrap()),
        "{listed}"
    );
    assert!(
        rows.iter()
            .any(|row| row["path"] == "abc" && row["mountpoint"].is_null()),
        "{listed}"
    );
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn list_props_selects_root_and_nested_filesystem_live_and_offline() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "props");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let parent = format!("{}/parent", pool.name);
    let child = format!("{parent}/child");
    let renamed = format!("{parent}/renamed");
    for (name, args) in [
        (&parent, &[][..]),
        (&child, &["--property", "access.readonly=on"][..]),
    ] {
        success(
            ctl()
                .args(["ds", "mk", "fs", name, "--no-mount"])
                .args(args)
                .output()
                .unwrap(),
        );
    }

    let refusal = ctl()
        .args(["fs", "rename", &child, "other-pool/renamed"])
        .output()
        .unwrap();
    assert!(!refusal.status.success());
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("same pool"));
    success(
        ctl()
            .args(["fs", "rename", &child, &renamed])
            .output()
            .unwrap(),
    );
    success(
        ctl()
            .args(["fs", "set-strategy", &pool.name, "--list"])
            .output()
            .unwrap(),
    );

    let check = |target: &str, offline: bool, expect_local: bool| {
        let mut command = ctl();
        command.args(["fs", "list-props", target, "--family", "access"]);
        if offline {
            command.arg("--devices").arg(&pool.member);
        }
        let listed = String::from_utf8(success(command.output().unwrap())).unwrap();
        let row = listed
            .lines()
            .find(|line| line.starts_with("access.readonly"))
            .unwrap_or_else(|| panic!("access.readonly missing: {listed}"));
        assert_eq!(
            row.split_whitespace().last(),
            Some(if expect_local { "local" } else { "default" }),
            "{row}"
        );
        assert_eq!(
            row.split_whitespace().nth(1),
            Some(if expect_local { "on" } else { "off" }),
            "{row}"
        );
    };
    check(&pool.name, false, false);
    check(&renamed, false, true);
    pool.export();
    check(&pool.name, true, false);
    check(&renamed, true, true);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_filesystem_properties_use_the_selected_named_root() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "named-properties");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let target = format!("{}/selected", pool.name);
    let sibling = format!("{}/sibling", pool.name);
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&pool.member).env("TMPDIR", work.path());
        command
    };
    json(&mut offline(&[
        "filesystem",
        "create",
        &target,
        "--property",
        "access.readonly=on",
    ]));
    json(&mut offline(&["filesystem", "create", &sibling]));
    let property = "access.readonly";
    let get = |name: &str| offline(&["filesystem", "get", name, property]);
    let list = || offline(&["filesystem", "list-props", &target, "--family", "access"]);
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    let blocked = work.path().join("blocked");
    File::create_new(&blocked).unwrap();
    assert_dataset_metadata_refusal(|| get(&target), "filesystem get", &blocked, &uuid);
    assert_eq!(digest(), before);
    let row = json(&mut get(&target));
    assert_eq!(row["name"], "selected");
    assert_eq!(row["value"], true);
    assert_eq!(row["source"], "local");
    assert_eq!(json(&mut get(&sibling))["value"], false);
    let rows = String::from_utf8(success(list().output().unwrap())).unwrap();
    let row = rows
        .lines()
        .find(|line| line.starts_with(property))
        .unwrap();
    assert_eq!(row.split_whitespace().nth(1), Some("on"));
    assert_eq!(row.split_whitespace().last(), Some("local"));

    for output in [
        get(&pool.name).output().unwrap(),
        get(&target).env(KEY, "43".repeat(32)).output().unwrap(),
    ] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
    }
    for (key, reason) in [
        (None, "root authentication key is required"),
        (Some("not-a-key"), "must be 64 lowercase or uppercase hex characters"),
    ] {
        let get_with_key = || {
            let mut command = get(&target);
            match key {
                Some(key) => { command.env(KEY, key); }
                None => { command.env_remove(KEY); }
            }
            command
        };
        let output = get_with_key().arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("expected a JSON key refusal: {error}: {output:?}"));
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["command"], "filesystem get", "{report}");
        assert_eq!(report["operation"], "get", "{report}");
        let diagnostic = report["error"].as_str().unwrap();
        assert!(diagnostic.contains(reason) && diagnostic.contains(KEY), "{report}");
        assert!(!diagnostic.contains("not-a-key"), "{report}");
        let text = get_with_key().output().unwrap();
        assert_eq!(text.status.code(), Some(1), "{text:?}");
        assert!(text.stdout.is_empty(), "{text:?}");
        assert_eq!(String::from_utf8_lossy(&text.stderr).trim_end(), diagnostic);
    }
    let members = std::slice::from_ref(&pool.member);
    let config = tidefs_pool_scan::PoolAssembler::assemble(
        &tidefs_pool_scan::scan_labels(members).unwrap(),
        None,
    )
    .unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |_| {
            for output in [get(&target).output().unwrap(), list().output().unwrap()] {
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("no reachable live owner interface"),
                    "{output:?}"
                );
            }
        },
    )
    .unwrap();
    assert_eq!(json(&mut get(&target))["value"], true);
    assert_eq!(digest(), before);
}

fn assert_dataset_metadata_refusal(
    command: impl Fn() -> Command, surface: &str, blocked: &Path, pool_uuid: &str,
) {
    let claim = Path::new("/run/tidefs/import").join(pool_uuid);
    let metadata = blocked.join("tidefs-offline-pools").join(pool_uuid);
    assert!(!claim.exists(), "{}", claim.display());
    for machine in [true, false] {
        let output = command().env("TMPDIR", blocked).args(machine.then_some("--json"))
            .output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = if machine {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            let operation = surface.split_once(' ').unwrap().1;
            let error = report["error"].as_str().unwrap();
            assert_eq!(report, serde_json::json!({
                "ok": false, "command": surface, "operation": operation, "error": error,
            }));
            error.to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(error.starts_with(&format!("tidefsctl {surface}: ")), "{error}");
            error
        };
        assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
        assert!(error.contains(metadata.to_str().unwrap()), "{error}");
        assert!(!claim.exists(), "{error}");
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_filesystem_set_updates_a_named_only_pool_without_bootstrapping_root() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "named-set");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let target = format!("{}/selected", pool.name);
    let sibling = format!("{}/sibling", pool.name);
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&pool.member).env("TMPDIR", work.path());
        command
    };
    for path in [&target, &sibling] {
        json(&mut offline(&["filesystem", "create", path]));
    }
    let get = |path: &str| offline(&["filesystem", "get", path, "access.atime"]);
    let set = || offline(&["filesystem", "set", &target, "access.atime=off"]);
    assert_eq!(json(&mut get(&target))["value"], true);
    assert_eq!(json(&mut get(&sibling))["value"], true);
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    let blocked = work.path().join("blocked");
    File::create_new(&blocked).unwrap();
    assert_dataset_metadata_refusal(set, "filesystem set", &blocked, &uuid);
    assert_eq!(digest(), before);
    assert_eq!(json(&mut get(&target))["value"], true);
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |_| {
            let output = set().output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("no reachable live owner interface"),
                "{output:?}"
            );
        },
    )
    .unwrap();
    let wrong_key = set().env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
    assert_eq!(digest(), before);

    let result = json(&mut set());
    assert_eq!(result["name"], "selected");
    assert_eq!(result["value"], false);
    assert_eq!(json(&mut get(&target))["value"], false);
    assert_eq!(json(&mut get(&sibling))["value"], true);
    assert_eq!(
        json(&mut offline(&["pool", "status", &pool.name]))["state"],
        "EXPORTED"
    );
    let after = digest();
    let root = get(&pool.name).output().unwrap();
    assert_eq!(root.status.code(), Some(1), "{root:?}");
    assert!(
        String::from_utf8_lossy(&root.stderr)
            .contains("read-only open requires an existing canonical filesystem root"),
        "{root:?}"
    );
    assert_eq!(digest(), after);
}

#[test]
fn offline_filesystem_set_skips_only_unchanged_local_overrides() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "property-noop");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let parent = format!("{}/parent", pool.name);
    let child = format!("{parent}/child");
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&pool.member);
        command
    };
    for name in [&parent, &child] {
        json(&mut offline(&["filesystem", "create", name]));
    }
    let property = "access.atime";
    let get = || json(&mut offline(&["filesystem", "get", &child, property]));
    let set = |value: &str| json(&mut offline(&["filesystem", "set", &child, value]));
    let member_state = || {
        let file = File::open(&pool.member).unwrap();
        let mtime = file.metadata().unwrap().modified().unwrap();
        (blake3::Hasher::new().update_reader(file).unwrap().finalize(), mtime)
    };
    assert_eq!(get()["source"], "default");
    let unchanged = member_state();
    assert_eq!(set("access.atime=-")["clear"], true);
    assert_eq!(member_state(), unchanged, "clearing a missing override must not write");

    json(&mut offline(&["filesystem", "set", &parent, "access.atime=off"]));
    let inherited = get();
    assert_eq!(inherited["value"], false);
    assert!(inherited["source"].as_str().unwrap().starts_with("inherited"));
    assert_eq!(set("access.atime=off")["value"], false);
    assert_eq!(get()["source"], "local");
    let unchanged = member_state();
    assert_eq!(set("access.atime=off")["value"], false);
    assert_eq!(member_state(), unchanged, "setting the same local override must not write");
    assert_eq!(set("access.atime=-")["clear"], true);
    assert_eq!(get(), inherited);
    assert_eq!(json(&mut offline(&["pool", "status", &pool.name]))["state"], "EXPORTED");
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_volume_properties_need_no_filesystem_root() {
    let work = tempfile::tempdir().unwrap();
    let blocked = work.path().join("blocked");
    File::create_new(&blocked).unwrap();
    for mirrored in [false, true] {
        let pool = Pool::new(work.path(), if mirrored { "volume-props-mirror" } else { "volume-props" });
        let peer = work.path().join("volume-props-peer.img");
        let mut members = vec![pool.member.as_path()];
        let mut create = pool.create();
        if mirrored {
            File::create(&peer).unwrap().set_len(256 << 20).unwrap();
            members.push(&peer);
            create.arg(&peer).args(["--redundancy", "replicated=2"]);
        }
        let pool_created = json(create.arg("--no-mount"));
        assert_eq!(pool_created["state"], "EXPORTED");
        let uuid = pool_created["pool_guid"].as_str().unwrap().replace('-', "");
        let name = format!("{}/data", pool.name);
        let missing = format!("{}/missing", pool.name);
        let offline = |args: &[&str]| {
            let mut command = ctl();
            command.args(args).arg("--devices").args(&members).env("TMPDIR", work.path());
            command
        };
        let created = json(&mut offline(&["volume", "create", &name, "--size", "8MiB"]));
        let digest = || members.iter().map(|member| {
            blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
        }).collect::<Vec<_>>();
        let before = digest();
        let get_capacity = || {
            let mut command = offline(&["volume", "get", &name, "space.capacity"]);
            command.env_remove(KEY);
            command
        };
        assert_dataset_metadata_refusal(get_capacity, "volume get", &blocked, &uuid);
        assert_eq!(digest(), before);
        let capacity = json(&mut get_capacity());
        assert_eq!(capacity["value"], 8 << 20);
        assert_eq!(capacity["source"], "offline-root");
        let block = json(offline(&["volume", "get", &name, "layout.blocksize"]).env_remove(KEY));
        assert_eq!(block["value"], created["block_size"]);
        let listed = success(offline(&["--units", "raw", "volume", "list-props", &name, "--family", "layout"])
            .env_remove(KEY).output().unwrap());
        let text = String::from_utf8(listed).unwrap();
        let row: Vec<_> = text.lines().find(|line| line.starts_with("layout.blocksize")).unwrap().split_whitespace().collect();
        assert_eq!(row[1], created["block_size"].as_u64().unwrap().to_string());
        let refused = offline(&["volume", "get", &missing, "all", "--json"]).env_remove(KEY).output().unwrap();
        assert!(!refused.status.success(), "{refused:?}");
        if mirrored {
            let refused = ctl().args(["volume", "get", &name, "all", "--devices"])
                .arg(&pool.member).output().unwrap();
            assert!(!refused.status.success(), "{refused:?}");
        }
        assert_eq!(digest(), before);
        assert_eq!(json(&mut offline(&["pool", "status", &pool.name]))["state"], "EXPORTED");
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn ordinary_volume_snapshot_create_respects_readonly_source() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "readonly-volume-snapshot");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let volume = format!("{}/data", pool.name);
    let snapshot = format!("{volume}@saved");
    let offline = |args: &[&str], member: &Path| {
        ctl()
            .args(args)
            .arg("--devices")
            .arg(member)
            .output()
            .unwrap()
    };
    success(offline(
        &["volume", "create", &volume, "--size", "8MiB"],
        &pool.member,
    ));
    // Seed a mounted owner for the live half without attaching the volume.
    success(offline(
        &["filesystem", "create", &pool.name, "--no-mount"],
        &pool.member,
    ));
    success(offline(
        &["volume", "set", &volume, "access.readonly=on"],
        &pool.member,
    ));

    let fingerprint = |member: &Path| {
        (
            fs::metadata(member).unwrap().modified().unwrap(),
            blake3::Hasher::new()
                .update_reader(File::open(member).unwrap())
                .unwrap()
                .finalize(),
        )
    };
    let refuse = |output: Output, carrier| {
        assert_eq!(output.status.code(), Some(1), "{carrier}: {output:?}");
        assert!(output.stdout.is_empty(), "{carrier}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("volume is read-only"),
            "{carrier}: {output:?}"
        );
    };
    let before = fingerprint(&pool.member);
    refuse(
        offline(&["snapshot", "create", &snapshot], &pool.member),
        "offline snapshot",
    );
    assert_eq!(fingerprint(&pool.member), before);

    pool.mount_again(&[]);
    refuse(
        ctl()
            .args(["snapshot", "create", &snapshot])
            .output()
            .unwrap(),
        "live snapshot",
    );
    let missing = ctl()
        .args(["snapshot", "get", &snapshot, "all", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    pool.export();

    success(offline(
        &["volume", "set", &volume, "access.readonly=off"],
        &pool.member,
    ));
    success(offline(&["snapshot", "create", &snapshot], &pool.member));
    let report = offline(
        &["snapshot", "get", &snapshot, "space.capacity", "--json"],
        &pool.member,
    );
    let created: Value = serde_json::from_slice(&success(report)).unwrap();
    assert_eq!(created["value"], 8 << 20);
}

#[test]
fn offline_volume_resize_refuses_voter_bound_volume_before_writes() {
    check_offline_voter_bound_volume_edit(VolumeAuthorityEdit::Resize);
}

#[test]
fn offline_volume_destroy_reports_voter_authority_without_writes() {
    check_offline_voter_bound_volume_edit(VolumeAuthorityEdit::Destroy);
}

#[test]
fn offline_volume_clone_delete_reports_voter_authority_without_writes() {
    check_offline_voter_bound_volume_edit(VolumeAuthorityEdit::DeleteClone);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VolumeAuthorityEdit {
    Resize,
    Destroy,
    DeleteClone,
}

fn check_offline_voter_bound_volume_edit(edit: VolumeAuthorityEdit) {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "bound-volume-edit");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let target = |name| format!("{}/{name}", pool.name);
    let offline = |args: &[&str]| {
        ctl()
            .args(args)
            .arg("--devices")
            .arg(&pool.member)
            .output()
            .unwrap()
    };
    let origin = target("origin@saved");
    if edit == VolumeAuthorityEdit::DeleteClone {
        success(offline(&[
            "volume",
            "create",
            &target("origin"),
            "--size",
            "4MiB",
        ]));
        success(offline(&["snapshot", "create", &origin]));
    }
    for name in ["bound", "local"].map(target) {
        if edit == VolumeAuthorityEdit::DeleteClone {
            success(offline(&["snapshot", "clone", "create", &name, &origin]));
        } else {
            success(offline(&["volume", "create", &name, "--size", "4MiB"]));
        }
    }
    let metadata = work.path().join("runtime");
    fs::create_dir(&metadata).unwrap();
    let members = std::slice::from_ref(&pool.member);
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::replicated(1);
    let journal = [42; 32];
    let original = {
        let mut runtime =
            PoolRuntime::open_block_devices(&metadata, members, &pool.name, policy, &options)
                .unwrap();
        let id = runtime.dataset_catalog().lookup("bound").unwrap();
        let reference = *runtime.dataset_root(id).unwrap();
        runtime
            .bind_replicated_volume("bound", *id.as_bytes(), reference.digest, journal)
            .unwrap();
        reference
    };
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&watch, &pool.member, WatchFlags::MODIFY).unwrap();
    let bound = target("bound");
    let attempts = match edit {
        VolumeAuthorityEdit::Destroy => vec![
            offline(&["volume", "destroy", &bound]),
            offline(&["volume", "destroy", &bound, "--force"]),
        ],
        VolumeAuthorityEdit::Resize => ["2MiB", "8MiB"]
            .map(|size| offline(&["volume", "resize", &bound, "--size", size]))
            .into(),
        VolumeAuthorityEdit::DeleteClone => vec![offline(&["snapshot", "clone", "delete", &bound])],
    };
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    assert!(
        matches!(
            inotify::Reader::new(&watch, &mut buffer).next(),
            Err(rustix::io::Errno::WOULDBLOCK)
        ),
        "refused volume edit wrote the Pool member"
    );
    for output in attempts {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("replicated volume requires the voter quorum"),
            "{output:?}"
        );
    }

    let local = target("local");
    match edit {
        VolumeAuthorityEdit::Destroy => {
            success(offline(&["volume", "destroy", &local]));
        }
        VolumeAuthorityEdit::Resize => {
            success(offline(&["volume", "resize", &local, "--size", "8MiB"]));
        }
        VolumeAuthorityEdit::DeleteClone => {
            success(offline(&["snapshot", "clone", "delete", &local]));
            success(offline(&["snapshot", "clone", "promote", &bound]));
        }
    }
    let runtime =
        PoolRuntime::open_block_devices_read_only(&metadata, members, &pool.name, policy, &options)
            .unwrap();
    assert_eq!(runtime.dataset_root(original.dataset_id), Some(&original));
    assert_eq!(
        runtime
            .replicated_volume_journal("bound", *original.dataset_id.as_bytes(), original.digest)
            .unwrap(),
        Some(journal)
    );
    match edit {
        VolumeAuthorityEdit::Destroy => assert!(!runtime.dataset_catalog().contains("local")),
        VolumeAuthorityEdit::Resize => assert_eq!(
            runtime
                .open_volume("local")
                .unwrap()
                .geometry()
                .capacity_bytes,
            8 << 20
        ),
        VolumeAuthorityEdit::DeleteClone => {
            assert!(!runtime.dataset_catalog().contains("local"));
            assert_eq!(runtime.dataset_catalog().lineage_parent("bound"), Ok(None));
            assert!(runtime.volume_snapshot_summary_at("origin@saved").is_ok());
        }
    }
}

#[test]
fn offline_volume_growth_refuses_an_unreadable_map_before_writes() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use std::os::unix::fs::FileExt;
    use tidefs_local_object_store::constants::{RECORD_HEADER_LEN, RECORD_MAGIC_BYTES};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "unreadable-growth-map");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let target = format!("{}/vol", pool.name);
    let offline = |args: &[&str]| {
        ctl()
            .args(args)
            .arg("--devices")
            .arg(&pool.member)
            .output()
            .unwrap()
    };
    success(offline(&["volume", "create", &target, "--size", "4MiB"]));
    let metadata = work.path().join("runtime");
    fs::create_dir(&metadata).unwrap();
    let members = std::slice::from_ref(&pool.member);
    let options = StoreOptions::default();
    let policy = PoolRedundancyPolicy::replicated(1);
    let payload = [0x6a; 4096];
    let original = {
        let mut runtime =
            PoolRuntime::open_block_devices(&metadata, members, &pool.name, policy, &options)
                .unwrap();
        let id = runtime.dataset_catalog().lookup("vol").unwrap();
        let mut volume = runtime.open_volume("vol").unwrap();
        volume.write_blocks(&runtime, 0, &payload).unwrap();
        volume.flush(&mut runtime).unwrap();
        *runtime.dataset_root(id).unwrap()
    };

    // This fixture writes one map node: the first block of a 4 MiB volume.
    let at = {
        let image = fs::read(&pool.member).unwrap();
        let mut offsets = image.windows(8).enumerate().filter_map(|(at, bytes)| {
            (bytes == b"TFSVMAP1"
                && at >= RECORD_HEADER_LEN
                && &image[at - RECORD_HEADER_LEN..at - RECORD_HEADER_LEN + 8]
                    == &RECORD_MAGIC_BYTES)
                .then_some(at)
        });
        let at = offsets.next().expect("volume map node");
        assert!(offsets.next().is_none(), "ambiguous map fixture");
        at as u64
    };
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(b"!", at).unwrap();
    raw.sync_all().unwrap();
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&watch, &pool.member, WatchFlags::MODIFY).unwrap();
    let grow = |size| offline(&["volume", "resize", &target, "--size", size]);
    let sizes = ["8MiB", "260MiB"];
    let attempts = sizes.map(grow);
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    let no_write = matches!(
        inotify::Reader::new(&watch, &mut buffer).next(),
        Err(rustix::io::Errno::WOULDBLOCK)
    );
    raw.write_all_at(b"T", at).unwrap();
    raw.sync_all().unwrap();
    for (size, output) in sizes.into_iter().zip(attempts) {
        assert_eq!(
            output.status.code(),
            Some(1),
            "{size}: growth published with an unreadable map: {output:?}"
        );
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("referenced immutable object is missing"),
            "{output:?}"
        );
    }
    assert!(no_write, "refused growth wrote the Pool member");

    let inspect = || {
        PoolRuntime::open_block_devices_read_only(&metadata, members, &pool.name, policy, &options)
            .unwrap()
    };
    assert_eq!(inspect().dataset_root(original.dataset_id), Some(&original));
    success(grow("260MiB"));
    let runtime = inspect();
    let volume = runtime.open_volume("vol").unwrap();
    assert_eq!(volume.geometry().capacity_bytes, 260 << 20);
    assert_eq!(volume.read_blocks(&runtime, 0, 1).unwrap(), payload);
    assert_eq!(
        volume.read_blocks(&runtime, (260 << 8) - 1, 1).unwrap(),
        [0; 4096]
    );
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn live_volume_destroy_receipt_names_the_removed_volume_and_preserves_its_sibling() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "volume-delete-receipt");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let volume = format!("{}/vol", pool.name);
    let sibling = format!("{}/sibling", pool.name);
    let created = json(ctl().args(["volume", "create", &volume, "--size", "4MiB"]));
    let wanted = json(ctl().args(["volume", "create", &sibling, "--size", "4MiB"]));
    let receipt = json(ctl().args(["volume", "destroy", &volume]));
    assert_eq!(receipt["pool_uuid"], created["pool_uuid"], "{receipt}");
    assert_eq!(receipt["pool_name"], pool.name, "{receipt}");
    assert_eq!(receipt["name"], "vol", "{receipt}");
    assert_eq!(receipt["id"], created["id"], "{receipt}");
    assert_eq!(receipt["destroyed_entries"], 1, "{receipt}");
    assert_eq!(receipt["reclaim"]["secure_erasure"], false, "{receipt}");
    let verify = |offline| {
        let mut cmd = ctl();
        cmd.args(["dataset", "list", "--pool", &pool.name]);
        if offline {
            cmd.arg("--devices").arg(&pool.member);
        }
        let report = json(&mut cmd);
        let rows = report["items"].as_array().unwrap();
        assert!(!rows.iter().any(|row| row["name"] == volume), "{report}");
        assert!(rows.iter().any(|row| row["name"] == sibling), "{report}");
        let mut get = ctl();
        get.args(["volume", "get", &sibling, "identity.guid"]);
        if offline {
            get.arg("--devices").arg(&pool.member);
        }
        assert_eq!(json(&mut get)["value"], wanted["id"]);
    };
    verify(false);
    pool.export();
    verify(true);
}

#[test]
#[ignore = "requires /dev/fuse, /dev/full, mount permissions, and writable TideFS runtime directories"]
fn live_dataset_destroy_preserves_outcomes_when_json_stdout_fails() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "destroy-output");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let target = |name| format!("{}/{name}", pool.name);
    let (filesystem, volume, sibling) = (target("fs"), target("vol"), target("sibling"));
    let fs_created = json(ctl().args(["filesystem", "create", &filesystem]));
    let vol_created = json(ctl().args(["volume", "create", &volume, "--size", "4MiB"]));
    let intact = json(ctl().args(["volume", "create", &sibling, "--size", "4MiB"]));
    let owner = ready_pool_status(&pool.name);
    let destroy = |kind, target| {
        let full = File::options().write(true).open("/dev/full").unwrap();
        ctl().args([kind, "destroy", target, "--json"]).stdout(Stdio::from(full)).output().unwrap()
    };

    let path = pool.mount.join("fs").join("file");
    fs::write(&path, b"mounted filesystem must survive refusal").unwrap();
    let ordinary_refusal = ctl().args(["filesystem", "destroy", &filesystem, "--json"]).output().unwrap();
    assert_eq!(ordinary_refusal.status.code(), Some(1), "{ordinary_refusal:?}");
    let refusal: Value = serde_json::from_slice(&ordinary_refusal.stdout).unwrap();
    let reason = refusal["error"].as_str().unwrap();
    assert!(reason.contains("mount"), "{refusal}");
    let refused = destroy("filesystem", &filesystem);
    assert_eq!(fs::read(path).unwrap(), b"mounted filesystem must survive refusal");
    json(ctl().args(["filesystem", "umount", &filesystem]));
    let fs_deleted = destroy("filesystem", &filesystem);
    let vol_deleted = destroy("volume", &volume);

    for offline in [false, true] {
        let mut inventory = ctl();
        inventory.args(["dataset", "list", "--pool", &pool.name]);
        if offline {
            pool.export();
            inventory.arg("--devices").arg(&pool.member);
        } else {
            assert_eq!(ready_pool_status(&pool.name)["pid"], owner["pid"]);
        }
        let report = json(&mut inventory);
        let rows = report["items"].as_array().unwrap();
        assert!(!rows.iter().any(|row| row["name"] == filesystem || row["name"] == volume), "{report}");
        assert!(rows.iter().any(|row| row["name"] == sibling), "{report}");
        let mut get = ctl();
        get.args(["volume", "get", &sibling, "identity.guid"]);
        if offline {
            get.arg("--devices").arg(&pool.member);
        }
        assert_eq!(json(&mut get)["value"], intact["id"]);
    }

    for (out, target, detail, deleted) in [
        (refused, &filesystem, reason, false),
        (fs_deleted, &filesystem, fs_created["id"].as_str().unwrap(), true),
        (vol_deleted, &volume, vol_created["id"].as_str().unwrap(), true),
    ] {
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "live dataset destroy stdout failure: {error}");
        assert!(error.contains("failed to write live dataset destroy JSON to stdout"), "{error}");
        assert!(error.contains(target.as_str()) && error.contains(detail), "{error}");
        assert_eq!(error.contains("logically destroyed"), deleted, "{error}");
        assert!(!error.contains("panicked"), "{error}");
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn ordinary_volume_resize_respects_readonly_source() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "readonly-volume-resize");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let volume = format!("{}/data", pool.name);
    let offline = |args: &[&str], member: &Path| {
        ctl().args(args).arg("--devices").arg(member).output().unwrap()
    };
    success(offline(&["volume", "create", &volume, "--size", "8MiB"], &pool.member));
    // Seed a filesystem for the live-owner half without attaching the volume.
    success(offline(&["filesystem", "create", &pool.name, "--no-mount"], &pool.member));
    success(offline(&["volume", "set", &volume, "access.readonly=on"], &pool.member));

    let fingerprint = |member: &Path| {
        (fs::metadata(member).unwrap().modified().unwrap(),
         blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize())
    };
    let refuse = |output: Output, carrier| {
        assert_eq!(output.status.code(), Some(1), "{carrier}: {output:?}");
        assert!(output.stdout.is_empty(), "{carrier}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("volume is read-only"), "{carrier}: {output:?}");
    };
    let before = fingerprint(&pool.member);
    let shrink = ["volume", "resize", &volume, "--size", "4MiB"];
    let grow = ["volume", "resize", &volume, "--size", "16MiB"];
    refuse(offline(&shrink, &pool.member), "offline resize");
    refuse(offline(&grow, &pool.member), "offline growth");
    assert_eq!(fingerprint(&pool.member), before);

    pool.mount_again(&[]);
    refuse(ctl().args(shrink).output().unwrap(), "live resize");
    let report = json(ctl().args(["volume", "get", &volume, "space.capacity"]));
    assert_eq!(report["value"], 8 << 20, "{report}");
    assert_eq!(report["pool_uuid"], ready_pool_status(&pool.name)["pool_uuid"], "{report}");
    assert_eq!(report["pool_name"], pool.name, "{report}");
    assert_eq!(report["type"], "volume", "{report}");
    pool.export();

    success(offline(&["volume", "set", &volume, "access.readonly=off"], &pool.member));
    success(offline(&shrink, &pool.member));
    let report = offline(&["volume", "get", &volume, "space.capacity", "--json"], &pool.member);
    let resized: Value = serde_json::from_slice(&success(report)).unwrap();
    assert_eq!(resized["value"], 4 << 20);
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn ordinary_volume_rollback_respects_readonly_source() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "readonly-volume-rollback");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let volume = format!("{}/data", pool.name);
    let target = format!("{volume}@saved");
    success(ctl().args(["volume", "create", &volume, "--size", "4MiB"]).output().unwrap());
    success(ctl().args(["snapshot", "create", &target]).output().unwrap());
    let resized = json(ctl().args(["volume", "resize", &volume, "--size", "8MiB"]));
    assert_eq!(resized["pool_uuid"], ready_pool_status(&pool.name)["pool_uuid"], "{resized}");
    assert_eq!(resized["pool_name"], pool.name, "{resized}");
    assert_eq!(resized["name"], "data", "{resized}");
    assert_eq!(resized["size"], 8 << 20, "{resized}");
    assert_eq!(resized["block_size"], 4096, "{resized}");
    pool.export();

    let offline = |args: &[&str], member: &Path| ctl().args(args).arg("--devices").arg(member).output().unwrap();
    success(offline(&["volume", "set", &volume, "access.readonly=on"], &pool.member));
    let fingerprint = |member: &Path| {
        (fs::metadata(member).unwrap().modified().unwrap(),
         blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize())
    };
    let refuse = |output: Output, carrier| {
        assert_eq!(output.status.code(), Some(1), "{carrier}: {output:?}");
        assert!(output.stdout.is_empty(), "{carrier}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("source volume is read-only"), "{carrier}: {output:?}");
    };
    let before = fingerprint(&pool.member);
    refuse(offline(&["snapshot", "rollback", &target], &pool.member), "offline rollback");
    assert_eq!(fingerprint(&pool.member), before);

    pool.mount_again(&[]);
    refuse(ctl().args(["snapshot", "rollback", &target]).output().unwrap(), "live rollback");
    assert_eq!(json(ctl().args(["volume", "get", &volume, "space.capacity"]))["value"], 8 << 20);
    pool.export();
    success(offline(&["volume", "set", &volume, "access.readonly=off"], &pool.member));
    success(offline(&["snapshot", "rollback", &target], &pool.member));
    let report = offline(&["volume", "get", &volume, "space.capacity", "--json"], &pool.member);
    let restored: Value = serde_json::from_slice(&success(report)).unwrap();
    assert_eq!(restored["value"], 4 << 20);
}

#[test]
fn qualified_userspace_commands_accept_the_full_pool_label_name() {
    use tidefs_types_pool_label_core::POOL_NAME_MAX;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "qualified-name");
    pool.name = format!(
        "{}{}",
        pool.name,
        "p".repeat(POOL_NAME_MAX - pool.name.len())
    );
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["pool_name"], pool.name, "{created}");
    let volume = format!("{}/data", pool.name);
    let snapshot = format!("{volume}@saved");
    let explicit = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&pool.member);
        command
    };
    let output = explicit(&["volume", "create", &volume, "--size", "1MiB", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "a name stored exactly in the Pool label must select it: {output:?}"
    );
    success(
        explicit(&["snapshot", "create", &snapshot])
            .output()
            .unwrap(),
    );
    let report = json(&mut explicit(&[
        "snapshot",
        "get",
        &snapshot,
        "space.capacity",
    ]));
    assert_eq!(report["value"], 1 << 20, "{report}");
    let status = json(&mut explicit(&["pool", "status", &pool.name]));
    assert_eq!(status["pool_uuid"], created["pool_guid"], "{status}");
    assert_eq!(status["state"], "EXPORTED", "{status}");

    let overlong = format!("{}p/data", pool.name);
    let before = pool.member.metadata().unwrap().modified().unwrap();
    let refused = explicit(&["volume", "create", &overlong, "--size", "1MiB", "--json"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .contains("pool name exceeds 255 bytes"),
        "{report}"
    );
    assert_eq!(pool.member.metadata().unwrap().modified().unwrap(), before);
}

#[test]
fn offline_volume_clone_resolves_both_operands_before_activation() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "clone-create-admission");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let volume = format!("{}/source", pool.name);
    let snapshot = format!("{volume}@base");
    let missing = format!("{volume}@missing");
    let clone = format!("{}/copy", pool.name);
    let nested = format!("{volume}/nested");
    let offline = |args: &[&str]| {
        ctl().args(args).arg("--devices").arg(&pool.member).output().unwrap()
    };
    success(offline(&["volume", "create", &volume, "--size", "1MiB"]));
    success(offline(&["snapshot", "create", &snapshot]));
    let create = |target, source| offline(&["snapshot", "clone", "create", target, source]);
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize()
    };
    let before = digest();
    let modified = fs::metadata(&pool.member).unwrap().modified().unwrap();
    for (out, reason) in [
        (create(&clone, &missing), "not found"),
        (create(&volume, &snapshot), "target already exists"),
        (create(&nested, &snapshot), "parent dataset is not a filesystem"),
    ] {
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(reason), "{out:?}");
    }
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), config.pool_uuid,
        |_| {
            let out = create(&clone, &snapshot);
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            assert!(out.stdout.is_empty(), "{out:?}");
        },
    ).unwrap();
    assert_eq!(digest(), before);
    assert_eq!(fs::metadata(&pool.member).unwrap().modified().unwrap(), modified);
    assert!(String::from_utf8_lossy(&success(create(&clone, &snapshot))).contains("volume clone 'copy'"));
    let catalog = json(ctl().args(["dataset", "list", "--pool", &pool.name, "--devices"]).arg(&pool.member));
    let rows = catalog["items"].as_array().unwrap();
    for present in [&clone, &snapshot] {
        assert!(rows.iter().any(|row| row["name"] == *present), "{catalog}");
    }
    assert!(!rows.iter().any(|row| row["name"] == nested), "{catalog}");
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member))["state"], "EXPORTED");
}

#[test]
#[ignore = "requires strace and writable TideFS runtime directories"]
fn offline_volume_clone_mutations_admit_the_target_before_writes() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "clone-change-admission");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    let created = json(pool.create().arg("--no-mount"));
    let volume = format!("{}/source", pool.name);
    let snapshot = format!("{volume}@base");
    let promoted = format!("{}/promoted", pool.name);
    let deleted = format!("{}/deleted", pool.name);
    let missing = format!("{}/missing", pool.name);
    let offline = |args: &[&str]| {
        ctl().args(args).arg("--devices").arg(&pool.member).output().unwrap()
    };
    success(offline(&["volume", "create", &volume, "--size", "1MiB"]));
    success(offline(&["snapshot", "create", &snapshot]));
    for clone in [&promoted, &deleted] {
        success(offline(&["snapshot", "clone", "create", clone, &snapshot]));
    }
    let member_fd = format!("<{}>", pool.member.display());
    let claim = Path::new("/run/tidefs/import")
        .join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let claim_path = format!("\"{}\"", claim.display());
    let trace_path = work.path().join("clone-change.trace");
    let change = |operation, target| {
        let output = Command::new("strace")
            .args(["-f", "-yy", "-e", "trace=write,writev,pwrite64,pwritev,pwritev2,rename,renameat,renameat2,unlink,unlinkat", "-o"])
            .arg(&trace_path).arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["snapshot", "clone", operation, target, "--devices"])
            .arg(&pool.member).output().unwrap();
        (output, fs::read_to_string(&trace_path).unwrap())
    };
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let refuse = |operation, target, reason: &str| {
        let before = digest();
        let (output, trace) = change(operation, target);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        assert!(!trace.contains(&member_fd), "refused clone {operation} wrote to the member: {target}");
        assert!(!claim.exists());
        assert_eq!(digest(), before);
    };
    for operation in ["promote", "delete"] {
        refuse(operation, &missing, "not found");
        refuse(operation, &volume, "not an unpromoted volume clone");
    }
    for (operation, target, outcome) in [
        ("promote", &promoted, "promoted"),
        ("delete", &deleted, "logically destroyed"),
    ] {
        let (output, trace) = change(operation, target);
        let text = String::from_utf8(success(output)).unwrap();
        assert!(text.contains(outcome), "{text}");
        let mut held = false;
        let mut wrote = false;
        for row in trace.lines() {
            if row.contains(&claim_path) && row.ends_with("= 0") {
                held = row.contains("rename");
            }
            if row.contains(&member_fd) {
                assert!(held, "member write outside import claim: {row}");
                wrote = true;
            }
        }
        assert!(wrote && !held && !claim.exists());
    }
    refuse("delete", &promoted, "not an unpromoted volume clone");
    success(offline(&["snapshot", "destroy", &snapshot]));
    let geometry = json(ctl().args(["volume", "get", &promoted, "space.capacity", "--devices"]).arg(&pool.member));
    assert_eq!(geometry["value"], 1 << 20, "{geometry}");
    let catalog = json(ctl().args(["dataset", "list", "--pool", &pool.name, "--devices"]).arg(&pool.member));
    assert!(!catalog["items"].as_array().unwrap().iter().any(|row| row["name"] == deleted), "{catalog}");
    assert_eq!(json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member))["state"], "EXPORTED");
}

#[test]
fn volume_commands_preserve_json_after_size_conversion_refusal() {
    let work = tempfile::tempdir().unwrap();
    let member = work.path().join("member.img");
    let unchanged = b"failed size conversion must not touch the member";
    fs::write(&member, unchanged).unwrap();
    let volume = |operation, size| {
        let mut command = ctl();
        command
            .args(["volume", operation, "qa/vol", "--size", size, "--devices"])
            .arg(&member)
            .args(["--units", "raw"]);
        command
    };
    for operation in ["create", "resize"] {
        for (size, reason) in [
            ("3G", "a short size suffix needs --units binary or decimal"),
            ("0.1KiB", "size must resolve to a whole number of bytes"),
            ("16EiB", "byte size overflows u64"),
        ] {
            let output = volume(operation, size).arg("--json").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["command"], format!("volume {operation}"), "{report}");
            assert_eq!(report["operation"], operation, "{report}");
            assert!(report["error"].as_str().unwrap().starts_with(&format!("invalid --size: {reason}")), "{report}");
        }
        let text = volume(operation, "3G").output().unwrap();
        assert_eq!(text.status.code(), Some(2), "{text:?}");
        assert!(text.stdout.is_empty(), "{text:?}");
        assert!(String::from_utf8_lossy(&text.stderr).contains("a short size suffix needs"), "{text:?}");
        assert_eq!(fs::read(&member).unwrap(), unchanged);
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_volume_resize_rejects_invalid_targets_before_writing() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "resize-admission");
    let peer = work.path().join("resize-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.clone(), peer];
    let created = json(pool.create().arg(&members[1]).args([
        "--redundancy", "replicated=2", "--no-mount",
    ]));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    pool.mount_again_on(&[], &[&members[1]]);
    let filesystem = format!("{}/child", pool.name);
    json(ctl().args(["filesystem", "create", &filesystem, "--no-mount"]));
    pool.export();

    let volume = format!("{}/data", pool.name);
    let missing = format!("{}/missing", pool.name);
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").args(&members).env_remove(KEY)
            .env("TMPDIR", work.path());
        command
    };
    json(&mut offline(&["volume", "create", &volume, "--size", "8MiB"]));
    let digest = || members.iter().map(|member| {
        blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
    }).collect::<Vec<_>>();
    let before = digest();
    let blocked = work.path().join("resize-metadata-blocked");
    File::create_new(&blocked).unwrap();
    let metadata = blocked.join("tidefs-offline-pools").join(&uuid);
    assert!(!claim.exists(), "{}", claim.display());
    for machine in [true, false] {
        let output = offline(&["volume", "resize", &volume, "--size", "16MiB"])
            .env("TMPDIR", &blocked).args(machine.then_some("--json"))
            .output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!claim.exists(), "resize left claim {}: {output:?}", claim.display());
        let error = if machine {
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["command"], "volume resize", "{report}");
            assert_eq!(report["operation"], "resize", "{report}");
            assert!(report.get("size").is_none(), "{report}");
            report["error"].as_str().unwrap().to_owned()
        } else {
            assert!(output.stdout.is_empty(), "{output:?}");
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(error.starts_with("tidefsctl volume resize: "), "{error}");
            error
        };
        assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
        assert!(error.contains(metadata.to_str().unwrap()), "{error}");
    }
    assert_eq!(digest(), before);
    for (target, size, detail) in [
        (&missing, "16MiB", "does not exist"),
        (&filesystem, "16MiB", "not a volume"),
        (&volume, "0B", "must be nonzero and aligned"),
        (&volume, "4097B", "must be nonzero and aligned"),
        (&volume, "8MiB", "requested capacity already matches committed capacity"),
    ] {
        // The old command could activate and then restore the same label
        // bytes. Catch those writes even if the final digest is unchanged.
        let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
        for member in &members {
            inotify::add_watch(&watch, member, WatchFlags::MODIFY).unwrap();
        }
        let output = offline(&["volume", "resize", target, "--size", size, "--json"])
            .output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false);
        assert!(report["error"].as_str().unwrap().contains(detail), "{report}");
        let mut buffer = [std::mem::MaybeUninit::uninit(); 512];
        let mut events = inotify::Reader::new(&watch, &mut buffer);
        assert!(matches!(events.next(), Err(rustix::io::Errno::WOULDBLOCK)),
            "resize refusal wrote to the Pool: {target} to {size}");
        assert_eq!(digest(), before, "resize refusal wrote to the Pool: {target} to {size}");
    }
    assert_eq!(json(&mut offline(&["volume", "get", &volume, "space.capacity"]))["value"], 8 << 20);
    let resized = json(&mut offline(&["volume", "resize", &volume, "--size", "16MiB"]));
    assert_eq!(resized["size"], 16 << 20);
    assert_eq!(json(&mut offline(&["volume", "get", &volume, "space.capacity"]))["value"], 16 << 20);
    assert_eq!(json(&mut offline(&["pool", "status", &pool.name]))["state"], "EXPORTED");
    assert!(!claim.exists(), "{}", claim.display());
}

#[test]
fn offline_volume_shrink_refuses_a_mapped_tail_before_member_writes() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use tidefs_local_object_store::{pool::AdmittedPoolOpen, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "shrink-tail");
    let peer = work.path().join("shrink-tail-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.clone(), peer];
    let created = json(pool.create().arg(&members[1]).args([
        "--redundancy", "replicated=2", "--no-mount",
    ]));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let guid = std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
    let locks = Path::new("/run/tidefs/import");
    let metadata = work.path().join("volume-runtime");
    fs::create_dir(&metadata).unwrap();
    let options = StoreOptions::default();
    let volume = format!("{}/data", pool.name);
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").args(&members).env_remove(KEY);
        command
    };
    json(&mut offline(&["volume", "create", &volume, "--size", "8MiB"]));
    let prefix = [0x51; 4096];
    let tail = [0x67; 4096];
    // Exactly the first block a shrink to 4 MiB would remove.
    let tail_block = (4 << 20) / 4096;
    let write = |edit: &dyn Fn(&PoolRuntime, &mut tidefs_pool_runtime::PoolVolume)| {
        let mut owner = tidefs_pool_import::pool_import_owned_for_fixed_roster(&members, locks, guid).unwrap();
        let writable = owner.open_fixed_roster_pool(&metadata, &options, AdmittedPoolOpen::Writable).unwrap();
        let mut runtime = PoolRuntime::open(writable).unwrap();
        owner.activate_admitted_labels().unwrap();
        let mut opened = runtime.open_volume("data").unwrap();
        edit(&runtime, &mut opened);
        opened.flush(&mut runtime).unwrap();
        drop(opened);
        drop(runtime);
        owner.export().unwrap();
    };
    write(&|runtime, opened| {
        opened.write_blocks(runtime, 0, &prefix).unwrap();
        opened.write_blocks(runtime, tail_block, &tail).unwrap();
    });
    let inspect = |capacity, expected_tail: Option<&[u8]>| {
        tidefs_pool_import::with_exported_pool(&members, locks, guid, &metadata, &options, |pool| {
            let runtime = PoolRuntime::open(pool).unwrap();
            let opened = runtime.open_volume("data").unwrap();
            assert_eq!(opened.geometry().capacity_bytes, capacity);
            assert_eq!(opened.read_blocks(&runtime, 0, 1).unwrap(), prefix);
            if let Some(expected) = expected_tail {
                assert_eq!(opened.read_blocks(&runtime, tail_block, 1).unwrap(), expected);
            }
        }).unwrap();
    };
    inspect(8 << 20, Some(&tail));
    let digest = || members.each_ref().map(|member| {
        blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
    });
    let before = digest();
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    for member in &members {
        inotify::add_watch(&watch, member, WatchFlags::MODIFY).unwrap();
    }
    let resize = || offline(&["volume", "resize", &volume, "--size", "4MiB"]);
    let output = resize().arg("--json").output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert!(report["error"].as_str().unwrap().contains("shrink would remove mapped tail blocks"), "{report}");
    let mut buffer = [std::mem::MaybeUninit::uninit(); 512];
    let mut events = inotify::Reader::new(&watch, &mut buffer);
    assert!(matches!(events.next(), Err(rustix::io::Errno::WOULDBLOCK)), "refused shrink wrote a member");
    assert_eq!(digest(), before);
    assert!(!locks.join(uuid).exists());
    inspect(8 << 20, Some(&tail));

    write(&|runtime, opened| opened.zero_blocks(runtime, tail_block, 1).unwrap());
    inspect(8 << 20, Some(&[0; 4096]));
    assert_eq!(json(&mut resize())["size"], 4 << 20);
    inspect(4 << 20, None);
}

#[test]
#[ignore = "requires /dev/fuse, cc, mount and unmount permissions, and writable TideFS runtime directories"]
fn snapshot_export_keeps_the_claim_without_writing_the_member() {
    check_snapshot_export(false, None);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn snapshot_export_with_explicit_members_keeps_the_mirror_read_only() {
    check_snapshot_export(true, None);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn snapshot_export_selects_the_exact_named_filesystem() {
    check_snapshot_export(false, Some("projects/app"));
}

fn check_snapshot_export(mirrored: bool, dataset: Option<&str>) {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "snapshot-export-custody");
    let peer = work.path().join("snapshot-peer.img");
    let mut create = pool.create();
    let mut members = vec![pool.member.clone()];
    let mut extra_members = Vec::new();
    if mirrored {
        File::create(&peer).unwrap().set_len(256 << 20).unwrap();
        create.arg(&peer).args(["--redundancy", "replicated=2"]);
        members.push(peer.clone());
        extra_members.push(peer.as_path());
    }
    let created = json(create.arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let explicit = mirrored || dataset.is_some();
    let file = pool.mount.join("file");
    let write = |bytes: &[u8]| {
        use std::io::Write;
        let mut file = File::create(&file).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
    };
    if let Some(dataset) = dataset {
        pool.mount_again(&[]);
        write(b"different root snapshot bytes");
        let root_snapshot = format!("{}@retained", pool.name);
        success(ctl().args(["snapshot", "create", &root_snapshot]).output().unwrap());
        pool.export();
        for path in ["projects", dataset] {
            json(ctl().args(["filesystem", "create", &format!("{}/{path}", pool.name), "--devices"])
                .arg(&pool.member));
        }
    }
    pool.mount_dataset_again(dataset, &[], &extra_members);
    write(b"retained snapshot bytes");
    let source = dataset.map_or_else(|| pool.name.clone(), |path| format!("{}/{path}", pool.name));
    let snapshot = format!("{source}@retained");
    success(ctl().args(["snapshot", "create", &snapshot]).output().unwrap());
    write(b"new live bytes");
    if !explicit {
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        let runtime = Path::new("/run/tidefs/pools").join(&uuid);
        let manifest: Value =
            serde_json::from_slice(&fs::read(runtime.join("owner.json")).unwrap()).unwrap();
        assert_eq!(manifest["backing_dir"], runtime.to_str().unwrap());
        let claim = Path::new("/run/tidefs/import").join(&uuid);
        let before = fs::read(&claim).unwrap();
        let destination = work.path().join("refused-live-snapshot-export");
        let refused = ctl()
            .args(["snapshot", "export", &snapshot])
            .arg(&destination)
            .arg("--store")
            .arg(&runtime)
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert_eq!(
            String::from_utf8_lossy(&refused.stderr),
            "tidefsctl snapshot export: --store cannot name imported-Pool runtime state; use exported Pool members\n"
        );
        assert!(!destination.exists());
        assert_eq!(fs::read(claim).unwrap(), before);
        assert_eq!(fs::read(&file).unwrap(), b"new live bytes");
    }
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    if mirrored && dataset.is_none() {
        success(ctl().args(["snapshot", "bookmark", "create", &pool.name, "anchor", "retained", "--devices"])
            .args(&members).output().unwrap());
    }
    let store = work.path().join("snapshot-store");
    if !explicit {
        let member = store.join(".tidefs-devices/data0.img");
        fs::create_dir_all(member.parent().unwrap()).unwrap();
        fs::hard_link(&pool.member, &member).unwrap();
    }
    let labels = tidefs_pool_scan::scan_labels(&members).unwrap();
    let selected = tidefs_pool_scan::PoolAssembler::assemble(&labels, None).unwrap();
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let digest = || members.iter().map(|member|
        blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
    ).collect::<Vec<_>>();
    let before = digest();
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    for member in &members {
        inotify::add_watch(&watch, member, WatchFlags::MODIFY).unwrap();
    }
    let export_request = |source: &str, mountpoint: &Path| {
        let mut command = ctl();
        command.args(["snapshot", "export", source]).arg(mountpoint);
        command
    };
    if mirrored {
        let mount = work.path().join("refused-export");
        let missing = export_request(&snapshot, &mount).arg("--devices").arg(&members[0]).output().unwrap();
        assert_eq!(missing.status.code(), Some(1), "{missing:?}");
        assert!(String::from_utf8_lossy(&missing.stderr).contains("complete exported Pool roster"), "{missing:?}");
        let combined = export_request(&snapshot, &mount).arg("--store").arg(&store)
            .arg("--devices").args(&members).output().unwrap();
        assert_eq!(combined.status.code(), Some(2), "{combined:?}");
        assert!(String::from_utf8_lossy(&combined.stderr).contains("cannot be used with"), "{combined:?}");
        assert!(!claim.exists() && !mount.exists() && !store.exists());
    }
    if dataset.is_some() {
        let mount = work.path().join("legacy-refusal");
        let output = export_request(&snapshot, &mount).arg("--store").arg(&store).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("named filesystem snapshot exports require --devices"), "{output:?}");
        assert!(!claim.exists() && !mount.exists());
    }
    let missing_snapshot = format!("{source}@absent");
    let export = |source: &str, mountpoint: &Path| {
        let mut command = export_request(source, mountpoint);
        if explicit {
            command.arg("--devices").args(&members);
        } else {
            command.arg("--store").arg(&store);
        }
        command
    };
    for (name, source, key, reason) in [
        ("missing", &missing_snapshot, "42", "not found"),
        ("wrong-key", &snapshot, "43", "root authentication"),
    ] {
        let parent = work.path().join(name);
        let destination = parent.join("destination");
        let output = export(source, &destination).env(KEY, key.repeat(32)).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        assert!(!parent.exists(), "refused snapshot export created {}", parent.display());
        assert!(!claim.exists(), "refused snapshot export leaked the import claim");
    }
    if !explicit {
        let library = work.path().join("fail-import-claim.so");
        assert!(Command::new("cc").args(["-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o"])
            .arg(&library)
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/fail_import_claim_unlink.c"))
            .status().unwrap().success());
        let parent = work.path().join("failed-release");
        let output = export(&missing_snapshot, &parent.join("destination"))
            .env("LD_PRELOAD", &library).env("TIDEFS_TEST_IMPORT_CLAIM", &claim)
            .output().unwrap();
        assert!(fs::symlink_metadata(&claim).unwrap().is_file());
        fs::remove_file(&claim).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(!parent.exists(), "refused snapshot export created {}", parent.display());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("release import lock"), "{error}");
        assert!(error.contains("not found"), "snapshot refusal lost: {error}");
    }
    if mirrored && dataset.is_none() {
        let parent = work.path().join("bookmark-export");
        pool.mount = parent.join("destination");
        let log_path = work.path().join("bookmark-export.log");
        let log = File::create(&log_path).unwrap();
        let bookmark = format!("{source}@anchor");
        pool.child = Some(export(&bookmark, &pool.mount).stderr(Stdio::from(log)).spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(8);
        let status = loop {
            if let Some(status) = pool.child.as_mut().unwrap().try_wait().unwrap() {
                break status;
            }
            assert!(!pool.mount.exists() && Instant::now() < deadline,
                "bookmark export did not refuse: {}", fs::read_to_string(&log_path).unwrap());
            thread::sleep(Duration::from_millis(25));
        };
        let diagnostic = fs::read_to_string(&log_path).unwrap();
        assert_eq!(status.code(), Some(1), "{diagnostic}");
        assert!(diagnostic.contains("a bookmark does not retain data"), "{diagnostic}");
        assert!(!parent.exists() && !claim.exists());
    }
    pool.mount = work.path().join("occupied-export-mount");
    fs::create_dir(&pool.mount).unwrap();
    let witness = pool.mount.join("host-file");
    fs::write(&witness, b"leave this host file visible").unwrap();
    let assert_refused_destination = |pool: &mut Pool<'_>, already_mounted, reason: &str| {
        let log_path = work.path().join("occupied-export.log");
        let log = File::create(&log_path).unwrap();
        pool.child = Some(export(&snapshot, &pool.mount).stderr(Stdio::from(log)).spawn().unwrap());
        let is_mounted = || Command::new("mountpoint").arg("-q").arg(&pool.mount).status().unwrap().success();
        let deadline = Instant::now() + Duration::from_secs(8);
        let status = loop {
            if let Some(status) = pool.child.as_mut().unwrap().try_wait().unwrap() {
                break status;
            }
            assert!(already_mounted || !is_mounted(), "snapshot export mounted over the host file");
            assert!(Instant::now() < deadline,
                "occupied snapshot destination did not refuse: {}", fs::read_to_string(&log_path).unwrap());
            thread::sleep(Duration::from_millis(25));
        };
        let diagnostic = fs::read_to_string(&log_path).unwrap();
        assert_eq!(status.code(), Some(1), "{diagnostic}");
        assert!(diagnostic.contains(reason), "{diagnostic}");
        assert_eq!(is_mounted(), already_mounted);
        assert!(!claim.exists(), "refused snapshot export leaked the import claim");
    };
    assert_refused_destination(&mut pool, false, "mountpoint must be an empty directory");
    assert_eq!(fs::read(witness).unwrap(), b"leave this host file visible");

    let bind_source = work.path().join("empty-bind-source");
    fs::create_dir(&bind_source).unwrap();
    assert!(Command::new("mount").arg("--bind").arg(bind_source).arg(&pool.mount).status().unwrap().success());
    assert!(fs::read_dir(&pool.mount).unwrap().next().is_none());
    assert_refused_destination(&mut pool, true, "mount path is already mounted");
    assert!(Command::new("umount").arg(&pool.mount).status().unwrap().success());
    assert_eq!(digest(), before);

    let real_parent = work.path().join("real-export-parent");
    let linked_parent = work.path().join("linked-export-parent");
    fs::create_dir(&real_parent).unwrap();
    std::os::unix::fs::symlink(&real_parent, &linked_parent).unwrap();
    pool.mount = linked_parent.join("missing-parent/destination");
    assert_refused_destination(&mut pool, false, "mount path is not a plain directory");
    assert!(fs::read_dir(&real_parent).unwrap().next().is_none(),
        "refused snapshot export created directories through a symlink");
    assert_eq!(fs::read_link(linked_parent).unwrap(), real_parent);

    pool.mount = work.path().join("new-export-parent/new-export-mount");
    let file = pool.mount.join("file");
    assert!(!pool.mount.exists());
    let output_path = work.path().join("snapshot-export.log");
    let log = File::create(&output_path).unwrap();
    pool.child = Some(export(&snapshot, Path::new("new-export-parent/new-export-mount")).current_dir(work.path())
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log)).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(8);
    while !Command::new("mountpoint").arg("-q").arg(&pool.mount).status().unwrap().success() {
        assert!(pool.child.as_mut().unwrap().try_wait().unwrap().is_none() && Instant::now() < deadline,
            "snapshot export not ready: {}", fs::read_to_string(&output_path).unwrap());
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(fs::read(&file).unwrap(), b"retained snapshot bytes", "mounted bytes must belong to the requested filesystem snapshot");
    assert!(fs::OpenOptions::new().write(true).open(&file).is_err());
    let competing = tidefs_pool_import::with_exported_pool_inspection(&members, lock_dir, selected.pool_uuid, |_| ());
    assert!(matches!(competing, Err(tidefs_pool_import::ImportError::AlreadyImported { pool_uuid })
        if pool_uuid == selected.pool_uuid), "snapshot export did not retain the exact claim: {competing:?}");
    assert!(Command::new("umount").arg(&pool.mount).status().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(8);
    while pool.child.as_mut().unwrap().try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "snapshot claim owner did not exit");
        thread::sleep(Duration::from_millis(25));
    }
    assert!(pool.child.take().unwrap().wait().unwrap().success());
    let mut buffer = [std::mem::MaybeUninit::uninit(); 512];
    assert!(matches!(inotify::Reader::new(&watch, &mut buffer).next(), Err(rustix::io::Errno::WOULDBLOCK)),
        "snapshot export wrote to the member");
    assert_eq!(digest(), before);
    assert!(!claim.exists(), "unmounted snapshot export leaked the import claim");
    tidefs_pool_import::with_exported_pool_inspection(&members, lock_dir, selected.pool_uuid, |_| ()).unwrap();

    if explicit {
        let extracted = success(ctl().args(["snapshot", "extract", &snapshot, "/file", "--devices"])
            .args(&members).output().unwrap());
        assert_eq!(extracted, b"retained snapshot bytes");
        assert!(!claim.exists());
        assert_eq!(digest(), before);
        if mirrored {
            let output = ctl().args(["snapshot", "extract", &snapshot, "/file", "--devices"])
                .arg(&members[0]).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("complete exported Pool roster"), "{output:?}");
            assert!(!claim.exists());
        }
    }

    pool.mount_dataset_again(dataset, &["--read-only"], &extra_members);
    assert_eq!(fs::read(file).unwrap(), b"new live bytes");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_volume_clone_requires_a_filesystem_destination_parent() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-clone-parent");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let target = |name| format!("{}/{name}", pool.name);
    let source = target("source");
    let snapshot = format!("{source}@base");
    json(ctl().args(["volume", "create", &source, "--size", "1MiB"]));
    json(ctl().args(["filesystem", "create", &target("directory"), "--no-mount"]));
    success(ctl().args(["snapshot", "create", &snapshot]).output().unwrap());
    let create = |path| ctl().args(["snapshot", "clone", "create", &target(path), &snapshot])
        .output().unwrap();
    let list = || json(ctl().args(["volume", "list", "--pool", &pool.name]))["items"].clone();
    let before = list();
    let refused = create("source/nested");
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("parent dataset is not a filesystem"), "{refused:?}");
    assert_eq!(list(), before);
    success(create("directory/nested"));
    pool.export();
    let reopened = json(ctl().args(["volume", "get", &target("directory/nested"), "space.capacity", "--devices"])
        .arg(&pool.member));
    assert_eq!(reopened["value"], 1 << 20, "{reopened}");
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn live_volume_clone_commands_refuse_two_owners_with_the_same_name() {
    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "clone-first");
    let mut second = Pool::new(work.path(), "clone-second");
    second.name.clone_from(&first.name);
    let name = &first.name;
    let volume = format!("{name}/source");
    let snapshot = format!("{volume}@base");
    let created = format!("{name}/created");
    let deleted = format!("{name}/deleted");
    let promoted = format!("{name}/promoted");
    let clone = |action: &str, target: &str, member: Option<&Path>| {
        let mut command = ctl();
        command.args(["snapshot", "clone", action, target]);
        if action == "create" {
            command.arg(&snapshot);
        }
        if let Some(member) = member {
            command.arg("--devices").arg(member);
        }
        command.output().unwrap()
    };
    let prepare = |pool: &Pool<'_>, size: &str| {
        let pool_guid = json(pool.create().arg("--no-mount"))["pool_guid"]
            .as_str().unwrap().replace('-', "");
        json(ctl().args(["volume", "create", &volume, "--size", size, "--devices"]).arg(&pool.member));
        success(ctl().args(["snapshot", "create", &snapshot, "--devices"]).arg(&pool.member).output().unwrap());
        for target in [&deleted, &promoted] {
            success(clone("create", target, Some(&pool.member)));
        }
        json(ctl().args(["pool", "import", name, "--no-mount", "--devices"]).arg(&pool.member));
        pool_guid
    };
    let uuids = [prepare(&first, "1MiB"), prepare(&second, "2MiB")];
    assert_ne!(uuids[0], uuids[1]);
    let members = [&first.member, &second.member];
    let export = |member| success(ctl().args(["pool", "export", name, "--devices"]).arg(member).output().unwrap());
    let claims = uuids.each_ref().map(|uuid| Path::new("/run/tidefs/import").join(uuid));
    let held = claims.each_ref().map(|claim| fs::read(claim).unwrap());
    let inventory = |member| json(ctl().args(["volume", "list", "--pool", name, "--devices"]).arg(member))["items"].clone();
    let before = members.map(inventory);
    let outputs = [("create", &created), ("delete", &deleted), ("promote", &promoted)]
        .map(|(action, target)| (action, clone(action, target, None)));
    if outputs.iter().any(|(_, output)| output.status.success()) {
        for member in members {
            export(member);
        }
        panic!("name-only volume clone accepted ambiguity: {outputs:?}");
    }
    for (action, output) in outputs {
        assert_eq!(output.status.code(), Some(1), "{action}: {output:?}");
        assert!(output.stdout.is_empty(), "{action}: {output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("ambiguous live-owner identity"), "{action}: {error}");
        assert!(uuids.iter().all(|uuid| error.contains(uuid)), "{action}: {error}");
    }
    assert_eq!(claims.each_ref().map(|claim| fs::read(claim).unwrap()), held);
    assert_eq!(members.map(inventory), before);

    success(clone("create", &created, Some(&first.member)));
    let copy = json(ctl().args(["volume", "get", &created, "space.capacity", "--devices"]).arg(&first.member));
    assert_eq!(copy["value"], 1 << 20, "{copy}");
    success(clone("delete", &deleted, Some(&first.member)));
    assert_eq!(inventory(&second.member), before[1]);
    export(&first.member);
    success(clone("promote", &promoted, None));
    export(&second.member);
    assert!(claims.iter().all(|claim| !claim.exists()));
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn volume_clone_and_property_commands_use_full_dataset_names() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "clone-selector");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    pool.export();
    let source = format!("{}/source", pool.name);
    let snapshot = format!("{source}@base");
    let clone = format!("{}/copy", pool.name);
    let offline = |args: &[&str]| {
        ctl()
            .args(args)
            .arg("--devices")
            .arg(&pool.member)
            .output()
            .unwrap()
    };
    success(offline(&["vol", "mk", &source, "--size", "1MiB"]));
    success(offline(&["snap", "create", &snapshot]));
    success(offline(&["snap", "clone", "create", &clone, &snapshot]));
    success(offline(&["snap", "clone", "delete", &clone]));
    success(offline(&["snap", "clone", "create", &clone, &snapshot]));
    success(offline(&["snap", "clone", "promote", &clone]));
    success(offline(&["vol", "list-props", &clone]));
    let refused = offline(&["vol", "list-props", &pool.name]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("<pool>/<name>"));
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn path_defrag_reports_no_change_for_existing_unmergeable_files() {
    use rustix::fs::{fallocate, FallocateFlags};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "path-defrag");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&["--options", "noatime"]);
    let empty = pool.mount.join("empty");
    File::create(&empty).unwrap().sync_all().unwrap();
    let allocated = pool.mount.join("one-extent");
    let file = File::create(&allocated).unwrap();
    fallocate(&file, FallocateFlags::empty(), 0, 4096).unwrap();
    file.sync_all().unwrap();
    drop(file);

    let defrag = |path: &Path| ctl().arg("defrag").arg(path).output().unwrap();
    let check = |path: &Path, expected: u64| {
        let out = defrag(path);
        assert!(out.status.success(), "defrag {}: {out:?}", path.display());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("extents_before: {expected}\nextents_after: {expected}\nfragmentation_reduction: 0.00%\ninodes_defragmented: 0\n"),
        );
    };
    check(&empty, 0);
    check(&allocated, 1);
    assert!(!defrag(&pool.mount.join("absent")).status.success());
    assert_eq!(fs::read(&allocated).unwrap(), vec![0; 4096]);
    pool.export();

    pool.mount_again(&["--read-only"]);
    let refused = defrag(&allocated);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(empty.is_file() && fs::metadata(&empty).unwrap().len() == 0);
    assert_eq!(fs::read(&allocated).unwrap(), vec![0; 4096]);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn path_defrag_refuses_special_targets_without_waiting() {
    use rustix::fs::{mknodat, FileType, Mode, CWD};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{symlink, MetadataExt};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "path-defrag-target");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&["--options", "noatime"]);
    let fifo = pool.mount.join("pipe");
    mknodat(CWD, &fifo, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
    let file = pool.mount.join("file");
    fs::write(&file, b"unchanged").unwrap();
    let alias = pool.mount.join("alias");
    symlink("file", &alias).unwrap();

    let check = |paths: &[&Path], recursive: bool, diagnostic: &str| {
        for &path in paths {
            let mut command = ctl();
            command.arg("defrag");
            if recursive {
                command.arg("--recursive");
            }
            let mut child = command
                .arg(path)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    child.wait().unwrap();
                    panic!("defrag waited on {}", path.display());
                }
                thread::sleep(Duration::from_millis(10));
            }
            let out = child.wait_with_output().unwrap();
            assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains(diagnostic), "{out:?}");
        }
    };
    check(&[&fifo, &alias, &pool.mount], false, "requires a regular file");
    check(&[&fifo, &alias, &file], true, "requires a directory");
    let other = pool.mount.join("other");
    File::create(&other).unwrap();
    let opened = File::open(&file).unwrap();
    let error = tidefs_posix_filesystem_adapter_daemon::tidefs_defrag_ioctl(
        opened.as_raw_fd(),
        fs::metadata(&other).unwrap().ino(),
        false,
    )
    .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
    drop(opened);
    success(ctl().arg("defrag").arg(&file).output().unwrap());
    success(ctl().args(["defrag", "--recursive"]).arg(&pool.mount).output().unwrap());
    assert_eq!(fs::read(&file).unwrap(), b"unchanged");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn recursive_path_defrag_counts_nested_files_once() {
    use rustix::fs::{fallocate, FallocateFlags};
    use std::os::unix::fs::symlink;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "recursive-defrag");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&["--options", "noatime"]);
    let tree = pool.mount.join("tree");
    let nested = tree.join("sub/deep");
    fs::create_dir_all(&nested).unwrap();
    let outside = pool.mount.join("outside");
    fs::create_dir(&outside).unwrap();
    for path in [
        tree.join("direct"),
        nested.join("kept"),
        nested.join("nested-only"),
        outside.join("other"),
    ] {
        let file = File::create(path).unwrap();
        fallocate(&file, FallocateFlags::empty(), 0, 4096).unwrap();
        file.sync_all().unwrap();
    }
    fs::hard_link(nested.join("kept"), tree.join("alias")).unwrap();
    symlink("../outside", tree.join("outside-link")).unwrap();
    File::create(nested.join("empty")).unwrap().sync_all().unwrap();

    let defrag = |path: &Path| ctl().args(["defrag", "--recursive"]).arg(path).output().unwrap();
    let check = |path: &Path, expected: u64| {
        let out = defrag(path);
        assert!(out.status.success(), "recursive defrag {}: {out:?}", path.display());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("extents_before: {expected}\nextents_after: {expected}\nfragmentation_reduction: 0.00%\ninodes_defragmented: 0\n"),
        );
    };
    check(&nested, 2);
    check(&tree, 3);
    let not_directory = defrag(&tree.join("direct"));
    assert!(!not_directory.status.success(), "{not_directory:?}");
    assert!(not_directory.stdout.is_empty(), "{not_directory:?}");
    pool.export();

    pool.mount_again(&["--read-only"]);
    let refused = defrag(&tree);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    for path in [
        tree.join("direct"),
        nested.join("kept"),
        nested.join("nested-only"),
        tree.join("alias"),
        outside.join("other"),
    ] {
        assert_eq!(fs::read(path).unwrap(), vec![0; 4096]);
    }
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn dataset_defrag_targets_the_exact_writable_mounted_filesystem() {
    use std::os::unix::fs::FileExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "defrag");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let named = format!("{}/play", pool.name);
    let volume = format!("{}/disk", pool.name);
    success(
        ctl()
            .args(["ds", "mk", "fs", &named, "--no-mount"])
            .output()
            .unwrap(),
    );
    success(
        ctl()
            .args(["dataset", "create", "volume", &volume, "--size", "1048576"])
            .output()
            .unwrap(),
    );

    let defrag = |target: &str| ctl().args(["ds", "defrag", target]).output().unwrap();
    let check_success = |target: &str| {
        let out = String::from_utf8(success(defrag(target))).unwrap();
        assert!(
            out.starts_with(&format!("dataset defrag: {target}\n")),
            "{out}"
        );
        assert!(
            out.contains("extents_before:") && out.contains("extents_after:"),
            "{out}"
        );
    };
    let check_refusal = |target: &str, why: &str| {
        let out = defrag(target);
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(why),
            "{out:?}"
        );
    };
    check_success(&pool.name);
    check_refusal(&named, "is not mounted");
    check_refusal(&volume, "is not a filesystem");
    check_refusal(&format!("{}/missing", pool.name), "does not exist");

    let child_mount = work.path().join("child-mount");
    fs::create_dir(&child_mount).unwrap();
    success(
        ctl()
            .args(["fs", "mount", &named])
            .arg(&child_mount)
            .output()
            .unwrap(),
    );
    fs::create_dir(child_mount.join("nested")).unwrap();
    let path = child_mount.join("nested/data");
    let file = File::create(&path).unwrap();
    let mut expected = vec![0; (3 << 16) + 4096];
    expected[..4096].fill(0x51);
    expected[3 << 16..].fill(0xA9);
    file.write_all_at(&expected[..4096], 0).unwrap();
    file.write_all_at(&expected[3 << 16..], 3 << 16).unwrap();
    file.sync_all().unwrap();
    drop(file);
    check_success(&named);
    check_success(&pool.name);
    assert_eq!(fs::read(&path).unwrap(), expected);

    pool.export();
    pool.mount_dataset_again(Some("play"), &["--read-only"], &[]);
    check_refusal(&named, "cannot defragment");
    check_refusal(&pool.name, "is not mounted");
    assert_eq!(fs::read(pool.mount.join("nested/data")).unwrap(), expected);
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    assert!(pool.child.take().unwrap().wait().unwrap().success());
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn default_mount_adds_a_missing_root_and_preserves_a_named_filesystem() {
    let work = tempfile::tempdir().unwrap().keep();
    {
        let mut pool = Pool::new(&work, "legacy");
        assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
        let play = format!("{}/play", pool.name);
        success(
            ctl()
                .args(["filesystem", "create", &play, "--devices"])
                .arg(&pool.member)
                .output()
                .unwrap(),
        );
        pool.mount_dataset_again(Some("play"), &[], &[]);
        fs::write(pool.mount.join("named-data"), b"kept").unwrap();
        File::open(pool.mount.join("named-data"))
            .unwrap()
            .sync_all()
            .unwrap();
        pool.export();
        let member_digest = |path: &Path| {
            blake3::Hasher::new()
                .update_reader(File::open(path).unwrap())
                .unwrap()
                .finalize()
        };
        let try_mount = |options: &[&str], key| {
            ctl()
                .args(["pool", "import", &pool.name, "--foreground", "--mountpoint"])
                .arg(&pool.mount)
                .args(options)
                .arg("--devices")
                .arg(&pool.member)
                .env(KEY, key)
                .output()
                .unwrap()
        };
        let before = member_digest(&pool.member);
        let refused = try_mount(&["--read-only"], "42".repeat(32));
        assert_eq!(
            member_digest(&pool.member),
            before,
            "read-only refusal changed the member"
        );
        assert!(
            !refused.status.success()
                && String::from_utf8_lossy(&refused.stderr)
                    .contains("read-only open requires an existing canonical filesystem root"),
            "{refused:?}"
        );
        let wrong_key = try_mount(&[], "43".repeat(32));
        assert!(!wrong_key.status.success(), "{wrong_key:?}");
        pool.mount_again(&[]);
        let datasets = json(ctl().args(["dataset", "list", "--pool", &pool.name]));
        let rows = datasets["items"].as_array().unwrap();
        assert!(rows.iter().any(|row| row["name"] == pool.name
            && row["path"] == ""
            && row["mountpoint"] == pool.mount.to_str().unwrap()));
        assert!(rows
            .iter()
            .any(|row| row["path"] == "play" && row["mountpoint"].is_null()));
        assert!(!pool.mount.join("named-data").exists());
        let marker = pool.mount.join("root-marker");
        fs::write(&marker, b"provisioned").unwrap();
        File::open(marker).unwrap().sync_all().unwrap();
        pool.export();
        // A writable mount provisioned the root. Now the same read-only request
        // must expose it rather than failing merely because FUSE is unavailable.
        let provisioned = member_digest(&pool.member);
        pool.mount_again(&["--read-only"]);
        assert_eq!(
            fs::read(pool.mount.join("root-marker")).unwrap(),
            b"provisioned"
        );
        assert_eq!(
            fs::write(pool.mount.join("forbidden"), b"no")
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
        success(Command::new("umount").arg(&pool.mount).output().unwrap());
        assert!(pool.child.take().unwrap().wait().unwrap().success());
        assert_eq!(
            member_digest(&pool.member),
            provisioned,
            "read-only mount changed the member"
        );
        pool.mount_dataset_again(Some("play"), &["--content-capacity-bytes", "33554432"], &[]);
        assert_eq!(fs::read(pool.mount.join("named-data")).unwrap(), b"kept");
        let stats = rustix::fs::statvfs(&pool.mount).unwrap();
        assert_eq!(stats.f_blocks * stats.f_frsize, 32 << 20);
        pool.export();
    }
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn scheduled_scrub_uses_committed_root() {
    let work = tempfile::tempdir().unwrap().keep();
    {
        let mut pool = Pool::new(&work, "scrub");
        assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
        let named = format!("{}/play", pool.name);
        success(
            ctl()
                .args(["filesystem", "create", &named, "--devices"])
                .arg(&pool.member)
                .output()
                .unwrap(),
        );
        let mut scan_counts = Vec::new();
        for (dataset, files, byte) in [("root", 1, 0x31), ("play", 2, 0x42)] {
            pool.mount_dataset_again(
                (dataset != "root").then_some(dataset),
                &["--background-scrub-interval", "1"],
                &[],
            );
            let data = [byte; 8192];
            for i in 0..files {
                let file = pool.mount.join(format!("{dataset}-{i}"));
                fs::write(&file, data).unwrap();
                File::open(file).unwrap().sync_all().unwrap();
            }
            File::open(&pool.mount).unwrap().sync_all().unwrap();
            let deadline = Instant::now() + Duration::from_secs(12);
            let count = loop {
                let log = fs::read_to_string(work.join("remount.log")).unwrap();
                let counts = log.lines().filter_map(|line| {
                    let (_, suffix) = line
                        .strip_prefix("background-scrub: verified transaction ")?
                        .split_once(" (")?;
                    suffix.strip_suffix(" blocks scanned)")?.parse::<u64>().ok()
                });
                // Root and named have distinct committed contents. Wait for
                // both named files, not a scan between their two fsync calls.
                if let Some(count) = counts
                    .filter(|count| *count > scan_counts.last().copied().unwrap_or(0))
                    .max()
                {
                    break count;
                }
                assert!(
                    Instant::now() < deadline,
                    "{dataset}: no selected-root scrub completed: {log}"
                );
                thread::sleep(Duration::from_millis(100));
            };
            scan_counts.push(count);
            pool.export();
            pool.mount_dataset_again(
                (dataset != "root").then_some(dataset),
                &["--read-only"],
                &[],
            );
            for i in 0..files {
                assert_eq!(
                    fs::read(pool.mount.join(format!("{dataset}-{i}"))).unwrap(),
                    data
                );
            }
            pool.export();
        }
    }
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn two_member_reclaim_preserves_live_and_snapshot_data() {
    let work = tempfile::tempdir().unwrap().keep();
    {
        let pool = Pool::new(&work, "reclaim");
        let aux = work.join("second.img");
        File::create(&aux).unwrap().set_len(64 << 20).unwrap();
        File::options()
            .write(true)
            .open(&pool.member)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        assert_eq!(
            json(
                pool.create()
                    .arg(&aux)
                    .arg("--no-mount")
                    .args(["--redundancy", "single"])
            )["state"],
            "EXPORTED"
        );
        let mut pool = pool;
        pool.mount_again_on(&[], &[&aux]);
        assert_eq!(
            String::from_utf8(success(
                Command::new("findmnt")
                    .args(["-n", "-o", "FSTYPE", "--mountpoint"])
                    .arg(&pool.mount)
                    .output()
                    .unwrap()
            ))
            .unwrap()
            .trim(),
            "fuse"
        );
        let keep = pool.mount.join("keep");
        let drop_file = pool.mount.join("obsolete");
        let old = [0x41; 256 * 1024];
        let live = [0x42; 256 * 1024];
        let write_and_sync = |path: &Path, bytes: &[u8]| {
            fs::write(path, bytes).unwrap();
            File::open(path).unwrap().sync_all().unwrap();
            File::open(&pool.mount).unwrap().sync_all().unwrap();
        };
        write_and_sync(&keep, &old);
        success(
            ctl()
                .args(["snapshot", "create", &format!("{}@retained", pool.name)])
                .output()
                .unwrap(),
        );
        write_and_sync(&drop_file, &[0x43; 256 * 1024]);
        fs::remove_file(&drop_file).unwrap();
        write_and_sync(&keep, &live);
        assert_eq!(fs::read(&keep).unwrap(), live);
        assert_eq!(
            json(ctl().args(["pool", "integrity-check", &pool.name]))["pass"],
            true
        );
        let retained = work.join("retained-bytes");
        success(
            ctl()
                .args([
                    "snapshot",
                    "extract",
                    &format!("{}@retained", pool.name),
                    "keep",
                    "--output",
                ])
                .arg(&retained)
                .output()
                .unwrap(),
        );
        assert_eq!(fs::read(&retained).unwrap(), old);
        pool.export();
        pool.mount_again_on(&["--read-only"], &[&aux]);
        assert!(!drop_file.exists());
        assert_eq!(fs::read(&keep).unwrap(), live);
        assert_eq!(
            json(ctl().args(["pool", "integrity-check", &pool.name]))["pass"],
            true
        );
        pool.export();
    }
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mapped_sync_survives_owner_loss_and_refuses_without_mirror_width() {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt;
    use std::os::unix::process::ExitStatusExt;

    struct Mapping(*mut libc::c_void, usize);
    impl Mapping {
        fn new(file: &File, len: usize, flags: i32) -> Self {
            // The seeded file has this length and is not resized while mapped.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    flags,
                    file.as_raw_fd(),
                    0,
                )
            };
            assert_ne!(ptr, libc::MAP_FAILED, "{}", std::io::Error::last_os_error());
            Self(ptr, len)
        }

        fn write(&mut self, offset: usize, bytes: &[u8]) {
            assert!(offset <= self.1 && bytes.len() <= self.1 - offset);
            // The mapping is writable and the independent source is in process memory.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    self.0.cast::<u8>().add(offset),
                    bytes.len(),
                )
            };
        }
    }
    impl Drop for Mapping {
        fn drop(&mut self) {
            // This instance owns the entire mapping.
            unsafe { libc::munmap(self.0, self.1) };
        }
    }

    // Linux msync requires the start address to be page aligned.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    assert!(page > 0);
    let page = page as usize;
    let old: Vec<_> = (0..7).flat_map(|i| vec![0x41 + i; page]).collect();
    let new: Vec<_> = (0..4 * page).map(|i| (i ^ (i >> 7)) as u8).collect();
    for (mode, flags) in [
        ("default", &[][..]),
        ("writeback", &["--writeback-cache"][..]),
    ] {
        for underwidth in [false, true] {
            let work = tempfile::tempdir().unwrap();
            let mut pool = Pool::new(work.path(), "mapped");
            let other = work.path().join("mirror.img");
            File::create(&other).unwrap().set_len(256 << 20).unwrap();
            let members = [other.as_path()];
            assert_eq!(
                json(pool.create().arg(&other).args([
                    "--redundancy",
                    "replicated=2",
                    "--no-mount"
                ]))["state"],
                "EXPORTED"
            );
            pool.mount_again_on(flags, &members);
            let path = pool.mount.join("file");
            let mut seed = File::create(&path).unwrap();
            seed.write_all(&old).unwrap();
            seed.sync_all().unwrap();
            File::open(&pool.mount).unwrap().sync_all().unwrap();
            drop(seed);
            if underwidth {
                let devices = json(ctl().args(["device", "status", &pool.name]));
                let guid = devices["members"][0]["device_guid"].as_str().unwrap();
                success(
                    ctl()
                        .args(["device", "offline", &pool.name, guid])
                        .output()
                        .unwrap(),
                );
            }
            let writer = File::options().read(true).write(true).open(&path).unwrap();
            let reader = File::open(&path).unwrap();
            let mut shared = Mapping::new(&writer, old.len(), libc::MAP_SHARED);
            let mut private = Mapping::new(&reader, old.len(), libc::MAP_PRIVATE);
            private.write(5 * page, &vec![0xff; page]);
            let mut observed = vec![0; page];
            reader
                .read_exact_at(&mut observed, (5 * page) as u64)
                .unwrap();
            assert_eq!(
                observed,
                old[5 * page..6 * page],
                "{mode}: private write leaked"
            );
            shared.write(page, &new);
            // This is the only post-mutation barrier. Hold both mappings and
            // descriptions across owner death; close cannot publish the new bytes.
            let outcome = unsafe {
                libc::msync(
                    shared.0.cast::<u8>().add(page).cast(),
                    4 * page,
                    libc::MS_SYNC,
                )
            };
            if underwidth {
                assert_eq!(outcome, -1, "{mode}: underwidth msync acknowledged");
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EIO),
                    "{mode}: unexpected refusal"
                );
            } else {
                assert_eq!(outcome, 0, "{mode}: {}", std::io::Error::last_os_error());
            }
            let owner = pool.child.as_mut().unwrap();
            owner.kill().unwrap();
            assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
            pool.child.take();
            drop((shared, private, writer, reader));
            success(Command::new("umount").arg(&pool.mount).output().unwrap());
            pool.mount_again_on(&["--read-only"], &members);
            let mut expected = old.clone();
            if !underwidth {
                expected[page..5 * page].copy_from_slice(&new);
            }
            let actual = fs::read(&path).unwrap();
            assert_eq!(actual.len(), expected.len());
            assert_eq!(
                actual.iter().zip(&expected).position(|(a, b)| a != b),
                None,
                "{mode}, underwidth={underwidth}: first wrong recovered byte"
            );
            pool.export();
            assert!(pool.child.take().unwrap().wait().unwrap().success());
        }
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn direct_sync_writes_survive_owner_crash() {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use std::os::unix::process::ExitStatusExt;

    #[repr(align(4096))]
    struct Block([u8; 4096]);

    let work = tempfile::tempdir().unwrap().keep();
    let old = [0x39; 4096];
    let new = Block([0xa5; 4096]);
    let cases = [
        ("direct", libc::O_DIRECT, &old),
        ("buffered-sync", libc::O_SYNC, &new.0),
        ("direct-sync", libc::O_DIRECT | libc::O_SYNC, &new.0),
        ("direct-dsync", libc::O_DIRECT | libc::O_DSYNC, &new.0),
    ];
    let mut found = Vec::new();
    for (name, flags, expected) in cases {
        let mut pool = Pool::new(&work, name);
        assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
        pool.mount_again(&[]);
        let path = pool.mount.join("file");
        let seed = File::create(&path).unwrap();
        seed.write_all_at(&old, 0).unwrap();
        seed.sync_all().unwrap();
        drop(seed);
        pool.export();
        pool.mount_again(&[]);
        let file = File::options()
            .write(true)
            .custom_flags(flags)
            .open(&path)
            .unwrap();
        assert_eq!(file.write_at(&new.0, 0).unwrap(), new.0.len(), "{name}");
        // Force owner death before close can publish the write independently.
        let owner = pool.child.as_mut().unwrap();
        assert!(owner.try_wait().unwrap().is_none());
        owner.kill().unwrap();
        assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
        pool.child.take();
        drop(file);
        success(Command::new("umount").arg(&pool.mount).output().unwrap());
        pool.mount_again(&["--read-only"]);
        let actual = fs::read(&path).unwrap();
        success(Command::new("umount").arg(&pool.mount).output().unwrap());
        assert!(pool.child.take().unwrap().wait().unwrap().success());
        if actual != expected.as_slice() {
            found.push(name);
        }
    }
    fs::remove_dir_all(work).unwrap();
    assert!(found.is_empty(), "wrong bytes after owner crash: {found:?}");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn large_buffered_write_survives_owner_loss_with_holes_and_partial_tail() {
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;

    const CHUNK: usize = 128 * 1024;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "write-chunks");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let path = pool.mount.join("file");
    let expected: Vec<u8> = (0_usize..(18 * CHUNK + 417))
        .map(|i| {
            let chunk = i / CHUNK;
            if [2, 8, 15].contains(&chunk) {
                0
            } else {
                ((i.wrapping_mul(17) ^ chunk.wrapping_mul(53)) % 251) as u8
            }
        })
        .collect();
    let mut file = File::create(&path).unwrap();
    file.write_all(&expected).unwrap();
    file.sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    assert_eq!(fs::read(&path).unwrap(), expected);

    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    drop(file);
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&path).unwrap(), expected);
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    assert!(pool.child.take().unwrap().wait().unwrap().success());
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_write_workers_follow_demand_pool_and_node_bounds() {
    use std::io::Write;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "write-worker-bounds");
    let cpus = thread::available_parallelism().unwrap().get();
    let expected = |cap: usize| if cpus < 2 { 0 } else { cap.min(cpus) };
    let set = |pool: &Pool<'_>, value: &str, offline: bool| {
        let mut command = ctl();
        command.args(["pool", "set", &pool.name, &format!("perf.write-workers={value}")]);
        if offline {
            command.arg("--devices").arg(&pool.member);
        }
        command.output().unwrap()
    };
    let workers = |pool: &Pool<'_>| {
        let pid = pool.child.as_ref().unwrap().id();
        fs::read_dir(format!("/proc/{pid}/task"))
            .unwrap()
            .filter_map(|entry| fs::read_to_string(entry.ok()?.path().join("comm")).ok())
            .filter(|name| name.starts_with("tidefs-write-"))
            .count()
    };
    let write = |pool: &Pool<'_>, name: &str, chunks: usize| {
        let bytes = vec![0x31; chunks * (128 << 10)];
        let path = pool.mount.join(name);
        let mut file = File::create(&path).unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
        drop(file);
        assert_eq!(fs::read(path).unwrap(), bytes);
    };

    json(pool.create().arg("--no-mount"));
    assert!(!set(&pool, "9", true).status.success());
    success(set(&pool, "6", true));
    pool.mount_again(&["--node-write-workers", "4"]);
    assert_eq!(workers(&pool), 0);
    write(&pool, "small", 1);
    assert_eq!(workers(&pool), 0);
    write(&pool, "medium", 4);
    assert_eq!(workers(&pool), expected(2));
    write(&pool, "large", 16);
    assert_eq!(workers(&pool), expected(4));
    success(set(&pool, "0", false));
    assert_eq!(workers(&pool), 0);
    write(&pool, "inline", 16);
    assert_eq!(workers(&pool), 0);
    pool.export();

    pool.mount_again(&["--node-write-workers", "3"]);
    write(&pool, "persisted-inline", 16);
    assert_eq!(workers(&pool), 0);
    success(set(&pool, "6", false));
    write(&pool, "node-capped", 16);
    assert_eq!(workers(&pool), expected(3));
    success(set(&pool, "2", false));
    assert!(workers(&pool) <= expected(2));
    write(&pool, "pool-capped", 16);
    assert_eq!(workers(&pool), expected(2));
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn truncate_regrow_keeps_removed_bytes_zero() {
    for extend_with_set_len in [false, true] {
        check_truncate_regrow(extend_with_set_len);
    }
}

fn check_truncate_regrow(extend_with_set_len: bool) {
    use std::os::unix::fs::FileExt;
    use std::os::unix::process::ExitStatusExt;

    const CHUNK: usize = 128 * 1024;
    const CUT: usize = 8 * CHUNK + 361;
    const END: usize = 12 * CHUNK + 5;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "truncate-regrow");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let path = pool.mount.join("file");
    let file = File::create(&path).unwrap();
    let patch = |expected: &mut Vec<u8>, offset: usize, len: usize, byte: u8| {
        file.write_all_at(&vec![byte; len], offset as u64).unwrap();
        expected.resize(expected.len().max(offset + len), 0);
        expected[offset..offset + len].fill(byte);
    };
    let mut expected = Vec::new();
    patch(&mut expected, 0, 43, 1);
    file.sync_data().unwrap();
    patch(&mut expected, CHUNK + 23, 8192, 2);
    patch(&mut expected, 3 * CHUNK - 777, 18139, 3);
    patch(&mut expected, 8 * CHUNK + 431, 12327, 4);
    file.sync_data().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();

    patch(&mut expected, 13, 9473, 5);
    patch(&mut expected, 2 * CHUNK + 3312, 77812, 6);
    patch(&mut expected, 3 * CHUNK - 311, 9363, 7);
    patch(&mut expected, 8 * CHUNK - 231, 25679, 8);
    file.set_len(CUT as u64).unwrap();
    expected.truncate(CUT);
    if extend_with_set_len {
        file.set_len(END as u64).unwrap();
        expected.resize(END, 0);
    } else {
        patch(&mut expected, END, 20063, 9);
    }
    file.sync_all().unwrap();
    let live = fs::read(&path).unwrap();

    // Reopen from the acknowledged root; graceful close cannot repair it.
    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    drop(file);
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    pool.mount_again(&[]);
    let recovered = fs::read(&path).unwrap();
    pool.export();

    for (phase, actual) in [("live", live), ("recovered", recovered)] {
        assert_eq!(actual.len(), expected.len(), "{phase} length");
        let mismatch = actual.iter().zip(&expected).position(|(a, b)| a != b);
        assert_eq!(mismatch, None, "{phase} first mismatching byte");
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_statfs_charges_overwritten_raw_bytes_across_reopen() {
    use std::os::unix::fs::FileExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "space");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let path = pool.mount.join("rewritten");
    let file = File::options()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut data = vec![0_u8; 1 << 20];
    let mut word = 0xb55a_a51e_b451_0eff_u64;
    let mut first_available = 0;
    let available = || {
        let st = rustix::fs::statvfs(&pool.mount).unwrap();
        st.f_bavail * st.f_frsize
    };
    for i in 0..8 {
        for chunk in data.chunks_exact_mut(8) {
            word ^= word << 13;
            word ^= word >> 7;
            word ^= word << 17;
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        file.write_all_at(&data, 0).unwrap();
        file.sync_all().unwrap();
        if i == 0 {
            File::open(&pool.mount).unwrap().sync_all().unwrap();
            first_available = available();
        }
    }
    let last_available = available();
    assert!(
        first_available.saturating_sub(last_available) >= 7 << 20,
        "expected at least 7 MiB of append consumption: {first_available} -> {last_available}"
    );
    assert_eq!(file.metadata().unwrap().len(), 1 << 20);
    drop(file);
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(path).unwrap(), data);
    let after = rustix::fs::statvfs(&pool.mount).unwrap();
    assert!(after.f_bavail * after.f_frsize <= last_available);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn two_member_pressure_preserves_acknowledged_files() {
    use std::io::Write;
    use std::os::unix::fs::FileExt;

    // Incompressible and reproducible; each file has distinct contents.
    fn fill_bytes(index: u64, buf: &mut [u8]) {
        let mut word = index + 1;
        for chunk in buf.chunks_exact_mut(8) {
            word ^= word << 13;
            word ^= word >> 7;
            word ^= word << 17;
            chunk.copy_from_slice(&word.to_le_bytes());
        }
    }

    let work = tempfile::tempdir().unwrap().keep();
    {
        let mut pool = Pool::new(&work, "pressure");
        let other = work.join("second.img");
        for path in [&pool.member, &other] {
            let member = File::create(path).unwrap();
            rustix::fs::fallocate(&member, rustix::fs::FallocateFlags::empty(), 0, 64 << 20)
                .unwrap();
        }
        assert_eq!(
            json(pool.create().arg(&other).arg("--no-mount"))["state"],
            "EXPORTED"
        );
        pool.mount_again_on(&[], &[&other]);
        success(
            Command::new("mountpoint")
                .arg("-q")
                .arg(&pool.mount)
                .output()
                .unwrap(),
        );
        let mut data = vec![0; 1 << 20];
        let mut acknowledged = 0;
        let mut full = false;
        let parent = File::open(&pool.mount).unwrap();
        for index in 0..128 {
            fill_bytes(index, &mut data);
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .open(pool.mount.join(format!("data-{index:04}")))
                .unwrap_or_else(|e| panic!("create file {index}: {e}"));
            // One application write: short acceptance or a later failed sync
            // is not the early refusal this workload is meant to check.
            match file.write(&data) {
                Ok(written) => assert_eq!(written, data.len(), "short write to file {index}"),
                Err(error) if error.raw_os_error() == Some(libc::ENOSPC) => {
                    full = true;
                    break;
                }
                Err(error) => panic!("write to file {index} failed without ENOSPC: {error}"),
            }
            file.sync_all()
                .unwrap_or_else(|e| panic!("sync accepted file {index}: {e}"));
            drop(file);
            parent
                .sync_all()
                .unwrap_or_else(|e| panic!("sync directory after file {index}: {e}"));
            acknowledged += 1;
            // Compaction at a just-acknowledged commit previously made even
            // statfs and the first acknowledged file inaccessible.
            rustix::fs::statvfs(&pool.mount)
                .unwrap_or_else(|e| panic!("after {acknowledged} acknowledgements: statvfs: {e}"));
        }
        drop(parent);
        assert!(full, "the paired members did not reach append exhaustion");
        // Current Linux loop results are 108 MiB. Allow room for metadata
        // changes, but catch the old 85–90 MiB asymmetric early refusal.
        assert!(
            acknowledged >= 100,
            "paired 64 MiB members stranded append space: {acknowledged} MiB acknowledged"
        );

        let verify = |mount: &Path, expected: &mut [u8]| {
            for index in 0..acknowledged {
                fill_bytes(index, expected);
                let file = File::open(mount.join(format!("data-{index:04}"))).unwrap();
                assert_eq!(file.metadata().unwrap().len(), expected.len() as u64);
                let mut actual = vec![0; expected.len()];
                file.read_exact_at(&mut actual, 0).unwrap();
                assert!(
                    actual == expected,
                    "wrong bytes for acknowledged file {index}"
                );
            }
        };
        verify(&pool.mount, &mut data);
        let integrity = json(ctl().args(["pool", "integrity-check", &pool.name]));
        assert_eq!(integrity["pass"], true);
        pool.export();
        pool.mount_again_on(&["--read-only"], &[&other]);
        verify(&pool.mount, &mut data);
        pool.export();
        eprintln!(
            "two members: {acknowledged} acknowledged MiB verified live and after read-only reopen"
        );
    }
    fs::remove_dir_all(work).unwrap();
}

#[test]
fn offline_filesystem_snapshot_destroy_refuses_an_unreadable_manifest_before_writes() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use std::os::unix::fs::FileExt;
    use tidefs_local_filesystem::{
        transaction_manifest_object_key, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
    };
    use tidefs_local_object_store::{DeviceIoClass, PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "destroy-snapshot-manifest");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let metadata = work.path().join("reader");
    fs::create_dir(&metadata).unwrap();
    let open = |policy| {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &metadata,
            std::slice::from_ref(&pool.member),
            &pool.name,
            PoolRedundancyPolicy::replicated(1),
            StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]),
            policy,
        )
        .unwrap()
    };
    let (manifest_key, manifest, saved_id, saved_root) = {
        let mut root = open(RecoveryPolicy::default());
        root.create_file("/payload", 0o644).unwrap();
        root.write_file("/payload", 0, b"retained").unwrap();
        let saved = root.create_snapshot("saved").unwrap();
        root.replace_file("/payload", b"current").unwrap();
        root.sync_all().unwrap();
        let manifest_key = transaction_manifest_object_key(saved.source_transaction_id);
        let runtime = root.pool_runtime();
        let manifest = runtime
            .pool()
            .get_with_current_receipt(DeviceIoClass::Metadata, manifest_key)
            .unwrap()
            .unwrap()
            .0;
        let id = runtime
            .dataset_catalog()
            .snapshot_lookup("root@saved")
            .unwrap();
        let saved_root = *runtime.dataset_root(id).unwrap();
        root.close_mounted().unwrap();
        (manifest_key, manifest, id, saved_root)
    };
    let at = record_payload_offset(&pool.member, &manifest_key.as_bytes32(), &manifest);
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.write_all_at(&[manifest[0] ^ 1], at).unwrap();
    raw.sync_all().unwrap();
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&watch, &pool.member, WatchFlags::MODIFY).unwrap();
    let target = format!("{}@saved", pool.name);
    let destroy = || {
        ctl()
            .args(["snapshot", "destroy", &target, "--devices"])
            .arg(&pool.member)
            .output()
            .unwrap()
    };
    let refused = destroy();
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    let no_write = matches!(
        inotify::Reader::new(&watch, &mut buffer).next(),
        Err(rustix::io::Errno::WOULDBLOCK)
    );
    raw.write_all_at(&manifest[..1], at).unwrap();
    raw.sync_all().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("strict read"),
        "{refused:?}"
    );
    assert!(
        no_write,
        "refused snapshot destroy wrote to the Pool member: {refused:?}"
    );
    {
        let root = open(RecoveryPolicy::ReadOnly);
        assert_eq!(
            root.pool_runtime().dataset_root(saved_id),
            Some(&saved_root)
        );
        assert_eq!(root.read_file("/payload").unwrap(), b"current");
    }
    success(destroy());
    let root = open(RecoveryPolicy::ReadOnly);
    assert!(root.pool_runtime().dataset_root(saved_id).is_none());
    assert_eq!(root.read_file("/payload").unwrap(), b"current");
}

#[test]
fn offline_snapshot_prune_authenticates_the_later_target_before_writes() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use std::os::unix::fs::FileExt;
    use tidefs_local_filesystem::{
        transaction_manifest_object_key, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
    };
    use tidefs_local_object_store::{DeviceIoClass, PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "prune-snapshot-manifest");
    let raw = File::options().write(true).open(&pool.member).unwrap();
    raw.set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let metadata = work.path().join("reader");
    fs::create_dir(&metadata).unwrap();
    let open = |policy| {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &metadata,
            std::slice::from_ref(&pool.member),
            &pool.name,
            PoolRedundancyPolicy::replicated(1),
            StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]),
            policy,
        ).unwrap()
    };
    let (key, manifest, selected) = {
        let mut root = open(RecoveryPolicy::default());
        root.create_file("/payload", 0o644).unwrap();
        root.write_file("/payload", 0, b"first!").unwrap();
        let first = root.create_snapshot("first").unwrap();
        root.replace_file("/payload", b"second").unwrap();
        let second = root.create_snapshot("second").unwrap();
        root.replace_file("/payload", b"newest").unwrap();
        root.create_snapshot("newest").unwrap();
        root.replace_file("/payload", b"current").unwrap();
        root.sync_all().unwrap();
        assert_ne!(first.source_transaction_id, second.source_transaction_id);
        let key = transaction_manifest_object_key(second.source_transaction_id);
        let runtime = root.pool_runtime();
        let manifest = runtime.pool().get_with_current_receipt(DeviceIoClass::Metadata, key)
            .unwrap().unwrap().0;
        let selected = ["root@first", "root@second", "root@newest"].map(|name| {
            let id = runtime.dataset_catalog().snapshot_lookup(name).unwrap();
            (id, *runtime.dataset_root(id).unwrap())
        });
        root.close_mounted().unwrap();
        (key, manifest, selected)
    };
    let at = record_payload_offset(&pool.member, &key.as_bytes32(), &manifest);
    raw.write_all_at(&[manifest[0] ^ 1], at).unwrap();
    raw.sync_all().unwrap();
    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&watch, &pool.member, WatchFlags::MODIFY).unwrap();
    let prune = || {
        ctl().args(["snapshot", "prune", &pool.name, "--keep-latest", "1", "--devices"])
            .arg(&pool.member)
            .output().unwrap()
    };
    let refused = prune();
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    let no_write = matches!(inotify::Reader::new(&watch, &mut buffer).next(),
        Err(rustix::io::Errno::WOULDBLOCK));
    raw.write_all_at(&manifest[..1], at).unwrap();
    raw.sync_all().unwrap();

    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("strict read"), "{refused:?}");
    assert!(no_write, "refused snapshot prune wrote to the Pool member: {refused:?}");
    {
        let root = open(RecoveryPolicy::ReadOnly);
        for (id, retained) in &selected {
            assert_eq!(root.pool_runtime().dataset_root(*id), Some(retained));
        }
        assert_eq!(root.read_file("/payload").unwrap(), b"current");
    }
    let report = String::from_utf8(success(prune())).unwrap();
    assert!(report.contains("pruned snapshots: first,second"), "{report}");
    let mut root = open(RecoveryPolicy::ReadOnly);
    for (id, _) in &selected[..2] {
        assert!(root.pool_runtime().dataset_root(*id).is_none());
    }
    assert_eq!(root.pool_runtime().dataset_root(selected[2].0), Some(&selected[2].1));
    assert_eq!(root.extract_snapshot_file_from_open_pool("newest", "/payload").unwrap(), b"newest");
    assert_eq!(root.read_file("/payload").unwrap(), b"current");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_destroy_survives_failed_receipt_delivery() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-snapshot-destroy-receipt");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let volume = format!("{}/data", pool.name);
    json(ctl().args(["volume", "create", &volume, "--size", "4MiB"]));
    let inventory = |pool_name: &str| {
        let report = json(ctl().args(["snapshot", "list", pool_name]));
        let names = |key: &str, field: &str| {
            let mut names: Vec<_> = report[key].as_array().unwrap().iter()
                .map(|row| row[field].as_str().unwrap().to_owned()).collect();
            names.sort();
            names
        };
        (names("snapshots", "name"), names("volume_snapshots", "path"))
    };
    for source in [&pool.name, &volume] {
        for name in ["drop", "keep", "normal"] {
            let snapshot = format!("{source}@{name}");
            success(ctl().args(["snapshot", "create", &snapshot]).output().unwrap());
        }
    }
    assert_eq!(inventory(&pool.name), (
        ["drop", "keep", "normal"].map(str::to_owned).to_vec(),
        ["data@drop", "data@keep", "data@normal"].map(str::to_owned).to_vec(),
    ));
    for (source, is_volume) in [(&pool.name, false), (&volume, true)] {
        for (name, fail_stdout) in [("drop", true), ("normal", false)] {
            let snapshot = format!("{source}@{name}");
            let mut command = ctl();
            command.args(["snapshot", "destroy", &snapshot]);
            let report = if fail_stdout {
                let full = File::options().write(true).open("/dev/full").unwrap();
                let output = command.stdout(Stdio::from(full)).output().unwrap();
                let stderr = String::from_utf8(output.stderr).unwrap();
                assert_eq!(output.status.code(), Some(1), "{stderr}");
                assert!(stderr.contains("failed to write live destroy receipt to stdout:"), "{stderr}");
                assert!(!stderr.contains("panicked"), "{stderr}");
                stderr
            } else {
                let output = command.output().unwrap();
                assert!(output.stderr.is_empty(), "{output:?}");
                String::from_utf8(success(output)).unwrap()
            };
            if is_volume {
                assert!(report.contains(&format!("volume snapshot 'data@{name}'")), "{report}");
                assert!(report.contains("logically destroyed"), "{report}");
                assert!(report.contains("reclaim authority=pool-delete"), "{report}");
                assert!(report.contains("secure_erasure=false"), "{report}");
            } else {
                assert!(report.contains(&format!("snapshot '{name}'")) && report.contains(" destroyed"), "{report}");
            }
        }
    }
    let remaining = (vec!["keep".to_owned()], vec!["data@keep".to_owned()]);
    assert_eq!(inventory(&pool.name), remaining);
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(inventory(&pool.name), remaining);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_mirror_snapshot_destroy_preserves_a_snapshot_with_an_unreadable_manifest() {
    check_live_mirror_snapshot_manifest(false);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_mirror_snapshot_prune_authenticates_the_later_target_before_deletion() {
    check_live_mirror_snapshot_manifest(true);
}

fn check_live_mirror_snapshot_manifest(prune: bool) {
    use std::os::unix::fs::FileExt;
    use tidefs_local_filesystem::{
        transaction_manifest_object_key, LocalFileSystem, RecoveryPolicy, RootAuthenticationKey,
    };
    use tidefs_local_object_store::{DeviceIoClass, PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-snapshot-manifest");
    let secondary = work.path().join("member-1");
    File::create(&secondary).unwrap().set_len(64 << 20).unwrap();
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let members = [pool.member.clone(), secondary.clone()];
    let created =
        json(
            pool.create()
                .arg(&secondary)
                .args(["--redundancy", "replicated=2", "--no-mount"]),
        );
    assert_eq!(created["state"], "EXPORTED");
    let metadata = work.path().join("reader");
    fs::create_dir(&metadata).unwrap();
    let pool_name = pool.name.clone();
    let open = |policy| {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &metadata,
            &members,
            &pool_name,
            PoolRedundancyPolicy::replicated(2),
            StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]),
            policy,
        )
        .unwrap()
    };
    let (manifest_key, manifest, selected) = {
        let mut root = open(RecoveryPolicy::default());
        root.create_file("/payload", 0o644).unwrap();
        root.write_file("/payload", 0, b"first!").unwrap();
        let first = root.create_snapshot("first").unwrap();
        root.replace_file("/payload", b"second").unwrap();
        let second = root.create_snapshot("second").unwrap();
        root.replace_file("/payload", b"newest").unwrap();
        root.create_snapshot("newest").unwrap();
        root.replace_file("/payload", b"current").unwrap();
        root.sync_all().unwrap();
        assert_ne!(first.source_transaction_id, second.source_transaction_id);
        let key = transaction_manifest_object_key(second.source_transaction_id);
        let runtime = root.pool_runtime();
        let manifest = runtime
            .pool()
            .get_with_current_receipt(DeviceIoClass::Metadata, key)
            .unwrap()
            .unwrap()
            .0;
        let selected = ["root@first", "root@second", "root@newest"].map(|name| {
            let id = runtime.dataset_catalog().snapshot_lookup(name).unwrap();
            (id, *runtime.dataset_root(id).unwrap())
        });
        root.close_mounted().unwrap();
        (key, manifest, selected)
    };
    let offsets = members
        .each_ref()
        .map(|member| record_payload_offset(member, &manifest_key.as_bytes32(), &manifest));
    let raws = members
        .each_ref()
        .map(|member| File::options().write(true).open(member).unwrap());
    let write = |first| {
        for (raw, at) in raws.iter().zip(offsets) {
            raw.write_all_at(&[first], at).unwrap();
            raw.sync_all().unwrap();
        }
    };
    let target = format!("{pool_name}@second");
    let delete = || {
        let mut command = ctl();
        if prune {
            command.args(["snapshot", "prune", &pool_name, "--keep-latest", "1"]);
        } else {
            command.args(["snapshot", "destroy", &target]);
        }
        command.output().unwrap()
    };
    pool.mount_again_on(&[], &[&secondary]);
    assert_eq!(fs::read(pool.mount.join("payload")).unwrap(), b"current");
    write(manifest[0] ^ 1);
    let refused = delete();
    write(manifest[0]);
    let live_bytes = fs::read(pool.mount.join("payload")).unwrap();
    pool.export();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert_eq!(live_bytes, b"current");
    {
        let root = open(RecoveryPolicy::ReadOnly);
        for (id, retained) in &selected {
            assert_eq!(root.pool_runtime().dataset_root(*id), Some(retained), "{refused:?}");
        }
    }
    assert!(String::from_utf8_lossy(&refused.stderr).contains("strict read"), "{refused:?}");
    pool.mount_again_on(&[], &[&secondary]);
    let report = String::from_utf8(success(delete())).unwrap();
    if prune {
        assert!(report.contains("pruned snapshots: first,second"), "{report}");
    }
    pool.export();
    let mut root = open(RecoveryPolicy::ReadOnly);
    for (index, (id, retained)) in selected.iter().enumerate() {
        let deleted = index == 1 || (prune && index == 0);
        assert_eq!(root.pool_runtime().dataset_root(*id), (!deleted).then_some(retained));
    }
    assert_eq!(root.extract_snapshot_file_from_open_pool("newest", "/payload").unwrap(), b"newest");
    assert_eq!(root.read_file("/payload").unwrap(), b"current");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_filesystem_snapshot_destroy_selects_one_retained_root() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "destroy-filesystem-snapshot");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let child = format!("{}/child", pool.name);
    let root_snapshot = format!("{}@saved", pool.name);
    let child_snapshot = format!("{child}@saved");
    let held = format!("{child}@held");
    let bookmark = format!("{child}@anchor");
    json(ctl().args(["filesystem", "create", &child]));
    let payload = pool.mount.join("child/payload");
    fs::write(&payload, b"retained child bytes").unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    for target in [&root_snapshot, &child_snapshot, &held] {
        success(ctl().args(["snapshot", "create", target]).output().unwrap());
    }
    success(ctl().args(["snapshot", "hold", &held]).output().unwrap());
    success(ctl().args(["snapshot", "bookmark", "create", &bookmark, "held"]).output().unwrap());
    pool.export();

    let offline = |args: &[&str]| {
        ctl().args(args).arg("--devices").arg(&pool.member).output().unwrap()
    };
    let destroy = |target: &str| offline(&["snapshot", "destroy", target]);
    let media = || {
        let file = File::open(&pool.member).unwrap();
        let stamp = file.metadata().unwrap().modified().unwrap();
        (stamp, blake3::Hasher::new().update_reader(file).unwrap().finalize())
    };
    let refuse = |target: &str, diagnostic: &str| {
        let before = media();
        let output = destroy(target);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(diagnostic), "{output:?}");
        assert_eq!(media(), before, "refused deletion changed the member");
    };
    refuse(&held, "is held");
    refuse(&format!("{child}@missing"), "snapshot not found");
    refuse(&bookmark, "entry is not a snapshot");
    success(offline(&["filesystem", "set", &child, "access.readonly=on"]));
    refuse(&child_snapshot, "filesystem 'child' is read-only");
    success(offline(&["filesystem", "set", &child, "access.readonly=off"]));

    let report = success(destroy(&child_snapshot));
    assert_eq!(report, b"filesystem snapshot 'child@saved' destroyed\n");
    let held_bytes = success(offline(&["snapshot", "extract", &held, "/payload"]));
    assert_eq!(held_bytes, b"retained child bytes");
    let state = |pool: &Pool<'_>| json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member));
    assert_eq!(state(&pool)["state"], "EXPORTED");
    let list = || String::from_utf8(success(offline(&["snapshot", "list", &pool.name]))).unwrap();
    let remaining = list();
    assert!(remaining.contains("'saved'"), "{remaining}");
    assert!(remaining.contains("'child@held'"), "{remaining}");
    assert!(remaining.contains("'child@anchor'"), "{remaining}");
    assert!(!remaining.contains("'child@saved'"), "{remaining}");
    assert_eq!(success(destroy(&root_snapshot)), b"filesystem snapshot 'root@saved' destroyed\n");
    let remaining = list();
    assert!(!remaining.contains("'saved'"), "{remaining}");
    assert!(remaining.contains("'child@held'"), "{remaining}");
    assert_eq!(state(&pool)["state"], "EXPORTED");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn filesystem_snapshot_rollback_refuses_live_writeback_and_reopens_exact_state() {
    use std::io::{Read, Seek, Write};

    let work = tempfile::tempdir().unwrap().keep();
    {
        let mut pool = Pool::new(&work, "rollback");
        assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
        pool.mount_again(&["--writeback-cache"]);
        let target = format!("{}@before", pool.name);
        let payload = pool.mount.join("payload");
        let before = pool.mount.join("before-name");
        let after = pool.mount.join("after-name");
        let old = [0x39; 8192];
        let new = [0xa5; 8192];
        let write = |bytes: &[u8]| {
            let mut file = File::create(&payload).unwrap();
            file.write_all(bytes).unwrap();
            file.sync_all().unwrap();
        };
        let sync_parent = || {
            File::open(payload.parent().unwrap())
                .unwrap()
                .sync_all()
                .unwrap()
        };
        let rollback = |target: &str, member: Option<&Path>| {
            let mut command = ctl();
            command.args(["snapshot", "rollback", target]);
            if let Some(member) = member {
                command.arg("--devices").arg(member);
            }
            command.output().unwrap()
        };
        let refuse = |output: Output, expected: &str| {
            assert!(!output.status.success(), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(expected),
                "{output:?}"
            );
        };

        write(&old);
        fs::hard_link(&payload, &before).unwrap();
        sync_parent();
        success(
            ctl()
                .args(["snapshot", "create", &target])
                .output()
                .unwrap(),
        );
        write(&new);
        fs::rename(&before, &after).unwrap();
        sync_parent();
        let mut warm = File::open(&payload).unwrap();
        let mut bytes = [0; 8192];
        warm.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, new);
        for member in [None, Some(pool.member.as_path())] {
            refuse(
                rollback(&target, member),
                "export the Pool, then retry with --devices",
            );
            warm.rewind().unwrap();
            warm.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, new);
            assert_eq!(fs::read(&after).unwrap(), new);
            assert_eq!(
                fs::metadata(&before).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
        drop(warm);
        pool.export();
        let missing = format!("{}@absent", pool.name);
        refuse(
            rollback(&missing, Some(&pool.member)),
            "no filesystem snapshot",
        );
        let unauthenticated = ctl()
            .args(["snapshot", "rollback", &target, "--devices"])
            .arg(&pool.member)
            .env_remove(KEY)
            .output()
            .unwrap();
        refuse(unauthenticated, "root authentication key is required");
        pool.mount_again(&["--read-only"]);
        assert_eq!(fs::read(&payload).unwrap(), new);
        assert_eq!(fs::read(&after).unwrap(), new);
        pool.export();

        let restored = success(rollback(&target, Some(&pool.member)));
        assert!(String::from_utf8_lossy(&restored).contains("rolled back to snapshot 'before'"));
        pool.mount_again(&["--read-only"]);
        assert_eq!(fs::read(&payload).unwrap(), old);
        assert_eq!(fs::read(&before).unwrap(), old);
        assert_eq!(
            fs::metadata(&after).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        use std::os::unix::fs::MetadataExt;
        let restored = fs::metadata(&payload).unwrap();
        assert_eq!(restored.ino(), fs::metadata(&before).unwrap().ino());
        assert_eq!(restored.nlink(), 2);
        pool.export();
    }
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_rollback_survives_failed_receipt_delivery() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-rollback-receipt");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let volume = format!("{}/data", pool.name);
    let filesystem_snapshot = format!("{}@before", pool.name);
    let volume_snapshot = format!("{volume}@before");
    let path = pool.mount.join("file");
    let write = |bytes| {
        fs::write(&path, bytes).unwrap();
        File::open(&path).unwrap().sync_all().unwrap();
        File::open(path.parent().unwrap()).unwrap().sync_all().unwrap();
    };
    let capacity = || json(ctl().args(["volume", "get", &volume, "space.capacity"]))["value"].clone();
    write(&b"before rollback"[..]);
    json(ctl().args(["volume", "create", &volume, "--size", "4MiB"]));
    for snapshot in [&filesystem_snapshot, &volume_snapshot] {
        success(ctl().args(["snapshot", "create", snapshot]).output().unwrap());
    }
    write(&b"after snapshot"[..]);
    json(ctl().args(["volume", "resize", &volume, "--size", "8MiB"]));
    assert_eq!(fs::read(&path).unwrap(), b"after snapshot");
    assert_eq!(capacity(), 8 << 20);
    for (snapshot, confirmation) in [
        (filesystem_snapshot, "rolled back to snapshot 'before'"),
        (volume_snapshot, "restored to 'data'"),
    ] {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = ctl().args(["snapshot", "rollback", &snapshot])
            .stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write live rollback receipt to stdout:"), "{stderr}");
        assert!(stderr.contains(confirmation) && !stderr.contains("panicked"), "{stderr}");
    }
    assert_eq!(fs::read(&path).unwrap(), b"before rollback");
    assert_eq!(capacity(), 4 << 20);
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&path).unwrap(), b"before rollback");
    assert_eq!(capacity(), 4 << 20);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_filesystem_rollback_refreshes_open_file_and_cached_names() {
    use std::io::{Read, Seek};
    use std::os::unix::fs::MetadataExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-rollback-cache");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let saved = pool.mount.join("saved");
    let current = pool.mount.join("current");
    let old = vec![0x39; 8192];
    let new = vec![0xa5; 12288];
    let sync_root = || {
        File::open(saved.parent().unwrap())
            .unwrap()
            .sync_all()
            .unwrap()
    };
    fs::write(&saved, &old).unwrap();
    File::open(&saved).unwrap().sync_all().unwrap();
    sync_root();
    let target = format!("{}@before", pool.name);
    success(
        ctl()
            .args(["snapshot", "create", &target])
            .output()
            .unwrap(),
    );

    fs::write(&saved, &new).unwrap();
    File::open(&saved).unwrap().sync_all().unwrap();
    fs::rename(&saved, &current).unwrap();
    sync_root();
    let mut opened = File::open(&current).unwrap();
    let inode = opened.metadata().unwrap().ino();
    let read = |file: &mut File| {
        file.rewind().unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        bytes
    };
    assert_eq!(read(&mut opened), new);
    assert_eq!(fs::metadata(&current).unwrap().ino(), inode);
    assert_eq!(
        fs::metadata(&saved).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );

    let rollback = success(
        ctl()
            .args(["snapshot", "rollback", &target])
            .output()
            .unwrap(),
    );
    assert!(String::from_utf8_lossy(&rollback).contains("rolled back to snapshot 'before'"));
    assert_eq!(read(&mut opened), old);
    assert_eq!(opened.metadata().unwrap().len(), old.len() as u64);
    assert_eq!(fs::metadata(&saved).unwrap().ino(), inode);
    assert_eq!(fs::read(&saved).unwrap(), old);
    assert_eq!(
        fs::metadata(&current).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    drop(opened);
    pool.export();

    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&saved).unwrap(), old);
    assert_eq!(fs::metadata(&saved).unwrap().ino(), inode);
    assert_eq!(
        fs::metadata(&current).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_filesystem_rollback_refuses_sync_of_a_discarded_file() {
    use std::os::unix::fs::FileExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-rollback-stale-sync");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let open = |name| {
        File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(pool.mount.join(name))
            .unwrap()
    };
    let survivor = open("survivor");
    survivor.write_all_at(b"snapshot bytes", 0).unwrap();
    survivor.sync_all().unwrap();
    let target = format!("{}@before", pool.name);
    success(
        ctl()
            .args(["snapshot", "create", &target])
            .output()
            .unwrap(),
    );

    let discarded = open("discarded");
    discarded.write_all_at(b"later bytes", 0).unwrap();
    discarded.sync_all().unwrap();
    fs::remove_file(pool.mount.join("discarded")).unwrap();
    // POSIX unlink has removed the name but not this open inode.
    discarded.write_all_at(b"still open", 0).unwrap();
    discarded.sync_data().unwrap();
    discarded.sync_all().unwrap();
    success(
        ctl()
            .args(["snapshot", "rollback", &target])
            .output()
            .unwrap(),
    );
    assert!(!pool.mount.join("discarded").exists());

    for (operation, result) in [
        ("fsync", discarded.sync_all()),
        ("fdatasync", discarded.sync_data()),
    ] {
        assert!(
            matches!(result, Err(ref error) if error.kind() == std::io::ErrorKind::NotFound),
            "{operation} on discarded inode: {result:?}"
        );
    }
    survivor.sync_all().unwrap();
    survivor.sync_data().unwrap();
    let mut bytes = [0; 14];
    survivor.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(&bytes, b"snapshot bytes");
    drop(discarded);
    drop(survivor);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_filesystem_rollback_does_not_restore_a_captured_orphan() {
    use std::io::Read;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "rollback-open-unlink");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let root = File::open(&pool.mount).unwrap();
    let keep = pool.mount.join("keep");
    fs::write(&keep, b"captured linked file").unwrap();
    File::open(&keep).unwrap().sync_all().unwrap();
    let victim = pool.mount.join("victim");
    let mut bytes = vec![0x71; 128 << 10];
    fs::write(&victim, &bytes).unwrap();
    let mut handle = File::options()
        .read(true)
        .write(true)
        .open(&victim)
        .unwrap();
    rustix::fs::fallocate(
        &handle,
        rustix::fs::FallocateFlags::empty(),
        bytes.len() as u64,
        64 << 10,
    )
    .unwrap();
    bytes.resize(192 << 10, 0);
    handle.sync_all().unwrap();
    fs::remove_file(&victim).unwrap();
    root.sync_all().unwrap();
    let target = format!("{}@saved", pool.name);
    success(
        ctl()
            .args(["snapshot", "create", &target])
            .output()
            .unwrap(),
    );
    let mut retained = Vec::new();
    handle.read_to_end(&mut retained).unwrap();
    assert_eq!(retained, bytes);
    drop(handle);
    fs::write(&keep, b"changed linked file!").unwrap();
    File::open(&keep).unwrap().sync_all().unwrap();
    root.sync_all().unwrap();
    drop(root);
    pool.export();

    let metadata = work.path().join("cold");
    fs::create_dir(&metadata).unwrap();
    let members = [pool.member.clone()];
    let open_cold = || {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &metadata,
            &members,
            &pool.name,
            PoolRedundancyPolicy::default(),
            StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]),
            RecoveryPolicy::ReadOnly,
        )
        .unwrap()
    };
    let before = open_cold();
    assert_eq!(before.stats().inode_count, 2);
    let live_used = before.dataset_capacity().used_bytes();
    let live_reserved = before.dataset_capacity().reserved_bytes();
    let runtime = before.pool_runtime();
    let id = runtime
        .dataset_catalog()
        .snapshot_lookup("root@saved")
        .unwrap();
    let retained_root = *runtime.dataset_root(id).unwrap();
    drop(before);

    success(
        ctl()
            .args(["snapshot", "rollback", &target, "--devices"])
            .arg(&pool.member)
            .output()
            .unwrap(),
    );
    // A writable reopen would independently reap zero-link inodes and hide
    // a rollback that selected one. Inspect exactly what rollback selected.
    let mut restored = open_cold();
    assert_eq!(
        restored.read_file("/keep").unwrap(),
        b"captured linked file"
    );
    assert_eq!(
        restored.pool_runtime().dataset_root(id),
        Some(&retained_root)
    );
    assert_eq!(
        restored
            .extract_snapshot_file_from_open_pool("saved", "/keep")
            .unwrap(),
        b"captured linked file"
    );
    assert_eq!(
        restored.stats().inode_count,
        2,
        "rollback restored a captured orphan"
    );
    assert_eq!(restored.dataset_capacity().used_bytes(), live_used);
    assert_eq!(restored.dataset_capacity().reserved_bytes(), live_reserved);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_dataset_create_and_resize_survive_failed_json_delivery() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "dataset-receipt-delivery");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let filesystem = format!("{}/child", pool.name);
    let volume = format!("{}/disk", pool.name);
    let confirm = |args: &[&str], outcome: &str| {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = ctl().args(args).arg("--json").stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains("failed to write live dataset JSON to stdout:"), "{stderr}");
        assert!(stderr.contains(outcome) && !stderr.contains("panicked"), "{stderr}");
    };
    confirm(&["filesystem", "create", &filesystem], "filesystem \"child\" created");
    assert!(pool.mount.join("child").is_dir());
    let guid = |kind, target| json(ctl().args([kind, "get", target, "identity.guid"]))["value"].clone();
    let child_id = guid("filesystem", &filesystem);
    assert!(child_id.is_string(), "{child_id}");
    let capacity = || json(ctl().args(["volume", "get", &volume, "space.capacity"]))["value"].clone();
    confirm(&["volume", "create", &volume, "--size", "4MiB"], "volume \"disk\" created with 4194304 bytes");
    assert_eq!(capacity(), 4 << 20);
    let volume_id = guid("volume", &volume);
    assert!(volume_id.is_string(), "{volume_id}");
    confirm(&["volume", "resize", &volume, "--size", "8MiB"], "volume \"disk\" resized to 8388608 bytes");
    assert_eq!(capacity(), 8 << 20);
    pool.export();
    pool.mount_again(&[]);
    assert_eq!(guid("filesystem", &filesystem), child_id);
    assert_eq!(guid("volume", &volume), volume_id);
    assert_eq!(capacity(), 8 << 20);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_dataset_property_changes_survive_failed_json_delivery() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "property-receipt-delivery");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let volume = format!("{}/vol", pool.name);
    json(ctl().args(["volume", "create", &volume, "--size", "4MiB"]));
    let pool_name = pool.name.clone();
    let changes = [
        ("filesystem", pool_name.as_str(), "space.quota", "space.quota=7MiB", serde_json::json!(7 << 20)),
        ("volume", volume.as_str(), "access.readonly", "access.readonly=on", serde_json::json!(true)),
    ];
    let read = |kind: &str, target: &str, key: &str| json(ctl().args([kind, "get", target, key]))["value"].clone();
    let write = |kind: &str, target: &str, key: &str, assignment: &str, action: &str| {
        let full = File::options().write(true).open("/dev/full").unwrap();
        let output = ctl().args([kind, "set", target, assignment, "--json"])
            .stdout(Stdio::from(full)).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write live property update JSON to stdout:"), "{stderr}");
        assert!(stderr.contains(&format!("property {key:?} {action} on {kind} {target:?}")), "{stderr}");
        assert!(!stderr.contains("panicked") && !stderr.contains("7MiB") && !stderr.contains("7340032"), "{stderr}");
    };
    let before = changes.each_ref().map(|(kind, target, key, ..)| read(*kind, *target, *key));
    for (kind, target, key, assignment, expected) in &changes {
        write(*kind, *target, *key, *assignment, "set");
        assert_eq!(read(*kind, *target, *key), *expected);
    }
    pool.export();
    pool.mount_again(&[]);
    for ((kind, target, key, _, expected), previous) in changes.iter().zip(&before) {
        assert_eq!(read(*kind, *target, *key), *expected);
        let assignment = format!("{key}=-");
        write(*kind, *target, *key, &assignment, "cleared");
        assert_eq!(read(*kind, *target, *key), *previous);
    }
    pool.export();
    pool.mount_again(&[]);
    for ((kind, target, key, ..), previous) in changes.iter().zip(before) {
        assert_eq!(read(*kind, *target, *key), previous);
    }
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_dataset_property_receipts_match_set_and_clear() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "property-receipts");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let uuid = ready_pool_status(&pool.name)["pool_uuid"].clone();
    let volume = format!("{}/vol", pool.name);
    json(ctl().args(["volume", "create", &volume, "--size", "4MiB"]));
    for (kind, target, name, key, set, expected) in [
        ("filesystem", pool.name.as_str(), "root", "space.quota", "space.quota=1MiB", serde_json::json!(1 << 20)),
        ("volume", volume.as_str(), "vol", "access.readonly", "access.readonly=on", serde_json::json!(true)),
    ] {
        let receipt = json(ctl().args([kind, "set", target, set]));
        assert_eq!(receipt["pool_uuid"], uuid, "{receipt}");
        assert_eq!(receipt["pool_name"], pool.name, "{receipt}");
        assert_eq!(receipt["name"], name, "{receipt}");
        assert_eq!(receipt["type"], kind, "{receipt}");
        assert_eq!(receipt["property"], key, "{receipt}");
        assert_eq!(receipt["value"], expected, "{receipt}");
        assert_eq!(receipt["clear"], false, "{receipt}");
        let get = || json(ctl().args([kind, "get", target, key]));
        assert_eq!(get()["value"], expected);
        let cleared = json(ctl().args([kind, "set", target, &format!("{key}=-")]));
        assert_eq!(cleared["pool_uuid"], uuid, "{cleared}");
        assert_eq!(cleared["clear"], true, "{cleared}");
        assert_eq!(cleared.get("value"), Some(&Value::Null), "{cleared}");
        assert_ne!(get()["value"], expected);
    }
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_filesystem_rollback_refuses_a_snapshot_above_the_selected_quota() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "rollback-quota");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let target = format!("{}@saved", pool.name);
    let payload = pool.mount.join("file");
    let saved = vec![0x51; 512 << 10];
    let current = vec![0x72; 64 << 10];
    let write = |bytes| {
        fs::write(&payload, bytes).unwrap();
        File::open(&payload).unwrap().sync_all().unwrap();
    };
    pool.mount_again(&[]);
    write(saved.as_slice());
    success(
        ctl()
            .args(["snapshot", "create", &target])
            .output()
            .unwrap(),
    );
    write(current.as_slice());
    success(
        ctl()
            .args(["filesystem", "set", &pool.name, "space.quota=131072"])
            .output()
            .unwrap(),
    );
    pool.export();

    let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&watch, &pool.member, WatchFlags::MODIFY).unwrap();
    let rollback = |member: &Path| {
        ctl()
            .args(["snapshot", "rollback", &target, "--devices"])
            .arg(member)
            .output()
            .unwrap()
    };
    let refused = rollback(&pool.member);
    assert_eq!(
        refused.status.code(),
        Some(1),
        "rollback bypassed the selected quota: {refused:?}"
    );
    assert!(refused.stdout.is_empty(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("quota exceeded"),
        "{refused:?}"
    );
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    assert!(
        matches!(
            inotify::Reader::new(&watch, &mut buffer).next(),
            Err(rustix::io::Errno::WOULDBLOCK)
        ),
        "refused rollback wrote to the Pool member"
    );
    pool.mount_again(&[]);
    assert_eq!(fs::read(&payload).unwrap(), current);
    success(
        ctl()
            .args(["filesystem", "set", &pool.name, "space.quota=1048576"])
            .output()
            .unwrap(),
    );
    pool.export();

    success(rollback(&pool.member));
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&payload).unwrap(), saved);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn scheduled_snapshot_prune_refuses_without_changing_live_pools() {
    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "scheduled-first");
    let mut second = Pool::new(work.path(), "scheduled-second");
    second.name.clone_from(&first.name);
    let mount = |pool: &Pool<'_>| {
        let created = json(pool.create().arg("--no-mount"));
        fs::create_dir(&pool.mount).unwrap();
        json(ctl().args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
            .arg("--mountpoint").arg(&pool.mount));
        success(ctl().args(["snapshot", "create", &format!("{}@retain", pool.name), "--devices"])
            .arg(&pool.member).output().unwrap());
        created["pool_guid"].as_str().unwrap().replace('-', "")
    };
    let export = |pool: &Pool<'_>| {
        success(ctl().args(["pool", "export", &pool.name, "--devices"])
            .arg(&pool.member).output().unwrap());
    };
    let inventory = |pool: &Pool<'_>| {
        success(ctl().args(["snapshot", "list", &pool.name, "--devices"])
            .arg(&pool.member).output().unwrap())
    };
    let check = |action| {
        let output = ctl().args(["snapshot", "prune-scheduled", action, &first.name]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{action}: {output:?}");
        assert!(output.stdout.is_empty(), "{action}: {output:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    let first_uuid = mount(&first);
    let first_before = inventory(&first);
    let actions = ["policy", "plan", "enable", "disable", "status", "refusals", "results"];
    for action in actions {
        let diagnostic = check(action);
        assert!(diagnostic.contains("live owner for imported pool"), "{diagnostic}");
        assert!(diagnostic.contains(&format!("scheduled snapshot prune {action} is not implemented; no changes made")), "{diagnostic}");
    }
    assert_eq!(inventory(&first), first_before);

    let second_uuid = mount(&second);
    let second_before = inventory(&second);
    assert_ne!(first_uuid, second_uuid);
    for action in actions {
        let diagnostic = check(action);
        assert!(diagnostic.contains("ambiguous live-owner identity"), "{diagnostic}");
        assert!(diagnostic.contains(&first_uuid) && diagnostic.contains(&second_uuid), "{diagnostic}");
    }
    assert_eq!(inventory(&first), first_before);
    assert_eq!(inventory(&second), second_before);

    export(&first);
    export(&second);
    for action in actions {
        let diagnostic = check(action);
        assert!(diagnostic.contains("no live owner manifest"), "{diagnostic}");
    }
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn explicit_members_select_one_live_pool_for_qualified_snapshot_holds() {
    // The usual fixture cleanup exports by name, which is ambiguous if an
    // assertion fails with both owners still running.
    struct ExportByMember<'a>(&'a Pool<'a>);
    impl Drop for ExportByMember<'_> {
        fn drop(&mut self) {
            let pool = self.0;
            let _ = ctl().args(["pool", "export", &pool.name, "--devices"])
                .arg(&pool.member).output();
        }
    }

    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "qualified-first");
    let mut second = Pool::new(work.path(), "qualified-second");
    second.name.clone_from(&first.name);
    let _exports = [ExportByMember(&first), ExportByMember(&second)];
    let child = format!("{}/child", first.name);
    let snapshot = format!("{child}@saved");
    let hold = |operation, member: Option<&Path>| {
        let mut command = ctl();
        command.args(["snapshot", operation, &snapshot]);
        if let Some(member) = member {
            command.arg("--devices").arg(member);
        }
        command.output().unwrap()
    };
    let import = |pool: &Pool<'_>| {
        // The foreground test helper waits by Pool name; that can see the
        // first daemon before the second daemon has published its socket.
        json(ctl().args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
            .arg("--mountpoint").arg(&pool.mount));
    };
    for pool in [&first, &second] {
        json(pool.create().arg("--no-mount"));
        fs::create_dir(&pool.mount).unwrap();
        import(pool);
        let created = json(ctl().args(["filesystem", "create", &child, "--devices"]).arg(&pool.member));
        assert_eq!(created["mountpoint"], pool.mount.join("child").to_str().unwrap());
        success(ctl().args(["snapshot", "create", &snapshot, "--devices"]).arg(&pool.member).output().unwrap());
    }
    let check = |operation, member: &Path, count| {
        let report = String::from_utf8(success(hold(operation, Some(member)))).unwrap();
        assert!(report.contains(&format!("'child@saved' kind=snapshot holds={count}")), "{report}");
    };
    check("hold", &first.member, 1);
    check("hold", &second.member, 1);
    check("hold", &second.member, 2);
    for operation in ["hold", "holds", "release"] {
        let refused = hold(operation, None);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("ambiguous live-owner identity"), "{refused:?}");
    }
    check("holds", &first.member, 1);
    check("holds", &second.member, 2);
    check("release", &second.member, 1);
    check("hold", &second.member, 2);
    check("holds", &first.member, 1);

    success(ctl().args(["pool", "export", &first.name, "--devices"]).arg(&first.member).output().unwrap());
    let digest = || blake3::Hasher::new().update_reader(File::open(&first.member).unwrap()).unwrap().finalize();
    let before = digest();
    // The same-qualified snapshot on the reachable sibling has a different count.
    assert_eq!(String::from_utf8_lossy(&success(hold("holds", Some(&first.member)))),
        "snapshot hold 'child@saved' kind=snapshot holds=1\n");
    let inspect = |target: &str, key: String| {
        ctl().args(["snapshot", "holds", target, "--devices"]).arg(&first.member)
            .env(KEY, key).output().unwrap()
    };
    let missing = inspect(&format!("{child}@missing"), "42".repeat(32));
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    assert!(missing.stdout.is_empty(), "{missing:?}");
    assert!(String::from_utf8_lossy(&missing.stderr).contains("child@missing"), "{missing:?}");
    let wrong_key = inspect(&snapshot, "43".repeat(32));
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
    assert_eq!(digest(), before);
    check("release", &first.member, 0);
    let before = digest();
    let underflow = hold("release", Some(&first.member));
    assert_eq!(underflow.status.code(), Some(1), "{underflow:?}");
    assert!(underflow.stdout.is_empty(), "{underflow:?}");
    assert!(String::from_utf8_lossy(&underflow.stderr).contains("no active holds to release"), "{underflow:?}");
    assert_eq!(digest(), before);
    check("hold", &first.member, 1);
    check("hold", &first.member, 2);
    check("hold", &first.member, 3);
    check("holds", &second.member, 2);
    second.export();
    import(&first);
    check("holds", &first.member, 3);
    first.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_qualified_bookmarks_change_only_the_mounted_child() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "qualified-bookmarks");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let child = format!("{}/child", pool.name);
    let sibling = format!("{}/sibling", pool.name);
    let volume = format!("{}/volume", pool.name);
    for dataset in [&child, &sibling] {
        json(ctl().args(["filesystem", "create", dataset]));
    }
    json(ctl().args(["volume", "create", &volume, "--size", "1MiB"]));
    for dataset in [&pool.name, &child, &sibling] {
        success(ctl().args(["snapshot", "create", &format!("{dataset}@saved")]).output().unwrap());
    }
    let pool_name = pool.name.clone();
    let member = pool.member.clone();
    let list = || json(ctl().args(["snapshot", "list", &pool_name, "--devices"]).arg(&member));
    let edit = |operation: &str, dataset: &str, name: &str, explicit: bool| {
        let target = format!("{dataset}@{name}");
        let mut command = ctl();
        command.args(["snapshot", "bookmark", operation, &target]);
        if operation == "create" {
            command.arg("saved");
        }
        if explicit {
            command.arg("--devices").arg(&member);
        }
        command.output().unwrap()
    };
    let refused = |command: Output, diagnostic: &str| {
        assert_eq!(command.status.code(), Some(1), "{command:?}");
        assert!(command.stdout.is_empty(), "{command:?}");
        assert!(String::from_utf8_lossy(&command.stderr).contains(diagnostic), "{command:?}");
    };
    let initial = list();
    let made = success(edit("create", &child, "anchor", false));
    assert!(String::from_utf8_lossy(&made).contains("bookmark 'child@anchor' created from 'saved'"), "{made:?}");
    let with_bookmark = list();
    let mut filtered = with_bookmark.clone();
    let rows = filtered["snapshots"].as_array_mut().unwrap();
    let anchor = rows.iter().position(|row| row["name"] == "child@anchor").unwrap();
    assert_eq!(rows[anchor]["kind"], "bookmark");
    assert_eq!(rows[anchor]["origin"], "child@saved");
    rows.remove(anchor);
    assert_eq!(filtered, initial);
    refused(edit("delete", &child, "saved", true), "bookmark");
    refused(edit("create", &volume, "anchor", true), "not mounted");
    assert_eq!(list(), with_bookmark);

    let unmount = || success(ctl().args(["filesystem", "unmount", &child]).output().unwrap());
    let parent = work.path().join("bookmark-parent");
    let explicit_child = parent.join("child");
    fs::create_dir_all(&explicit_child).unwrap();
    unmount();
    json(ctl().args(["filesystem", "mount", &child]).arg(&explicit_child));
    let cover = TestTmpfs::mount(&parent, "1m");
    assert!(!explicit_child.exists(), "parent cover did not hide the child");
    let create = edit("create", &child, "new", false);
    let delete = edit("delete", &child, "anchor", true);
    drop(cover);
    assert_eq!(
        [create.status.code(), delete.status.code()],
        [Some(1), Some(1)],
        "bookmark edit admitted a covered filesystem: {create:?}; {delete:?}"
    );
    refused(create, "not mounted");
    refused(delete, "not mounted");
    assert_eq!(list(), with_bookmark);

    let child_mount = pool.mount.join("child");
    unmount();
    refused(edit("create", &child, "new", false), "not mounted");
    refused(edit("delete", &child, "anchor", true), "not mounted");
    json(ctl().args(["filesystem", "mount", &child]).arg(&child_mount).arg("--read-only"));
    refused(edit("create", &child, "new", false), "read-only");
    refused(edit("delete", &child, "anchor", true), "read-only");
    assert_eq!(list(), with_bookmark);
    unmount();
    json(ctl().args(["filesystem", "mount", &child]).arg(&child_mount));
    let deleted = success(edit("delete", &child, "anchor", true));
    assert!(String::from_utf8_lossy(&deleted).contains("bookmark 'child@anchor' deleted"), "{deleted:?}");
    assert_eq!(list(), initial);
    pool.export();
    assert_eq!(list(), initial);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_two_operand_snapshot_holds_require_the_visible_root() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "hold-root");
    let parent = work.path().join("parent");
    fs::create_dir(&parent).unwrap();
    pool.mount = parent.join("root");
    json(pool.create().arg("--mountpoint").arg(&pool.mount));
    let child = format!("{}/child", pool.name);
    json(ctl().args(["filesystem", "create", &child]));
    let root_snapshot = format!("{}@saved", pool.name);
    let child_snapshot = format!("{child}@saved");
    for snapshot in [&root_snapshot, &child_snapshot] {
        success(ctl().args(["snapshot", "create", snapshot]).output().unwrap());
    }
    let legacy = |pool: &Pool<'_>, operation, explicit| {
        let mut command = ctl();
        command.args(["snapshot", operation, &pool.name, "saved"]);
        if explicit {
            command.arg("--devices").arg(&pool.member);
        }
        command.output().unwrap()
    };
    let child_holds = |operation| {
        success(ctl().args(["snapshot", operation, &child_snapshot]).output().unwrap())
    };
    let root_row = b"snapshot hold 'saved' kind=snapshot holds=1\n";
    let child_row = b"snapshot hold 'child@saved' kind=snapshot holds=1\n";
    let inventory = |pool: &Pool<'_>, explicit: bool| {
        let mut command = ctl();
        command.args(["snapshot", "holds", &pool.name]);
        if explicit {
            command.arg("--devices").arg(&pool.member);
        }
        success(command.output().unwrap())
    };
    let both_rows = [child_row.as_slice(), root_row.as_slice()].concat();
    success(legacy(&pool, "hold", false));
    child_holds("hold");
    assert_eq!(success(legacy(&pool, "holds", true)), root_row);
    assert_eq!(child_holds("holds"), child_row);
    assert_eq!(inventory(&pool, false), both_rows);
    for operands in [
        &[pool.name.as_str()][..],
        &[pool.name.as_str(), "saved"],
        &[child_snapshot.as_str()],
    ] {
        for explicit in [false, true] {
            let full = File::options().write(true).open("/dev/full").unwrap();
            let mut command = ctl();
            command.args(["snapshot", "holds"]).args(operands);
            if explicit {
                command.arg("--devices").arg(&pool.member);
            }
            let output = command.stdout(Stdio::from(full)).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{operands:?}: {stderr}");
            assert!(stderr.contains("failed to write live hold report to stdout:"), "{stderr}");
            assert!(!stderr.contains("panicked") && !stderr.contains("refused request"), "{stderr}");
        }
    }
    assert_eq!(inventory(&pool, false), both_rows);
    let assert_root_unmounted = |pool: &Pool<'_>, explicit: bool| {
        for operation in ["holds", "hold", "release"] {
            let output = legacy(pool, operation, explicit);
            assert_eq!(output.status.code(), Some(1), "{operation}: {output:?}");
            assert!(output.stdout.is_empty(), "{operation}: {output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("'root' is not mounted"),
                "{operation}: {output:?}");
        }
    };
    pool.export();

    // The named child is now the primary carrier. Neither name-only nor
    // explicit selection of this Pool may substitute it for the root.
    pool.mount_dataset_again(Some("child"), &[], &[]);
    assert_eq!(child_holds("holds"), child_row);
    for explicit in [false, true] {
        let listed = inventory(&pool, explicit);
        assert_eq!(listed, child_row, "{}", String::from_utf8_lossy(&listed));
        assert_root_unmounted(&pool, explicit);
        assert_eq!(child_holds("holds"), child_row);
    }
    pool.export();
    assert_eq!(inventory(&pool, true), both_rows);
    assert_eq!(success(legacy(&pool, "holds", true)), root_row);
    pool.mount_again(&[]);
    assert_eq!(success(legacy(&pool, "holds", false)), root_row);
    let cover = TestTmpfs::mount(&parent, "1m");
    assert!(!pool.mount.exists());
    assert_root_unmounted(&pool, false);
    drop(cover);
    assert_eq!(success(legacy(&pool, "holds", false)), root_row);
    success(legacy(&pool, "release", true));
    assert_eq!(success(legacy(&pool, "holds", false)), b"snapshot hold 'saved' kind=snapshot holds=0\n");
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_qualified_snapshot_holds_change_only_the_mounted_child() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "qualified-holds");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let child = format!("{}/child", pool.name);
    let root_snapshot = format!("{}@saved", pool.name);
    let child_snapshot = format!("{child}@saved");
    let mount = pool.mount.join("child");
    let created = json(ctl().args(["filesystem", "create", &child]));
    assert_eq!(created["mountpoint"], mount.to_str().unwrap());
    for snapshot in [&root_snapshot, &child_snapshot] {
        success(ctl().args(["snapshot", "create", snapshot]).output().unwrap());
    }
    let qualified = |operation| ctl().args(["snapshot", operation, &child_snapshot]).output().unwrap();
    let root_holds = || success(ctl().args(["snapshot", "holds", &pool.name, "saved"]).output().unwrap());
    let check_child = |operation, count| {
        let output = String::from_utf8(success(qualified(operation))).unwrap();
        assert!(output.contains(&format!("'child@saved' kind=snapshot holds={count}")), "{output}");
    };
    let assert_refused = |operation, why: &str| {
        let output = qualified(operation);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(why), "{output:?}");
    };

    success(ctl().args(["snapshot", "hold", &pool.name, "saved"]).output().unwrap());
    let root_before = root_holds();
    check_child("hold", 1);
    check_child("holds", 1);
    assert_eq!(root_holds(), root_before);
    let unmount = || success(ctl().args(["filesystem", "unmount", &child]).output().unwrap());
    unmount();
    for operation in ["hold", "release", "holds"] {
        assert_refused(operation, "not mounted");
    }
    json(ctl().args(["filesystem", "mount", &child]).arg(&mount).arg("--read-only"));
    check_child("holds", 1);
    for operation in ["hold", "release"] {
        assert_refused(operation, "read-only");
    }
    unmount();
    json(ctl().args(["filesystem", "mount", &child]).arg(&mount));
    check_child("release", 0);
    check_child("holds", 0);
    assert_eq!(root_holds(), root_before);
    pool.export();
    let rows = success(ctl().args(["snapshot", "holds", &child_snapshot, "--devices"])
        .arg(&pool.member).output().unwrap());
    assert_eq!(rows, b"snapshot hold 'child@saved' kind=snapshot holds=0\n");
    let offline = |operation: &str, selector: &str| {
        let mut command = ctl();
        command.args(["snapshot", operation, selector, "--devices"]).arg(&pool.member);
        command
    };
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    for denied in [
        offline("hold", &format!("{child}@missing")).output().unwrap(),
        offline("hold", &child_snapshot).env(KEY, "43".repeat(32)).output().unwrap(),
    ] {
        assert_eq!(denied.status.code(), Some(1), "{denied:?}");
        assert!(denied.stdout.is_empty(), "{denied:?}");
    }
    assert_eq!(digest(), before);

    let set = |property| success(ctl().args(["filesystem", "set", &child, property, "--devices"])
        .arg(&pool.member).output().unwrap());
    set("access.readonly=true");
    let before = digest();
    let denied = offline("hold", &child_snapshot).output().unwrap();
    assert_eq!(denied.status.code(), Some(1), "{denied:?}");
    assert!(denied.stdout.is_empty(), "{denied:?}");
    assert!(String::from_utf8_lossy(&denied.stderr).contains("read-only"), "{denied:?}");
    assert_eq!(digest(), before);
    set("access.readonly=false");
    success(offline("hold", &child_snapshot).output().unwrap());
    let root = success(ctl().args(["snapshot", "holds", &pool.name, "saved", "--devices"])
        .arg(&pool.member).output().unwrap());
    assert_eq!(root, root_before);
    assert_eq!(success(offline("holds", &child_snapshot).output().unwrap()),
        b"snapshot hold 'child@saved' kind=snapshot holds=1\n");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_commands_require_one_owner_for_a_pool_name() {
    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "hold-first");
    let mut second = Pool::new(work.path(), "hold-second");
    second.name.clone_from(&first.name);
    let target = format!("{}@saved", first.name);
    let cut = format!("{}@cut", first.name);
    let expired = format!("{}@expired", first.name);
    let cut_command = |operation| ctl().args(["snapshot", operation, &cut]).output().unwrap();
    let prune = |keep| ctl().args(["snapshot", "prune", &first.name, "--keep-latest", keep]).output().unwrap();
    let list_snapshots = |pool: &Pool<'_>| {
        success(ctl().args(["snapshot", "list", &pool.name, "--devices"]).arg(&pool.member).output().unwrap())
    };
    let snapshot = |operation, member: Option<&Path>| {
        let mut command = ctl();
        command.args(["snapshot", operation, &first.name, "saved"]);
        if let Some(member) = member {
            command.arg("--devices").arg(member);
        }
        command.output().unwrap()
    };
    let prepare = |pool: &Pool<'_>, retained: u8, live: u8| {
        let created = json(pool.create().arg("--no-mount"));
        fs::create_dir(&pool.mount).unwrap();
        json(ctl().args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
            .arg("--mountpoint").arg(&pool.mount));
        let payload = pool.mount.join("payload");
        let publish = |byte: u8| {
            fs::write(&payload, [byte; 8]).unwrap();
            File::open(&payload).unwrap().sync_all().unwrap();
        };
        publish(retained);
        for snapshot in [&expired, &target, &cut] {
            success(ctl().args(["snapshot", "create", snapshot, "--devices"]).arg(&pool.member).output().unwrap());
        }
        publish(live);
        created["pool_guid"].as_str().unwrap().replace('-', "")
    };
    let first_uuid = prepare(&first, 1, 2);
    success(snapshot("hold", None));
    let second_uuid = prepare(&second, 3, 4);
    assert_ne!(first_uuid, second_uuid);
    success(snapshot("hold", Some(&second.member)));
    success(snapshot("hold", Some(&second.member)));

    let held = |member| success(snapshot("holds", Some(member)));
    let before = [held(&first.member), held(&second.member)];
    assert!(String::from_utf8_lossy(&before[0]).contains("holds=1"));
    assert!(String::from_utf8_lossy(&before[1]).contains("holds=2"));
    let inventory = [list_snapshots(&first), list_snapshots(&second)];
    for operation in ["holds", "hold", "release", "destroy", "rollback", "prune"] {
        let output = match operation {
            "destroy" | "rollback" => cut_command(operation),
            "prune" => prune("1"),
            _ => snapshot(operation, None),
        };
        assert_eq!(output.status.code(), Some(1), "snapshot {operation}: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("ambiguous live-owner identity"), "{error}");
        assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{error}");
    }
    assert_eq!([held(&first.member), held(&second.member)], before);
    assert_eq!([list_snapshots(&first), list_snapshots(&second)], inventory);
    assert_eq!(fs::read(first.mount.join("payload")).unwrap(), [2; 8]);
    assert_eq!(fs::read(second.mount.join("payload")).unwrap(), [4; 8]);

    success(ctl().args(["pool", "export", &first.name, "--devices"]).arg(&first.member).output().unwrap());
    assert_eq!(success(snapshot("holds", None)), before[1]);
    success(snapshot("release", None));
    assert!(String::from_utf8_lossy(&held(&second.member)).contains("holds=1"));
    assert!(String::from_utf8_lossy(&held(&first.member)).contains("holds=1"));
    success(cut_command("rollback"));
    assert_eq!(fs::read(second.mount.join("payload")).unwrap(), [3; 8]);
    success(cut_command("destroy"));
    assert!(!String::from_utf8_lossy(&list_snapshots(&second)).contains("snapshot 'cut'"));
    assert!(String::from_utf8_lossy(&list_snapshots(&first)).contains("snapshot entry 'cut'"));
    let exported = list_snapshots(&first);
    assert!(String::from_utf8_lossy(&exported).contains("snapshot entry 'expired'"));
    assert!(String::from_utf8_lossy(&list_snapshots(&second)).contains("snapshot 'expired'"));
    let report = success(prune("1"));
    assert!(String::from_utf8_lossy(&report).contains("pruned snapshots: expired\n"));
    let remaining = list_snapshots(&second);
    let remaining = String::from_utf8_lossy(&remaining);
    assert!(!remaining.contains("snapshot 'expired'"), "{remaining}");
    assert!(remaining.contains("snapshot 'saved'"), "{remaining}");
    let report = success(prune("0"));
    assert!(String::from_utf8_lossy(&report).contains("skipped held snapshots: saved"));
    assert_eq!(list_snapshots(&second), remaining.as_bytes());
    assert_eq!(list_snapshots(&first), exported);
    second.export();
    second.mount_again(&["--read-only"]);
    let refused = prune("0");
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("read-only"), "{refused:?}");
    assert_eq!(list_snapshots(&second), remaining.as_bytes());
    second.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_snapshot_holds_survive_owner_loss_until_explicit_release() {
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;

    let work = tempfile::tempdir().unwrap().keep();
    let mut pool = Pool::new(&work, "retention");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let name = pool.name.clone();
    let target = format!("{name}@retained");
    let payload = pool.mount.join("payload");
    let extracted = work.join("extract");
    let old = [0x39; 8192];
    let new = [0xa5; 8192];
    let write = |bytes: &[u8]| {
        let mut file = File::create(&payload).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
    };
    let admin = |op, entry| {
        let mut cmd = ctl();
        cmd.args(["snapshot", op, &name]);
        if let Some(entry) = entry {
            cmd.arg(entry);
        }
        cmd.output().unwrap()
    };
    let refused = |out: Output, why: &str| {
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(why),
            "{out:?}"
        );
    };
    let hold_line = |count| format!("snapshot hold 'retained' kind=snapshot holds={count}");
    let check = |out: Output, text: &str| {
        assert_eq!(String::from_utf8(success(out)).unwrap().trim(), text);
    };
    let cut = |pool: &mut Pool<'_>| {
        let mut owner = pool.child.take().unwrap();
        owner.kill().unwrap();
        assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
        success(Command::new("umount").arg(&pool.mount).output().unwrap());
    };
    let destroy = || {
        ctl()
            .args(["snapshot", "destroy", &target])
            .output()
            .unwrap()
    };

    write(&old);
    success(
        ctl()
            .args(["snapshot", "create", &target])
            .output()
            .unwrap(),
    );
    write(&new);
    check(
        admin("hold", Some("retained")),
        &format!("{} held", hold_line(1)),
    );
    check(
        admin("hold", Some("retained")),
        &format!("{} held", hold_line(2)),
    );
    cut(&mut pool);

    pool.mount_again(&[]);
    check(admin("holds", None), &hold_line(2));
    refused(destroy(), "2 active hold(s)");
    success(
        ctl()
            .args(["snapshot", "extract", &target, "payload", "-o"])
            .arg(&extracted)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(&extracted).unwrap(), old);
    assert_eq!(fs::read(&payload).unwrap(), new);
    check(
        admin("release", Some("retained")),
        &format!("{} released", hold_line(1)),
    );
    cut(&mut pool);

    pool.mount_again(&["--read-only"]);
    check(admin("holds", Some("retained")), &hold_line(1));
    refused(admin("hold", Some("retained")), "read-only");
    refused(admin("release", Some("retained")), "read-only");
    check(admin("holds", None), &hold_line(1));
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    pool.mount_again(&[]);
    refused(destroy(), "1 active hold(s)");
    check(
        admin("release", Some("retained")),
        &format!("{} released", hold_line(0)),
    );
    refused(admin("release", Some("retained")), "no active holds");
    check(admin("holds", None), "no snapshot holds");
    success(destroy());
    assert_eq!(fs::read(&payload).unwrap(), new);
    pool.export();
    drop(pool);
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_retirement_omits_unlinked_payload_but_preserves_snapshot() {
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap().keep();
    let mut pool = Pool::new(&work, "retired-payload");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let guard = pool.mount.join("guard");
    let extracted = work.join("snapshot-guard");
    let victim = pool.mount.join("victim");
    let checkpoint_dir = work.join("maintenance");
    fs::create_dir(&checkpoint_dir).unwrap();
    let mut payload = vec![0_u8; 1 << 20];
    let mut word = 0xb55a_a51e_b451_0eff_u64;
    for chunk in payload.chunks_exact_mut(8) {
        word ^= word << 13;
        word ^= word >> 7;
        word ^= word << 17;
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    let sync_root = || File::open(&pool.mount).unwrap().sync_all().unwrap();
    fs::write(&guard, &payload).unwrap();
    File::open(&guard).unwrap().sync_all().unwrap();
    sync_root();
    success(
        ctl()
            .args(["snapshot", "create", &format!("{}@retained", pool.name)])
            .output()
            .unwrap(),
    );
    payload.iter_mut().for_each(|byte| *byte ^= 0x96);
    fs::write(&victim, &payload).unwrap();
    File::open(&victim).unwrap().sync_all().unwrap();
    sync_root();
    pool.export();
    let inspect = |pool: &Pool<'_>| {
        PoolRuntime::open_block_devices(
            &checkpoint_dir,
            std::slice::from_ref(&pool.member),
            &pool.name,
            PoolRedundancyPolicy::default(),
            &StoreOptions::default(),
        )
        .unwrap()
    };
    let owner = inspect(&pool);
    let raw = owner.pool().raw_primary_store();
    let victim_locations = raw
        .list_keys()
        .into_iter()
        .filter_map(|key| {
            let location = raw.location_of(key)?;
            let matches_victim = location.payload_len >= 64 << 10
                && raw
                    .get_at_location(location)
                    .unwrap()
                    .windows(4096)
                    .any(|sample| sample == &payload[..4096]);
            matches_victim.then_some(location)
        })
        .collect::<Vec<_>>();
    assert!(
        !victim_locations.is_empty(),
        "could not locate acknowledged file payload"
    );
    drop(owner);
    pool.mount_again(&[]);
    fs::remove_file(&victim).unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    let mut owner = inspect(&pool);
    let protected = owner.canonical_root_object_keys().unwrap();
    let report = owner.pool_mut().compact_retaining(&protected, &[]).unwrap();
    assert!(report.raw_checkpoint_bytes > 0);
    drop(owner);
    let owner = inspect(&pool);
    for location in victim_locations {
        assert!(
            !owner
                .pool()
                .raw_primary_store()
                .version_locations_of(location.key)
                .contains(&location),
            "retired mounted payload remained in checkpoint: {location:?}"
        );
    }
    drop(owner);
    pool.mount_again(&["--read-only"]);
    assert!(!victim.exists());
    let expected = payload
        .into_iter()
        .map(|byte| byte ^ 0x96)
        .collect::<Vec<_>>();
    assert_eq!(fs::read(&guard).unwrap(), expected);
    success(
        ctl()
            .args([
                "snapshot",
                "extract",
                &format!("{}@retained", pool.name),
                "guard",
                "-o",
            ])
            .arg(&extracted)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(extracted).unwrap(), expected);
    pool.export();
    drop(pool);
    fs::remove_dir_all(work).unwrap();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_closed_unlink_and_last_close_have_distinct_orphan_lifetimes() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "orphan-lifetime");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let root = File::open(&pool.mount).unwrap();
    let scratch = pool.mount.join("scratch");
    for i in 0..12u8 {
        fs::write(&scratch, [i; 4096]).unwrap();
        File::open(&scratch).unwrap().sync_all().unwrap();
        fs::remove_file(&scratch).unwrap();
        root.sync_all().unwrap();
    }
    let guard = pool.mount.join("guard");
    fs::write(&guard, b"retained open handle").unwrap();
    let mut handle = File::open(&guard).unwrap();
    handle.sync_all().unwrap();
    fs::remove_file(&guard).unwrap();
    root.sync_all().unwrap();
    assert!(!guard.exists());
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut handle, &mut bytes).unwrap();
    assert_eq!(bytes, b"retained open handle");
    drop(handle);
    root.sync_all().unwrap();
    drop(root);
    pool.export();

    let dir = work.path().join("inspect");
    fs::create_dir(&dir).unwrap();
    let runtime = PoolRuntime::open_block_devices(
        &dir,
        std::slice::from_ref(&pool.member),
        &pool.name,
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .unwrap();
    let raw = runtime.pool().raw_primary_store();
    let key = tidefs_local_filesystem::orphan_index_object_key();
    let versions = raw.version_locations_of(key);
    assert!(
        !versions.is_empty(),
        "the open zero-link inode needs a recovery marker"
    );
    for version in versions {
        let encoded = raw.get_at_location(version).unwrap();
        assert_eq!(
            u32::from_le_bytes(encoded[..4].try_into().unwrap()),
            1,
            "only the retained inode belongs in the orphan index"
        );
    }
    assert!(
        !raw.contains_key(key),
        "last close must remove the derivative marker"
    );
    drop(runtime);
    // Do not allow mount-time orphan cleanup to conceal a failed last close.
    let cold = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        &dir,
        std::slice::from_ref(&pool.member),
        &pool.name,
        PoolRedundancyPolicy::default(),
        StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]),
        RecoveryPolicy::ReadOnly,
    )
    .unwrap();
    assert_eq!(cold.stats().inode_count, 1, "only the root may remain");
    drop(cold);
    pool.mount_again(&["--read-only"]);
    assert!(!scratch.exists() && !guard.exists());
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_mirror_last_close_clears_the_orphan_receipt() {
    check_mounted_mirror_orphan_cleanup(MirrorOrphanExit::Close);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_mirror_recovers_the_orphan_after_owner_loss() {
    check_mounted_mirror_orphan_cleanup(MirrorOrphanExit::OwnerLoss);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_mirror_rollback_retires_the_discarded_orphan_receipt() {
    check_mounted_mirror_orphan_cleanup(MirrorOrphanExit::Rollback);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MirrorOrphanExit {
    Close,
    OwnerLoss,
    Rollback,
}

fn check_mounted_mirror_orphan_cleanup(exit: MirrorOrphanExit) {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{DeviceIoClass, PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "mirror-orphan-last-close");
    let secondary = work.path().join("member-1");
    File::create(&secondary).unwrap().set_len(64 << 20).unwrap();
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let members = [pool.member.clone(), secondary.clone()];
    assert_eq!(
        json(
            pool.create()
                .arg(&secondary)
                .args(["--redundancy", "replicated=2", "--no-mount"])
        )["state"],
        "EXPORTED"
    );

    pool.mount_again_on(&[], &[&secondary]);
    let root = File::open(&pool.mount).unwrap();
    let keep = pool.mount.join("keep");
    fs::write(&keep, b"unrelated mounted data").unwrap();
    File::open(&keep).unwrap().sync_all().unwrap();
    let target = format!("{}@before", pool.name);
    if exit == MirrorOrphanExit::Rollback {
        success(
            ctl()
                .args(["snapshot", "create", &target])
                .output()
                .unwrap(),
        );
    }
    let victim = pool.mount.join("victim");
    fs::write(&victim, b"still read through the handle").unwrap();
    let mut handle = File::open(&victim).unwrap();
    handle.sync_all().unwrap();
    fs::remove_file(&victim).unwrap();
    root.sync_all().unwrap();
    let mut retained = Vec::new();
    handle.read_to_end(&mut retained).unwrap();
    assert_eq!(retained, b"still read through the handle");

    let metadata = work.path().join("cold");
    fs::create_dir(&metadata).unwrap();
    let name = pool.name.clone();
    let open_cold = || {
        LocalFileSystem::open_with_block_devices_and_recovery_policy(
            &metadata,
            &members,
            &name,
            PoolRedundancyPolicy::replicated(2),
            StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]),
            RecoveryPolicy::ReadOnly,
        )
        .unwrap()
    };
    let key = tidefs_local_filesystem::orphan_index_object_key();
    if exit == MirrorOrphanExit::Rollback {
        success(
            ctl()
                .args(["snapshot", "rollback", &target])
                .output()
                .unwrap(),
        );
    }
    if exit != MirrorOrphanExit::Close {
        let mut owner = pool.child.take().unwrap();
        owner.kill().unwrap();
        assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
        drop(handle);
        drop(root);
        success(Command::new("umount").arg(&pool.mount).output().unwrap());

        if exit == MirrorOrphanExit::OwnerLoss {
            let interrupted = open_cold();
            assert_eq!(
                interrupted.stats().inode_count,
                3,
                "the cut must leave the orphan selected"
            );
            let (marker, receipt) = interrupted
                .pool_runtime()
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, key)
                .unwrap()
                .unwrap();
            assert_eq!(receipt.targets.len(), 2);
            assert_eq!(u32::from_le_bytes(marker[..4].try_into().unwrap()), 1);
            drop(interrupted);

            pool.mount_again_on(&[], &[&secondary]);
            assert_eq!(fs::read(&keep).unwrap(), b"unrelated mounted data");
            assert!(!victim.exists());
        }
    } else {
        drop(handle);
        root.sync_all().unwrap();
        drop(root);
    }
    if exit != MirrorOrphanExit::Rollback {
        pool.export();
    }

    let cold = open_cold();
    let raw = cold.pool_runtime().pool();
    assert!(
        !raw.raw_primary_store().version_locations_of(key).is_empty(),
        "open unlink did not publish an orphan marker"
    );
    assert_eq!(cold.stats().inode_count, 2);
    assert_eq!(cold.read_file("/keep").unwrap(), b"unrelated mounted data");
    assert!(
        raw.placement_receipt_for_key(DeviceIoClass::Data, key)
            .unwrap()
            .is_none(),
        "cleanup left a current orphan marker receipt on the mirror ({exit:?})"
    );
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_reuse_with_snapshot_without_export() {
    use std::os::unix::fs::FileExt;
    use std::os::unix::process::ExitStatusExt;

    const MIB: usize = 1 << 20;
    const CAPACITY: usize = 64 * MIB;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "online-reuse");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(CAPACITY as u64)
        .unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let snapshot = format!("{}/root@saved", pool.name);
    let guard = pool.mount.join("guard");
    let victim = pool.mount.join("working");
    let mut rng = 0xb55a_a51e_b451_0eff_u64;
    let mut bytes = vec![0_u8; MIB];
    let mut write = |path: &Path| {
        for chunk in bytes.chunks_exact_mut(8) {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            chunk.copy_from_slice(&rng.to_le_bytes());
        }
        fs::write(path, &bytes).unwrap();
        File::open(path).unwrap().sync_all().unwrap();
        bytes.clone()
    };
    let root = File::open(&pool.mount).unwrap();
    let guard_bytes = write(&guard);
    root.sync_all().unwrap();
    success(
        ctl()
            .args(["snapshot", "create", &snapshot])
            .output()
            .unwrap(),
    );

    // Incompressible data, always one live scratch file. The on-disk selector
    // epoch is a second observation; advancing only logical offsets cannot pass.
    let media = File::open(&pool.member).unwrap();
    let selector = || -> (u64, u64) {
        let mut bytes = [0; 24];
        // The raw member layout has two fixed selector sectors.
        [274_432, 278_528]
            .into_iter()
            .filter_map(|offset| {
                media.read_exact_at(&mut bytes, offset).unwrap();
                (&bytes[..8] == b"TFRAWSEL").then(|| {
                    (
                        u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
                        u64::from_le_bytes(bytes[16..].try_into().unwrap()),
                    )
                })
            })
            .max()
            .unwrap_or_default()
    };
    let mut last = Vec::new();
    let mut prior = selector();
    let mut reused = false;
    for i in 0..(5 * CAPACITY / MIB) {
        if i != 0 {
            fs::remove_file(&victim).unwrap();
            root.sync_all().unwrap();
        }
        let current = selector();
        if current.0 > prior.0 {
            reused |= current.1 < prior.1;
            prior = current;
        }
        eprintln!("mounted reuse before write {i}: raw selector {current:?}");
        last = write(&victim);
        root.sync_all().unwrap();
        // Give the ordinary bounded idle maintainer a quiescent owner.
        thread::sleep(Duration::from_millis(1150));
    }
    assert!(reused, "no checkpoint reused an earlier descriptor range");
    drop(root);
    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&victim).unwrap(), last);
    assert_eq!(fs::read(&guard).unwrap(), guard_bytes);
    let output = work.path().join("extract");
    success(
        ctl()
            .args([
                "snapshot",
                "extract",
                &format!("{}@saved", pool.name),
                "guard",
                "-o",
            ])
            .arg(&output)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(output).unwrap(), guard_bytes);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_overwrites_recycle_a_half_live_raw_member_without_idling() {
    assert_mounted_raw_overwrite_recycling(64, 16, 8, 128);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_overwrites_recycle_above_the_raw_control_reserve() {
    assert_mounted_raw_overwrite_recycling(256, 64, 32, 384);
}

fn assert_mounted_raw_overwrite_recycling(member_mib: usize, guard_mib: u64, pages: usize, turns: usize) {
    use std::{os::unix::fs::FileExt, os::unix::process::ExitStatusExt};

    const MIB: usize = 1 << 20;
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), &format!("retained-overwrite-{member_mib}"));
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len((member_mib * MIB) as u64)
        .unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);

    let block = |tag: u64| {
        let mut bytes = vec![0; MIB];
        blake3::Hasher::new()
            .update(&tag.to_le_bytes())
            .finalize_xof()
            .fill(&mut bytes);
        bytes
    };
    let write = |file: &File, page, bytes: &[u8]| {
        file.write_all_at(bytes, (page * MIB) as u64).unwrap();
        file.sync_all().unwrap();
    };
    let guard = pool.mount.join("guard");
    let name = pool.mount.join("working");
    let guard_file = File::create(&guard).unwrap();
    let working = File::create(&name).unwrap();
    let guards: Vec<_> = (0..guard_mib).map(block).collect();
    let saved: Vec<_> = (guard_mib..guard_mib + pages as u64).map(block).collect();
    for (page, bytes) in guards.iter().enumerate() {
        write(&guard_file, page, bytes);
    }
    for (page, bytes) in saved.iter().enumerate() {
        write(&working, page, bytes);
    }
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let target = format!("{}@saved", pool.name);
    success(
        ctl()
            .args(["snapshot", "create", &target])
            .output()
            .unwrap(),
    );

    // No reopen, unlink, or idle interval. Each overwrite on the same
    // descriptor is acknowledged while the original snapshot remains pinned.
    let mut live = saved.clone();
    for turn in 0..turns {
        let page = turn % pages;
        let bytes = block(1000 + turn as u64);
        write(&working, page, &bytes);
        live[page] = bytes;
    }

    let mut owner = pool.child.take().unwrap();
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(libc::SIGKILL));
    drop(working);
    drop(guard_file);
    success(Command::new("umount").arg(&pool.mount).output().unwrap());
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&name).unwrap(), live.concat());
    assert_eq!(fs::read(&guard).unwrap(), guards.concat());
    let extracted = work.path().join("extracted");
    success(
        ctl()
            .args(["snapshot", "extract", &target, "working", "-o"])
            .arg(&extracted)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(extracted).unwrap(), saved.concat());
    pool.export();
}

fn bounded_mount_ctl(path: &Path, args: &[&str]) -> Output {
    // Capture only our mount's kernel connection before a regression can
    // block lookup in it. Abort it on timeout so the fixture can unwind.
    let mount = success(
        Command::new("findmnt")
            .args(["-nr", "-o", "MAJ:MIN,FSTYPE", "--mountpoint"])
            .arg(path)
            .output()
            .unwrap(),
    );
    let mount = String::from_utf8(mount).unwrap();
    let (device, kind) = mount.trim().split_once(' ').unwrap();
    assert!(kind == "fuse" || kind.starts_with("fuse."));
    let minor: u32 = device.strip_prefix("0:").unwrap().parse().unwrap();
    let result = Command::new("timeout")
        .args(["-k", "2", "12", env!("CARGO_BIN_EXE_tidefsctl")])
        .args(args)
        .env(KEY, "42".repeat(32))
        .output()
        .unwrap();
    if matches!(result.status.code(), Some(124 | 137)) {
        fs::write(format!("/sys/fs/fuse/connections/{minor}/abort"), b"1").unwrap();
        panic!("snapshot output blocked on its own FUSE engine: {result:?}");
    }
    result
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_outputs_resolve_relative_paths_from_the_caller() {
    use std::os::unix::ffi::OsStrExt as _;

    let work = tempfile::tempdir().unwrap();
    let owner = work.path().join("owner");
    let caller = work.path().join("caller");
    fs::create_dir(&owner).unwrap();
    fs::create_dir(&caller).unwrap();
    let mut pool = Pool::new(work.path(), "snapshot-output-cwd");
    json(pool.create().arg("--no-mount"));
    pool.mount_dataset_again_from(None, &[], &[], Some(&owner));
    let pid = pool.child.as_ref().unwrap().id();
    assert_eq!(fs::read_link(format!("/proc/{pid}/cwd")).unwrap(), owner);

    let saved = b"source for caller-relative snapshot output";
    let file = pool.mount.join("file");
    fs::write(&file, saved).unwrap();
    File::open(file).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let target = format!("{}@saved", pool.name);
    success(ctl().args(["snapshot", "create", &target]).output().unwrap());

    let check = |command: &mut Command, name: &str| {
        let mut run = || command.current_dir(&caller).output().unwrap();
        success(run());
        let path = caller.join(name);
        assert!(
            path.is_file(),
            "caller output is missing; owner contains it: {}",
            owner.join(name).exists()
        );
        assert!(!owner.join(name).exists());
        let bytes = fs::read(&path).unwrap();
        let existing = run();
        assert_eq!(existing.status.code(), Some(1), "{existing:?}");
        assert!(String::from_utf8_lossy(&existing.stderr).contains("requires a new output file"));
        assert_eq!(fs::read(path).unwrap(), bytes);
        bytes
    };
    let mut extract = ctl();
    extract.args(["snapshot", "extract", &target, "file", "-o", "extract.bin"]);
    assert_eq!(check(&mut extract, "extract.bin"), saved);
    let invalid = ctl()
        .args(["snapshot", "extract", &target, "file", "-o"])
        .arg(std::ffi::OsStr::from_bytes(b"not-utf8-\xff"))
        .current_dir(&caller)
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(1), "{invalid:?}");
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("must be valid UTF-8"));
    assert!(!caller.join("not-utf8-\u{fffd}").exists() && !owner.join("not-utf8-\u{fffd}").exists());

    #[cfg(feature = "replication-io")]
    for (name, explicit) in [("stream.vfs", false), ("explicit.vfs", true)] {
        let mut command = ctl();
        command.args(["snapshot", "send", &pool.name, "--output", name]);
        if explicit {
            command.arg("--devices").arg(&pool.member);
        }
        let stream = check(&mut command, name);
        assert!(stream.starts_with(b"VFSSEND1"));
        assert!(stream.windows(saved.len()).any(|bytes| bytes == saved));
    }
    pool.export();
}

#[test]
fn offline_snapshot_extract_reads_saved_bytes_without_mounting() {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "extract-offline");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let members = std::slice::from_ref(&pool.member);
    let saved = b"saved\x00\xff bytes";
    {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path().join("fixture-root"), members, &pool.name, PoolRedundancyPolicy::default(),
            StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]),
            RecoveryPolicy::default(),
        ).unwrap();
        fs.create_file("/file", 0o644).unwrap();
        fs.write_file("/file", 0, saved).unwrap();
        fs.sync_all().unwrap();
        fs.create_snapshot("saved").unwrap();
        fs.create_bookmark("anchor", "saved").unwrap();
        fs.write_file("/file", 0, b"different live bytes").unwrap();
        fs.sync_all().unwrap();
        fs.close_mounted().unwrap();
    }
    let labels = tidefs_pool_scan::scan_labels(members).unwrap();
    let selected = tidefs_pool_scan::PoolAssembler::assemble(&labels, None).unwrap();
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let target = format!("{}@saved", pool.name);
    let output_path = work.path().join("recovered");
    let extract = |target: &str, path: &str| {
        let mut command = ctl();
        command.args(["snapshot", "extract", target, path, "--devices"]).args(members);
        command
    };
    let refuse = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason), "{output:?}");
        assert!(!output_path.exists());
    };
    assert_eq!(success(extract(&target, "file").output().unwrap()), saved);
    let bookmark = format!("{}@anchor", pool.name);
    for output in [None, Some(output_path.as_path())] {
        let mut command = extract(&bookmark, "/file");
        if let Some(path) = output {
            command.arg("--output").arg(path);
        }
        refuse(command.output().unwrap(), "a bookmark does not retain data");
        assert!(!claim.exists());
    }
    refuse(extract(&target, "/file").arg("--output").arg(&output_path)
        .env(KEY, "43".repeat(32)).output().unwrap(), "authentication");
    refuse(extract(&format!("{}@absent", pool.name), "/file")
        .arg("--output").arg(&output_path).output().unwrap(), "not found");
    refuse(extract(&target, "/absent").arg("--output").arg(&output_path).output().unwrap(), "not found");
    refuse(extract(&target, "/file").arg("--output").arg(&pool.member).output().unwrap(),
        "requires a new output file");
    assert!(!claim.exists());

    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    // Same observation scope, with a PID above Linux's pid_max.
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

    let stale = extract(&target, "/file").arg("--output").arg(&output_path).output().unwrap();
    let retained = fs::read_to_string(&claim).ok();
    let retained_inode = fs::metadata(&claim).ok().map(|metadata| metadata.ino());
    if retained_inode == Some(inode) {
        fs::remove_file(&claim).unwrap();
    }
    assert_eq!(retained.as_deref(), Some(record.as_str()), "{stale:?}");
    assert_eq!(retained_inode, Some(inode), "{stale:?}");
    refuse(stale, "retains a dead import owner's record");
    assert_eq!(digest(), before);

    tidefs_pool_import::with_exported_pool_inspection(members, lock_dir, selected.pool_uuid, |_| {
        refuse(extract(&target, "/file").arg("--output").arg(&output_path).output().unwrap(),
            "offline Pool inspection refused");
    }).unwrap();
    let stdout = success(extract(&target, "/file").arg("--output").arg(&output_path).output().unwrap());
    assert!(stdout.is_empty());
    assert_eq!(fs::read(output_path).unwrap(), saved);
    assert!(!claim.exists());
    assert!(!pool.mount.exists());
    assert_eq!(digest(), before);
}

#[test]
fn offline_snapshot_extract_stages_large_files_below_the_payload_memory_limit() {
    use std::io::{Read, Seek};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};

    const DATA_END: u64 = (256 << 20) + 71;
    const SIZE: u64 = DATA_END + (16 << 20);
    const MARKERS: [(u64, &[u8]); 3] = [
        (0, b"retained head"),
        ((1 << 20) - 4, b"across the copy window"),
        (DATA_END - 8, b"snapshot"),
    ];
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "extract-bounded");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let members = std::slice::from_ref(&pool.member);
    {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            work.path().join("fixture-root"), members, &pool.name, PoolRedundancyPolicy::default(),
            StoreOptions::default(), RootAuthenticationKey::from_bytes32([0x42; 32]),
            RecoveryPolicy::default(),
        ).unwrap();
        fs.create_file("/large", 0o644).unwrap();
        for (offset, marker) in MARKERS {
            fs.write_file("/large", offset, marker).unwrap();
            fs.sync_all().unwrap();
        }
        fs.truncate_file("/large", SIZE).unwrap();
        fs.sync_all().unwrap();
        assert_eq!(fs.stat("/large").unwrap().size, SIZE);
        fs.create_snapshot("saved").unwrap();
        fs.write_file("/large", 0, b"different live bytes").unwrap();
        fs.sync_all().unwrap();
        fs.close_mounted().unwrap();
    }
    let output_dir = work.path().join("output");
    fs::create_dir(&output_dir).unwrap();
    let destination = output_dir.join("recovered");
    let claim = Path::new("/run/tidefs/import")
        .join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let spool_dir = work.path().join("spool");
    fs::create_dir(&spool_dir).unwrap();
    let extract = |fail_write, output: Option<&Path>| {
        let mut command = ctl();
        command.args(["snapshot", "extract", &format!("{}@saved", pool.name), "/large", "--devices"])
            .args(members).env("TMPDIR", &spool_dir);
        if let Some(output) = output {
            command.arg("--output").arg(output);
        }
        // SAFETY: the child changes only its own resource limits and signal
        // disposition with libc before exec; no locks or heap work on success.
        unsafe {
            command.pre_exec(move || {
                let resource = if fail_write { libc::RLIMIT_FSIZE } else { libc::RLIMIT_AS };
                let limit = if fail_write { (2 << 20) + 17 } else { 192 << 20 };
                let limit = libc::rlimit { rlim_cur: limit, rlim_max: limit };
                if (fail_write && libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR)
                    || libc::setrlimit(resource, &limit) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command
    };
    assert!(success(extract(false, Some(&destination)).output().unwrap()).is_empty());
    let mut recovered = File::open(&destination).unwrap();
    let metadata = recovered.metadata().unwrap();
    assert_eq!(metadata.len(), SIZE);
    for (offset, marker) in MARKERS {
        recovered.seek(std::io::SeekFrom::Start(offset)).unwrap();
        let mut got = vec![0; marker.len()];
        recovered.read_exact(&mut got).unwrap();
        assert_eq!(got, marker, "marker at {offset}");
    }
    for offset in [128 << 20, SIZE - 4096] {
        recovered.seek(std::io::SeekFrom::Start(offset)).unwrap();
        let mut hole = [1; 4096];
        recovered.read_exact(&mut hole).unwrap();
        assert_eq!(hole, [0; 4096], "hole at {offset}");
    }
    let allocated = metadata.blocks() * 512;
    assert!(allocated < SIZE / 16, "snapshot output materialized holes: {allocated} allocated bytes for {SIZE} logical bytes");
    assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 1);

    // Both destinations must yield identical bytes, but a blocked stdout
    // consumer must not keep the exported Pool claimed.
    recovered.rewind().unwrap();
    let expected = blake3::Hasher::new().update_reader(&mut recovered).unwrap().finalize();
    let mut child = extract(false, None).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut pipe = child.stdout.take().unwrap();
    let mut ready = libc::pollfd { fd: std::os::fd::AsRawFd::as_raw_fd(&pipe), events: libc::POLLIN, revents: 0 };
    // SAFETY: ready is one initialized pollfd referring to the open child pipe.
    if unsafe { libc::poll(&mut ready, 1, 15_000) } != 1 || ready.revents & libc::POLLIN == 0 {
        let _ = child.kill();
        panic!("bounded stdout did not deliver bytes: {:?}", child.wait_with_output().unwrap());
    }
    let mut first = [0; 1];
    pipe.read_exact(&mut first).unwrap();
    let labels = tidefs_pool_scan::scan_labels(members).unwrap();
    let selected = tidefs_pool_scan::PoolAssembler::assemble(&labels, None).unwrap();
    let contender = tidefs_pool_import::with_exported_pool_inspection(
        members, Path::new("/run/tidefs/import"), selected.pool_uuid, |_| (),
    );
    if contender.is_err() {
        drop(pipe);
        let _ = child.kill();
        let _ = child.wait();
        panic!("blocked stdout kept the Pool claim: {contender:?}");
    }
    let mut observed = blake3::Hasher::new();
    observed.update(&first).update_reader(pipe).unwrap();
    success(child.wait_with_output().unwrap());
    assert_eq!(observed.finalize(), expected);

    fs::remove_file(&destination).unwrap();
    for output in [Some(destination.as_path()), None] {
        let limited = extract(true, output).output().unwrap();
        assert_eq!(limited.status.code(), Some(1), "{limited:?}");
        assert!(limited.stdout.is_empty(), "stage failure emitted bytes");
        let error = String::from_utf8_lossy(&limited.stderr);
        assert!(error.contains("stage snapshot output") && error.contains("File too large"), "{limited:?}");
        assert!(!claim.exists());
    }
    assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
    let remaining: Vec<_> = fs::read_dir(&spool_dir).unwrap()
        .map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(remaining, [std::ffi::OsString::from("tidefs-offline-pools")],
        "only the ordinary offline Pool metadata directory may remain");
    assert!(!claim.exists() && !pool.mount.exists());
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires /dev/fuse, mount permissions, and writable TideFS runtime directories"]
fn live_snapshot_stdout_stages_sparse_file_before_copying() {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileExt, MetadataExt};
    use std::os::unix::process::CommandExt;

    const SIZE: u64 = 256 << 20;
    const HEAD: &[u8] = b"retained head";
    const TAIL: &[u8] = b"retained tail";
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "extract-live-spool");
    let spool = work.path().join("spool");
    fs::create_dir(&spool).unwrap();
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let source = pool.mount.join("file");
    let file = File::create(&source).unwrap();
    file.write_all_at(HEAD, 0).unwrap();
    file.write_all_at(TAIL, SIZE - (1 << 20)).unwrap();
    file.set_len(SIZE).unwrap();
    file.sync_all().unwrap();
    let target = format!("{}@saved", pool.name);
    success(ctl().args(["snapshot", "create", &target]).output().unwrap());
    file.write_all_at(b"changed live!", 0).unwrap();
    file.sync_all().unwrap();
    drop(file);

    let extract = |temp: &Path, path| {
        let mut command = ctl();
        command.args(["snapshot", "extract", &target, path]).env("TMPDIR", temp);
        command
    };
    let mut command = extract(&spool, "file");
    // SAFETY: this changes only the child's address-space limit before exec.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit { rlim_cur: 192 << 20, rlim_max: 192 << 20 };
            if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut pipe = child.stdout.take().unwrap();
    let mut ready = libc::pollfd { fd: pipe.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: ready is an initialized pollfd referring to the open child pipe.
    if unsafe { libc::poll(&mut ready, 1, 15_000) } != 1 || ready.revents & libc::POLLIN == 0 {
        let _ = child.kill();
        panic!("bounded live stdout did not deliver bytes: {:?}", child.wait_with_output().unwrap());
    }
    let stages: Vec<_> = fs::read_dir(&spool).unwrap().collect::<Result<_, _>>().unwrap();
    assert_eq!(stages.len(), 1);
    let staged = fs::metadata(stages[0].path().join("file")).unwrap();
    assert_eq!(staged.len(), SIZE);
    assert!(staged.blocks() * 512 < SIZE / 16);
    let mut current = [0; 13];
    File::open(&source).unwrap().read_exact_at(&mut current, 0).unwrap();
    assert_eq!(&current, b"changed live!"); // The owner still serves reads with stdout blocked.
    let mut expected = tempfile::tempfile_in(work.path()).unwrap();
    expected.write_all_at(HEAD, 0).unwrap();
    expected.write_all_at(TAIL, SIZE - (1 << 20)).unwrap();
    expected.set_len(SIZE).unwrap();
    let digest = |reader: &mut dyn Read| {
        blake3::Hasher::new().update_reader(reader).unwrap().finalize()
    };
    assert_eq!(digest(&mut pipe), digest(&mut expected));
    success(child.wait_with_output().unwrap());

    let missing = extract(&spool, "missing").output().unwrap();
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("failed to stage"));
    assert_eq!(fs::read_dir(&spool).unwrap().count(), 0);
    let wrong = extract(&pool.mount, "file").output().unwrap();
    assert_eq!(wrong.status.code(), Some(1), "{wrong:?}");
    assert!(wrong.stdout.is_empty());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("non-FUSE temporary directory"));
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn live_snapshot_extract_to_file_preserves_sparse_holes() {
    use std::os::unix::fs::FileExt;

    const SIZE: u64 = 128 << 20;
    const TAIL: u64 = SIZE - (1 << 20);
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "extract-live-sparse-file");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let source = pool.mount.join("file");
    let file = File::create(&source).unwrap();
    file.write_all_at(b"head", 0).unwrap();
    file.write_all_at(b"tail", TAIL).unwrap();
    file.set_len(SIZE).unwrap();
    file.sync_all().unwrap();
    let target = format!("{}@saved", pool.name);
    success(ctl().args(["snapshot", "create", &target]).output().unwrap());
    file.write_all_at(b"live", 0).unwrap();
    file.sync_all().unwrap();
    drop(file);

    let host = work.path().join("output");
    fs::create_dir(&host).unwrap();
    let _mount = TestTmpfs::mount(&host, "8m");
    let expected = tempfile::tempfile_in(work.path()).unwrap();
    expected.write_all_at(b"head", 0).unwrap();
    expected.write_all_at(b"tail", TAIL).unwrap();
    expected.set_len(SIZE).unwrap();
    let digest = |file: File| blake3::Hasher::new().update_reader(file).unwrap().finalize();
    let expected = digest(expected);
    let extract = |output: &Path| bounded_mount_ctl(
        &pool.mount,
        &["snapshot", "extract", &target, "file", "-o", output.to_str().unwrap()],
    );
    let output = host.join("recovered");
    success(extract(&output));
    assert_eq!(fs::read_dir(&host).unwrap().count(), 1);
    assert_eq!(fs::metadata(&output).unwrap().len(), SIZE);
    assert_eq!(digest(File::open(&output).unwrap()), expected);

    let output = pool.mount.join("recovered");
    success(extract(&output));
    let copy = File::open(&output).unwrap();
    assert_eq!(copy.metadata().unwrap().len(), SIZE);
    assert_eq!(rustix::fs::seek(&copy, rustix::fs::SeekFrom::Data(1 << 20)).unwrap(), TAIL);
    drop(copy);
    assert_eq!(digest(File::open(&output).unwrap()), expected);
    let occupied = extract(&output);
    assert_eq!(occupied.status.code(), Some(1), "{occupied:?}");
    assert!(String::from_utf8_lossy(&occupied.stderr).contains("requires a new output file"));
    let mut live = [0; 4];
    File::open(&source).unwrap().read_exact_at(&mut live, 0).unwrap();
    assert_eq!(&live, b"live");
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(digest(File::open(&output).unwrap()), expected);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn mounted_snapshot_extract_selects_the_named_filesystem() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "extract-child");
    let parent = work.path().join("parent");
    pool.mount = parent.join("root");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let dataset = format!("{}/child", pool.name);
    let child = pool.mount.join("child");
    let created = json(ctl().args(["filesystem", "create", &dataset]));
    assert_eq!(created["mountpoint"], child.to_str().unwrap());
    let root_snapshot = format!("{}@saved", pool.name);
    let child_snapshot = format!("{dataset}@saved");
    let root_bytes = b"root snapshot";
    let child_bytes = b"child snapshot";
    for (mount, snapshot, saved) in [
        (pool.mount.as_path(), &root_snapshot, root_bytes.as_slice()),
        (child.as_path(), &child_snapshot, child_bytes.as_slice()),
    ] {
        let file = mount.join("payload");
        fs::write(&file, saved).unwrap();
        File::open(&file).unwrap().sync_all().unwrap();
        success(ctl().args(["snapshot", "create", snapshot]).output().unwrap());
        fs::write(&file, b"different live bytes").unwrap();
    }
    let extract = |mount: &Path, snapshot: &str, output: Option<&Path>| {
        let mut args = vec!["snapshot", "extract", snapshot, "/payload"];
        if let Some(output) = output {
            args.extend(["--output", output.to_str().unwrap()]);
        }
        bounded_mount_ctl(mount, &args)
    };
    assert_eq!(success(extract(&pool.mount, &root_snapshot, None)), root_bytes);
    assert_eq!(success(extract(&child, &child_snapshot, None)), child_bytes);
    let output = child.join("recovered");
    success(extract(&child, &child_snapshot, Some(&output)));
    assert_eq!(fs::read(output).unwrap(), child_bytes);

    let destination = work.path().join("must-not-be-published");
    let cover = TestTmpfs::mount(&parent, "1m");
    assert!(!pool.mount.exists(), "parent cover did not hide the root");
    for (snapshot, source) in [(&root_snapshot, "root"), (&child_snapshot, "child")] {
        for output in [None, Some(destination.as_path())] {
            let mut command = ctl();
            command.args(["snapshot", "extract", snapshot, "/payload"]);
            if let Some(path) = output {
                command.arg("--output").arg(path);
            }
            let refused = command.output().unwrap();
            assert_eq!(refused.status.code(), Some(1), "extraction accepted a covered source: {refused:?}");
            assert!(refused.stdout.is_empty(), "{refused:?}");
            assert!(String::from_utf8_lossy(&refused.stderr).contains(&format!("'{source}' is not mounted")), "{refused:?}");
        }
        assert!(!destination.exists());
    }
    drop(cover);
    assert_eq!(success(extract(&child, &child_snapshot, None)), child_bytes);
    success(ctl().args(["filesystem", "unmount", &dataset]).output().unwrap());
    for output in [None, Some(destination.as_path())] {
        let refused = extract(&pool.mount, &child_snapshot, output);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("'child' is not mounted"), "{refused:?}");
    }
    assert!(!destination.exists());
    assert_eq!(success(extract(&pool.mount, &root_snapshot, None)), root_bytes);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, fusectl, findmnt, timeout, mount permissions, and writable TideFS runtime directories"]
fn mounted_snapshot_extract_can_publish_inside_its_own_mount() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "extract-on-mount");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let file = pool.mount.join("file");
    let saved = b"snapshot predecessor, not the live file";
    fs::write(&file, saved).unwrap();
    File::open(&file).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let target = format!("{}@saved", pool.name);
    success(ctl().args(["snapshot", "create", &target]).output().unwrap());
    fs::write(&file, b"live successor").unwrap();

    let output = pool.mount.join("extracted");
    let extract = || {
        bounded_mount_ctl(
            &pool.mount,
            &["snapshot", "extract", &target, "file", "-o", output.to_str().unwrap()],
        )
    };
    success(extract());
    assert_eq!(fs::read(&output).unwrap(), saved);
    let existing = extract();
    assert_eq!(existing.status.code(), Some(1), "{existing:?}");
    assert!(String::from_utf8_lossy(&existing.stderr).contains("requires a new output file"));
    assert_eq!(fs::read(&output).unwrap(), saved);
    File::open(&file).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(file).unwrap(), b"live successor");
    assert_eq!(fs::read(output).unwrap(), saved);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_snapshot_commands_refuse_two_owners_with_the_same_name() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{pool::PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let mut first = Pool::new(work.path(), "extract-first");
    let mut second = Pool::new(work.path(), "extract-second");
    second.name.clone_from(&first.name);
    let prepare = |pool: &Pool<'_>, witness: &[u8]| {
        let created = json(pool.create().arg("--no-mount"));
        assert_eq!(created["state"], "EXPORTED");
        let mut filesystem = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            pool.member.with_extension("fixture"), std::slice::from_ref(&pool.member),
            &pool.name, PoolRedundancyPolicy::default(), StoreOptions::default(),
            RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
        ).unwrap();
        filesystem.create_file("/file", 0o600).unwrap();
        filesystem.write_file("/file", 0, witness).unwrap();
        filesystem.create_snapshot("saved").unwrap();
        filesystem.close_mounted().unwrap();
        created["pool_guid"].as_str().unwrap().replace('-', "")
    };
    let first_bytes = b"first Pool's snapshot";
    let second_bytes = b"second Pool's snapshot";
    let first_uuid = prepare(&first, first_bytes);
    let second_uuid = prepare(&second, second_bytes);
    assert_ne!(first_uuid, second_uuid);
    let mount = |pool: &mut Pool<'_>, uuid: &str, witness: &[u8]| {
        let log_path = pool.start_mount_dataset(None, &[], &[], None);
        // Name-only status can see the first owner or refuse both. Wait for
        // the intended UUID and its mounted witness instead.
        let manifest = Path::new("/run/tidefs/pools").join(uuid).join("owner.json");
        let deadline = Instant::now() + Duration::from_secs(8);
        while !manifest.exists() || !fs::read(pool.mount.join("file")).is_ok_and(|bytes| bytes == witness) {
            assert!(pool.child.as_mut().unwrap().try_wait().unwrap().is_none() && Instant::now() < deadline,
                "mount {} did not serve its witness: {}", pool.mount.display(),
                fs::read_to_string(&log_path).unwrap());
            thread::sleep(Duration::from_millis(25));
        }
    };
    let export = |pool: &mut Pool<'_>| {
        success(ctl().args(["pool", "export", &pool.name, "--devices"]).arg(&pool.member).output().unwrap());
        assert!(pool.child.take().unwrap().wait().unwrap().success());
    };
    let pool_name = first.name.clone();
    let target = format!("{pool_name}@saved");
    let candidate = format!("{pool_name}@admission-check");
    let list = || {
        let mut command = ctl();
        command.args(["snapshot", "list", &pool_name]);
        command
    };
    let list_on = |pool: &Pool<'_>| {
        success(list().arg("--devices").arg(&pool.member).output().unwrap())
    };
    let create = || ctl().args(["snapshot", "create", &candidate]).output().unwrap();
    let bookmark = |operation: &str, name: &str| {
        let mut command = ctl();
        command.args(["snapshot", "bookmark", operation, &pool_name, name]);
        if operation == "create" {
            command.arg("saved");
        }
        command
    };
    let extract = || {
        let mut command = ctl();
        command.args(["snapshot", "extract", &target, "file"]);
        command
    };
    mount(&mut first, &first_uuid, first_bytes);
    assert_eq!(success(extract().output().unwrap()), first_bytes);
    let first_inventory = list_on(&first);
    assert_eq!(success(list().output().unwrap()), first_inventory);
    mount(&mut second, &second_uuid, second_bytes);
    let assert_ambiguous = |result: Output| {
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(result.stdout.is_empty(), "{result:?}");
        let diagnostic = String::from_utf8_lossy(&result.stderr);
        assert!(diagnostic.contains("ambiguous live-owner identity"), "{diagnostic}");
        assert!(diagnostic.contains(&first_uuid) && diagnostic.contains(&second_uuid), "{diagnostic}");
    };
    assert_ambiguous(list().output().unwrap());
    let refused = list().arg("--json").output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["kind"], "ambiguous_live_owner", "{report}");
    assert_eq!(report["ok"], false, "{report}");
    let candidates = report["candidate_pool_uuids"].as_array().unwrap();
    assert_eq!(candidates.len(), 2, "{report}");
    assert!(candidates.contains(&Value::String(first_uuid.clone())));
    assert!(candidates.contains(&Value::String(second_uuid.clone())));
    assert!(report.get("snapshots").is_none() && report.get("volume_snapshots").is_none(), "{report}");
    for (pool, uuid) in [(&first, first_uuid.as_str()), (&second, second_uuid.as_str())] {
        let report = json(list().arg("--devices").arg(&pool.member));
        assert_eq!(report["pool_name"], pool_name, "{report}");
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["snapshots"][0]["name"], "saved", "{report}");
        assert_eq!(report["volume_snapshots"], serde_json::json!([]), "{report}");
    }
    let scrub = |pool: &Pool<'_>, selector: &str, uuid: &str, passed: bool| {
        let output = ctl().args(["snapshot", "scrub", selector, "--json", "--devices"])
            .arg(&pool.member).output().unwrap();
        assert_eq!(output.status.code(), Some(i32::from(!passed)), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["pool_name"], pool_name, "{report}");
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["state_source"], "live-owner", "{report}");
        assert_eq!(report["pass"], passed, "{report}");
        assert_eq!(report["repair_attempted"], false, "{report}");
        report
    };
    for (pool, uuid) in [(&first, first_uuid.as_str()), (&second, second_uuid.as_str())] {
        assert_eq!(scrub(pool, &target, uuid, true)["snapshot"], target);
        let missing = format!("{pool_name}@missing");
        let report = scrub(pool, &missing, uuid, false);
        assert_eq!(report["snapshot"], missing, "{report}");
        assert!(report["scan_error"].as_str().is_some_and(|error| error.contains("missing")), "{report}");
    }
    let volume = format!("{pool_name}/data");
    json(ctl().args(["volume", "create", &volume, "--size", "1MiB", "--devices"]).arg(&second.member));
    let saved_volume = format!("{volume}@saved");
    success(ctl().args(["snapshot", "create", &saved_volume, "--devices"]).arg(&second.member).output().unwrap());
    let report = scrub(&second, &saved_volume, &second_uuid, true);
    assert_eq!(report["target"], saved_volume, "{report}");
    assert_eq!(report["scope"], "retained-volume-snapshot", "{report}");
    let missing_volume = format!("{volume}@missing");
    let report = scrub(&second, &missing_volume, &second_uuid, false);
    assert_eq!(report["target"], missing_volume, "{report}");
    assert_eq!(report["scope"], "retained-volume-snapshot", "{report}");
    let second_inventory = list_on(&second);
    let get = |pool: &Pool<'_>, selector: &str, property: &str| {
        json(ctl().args(["snapshot", "get", selector, property, "--devices"]).arg(&pool.member))
    };
    let first_properties = get(&first, &target, "all");
    assert_eq!(first_properties["pool_name"], pool_name, "{first_properties}");
    assert_eq!(first_properties["pool_uuid"], first_uuid, "{first_properties}");
    assert_eq!(first_properties["name"], "root@saved", "{first_properties}");
    assert!(first_properties["items"].as_array().is_some_and(|rows| !rows.is_empty()));
    let second_property = get(&second, &target, "snapshot.source_type");
    assert_eq!(second_property["pool_uuid"], second_uuid, "{second_property}");
    assert_eq!(second_property["value"], "filesystem", "{second_property}");
    let volume_property = get(&second, &saved_volume, "space.capacity");
    assert_eq!(volume_property["pool_uuid"], second_uuid, "{volume_property}");
    assert_eq!(volume_property["value"], 1 << 20, "{volume_property}");
    assert_ambiguous(create());
    assert_ambiguous(bookmark("create", "anchor").output().unwrap());
    assert_eq!(list_on(&first), first_inventory);
    assert_eq!(list_on(&second), second_inventory);

    let made = success(bookmark("create", "anchor").arg("--devices").arg(&first.member).output().unwrap());
    assert!(String::from_utf8_lossy(&made).contains("bookmark 'anchor' created from 'saved'"), "{made:?}");
    let first_with_bookmark = list_on(&first);
    assert_ne!(first_with_bookmark, first_inventory);
    assert_eq!(list_on(&second), second_inventory);
    assert_ambiguous(bookmark("delete", "anchor").output().unwrap());
    assert_eq!(list_on(&first), first_with_bookmark);
    assert_eq!(list_on(&second), second_inventory);
    let destination = work.path().join("ambiguous-output");
    for path in [None, Some(destination.as_path())] {
        let mut command = extract();
        if let Some(path) = path {
            command.arg("--output").arg(path);
        }
        assert_ambiguous(command.output().unwrap());
        assert!(!destination.exists());
    }
    #[cfg(feature = "replication-io")]
    let send = |destination: &Path| {
        let mut command = ctl();
        command.args(["snapshot", "send", &pool_name, "--output"]).arg(destination);
        command
    };
    #[cfg(feature = "replication-io")]
    let verify_stream = |path: &Path, expected: &[u8], other: &[u8]| {
        let bytes = fs::read(path).unwrap();
        assert!(bytes.starts_with(b"VFSSEND1"));
        assert!(bytes.windows(expected.len()).any(|window| window == expected));
        assert!(!bytes.windows(other.len()).any(|window| window == other));
    };
    #[cfg(feature = "replication-io")]
    {
        let ambiguous = work.path().join("ambiguous-stream");
        assert_ambiguous(send(&ambiguous).output().unwrap());
        assert!(!ambiguous.exists());

        let explicit = work.path().join("explicit-stream");
        success(send(&explicit).arg("--devices").arg(&first.member).output().unwrap());
        verify_stream(&explicit, first_bytes, second_bytes);
    }
    export(&mut first);
    let exported = String::from_utf8(list_on(&first)).unwrap();
    assert!(exported.contains("snapshot entry 'anchor' kind=bookmark") && exported.contains("origin='saved'"), "{exported}");
    assert_eq!(success(extract().output().unwrap()), second_bytes);
    assert_eq!(success(list().output().unwrap()), second_inventory);
    success(create());
    let remaining = String::from_utf8(success(list().output().unwrap())).unwrap();
    assert!(remaining.contains("snapshot 'admission-check'"), "{remaining}");
    #[cfg(feature = "replication-io")]
    {
        let unique = work.path().join("unique-stream");
        success(send(&unique).output().unwrap());
        verify_stream(&unique, second_bytes, first_bytes);
    }
    let before_bookmark = success(list().output().unwrap());
    success(bookmark("create", "anchor").output().unwrap());
    assert_ne!(success(list().output().unwrap()), before_bookmark);
    let deleted = success(bookmark("delete", "anchor").output().unwrap());
    assert!(String::from_utf8_lossy(&deleted).contains("bookmark 'anchor' deleted"), "{deleted:?}");
    assert_eq!(success(list().output().unwrap()), before_bookmark);
    export(&mut second);

    second.mount_again(&["--read-only"]);
    for operation in ["create", "delete"] {
        let refused = bookmark(operation, "anchor").output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("read-only"), "{refused:?}");
    }
    assert_eq!(success(list().output().unwrap()), before_bookmark);
    export(&mut second);

    let imported = json(ctl().args(["pool", "import", &pool_name, "--no-mount", "--devices"]).arg(&second.member));
    assert!(imported["mountpoint"].is_null(), "{imported}");
    for operation in ["create", "delete"] {
        let refused = bookmark(operation, "anchor").output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("'root' is not mounted"), "{refused:?}");
    }
    second.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_snapshot_extract_leaves_no_output_when_host_space_runs_out() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "extract-no-space");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let payload = pool.mount.join("file");
    let saved = (0..=u8::MAX).collect::<Vec<_>>().repeat(256);
    fs::write(&payload, &saved).unwrap();
    File::open(&payload).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let target = format!("{}@saved", pool.name);
    success(ctl().args(["snapshot", "create", &target]).output().unwrap());

    let host = work.path().join("output");
    fs::create_dir(&host).unwrap();
    let _mount = TestTmpfs::mount(&host, "128k");
    let filler = host.join("filler");
    fs::write(&filler, [0; 96 * 1024]).unwrap();
    let output = host.join("snapshot-file");
    let extract = || {
        ctl()
            .args(["snapshot", "extract", &target, "file", "-o"])
            .arg(&output)
            .output()
            .unwrap()
    };
    let refused = extract();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("No space left on device"),
        "{refused:?}"
    );
    assert!(!output.exists(), "partial extract used the final filename");
    assert_eq!(fs::read_dir(&host).unwrap().count(), 1);
    assert_eq!(fs::metadata(&filler).unwrap().len(), 96 * 1024);

    fs::remove_file(filler).unwrap();
    success(extract());
    assert_eq!(fs::read(output).unwrap(), saved);
    assert_eq!(fs::read_dir(&host).unwrap().count(), 1);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_snapshot_extract_refuses_existing_destinations() {
    use std::io::Write;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "extract-output");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let payload = pool.mount.join("payload");
    let saved = b"retained snapshot bytes\0\xff";
    let current = b"different live bytes";
    let write = |bytes: &[u8]| {
        let mut file = File::create(&payload).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        File::open(&pool.mount).unwrap().sync_all().unwrap();
    };
    write(saved);
    let selector = format!("{}@retained", pool.name);
    success(ctl().args(["snapshot", "create", &selector]).output().unwrap());
    write(current);
    pool.export();
    pool.mount_again(&["--read-only"]);

    let extract = || {
        let mut cmd = ctl();
        cmd.args(["snapshot", "extract", &selector, "payload"]);
        cmd
    };
    let refuse = |path: &Path| {
        let output = extract().arg("-o").arg(path).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("failed to write output") && error.contains("requires a new output file"), "{error}");
    };
    let occupied = work.path().join("already-exists");
    fs::write(&occupied, b"keep these bytes").unwrap();
    refuse(&occupied);
    assert_eq!(fs::read(&occupied).unwrap(), b"keep these bytes");

    let digest = |path: &Path| {
        blake3::Hasher::new()
            .update_reader(File::open(path).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest(&pool.member);
    let hard = work.path().join("member-hard-link");
    let sym = work.path().join("member-symlink");
    fs::hard_link(&pool.member, &hard).unwrap();
    std::os::unix::fs::symlink(&pool.member, &sym).unwrap();
    for path in [&pool.member, &hard, &sym] {
        refuse(path);
        assert_eq!(digest(&pool.member), before);
    }
    let absent = work.path().join("not-created-through-symlink");
    let dangling = work.path().join("dangling-symlink");
    std::os::unix::fs::symlink(&absent, &dangling).unwrap();
    refuse(&dangling);
    assert!(!absent.exists() && fs::symlink_metadata(&dangling).unwrap().is_symlink());

    assert_eq!(success(extract().output().unwrap()), saved);
    let extracted = work.path().join("new-output");
    success(extract().arg("-o").arg(&extracted).output().unwrap());
    assert_eq!(fs::read(&extracted).unwrap(), saved);
    assert_eq!(fs::read(&payload).unwrap(), current);
    pool.export();
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&payload).unwrap(), current);
    assert_eq!(success(extract().output().unwrap()), saved);
    assert_eq!(digest(&pool.member), before);
    pool.export();

    // With no live owner, an occupied destination must still be diagnosed first.
    refuse(&occupied);
    refuse(&dangling);
    assert_eq!(fs::read(&occupied).unwrap(), b"keep these bytes");
    assert_eq!(fs::read_link(&dangling).unwrap(), absent);
    assert!(!absent.exists());
}

#[test]
fn offline_snapshot_edits_respect_readonly_root() {
    use tidefs_local_filesystem::{LocalFileSystem, RecoveryPolicy, RootAuthenticationKey};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "readonly-snapshot-edits");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
        work.path().join("runtime"), std::slice::from_ref(&pool.member), &pool.name,
        PoolRedundancyPolicy::replicated(1), StoreOptions::default(),
        RootAuthenticationKey::from_bytes32([0x42; 32]), RecoveryPolicy::default(),
    ).unwrap();
    fs.create_snapshot("saved").unwrap();
    fs.hold_snapshot("saved").unwrap();
    fs.create_snapshot("disposable").unwrap();
    fs.create_bookmark("anchor", "saved").unwrap();
    fs.close_mounted().unwrap();
    drop(fs);

    let name = pool.name.as_str();
    let offline = |args: &[&str]| ctl().args(args).arg("--devices").arg(&pool.member).output().unwrap();
    success(offline(&["filesystem", "set", name, "access.readonly=on"]));
    let mut property = ctl();
    property.args(["filesystem", "get", name, "access.readonly", "--devices"]).arg(&pool.member);
    assert_eq!(json(&mut property)["value"], true);

    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let stamp = fs::metadata(&pool.member).unwrap().modified().unwrap();
    let inventory = success(offline(&["snapshot", "list", name]));
    let holds = success(offline(&["snapshot", "holds", name, "saved"]));
    let noop = success(offline(&["snapshot", "prune", name, "--keep-latest", "2"]));
    assert!(String::from_utf8_lossy(&noop).contains("pruned snapshots: -"));
    // Test every mutation independently against the protected root.
    for (args, operation) in [
        (&["snapshot", "hold", name, "saved"][..], "hold"),
        (&["snapshot", "release", name, "saved"][..], "release"),
        (&["snapshot", "bookmark", "create", name, "extra", "saved"][..], "bookmark create"),
        (&["snapshot", "bookmark", "delete", name, "anchor"][..], "bookmark delete"),
        (&["snapshot", "prune", name, "--keep-latest", "0"][..], "prune"),
    ] {
        let output = offline(args);
        assert_eq!(output.status.code(), Some(1), "{operation} on read-only root: {output:?}");
        assert!(output.stdout.is_empty(), "{operation}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("filesystem 'root' is read-only"), "{operation}: {output:?}");
    }
    assert_eq!(success(offline(&["snapshot", "list", name])), inventory);
    assert_eq!(success(offline(&["snapshot", "holds", name, "saved"])), holds);
    assert_eq!(fs::metadata(&pool.member).unwrap().modified().unwrap(), stamp);
    assert_eq!(digest(), before);

    success(offline(&["filesystem", "set", name, "access.readonly=off"]));
    success(offline(&["snapshot", "release", name, "saved"]));
    let changed = success(offline(&["snapshot", "prune", name, "--keep-latest", "0"]));
    let report = String::from_utf8(changed).unwrap();
    let mut pruned: Vec<_> = report.lines().find_map(|line| line.strip_prefix("pruned snapshots: "))
        .unwrap_or_else(|| panic!("missing prune result: {report}"))
        .split(',').map(str::trim).collect();
    pruned.sort_unstable();
    assert_eq!(pruned, ["disposable", "saved"], "{report}");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_snapshot_prune_requires_exclusive_admission() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "prune-offline");
    let peer = work.path().join("prune-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.clone(), peer.clone()];
    let created = json(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"]));
    assert_eq!(created["state"], "EXPORTED");
    pool.mount_again_on(&[], &[&peer]);
    let witness = pool.mount.join("witness");
    for (name, contents) in [("held", "keep held"), ("disposable", "prune this"), ("latest", "keep latest")] {
        fs::write(&witness, contents).unwrap();
        File::open(&witness).unwrap().sync_all().unwrap();
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        success(ctl().args(["snapshot", "create", &format!("{}@{name}", pool.name)]).output().unwrap());
    }
    success(ctl().args(["snapshot", "hold", &pool.name, "held"]).output().unwrap());
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    let pool_name = pool.name.clone();
    let prune = |keep: &str| {
        let mut cmd = ctl();
        cmd.args(["snapshot", "prune", &pool_name, "--keep-latest", keep, "--devices"])
            .args(&members);
        cmd
    };
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let guid = std::array::from_fn(|i| u8::from_str_radix(&uuid[2 * i..2 * i + 2], 16).unwrap());
    let locks = Path::new("/run/tidefs/import");
    let claim = locks.join(uuid);
    let digest = || members.each_ref().map(|member| {
        blake3::Hasher::new().update_reader(File::open(member).unwrap()).unwrap().finalize()
    });
    let before = digest();
    let held = tidefs_pool_import::with_exported_pool_inspection(&members, locks, guid, |_| {
        let record = fs::read(&claim).unwrap();
        let output = prune("1").output().unwrap();
        assert_eq!(fs::read(&claim).unwrap(), record);
        output
    }).unwrap();
    assert_eq!(held.status.code(), Some(1), "prune bypassed the Pool claim: {held:?}");
    assert!(held.stdout.is_empty(), "{held:?}");
    // Prune now has a live command, but an offline claim is not an owner endpoint.
    assert!(String::from_utf8_lossy(&held.stderr).contains("no reachable live owner interface"), "{held:?}");
    let wrong_key = prune("1").env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
    assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
    assert!(String::from_utf8_lossy(&wrong_key.stderr).contains("root authentication"), "{wrong_key:?}");
    assert!(!claim.exists());
    assert_eq!(digest(), before);

    // Watch transient writes too: a label can be activated and then restored
    // with an unchanged final digest. Keep three selects nothing; keep two
    // selects only the held snapshot.
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    let watcher = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    for member in &members {
        inotify::add_watch(&watcher, member, WatchFlags::MODIFY).unwrap();
    }
    for (keep, skipped) in [("3", "-"), ("2", "held")] {
        let report = String::from_utf8(success(prune(keep).output().unwrap())).unwrap();
        assert!(report.lines().any(|line| line == "pruned snapshots: -"), "{report}");
        assert!(report.lines().any(|line| line == format!("skipped held snapshots: {skipped}")), "{report}");
    }
    let mut buffer = [std::mem::MaybeUninit::uninit(); 1024];
    let mut events = inotify::Reader::new(&watcher, &mut buffer);
    match events.next() {
        Err(rustix::io::Errno::WOULDBLOCK) => {}
        Ok(_) => panic!("a no-op prune modified an exported member"),
        Err(error) => panic!("member write watch: {error}"),
    }
    drop(watcher);
    assert!(!claim.exists());
    assert_eq!(digest(), before);

    let result = String::from_utf8(success(prune("1").output().unwrap())).unwrap();
    assert!(result.lines().any(|line| line == "pruned snapshots: disposable"), "{result}");
    assert!(result.lines().any(|line| line == "skipped held snapshots: held"), "{result}");
    assert!(!claim.exists());
    let status = json(ctl().args(["pool", "status", &pool_name, "--devices"]).args(&members));
    assert_eq!(status["state"], "EXPORTED");

    pool.mount_again_on(&["--read-only"], &[&peer]);
    assert_eq!(fs::read(&witness).unwrap(), b"keep latest");
    for (name, want) in [("held", "keep held"), ("latest", "keep latest")] {
        let selector = format!("{pool_name}@{name}");
        assert_eq!(success(ctl().args(["snapshot", "extract", &selector, "witness"]).output().unwrap()), want.as_bytes());
    }
    let missing = ctl().args(["snapshot", "extract", &format!("{pool_name}@disposable"), "witness"])
        .output().unwrap();
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    assert!(missing.stdout.is_empty(), "{missing:?}");
    assert!(String::from_utf8_lossy(&missing.stderr).contains("not found"), "{missing:?}");
    pool.export();
}

#[test]
fn explicit_dataset_commands_report_discovery_refusals_as_json() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "dataset-discovery-refusal");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let missing = work.path().join("missing.img");
    let blank = work.path().join("blank.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let digest = |path: &Path| {
        blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize()
    };
    let before = [digest(&pool.member), digest(&blank)];
    for (name, device, detail) in [
        (pool.name.as_str(), &missing, "label scan failed"),
        (pool.name.as_str(), &blank, "pool assembly failed"),
        ("unrelated-pool", &pool.member, "devices belong to pool"),
    ] {
        let target = format!("{name}/vol");
        for (command, operation, selectors) in [
            ("dataset", "list", ["--pool", name]),
            ("filesystem", "list", ["--pool", name]),
            ("volume", "list", ["--pool", name]),
            ("volume", "get", [target.as_str(), "space.capacity"]),
        ] {
            let request = || {
                let mut cmd = ctl();
                cmd.args([command, operation]).args(selectors).arg("--devices").arg(device);
                cmd
            };
            let output = request().arg("--json").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).expect("JSON refusal");
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["command"], format!("{command} {operation}"), "{report}");
            assert_eq!(report["operation"], operation, "{report}");
            assert!(report["error"].as_str().unwrap().contains(detail), "{report}");
            for key in ["items", "value", "pool_uuid"] {
                assert!(report.get(key).is_none(), "{report}");
            }
            let output = request().output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains(detail), "{output:?}");
        }
    }
    assert_eq!([digest(&pool.member), digest(&blank)], before);
    assert!(!missing.exists());
    let listed = json(ctl().args(["dataset", "list", "--pool", &pool.name, "--devices"]).arg(&pool.member));
    assert_eq!(listed["ok"], true);
    assert!(listed["items"].is_array(), "{listed}");
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn mounted_root_prune_reopens_with_held_and_retained_bytes() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "grouped-prune");
    json(pool.create().arg("--no-mount"));
    pool.mount_again(&[]);
    let file = pool.mount.join("payload");
    let write = |bytes: &[u8]| {
        fs::write(&file, bytes).unwrap();
        File::open(&file).unwrap().sync_all().unwrap();
        File::open(&pool.mount).unwrap().sync_all().unwrap();
    };
    let capture = |name| {
        success(ctl().args(["snapshot", "create", &format!("{}@{name}", pool.name)]).output().unwrap());
    };
    write(b"held data");
    capture("held");
    success(ctl().args(["snapshot", "hold", &pool.name, "held"]).output().unwrap());
    success(ctl().args(["snapshot", "bookmark", "create", &pool.name, "anchor", "held"]).output().unwrap());
    let eligible: Vec<_> = (0..9).map(|i| format!("old-{i:02}")).collect();
    for name in &eligible {
        write(name.as_bytes());
        capture(name.as_str());
    }
    write(b"retained data");
    capture("latest");
    write(b"current data");

    let prune = || ctl().args(["snapshot", "prune", &pool.name, "--keep-latest", "1"]).output().unwrap();
    let report = String::from_utf8(success(prune())).unwrap();
    assert!(report.lines().any(|line| line == format!("pruned snapshots: {}", eligible.join(","))), "{report}");
    assert!(report.lines().any(|line| line == "skipped held snapshots: held"), "{report}");
    pool.export();
    let inventory = json(ctl().args(["snapshot", "list", &pool.name, "--devices"]).arg(&pool.member));
    let names = inventory["snapshots"].as_array().unwrap().iter()
        .map(|row| row["name"].as_str().unwrap()).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(names, ["anchor", "held", "latest"].into());
    for (snapshot, expected) in [("held", b"held data".as_slice()), ("latest", b"retained data".as_slice())] {
        assert_eq!(success(ctl().args(["snapshot", "extract", &format!("{}@{snapshot}", pool.name), "/payload", "--devices"])
            .arg(&pool.member).output().unwrap()), expected);
    }
    pool.mount_again(&["--read-only"]);
    assert_eq!(fs::read(&file).unwrap(), b"current data");
    pool.export();
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn block_attach_refuses_two_owners_with_the_same_name() {
    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "block-attach-first");
    let mut second = Pool::new(work.path(), "block-attach-second");
    second.name.clone_from(&first.name);
    let import = |pool: &Pool<'_>| {
        json(pool.create().arg("--no-mount"));
        let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
        owner["pool_uuid"].as_str().unwrap().to_owned()
    };
    // The missing volume cannot publish a disk even on a ublk-capable host.
    let target = format!("{}/missing", first.name);
    let attach = |member: Option<&Path>| {
        let mut command = ctl();
        command.args(["block", "attach", &target]);
        if let Some(member) = member {
            command.arg("--devices").arg(member);
        }
        command.output().unwrap()
    };
    let expect_owner = |output: &Output| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let reason = String::from_utf8_lossy(&output.stderr);
        assert!(reason.contains("live owner for imported pool"), "{output:?}");
        assert!(reason.contains("ublk host preflight") || reason.contains("open Pool volume 'missing'"), "{output:?}");
    };
    let first_uuid = import(&first);
    expect_owner(&attach(None));
    let second_uuid = import(&second);
    assert_ne!(first_uuid, second_uuid);
    let uuids = [&first_uuid, &second_uuid];
    let claims = uuids.map(|uuid| Path::new("/run/tidefs/import").join(uuid));
    let held = claims.each_ref().map(|path| fs::read(path).unwrap());
    let disks = uuids.map(|uuid| Path::new("/run/tidefs/pools").join(uuid).join("ublk-disk"));
    let ambiguous = attach(None);
    assert_eq!(claims.each_ref().map(|path| fs::read(path).unwrap()), held);
    assert!(disks.iter().all(|path| !path.exists()));
    for pool in [&first, &second] {
        expect_owner(&attach(Some(&pool.member)));
    }
    success(ctl().args(["pool", "export", &first.name, "--devices"]).arg(&first.member).output().unwrap());
    expect_owner(&attach(None));
    second.export();
    assert_eq!(ambiguous.status.code(), Some(1), "{ambiguous:?}");
    assert!(ambiguous.stdout.is_empty(), "{ambiguous:?}");
    let reason = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(reason.contains("ambiguous live-owner identity"), "{ambiguous:?}");
    assert!(reason.contains(&first_uuid) && reason.contains(&second_uuid), "{ambiguous:?}");
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn block_attach_refuses_invalid_selected_labels_before_contacting_the_owner() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_object_store::device_layout::{decode_device_layout_v1, encode_device_layout_v1};
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions, seal_label_with_all_extensions,
        features, DeviceLayoutV1Bytes, POOL_LABEL_SIZE,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "block-attach-labels");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    json(pool.create().arg("--no-mount"));
    let copy = work.path().join("member-copy.img");
    fs::copy(&pool.member, &copy).unwrap();
    let file = File::options().read(true).write(true).open(&copy).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let label = decode_label(&original).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let roster = decode_topology_roster_v1(&original).unwrap().map(|roster| {
        (0..roster.len()).map(|index| roster.member_guid(index).unwrap()).collect::<Vec<_>>()
    });
    let lifecycle = decode_pool_lifecycle_v1(&original).unwrap();
    let write_label = |label, layout: &DeviceLayoutV1Bytes| {
        let sealed = seal_label_with_all_extensions(label, Some(layout), roster.as_deref(), lifecycle).unwrap();
        let mut bytes = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&sealed, Some(layout), roster.as_deref(), lifecycle, &mut bytes).unwrap();
        for offset in [0, file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64] {
            file.write_all_at(&bytes, offset).unwrap();
        }
        file.sync_all().unwrap();
    };
    let target = format!("{}/missing", pool.name);
    let attach = |path| ctl().args(["block", "attach", &target, "--devices"]).arg(path).output().unwrap();
    let digest = || blake3::Hasher::new().update_reader(File::open(&copy).unwrap()).unwrap().finalize();
    let refuse = |reason| {
        let before = digest();
        let output = attach(&copy);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(reason) && !error.contains("live owner for imported pool"), "{reason}: {output:?}");
        assert_eq!(digest(), before);
    };
    let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let uuid = owner["pool_uuid"].as_str().unwrap();
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let disk = Path::new("/run/tidefs/pools").join(uuid).join("ublk-disk");
    let held = fs::read(&claim).unwrap();
    let mut unsupported = label.clone();
    unsupported.features_incompat |= 1 << 63;
    write_label(unsupported, &layout);
    refuse("unsupported feature flags");
    let mut encrypted = label.clone();
    encrypted.features_incompat |= features::ENCRYPTION_INCOMPAT;
    let encryption_error = "ordinary block attach does not support device-level encryption";
    write_label(encrypted.clone(), &layout);
    refuse(encryption_error);
    let mut corrupt = layout;
    corrupt[corrupt.len() - 1] ^= 1;
    write_label(label.clone(), &corrupt);
    refuse("decode DeviceLayoutV1 from label");
    let mut larger = decode_device_layout_v1(&layout).unwrap();
    larger.device_size_bytes += 4096;
    let mut mismatched = layout;
    encode_device_layout_v1(&larger, &mut mismatched);
    write_label(label.clone(), &mismatched);
    refuse("DeviceLayoutV1 device size mismatch");
    let mut displaced = decode_device_layout_v1(&layout).unwrap();
    displaced.data_journal_offset += 4096;
    let mut noncanonical = layout;
    encode_device_layout_v1(&displaced, &mut noncanonical);
    write_label(label.clone(), &noncanonical);
    refuse("DeviceLayoutV1 record does not match layout policy");
    let mut outside_system = label.clone();
    let decoded = decode_device_layout_v1(&layout).unwrap();
    outside_system.system_area_pointer = decoded.system_area_offset + decoded.system_area_len;
    write_label(outside_system.clone(), &layout);
    refuse("committed-root extent lies outside DeviceLayoutV1 system area");
    let mut overflowing_root = label.clone();
    overflowing_root.system_area_pointer = u64::MAX;
    write_label(overflowing_root, &layout);
    refuse("committed-root extent overflows");
    write_label(label.clone(), &layout);
    // Leave the valid primary intact on the copy, but remove backing bytes.
    let full_size = file.metadata().unwrap().len();
    let short_size = full_size / 2;
    file.set_len(short_size).unwrap();
    file.sync_all().unwrap();
    let capacity_error = format!("member has {short_size} bytes, label declares {full_size}");
    refuse(&capacity_error);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert!(!disk.exists());

    let exact = attach(&pool.member);
    assert_eq!(exact.status.code(), Some(1), "{exact:?}");
    assert!(String::from_utf8_lossy(&exact.stderr).contains("live owner for imported pool"), "{exact:?}");
    pool.export();
    refuse(&capacity_error);
    file.set_len(full_size).unwrap();
    write_label(label.clone(), &noncanonical);
    refuse("DeviceLayoutV1 record does not match layout policy");
    write_label(outside_system, &layout);
    refuse("committed-root extent lies outside DeviceLayoutV1 system area");
    write_label(label, &mismatched);
    refuse("DeviceLayoutV1 device size mismatch");
    write_label(encrypted, &layout);
    refuse(encryption_error);
    assert!(!claim.exists());
    assert!(!disk.exists());
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn block_attach_refuses_a_blank_member_substituted_after_discovery() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "block-member-reopen");
    json(pool.create().arg("--no-mount"));
    let selected = work.path().join("selected.img");
    let size = fs::copy(&pool.member, &selected).unwrap();
    let replacement = work.path().join("replacement.img");
    File::create(&replacement).unwrap().set_len(size).unwrap();
    let digest = |path: &Path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();
    let blank = digest(&replacement);

    let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let uuid = owner["pool_uuid"].as_str().unwrap();
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let disk = Path::new("/run/tidefs/pools").join(uuid).join("ublk-disk");
    let held = fs::read(&claim).unwrap();
    let target = format!("{}/missing", pool.name);
    let exact = ctl().args(["block", "attach", &target, "--devices"]).arg(&selected).output().unwrap();
    assert_eq!(exact.status.code(), Some(1), "{exact:?}");
    assert!(String::from_utf8_lossy(&exact.stderr).contains("live owner for imported pool"), "{exact:?}");

    // Hold the first descriptor open until the name points at the blank file.
    let trace = work.path().join("discovery.trace");
    let mut child = Command::new("timeout").args(["--kill-after=2s", "9s", "strace", "--kill-on-exit", "-f", "-P"])
        .arg(&selected).args(["-e", "trace=lseek,close", "-e", "inject=close:delay_enter=2s:when=1", "-o"])
        .arg(&trace).arg(env!("CARGO_BIN_EXE_tidefsctl"))
        .args(["block", "attach", &target, "--devices"]).arg(&selected)
        .env(KEY, "42".repeat(32)).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fs::read_to_string(&trace).is_ok_and(|log| log.contains("SEEK_END")) {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            panic!("attach did not read the originally selected member: {:?}; trace: {}",
                child.wait_with_output().unwrap(), fs::read_to_string(&trace).unwrap_or_default());
        }
        thread::sleep(Duration::from_millis(5));
    }
    if let Err(error) = fs::rename(&replacement, &selected) {
        let _ = child.wait();
        panic!("replace the discovery path: {error}");
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("decode label") && !error.contains("live owner for imported pool"), "{output:?}");
    assert!(error.contains(selected.to_str().unwrap()), "{output:?}");
    assert_eq!(digest(&selected), blank);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert!(!disk.exists());
    assert_eq!(json(ctl().args(["pool", "status", &pool.name]))["pid"], owner["pid"]);
    pool.export();
}

#[cfg(feature = "block-volume")]
#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn block_attach_refuses_unused_paths_before_contacting_the_owner() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "block-attach-roster");
    json(pool.create().arg("--no-mount"));
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&blank).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    // A missing volume cannot publish a disk even on a ublk-capable host.
    let target = format!("{}/missing", pool.name);
    let attach = |paths: &[&Path]| {
        let mut command = ctl();
        command.args(["block", "attach", &target]);
        if !paths.is_empty() {
            command.arg("--devices").args(paths);
        }
        command.output().unwrap()
    };
    let refuses_unused = || {
        for paths in [[pool.member.as_path(), blank.as_path()], [&blank, &pool.member]] {
            let refused = attach(&paths);
            assert_eq!(refused.status.code(), Some(1), "{refused:?}");
            assert!(refused.stdout.is_empty(), "{refused:?}");
            assert_eq!(
                String::from_utf8_lossy(&refused.stderr),
                "tidefsctl block attach: every supplied device must be a selected Pool member\n",
                "{refused:?}"
            );
        }
    };
    let imported = json(ctl()
        .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    let uuid = imported["pool_uuid"].as_str().expect("import report Pool UUID");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let disk = Path::new("/run/tidefs/pools").join(uuid).join("ublk-disk");
    let held = fs::read(&claim).unwrap();
    let named = attach(&[]);
    assert_eq!(named.status.code(), Some(1), "{named:?}");
    let reason = String::from_utf8_lossy(&named.stderr);
    assert!(reason.contains("live owner for imported pool"), "{named:?}");
    assert!(
        reason.contains("ublk host preflight") || reason.contains("open Pool volume 'missing'"),
        "{named:?}"
    );
    let exact = attach(&[&pool.member]);
    assert_eq!(exact.status, named.status, "{exact:?}");
    assert_eq!(exact.stderr, named.stderr, "{exact:?}");
    refuses_unused();
    let status = json(ctl().args(["pool", "status", &pool.name]));
    assert_eq!(status["pid"], imported["pid"]);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert!(!disk.exists());
    pool.export();

    refuses_unused();
    assert!(!claim.exists());
    assert!(!disk.exists());
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn explicit_dataset_commands_refuse_unsupported_selected_labels() {
    use std::os::unix::fs::FileExt;
    use tidefs_local_object_store::device_layout::{decode_device_layout_v1, encode_device_layout_v1};
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions, seal_label_with_all_extensions,
        features, DeviceLayoutV1Bytes, POOL_LABEL_SIZE,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "dataset-label-features");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    json(pool.create().arg("--no-mount"));
    let altered = work.path().join("member-with-unsupported-features.img");
    fs::copy(&pool.member, &altered).unwrap();
    let file = File::options().read(true).write(true).open(&altered).unwrap();
    let mut original = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut original, 0).unwrap();
    let label = decode_label(&original).unwrap();
    let layout = decode_device_layout_v1_bytes(&original).unwrap().unwrap();
    let roster = decode_topology_roster_v1(&original).unwrap().map(|roster| {
        (0..roster.len()).map(|index| roster.member_guid(index).unwrap()).collect::<Vec<_>>()
    });
    let lifecycle = decode_pool_lifecycle_v1(&original).unwrap();
    let offsets = [0, file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64];
    let volume = format!("{}/vol", pool.name);
    let list = || {
        let mut command = ctl();
        command.args(["dataset", "list", "--pool", &pool.name]);
        command
    };
    let create = || {
        let mut command = ctl();
        command.args(["volume", "create", &volume, "--size", "1MiB"]);
        command
    };
    let refuse = |output: Output, command, operation, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(reason), "{report}");
        assert_eq!(report, serde_json::json!({
            "ok": false, "command": command, "operation": operation,
            "error": error,
        }));
    };
    json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let before = json(&mut list())["items"].clone();
    let unknown = 1 << 63;
    let unsupported = "unsupported feature flags 0x8000000000000000 require a different importer";
    let encrypted = "ordinary dataset commands do not support device-level encryption";
    let write_label = |label, layout: &DeviceLayoutV1Bytes| {
        let label = seal_label_with_all_extensions(label, Some(layout), roster.as_deref(), lifecycle).unwrap();
        let mut bytes = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&label, Some(layout), roster.as_deref(), lifecycle, &mut bytes).unwrap();
        for offset in offsets {
            file.write_all_at(&bytes, offset).unwrap();
        }
        file.sync_all().unwrap();
        bytes
    };
    let refuse_live = |bytes, reason| {
        let inventory = list().args(["--json", "--devices"]).arg(&altered).output().unwrap();
        let mutation = create().args(["--json", "--devices"]).arg(&altered).output().unwrap();
        refuse(inventory, "dataset list", "list", reason);
        refuse(mutation, "volume create", "create", reason);
        let mut found = vec![0; POOL_LABEL_SIZE];
        for offset in offsets {
            file.read_exact_at(&mut found, offset).unwrap();
            assert_eq!(found, bytes, "dataset command changed the label at {offset}");
        }
    };
    for (incompat, ro_compat, compat) in [(unknown, 0, 0), (0, unknown, 0), (0, 0, unknown)] {
        let mut altered = label.clone();
        altered.features_incompat |= incompat;
        altered.features_ro_compat |= ro_compat;
        altered.features_compat |= compat;
        refuse_live(write_label(altered, &layout), unsupported);
    }
    let mut encrypted_label = label.clone();
    encrypted_label.features_incompat |= features::ENCRYPTION_INCOMPAT;
    refuse_live(write_label(encrypted_label.clone(), &layout), encrypted);

    let mut corrupt_layout = layout;
    corrupt_layout[corrupt_layout.len() - 1] ^= 1;
    let corrupt = "decode DeviceLayoutV1 from label";
    refuse_live(write_label(label.clone(), &corrupt_layout), corrupt);

    let mut mismatched = decode_device_layout_v1(&layout).unwrap();
    mismatched.device_size_bytes += 4096;
    let mut mismatched_layout = layout;
    encode_device_layout_v1(&mismatched, &mut mismatched_layout);
    let wrong_size = "DeviceLayoutV1 device size mismatch";
    refuse_live(write_label(label.clone(), &mismatched_layout), wrong_size);
    assert_eq!(json(&mut list())["items"], before);
    json(create().arg("--devices").arg(&pool.member));
    let exact = json(list().arg("--devices").arg(&pool.member));
    assert!(exact["items"].as_array().unwrap().iter().any(|row| row["name"] == volume));
    pool.export();
    let digest = || {
        blake3::Hasher::new().update_reader(File::open(&altered).unwrap()).unwrap().finalize()
    };
    for (label, layout, reason) in [
        (encrypted_label, &layout, encrypted),
        (label, &mismatched_layout, wrong_size),
    ] {
        write_label(label, layout);
        let before = digest();
        refuse(list().args(["--json", "--devices"]).arg(&altered).output().unwrap(),
            "dataset list", "list", reason);
        refuse(create().args(["--json", "--devices"]).arg(&altered).output().unwrap(),
            "volume create", "create", reason);
        assert_eq!(digest(), before);
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn explicit_dataset_commands_refuse_shortened_backing_before_owner_routing() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "dataset-short-member");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    json(pool.create().arg("--no-mount"));
    let copy = work.path().join("member-copy.img");
    let full_size = fs::copy(&pool.member, &copy).unwrap();
    let short_size = full_size / 2;
    // The primary still declares the original capacity. Only the detached
    // copy is truncated; the live owner retains the whole member.
    let file = File::options().write(true).open(&copy).unwrap();
    file.set_len(short_size).unwrap();
    file.sync_all().unwrap();
    let digest = || blake3::Hasher::new().update_reader(File::open(&copy).unwrap()).unwrap().finalize();
    let before = digest();
    let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let volume = format!("{}/vol", pool.name);
    let list = || {
        let mut command = ctl();
        command.args(["dataset", "list", "--pool", &pool.name]);
        command
    };
    let create = || {
        let mut command = ctl();
        command.args(["volume", "create", &volume, "--size", "1MiB"]);
        command
    };
    let items = json(&mut list())["items"].clone();
    let read = list().args(["--json", "--devices"]).arg(&copy).output().unwrap();
    let write = create().args(["--json", "--devices"]).arg(&copy).output().unwrap();
    let codes = (read.status.code(), write.status.code());
    if codes != (Some(1), Some(1)) {
        pool.export();
    }
    assert_eq!(
        codes, (Some(1), Some(1)),
        "list: {read:?}; create: {write:?}",
    );
    let reason = format!("member has {short_size} bytes, label declares {full_size}");
    for (command, operation, output) in [("dataset list", "list", read), ("volume create", "create", write)] {
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(&reason), "{report}");
        assert_eq!(report, serde_json::json!({"ok": false, "command": command, "operation": operation, "error": error}));
    }
    assert_eq!(json(&mut list())["items"], items);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(digest(), before);

    json(create().arg("--devices").arg(&pool.member));
    let exact = json(list().arg("--devices").arg(&pool.member));
    assert!(exact["items"].as_array().unwrap().iter().any(|row| row["name"] == volume));
    pool.export();
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn explicit_dataset_commands_refuse_a_member_replaced_after_discovery() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "dataset-reopened-member");
    let size = 64 << 20;
    File::options().write(true).open(&pool.member).unwrap().set_len(size).unwrap();
    json(pool.create().arg("--no-mount"));
    let owner = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(owner["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let volume = format!("{}/vol", pool.name);
    let inventory = ["dataset", "list", "--pool", &pool.name];
    let create = ["volume", "create", &volume, "--size", "1MiB"];
    let items = json(ctl().args(inventory))["items"].clone();
    let digest = |path: &Path| blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize();

    let mut replies = Vec::new();
    for (operation, args) in [("list", &inventory[..]), ("create", &create[..])] {
        let selected = work.path().join(format!("{operation}-selected.img"));
        let replacement = work.path().join(format!("{operation}-blank.img"));
        assert_eq!(fs::copy(&pool.member, &selected).unwrap(), size);
        File::create(&replacement).unwrap().set_len(size).unwrap();
        let blank = digest(&replacement);

        // Keep discovery's descriptor open while replacing the path it selected.
        let trace = work.path().join(format!("{operation}.trace"));
        let mut child = Command::new("timeout")
            .args(["--kill-after=2s", "9s", "strace", "--kill-on-exit", "-f", "-P"])
            .arg(&selected)
            .args(["-e", "trace=lseek,close", "-e", "inject=close:delay_enter=2s:when=1", "-o"])
            .arg(&trace)
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(args).args(["--json", "--devices"]).arg(&selected)
            .env(KEY, "42".repeat(32))
            .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fs::read_to_string(&trace).is_ok_and(|log| log.contains("SEEK_END")) {
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                panic!("discovery did not read the selected member: {:?}; trace: {}",
                    child.wait_with_output().unwrap(), fs::read_to_string(&trace).unwrap_or_default());
            }
            thread::sleep(Duration::from_millis(5));
        }
        if let Err(error) = fs::rename(&replacement, &selected) {
            let _ = child.wait();
            panic!("replace the discovery path: {error}");
        }
        replies.push((operation, child.wait_with_output().unwrap()));
        assert_eq!(digest(&selected), blank);
        assert_eq!(fs::read(&claim).unwrap(), held);
    }
    let after = json(ctl().args(inventory));
    assert!(replies.iter().all(|(_, output)| output.status.code() == Some(1)),
        "expected refusal before dataset dispatch: {replies:?}; live inventory: {after}");
    for (_, output) in replies {
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert!(report.get("items").is_none(), "{report}");
        assert!(report["error"].as_str().unwrap().contains("decode label"), "{report}");
    }
    assert_eq!(after["items"], items);
    json(ctl().args(create).arg("--devices").arg(&pool.member));
    let exact = json(ctl().args(inventory).arg("--devices").arg(&pool.member));
    assert!(exact["items"].as_array().unwrap().iter().any(|row| row["name"] == volume));
    pool.export();
    let offline = json(ctl().args(inventory).arg("--devices").arg(&pool.member));
    assert!(offline["items"].as_array().unwrap().iter().any(|row| row["name"] == volume));
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn explicit_dataset_commands_refuse_disagreeing_labels_before_owner_routing() {
    use std::os::unix::fs::FileExt;
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions, seal_label_with_all_extensions,
        features, DeviceClass, DeviceLayoutV1Bytes, PoolLabelV1, PoolLifecycleKindV1,
        PoolLifecycleRecordV1, PoolState, POOL_LABEL_SIZE,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "dataset-label-agreement");
    let peer = work.path().join("mirror.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let members = [pool.member.as_path(), peer.as_path()];
    json(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"]));
    let copies = [work.path().join("copy-0.img"), work.path().join("copy-1.img")];
    for (member, copy) in members.into_iter().zip(&copies) {
        fs::copy(member, copy).unwrap();
    }
    let mut second = vec![0; POOL_LABEL_SIZE];
    File::open(&copies[1]).unwrap().read_exact_at(&mut second, 0).unwrap();
    let label = decode_label(&second).unwrap();
    let layout = decode_device_layout_v1_bytes(&second).unwrap();
    let roster = decode_topology_roster_v1(&second).unwrap().map(|roster| {
        (0..roster.len()).map(|index| roster.member_guid(index).unwrap()).collect::<Vec<_>>()
    });
    let lifecycle = decode_pool_lifecycle_v1(&second).unwrap();
    let file = File::options().read(true).write(true).open(&copies[1]).unwrap();
    let write_label = |file: &File, label, layout: Option<&DeviceLayoutV1Bytes>, roster: Option<&[[u8; 16]]>, lifecycle| {
        let label = seal_label_with_all_extensions(label, layout, roster, lifecycle).unwrap();
        let mut changed = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(&label, layout, roster, lifecycle, &mut changed).unwrap();
        for offset in [0, file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64] {
            file.write_all_at(&changed, offset).unwrap();
        }
        file.sync_all().unwrap();
    };
    let write_second_label = |label| write_label(&file, label, layout.as_ref(), roster.as_deref(), lifecycle);

    json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).args(members));
    let claim = Path::new("/run/tidefs/import").join(
        decode_label(&second).unwrap().pool_guid.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
    );
    let held = fs::read(&claim).unwrap();
    let volume = format!("{}/vol", pool.name);
    let list = || {
        let mut command = ctl();
        command.args(["dataset", "list", "--pool", &pool.name]);
        command
    };
    let create = || {
        let mut command = ctl();
        command.args(["volume", "create", &volume, "--size", "1MiB"]);
        command
    };
    let before = json(&mut list())["items"].clone();
    let fingerprints = || copies.each_ref().map(|path| {
        blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize()
    });
    #[cfg(feature = "block-volume")]
    let attach = |paths: [&Path; 2]| {
        // A missing volume cannot publish a disk even on a ublk-capable host.
        ctl().args(["block", "attach", &format!("{}/missing", pool.name), "--devices"])
            .args(paths).output().unwrap()
    };
    #[cfg(feature = "block-volume")]
    let refuse_attach = |reason: &str, paths: [&Path; 2]| {
        let output = attach(paths);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(reason) && !error.contains("live owner for imported pool"), "block attach: {reason}: {output:?}");
    };
    let refuse = |reason: &str, paths: [&Path; 2]| {
        let hashes = fingerprints();
        for output in [
            list().args(["--json", "--devices"]).args(paths).output().unwrap(),
            create().args(["--json", "--devices"]).args(paths).output().unwrap(),
        ] {
            assert_eq!(output.status.code(), Some(1), "{reason}: {output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["ok"], false, "{report}");
            assert!(report["error"].as_str().unwrap().contains(reason), "{report}");
        }
        #[cfg(feature = "block-volume")]
        refuse_attach(reason, paths);
        assert_eq!(json(&mut list())["items"], before);
        assert_eq!(fs::read(&claim).unwrap(), held);
        assert_eq!(fingerprints(), hashes);
    };
    write_second_label(PoolLabelV1 { commit_group: label.commit_group.checked_add(1).unwrap(), ..label.clone() });
    let copied = [copies[0].as_path(), copies[1].as_path()];
    refuse("stale committed root", copied);
    assert_eq!(label.features_compat & features::SPARE_POLICY_SUPPORTED, 0);
    write_second_label(PoolLabelV1 {
        features_compat: label.features_compat | features::SPARE_POLICY_SUPPORTED,
        ..label.clone()
    });
    refuse("feature_flags", copied);
    assert_eq!(label.device_class, DeviceClass::Hdd);
    write_second_label(PoolLabelV1 { device_class: DeviceClass::Ssd, ..label.clone() });
    refuse("device_class", copied);
    assert_eq!(label.pool_state, PoolState::Exported);
    write_second_label(PoolLabelV1 { pool_state: PoolState::Active, ..label.clone() });
    refuse("pool_state", copied);
    refuse("pool_state", [copied[1], copied[0]]);
    // Lifecycle records require a roster. Give both detached labels the
    // same ordered roster and vary only the sequence of the clear record.
    let first_file = File::options().read(true).write(true).open(&copies[0]).unwrap();
    let mut first_bytes = vec![0; POOL_LABEL_SIZE];
    first_file.read_exact_at(&mut first_bytes, 0).unwrap();
    let first_label = decode_label(&first_bytes).unwrap();
    let first_layout = decode_device_layout_v1_bytes(&first_bytes).unwrap();
    let mut roster = [[0; 16]; 2];
    roster[first_label.device_index as usize] = first_label.device_guid;
    roster[label.device_index as usize] = label.device_guid;
    let cleared = |sequence, generation| {
        Some(PoolLifecycleRecordV1::new(sequence, generation, PoolLifecycleKindV1::Clear, &[]).unwrap())
    };
    let first_clear = cleared(1, first_label.topology_generation);
    let second_clear = cleared(2, label.topology_generation);
    write_label(&first_file, first_label, first_layout.as_ref(), Some(&roster), first_clear);
    write_label(&file, label, layout.as_ref(), Some(&roster), second_clear);
    refuse("pool_lifecycle_v1", copied);
    refuse("pool_lifecycle_v1", [copied[1], copied[0]]);
    json(create().args(["--devices"]).args(members));
    let exact = json(list().args(["--devices"]).args(members));
    assert!(exact["items"].as_array().unwrap().iter().any(|row| row["name"] == volume));
    #[cfg(feature = "block-volume")]
    {
        let valid = attach(members);
        assert_eq!(valid.status.code(), Some(1), "{valid:?}");
        assert!(String::from_utf8_lossy(&valid.stderr).contains("live owner for imported pool"), "{valid:?}");
    }
    pool.export();
    #[cfg(feature = "block-volume")]
    {
        let hashes = fingerprints();
        refuse_attach("pool_lifecycle_v1", copied);
        assert_eq!(fingerprints(), hashes);
        assert!(!claim.exists());
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_dataset_listing_reports_metadata_setup_refusal() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "list-setup");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(&uuid);
    json(ctl().args(["filesystem", "create", &pool.name, "--devices"]).arg(&pool.member));
    let volume = format!("{}/vol", pool.name);
    json(ctl().args(["volume", "create", &volume, "--size", "8MiB", "--devices"]).arg(&pool.member));

    let blocked = work.path().join("blocked");
    File::create(&blocked).unwrap();
    let expected_path = blocked.join("tidefs-offline-pools").join(&uuid);
    let fingerprint = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        (blake3::Hasher::new().update_reader(file).unwrap().finalize(), modified)
    };
    let before = fingerprint();
    let list = |kind: &str| {
        let mut command = ctl();
        command.args([kind, "list", "--pool", &pool.name, "--devices"]).arg(&pool.member);
        command
    };
    for (kind, expected) in [
        ("dataset", vec![pool.name.as_str(), volume.as_str()]),
        ("filesystem", vec![pool.name.as_str()]),
        ("volume", vec![volume.as_str()]),
    ] {
        assert!(!claim.exists());
        for machine in [true, false] {
            let output = list(kind).env("TMPDIR", &blocked)
                .args(machine.then_some("--json")).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let error = if machine {
                assert!(output.stderr.is_empty(), "{output:?}");
                let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["ok"], false, "{report}");
                assert_eq!(report["command"], format!("{kind} list"), "{report}");
                assert_eq!(report["operation"], "list", "{report}");
                assert!(report.get("items").is_none(), "{report}");
                report["error"].as_str().unwrap().to_owned()
            } else {
                assert!(output.stdout.is_empty(), "{output:?}");
                let text = String::from_utf8(output.stderr).unwrap();
                assert!(text.starts_with(&format!("tidefsctl {kind} list: ")), "{text}");
                text
            };
            assert!(error.contains("cannot create offline pool metadata dir"), "{error}");
            assert!(error.contains(expected_path.to_str().unwrap()), "{error}");
            assert!(!claim.exists());
        }
        let report = json(list(kind).env("TMPDIR", work.path()));
        let mut names = report["items"].as_array().unwrap().iter()
            .map(|row| row["name"].as_str().unwrap()).collect::<Vec<_>>();
        let mut expected = expected;
        names.sort_unstable();
        expected.sort_unstable();
        assert_eq!(names, expected, "{report}");
        assert!(!claim.exists());
        assert_eq!(fingerprint(), before);
    }
}

#[test]
#[ignore = "requires Linux procfs and writable TideFS runtime directories"]
fn offline_dataset_listing_preserves_a_dead_owners_record() {
    use std::os::unix::fs::MetadataExt;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "list-custody");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap();
    json(
        ctl()
            .args(["filesystem", "create", &pool.name, "--devices"])
            .arg(&pool.member),
    );
    let volume = format!("{}/vol", pool.name);
    json(
        ctl()
            .args(["volume", "create", &volume, "--size", "8MiB", "--devices"])
            .arg(&pool.member),
    );
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    let list = |kind: &str| {
        let mut command = ctl();
        command
            .args([kind, "list", "--pool", &pool.name, "--devices"])
            .arg(&pool.member);
        command
    };

    let claim = Path::new("/run/tidefs/import").join(uuid.replace('-', ""));
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    // Same observation scope, with a PID above Linux's pid_max.
    let record = format!(
        "{} 1 {} {} {}\n",
        i32::MAX,
        boot.trim(),
        fs::metadata("/proc/self/ns/pid").unwrap().ino(),
        fs::metadata("/proc/self/ns/time").unwrap().ino()
    );
    let mut file = File::create_new(&claim).unwrap();
    std::io::Write::write_all(&mut file, record.as_bytes()).unwrap();
    let inode = file.metadata().unwrap().ino();
    drop(file);

    let kinds = ["dataset", "filesystem", "volume"];
    let outputs = kinds.map(|kind| list(kind).arg("--json").output().unwrap());
    let text = list("dataset").output().unwrap();
    let retained = fs::read_to_string(&claim).ok();
    let retained_inode = fs::metadata(&claim).ok().map(|metadata| metadata.ino());
    if retained_inode == Some(inode) {
        fs::remove_file(&claim).unwrap();
    }
    assert_eq!(
        retained.as_deref(),
        Some(record.as_str()),
        "{:?}",
        outputs[0]
    );
    assert_eq!(retained_inode, Some(inode));
    assert_eq!(digest(), before);
    let reason = "retains a dead import owner's record";
    for (kind, output) in kinds.into_iter().zip(outputs) {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["command"], format!("{kind} list"), "{report}");
        assert!(report.get("items").is_none(), "{report}");
        assert!(
            report["error"].as_str().unwrap().contains(reason),
            "{report}"
        );
    }
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    assert!(
        String::from_utf8_lossy(&text.stderr).contains(reason),
        "{text:?}"
    );

    for (kind, mut expected) in [
        ("dataset", vec![pool.name.as_str(), &volume]),
        ("filesystem", vec![pool.name.as_str()]),
        ("volume", vec![volume.as_str()]),
    ] {
        let report = json(&mut list(kind));
        let mut names: Vec<_> = report["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect();
        expected.sort_unstable();
        names.sort_unstable();
        assert_eq!(names, expected, "{report}");
        assert!(!claim.exists());
    }
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires Linux procfs and writable TideFS runtime directories"]
fn offline_dataset_list_refuses_a_different_name_after_discovery() {
    use rustix::fs::{flock, FlockOperation};
    use std::os::unix::fs::{symlink, FileExt};
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions, seal_label_with_all_extensions,
        POOL_LABEL_SIZE,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "dataset-list-name");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let original = work.path().join("member-link");
    symlink(&pool.member, &original).unwrap();
    let replacement = work.path().join("alternate.img");
    fs::copy(&pool.member, &replacement).unwrap();
    let file = File::options().read(true).write(true).open(&replacement).unwrap();
    let mut bytes = vec![0; POOL_LABEL_SIZE];
    file.read_exact_at(&mut bytes, 0).unwrap();
    let mut label = decode_label(&bytes).unwrap();
    let layout = decode_device_layout_v1_bytes(&bytes).unwrap();
    let roster = decode_topology_roster_v1(&bytes).unwrap().map(|roster| {
        (0..roster.len()).map(|index| roster.member_guid(index).unwrap()).collect::<Vec<_>>()
    });
    let lifecycle = decode_pool_lifecycle_v1(&bytes).unwrap();
    let other_name = "alternate";
    label.pool_name.fill(0);
    label.pool_name[..other_name.len()].copy_from_slice(other_name.as_bytes());
    label.pool_name_len = other_name.len() as u16;
    let sealed = seal_label_with_all_extensions(label, layout.as_ref(), roster.as_deref(), lifecycle).unwrap();
    let mut renamed = vec![0; POOL_LABEL_SIZE];
    encode_label_with_all_extensions(&sealed, layout.as_ref(), roster.as_deref(), lifecycle, &mut renamed).unwrap();
    for offset in [0, file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64] {
        file.write_all_at(&renamed, offset).unwrap();
    }
    file.sync_all().unwrap();
    let pending = work.path().join("replacement-link");
    symlink(&replacement, &pending).unwrap();
    let digest = |path| {
        blake3::Hasher::new().update_reader(File::open(path).unwrap()).unwrap().finalize()
    };
    let before = [&pool.member, &replacement].map(digest);
    let list = |name| {
        let mut command = ctl();
        command.args(["dataset", "list", "--pool", name, "--devices"]).arg(&original);
        command
    };
    assert_eq!(json(&mut list(&pool.name))["pool"], pool.name);
    let lock_dir = Path::new("/run/tidefs/import");
    let gate = File::open(lock_dir).unwrap();
    flock(&gate, FlockOperation::LockExclusive).unwrap();
    let mut child = list(&pool.name).arg("--json").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let fds = format!("/proc/{}/fd", child.id());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fs::read_dir(&fds).is_ok_and(|fds| fds.flatten().any(|fd| {
            fs::read_link(fd.path()).is_ok_and(|target| target == lock_dir)
        })) {
            break;
        }
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            panic!("dataset list did not reach import admission: {:?}", child.wait_with_output().unwrap());
        }
        thread::sleep(Duration::from_millis(5));
    }
    // Discovery read the original name. Reopen now sees the same UUID with a different name.
    let substitution = fs::rename(&pending, &original);
    drop(gate);
    if let Err(error) = substitution {
        let _ = child.kill();
        let _ = child.wait();
        panic!("replace member link: {error}");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("dataset list did not finish: {:?}", child.wait_with_output().unwrap());
        }
        thread::sleep(Duration::from_millis(5));
    }
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(serde_json::from_slice::<Value>(&result.stdout).unwrap(), serde_json::json!({
        "ok": false, "command": "dataset list", "operation": "list",
        "error": "opened member name no longer matches the requested Pool",
    }));
    assert!(!lock_dir.join(uuid).exists());
    assert_eq!(json(&mut list(other_name))["pool"], other_name);
    assert_eq!([&pool.member, &replacement].map(digest), before);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn live_dataset_commands_refuse_two_owners_with_the_same_name() {
    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "dataset-first");
    let mut second = Pool::new(work.path(), "dataset-second");
    second.name.clone_from(&first.name);
    let volume = format!("{}/vol", first.name);
    let new_volume = format!("{}/new", first.name);
    let filesystem = format!("{}/files", first.name);
    let renamed_filesystem = format!("{}/renamed-files", first.name);
    let renamed_volume = format!("{}/renamed-vol", first.name);
    let rename = |kind, source, destination| {
        let mut command = ctl();
        command.args([kind, "rename", source, destination]);
        command
    };
    let prepare = |pool: &Pool<'_>, size: &str| {
        let created = json(pool.create().arg("--no-mount"));
        json(ctl().args(["volume", "create", &volume, "--size", size, "--devices"]).arg(&pool.member));
        json(ctl().args(["filesystem", "create", &filesystem, "--no-mount", "--devices"]).arg(&pool.member));
        json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
        created["pool_guid"].as_str().unwrap().replace('-', "")
    };
    let list = ["dataset", "list", "--pool", &first.name];
    let get = ["volume", "get", &volume, "space.capacity"];
    let first_uuid = prepare(&first, "1MiB");
    assert_eq!(json(ctl().args(get))["value"], 1 << 20);
    let second_uuid = prepare(&second, "2MiB");
    assert_ne!(first_uuid, second_uuid);
    let import = || {
        let mut command = ctl();
        command.args(["pool", "import", &first.name, "--no-mount"]);
        command
    };
    let claim_paths = [&first_uuid, &second_uuid].map(|uuid| Path::new("/run/tidefs/import").join(uuid));
    let claims = || claim_paths.each_ref().map(|path| fs::read(path).unwrap());
    let import_before = claims();
    let ambiguous_import = import().arg("--json").output().unwrap();
    assert_eq!(claims(), import_before);
    let explicit = [&first, &second].map(|pool| json(import().arg("--devices").arg(&pool.member)));
    for (reply, uuid) in explicit.iter().zip([&first_uuid, &second_uuid]) {
        assert_eq!(reply["pool_uuid"], uuid.as_str());
        assert_eq!(reply["already_owned"], true);
    }
    let property = |operation: &str, operand: Option<&str>, member: Option<&Path>| {
        let mut command = ctl();
        command.args(["pool", operation, &first.name]).args(operand);
        if let Some(member) = member {
            command.arg("--devices").arg(member);
        }
        command
    };
    let workers = |member| json(&mut property("get", Some("perf.write-workers"), member))["value"].clone();
    for (pool, assignment) in [(&first, "perf.write-workers=2"), (&second, "perf.write-workers=3")] {
        success(property("set", Some(assignment), Some(&pool.member)).output().unwrap());
    }
    let ambiguous_get = property("get", Some("perf.write-workers"), None).arg("--json").output().unwrap();
    let ambiguous_list = property("list-props", None, None).output().unwrap();
    let ambiguous_set = property("set", Some("perf.write-workers=5"), None).output().unwrap();
    let workers_after = [workers(Some(&first.member)), workers(Some(&second.member))];
    for pool in [&first, &second] {
        let listed = success(property("list-props", None, Some(&pool.member)).output().unwrap());
        assert!(String::from_utf8_lossy(&listed).contains("perf.write-workers"));
    }
    assert_eq!(claims(), import_before);
    let inventory = |pool: &Pool<'_>| json(ctl().args(list).arg("--devices").arg(&pool.member))["items"].clone();
    let before = [inventory(&first), inventory(&second)];
    let held = claims();
    let operations = ["status", "scrub"];
    let replies = operations.map(|op| ctl().args(["pool", op, &first.name, "--json"]).output().unwrap());
    assert!(replies.iter().all(|output| output.status.code() == Some(1)),
        "name-only Pool status or scrub accepted ambiguity: {replies:?}");
    for (operation, output) in operations.into_iter().zip(replies) {
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["operation"], operation, "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains("ambiguous live-owner identity"), "{report}");
        assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{report}");
        assert_eq!(report["kind"], "ambiguous_live_owner", "ambiguity lacks its own diagnostic: {report}");
        assert_eq!(report["source:status"], "source:ambiguous-live-owner", "{report}");
        let mut candidates = [&first_uuid, &second_uuid];
        candidates.sort_unstable();
        assert_eq!(report["candidate_pool_uuids"], serde_json::json!(candidates));
        assert!(report.get("pool_uuid").is_none() && report.get("pid").is_none(), "{report}");
        let recovery = report["recovery"].as_str().unwrap();
        assert!(recovery.contains("only one live Pool") && !recovery.contains("restart"), "{report}");
        assert_eq!(claims(), held);
    }
    for (pool, uuid) in [(&first, &first_uuid), (&second, &second_uuid)] {
        let status = json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member));
        assert_eq!(status["pool_uuid"], uuid.as_str(), "{status}");
    }
    for options in [None, Some("--force")] {
        let output = ctl().args(["pool", "export", &first.name]).args(options).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "name-only Pool export accepted ambiguity: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("ambiguous live-owner identity"), "{output:?}");
        assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{output:?}");
        assert!(error.contains("--devices") && !error.contains("no reachable live owner"), "{output:?}");
        assert_eq!(claims(), held);
    }
    for (operation, args) in [
        ("list", list.as_slice()),
        ("get", get.as_slice()),
        ("create", &["volume", "create", &new_volume, "--size", "1MiB"]),
        ("resize", &["volume", "resize", &volume, "--size", "4MiB"]),
        ("destroy", &["volume", "destroy", &volume]),
    ] {
        let output = ctl().args(args).arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{operation}: {output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["operation"], operation, "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains("ambiguous live-owner identity"), "{report}");
        assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{report}");
    }
    for (kind, source, destination) in [
        ("volume", &volume, &renamed_volume),
        ("filesystem", &filesystem, &renamed_filesystem),
    ] {
        let output = rename(kind, source, destination).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{kind} rename: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("ambiguous live-owner identity"), "{diagnostic}");
        assert!(diagnostic.contains(&first_uuid) && diagnostic.contains(&second_uuid), "{diagnostic}");
    }
    assert_eq!([inventory(&first), inventory(&second)], before);
    for (pool, size) in [(&first, 1 << 20), (&second, 2 << 20)] {
        assert_eq!(json(ctl().args(get).arg("--devices").arg(&pool.member))["value"], size);
    }
    success(rename("volume", &volume, &renamed_volume).arg("--devices").arg(&first.member).output().unwrap());
    assert!(inventory(&first).as_array().unwrap().iter().any(|row| row["name"] == renamed_volume));
    assert_eq!(inventory(&second), before[1]);
    success(ctl().args(["pool", "export", &first.name, "--devices"]).arg(&first.member).output().unwrap());
    assert!(!claim_paths[0].exists());
    assert_eq!(fs::read(&claim_paths[1]).unwrap(), held[1]);
    assert_eq!(json(ctl().args(["pool", "status", &second.name]))["pool_uuid"], second_uuid);
    assert_eq!(json(ctl().args(["pool", "scrub", &second.name]))["pass"], true);
    assert_eq!(json(ctl().args(get))["value"], 2 << 20);
    json(ctl().args(["volume", "create", &new_volume, "--size", "1MiB"]));
    success(rename("filesystem", &filesystem, &renamed_filesystem).output().unwrap());
    success(rename("volume", &volume, &renamed_volume).output().unwrap());
    let after = inventory(&second);
    for name in [&new_volume, &renamed_filesystem, &renamed_volume] {
        assert!(after.as_array().unwrap().iter().any(|row| row["name"] == *name));
    }
    let unique = json(&mut import());
    assert_eq!(unique["pool_uuid"], second_uuid);
    assert_eq!(unique["pid"], explicit[1]["pid"]);
    assert_eq!(unique["already_owned"], true);
    success(property("set", Some("perf.write-workers=4"), None).output().unwrap());
    assert_eq!(workers(None), 4);
    success(ctl().args(["pool", "export", &second.name]).output().unwrap());
    assert!(!claim_paths[1].exists());

    assert_eq!(ambiguous_set.status.code(), Some(1), "{ambiguous_set:?}; workers={workers_after:?}");
    assert_eq!(workers_after, [Value::from(2), Value::from(3)]);
    for output in [ambiguous_set, ambiguous_list] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("ambiguous live-owner identity"), "{output:?}");
        assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{output:?}");
    }
    assert_eq!(ambiguous_get.status.code(), Some(1), "{ambiguous_get:?}");
    assert!(ambiguous_get.stderr.is_empty(), "{ambiguous_get:?}");
    let report: Value = serde_json::from_slice(&ambiguous_get.stdout).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["operation"], "get", "{report}");
    assert!(report.get("value").is_none(), "{report}");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("ambiguous live-owner identity"), "{report}");
    assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{report}");

    let unavailable = ctl().args(["pool", "status", &second.name, "--json"]).output().unwrap();
    assert_eq!(unavailable.status.code(), Some(1), "{unavailable:?}");
    let unavailable: Value = serde_json::from_slice(&unavailable.stdout).unwrap();
    assert_eq!(unavailable["source:status"], "source:unsupported-or-offline", "{unavailable}");
    assert!(unavailable.get("candidate_pool_uuids").is_none(), "{unavailable}");

    // Both owners have been exported before reporting a regressed receipt.
    assert_eq!(ambiguous_import.status.code(), Some(1), "{ambiguous_import:?}");
    assert!(ambiguous_import.stderr.is_empty(), "{ambiguous_import:?}");
    let refusal: Value = serde_json::from_slice(&ambiguous_import.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    assert_eq!(refusal["operation"], "import", "{refusal}");
    let error = refusal["error"].as_str().unwrap();
    assert!(error.contains("ambiguous live-owner identity"), "{refusal}");
    assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{refusal}");
    for field in ["pool_uuid", "pid", "already_owned"] {
        assert!(refusal.get(field).is_none(), "{refusal}");
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn live_dataset_commands_refuse_unused_supplied_devices() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "dataset-roster");
    json(pool.create().arg("--no-mount"));
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&blank).unwrap())
            .unwrap()
            .finalize()
    };
    let before = digest();
    let imported = json(ctl()
        .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    let claim = Path::new("/run/tidefs/import").join(imported["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let volume = format!("{}/vol", pool.name);
    let create = || {
        let mut command = ctl();
        command.args(["volume", "create", &volume, "--size", "1MiB"]);
        command
    };
    let list = || {
        let mut command = ctl();
        command.args(["dataset", "list", "--pool", &pool.name]);
        command
    };
    let initial = json(&mut list());
    for paths in [[&pool.member, &blank], [&blank, &pool.member]] {
        for (mut command, surface, operation) in [
            (create(), "volume create", "create"),
            (list(), "dataset list", "list"),
        ] {
            let output = command.arg("--json").arg("--devices").args(paths).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report, serde_json::json!({
                "ok": false, "command": surface, "operation": operation,
                "error": "every supplied device must be a selected Pool member",
            }));
        }
    }
    assert_eq!(json(&mut list())["items"], initial["items"]);
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(digest(), before);
    json(create().arg("--devices").arg(&pool.member));
    let exact = json(list().arg("--devices").arg(&pool.member));
    assert!(exact["items"].as_array().unwrap().iter().any(|row| row["name"] == volume));
    pool.export();
    let offline = json(list().arg("--devices").arg(&pool.member));
    assert!(offline["items"].as_array().unwrap().iter().any(|row| row["name"] == volume));
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn pool_get_json_identifies_live_and_exported_pools() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "property-identity");
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let property = "perf.write-workers";
    success(ctl().args(["pool", "set", &pool.name, "perf.write-workers=2", "--devices"])
        .arg(&pool.member).output().unwrap());
    let check = |explicit: bool| {
        for selector in [property, "all"] {
            let mut command = ctl();
            command.args(["pool", "get", &pool.name, selector]);
            if explicit {
                command.arg("--devices").arg(&pool.member);
            }
            let report = json(&mut command);
            assert_eq!(report["pool_uuid"], uuid, "{report}");
            for name in ["pool", "pool_name", "name"] {
                assert_eq!(report[name], pool.name, "{report}");
            }
            if selector == "all" {
                assert!(report["items"].as_array().unwrap().iter().any(|row| row["property"] == property), "{report}");
            } else {
                assert_eq!(report["property"], property, "{report}");
                assert_eq!(report["value"], 2, "{report}");
            }
        }
    };
    check(true);
    let import = json(ctl().args(["pool", "import", &pool.name, "--no-mount", "--devices"]).arg(&pool.member));
    assert_eq!(import["pool_uuid"], uuid, "{import}");
    check(false);
    check(true);
    pool.export();
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn live_pool_properties_refuse_unused_supplied_devices() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-property-roster");
    json(pool.create().arg("--no-mount"));
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let blank_digest = || {
        blake3::Hasher::new()
            .update_reader(File::open(&blank).unwrap())
            .unwrap()
            .finalize()
    };
    let before = blank_digest();
    let imported = json(ctl()
        .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
        .arg(&pool.member));
    let claim = Path::new("/run/tidefs/import")
        .join(imported["pool_uuid"].as_str().unwrap());
    let held = fs::read(&claim).unwrap();
    let get = |paths: &[&Path]| {
        let mut command = ctl();
        command.args(["pool", "get", &pool.name, "perf.write-workers"]);
        if !paths.is_empty() {
            command.arg("--devices").args(paths);
        }
        command
    };
    let set = |value: &str, paths: &[&Path]| {
        ctl().args(["pool", "set", &pool.name, value, "--devices"])
            .args(paths).output().unwrap()
    };
    success(set("perf.write-workers=2", &[&pool.member]));
    assert_eq!(json(&mut get(&[&pool.member]))["value"], 2);

    let reason = "every supplied device must be a selected Pool member";
    for paths in [[pool.member.as_path(), blank.as_path()], [&blank, &pool.member]] {
        let refused = set("perf.write-workers=3", &paths);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains(reason), "{refused:?}");

        let refused = get(&paths).arg("--json").output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stderr.is_empty(), "{refused:?}");
        let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(report, serde_json::json!({"ok": false, "operation": "get", "error": reason}));

        let refused = ctl().args(["pool", "list-props", &pool.name, "--devices"])
            .args(paths).output().unwrap();
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(refused.stdout.is_empty(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains(reason), "{refused:?}");
    }
    assert_eq!(json(&mut get(&[]))["value"], 2);
    let all = json(ctl().args(["pool", "get", &pool.name, "all"]));
    assert_eq!(all["pool_uuid"], imported["pool_uuid"], "{all}");
    let rows = all["items"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["property"] == "perf.write-workers" && row["value"] == 2), "{all}");
    assert!(rows.iter().all(|row| row.get("value").is_some()), "{all}");
    let refused = ctl().args(["pool", "get", &pool.name, "unknown.property", "--json"])
        .output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(refused.stderr.is_empty(), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert!(report["error"].as_str().unwrap().contains("unknown property"), "{report}");
    assert!(report.get("value").is_none() && report.get("items").is_none(), "{report}");
    let listed = success(ctl().args(["pool", "list-props", &pool.name, "--devices"])
        .arg(&pool.member).output().unwrap());
    assert!(String::from_utf8_lossy(&listed).contains("perf.write-workers"));
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(blank_digest(), before);
    pool.export();
    assert_eq!(json(&mut get(&[&pool.member]))["value"], 2);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn live_pool_status_refuses_unused_supplied_devices() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "live-status-roster");
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let images = || {
        [&pool.member, &blank].map(|path| {
            let file = File::open(path).unwrap();
            let modified = file.metadata().unwrap().modified().unwrap();
            let digest = blake3::Hasher::new()
                .update_reader(file)
                .unwrap()
                .finalize();
            (digest, modified)
        })
    };
    let status = || {
        let mut cmd = ctl();
        cmd.args(["pool", "status", &pool.name, "--devices"]);
        cmd
    };
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let exported = json(status().arg(&pool.member));
    let owner = json(
        ctl()
            .args(["pool", "import", &pool.name, "--no-mount", "--devices"])
            .arg(&pool.member),
    );
    let live = json(status().arg(&pool.member));
    assert_eq!(live["pid"], owner["pid"], "{live}");
    assert_eq!(live["state"], "Active");
    assert_eq!(live["source_classification"], "source:live-owner");
    let before = images();
    for paths in [[&pool.member, &blank], [&blank, &pool.member]] {
        let output = status().args(paths).arg("--json").output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "unused status path: {output:?}"
        );
        assert!(output.stderr.is_empty(), "{output:?}");
        let refusal: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(refusal["ok"], false, "{refusal}");
        for field in ["health", "pid", "state"] {
            assert!(refusal.get(field).is_none(), "{refusal}");
        }
        assert!(
            refusal["error"]
                .as_str()
                .unwrap()
                .contains("every supplied device"),
            "{refusal}"
        );
    }
    assert_eq!(json(status().arg(&pool.member))["pid"], owner["pid"]);
    assert_eq!(images(), before);
    pool.export();
    let after = json(status().arg(&pool.member));
    assert_eq!(after, exported);
    assert!(after.get("pid").is_none());
}

#[test]
fn strict_exported_inspection_refuses_an_unused_opened_member() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "strict-exported-roster");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    success(
        ctl()
            .args([
                "volume",
                "create",
                &format!("{}/vol", pool.name),
                "--size",
                "1MiB",
                "--devices",
            ])
            .arg(&pool.member)
            .output()
            .unwrap(),
    );
    let blank = work.path().join("unused.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let image_state = |path: &Path| {
        let file = File::open(path).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new()
            .update_reader(file)
            .unwrap()
            .finalize();
        (digest, modified)
    };
    let before = [image_state(&pool.member), image_state(&blank)];
    let request = |group: &str, operation: &str| {
        let mut cmd = ctl();
        cmd.args([group, operation]);
        if group == "dataset" {
            cmd.arg("--pool");
        }
        cmd.arg(&pool.name).arg("--devices");
        cmd
    };
    let status = json(request("pool", "status").arg(&pool.member));
    assert_eq!(status["state"], "EXPORTED");
    let uuid = status["pool_uuid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let catalog = json(request("dataset", "list").arg(&pool.member));
    assert_eq!(catalog["ok"], true);
    assert!(catalog["items"]
        .as_array()
        .is_some_and(|items| !items.is_empty()));

    for (group, operation, forbidden) in
        [("dataset", "list", "items"), ("pool", "status", "health")]
    {
        for paths in [[&pool.member, &blank], [&blank, &pool.member]] {
            let result = request(group, operation)
                .args(paths)
                .arg("--json")
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1), "unused path: {result:?}");
            assert!(result.stderr.is_empty(), "{result:?}");
            let refused: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(refused["ok"], false, "{refused}");
            assert!(refused.get(forbidden).is_none(), "{refused}");
            assert!(
                refused["error"]
                    .as_str()
                    .unwrap()
                    .contains("every supplied device"),
                "{refused}"
            );
            assert!(!claim.exists(), "inspection left an import claim");
        }
    }
    assert_eq!(json(request("dataset", "list").arg(&pool.member)), catalog);
    assert_eq!(json(request("pool", "status").arg(&pool.member)), status);
    assert_eq!([image_state(&pool.member), image_state(&blank)], before);
}

#[test]
fn integrity_check_refuses_any_parsed_limit_before_discovery() {
    let work = tempfile::tempdir().unwrap();
    let missing = work.path().join("not-a-device");
    let check = |flag, value, json, full_stdout| {
        let mut cmd = ctl();
        cmd.args([
            "pool",
            "integrity-check",
            "unopened-limit-test",
            flag,
            value,
        ]);
        if json {
            cmd.arg("--json");
        }
        if full_stdout {
            let full = File::options().write(true).open("/dev/full").unwrap();
            cmd.stdout(Stdio::from(full));
        }
        cmd.arg("--devices").arg(&missing).output().unwrap()
    };
    let reason = "pool integrity-check does not support --max-records or --max-bytes; omit both to check the selected filesystem";
    for (flag, value) in [
        ("--max-records", "0"),
        ("--max-bytes", "0"),
        ("--max-bytes", "16EiB"),
        ("--max-bytes", "0.1B"),
    ] {
        let out = check(flag, value, true, false);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|error| panic!("expected a JSON limit refusal ({error}): {out:?}"));
        assert!(out.stderr.is_empty(), "{out:?}");
        assert_eq!(
            report,
            serde_json::json!({"pool":"unopened-limit-test", "pass":false, "error":reason})
        );
        let out = check(flag, value, true, true);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(reason), "{stderr}");
        assert!(stderr.contains("failed to write JSON limit refusal to stdout:"), "{stderr}");
        assert!(stderr.contains("No space left on device"), "{stderr}");
    }
    let out = check("--max-bytes", "16EiB", false, false);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!("tidefsctl: {reason}\n")
    );
    assert!(!missing.exists());
}

#[test]
fn explicit_pool_commands_report_early_refusals_as_json() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "discovery-refusal");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let blank = work.path().join("blank.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    let missing = work.path().join("missing.img");
    let other = format!("{}-other", pool.name);
    let digest = |path: &Path| {
        blake3::Hasher::new()
            .update_reader(File::open(path).unwrap())
            .unwrap()
            .finalize()
    };
    let before = [digest(&blank), digest(&pool.member)];
    for (name, device, detail) in [
        (pool.name.as_str(), &missing, "label scan failed"),
        (pool.name.as_str(), &blank, "no devices with valid TideFS labels"),
        (other.as_str(), &pool.member, "devices belong to pool"),
    ] {
        for (operation, result, name_key) in [
            ("status", "ok", "pool_name"),
            ("integrity-check", "pass", "pool"),
            ("import", "ok", "pool_name"),
        ] {
            let detail = if operation == "import" && device == &blank {
                "every supplied device to be a selected Pool member"
            } else {
                detail
            };
            let request = || {
                let mut cmd = ctl();
                cmd.args(["pool", operation, name]);
                if operation == "import" {
                    cmd.arg("--no-mount");
                }
                cmd.arg("--devices").arg(device);
                cmd
            };
            let output = request().arg("--json").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).expect("JSON refusal");
            assert_eq!(report[result], false, "{report}");
            assert_eq!(report[name_key], name, "{report}");
            if operation == "import" {
                assert_eq!(report["command"], "pool import", "{report}");
                assert!(report.get("pid").is_none(), "{report}");
                assert!(report.get("pool_uuid").is_none(), "{report}");
            }
            assert!(report["pool_uuid"].is_null(), "{report}");
            assert!(report["error"].as_str().unwrap().contains(detail), "{report}");
            assert!(report.get("state").is_none() && report.get("health").is_none(), "{report}");
            assert!(report.get("verifier").is_none(), "{report}");

            let output = request().output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains(detail), "{output:?}");
        }
    }
    assert_eq!([digest(&blank), digest(&pool.member)], before);
    assert!(!missing.exists());
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_and_exported_integrity_refuse_unused_mirror_inputs() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "padded-roster");
    let peer = work.path().join("mirror.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    let blank = work.path().join("blank.img");
    File::create(&blank).unwrap().set_len(256 << 20).unwrap();
    let created =
        json(
            pool.create()
                .arg(&peer)
                .args(["--redundancy", "replicated=2", "--no-mount"]),
        );
    assert_eq!(created["state"], "EXPORTED");
    pool.mount_again_on(&[], &[&peer]);
    fs::create_dir(pool.mount.join("directory")).unwrap();
    let witness = pool.mount.join("directory/witness");
    let bytes = b"synced data in the selected mirror";
    fs::write(&witness, bytes).unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    File::open(pool.mount.join("directory"))
        .unwrap()
        .sync_all()
        .unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    pool.mount_again_on(&["--read-only"], &[&peer]);
    let digest = || {
        [&pool.member, &peer, &blank].map(|member| {
            let file = File::open(member).unwrap();
            let modified = file.metadata().unwrap().modified().unwrap();
            (
                blake3::Hasher::new()
                    .update_reader(file)
                    .unwrap()
                    .finalize(),
                modified,
            )
        })
    };
    let check = |operation| {
        let mut cmd = ctl();
        cmd.args(["pool", operation, &pool.name]);
        cmd
    };
    let owner = json(&mut check("status"));
    let live = json(&mut check("integrity-check"));
    assert_eq!(live["pass"], true, "{live}");
    assert_eq!(live["state_source"], "live-owner", "{live}");
    let exact = json(
        check("integrity-check")
            .arg("--devices")
            .args([&pool.member, &peer]),
    );
    assert_eq!(exact["pass"], true, "{exact}");
    assert_eq!(exact["state_source"], "live-owner", "{exact}");
    let before = digest();
    for paths in [[&pool.member, &peer, &blank], [&blank, &pool.member, &peer]] {
        let output = check("integrity-check")
            .arg("--devices")
            .args(paths)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "unused integrity path: {output:?}"
        );
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["pass"], false, "{report}");
        assert!(report.get("verifier").is_none(), "{report}");
        assert!(
            report["error"]
                .as_str()
                .unwrap()
                .contains("every supplied device"),
            "{report}"
        );
    }
    assert_eq!(json(&mut check("status"))["pid"], owner["pid"]);
    assert_eq!(fs::read(&witness).unwrap(), bytes);
    assert_eq!(digest(), before);
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    let before = digest();
    let check = |operation| {
        let mut cmd = ctl();
        cmd.args(["pool", operation, &pool.name, "--devices"])
            .arg(&pool.member);
        cmd
    };
    let status = json(&mut check("status"));
    assert_eq!(status["health"], "DEGRADED", "{status}");
    let exact = json(check("integrity-check").arg(&peer));
    assert_eq!(exact["pass"], true, "{exact}");
    assert_eq!(exact["state_source"], "offline-explicit-devices", "{exact}");
    for (extra, reason) in [
        (None, "requires one complete Pool member"),
        (Some(&blank), "every supplied device"),
    ] {
        let mut cmd = check("integrity-check");
        if let Some(extra) = extra {
            cmd.arg(extra);
        }
        let output = cmd.arg("--json").output().unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{report}");
        assert_eq!(report["pass"], false, "{report}");
        assert!(
            report["error"]
                .as_str()
                .is_some_and(|error| error.contains(reason)),
            "{report}"
        );
        assert!(report.get("verifier").is_none(), "{report}");
    }
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn integrity_remove_and_destroy_refuse_two_mounted_pools_with_the_same_name() {
    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "integrity-first");
    let mut second = Pool::new(work.path(), "integrity-second");
    second.name.clone_from(&first.name);
    let check = |member: Option<&Path>| {
        let mut command = ctl();
        command.args(["pool", "integrity-check", &first.name]);
        if let Some(member) = member {
            command.arg("--devices").arg(member);
        }
        command
    };
    let remove_unknown = || ctl().args(["device", "remove", &first.name])
        .arg(work.path().join("not-a-member.img")).output().unwrap();
    let verify_remove_owner = |output: Output| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("mounted pool owner could not remove"), "{output:?}");
    };
    let mount = |pool: &Pool<'_>, dirs: u64| {
        let created = json(pool.create().arg("--no-mount"));
        json(ctl().args(["pool", "import", &pool.name, "--devices"]).arg(&pool.member)
            .arg("--mountpoint").arg(&pool.mount));
        for dir in 0..dirs {
            fs::create_dir(pool.mount.join(dir.to_string())).unwrap();
        }
        File::open(&pool.mount).unwrap().sync_all().unwrap();
        created["pool_guid"].as_str().unwrap().replace('-', "")
    };
    let check_directories = |member, uuid: &str, dirs: u64| {
        let report = json(&mut check(member));
        assert_eq!(report["pass"], true, "{report}");
        assert_eq!(report["state_source"], "live-owner", "{report}");
        assert_eq!(report["scope"], "filesystem-dataset", "{report}");
        assert_eq!(report["pool"], first.name, "{report}");
        assert_eq!(report["pool_name"], first.name, "{report}");
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["filesystem"]["directory_count"], dirs, "{report}");
    };
    let first_uuid = mount(&first, 1);
    check_directories(None, &first_uuid, 2);
    verify_remove_owner(remove_unknown());
    let destroy = |member: Option<(&Path, &str)>| {
        let mut command = ctl();
        command.args(["pool", "destroy", &first.name, "--force", "--zero-superblock", "--json"]);
        if let Some((path, uuid)) = member {
            command.arg("--devices").arg(path).args(["--confirm-uuid", uuid]);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["operation"], "destroy", "{report}");
        report
    };
    let expect_live_destroy_refusal = |report: Value, uuid: &str| {
        assert_eq!(report["code"], "live-owner-pool-destroy-refused", "{report}");
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert_eq!(report["force_requested"], true, "{report}");
        assert_eq!(report["zero_superblock_requested"], true, "{report}");
        assert_eq!(report["shutdown_requested"], false, "{report}");
        assert_eq!(report["label_superblock_action"], "none", "{report}");
    };
    expect_live_destroy_refusal(destroy(None), &first_uuid);
    let second_uuid = mount(&second, 2);
    assert_ne!(first_uuid, second_uuid);
    let claims = || [&first_uuid, &second_uuid]
        .map(|uuid| fs::read(Path::new("/run/tidefs/import").join(uuid)).unwrap());
    let held = claims();
    let ambiguous = check(None).arg("--json").output().unwrap();
    let removal = remove_unknown();
    let destruction = destroy(None);
    for (pool, uuid) in [(&first, &first_uuid), (&second, &second_uuid)] {
        expect_live_destroy_refusal(destroy(Some((&pool.member, uuid))), uuid);
    }
    assert_eq!(claims(), held);
    check_directories(Some(&first.member), &first_uuid, 2);
    check_directories(Some(&second.member), &second_uuid, 3);
    success(ctl().args(["pool", "export", &first.name, "--devices"]).arg(&first.member).output().unwrap());
    check_directories(None, &second_uuid, 3);
    let text = success(check(None).output().unwrap());
    let text = String::from_utf8_lossy(&text);
    assert!(text.contains("pass:          yes") && text.contains("not the whole Pool"), "{text}");
    verify_remove_owner(remove_unknown());
    expect_live_destroy_refusal(destroy(None), &second_uuid);
    second.export();

    let absent = check(None).arg("--json").output().unwrap();
    assert_eq!(absent.status.code(), Some(1), "{absent:?}");
    assert!(absent.stderr.is_empty(), "{absent:?}");
    let absent: Value = serde_json::from_slice(&absent.stdout).unwrap();
    assert_eq!(absent["offline_inputs_required"], true, "{absent}");

    let error = destruction["error"].as_str().unwrap();
    assert!(error.contains("ambiguous live-owner identity"), "{destruction}");
    assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{destruction}");
    for field in ["pool_uuid", "pid", "safe_path"] {
        assert!(destruction.get(field).is_none(), "{destruction}");
    }

    assert_eq!(removal.status.code(), Some(1), "{removal:?}");
    assert!(removal.stdout.is_empty(), "{removal:?}");
    let error = String::from_utf8_lossy(&removal.stderr);
    assert!(error.contains("ambiguous live-owner identity"), "{removal:?}");
    assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{removal:?}");

    assert_eq!(ambiguous.status.code(), Some(1), "{ambiguous:?}");
    assert!(ambiguous.stderr.is_empty(), "{ambiguous:?}");
    let refusal: Value = serde_json::from_slice(&ambiguous.stdout).unwrap();
    assert_eq!(refusal["ok"], false, "{refusal}");
    assert_eq!(refusal["operation"], "integrity-check", "{refusal}");
    assert!(refusal.get("pass").is_none() && refusal.get("filesystem").is_none(), "{refusal}");
    let error = refusal["error"].as_str().unwrap();
    assert!(error.contains("ambiguous live-owner identity"), "{refusal}");
    assert!(error.contains(&first_uuid) && error.contains(&second_uuid), "{refusal}");
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn integrity_reports_the_offline_root_and_live_named_filesystem_scope() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "empty-integrity");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    fs::create_dir(pool.mount.join("directory")).unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    json(
        ctl()
            .args(["filesystem", "create", &format!("{}/named", pool.name), "--devices"])
            .arg(&pool.member),
    );
    let check = |pool: &Pool, offline| {
        let mut command = ctl();
        command.args(["pool", "integrity-check", &pool.name]);
        if offline {
            command.arg("--devices").arg(&pool.member);
        }
        command
    };
    let before = blake3::hash(&fs::read(&pool.member).unwrap());
    let report = json(&mut check(&pool, true));
    assert_eq!(report["pass"], true);
    assert_eq!(report["state_source"], "offline-explicit-devices");
    assert_eq!(report["scope"], "filesystem-dataset", "offline scope missing: {report}");
    assert_eq!(report["dataset_path"], "root");
    assert_eq!(report["filesystem"]["directory_count"], 2);
    assert_eq!(report["verifier"]["checked_content_objects"], 0);
    assert_eq!(report["verifier"]["checked_transaction_manifests"], 1);
    assert_eq!(report["verifier"]["selected_root"]["has_root_authentication"], true);

    let text = success(check(&pool, true).output().unwrap());
    assert!(String::from_utf8_lossy(&text).contains("filesystem dataset 'root' (not the whole Pool)"));
    let refused = check(&pool, true).env(KEY, "43".repeat(32)).arg("--json").output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["pass"], false);
    assert!(report.get("scope").is_none(), "{report}");
    assert!(report.get("dataset_path").is_none(), "{report}");
    assert_eq!(blake3::hash(&fs::read(&pool.member).unwrap()), before);

    pool.mount_dataset_again(Some("named"), &["--read-only"], &[]);
    let report = json(&mut check(&pool, false));
    assert_eq!(report["pass"], true, "{report}");
    assert_eq!(report["state_source"], "live-owner");
    assert_eq!(report["scope"], "filesystem-dataset");
    assert_eq!(report["dataset_path"], "named");
    assert_eq!(report["filesystem"]["directory_count"], 1);
    let text = success(check(&pool, false).output().unwrap());
    assert!(String::from_utf8_lossy(&text).contains("filesystem dataset 'named' (not the whole Pool)"));
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_integrity_selects_an_exact_filesystem_without_a_default_root() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "named-integrity");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    for path in ["data", "sibling"] {
        json(
            ctl()
                .args([
                    "filesystem",
                    "create",
                    &format!("{}/{path}", pool.name),
                    "--devices",
                ])
                .arg(&pool.member),
        );
    }
    json(
        ctl()
            .args([
                "volume",
                "create",
                &format!("{}/blocks", pool.name),
                "--size",
                "4MiB",
                "--devices",
            ])
            .arg(&pool.member),
    );
    pool.mount_dataset_again(Some("data"), &[], &[]);
    let witness = pool.mount.join("witness");
    fs::write(&witness, b"named filesystem integrity witness").unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    let check = |pool: &Pool, dataset: Option<&str>| {
        let mut command = ctl();
        command.args(["pool", "integrity-check", &pool.name]);
        if let Some(dataset) = dataset {
            command.args(["--dataset", dataset]);
        }
        command.arg("--devices").arg(&pool.member);
        command
    };
    let digest = |pool: &Pool| {
        blake3::Hasher::new()
            .update_reader(File::open(&pool.member).unwrap())
            .unwrap()
            .finalize()
    };
    let refusal = |command: &mut Command, expected: &str| {
        let output = command.arg("--json").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["pass"], false, "{report}");
        assert!(
            report["error"].as_str().unwrap().contains(expected),
            "{report}"
        );
        assert!(
            report.get("dataset_path").is_none() && report.get("verifier").is_none(),
            "{report}"
        );
    };
    let before = digest(&pool);
    let report = json(&mut check(&pool, Some("data")));
    assert_eq!(report["pass"], true, "{report}");
    assert_eq!(report["state_source"], "offline-explicit-devices");
    assert_eq!(report["dataset_path"], "data");
    assert!(
        report["verifier"]["checked_content_objects"]
            .as_u64()
            .unwrap()
            > 0
    );
    let report = json(&mut check(&pool, Some("sibling")));
    assert_eq!(report["pass"], true, "{report}");
    assert_eq!(report["dataset_path"], "sibling");
    assert_eq!(report["verifier"]["checked_content_objects"], 0);
    refusal(
        &mut check(&pool, None),
        "existing canonical filesystem root",
    );
    refusal(
        &mut check(&pool, Some("missing")),
        "absent from the canonical catalog",
    );
    refusal(&mut check(&pool, Some("blocks")), "not a filesystem");
    refusal(
        check(&pool, Some("data")).env(KEY, "43".repeat(32)),
        "root authentication",
    );
    assert!(!claim.exists());
    assert_eq!(digest(&pool), before);

    pool.mount_dataset_again(Some("sibling"), &["--read-only"], &[]);
    let held = fs::read(&claim).unwrap();
    refusal(&mut check(&pool, Some("data")), "already imported");
    assert_eq!(fs::read(&claim).unwrap(), held);
    assert_eq!(json(&mut check(&pool, None))["dataset_path"], "sibling");
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());
    assert!(!claim.exists());
}

#[test]
#[ignore = "requires an isolated Linux guest with writable TideFS runtime directories"]
fn offline_integrity_reports_distinct_uuids_for_same_name_pools() {
    let work = tempfile::tempdir().unwrap();
    let first = Pool::new(work.path(), "integrity-identity");
    let second = work.path().join("second.img");
    File::create(&second).unwrap().set_len(64 << 20).unwrap();
    let mut previous_uuid = None;
    for member in [&first.member, &second] {
        let created = json(ctl()
            .args(["pool", "create", &first.name, "--no-mount", "--file-devices", "--devices"])
            .arg(member));
        let uuid = created["pool_guid"].as_str().unwrap();
        assert_ne!(previous_uuid.as_deref(), Some(uuid));
        json(ctl().args(["filesystem", "create", &first.name, "--devices"]).arg(member));

        let mut check = ctl();
        check.args(["pool", "integrity-check", &first.name, "--devices"]).arg(member);
        let text = String::from_utf8(success(check.output().unwrap())).unwrap();
        let report = json(&mut check);
        assert_eq!(report["pass"], true, "{report}");
        assert_eq!(report["pool"], first.name);
        assert_eq!(report["pool_name"], first.name);
        assert_eq!(report["pool_uuid"], uuid, "{report}");
        assert!(text.contains(&format!("  pool uuid:     {uuid}\n")), "{text}");
        assert!(!Path::new("/run/tidefs/import").join(uuid.replace('-', "")).exists());
        previous_uuid = Some(uuid.to_owned());
    }
}

#[test]
#[ignore = "requires an isolated Linux guest with writable TideFS runtime directories"]
fn offline_integrity_preserves_a_dead_owners_import_record() {
    use std::os::unix::fs::MetadataExt;

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "integrity-custody");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let created = json(pool.create().arg("--no-mount"));
    let uuid = created["pool_guid"].as_str().unwrap();
    json(
        ctl()
            .args(["filesystem", "create", &pool.name, "--devices"])
            .arg(&pool.member),
    );
    let digest = || blake3::hash(&fs::read(&pool.member).unwrap());
    let before = digest();
    let check = || {
        let mut command = ctl();
        command
            .args(["pool", "integrity-check", &pool.name, "--devices"])
            .arg(&pool.member);
        command
    };

    let locks = Path::new("/run/tidefs/import");
    let claim = locks.join(uuid.replace('-', ""));
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    // Same boot and namespaces; this positive PID is above Linux's pid_max.
    let record = format!(
        "{} 1 {} {} {}\n",
        i32::MAX,
        boot.trim(),
        fs::metadata("/proc/self/ns/pid").unwrap().ino(),
        fs::metadata("/proc/self/ns/time").unwrap().ino(),
    );
    let mut file = File::create_new(&claim).unwrap();
    std::io::Write::write_all(&mut file, record.as_bytes()).unwrap();
    let inode = file.metadata().unwrap().ino();
    drop(file);

    let machine = check().arg("--json").output().unwrap();
    let text = check().output().unwrap();
    let retained = fs::read_to_string(&claim).ok();
    let retained_inode = fs::metadata(&claim).ok().map(|metadata| metadata.ino());
    if retained_inode == Some(inode) {
        fs::remove_file(&claim).unwrap();
    }
    assert_eq!(retained.as_deref(), Some(record.as_str()), "{machine:?}");
    assert_eq!(retained_inode, Some(inode));
    assert_eq!(digest(), before);
    assert_eq!(machine.status.code(), Some(1), "{machine:?}");
    assert!(machine.stderr.is_empty(), "{machine:?}");
    let refused: Value = serde_json::from_slice(&machine.stdout).unwrap();
    assert_eq!(refused["pass"], false, "{refused}");
    assert!(refused.get("verifier").is_none(), "{refused}");
    let reason = "retains a dead import owner's record";
    assert!(
        refused["error"].as_str().unwrap().contains(reason),
        "{refused}"
    );
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    assert!(
        String::from_utf8_lossy(&text.stderr).contains(reason),
        "{text:?}"
    );

    let report = json(&mut check());
    assert_eq!(report["pool_uuid"], uuid, "{report}");
    assert_eq!(report["dataset_path"], "root", "{report}");
    assert_eq!(report["pass"], true, "{report}");
    assert!(!claim.exists());
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires an isolated Linux guest with writable TideFS runtime directories"]
fn offline_integrity_refuses_a_name_changed_after_discovery() {
    use rustix::fs::{flock, FlockOperation};
    use std::os::unix::fs::{symlink, FileExt};
    use tidefs_types_pool_label_core::{
        decode_device_layout_v1_bytes, decode_label, decode_pool_lifecycle_v1,
        decode_topology_roster_v1, encode_label_with_all_extensions,
        seal_label_with_all_extensions, POOL_LABEL_SIZE,
    };

    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "integrity-name");
    File::options()
        .write(true)
        .open(&pool.member)
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let created = json(pool.create().arg("--no-mount"));
    json(
        ctl()
            .args(["filesystem", "create", &pool.name, "--devices"])
            .arg(&pool.member),
    );

    let replacement = work.path().join("renamed.img");
    fs::copy(&pool.member, &replacement).unwrap();
    let file = File::options()
        .read(true)
        .write(true)
        .open(&replacement)
        .unwrap();
    let other = "reopened-pool-name";
    for offset in [0, file.metadata().unwrap().len() - POOL_LABEL_SIZE as u64] {
        let mut bytes = vec![0; POOL_LABEL_SIZE];
        file.read_exact_at(&mut bytes, offset).unwrap();
        let mut label = decode_label(&bytes).unwrap();
        let layout = decode_device_layout_v1_bytes(&bytes).unwrap();
        let roster = decode_topology_roster_v1(&bytes).unwrap().map(|roster| {
            (0..roster.len())
                .map(|index| roster.member_guid(index).unwrap())
                .collect::<Vec<_>>()
        });
        let lifecycle = decode_pool_lifecycle_v1(&bytes).unwrap();
        label.pool_name.fill(0);
        label.pool_name[..other.len()].copy_from_slice(other.as_bytes());
        label.pool_name_len = other.len() as u16;
        let label =
            seal_label_with_all_extensions(label, layout.as_ref(), roster.as_deref(), lifecycle)
                .unwrap();
        let mut changed = vec![0; POOL_LABEL_SIZE];
        encode_label_with_all_extensions(
            &label,
            layout.as_ref(),
            roster.as_deref(),
            lifecycle,
            &mut changed,
        )
        .unwrap();
        file.write_all_at(&changed, offset).unwrap();
    }
    file.sync_all().unwrap();
    drop(file);

    let selected = work.path().join("selected");
    let next = work.path().join("next");
    symlink(&pool.member, &selected).unwrap();
    symlink(&replacement, &next).unwrap();
    let check = |name| {
        let mut command = ctl();
        command
            .args(["pool", "integrity-check", name, "--devices"])
            .arg(&selected);
        command
    };
    assert_eq!(json(&mut check(&pool.name))["pass"], true);
    let digest = |path| {
        blake3::Hasher::new()
            .update_reader(File::open(path).unwrap())
            .unwrap()
            .finalize()
    };
    let before = [digest(&pool.member), digest(&replacement)];
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(created["pool_guid"].as_str().unwrap().replace('-', ""));
    let gate = File::open(lock_dir).unwrap();
    flock(&gate, FlockOperation::LockExclusive).unwrap();
    let mut child = check(&pool.name)
        .arg("--json")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let fds = format!("/proc/{}/fd", child.id());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fs::read_dir(&fds).is_ok_and(|fds| {
        fds.flatten()
            .any(|entry| fs::read_link(entry.path()).is_ok_and(|target| target == lock_dir))
    }) {
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            panic!(
                "integrity check did not reach import admission: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        thread::sleep(Duration::from_millis(5));
    }
    let swapped = fs::rename(&next, &selected);
    drop(gate);
    if let Err(error) = swapped {
        let _ = child.kill();
        let _ = child.wait();
        panic!("substitute the relabeled member: {error}");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!(
                "integrity check did not return after admission: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!claim.exists(), "{output:?}");
    assert_eq!(
        output.status.code(),
        Some(1),
        "reselected Pool name was not refused: {output:?}"
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pass"], false, "{report}");
    assert!(report.get("pool_uuid").is_none(), "{report}");
    assert!(report.get("verifier").is_none(), "{report}");
    assert!(
        report["error"].as_str().unwrap().contains(&format!(
            "opened members belong to Pool '{other}', not '{}'",
            pool.name
        )),
        "{report}"
    );
    let control = json(&mut check(other));
    assert_eq!(control["pass"], true, "{control}");
    assert_eq!(control["pool"], other);
    assert!(!claim.exists());
    assert_eq!([digest(&pool.member), digest(&replacement)], before);
}

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn live_integrity_refuses_missing_raw_mirror_selectors_without_writing() {
    use std::os::unix::fs::FileExt;

    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "live-integrity-selectors");
    let peer = work.path().join("mirror.img");
    for path in [&pool.member, &peer] {
        File::create(path).unwrap().set_len(64 << 20).unwrap();
    }
    let members = &[peer.as_path()];
    success(pool.create().arg(&peer).args(["--redundancy", "replicated=2", "--no-mount"])
        .output().unwrap());
    pool.mount_again_on(&[], members);
    let witness = pool.mount.join("witness");
    let bytes = b"durable file behind the selected root";
    fs::write(&witness, bytes).unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    pool.export();

    pool.mount_again_on(&["--read-only"], members);
    let pool_name = pool.name.clone();
    let check = || {
        let mut command = ctl();
        command.args(["pool", "integrity-check", &pool_name]);
        command
    };
    let good = json(&mut check());
    assert_eq!(good["pass"], true);
    assert_eq!(good["state_source"], "live-owner");

    // Raw receipt wire: two normal copies and the prepared witness. Leave
    // the peer, Pool labels, and files untouched.
    let offsets = [0x45000, 0x46000, 0x47000];
    let mut copies = [[0_u8; 80]; 3];
    let member = File::options().read(true).write(true).open(&pool.member).unwrap();
    for (offset, copy) in offsets.into_iter().zip(copies.iter_mut()) {
        member.read_exact_at(copy, offset).unwrap();
        assert_ne!(*copy, [0; 80]);
    }
    assert!(copies.windows(2).all(|pair| pair[0] == pair[1]));
    let digest = || [&pool.member, &peer].map(|path| blake3::hash(&fs::read(path).unwrap()));
    let healthy = digest();
    for offset in offsets {
        member.write_all_at(&[0; 80], offset).unwrap();
    }
    member.sync_all().unwrap();
    let damaged = digest();
    let refused = check().arg("--json").output();
    let inspected = digest();
    for (offset, copy) in offsets.into_iter().zip(copies) {
        member.write_all_at(&copy, offset).unwrap();
    }
    member.sync_all().unwrap();
    assert_eq!(inspected, damaged);
    assert_eq!(digest(), healthy);
    let refused = refused.unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["pass"], false);
    assert_eq!(report["state_source"], "live-owner");
    assert_eq!(report["scope"], "filesystem-dataset");
    assert_eq!(report["dataset_path"], "root");
    assert!(report["verifier"]["issues"].as_array().unwrap().iter().any(|issue| {
        issue["reason"].as_str().is_some_and(|reason| reason.contains("selector"))
    }), "{report}");
    assert_eq!(json(&mut check())["pass"], true);
    assert_eq!(fs::read(&witness).unwrap(), bytes);
    pool.export();
    pool.mount_again_on(&[], members);
    assert_eq!(fs::read(&witness).unwrap(), bytes);
    assert_eq!(json(&mut check())["pass"], true);
    pool.export();
}

#[test]
#[ignore = "requires /dev/fuse, mount namespaces and writable TideFS runtime directories"]
fn offline_status_and_integrity_refuse_while_a_read_only_mount_holds_the_claim() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "owned-integrity");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    pool.mount_again(&[]);
    let witness = pool.mount.join("witness");
    let bytes = b"authenticated bytes after a busy offline integrity check";
    fs::write(&witness, bytes).unwrap();
    File::open(&witness).unwrap().sync_all().unwrap();
    File::open(&pool.mount).unwrap().sync_all().unwrap();
    let pool_name = pool.name.clone();
    let check = ["pool", "integrity-check", &pool_name, "--devices"];
    assert_eq!(json(ctl().args(check).arg(&pool.member))["state_source"], "live-owner");
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());

    let labels = json(ctl().args(["pool", "status", &pool.name, "--devices"]).arg(&pool.member));
    let uuid = labels["pool_uuid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let digest = |pool: &Pool<'_>| blake3::hash(&fs::read(&pool.member).unwrap());
    let before = digest(&pool);
    assert!(!claim.exists());
    assert_eq!(labels["state"], "EXPORTED");
    pool.mount_again(&["--read-only"]);
    use std::os::unix::fs::MetadataExt;
    let claim_inode = claim.metadata().unwrap().ino();
    let claim_bytes = fs::read(&claim).unwrap();

    // Hide only the live administration directory, not the import claim or
    // the member. Routing cannot reach the owner from this namespace.
    let hidden = |operation| {
        Command::new("unshare")
            .args(["--mount", "--propagation", "private", "sh", "-ec"])
            .arg("mount -t tmpfs -o size=1m,mode=0755 tmpfs /run/tidefs/pools; exec \"$@\"")
            .arg("sh")
            .arg(env!("CARGO_BIN_EXE_tidefsctl"))
            .args(["pool", operation, &pool_name, "--devices"])
            .arg(&pool.member)
            .arg("--json")
            .env(KEY, "42".repeat(32))
            .output()
            .unwrap()
    };
    let status = hidden("status");
    assert_eq!(status.status.code(), Some(1), "{status:?}");
    let report: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert!(report.get("state").is_none(), "{report}");
    assert!(report["error"].as_str().unwrap().contains("already imported"), "{report}");
    let refused = hidden("integrity-check");
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["state_source"], "offline-explicit-devices");
    assert_eq!(report["pass"], false);
    assert!(report["error"].as_str().unwrap().contains("already imported"), "{report}");
    assert_eq!(claim.metadata().unwrap().ino(), claim_inode);
    assert_eq!(fs::read(&claim).unwrap(), claim_bytes);
    assert_eq!(fs::read(&witness).unwrap(), bytes);
    assert_eq!(digest(&pool), before);
    pool.export();
    assert!(pool.child.take().unwrap().wait().unwrap().success());
    assert!(!claim.exists());
    let exported = hidden("status");
    assert!(exported.status.success(), "{exported:?}");
    assert_eq!(serde_json::from_slice::<Value>(&exported.stdout).unwrap(), labels);
    assert!(!claim.exists());

    let failed = ctl().args(check).arg(&pool.member).arg("--json")
        .env(KEY, "43".repeat(32)).output().unwrap();
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    let report: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(report["pass"], false);
    assert!(report["error"].as_str().unwrap().contains("root authentication"), "{report}");
    assert!(!claim.exists());
    let report = json(ctl().args(check).arg(&pool.member));
    assert_eq!(report["state_source"], "offline-explicit-devices");
    assert_eq!(report["pass"], true);
    assert!(report["verifier"]["checked_content_objects"].as_u64().unwrap() > 0);
    assert!(!claim.exists());
    assert_eq!(digest(&pool), before);
}

#[cfg(feature = "block-volume")]
#[path = "local_operator_lifecycle/shared_space.rs"]
mod shared_space;

#[path = "local_operator_lifecycle/reservation_recovery.rs"]
mod reservation_recovery;

#[test]
#[ignore = "requires /dev/fuse, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_filesystem_set_holds_exact_pool_until_export() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "fs-set-claim");
    let peer = work.path().join("fs-set-peer.img");
    File::create(&peer).unwrap().set_len(256 << 20).unwrap();
    assert_eq!(
        json(
            pool.create()
                .arg(&peer)
                .args(["--no-mount", "--redundancy", "replicated=2"])
        )["state"],
        "EXPORTED"
    );
    pool.mount_again_on(&[], &[&peer]);
    let child = format!("{}/child", pool.name);
    json(ctl().args(["filesystem", "create", &child, "--no-mount"]));
    pool.export();

    let members = [pool.member.clone(), peer];
    let entries = tidefs_pool_scan::scan_labels(&members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    let digest = || {
        members.each_ref().map(|member| {
            blake3::Hasher::new()
                .update_reader(File::open(member).unwrap())
                .unwrap()
                .finalize()
        })
    };
    let set = |target: &str, assignment: &str| {
        let mut command = ctl();
        command
            .args(["filesystem", "set", target, assignment, "--devices"])
            .args(&members);
        command
    };
    let property = || {
        json(
            ctl()
                .args(["filesystem", "get", &child, "access.atime", "--devices"])
                .args(&members),
        )["value"]
            .clone()
    };
    assert_eq!(property(), true);
    let before = digest();
    tidefs_pool_import::with_exported_pool_inspection(
        &members,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |_| {
            let output = set(&child, "access.atime=off").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("no reachable live owner interface"),
                "{output:?}"
            );
        },
    )
    .unwrap();
    assert_eq!(digest(), before);
    let mut wrong_key = set(&child, "access.atime=off");
    wrong_key.env(KEY, "43".repeat(32));
    for mut command in [
        wrong_key,
        set(&child, "not-a-real-property=off"),
        set(&format!("{}/missing", pool.name), "access.atime=off"),
    ] {
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(digest(), before);
    }
    assert_eq!(json(&mut set(&child, "access.atime=off"))["value"], false);
    assert_eq!(property(), false);
    assert_eq!(
        json(
            ctl()
                .args(["pool", "status", &pool.name, "--devices"])
                .args(&members)
        )["state"],
        "EXPORTED"
    );
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_volume_set_needs_no_filesystem_root_and_holds_the_claim() {
    let work = tempfile::tempdir().unwrap();
    let blocked = work.path().join("blocked");
    File::create_new(&blocked).unwrap();
    for mirrored in [false, true] {
        let pool = Pool::new(
            work.path(),
            if mirrored {
                "volume-set-mirror"
            } else {
                "volume-set"
            },
        );
        let peer = work.path().join("volume-set-peer.img");
        let mut members = vec![pool.member.clone()];
        let mut create = pool.create();
        if mirrored {
            File::create(&peer).unwrap().set_len(256 << 20).unwrap();
            members.push(peer.clone());
            create.arg(&peer).args(["--redundancy", "replicated=2"]);
        }
        let created = json(create.arg("--no-mount"));
        assert_eq!(created["state"], "EXPORTED");
        let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
        let name = format!("{}/data", pool.name);
        let missing = format!("{}/missing", pool.name);
        let offline = |args: &[&str]| {
            let mut command = ctl();
            command
                .args(args)
                .arg("--devices")
                .args(&members)
                .env_remove(KEY)
                .env("TMPDIR", work.path());
            command
        };
        json(&mut offline(&["volume", "create", &name, "--size", "8MiB"]));
        let property = || json(&mut offline(&["volume", "get", &name, "access.readonly"]));
        let geometry = || json(&mut offline(&["volume", "get", &name, "space.capacity"]));
        assert_eq!(property()["value"], false);
        assert_eq!(geometry()["value"], 8 << 20);
        let member_state = || {
            members.iter().map(|member| {
                let file = File::open(member).unwrap();
                let modified = file.metadata().unwrap().modified().unwrap();
                let digest = blake3::Hasher::new().update_reader(file).unwrap().finalize();
                (digest, modified)
            }).collect::<Vec<_>>()
        };
        let before = member_state();
        let clear = ["volume", "set", &name, "access.readonly=-"];
        assert_eq!(json(&mut offline(&clear))["clear"], true);
        assert_eq!(member_state(), before, "clearing a missing volume override must not write");
        let entries = tidefs_pool_scan::scan_labels(&members).unwrap();
        let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
        let set = ["volume", "set", &name, "access.readonly=on"];
        assert_dataset_metadata_refusal(|| offline(&set), "volume set", &blocked, &uuid);
        assert_eq!(member_state(), before);
        assert_eq!(property()["value"], false);
        tidefs_pool_import::with_exported_pool_inspection(
            &members,
            Path::new("/run/tidefs/import"),
            config.pool_uuid,
            |_| {
                let output = offline(&clear).output().unwrap();
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("no reachable live owner interface"),
                    "{output:?}"
                );
            },
        )
        .unwrap();
        for args in [
            ["volume", "set", &missing, "access.readonly=on"],
            ["volume", "set", &name, "not-a-real-property=on"],
        ] {
            let output = offline(&args).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
        }
        if mirrored {
            let output = ctl()
                .args(clear)
                .arg("--devices")
                .arg(&members[0])
                .env_remove(KEY)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
        }
        assert_eq!(member_state(), before);
        assert_eq!(json(&mut offline(&set))["value"], true);
        let persisted = property();
        assert_eq!(persisted["value"], true);
        assert_eq!(persisted["source"], "local");
        let after = member_state();
        assert_eq!(json(&mut offline(&set))["value"], true);
        assert_eq!(member_state(), after, "repeating a volume override must not write");
        assert_eq!(json(&mut offline(&clear))["clear"], true);
        assert_eq!(property()["source"], "default");
        assert_eq!(geometry()["value"], 8 << 20);
        assert_eq!(
            json(&mut offline(&["pool", "status", &pool.name]))["state"],
            "EXPORTED"
        );
    }
}

#[test]
#[ignore = "requires /dev/fuse, strace, mount and unmount permissions, and writable TideFS runtime directories"]
fn offline_strategy_lists_the_selected_named_filesystems_flags() {
    let work = tempfile::tempdir().unwrap();
    let mut pool = Pool::new(work.path(), "named-strategy-list");
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let selected = format!("{}/selected", pool.name);
    let sibling = format!("{}/sibling", pool.name);
    for name in [&selected, &sibling] {
        json(
            ctl()
                .args(["filesystem", "create", name, "--devices"])
                .arg(&pool.member),
        );
    }
    let feature = "org.tidefs:posix_acl";
    pool.mount_dataset_again(Some("selected"), &[], &[]);
    success(
        ctl()
            .args(["filesystem", "set-strategy", &selected, "--enable", feature])
            .output()
            .unwrap(),
    );
    let live_rows = success(
        ctl()
            .args(["filesystem", "set-strategy", &selected, "--list", "--devices"])
            .arg(&pool.member)
            .env_remove(KEY)
            .output()
            .unwrap(),
    );
    assert!(
        String::from_utf8_lossy(&live_rows).contains(feature),
        "{live_rows:?}"
    );
    pool.export();

    let list = |name: &str| {
        let mut command = ctl();
        command
            .args(["filesystem", "set-strategy", name, "--list", "--devices"])
            .arg(&pool.member);
        command
    };
    let digest = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        (
            blake3::Hasher::new()
                .update_reader(file)
                .unwrap()
                .finalize(),
            modified,
        )
    };
    let before = digest();
    let lock_dir = Path::new("/run/tidefs/import");
    let claim = lock_dir.join(uuid);
    let trace_path = work.path().join("strategy-claim.trace");
    for mode in [Some("--list"), None] {
        for key in [None, Some("not-a-key")] {
            let mut command = Command::new("timeout");
            command.args(["--kill-after=2s", "8s", "strace", "--kill-on-exit", "-f", "-P"])
                .arg(lock_dir).arg("-P").arg(&claim).args(["-e", "trace=%file", "-o"]).arg(&trace_path)
                .arg(env!("CARGO_BIN_EXE_tidefsctl"))
                .args(["filesystem", "set-strategy", &selected]).args(mode)
                .arg("--devices").arg(&pool.member).env("TMPDIR", work.path());
            match key {
                Some(key) => { command.env(KEY, key); }
                None => { command.env_remove(KEY); }
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains("root authentication key is required") && !error.contains("not-a-key"), "{output:?}");
            let trace = fs::read_to_string(&trace_path).unwrap();
            assert!(!trace.contains("/run/tidefs/import"), "key refusal touched import custody: {trace}");
            assert!(!claim.exists());
            assert_eq!(digest(), before);
        }
    }
    assert_eq!(success(list(&selected).output().unwrap()), live_rows);
    assert_eq!(
        success(list(&sibling).output().unwrap()),
        b"filesystem 'sibling' has no feature flags enabled\n"
    );
    let refused = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
    };
    refused(
        list(&selected).env(KEY, "43".repeat(32)).output().unwrap(),
        "authentication",
    );
    refused(
        list(&pool.name).output().unwrap(),
        "existing canonical filesystem root",
    );
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |_| {
            refused(
                list(&selected).output().unwrap(),
                "no reachable live owner interface",
            )
        },
    )
    .unwrap();
    assert_eq!(success(list(&selected).output().unwrap()), live_rows);
    assert_eq!(digest(), before);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_pool_properties_authenticate_named_filesystem_roots() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "named-pool-props");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&pool.member);
        command
    };
    for path in ["first", "second"] {
        let target = format!("{}/{path}", pool.name);
        json(&mut offline(&["filesystem", "create", &target]));
    }
    let get = || offline(&["pool", "get", &pool.name, "members.present"]);
    let list = || offline(&["pool", "list-props", &pool.name]);
    let fingerprint = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new()
            .update_reader(file)
            .unwrap()
            .finalize();
        (digest, modified)
    };
    let before = fingerprint();
    assert_eq!(json(&mut get())["value"], 1);
    let rows = String::from_utf8(success(list().output().unwrap())).unwrap();
    assert!(
        rows.lines().any(|line| line.starts_with("members.present")),
        "{rows}"
    );
    let refused = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
    };
    refused(
        get().env_remove(KEY).output().unwrap(),
        "root authentication key is required",
    );
    refused(
        list().env(KEY, "43".repeat(32)).output().unwrap(),
        "authentication",
    );
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |_| {
            for output in [get().output().unwrap(), list().output().unwrap()] {
                refused(output, "no reachable live owner interface");
            }
        },
    )
    .unwrap();
    assert_eq!(json(&mut get())["value"], 1);
    let root = offline(&["filesystem", "get", &pool.name, "access.readonly"])
        .output()
        .unwrap();
    refused(root, "existing canonical filesystem root");
    assert_eq!(fingerprint(), before);

    // A verified first filesystem does not authorize a partial Pool report.
    let last = format!("{}/third", pool.name);
    json(offline(&["filesystem", "create", &last]).env(KEY, "43".repeat(32)));
    let before = fingerprint();
    refused(get().output().unwrap(), "read-only filesystem 'third'");
    refused(list().output().unwrap(), "read-only filesystem 'third'");
    assert_eq!(fingerprint(), before);
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_pool_set_preserves_a_named_only_filesystem_catalog() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "named-pool-set");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&pool.member);
        command
    };
    for path in ["first", "second"] {
        let target = format!("{}/{path}", pool.name);
        json(&mut offline(&["filesystem", "create", &target]));
    }
    let set = |assignment| offline(&["pool", "set", &pool.name, assignment]);
    let get = || offline(&["pool", "get", &pool.name, "perf.write-workers"]);
    let catalog = || json(&mut offline(&["filesystem", "list", "--pool", &pool.name]));
    let before_catalog = catalog();
    success(set("perf.write-workers=3").output().unwrap());
    assert_eq!(json(&mut get())["value"], 3);
    assert_eq!(
        catalog(),
        before_catalog,
        "pool set must not bootstrap a default root"
    );
    assert_eq!(
        json(&mut offline(&["pool", "status", &pool.name]))["state"],
        "EXPORTED"
    );

    let fingerprint = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new()
            .update_reader(file)
            .unwrap()
            .finalize();
        (digest, modified)
    };
    let refused = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
    };
    let before = fingerprint();
    refused(
        set("perf.write-workers=4")
            .env(KEY, "43".repeat(32))
            .output()
            .unwrap(),
        "authentication",
    );
    let members = std::slice::from_ref(&pool.member);
    let entries = tidefs_pool_scan::scan_labels(members).unwrap();
    let config = tidefs_pool_scan::PoolAssembler::assemble(&entries, None).unwrap();
    tidefs_pool_import::with_exported_pool_inspection(
        members,
        Path::new("/run/tidefs/import"),
        config.pool_uuid,
        |_| {
            refused(
                set("perf.write-workers=4").output().unwrap(),
                "no reachable live owner interface",
            )
        },
    )
    .unwrap();
    assert_eq!(fingerprint(), before);
    assert_eq!(json(&mut get())["value"], 3);

    // A verified carrier does not authorize writes if a later root refuses the key.
    let last = format!("{}/third", pool.name);
    json(offline(&["filesystem", "create", &last]).env(KEY, "43".repeat(32)));
    let before = fingerprint();
    refused(
        set("perf.write-workers=4").output().unwrap(),
        "read-only filesystem 'third'",
    );
    assert_eq!(fingerprint(), before);
}

#[test]
#[ignore = "requires /dev/full and writable TideFS runtime directories"]
fn offline_property_stdout_failure_does_not_panic_or_hide_refusals() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "property-stdout");
    File::options().write(true).open(&pool.member).unwrap().set_len(64 << 20).unwrap();
    let created = json(pool.create().arg("--no-mount"));
    assert_eq!(created["state"], "EXPORTED");
    let uuid = created["pool_guid"].as_str().unwrap().replace('-', "");
    let claim = Path::new("/run/tidefs/import").join(uuid);
    let filesystem = format!("{}/files", pool.name);
    let volume = format!("{}/disk", pool.name);
    let snapshot = format!("{volume}@saved");
    let offline = |args: &[&str]| {
        let mut command = ctl();
        command.args(args).arg("--devices").arg(&pool.member);
        command
    };
    success(offline(&["filesystem", "create", &filesystem]).output().unwrap());
    success(offline(&["volume", "create", &volume, "--size", "1MiB"]).output().unwrap());
    success(offline(&["snapshot", "create", &snapshot]).output().unwrap());

    let digest = || blake3::Hasher::new().update_reader(File::open(&pool.member).unwrap()).unwrap().finalize();
    let before = digest();
    let full = |command: &mut Command, reason: Option<&str>| {
        let sink = File::options().write(true).open("/dev/full").unwrap();
        let output = command.stdout(Stdio::from(sink)).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("failed to write property report to stdout"), "{stderr}");
        assert!(stderr.contains("No space left on device"), "{stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
        if let Some(reason) = reason {
            assert!(stderr.contains(reason), "{stderr}");
        }
        assert!(!claim.exists(), "{}", claim.display());
        assert_eq!(digest(), before);
    };
    for (args, value) in [
        (["pool", "get", pool.name.as_str(), "members.present"], serde_json::json!(1)),
        (["filesystem", "get", filesystem.as_str(), "access.readonly"], serde_json::json!(false)),
        (["volume", "get", volume.as_str(), "space.capacity"], serde_json::json!(1 << 20)),
        (["snapshot", "get", snapshot.as_str(), "snapshot.source_type"], serde_json::json!("volume")),
    ] {
        assert_eq!(json(&mut offline(&args))["value"], value, "{args:?}");
        full(offline(&args).arg("--json"), None);
    }
    let rows = ["pool", "list-props", pool.name.as_str()];
    let text = success(offline(&rows).output().unwrap());
    assert!(String::from_utf8_lossy(&text).contains("members.present"));
    full(&mut offline(&rows), None);

    for (args, key, reason) in [
        (["pool", "get", pool.name.as_str(), "members.present"], false, "root authentication key is required"),
        (["snapshot", "get", snapshot.as_str(), "unknown.probe"], true, "unknown property"),
    ] {
        let refuse = || {
            let mut command = offline(&args);
            command.arg("--json");
            if !key {
                command.env_remove(KEY);
            }
            command
        };
        let output = refuse().output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        let message = report["error"].as_str().unwrap();
        assert!(message.contains(reason), "{report}");
        full(&mut refuse(), Some(message));
    }
}

#[test]
#[ignore = "requires writable TideFS runtime directories"]
fn offline_pool_get_preserves_json_for_property_read_refusals() {
    let work = tempfile::tempdir().unwrap();
    let pool = Pool::new(work.path(), "property-get-json");
    assert_eq!(json(pool.create().arg("--no-mount"))["state"], "EXPORTED");
    let target = format!("{}/named", pool.name);
    json(
        ctl()
            .args(["filesystem", "create", &target, "--devices"])
            .arg(&pool.member),
    );
    let get = |name: &str, member: &Path| {
        let mut command = ctl();
        command
            .args(["pool", "get", name, "members.present", "--devices"])
            .arg(member);
        command
    };
    let assert_refusal = |output: Output, reason: &str| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("expected a JSON refusal: {error}: {output:?}"));
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["operation"], "get", "{report}");
        assert!(
            report["error"].as_str().unwrap().contains(reason),
            "{report}"
        );
    };
    let fingerprint = || {
        let file = File::open(&pool.member).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let digest = blake3::Hasher::new()
            .update_reader(file)
            .unwrap()
            .finalize();
        (digest, modified)
    };
    let before = fingerprint();
    let absent = work.path().join("missing.img");
    assert_refusal(
        get(&pool.name, &absent).arg("--json").output().unwrap(),
        "label scan failed",
    );
    let blank = work.path().join("blank.img");
    File::create(&blank).unwrap().set_len(64 << 20).unwrap();
    assert_refusal(
        get(&pool.name, &blank).arg("--json").output().unwrap(),
        "pool assembly failed",
    );
    assert_refusal(
        get("wrong-pool", &pool.member)
            .arg("--json")
            .output()
            .unwrap(),
        "devices belong to pool",
    );
    assert_refusal(
        get(&pool.name, &pool.member)
            .env_remove(KEY)
            .arg("--json")
            .output()
            .unwrap(),
        "root authentication key is required",
    );
    assert_refusal(
        get(&pool.name, &pool.member)
            .env(KEY, "43".repeat(32))
            .arg("--json")
            .output()
            .unwrap(),
        "authentication",
    );
    let text = get("wrong-pool", &pool.member).output().unwrap();
    assert_eq!(text.status.code(), Some(1), "{text:?}");
    assert!(text.stdout.is_empty(), "{text:?}");
    assert!(
        String::from_utf8_lossy(&text.stderr)
            .starts_with("tidefsctl pool get: devices belong to pool"),
        "{text:?}"
    );
    assert_eq!(json(&mut get(&pool.name, &pool.member))["value"], 1);
    assert_eq!(fingerprint(), before);
}

#[test]
#[ignore = "requires Linux strace and writable TideFS runtime directories"]
fn offline_pool_set_repeats_are_read_only() {
    let work = tempfile::tempdir().unwrap();
    for named in [false, true] {
        let pool = Pool::new(
            work.path(),
            if named {
                "named-pool-noop"
            } else {
                "root-pool-noop"
            },
        );
        let mut members = vec![pool.member.clone()];
        if named {
            let mirror = work.path().join("pool-noop-peer.img");
            File::create(&mirror).unwrap().set_len(256 << 20).unwrap();
            members.push(mirror);
        }
        let mut create = pool.create();
        if named {
            create
                .arg(&members[1])
                .args(["--redundancy", "replicated=2"]);
        }
        assert_eq!(json(create.arg("--no-mount"))["state"], "EXPORTED");
        let offline = |args: &[&str]| {
            let mut command = ctl();
            command.args(args).arg("--devices").args(&members);
            command
        };
        let set = |assignment| offline(&["pool", "set", &pool.name, assignment]);
        if named {
            let target = format!("{}/named", pool.name);
            json(&mut offline(&["filesystem", "create", &target]));
        } else {
            success(set("perf.parity-workers=3").output().unwrap());
        }
        let property = || {
            json(&mut offline(&[
                "pool",
                "get",
                &pool.name,
                "perf.write-workers",
            ]))
        };
        let fingerprint = || {
            members
                .iter()
                .map(|member| {
                    let file = File::open(member).unwrap();
                    let mtime = file.metadata().unwrap().modified().unwrap();
                    (
                        blake3::Hasher::new()
                            .update_reader(file)
                            .unwrap()
                            .finalize(),
                        mtime,
                    )
                })
                .collect::<Vec<_>>()
        };
        let trace_path = work.path().join("pool-noop.trace");
        let trace_set = |assignment| {
            let mut tracer = Command::new("strace");
            tracer.args([
                "-f",
                "-qq",
                "-e",
                "trace=write,writev,pwrite64,pwritev,pwritev2",
            ]);
            for member in &members {
                tracer.arg("-P").arg(member);
            }
            success(
                tracer
                    .arg("-o")
                    .arg(&trace_path)
                    .arg(env!("CARGO_BIN_EXE_tidefsctl"))
                    .args(["pool", "set", &pool.name, assignment, "--devices"])
                    .args(&members)
                    .env(KEY, "42".repeat(32))
                    .output()
                    .unwrap(),
            );
            fs::read_to_string(&trace_path).unwrap()
        };
        let default = property();
        assert_eq!(default["source"], "default");
        let before = fingerprint();
        let writes = trace_set("perf.write-workers=-");
        assert!(
            writes.is_empty(),
            "clearing a missing Pool override wrote the member: {writes}"
        );
        assert_eq!(fingerprint(), before);
        let assignment = format!("perf.write-workers={}", default["value"].as_u64().unwrap());
        assert!(
            !trace_set(&assignment).is_empty(),
            "the tracer must detect a real local override"
        );
        assert_eq!(property()["source"], "local");
        let before = fingerprint();
        let wrong_key = set(&assignment).env(KEY, "43".repeat(32)).output().unwrap();
        assert_eq!(wrong_key.status.code(), Some(1), "{wrong_key:?}");
        assert!(wrong_key.stdout.is_empty(), "{wrong_key:?}");
        assert!(
            trace_set(&assignment).is_empty(),
            "repeating a Pool override wrote the member"
        );
        assert_eq!(fingerprint(), before);
        assert!(
            !trace_set("perf.write-workers=-").is_empty(),
            "clearing an existing override must publish"
        );
        assert_eq!(property(), default);
        assert_eq!(
            json(&mut offline(&["pool", "status", &pool.name]))["state"],
            "EXPORTED"
        );
    }
}
