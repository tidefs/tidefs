// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(target_os = "linux")]
use std::{
    fs,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tidefs_block_volume_adapter_core::{
    BlockRangeRecord, BlockVolumeFileImage as Image, BlockVolumeGeometryRecord, BlockVolumeId,
};
use tidefs_block_volume_adapter_daemon::storage_backend::BlockVolumeStorageBackend as Backend;
fn geometry() -> BlockVolumeGeometryRecord {
    BlockVolumeGeometryRecord::new(BlockVolumeId::new(1), 4096, 8, 1)
}
#[test]
fn image_mode_preserves_bytes_and_never_issues_read_only_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk");
    let bytes = vec![0x92; 32768];
    fs::write(&path, &bytes).unwrap();
    let g = geometry();
    let mut image = Image::reopen_read_only(&path, g).unwrap();
    assert!(
        Backend::is_read_only(&image),
        "backend advertises writable after read-only open"
    );
    let r = BlockRangeRecord::new(0, 1);
    assert_eq!(image.read_blocks(r).unwrap().1.unwrap(), &bytes[..4096]);
    assert!(!image.supports_discard());
    assert!(Backend::direct_backing_fd(&image).is_none());
    for result in [
        image.flush().map(drop),
        image.write_blocks(0, &[0x76; 4096]).map(drop),
        image.write_blocks_fua(0, &[0x76; 4096]).map(drop),
        image.discard_blocks(r).map(drop),
        image.write_zeroes(r).map(drop),
        image.trim_range(0, 4096),
        image.resize_to(BlockVolumeGeometryRecord {
            block_count: 2,
            ..g
        }),
    ] {
        assert!(
            matches!(result,Err(tidefs_block_volume_adapter_core::BlockVolumeFileImageError::Io(e)) if e.raw_os_error()==Some(libc::EROFS))
        );
    }
    assert!(
        image.dirty_epochs.is_empty()
            && image.discard_intents.is_empty()
            && image.flush_barriers.is_empty()
    );
    assert_eq!(image.geometry, g);
    assert_eq!(fs::read(path).unwrap(), bytes);
}
#[test]
fn image_mode_clean_flush_refuses_before_creating_a_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk");
    let g = geometry();
    let mut writer = Image::create_zeroed(&path, g).unwrap();
    writer.write_blocks_fua(0, &[0x59; 4096]).unwrap();
    drop(writer);
    let mut reader = Image::reopen_read_only(&path, g).unwrap();
    let errno = reader.flush().err().and_then(|e| match e {
        tidefs_block_volume_adapter_core::BlockVolumeFileImageError::Io(e) => e.raw_os_error(),
        _ => None,
    });
    assert_eq!(errno, Some(libc::EROFS));
    assert!(reader.flush_barriers.is_empty());
    assert_eq!(
        reader
            .read_blocks(BlockRangeRecord::new(0, 1))
            .unwrap()
            .1
            .unwrap(),
        [0x59; 4096]
    );
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = Command::new("kill")
                .args(["-TERM", &self.0.id().to_string()])
                .status();
            let until = Instant::now() + Duration::from_secs(5);
            while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < until {
                thread::sleep(Duration::from_millis(20));
            }
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
fn disks() -> Vec<PathBuf> {
    fs::read_dir("/sys/class/block")
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name().to_str().is_some_and(|s| {
                s.strip_prefix("ublkb")
                    .is_some_and(|t| t.parse::<u32>().is_ok())
            })
        })
        .map(|e| e.path())
        .collect()
}
struct LiveDisk {
    disk: fs::File,
    sys: PathBuf,
    node: PathBuf,
    server: Server,
    log: PathBuf,
}
impl LiveDisk {
    fn image(path: &Path, log: &Path, blocks: usize) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"));
        cmd.arg("ublk-serve")
            .arg("--backing-file")
            .arg(path)
            .args([
                "--block-count",
                &blocks.to_string(),
                "--block-size",
                "4096",
                "--nr-hw-queues",
                "1",
                "--drain-deadline",
                "3",
            ])
            .stdout(Stdio::null());
        Self::spawn(&mut cmd, log)
    }

    // The test VM has no other allocators; record existing nodes before spawning.
    fn spawn(cmd: &mut Command, log: &Path) -> Self {
        let before = disks();
        let mut server = Server(cmd.stderr(fs::File::create(log).unwrap()).spawn().unwrap());
        let until = Instant::now() + Duration::from_secs(8);
        let (sys, node, disk) = loop {
            if let Some(d) = disks().into_iter().find(|d| !before.contains(d)) {
                let node = Path::new("/dev").join(d.file_name().unwrap());
                if let Ok(disk) = fs::File::open(&node) {
                    break (d, node, disk);
                }
            }
            assert!(
                server.0.try_wait().unwrap().is_none() && Instant::now() < until,
                "device never started: {}",
                fs::read_to_string(log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        };
        Self {
            disk,
            sys,
            node,
            server,
            log: log.to_owned(),
        }
    }
    fn stop(mut self, signal: &str) {
        drop(self.disk);
        assert!(Command::new("kill")
            .args([signal, &self.server.0.id().to_string()])
            .status()
            .unwrap()
            .success());
        let until = Instant::now() + Duration::from_secs(8);
        while self.server.0.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < until,
                "shutdown did not finish: {}",
                fs::read_to_string(&self.log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            self.server.0.wait().unwrap().success(),
            "{}",
            fs::read_to_string(&self.log).unwrap()
        );
    }
    fn identity_and_size(&self) -> (String, u64) {
        let seq = fs::read_to_string(self.sys.join("diskseq")).unwrap();
        let size = fs::read_to_string(self.sys.join("size"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        (seq, size)
    }
    fn signal(&self, sig: &str) {
        assert!(Command::new("kill")
            .args([sig, &self.server.0.id().to_string()])
            .status()
            .unwrap()
            .success());
    }
    fn wait_refusal(&mut self, n: usize) {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let log = fs::read_to_string(&self.log).unwrap();
            if log.matches("SIGHUP: live resize not supported").count() >= n {
                break;
            }
            assert!(
                self.server.0.try_wait().unwrap().is_none() && Instant::now() < until,
                "hangup not refused: {log}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn image_mode_live_disk_matches_open_mode() {
    check_live_image_modes("disk", Some(1));
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn serve_option_flag_shaped_image_names_do_not_select_the_dispatcher() {
    for basename in ["--io-uring", "--block-count"] {
        check_live_image_modes(basename, Some(1));
    }
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn queue_shape_default_matches_live_hardware_queues() {
    check_live_image_modes("disk", None);
}

fn check_live_image_modes(basename: &str, requested_queues: Option<usize>) {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(basename);
    let log = tmp.path().join("service.log");
    let bytes = vec![0x34; 32768];
    fs::write(&path, &bytes).unwrap();
    for readonly in [true, false] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"));
        cmd.current_dir(tmp.path())
            .arg("ublk-serve")
            .arg("--backing-file")
            .arg(basename)
            .args([
                "--block-count",
                "8",
                "--block-size",
                "4096",
                "--drain-deadline",
                "3",
            ]);
        if let Some(n) = requested_queues {
            cmd.arg("--nr-hw-queues").arg(n.to_string());
        }
        if readonly {
            cmd.arg("--read-only");
        }
        cmd.stdout(fs::File::create(tmp.path().join("report")).unwrap());
        let live = LiveDisk::spawn(&mut cmd, &log);
        let (sys, node, disk) = (&live.sys, &live.node, &live.disk);
        assert_eq!(
            fs::read_to_string(sys.join("ro")).unwrap().trim(),
            if readonly { "1" } else { "0" },
            "Linux disk mode differs from the backing open mode"
        );

        let available = thread::available_parallelism().unwrap().get();
        let expected = requested_queues.unwrap_or_else(|| available.min(4));
        let queues = fs::read_dir(sys.join("mq"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .len();
        assert_eq!(
            queues, expected,
            "wrong number of live Linux hardware queues"
        );
        if requested_queues.is_none() {
            eprintln!("automatic queues: available={available} kernel={queues}");
        }

        if readonly {
            for field in ["queue/discard_max_bytes", "queue/write_zeroes_max_bytes"] {
                assert_eq!(
                    fs::read_to_string(sys.join(field)).unwrap().trim(),
                    "0",
                    "read-only queue advertises {field}"
                );
            }
        }
        let mut got = [0; 4096];
        disk.read_exact_at(&mut got, 0).unwrap();
        assert_eq!(&got[..], &bytes[..4096]);
        let marker = [0x88; 4096];
        let write_probe = fs::OpenOptions::new()
            .write(true)
            .open(node)
            .and_then(|f| f.write_all_at(&marker, 0).and_then(|()| f.sync_all()));
        if readonly {
            assert!(write_probe.is_err(), "readonly disk accepted writes");
        } else {
            write_probe.unwrap();
        }
        live.stop("-TERM");
        if !readonly {
            let report = fs::read_to_string(tmp.path().join("report")).unwrap();
            assert!(
                report
                    .lines()
                    .any(|line| line == "control.io_uring_queue_processed=false"),
                "image name {basename} selected the wrong dispatcher: {report}"
            );
        }
        let mut expected = bytes.clone();
        if !readonly {
            expected[..4096].copy_from_slice(&marker);
        }
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert!(disks().is_empty());
    }
}

#[test]
fn image_lease_aliases_and_descriptor_duplicates_hold_until_last_close() {
    use std::{io::ErrorKind, os::fd::AsFd};
    use tidefs_block_volume_adapter_core::BlockVolumeFileImageError;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("data");
    let alias = tmp.path().join("alias");
    let busy = |r: Result<Image, BlockVolumeFileImageError>| {
        assert!(
            matches!(r,Err(BlockVolumeFileImageError::Io(e)) if e.kind()==ErrorKind::WouldBlock),
            "conflicting open did not return WouldBlock"
        )
    };
    let g = geometry();
    let mut created = Image::create_zeroed(&path, g).unwrap();
    fs::hard_link(&path, &alias).unwrap();
    created.write_blocks_fua(0, &[0x5d; 4096]).unwrap();
    busy(Image::reopen_existing(&alias, g));
    busy(Image::reopen_read_only(&alias, g));
    let duplicate = created.as_fd().try_clone_to_owned().unwrap();
    drop(created);
    busy(Image::reopen_read_only(&path, g));
    drop(duplicate);
    let left = Image::reopen_read_only(&alias, g).unwrap();
    let right = Image::reopen_read_only(&path, g).unwrap();
    busy(Image::reopen_existing(&path, g));
    drop(left);
    busy(Image::reopen_existing(&alias, g));
    assert_eq!(
        right
            .read_blocks(BlockRangeRecord::new(0, 1))
            .unwrap()
            .1
            .unwrap(),
        [0x5d; 4096]
    );
    drop(right);
    let writer = Image::reopen_existing(&alias, g).unwrap();
    busy(Image::reopen_existing(&path, g));
    drop(writer);
}

#[test]
fn image_lease_cli_refuses_before_kernel_setup() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("data");
    let alias = tmp.path().join("alias");
    let log = tmp.path().join("daemon.log");
    let owner = Image::create_zeroed(&path, geometry()).unwrap();
    fs::hard_link(&path, &alias).unwrap();
    for reader in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"));
        cmd.args([
            "ublk-serve",
            "--block-size",
            "4096",
            "--block-count",
            "8",
            "--backing-file",
        ])
        .arg(&alias);
        if reader {
            cmd.arg("--read-only");
        }
        let mut child = Server(
            cmd.stdout(Stdio::null())
                .stderr(fs::File::create(&log).unwrap())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        let status = loop {
            if let Some(s) = child.0.try_wait().unwrap() {
                break s;
            }
            assert!(
                Instant::now() < deadline,
                "contending export did not terminate"
            );
            thread::sleep(Duration::from_millis(10));
        };
        let message = fs::read_to_string(&log).unwrap();
        assert!(
            !status.success()
                && message.contains("image is busy")
                && !message.contains("starting live block device"),
            "{message}"
        );
    }
    drop(owner);
    assert_eq!(fs::read(&path).unwrap(), vec![0; 32768]);
}

#[test]
fn image_lease_holder_death_releases_the_inode() {
    const CHILD: &str = "TIDEFS_TEST_IMAGE_HOLDER_DIR";
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        let _owner = Image::reopen_existing(dir.join("data"), geometry()).unwrap();
        fs::write(dir.join("ready"), []).unwrap();
        loop {
            thread::park();
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("data");
    let bytes = vec![0x71; 32768];
    fs::write(&path, &bytes).unwrap();
    let mut child = Server(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "image_lease_holder_death_releases_the_inode"])
            .env(CHILD, tmp.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + Duration::from_secs(5);
    while !tmp.path().join("ready").exists() {
        assert!(
            child.0.try_wait().unwrap().is_none() && Instant::now() < until,
            "holder did not acquire the file"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        matches!(Image::reopen_existing(&path,geometry()),Err(tidefs_block_volume_adapter_core::BlockVolumeFileImageError::Io(e)) if e.kind()==std::io::ErrorKind::WouldBlock)
    );
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    let wrong = BlockVolumeGeometryRecord {
        block_count: 2,
        ..geometry()
    };
    assert!(matches!(
        Image::reopen_existing(&path, wrong),
        Err(
            tidefs_block_volume_adapter_core::BlockVolumeFileImageError::BackingLengthMismatch { .. }
        )
    ));
    let image = Image::reopen_existing(&path, geometry()).unwrap();
    assert_eq!(
        image
            .read_blocks(BlockRangeRecord::new(0, 8))
            .unwrap()
            .1
            .unwrap(),
        bytes
    );
}
fn expect_refusal(cmd: &mut Command, log: &Path) -> String {
    let mut server = Server(
        cmd.stdout(Stdio::null())
            .stderr(fs::File::create(log).unwrap())
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        assert!(
            Instant::now() < until,
            "expected refusal, daemon still running"
        );
        thread::sleep(Duration::from_millis(10));
    }
    fs::read_to_string(log).unwrap()
}

#[test]
fn serve_preflight_refuses_invalid_parameters_without_publishing() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("disk");
    let log = tmp.path().join("log");
    let blocks = usize::MAX.to_string();
    let huge_gran = (u32::MAX as u64 / 4096 + 1).to_string();
    for (size, count, gran, reason) in [
        ("1536", "2", "1", "non_power_of_two_block_size"),
        ("2097152", "1", "1", "max_inflight_bytes_below_block_size"),
        ("512", &blocks, "1", "capacity_overflow"),
        ("4096", "2", &huge_gran, "discard_granularity_overflow"),
    ] {
        let err = expect_refusal(
            Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
                .arg("ublk-serve")
                .arg("--backing-file")
                .arg(&target)
                .args([
                    "--create",
                    "--block-size",
                    size,
                    "--block-count",
                    count,
                    "--discard-granularity",
                    gran,
                ]),
            &log,
        );
        assert!(
            !target.exists(),
            "published an invalid image for size={size}, count={count}, discard={gran}"
        );
        assert!(err.contains(reason), "{err}");
        assert!(!err.contains("starting live block device"), "{err}");
    }
}

#[test]
fn serve_preflight_reports_geometry_before_a_conflicting_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disk");
    let log = tmp.path().join("log");
    let mut writer = Image::create_zeroed(&path, geometry()).unwrap();
    let bytes = [0x91; 4096];
    writer.write_blocks_fua(0, &bytes).unwrap();
    for reader in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"));
        cmd.args(["ublk-serve", "--backing-file"]).arg(&path).args([
            "--block-size",
            "1536",
            "--block-count",
            "2",
        ]);
        if reader {
            cmd.arg("--read-only");
        }
        let message = expect_refusal(&mut cmd, &log);
        assert!(
            message.contains("non_power_of_two_block_size")
                && !message.contains("image is busy")
                && !message.contains("starting live block device"),
            "{message}"
        );
    }
    assert_eq!(
        writer
            .read_blocks(BlockRangeRecord::new(0, 1))
            .unwrap()
            .1
            .unwrap(),
        bytes
    );
}

#[test]
#[ignore = "requires isolated Linux guest with the test ramdisk"]
fn serve_preflight_refuses_invalid_raw_parameters_before_open() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("log");
    let before = disks();
    let message = expect_refusal(
        Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon")).args([
            "ublk-serve",
            "--backing-block-device",
            "/dev/ram0",
            "--read-only",
            "--block-size",
            "1536",
            "--block-count",
            "2",
        ]),
        &log,
    );
    assert!(
        message.contains("non_power_of_two_block_size")
            && !message.contains("opening block-device backing")
            && !message.contains("starting live block device"),
        "{message}"
    );
    assert_eq!(disks(), before);
}

#[test]
fn serve_option_duplicate_backing_and_geometry_have_no_side_effects() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let existing = dir.join("original");
    let fresh = dir.join("new");
    let receipt = dir.join("receipt");
    fs::write(&existing, b"must survive").unwrap();
    for (flag, args) in [
        (
            "--backing-file",
            vec!["--backing-file", "original", "--backing-file", "new"],
        ),
        (
            "--backing-file",
            vec!["--backing-file", "new", "--backing-file", "original"],
        ),
        (
            "--block-count",
            vec![
                "--backing-file",
                "new",
                "--block-count",
                "4",
                "--block-count",
                "8",
            ],
        ),
    ] {
        let err = expect_refusal(
            Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
                .current_dir(dir)
                .args(["ublk-serve", "--create"])
                .args(args)
                .env("TIDEFS_UBLK_STARTED_EXPORT_ARTIFACT", &receipt),
            &dir.join("refusal.log"),
        );
        assert!(err.contains(&format!("duplicate {flag}")), "{err}");
        assert_eq!(fs::read(&existing).unwrap(), b"must survive");
        assert!(!fresh.exists() && !receipt.exists());
    }
}

#[test]
fn queue_shape_invalid_queue_counts_never_create_the_backing() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("disk");
    for (args, message) in [
        (&["--nr-hw-queues", "0"][..], "must be in"),
        (&["--nr-hw-queues", "4097"][..], "must be in"),
        (
            &["--nr-hw-queues", "1", "--nr-hw-queues", "2"][..],
            "duplicate",
        ),
        (&["--nr-hw-queues"][..], "requires a value"),
    ] {
        let err = expect_refusal(
            Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
                .args([
                    "ublk-serve",
                    "--create",
                    "--block-count",
                    "8",
                    "--backing-file",
                ])
                .arg(&target)
                .args(args),
            &dir.path().join("service.log"),
        );
        assert!(!target.exists());
        assert!(err.contains(message));
    }
}

#[test]
#[ignore = "requires an isolated ublk guest with every possible CPU online"]
fn queue_shape_mismatched_queue_grant_refuses_before_setup_and_cleans_up() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    // This fixture deliberately runs in a VM where every possible CPU is online.
    let possible = fs::read_to_string("/sys/devices/system/cpu/possible").unwrap();
    let cpus = possible
        .trim()
        .split_once('-')
        .map_or(1, |(_, n)| n.parse::<usize>().unwrap() + 1);
    assert_eq!(
        possible,
        fs::read_to_string("/sys/devices/system/cpu/online").unwrap()
    );
    assert!(cpus < 4096);
    let want = cpus + 1;
    let tmp = tempfile::tempdir().unwrap();
    let disk = tmp.path().join("disk");
    let receipt = tmp.path().join("receipt");
    let bytes = vec![0xb2; 32768];
    fs::write(&disk, &bytes).unwrap();
    let err = expect_refusal(
        Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
            .args([
                "ublk-serve",
                "--read-only",
                "--block-count",
                "8",
                "--block-size",
                "4096",
                "--backing-file",
            ])
            .arg(&disk)
            .arg("--nr-hw-queues")
            .arg(want.to_string())
            .env("TIDEFS_UBLK_STARTED_EXPORT_ARTIFACT", &receipt),
        &tmp.path().join("service.log"),
    );
    assert!(
        err.contains(&format!(
            "requested {want} queues of depth 64, kernel granted {cpus} queues of depth 64"
        )),
        "{err}"
    );
    let artifact = fs::read_to_string(receipt).unwrap();
    for field in [
        "\"refusal_class\": \"queue_shape_mismatch\"",
        "\"data_queue\": {\n    \"open_attempted\": false",
        "\"del_dev_succeeded\": true",
    ] {
        assert!(artifact.contains(field), "missing {field}: {artifact}");
    }
    assert!(disks().is_empty());
    assert_eq!(fs::read(disk).unwrap(), bytes);
}

