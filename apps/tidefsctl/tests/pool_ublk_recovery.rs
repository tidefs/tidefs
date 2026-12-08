// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "block-volume"))]

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tidefsctl"))
}

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires an isolated root Linux QA guest with ublk and no existing exports"]
fn numeric_detach_refuses_owned_slots_and_allows_untagged_reuse() {
    use std::os::fd::AsFd;
    use tidefs_block_volume_adapter_ublk_control_runtime::{
        control_slot_guard::{allocate_delegated, allocate_local},
        issue_del_dev, issue_fresh_add_dev, issue_get_dev_info2, UblkControlAddDevInput,
        UblkControlDelDevInput, TIDEFS_UBLK_FIXED_FEATURES,
    };

    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(fs::read_dir("/sys/class/ublk-char")
        .unwrap()
        .next()
        .is_none());
    let open = || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/ublk-control")
            .unwrap()
    };
    let detach = |id: u32| {
        cli()
            .args(["block", "detach", &id.to_string()])
            .output()
            .unwrap()
    };
    let input = UblkControlAddDevInput {
        nr_hw_queues: 1,
        queue_depth: 1,
        max_io_buf_bytes: 4096,
        flags: TIDEFS_UBLK_FIXED_FEATURES,
    };
    let control = open();
    let delegated = allocate_delegated(open(), input).unwrap().dev_info.dev_id;
    let refusal = detach(delegated);
    let still_owned = issue_get_dev_info2(control.as_fd(), delegated).is_ok();
    if still_owned {
        issue_del_dev(
            control.as_fd(),
            UblkControlDelDevInput { dev_id: delegated },
        )
        .unwrap();
    }
    assert!(!refusal.status.success() && still_owned);
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("is delegated"));

    let local = allocate_local(open(), input).unwrap().dev_info.dev_id;
    let refusal = detach(local);
    let still_owned = issue_get_dev_info2(control.as_fd(), local).is_ok();
    if still_owned {
        issue_del_dev(control.as_fd(), UblkControlDelDevInput { dev_id: local }).unwrap();
    }
    assert!(!refusal.status.success() && still_owned);
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("close it through its attach owner"));
    assert_eq!(local, delegated);

    let ordinary = issue_fresh_add_dev(control.as_fd(), input)
        .unwrap()
        .dev_info
        .dev_id;
    let removed = detach(ordinary);
    let still_owned = issue_get_dev_info2(control.as_fd(), ordinary).is_ok();
    if still_owned {
        issue_del_dev(control.as_fd(), UblkControlDelDevInput { dev_id: ordinary }).unwrap();
    }
    assert_eq!(
        ordinary, delegated,
        "expected the same numeric slot to be reused"
    );
    checked(removed);
    assert!(!still_owned);
}

fn wait<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(value) = f() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for ublk state"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn disks() -> Vec<String> {
    let mut disks: Vec<_> = fs::read_dir("/sys/block")
        .unwrap()
        .map(|ent| ent.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("ublkb"))
        .collect();
    disks.sort();
    disks
}

struct Member {
    path: String,
    image: PathBuf,
    pool: String,
    runtime: PathBuf,
}
impl Member {
    fn new(dir: &Path, ordinal: u8) -> Self {
        Self::with_capacity(dir, ordinal, 256 * 1024 * 1024)
    }

