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
#[test]
#[ignore = "requires isolated Linux ublk with no competing allocations"]
fn image_mode_live_disk_matches_open_mode() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
        Ok("1")
    );
    assert!(disks().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("disk");
    let log = tmp.path().join("service.log");
    let bytes = vec![0x34; 32768];
    fs::write(&path, &bytes).unwrap();
    for readonly in [true, false] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefs-block-volume-adapter-daemon"));
        cmd.arg("ublk-serve")
            .arg("--backing-file")
            .arg(&path)
            .args([
                "--block-count",
                "8",
                "--block-size",
                "4096",
                "--drain-deadline",
                "3",
                "--nr-hw-queues",
                "1",
            ]);
        if readonly {
            cmd.arg("--read-only");
        }
        let mut server = Server(
            cmd.stdout(Stdio::null())
                .stderr(fs::File::create(&log).unwrap())
                .spawn()
                .unwrap(),
        );
        let until = Instant::now() + Duration::from_secs(8);
        let (sys, node, disk) = loop {
            if let Some(d) = disks().into_iter().next() {
                let node = Path::new("/dev").join(d.file_name().unwrap());
                if let Ok(disk) = fs::File::open(&node) {
                    break (d, node, disk);
                }
            }
            assert!(
                server.0.try_wait().unwrap().is_none() && Instant::now() < until,
                "device never started: {}",
                fs::read_to_string(&log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            fs::read_to_string(sys.join("ro")).unwrap().trim(),
            if readonly { "1" } else { "0" },
            "Linux disk mode differs from the backing open mode"
        );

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
            .open(&node)
            .and_then(|f| f.write_all_at(&marker, 0).and_then(|()| f.sync_all()));
        if readonly {
            assert!(write_probe.is_err(), "readonly disk accepted writes");
        } else {
            write_probe.unwrap();
        }
        drop(disk);
        assert!(Command::new("kill")
            .args(["-TERM", &server.0.id().to_string()])
            .status()
            .unwrap()
            .success());
        let until = Instant::now() + Duration::from_secs(8);
        while server.0.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < until,
                "shutdown did not finish: {}",
                fs::read_to_string(&log).unwrap()
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            server.0.wait().unwrap().success(),
            "{}",
            fs::read_to_string(&log).unwrap()
        );
        let mut expected = bytes.clone();
        if !readonly {
            expected[..4096].copy_from_slice(&marker);
        }
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert!(disks().is_empty());
    }
}