#[test]
#[ignore = "requires isolated Linux ublk and the canonical tidefsctl binary"]
fn hangup_keeps_both_live_disks_and_their_capacities() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    use tidefs_canonical_frame::DatasetId;
    use tidefs_local_member::{LocalPool, MemberIdentity, LABEL_AREA_BYTES};
    let image = tmp.path().join("image");
    let member = tmp.path().join("member");
    let image_bytes = vec![0x51; 32768];
    let peer_bytes = vec![0x97; 65536];
    fs::write(&image, &image_bytes).unwrap();
    let id = MemberIdentity {
        pool: [7; 16],
        member: [8; 16],
    };
    let volume = DatasetId([4; 16]);
    let mut pool = LocalPool::create_new(&member, id, 2 * LABEL_AREA_BYTES + 128 * 4096).unwrap();
    pool.create_volume(volume, 65536).unwrap();
    let floor = pool.write_volume(volume, 0, &peer_bytes).unwrap();
    drop(pool);
    let mut image_disk = LiveDisk::image(&image, &tmp.path().join("image.log"), 8);
    let mut cmd = Command::new(
        std::env::var_os("TIDEFS_TEST_TIDEFSCTL").unwrap_or_else(|| "tidefsctl".into()),
    );
    cmd.args([
        "block",
        "attach",
        &format!("{}/{}", "07".repeat(16), "04".repeat(16)),
        "--canonical-member",
        &"08".repeat(16),
        "--minimum-generation",
        &floor.generation.get().to_string(),
        "--queue-depth",
        "8",
        "--drain-deadline-secs",
        "3",
        "--devices",
    ])
    .arg(&member)
    .stdout(Stdio::null());
    let peer = LiveDisk::spawn(&mut cmd, &tmp.path().join("attach.log"));
    let image_id = image_disk.identity_and_size();
    let peer_id = peer.identity_and_size();
    assert_ne!(image_id.0, peer_id.0);
    assert_eq!((image_id.1, peer_id.1), (64, 128));
    for n in 1..=2 {
        if n == 2 {
            image_disk.signal("-USR1");
        }
        image_disk.signal("-HUP");
        image_disk.wait_refusal(n);
        assert_eq!(image_disk.identity_and_size(), image_id);
        assert_eq!(peer.identity_and_size(), peer_id);
        for (disk, expected) in [(&image_disk.disk, &image_bytes), (&peer.disk, &peer_bytes)] {
            let mut got = vec![0; expected.len()];
            disk.read_exact_at(&mut got, 0).unwrap();
            assert_eq!(&got, expected);
        }
        assert_eq!(fs::read(&image).unwrap(), image_bytes);
    }
    image_disk.stop("-INT");
    assert_eq!(peer.identity_and_size(), peer_id);
    peer.stop("-TERM");
    assert!(disks().is_empty());
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn fresh_images_use_independent_kernel_slots() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let paths = [tmp.path().join("disk-a"), tmp.path().join("disk-b")];
    let mut bytes = [vec![0x31; 32768], vec![0x72; 65536]];
    for (p, b) in paths.iter().zip(&bytes) {
        fs::write(p, b).unwrap();
    }
    let first = LiveDisk::image(&paths[0], &tmp.path().join("a.log"), 8);
    let second = LiveDisk::image(&paths[1], &tmp.path().join("b.log"), 16);
    for d in [&first, &second] {
        let expected = format!("tidefs ublk carrier: serving {}", d.node.display());
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let log = fs::read_to_string(&d.log).unwrap();
            if log.lines().any(|l| l == expected) {
                break;
            }
            assert!(Instant::now() < until, "missing {expected}: {log}");
            thread::sleep(Duration::from_millis(10));
        }
    }
    assert_ne!(first.node, second.node);
    let a = first.identity_and_size();
    let b = second.identity_and_size();
    assert_ne!(a.0, b.0);
    assert_eq!((a.1, b.1), (64, 128));
    let write = |d: &LiveDisk, off: u64, value: u8| {
        let f = fs::OpenOptions::new().write(true).open(&d.node).unwrap();
        f.write_all_at(&[value; 4096], off).unwrap();
        f.sync_all().unwrap();
    };
    write(&first, 0, 0x53);
    bytes[0][..4096].fill(0x53);
    write(&second, 4096, 0xa9);
    bytes[1][4096..8192].fill(0xa9);
    for (n, d) in [&first, &second].into_iter().enumerate() {
        let mut got = vec![0; bytes[n].len()];
        d.disk.read_exact_at(&mut got, 0).unwrap();
        assert_eq!(got, bytes[n]);
    }
    first.stop("-TERM");
    assert_eq!(second.identity_and_size(), b);
    write(&second, 61440, 0xbc);
    bytes[1][61440..].fill(0xbc);
    second.stop("-TERM");
    for (p, b) in paths.iter().zip(&bytes) {
        assert_eq!(&fs::read(p).unwrap(), b);
    }
    assert!(disks().is_empty());
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn appearance_reports_its_own_disk_while_a_peer_is_live() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let image = tmp.path().join("peer");
    let bytes = vec![0x49; 32768];
    fs::write(&image, &bytes).unwrap();
    let peer = LiveDisk::image(&image, &tmp.path().join("peer.log"), 8);
    let id = peer.identity_and_size();
    let out = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
        .arg("ublk-dev-appearance")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let field = |key| {
        text.lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
    };
    assert_ne!(
        Path::new(field("block_device.path=")),
        peer.node,
        "appearance reported the existing peer"
    );
    assert_eq!(field("block_device.present="), "true");
    assert_eq!(field("block_device.size_bytes="), "4194304");
    assert_eq!(field("block_device.logical_block_size="), "4096");
    assert_eq!(field("block_device.read_only="), "true");
    let seq = field("block_device.diskseq=").parse::<u64>().unwrap();
    assert!(seq > 0 && seq != id.0.trim().parse::<u64>().unwrap());
    assert_eq!(field("image_backed.block_zero_readable="), "true");
    assert!(field("image_backed.bytes_read=").parse::<u64>().unwrap() >= 4096);
    assert_eq!(field("image_backed.bytes_written="), "0");
    assert_eq!(disks(), vec![peer.sys.clone()]);
    assert_eq!(peer.identity_and_size(), id);
    let mut got = vec![0; bytes.len()];
    peer.disk.read_exact_at(&mut got, 0).unwrap();
    assert_eq!(got, bytes);
    peer.stop("-TERM");
    assert_eq!(fs::read(image).unwrap(), bytes);
    assert!(disks().is_empty());
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn inventory_capacity_matches_the_open_disk_instead_of_the_logical_block_unit() {
    use std::io::{Seek, SeekFrom};
    use tidefs_block_volume_adapter_ublk_control_runtime::{
        boundary::validate_io_request, query_device_capacity,
    };
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disk");
    fs::write(&path, vec![0x71; 1024 * 1024]).unwrap();
    let live = LiveDisk::image(&path, &tmp.path().join("disk.log"), 256);
    let id = live
        .node
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("ublkb")
        .unwrap()
        .parse()
        .unwrap();
    let cap = query_device_capacity(id).unwrap();
    let bytes = (&live.disk).seek(SeekFrom::End(0)).unwrap();
    assert_eq!(
        (bytes, cap.sector_count, cap.sector_size),
        (1048576, 2048, 4096)
    );
    assert_eq!(
        cap.total_bytes(),
        u128::from(bytes),
        "inventory capacity differs from open disk length"
    );
    assert_eq!(cap.total_mib(), 1);
    let out = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
        .arg("ublk-enumerate-devices")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success() && text.lines().any(|line| line.trim() == format!("ublkb{id}: 2048 sectors x 512B = 1048576 bytes (1 MiB); logical block 4096B")), "{text}");
    assert!(validate_io_request(2040, 8, &cap).is_ok());
    for (start, count) in [(2041, 8), (2040, 7), (2048, 8)] {
        assert!(validate_io_request(start, count, &cap).is_err());
    }
    live.stop("-TERM");
    assert!(disks().is_empty());
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn inventory_scan_does_not_count_a_dev_alias_twice() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let open = |name, blocks: usize| {
        let p = tmp.path().join(name);
        fs::write(&p, vec![0; blocks * 4096]).unwrap();
        LiveDisk::image(&p, &p.with_extension("log"), blocks)
    };
    let a = open("first", 8);
    let b = open("second", 16);
    let name = a.node.file_name().unwrap().to_str().unwrap();
    let alias = a
        .node
        .with_file_name(format!("ublkb0{}", name.strip_prefix("ublkb").unwrap()));
    std::os::unix::fs::symlink(&a.node, &alias).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
        .arg("ublk-enumerate-devices")
        .output();
    fs::remove_file(alias).unwrap();
    let out = result.unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{text}");
    let rows: Vec<_> = text
        .lines()
        .filter(|s| s.trim_start().starts_with("ublkb"))
        .collect();
    assert_eq!(rows.len(), 2, "alias inflated the inventory: {text}");
    for (device, bytes) in [(&a, 32768), (&b, 65536)] {
        assert_eq!(
            rows.iter()
                .filter(|r| r.trim_start().starts_with(&format!(
                    "{}:",
                    device.node.file_name().unwrap().to_str().unwrap()
                )) && r.contains(&format!("= {bytes} bytes")))
                .count(),
            1
        );
    }
    a.stop("-TERM");
    b.stop("-TERM");
    assert!(disks().is_empty());
}