    fn with_capacity(dir: &Path, ordinal: u8, capacity: u64) -> Self {
        let pool = format!("test-ublk-recovery-{}-{ordinal}", std::process::id());
        let image = dir.join(format!("member-{ordinal}"));
        File::create_new(&image).unwrap().set_len(capacity).unwrap();
        let path = checked(
            Command::new("losetup")
                .args(["--find", "--show"])
                .arg(&image)
                .output()
                .unwrap(),
        )
        .trim()
        .to_owned();
        let mut member = Self {
            path,
            image,
            pool,
            runtime: PathBuf::new(),
        };
        checked(
            Command::new("udevadm")
                .args(["settle", "--timeout=10"])
                .output()
                .unwrap(),
        );
        member.assert_owned_loop();
        let created = checked(
            cli()
                .args([
                    "pool",
                    "create",
                    &member.pool,
                    "--no-mount",
                    "--zero",
                    "--json",
                    "--devices",
                    &member.path,
                ])
                .output()
                .unwrap(),
        );
        let json: serde_json::Value = serde_json::from_str(&created).unwrap();
        let uuid = json["pool_guid"].as_str().unwrap().replace('-', "");
        member.runtime = Path::new("/run/tidefs/pools").join(uuid);
        checked(
            cli()
                .args([
                    "volume",
                    "create",
                    &member.target(),
                    "--size",
                    "8388608",
                    "--devices",
                    &member.path,
                ])
                .output()
                .unwrap(),
        );
        member
    }
    fn assert_owned_loop(&self) {
        assert_eq!(
            checked(
                Command::new("losetup")
                    .args(["-n", "-O", "BACK-FILE", &self.path])
                    .output()
                    .unwrap()
            )
            .trim(),
            self.image.to_str().unwrap()
        );
    }
    fn target(&self) -> String {
        format!("{}/vol", self.pool)
    }
    fn attach(&self) -> Command {
        let mut cmd = cli();
        cmd.args([
            "block",
            "attach",
            &self.target(),
            "--devices",
            &self.path,
            "--queue-depth",
            "8",
            "--drain-deadline-secs",
            "5",
        ]);
        cmd
    }
    fn record(&self) -> PathBuf {
        self.runtime.join("ublk-disk")
    }
    fn assert_exported(&self) {
        let status = checked(
            cli()
                .args([
                    "pool",
                    "status",
                    &self.pool,
                    "--json",
                    "--devices",
                    &self.path,
                ])
                .output()
                .unwrap(),
        );
        let json: serde_json::Value = serde_json::from_str(&status).unwrap();
        assert_eq!(json["state"], "EXPORTED");
    }
}
impl Drop for Member {
    fn drop(&mut self) {
        let Ok(out) = Command::new("losetup")
            .args(["-n", "-O", "BACK-FILE", &self.path])
            .output()
        else {
            return;
        };
        if out.status.success()
            && String::from_utf8_lossy(&out.stdout).trim() == self.image.to_string_lossy()
        {
            let _ = Command::new("losetup")
                .args(["--detach", &self.path])
                .status();
        }
    }
}

struct Owner {
    child: Child,
    log: PathBuf,
}
impl Owner {
    fn attach(member: &Member, log: PathBuf) -> Self {
        let child = member
            .attach()
            .stdout(Stdio::null())
            .stderr(File::create_new(&log).unwrap())
            .spawn()
            .unwrap();
        Self { child, log }
    }
    fn serving(&mut self) -> Disk {
        wait(|| {
            let log = fs::read_to_string(&self.log).unwrap();
            assert!(self.child.try_wait().unwrap().is_none(), "{log}");
            let dev = log
                .lines()
                .find_map(|line| line.strip_prefix("tidefs ublk carrier: serving /dev/"))?;
            Some(Disk::read(dev))
        })
    }
    fn crash(&mut self) {
        self.child.kill().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(self.child.wait().unwrap().signal(), Some(libc::SIGKILL));
    }
    fn close(&mut self) {
        // SAFETY: this live Child's process ID is owned by the test and has not been reaped.
        assert_eq!(
            unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) },
            0
        );
        let status = wait(|| self.child.try_wait().unwrap());
        assert!(
            status.success(),
            "{}",
            fs::read_to_string(&self.log).unwrap()
        );
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Disk {
    name: String,
    seq: u64,
}
#[repr(align(4096))]
struct Page([u8; 4096]);
impl Disk {
    fn read(name: &str) -> Self {
        assert!(name
            .strip_prefix("ublkb")
            .is_some_and(|id| id.parse::<u32>().is_ok()));
        let seq = fs::read_to_string(Path::new("/sys/block").join(name).join("diskseq"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        Self {
            name: name.to_owned(),
            seq,
        }
    }
    fn open(&self) -> File {
        wait(|| {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_DIRECT | libc::O_NOFOLLOW)
                .open(Path::new("/dev").join(&self.name))
            {
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENXIO)) => None,
                other => Some(other.unwrap()),
            }
        })
    }
    fn write_flush(&self, marker: u8) {
        let fd = self.open();
        let page = Page([marker; 4096]);
        assert_eq!(fd.write_at(&page.0, 0).unwrap(), page.0.len());
        fd.sync_all().unwrap();
    }
    fn assert_data(&self, marker: u8) {
        let mut page = Page([0; 4096]);
        assert_eq!(self.open().read_at(&mut page.0, 0).unwrap(), page.0.len());
        assert_eq!(page.0, [marker; 4096]);
    }
}

