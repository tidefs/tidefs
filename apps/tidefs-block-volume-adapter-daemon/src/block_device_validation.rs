// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::{
    ublk_control_open::{
        inspect_read_only_image, run_ublk_control_open_preflight, UblkControlOpenReport,
        UblkDataQueueIoLoopReport,
    },
    AppError,
};
use std::{
    fs::{self, File},
    io::{self, Seek, SeekFrom},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    str::FromStr,
};
use tidefs_block_volume_adapter_core::{
    BlockVolumeFileImage, BlockVolumeGeometryRecord, BlockVolumeId,
};
use tidefs_block_volume_adapter_ublk_control_runtime::{
    fixed_receipt::FixedDeviceReceipt, ublk_block_device_path, DeviceCapacity,
};
#[path = "appearance_rule.rs"]
mod rule;

pub const BLOCK_VOLUME_UBLK_DEVICE_APPEARANCE_GATE_OW_301Y:&str="OW-301Y block-volume adapter ublk device appearance validates /dev/ublkbN geometry and permissions";
const BLOCK: usize = 4096;
const BLOCKS: usize = 1024;
const SIZE: u64 = (BLOCK * BLOCKS) as u64;

struct Observation {
    before: u64,
    after: u64,
    sysbytes: u64,
    fdbytes: u64,
    logical: u32,
    ro: bool,
}
struct LiveDisk {
    path: PathBuf,
    diskseq: u64,
    size: u64,
    logical: u32,
    hw: u32,
    discard: bool,
    uid: u32,
    gid: u32,
    mode: u32,
}