#[test]
#[ignore = "requires isolated Linux ublk and private devtmpfs"]
fn inventory_scan_does_not_publish_partial_results_for_a_stable_disk() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disk");
    fs::write(&path, vec![0; 32768]).unwrap();
    let disk = LiveDisk::image(&path, &tmp.path().join("disk.log"), 8);
    let stable = disk.identity_and_size();
    let held = disk
        .node
        .with_file_name(format!("inventory-test-{}", std::process::id()));
    assert!(!held.exists());
    fs::rename(&disk.node, &held).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
        .arg("ublk-enumerate-devices")
        .output();
    fs::rename(&held, &disk.node).unwrap();
    assert_eq!(disk.identity_and_size(), stable);
    let out = result.unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(
        !out.status.success(),
        "reported a complete inventory without a stable disk: {text}"
    );
    assert!(
        text.contains("enumerate ublk devices") && !text.contains("device(s) found"),
        "{text}"
    );
    disk.stop("-TERM");
    assert!(disks().is_empty());
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn resize_probe_witnesses_its_disk_and_leaves_the_peer_unchanged() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("peer");
    let bytes = vec![0x4a; 32768];
    fs::write(&path, &bytes).unwrap();
    let peer = LiveDisk::image(&path, &tmp.path().join("peer.log"), 8);
    let before = peer.identity_and_size();
    let out = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
        .arg("resize-smoke")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.lines()
            .any(|l| l == "update_size.growth_verified=true"),
        "no verified grow of a separate live disk: {text}"
    );
    let field = |key| text.lines().find_map(|s| s.strip_prefix(key)).unwrap();
    let old = field("update_size.original_dev_sectors=")
        .parse::<u64>()
        .unwrap();
    let target = field("update_size.resized_dev_sectors=")
        .parse::<u64>()
        .unwrap();
    assert!(old > 0 && target > old);
    assert_eq!(
        field("update_size.observed_before_sectors=")
            .parse::<u64>()
            .unwrap(),
        old
    );
    assert_eq!(
        field("update_size.observed_after_sectors=")
            .parse::<u64>()
            .unwrap(),
        target
    );
    assert_eq!(field("update_size.tail_verified="), "true");
    assert_eq!(field("ublk_device_pair_deleted="), "true");
    assert_ne!(
        peer.node.file_name().unwrap().to_str().unwrap(),
        format!("ublkb{}", field("update_size.outcome_dev_id="))
    );
    assert_eq!(disks(), vec![peer.sys.clone()]);
    assert_eq!(peer.identity_and_size(), before);
    let mut read = vec![0; 32768];
    peer.disk.read_exact_at(&mut read, 0).unwrap();
    assert_eq!(read, bytes);
    peer.stop("-TERM");
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(disks().is_empty());
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn fixed_command_tail_refuses_a_live_disk_selector_before_any_report() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("peer");
    let bytes = vec![0xb2; 32768];
    fs::write(&path, &bytes).unwrap();
    let peer = LiveDisk::image(&path, &tmp.path().join("peer.log"), 8);
    let before = peer.identity_and_size();
    for name in [
        "resize-smoke",
        "ublk-dev-appearance",
        "ublk-device-enumerate",
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
            .arg(name)
            .arg(&peer.node)
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{name} reported success for an ignored peer selector: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty());
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            err.ends_with(&format!(
                "`{name}` takes no arguments; unexpected {:?}\n",
                peer.node
            )),
            "{err}"
        );
        assert_eq!(disks(), vec![peer.sys.clone()]);
        assert_eq!(peer.identity_and_size(), before);
    }
    let mut read = vec![0; bytes.len()];
    peer.disk.read_exact_at(&mut read, 0).unwrap();
    assert_eq!(read, bytes);
    peer.stop("-TERM");
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn fixed_command_tail_is_checked_for_every_name_and_alias() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let bin = env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon");
    for name in [
        "summary",
        "help",
        "--help",
        "-h",
        "preflight-host",
        "ublk-abi-plan",
        "ublk-control-open",
        "ublk-control-open-preflight",
        "ublk-control-readonly-probe",
        "ublk-control-get-features",
        "ublk-control-add-dev",
        "ublk-add-dev-boundary",
        "ublk-control-add-del-dev",
        "ublk-del-dev-cleanup-boundary",
        "ublk-control-set-params",
        "ublk-set-params-boundary",
        "ublk-control-start-dev",
        "ublk-start-dev-boundary",
        "ublk-acceptance-harness",
        "ublk-acceptance",
        "ublk-ext4-smoke",
        "ublk-fio-verify",
        "ublk-data-queue-fetch-req",
        "ublk-fetch-req-readiness-boundary",
        "ublk-data-queue-open",
        "ublk-data-open-boundary",
        "ublk-data-queue-fetch-req-submit",
        "ublk-fetch-req-submit-boundary",
        "ublk-data-queue-commit-and-fetch",
        "ublk-commit-fetch-boundary",
        "ublk-data-commit-fetch",
        "ublk-device-appearance-validation",
        "ublk-dev-appearance",
        "ublk-block-device-check",
        "ublk-enumerate-devices",
        "ublk-device-enumerate",
        "backing-file-smoke",
        "resize-fence-file-smoke",
        "resize-smoke",
    ] {
        for extra in [
            OsStr::new(""),
            OsStr::new("--help"),
            OsStr::from_bytes(b"\xff"),
        ] {
            let out = Command::new(bin).arg(name).arg(extra).output().unwrap();
            assert_eq!(
                out.status.code(),
                Some(1),
                "{name} accepted extra word {extra:?}"
            );
            assert!(out.stdout.is_empty(), "unexpected report for {name}");
            let err = String::from_utf8(out.stderr).unwrap();
            assert!(
                err.ends_with(&format!(
                    "`{name}` takes no arguments; unexpected {extra:?}\n"
                )),
                "{err}"
            );
        }
    }
    let default = Command::new(bin).output().unwrap();
    let explicit = Command::new(bin).arg("summary").output().unwrap();
    assert!(default.status.success() && explicit.status.success());
    assert!(!default.stdout.is_empty());
    assert_eq!(default.stdout, explicit.stdout);
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn diagnostic_arguments_are_consumed_or_refused_before_start() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    let tmp = tempfile::tempdir().unwrap();
    let receipt = tmp.path().join("receipt");
    let daemon = env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon");
    for (command, args, reason) in [
        (
            "ublk-data-queue-io-loop",
            &["--io-urnig", "--max-polls", "3"][..],
            "unknown queue diagnostic argument `--io-urnig`",
        ),
        (
            "ublk-io-loop-boundary",
            &["--max-polls", "3", "extra"],
            "unknown queue diagnostic argument `extra`",
        ),
        (
            "ublk-data-io-loop",
            &["--max-polls", "3", "--max-poll", "1"],
            "unknown queue diagnostic argument `--max-poll`",
        ),
        (
            "ublk-data-io-loop",
            &["--max-polls", "--io-uring"],
            "--max-polls requires an unsigned 32-bit count",
        ),
        (
            "ublk-data-io-loop",
            &["--max-polls", "3", "--max-polls", "1"],
            "duplicate --max-polls",
        ),
        (
            "ublk-data-io-loop",
            &["--nr-hw-queues", "1", "--nr-hw-queues", "2"],
            "duplicate --nr-hw-queues",
        ),
        (
            "ublk-data-io-loop",
            &["--nr-hw-queues"],
            "--nr-hw-queues requires a value",
        ),
    ] {
        let output = Command::new(daemon)
            .arg(command)
            .args(args)
            .env("TMPDIR", tmp.path().join("does-not-exist"))
            .env("TIDEFS_UBLK_STARTED_EXPORT_ARTIFACT", &receipt)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "accepted {args:?}; published receipt: {}",
            receipt.exists()
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
        assert!(!receipt.exists());
    }
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let bad = Command::new(daemon)
        .args([OsStr::new("ublk-data-io-loop"), OsStr::from_bytes(b"\xff")])
        .env("TMPDIR", tmp.path().join("does-not-exist"))
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("must be UTF-8"));
    let zero_args = [
        "ublk-data-io-loop",
        "--nr-hw-queues",
        "1",
        "--max-polls",
        "0",
    ];
    let zero = Command::new(daemon)
        .args(zero_args)
        .env_remove("TIDEFS_UBLK_STARTED_EXPORT_ARTIFACT")
        .output()
        .unwrap();
    assert!(zero.status.success(), "{zero:?}");
    let report = String::from_utf8(zero.stdout).unwrap();
    for fact in [
        "io_loop.completed_iterations=0",
        "io_loop.cqes_processed=0",
        "start_dev.uring_cmd_completed=true",
        "ublk_device_pair_deleted=true",
    ] {
        assert!(
            report.lines().any(|line| line == fact),
            "missing {fact}: {report}"
        );
    }
    let zero_receipt = Command::new(daemon)
        .args(zero_args)
        .env("TIDEFS_UBLK_STARTED_EXPORT_ARTIFACT", &receipt)
        .output()
        .unwrap();
    assert_eq!(zero_receipt.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&zero_receipt.stderr)
        .contains("requires one serviced request or a bounded no-request observation"));
    assert!(!receipt.exists());
    assert!(disks().is_empty());
    let (count, queues) = ("3", "2");
    let output = Command::new(daemon)
        .args([
            "ublk-data-io-loop",
            "--nr-hw-queues",
            queues,
            "--max-polls",
            count,
        ])
        .env("TIDEFS_UBLK_STARTED_EXPORT_ARTIFACT", &receipt)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report = fs::read_to_string(&receipt).unwrap();
    for fact in [
        "\"start_dev\": {\n    \"attempted\": true,\n    \"succeeded\": true".to_string(),
        "\"cleanup_succeeded\": true".to_string(),
        format!("\"completed_iterations\": {count},"),
        format!("\"nr_hw_queues\": {queues},"),
    ] {
        assert!(report.contains(&fact), "missing {fact}: {report}");
    }
    fs::remove_file(&receipt).unwrap();
    assert!(disks().is_empty());
}