#[test]
#[ignore = "requires an isolated root Linux QA guest with ublk and real disposable loop members"]
fn idle_named_ublk_stops_before_the_drain_deadline_and_preserves_data() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(
        disks().is_empty(),
        "run on a clean isolated guest, not a live system"
    );
    let scratch = tempfile::tempdir().unwrap();
    let member = Member::new(scratch.path(), 1);
    let mut owner = Owner::attach(&member, scratch.path().join("idle-first.log"));
    let disk = owner.serving();
    disk.write_flush(0x71);
    // Leave an acknowledged write dirty. The owner must flush it on close.
    let dirty = Page([0xc3; 4096]);
    assert_eq!(disk.open().write_at(&dirty.0, 4096).unwrap(), dirty.0.len());

    let before_close = std::time::Instant::now();
    owner.close();
    let elapsed = before_close.elapsed();
    eprintln!("idle named ublk close: {elapsed:?}");
    let close_limit = std::time::Duration::from_secs(3);
    assert!(
        elapsed < close_limit,
        "idle close took {elapsed:?}; drain deadline is 5s"
    );
    assert!(disks().is_empty());
    assert!(!member.record().exists());
    member.assert_exported();

    let mut reopened = Owner::attach(&member, scratch.path().join("idle-reopened.log"));
    let disk = reopened.serving();
    disk.assert_data(0x71);
    let mut actual = Page([0; 4096]);
    assert_eq!(
        disk.open().read_at(&mut actual.0, 4096).unwrap(),
        dirty.0.len()
    );
    assert_eq!(actual.0, dirty.0);
    reopened.close();
    member.assert_exported();
}

#[test]
#[ignore = "requires an isolated root Linux QA guest with ublk and real disposable loop members"]
fn recover_two_same_capacity_named_pools_without_crossing_disks() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(
        disks().is_empty(),
        "run on a clean isolated guest, not a live system"
    );
    let scratch = tempfile::tempdir().unwrap();
    let a = Member::new(scratch.path(), 1);
    let b = Member::new(scratch.path(), 2);

    fs::create_dir_all(a.record().with_extension("tmp")).unwrap();
    let unpublished = a.attach().output().unwrap();
    assert!(!unpublished.status.success());
    let error = String::from_utf8_lossy(&unpublished.stderr);
    assert!(
        error.contains("publish standalone ublk disk incarnation"),
        "{error}"
    );
    assert!(!error.contains("serving /dev/"), "{error}");
    assert!(disks().is_empty());
    a.assert_exported();
    fs::remove_dir(a.record().with_extension("tmp")).unwrap();

    let mut owner_a = Owner::attach(&a, scratch.path().join("a-first.log"));
    let disk_a = owner_a.serving();
    let mut owner_b = Owner::attach(&b, scratch.path().join("b-first.log"));
    let disk_b = owner_b.serving();
    assert_ne!(disk_a, disk_b);
    disk_a.write_flush(0x51);
    disk_b.write_flush(0x92);
    owner_a.crash();
    owner_b.crash();
    let retained = disks();
    assert_eq!(retained.len(), 2);

    let good = fs::read(a.record()).unwrap();
    let mut wrong = good.clone();
    wrong[56..64].copy_from_slice(&disk_b.seq.to_le_bytes());
    fs::write(a.record(), &wrong).unwrap();
    let failed = a.attach().output().unwrap();
    assert!(!failed.status.success());
    let error = String::from_utf8_lossy(&failed.stderr);
    assert!(error.contains("recorded disk incarnation"), "{error}");
    assert_eq!(fs::read(a.record()).unwrap(), wrong);
    assert_eq!(disks(), retained);
    fs::write(a.record(), good).unwrap();
    assert_eq!(Disk::read(&disk_b.name), disk_b);

    let mut a2 = Owner::attach(&a, scratch.path().join("a-second.log"));
    assert_eq!(a2.serving(), disk_a);
    disk_a.assert_data(0x51);
    a2.crash();
    assert_eq!(disks(), retained);
    let mut a3 = Owner::attach(&a, scratch.path().join("a-third.log"));
    assert_eq!(a3.serving(), disk_a);
    disk_a.assert_data(0x51);
    let mut b2 = Owner::attach(&b, scratch.path().join("b-second.log"));
    assert_eq!(b2.serving(), disk_b);
    disk_b.assert_data(0x92);
    a3.close();
    b2.close();
    wait(|| disks().is_empty().then_some(()));
    assert!(!a.record().exists());
    assert!(!b.record().exists());
    a.assert_exported();
    b.assert_exported();
}

