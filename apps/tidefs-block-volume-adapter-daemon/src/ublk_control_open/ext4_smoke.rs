// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{data_queue_io_loop::inspect_private_image, AppError};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
    process::Command,
};
use tidefs_block_volume_adapter_core::{
    BlockVolumeFileImage, BlockVolumeGeometryRecord, BlockVolumeId,
};
#[path = "ext4_steps.rs"]
mod ext4_steps;
use ext4_steps::{steps, Phase, Step, PHASES};
use tidefs_block_volume_adapter_ublk_control_runtime::mount_probe::PrivateMounts;

fn tool(name: &str, args: &[&str], disk: &str) -> io::Result<()> {
    let output = Command::new(name).args(args).arg(disk).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{name} {}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}
fn observe(phase: Phase, disk: &File, dir: &Path, expected: &[u8]) -> io::Result<()> {
    let mounts = PrivateMounts::for_thread()?;
    let path = format!("/proc/{}/fd/{}", std::process::id(), disk.as_raw_fd());
    let probe = dir.join("probe.bin");
    for &step in steps(phase) {
        let result = match step {
            Step::Format => tool(
                "mke2fs",
                &[
                    "-q",
                    "-F",
                    "-t",
                    "ext4",
                    "-b",
                    "4096",
                    "-E",
                    "nodiscard,lazy_itable_init=0,lazy_journal_init=0",
                ],
                &path,
            ),
            Step::Fsck => tool("e2fsck", &["-f", "-n"], &path),
            Step::Mount => mounts
                .mount_ext4(disk, dir, !phase.writable())
                .and_then(|()| {
                    if fs::metadata(dir)?.dev() == disk.metadata()?.rdev() {
                        Ok(())
                    } else {
                        Err(io::Error::other(
                            "mounted filesystem does not match the checked disk",
                        ))
                    }
                }),
            Step::WriteSync => (|| {
                let mut f = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&probe)?;
                f.write_all(expected)?;
                f.sync_all()?;
                File::open(dir)?.sync_all()
            })(),
            Step::Compare => (|| {
                let mut actual = Vec::new();
                File::open(&probe)?
                    .take(expected.len() as u64 + 1)
                    .read_to_end(&mut actual)?;
                if actual == expected {
                    Ok(())
                } else {
                    Err(io::Error::other(
                        "reopened file differs from the original bytes",
                    ))
                }
            })(),
            Step::Unmount => mounts.unmount(dir),
        };
        result.map_err(|e| io::Error::other(format!("{phase:?} {step:?}: {e}")))?;
    }
    Ok(())
}
fn exercise(seed: &[u8], expected: &[u8]) -> Result<(), AppError> {
    let err = |e: io::Error| AppError::new(format!("ext4 smoke: {e}"));
    let tmp = tempfile::tempdir().map_err(err)?;
    let path = tmp.path().join("disk");
    let dir = tmp.path().join("mount");
    fs::create_dir(&dir).map_err(err)?;
    let geometry = BlockVolumeGeometryRecord::new(BlockVolumeId::new(73), 4096, 8192, 1);
    for phase in PHASES {
        let bytes = if phase.writable() { seed } else { expected };
        let image = match phase {
            Phase::Seed => BlockVolumeFileImage::create_zeroed(&path, geometry),
            Phase::Reopen => BlockVolumeFileImage::reopen_read_only(&path, geometry),
        }
        .map_err(|e| AppError::new(format!("{phase:?} image: {e}")))?;
        inspect_private_image(image, None, |file, _| observe(phase, file, &dir, bytes))?;
    }
    Ok(())
}
pub fn run_ext4_smoke() -> Result<(), AppError> {
    if std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref() != Ok("1") {
        return Err(AppError::new(
            "ext4 smoke requires a disposable guest (TIDEFS_TEST_ISOLATED_UBLK=1)",
        ));
    }
    let mut bytes = [0; 8193];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| AppError::new(format!("ext4 smoke witness: {e}")))?;
    exercise(&bytes, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires explicitly isolated Linux ublk with ext4 tools"]
    fn ext4_reopen_rejects_a_different_expected_payload() {
        assert_eq!(
            std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref(),
            Ok("1")
        );
        let e = exercise(b"seed data", b"wrong data").unwrap_err();
        assert!(e.to_string().contains("reopened file differs"), "{e}");
    }
}