#[test]
#[ignore = "requires isolated Linux ublk with ext4 tools and no competing allocations"]
fn ext4_smoke_preserves_existing_disk_and_leaves_no_mount() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("peer");
    let bytes = vec![0xb2; 32768];
    fs::write(&path, &bytes).unwrap();
    let peer = LiveDisk::image(&path, &tmp.path().join("peer.log"), 8);
    let before = peer.identity_and_size();
    let mounts = fs::read("/proc/self/mountinfo").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
        .arg("ublk-ext4-smoke")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .any(|line| line == "ext4.reopen_verified=true"));
    assert_eq!(fs::read("/proc/self/mountinfo").unwrap(), mounts);
    assert_eq!(disks(), vec![peer.sys.clone()]);
    assert_eq!(peer.identity_and_size(), before);
    let mut read = vec![0; bytes.len()];
    peer.disk.read_exact_at(&mut read, 0).unwrap();
    assert_eq!(read, bytes);
    peer.stop("-TERM");
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
#[ignore = "requires a disposable Linux ublk guest, fio and the installed wrapper"]
fn fio_suite_preserves_populated_peer() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("peer");
    let bytes: Vec<_> = (0..4 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    fs::write(&path, &bytes).unwrap();
    let peer = LiveDisk::image(&path, &tmp.path().join("peer.log"), 1024);
    let before = peer.identity_and_size();
    let mut actual = vec![0; bytes.len()];
    peer.disk.read_exact_at(&mut actual, 0).unwrap();
    assert_eq!(actual[..], bytes[..]);
    let reports = tmp.path().join("reports");
    let out = Command::new("ublk-fio-verify.sh")
        .env("TIDEFS_BINARY_MODE", "installed")
        .env("TIDEFS_VALIDATION_DIR", &reports)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read_dir(&reports).unwrap().count(), 5);
    for name in ["seq-write", "seq-read", "rand-write", "rand-read", "trim"] {
        let doc: serde_json::Value =
            serde_json::from_slice(&fs::read(reports.join(format!("fio-{name}.json"))).unwrap())
                .unwrap();
        assert_eq!(doc["jobs"][0]["jobname"], name);
    }
    // A successful fio process with plausible JSON cannot stand in for transfers.
    let fake = tmp.path().join("fake");
    fs::create_dir(&fake).unwrap();
    let tool = fake.join("fio");
    fs::write(&tool, b"#!/bin/sh\necho '{\"jobs\":[{\"jobname\":\"seq-write\",\"error\":0,\"write\":{\"io_bytes\":3145728}}]}'\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let mut paths = vec![fake];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let rejected = tmp.path().join("rejected");
    let out = Command::new("ublk-fio-verify.sh")
        .env("TIDEFS_BINARY_MODE", "installed")
        .env("TIDEFS_VALIDATION_DIR", &rejected)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .output()
        .unwrap();
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr)
                .contains("expected 3145728 completed write bytes"),
        "{out:?}"
    );
    assert!(!rejected.exists());
    assert_eq!(disks(), vec![peer.sys.clone()]);
    assert_eq!(peer.identity_and_size(), before);
    peer.disk.read_exact_at(&mut actual, 0).unwrap();
    assert_eq!(actual[..], bytes[..]);
    peer.stop("-TERM");
    assert!(fs::read(path).unwrap() == bytes);
}

