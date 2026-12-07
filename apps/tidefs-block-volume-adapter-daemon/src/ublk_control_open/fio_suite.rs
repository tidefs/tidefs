// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{data_queue_io_loop::inspect_private_image, AppError};
use serde_json::Value;
use std::{
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Command,
};
use tidefs_block_volume_adapter_core::{
    BlockVolumeFileImage, BlockVolumeGeometryRecord, BlockVolumeId,
};
use tidefs_block_volume_adapter_ublk_control_runtime::{
    block_sysfs, fixed_receipt::FixedDeviceReceipt,
};
#[path = "fio_plan.rs"]
mod plan;

fn sectors(stat: &Path, column: usize) -> io::Result<u64> {
    fs::read_to_string(stat)?
        .split_whitespace()
        .nth(column)
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| io::Error::other("missing or malformed block transfer counter"))
}
fn check(
    report: &[u8],
    name: &str,
    direction: &str,
    bytes: u64,
    before: u64,
    after: u64,
) -> io::Result<()> {
    let doc: Value = serde_json::from_slice(report)?;
    let jobs = doc["jobs"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing fio jobs"))?;
    if let [job] = jobs.as_slice() {
        if job["jobname"].as_str() == Some(name)
            && job["error"].as_u64() == Some(0)
            && job[direction]["io_bytes"].as_u64() == Some(bytes)
            && after
                .checked_sub(before)
                .is_some_and(|delta| delta >= bytes / 512)
        {
            return Ok(());
        }
    }
    Err(io::Error::other(format!("{name}: expected {bytes} completed {direction} bytes in fio and on the checked disk (sectors {before} -> {after})")))
}
fn exercise(disk: &File, receipt: &FixedDeviceReceipt, dir: &Path) -> io::Result<()> {
    let path = format!(
        "--filename=/proc/{}/fd/{}",
        std::process::id(),
        disk.as_raw_fd()
    );
    let stat = block_sysfs::directory(receipt.dev_id).join("stat");
    for &(name, rw, bytes) in plan::JOBS {
        let (direction, column) = match rw {
            "read" | "randread" => ("read", 2),
            "write" | "randwrite" => ("write", 6),
            "trim" => ("trim", 13),
            _ => unreachable!(),
        };
        let before = sectors(&stat, column)?;
        let mut cmd = Command::new("fio");
        cmd.current_dir(dir)
            .args([
                "--output-format=json",
                "--allow_file_create=0",
                "--ioengine=psync",
                "--direct=1",
                "--bs=4096",
                "--randrepeat=1",
                "--verify_state_save=0",
            ])
            .arg(format!("--name={name}"))
            .arg(format!("--rw={rw}"))
            .arg(format!("--size={bytes}"))
            .arg(&path);
        if rw == "trim" {
            cmd.arg("--offset=1048576");
        } else {
            cmd.args(["--verify=crc32c", "--verify_fatal=1"]);
        }
        let out = cmd.output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "fio {name}: {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        check(
            &out.stdout,
            name,
            direction,
            bytes,
            before,
            sectors(&stat, column)?,
        )?;
        fs::write(dir.join(format!("fio-{name}.json")), &out.stdout)?;
    }
    Ok(())
}
pub(crate) fn run_fio_suite() -> Result<(), AppError> {
    if std::env::var("TIDEFS_TEST_ISOLATED_UBLK").as_deref() != Ok("1") {
        return Err(AppError::new(
            "fio requires a disposable guest (TIDEFS_TEST_ISOLATED_UBLK=1)",
        ));
    }
    let err = |e: io::Error| AppError::new(format!("fio verification: {e}"));
    let dest = PathBuf::from(
        std::env::var_os("TIDEFS_VALIDATION_DIR").unwrap_or_else(|| {
            std::env::temp_dir()
                .join("tidefs-ublk-fio-validation")
                .into_os_string()
        }),
    );
    let dest = std::path::absolute(dest).map_err(err)?;
    if dest.try_exists().map_err(err)? {
        return Err(AppError::new(
            "fio report directory already exists; choose a fresh TIDEFS_VALIDATION_DIR",
        ));
    }
    let parent = dest
        .parent()
        .ok_or_else(|| AppError::new("no parent for report directory"))?;
    let staged = tempfile::tempdir_in(parent).map_err(err)?;
    let tmp = tempfile::tempdir().map_err(err)?;
    let geo = BlockVolumeGeometryRecord::new(BlockVolumeId::new(1), 4096, 1024, 1);
    let image = BlockVolumeFileImage::create_zeroed(tmp.path().join("disk"), geo)
        .map_err(|e| AppError::new(format!("private fio image: {e}")))?;
    inspect_private_image(image, None, |disk, receipt| {
        exercise(disk, receipt, staged.path())
    })?;
    // Publish only after the observer completed every job AND the server closed cleanly.
    fs::rename(staged.path(), &dest).map_err(err)?;
    println!("fio.reports={}\nverdict=pass", dest.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuse_missing_failed_wrong_or_unobserved_job() {
        let good =
            serde_json::json!({"jobname":"seq-write","error":0,"write":{"io_bytes":3145728}});
        let run = |job: Value, before, after| {
            check(
                &serde_json::to_vec(&serde_json::json!({"jobs":[job]})).unwrap(),
                "seq-write",
                "write",
                3145728,
                before,
                after,
            )
        };
        assert!(run(good.clone(), 500, 6644).is_ok());
        assert!(run(good.clone(), 500, 500).is_err());
        assert!(run(good.clone(), 500, 499).is_err());
        for (field, val) in [
            ("error", Value::from(5)),
            ("jobname", Value::from("other")),
            ("write", serde_json::json!({"io_bytes":4096})),
        ] {
            let mut bad = good.clone();
            bad[field] = val;
            assert!(run(bad, 500, 6644).is_err());
        }
        for report in [b"{}".as_slice(), b"{\"jobs\":[]}", b"garbage"] {
            assert!(check(report, "seq-write", "write", 3145728, 500, 6644).is_err());
        }
    }
}