/// One observation on a checked disk, returned only after the service closes cleanly.
pub struct UblkDeviceAppearanceReport {
    host: UblkControlOpenReport,
    disk: LiveDisk,
    service: UblkDataQueueIoLoopReport,
    image_size: u64,
}
impl UblkDeviceAppearanceReport {
    pub fn print(&self) {
        let d = &self.disk;
        let s = &self.service;
        println!("tidefs block volume adapter ublk device appearance validation");
        println!("gate={BLOCK_VOLUME_UBLK_DEVICE_APPEARANCE_GATE_OW_301Y}");
        println!("host.kernel_release={}", self.host.kernel_release);
        println!("host.observe_kernel_class={:?}", self.host.kernel_class);
        println!("block_device.present=true");
        println!("block_device.path={}", d.path.display());
        println!("block_device.diskseq={}", d.diskseq);
        println!("block_device.size_bytes={}", d.size);
        println!("block_device.logical_block_size={}", d.logical);
        println!("block_device.hw_sector_size={}", d.hw);
        println!("block_device.read_only=true");
        println!("block_device.discard_supported={}", d.discard);
        println!("block_device.owner_uid={}", d.uid);
        println!("block_device.group_gid={}", d.gid);
        println!("block_device.permissions={:o}", d.mode);
        println!(
            "start_dev.uring_cmd_completed={}",
            s.start_dev_uring_cmd_completed
        );
        println!(
            "io_loop.completed_iterations={}",
            s.io_loop_completed_iterations
        );
        println!("io_loop.cqes_processed={}", s.io_loop_cqes_processed);
        println!(
            "io_loop.commit_and_fetch_submitted={}",
            s.io_loop_commit_and_fetch_submitted
        );
        println!("image_backed.bytes_read={}", s.image_bytes_read);
        println!("image_backed.bytes_written={}", s.image_bytes_written);
        println!("image_backed.read_ops={}", s.image_read_ops_completed);
        println!("image_backed.write_ops={}", s.image_write_ops_completed);
        println!("image_backed.flush_ops={}", s.image_flush_ops);
        println!("image_backed.discard_ops={}", s.image_discard_ops);
        println!("image_backed.write_zeroes_ops={}", s.image_write_zeroes_ops);
        println!("image_backed.file_size_bytes={}", self.image_size);
        println!("image_backed.block_zero_readable=true");
        println!("image_backed.size_matches_geometry=true");
    }
}
fn attr<T: FromStr>(sys: &Path, name: &str) -> io::Result<T> {
    let path = sys.join(name);
    fs::read_to_string(&path)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?
        .trim()
        .parse()
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed {}", path.display()),
            )
        })
}
fn inspect(
    mut disk: &File,
    r: &FixedDeviceReceipt,
    sys: &Path,
    expected: &[u8; BLOCK],
) -> io::Result<LiveDisk> {
    let before = attr(sys, "diskseq")?;
    let capacity = DeviceCapacity {
        dev_id: r.dev_id,
        sector_count: attr(sys, "size")?,
        sector_size: attr(sys, "queue/logical_block_size")?,
    };
    let sysbytes = u64::try_from(capacity.total_bytes())
        .map_err(|_| io::Error::other("sysfs capacity exceeds u64"))?;
    let logical = capacity.sector_size;
    let hw = attr(sys, "queue/hw_sector_size")?;
    let discard = attr::<u64>(sys, "queue/discard_max_bytes")? > 0;
    let ro = attr::<u8>(sys, "ro")? == 1;
    let fdbytes = disk.seek(SeekFrom::End(0))?;
    let meta = disk.metadata()?;
    let s = Observation {
        before,
        after: attr(sys, "diskseq")?,
        sysbytes,
        fdbytes,
        logical,
        ro,
    };
    if !rule::matches(&s, r.diskseq, SIZE, BLOCK as u32) {
        return Err(io::Error::other(format!(
            "unexpected disk sequence or geometry for ublkb{}",
            r.dev_id
        )));
    }
    let mut actual = [0; BLOCK];
    disk.read_exact_at(&mut actual, 0)?;
    if &actual != expected {
        return Err(io::Error::other(
            "block zero differs from the private backing image",
        ));
    }
    Ok(LiveDisk {
        path: ublk_block_device_path(r.dev_id),
        diskseq: r.diskseq,
        size: fdbytes,
        logical,
        hw,
        discard,
        uid: meta.uid(),
        gid: meta.gid(),
        mode: meta.mode() & 0o777,
    })
}
/// Observe the live read-only export of a private image, never an enumerated peer.
pub fn run_block_device_appearance_validation() -> Result<UblkDeviceAppearanceReport, AppError> {
    let host = run_ublk_control_open_preflight()?;
    let dir = tempfile::tempdir()
        .map_err(|e| AppError::new(format!("appearance probe directory: {e}")))?;
    let path = dir.path().join("probe.img");
    let geometry = BlockVolumeGeometryRecord::new(BlockVolumeId::new(301093), BLOCK, BLOCKS, 1);
    // Seed a distinctive block in the private regular file, never through an unrelated disk.
    let mut expected = [0u8; BLOCK];
    for (i, b) in expected.iter_mut().enumerate() {
        *b = (i % 251 + 1) as u8;
    }
    let source = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .map_err(|e| AppError::new(format!("create appearance image: {e}")))?;
    source
        .set_len(SIZE)
        .and_then(|_| source.write_all_at(&expected, 0))
        .map_err(|e| AppError::new(format!("seed appearance image: {e}")))?;
    let image_size = source
        .metadata()
        .map_err(|e| AppError::new(format!("stat appearance image: {e}")))?
        .len();
    drop(source);
    if image_size != SIZE {
        return Err(AppError::new("appearance image size differs from geometry"));
    }
    let image = BlockVolumeFileImage::reopen_read_only(&path, geometry)
        .map_err(|e| AppError::new(format!("open appearance image: {e}")))?;
    let (disk, service) = inspect_read_only_image(image, |f, r| {
        inspect(
            f,
            r,
            &PathBuf::from(format!("/sys/class/block/ublkb{}", r.dev_id)),
            &expected,
        )
    })?;
    Ok(UblkDeviceAppearanceReport {
        host,
        disk,
        service,
        image_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_receipt_or_failed_observer_cannot_publish_appearance() {
        if std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref() != Ok("1") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.img");
        File::create_new(&path).unwrap().set_len(SIZE).unwrap();
        let geo = BlockVolumeGeometryRecord::new(BlockVolumeId::new(1), BLOCK, BLOCKS, 1);
        let image = BlockVolumeFileImage::reopen_read_only(&path, geo).unwrap();
        let mut node = None;
        let result = inspect_read_only_image(image, |_, receipt| {
            node = Some(ublk_block_device_path(receipt.dev_id));
            for stale in [
                FixedDeviceReceipt {
                    boot_id: String::new(),
                    ..receipt.clone()
                },
                FixedDeviceReceipt {
                    diskseq: 0,
                    ..receipt.clone()
                },
                FixedDeviceReceipt {
                    server_pid: 0,
                    ..receipt.clone()
                },
            ] {
                assert_eq!(
                    stale.open(false).unwrap_err().raw_os_error(),
                    Some(libc::ESTALE)
                );
            }
            Err::<(), _>(io::Error::other("observer refused the disk"))
        });
        let Err(error) = result else {
            panic!("failed observation returned a report");
        };
        assert!(
            error.to_string().contains("observer refused the disk"),
            "{error}"
        );
        assert!(
            !node.expect("probe started").exists(),
            "probe device survived refusal"
        );
    }

    #[test]
    fn appearance_refuses_unrelated_or_incomplete_observations() {
        // Fixture for the evidence reader only. Receipt verification is exercised
        // on a kernel block fd by the isolated command test.
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("ublkb7");
        fs::create_dir_all(sys.join("queue")).unwrap();
        for (attr, value) in [
            ("diskseq", "20"),
            ("size", "8192"),
            ("queue/logical_block_size", "4096"),
            ("queue/hw_sector_size", "4096"),
            ("queue/discard_max_bytes", "0"),
            ("ro", "1"),
        ] {
            fs::write(sys.join(attr), value).unwrap();
        }
        let file = tempfile::tempfile().unwrap();
        file.set_len(SIZE).unwrap();
        let marker = [0x79; BLOCK];
        file.write_all_at(&marker, 0).unwrap();
        let receipt = FixedDeviceReceipt {
            dev_id: 7,
            server_pid: 1,
            boot_id: "fixture".into(),
            diskseq: 20,
        };
        assert!(inspect(&file, &receipt, &sys, &marker).is_ok());
        let absent = dir.path().join("ublkb8");
        assert!(inspect(
            &file,
            &FixedDeviceReceipt {
                dev_id: 8,
                ..receipt.clone()
            },
            &absent,
            &marker
        )
        .is_err());
        for (name, old, bad) in [
            ("diskseq", "20", "21"),
            ("size", "8192", "4096"),
            ("queue/logical_block_size", "4096", "512"),
            ("ro", "1", "0"),
            ("size", "8192", "unknown"),
            ("size", "8192", "18446744073709551615"),
        ] {
            fs::write(sys.join(name), bad).unwrap();
            assert!(
                inspect(&file, &receipt, &sys, &marker).is_err(),
                "{name}={bad}"
            );
            fs::write(sys.join(name), old).unwrap();
        }
        assert!(inspect(&file, &receipt, &sys, &[0x97; BLOCK]).is_err());
        file.set_len(SIZE / 2).unwrap();
        assert!(inspect(&file, &receipt, &sys, &marker).is_err());
    }
}