#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn bounded_diagnostic_preserves_occupied_slot() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("peer");
    let contents = vec![0x6d; 32768];
    fs::write(&path, &contents).unwrap();
    let peer = LiveDisk::image(&path, &tmp.path().join("peer.log"), contents.len() / 4096);
    let identity = peer.identity_and_size();
    let controls = || {
        fs::read_dir("/sys/class/ublk-char")
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = controls();
    let out = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"))
        .args([
            "ublk-data-io-loop",
            "--nr-hw-queues",
            "1",
            "--max-polls",
            "0",
        ])
        .env_remove("TIDEFS_UBLK_STARTED_EXPORT_ARTIFACT")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report = String::from_utf8(out.stdout).unwrap();
    for fact in [
        "start_dev.uring_cmd_completed=true",
        "io_loop.completed_iterations=0",
        "ublk_device_pair_deleted=true",
    ] {
        assert!(
            report.lines().any(|line| line == fact),
            "missing {fact}: {report}"
        );
    }
    assert_eq!(controls(), before);
    assert_eq!(disks(), vec![peer.sys.clone()]);
    assert_eq!(peer.identity_and_size(), identity);
    let mut actual = vec![0; contents.len()];
    peer.disk.read_exact_at(&mut actual, 0).unwrap();
    assert!(actual == contents, "peer disk changed");
    peer.stop("-TERM");
    assert!(fs::read(path).unwrap() == contents, "peer backing changed");
}