#[test]
#[ignore = "requires an isolated root Linux QA guest with ublk and a disposable loop member"]
fn full_pool_preserves_last_flushed_ublk_overwrite_after_owner_loss() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(
        disks().is_empty(),
        "run on a clean isolated guest, not a live system"
    );
    let scratch = tempfile::tempdir().unwrap();
    let member = Member::with_capacity(scratch.path(), 1, 8 * 1024 * 1024);
    let mut owner = Owner::attach(&member, scratch.path().join("before-full.log"));
    let disk = owner.serving();
    let fd = disk.open();
    let guard = Page([0x95; 4096]);
    assert_eq!(
        fd.write_at(&guard.0, 4 * 1024 * 1024).unwrap(),
        guard.0.len()
    );
    fd.sync_all().unwrap();

    let mut last_flushed = None;
    let mut first_refusal = None;
    for ordinal in 1_u64..=1024 {
        // Every lap has a distinct page, while the logical working set stays fixed.
        let mut next = Page([0; 4096]);
        let mut state = ordinal;
        for word in next.0.chunks_exact_mut(8) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            word.copy_from_slice(&state.to_le_bytes());
        }
        match fd.write_at(&next.0, 0) {
            Ok(bytes) => assert_eq!(bytes, next.0.len()),
            Err(error) => {
                first_refusal = Some((ordinal, "write", error));
                break;
            }
        }
        match fd.sync_all() {
            Ok(()) => last_flushed = Some(next),
            Err(error) => {
                first_refusal = Some((ordinal, "flush", error));
                break;
            }
        }
    }
    let (ordinal, stage, error) =
        first_refusal.expect("workload did not reach raw-member exhaustion");
    eprintln!("failed at overwrite {ordinal} during {stage}: {error}");
    let expected = last_flushed.expect("no acknowledged overwrites before exhaustion");
    drop(fd);
    owner.crash();
    let mut reopened = Owner::attach(&member, scratch.path().join("after-full.log"));
    assert_eq!(reopened.serving(), disk);
    let fd = disk.open();
    for (offset, expected) in [(0, expected), (4 * 1024 * 1024, guard)] {
        let mut observed = Page([0; 4096]);
        assert_eq!(
            fd.read_at(&mut observed.0, offset).unwrap(),
            observed.0.len()
        );
        assert!(observed.0 == expected.0, "wrong bytes at {offset}");
    }
    drop(fd);
    reopened.close();
    wait(|| disks().is_empty().then_some(()));
    member.assert_exported();
    assert_eq!(
        stage, "write",
        "capacity must be refused before an accepted write"
    );
    assert_eq!(
        error.raw_os_error(),
        Some(libc::ENOSPC),
        "{stage} after {ordinal} writes"
    );
}
