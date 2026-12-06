// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::os::unix::fs::FileExt;
use tidefs_block_volume_adapter_core::{
    BlockVolumeFileImage, BlockVolumeGeometryRecord, BlockVolumeId,
};
#[path = "resize_witness.rs"]
mod resize_witness;

// Read from offset zero both times on one open sysfs attribute: a recycled
// ublkbN name must not let a second disk stand in for the one we started.
fn sectors(size: &std::fs::File) -> Option<u64> {
    let mut bytes = [0; 32];
    let n = size.read_at(&mut bytes, 0).ok()?;
    std::str::from_utf8(&bytes[..n]).ok()?.trim().parse().ok()
}
use tidefs_block_volume_adapter_ublk_control_runtime::{
    block_sysfs, issue_update_size, resolve_resize_policy, UblkControlUpdateSizeError,
    UblkControlUpdateSizeInput, UblkControlUpdateSizeOutcome, UblkResizeRefusalReason,
    BLOCK_VOLUME_UBLK_CONTROL_UPDATE_SIZE_GATE_OW_301Y,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UblkControlResizeSmokeFailureClass {
    HostNotAdmitted,
    UpdateSizeFailed,
    UpdateSizeUringCmdCompleted,
    ResizeExplicitlyRefused,
}

impl UblkControlResizeSmokeFailureClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HostNotAdmitted => "host_not_admitted",
            Self::UpdateSizeFailed => "update_size_failed",
            Self::UpdateSizeUringCmdCompleted => "update_size_uring_cmd_completed",
            Self::ResizeExplicitlyRefused => "resize_explicitly_refused",
        }
    }
}

#[derive(Clone, Debug)]
pub struct UblkControlResizeSmokeReport {
    pub gate: &'static str,
    pub failure_class: UblkControlResizeSmokeFailureClass,
    pub start_dev_target_dev_id: Option<u32>,
    pub start_dev_uring_cmd_completed: bool,
    pub update_size_attempted: bool,
    pub update_size_completed: bool,
    pub update_size_errno: Option<i32>,
    pub update_size_error: Option<UblkControlUpdateSizeError>,
    pub update_size_outcome: Option<UblkControlUpdateSizeOutcome>,
    pub tail_verified: bool,
    pub observed_before: Option<u64>,
    pub observed_after: Option<u64>,
    pub original_dev_sectors: u64,
    pub resized_dev_sectors: u64,
    pub ublk_device_pair_deleted: bool,
    pub resize_supported: bool,
    pub resize_refusal_reason: Option<UblkResizeRefusalReason>,
    pub resize_refusal_guest_errno: Option<i32>,
}

impl UblkControlResizeSmokeReport {
    pub fn growth_verified(&self) -> bool {
        let receipt = self.start_dev_uring_cmd_completed
            && self.update_size_completed
            && self.update_size_outcome.as_ref().is_some_and(|o| {
                Some(o.dev_id) == self.start_dev_target_dev_id
                    && o.params.basic.dev_sectors == self.resized_dev_sectors
            });
        resize_witness::verified(
            receipt,
            self.ublk_device_pair_deleted,
            self.tail_verified,
            self.original_dev_sectors,
            self.resized_dev_sectors,
            self.observed_before,
            self.observed_after,
        )
    }
    pub fn print(&self) {
        for (key, value) in [
            ("before", self.observed_before),
            ("after", self.observed_after),
        ] {
            match value {
                Some(n) => println!("update_size.observed_{key}_sectors={n}"),
                None => println!("update_size.observed_{key}_sectors=none"),
            }
        }
        println!("update_size.tail_verified={}", self.tail_verified);
        println!("update_size.growth_verified={}", self.growth_verified());
        println!("gate={}", self.gate);
        println!("failure_class={}", self.failure_class.as_str());
        println!(
            "start_dev.target_dev_id={}",
            self.start_dev_target_dev_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "none".to_string())
        );
        println!(
            "start_dev.uring_cmd_completed={}",
            self.start_dev_uring_cmd_completed
        );
        println!("update_size.attempted={}", self.update_size_attempted);
        println!("update_size.completed={}", self.update_size_completed);
        println!(
            "update_size.errno={}",
            self.update_size_errno
                .map(|errno| errno.to_string())
                .unwrap_or_else(|| "none".to_string())
        );
        println!(
            "update_size.runtime_error={}",
            self.update_size_error
                .map(UblkControlUpdateSizeError::as_str)
                .unwrap_or("none")
        );
        println!(
            "update_size.outcome_dev_id={}",
            self.update_size_outcome
                .as_ref()
                .map(|o| o.dev_id.to_string())
                .unwrap_or_else(|| "none".to_string())
        );
        println!(
            "update_size.outcome_dev_sectors={}",
            self.update_size_outcome
                .as_ref()
                .map(|o| o.params.basic.dev_sectors.to_string())
                .unwrap_or_else(|| "none".to_string())
        );
        println!(
            "update_size.original_dev_sectors={}",
            self.original_dev_sectors
        );
        println!(
            "update_size.resized_dev_sectors={}",
            self.resized_dev_sectors
        );
        println!("ublk_device_pair_deleted={}", self.ublk_device_pair_deleted);
        println!("resize_policy.supported={}", self.resize_supported);
        println!(
            "resize_policy.refusal_reason={}",
            self.resize_refusal_reason
                .map(UblkResizeRefusalReason::as_str)
                .unwrap_or("none")
        );
        println!(
            "resize_policy.guest_errno={}",
            self.resize_refusal_guest_errno
                .map(|errno| errno.to_string())
                .unwrap_or_else(|| "none".to_string())
        );
    }
}

pub fn run_ublk_control_resize_smoke_boundary() -> Result<UblkControlResizeSmokeReport, AppError> {
    run_resize_smoke(UblkControlOpenInputs::read_host()?)
}

pub(super) fn run_resize_smoke(
    inputs: UblkControlOpenInputs,
) -> Result<UblkControlResizeSmokeReport, AppError> {
    let reason = resolve_resize_policy(true).reason;
    let mut report = UblkControlResizeSmokeReport {
        gate: BLOCK_VOLUME_UBLK_CONTROL_UPDATE_SIZE_GATE_OW_301Y,
        failure_class: if reason.is_some() {
            UblkControlResizeSmokeFailureClass::ResizeExplicitlyRefused
        } else {
            UblkControlResizeSmokeFailureClass::HostNotAdmitted
        },
        start_dev_target_dev_id: None,
        start_dev_uring_cmd_completed: false,
        update_size_attempted: false,
        update_size_completed: false,
        update_size_errno: None,
        update_size_error: None,
        update_size_outcome: None,
        observed_before: None,
        observed_after: None,
        tail_verified: false,
        original_dev_sectors: 0,
        resized_dev_sectors: 0,
        ublk_device_pair_deleted: false,
        resize_supported: reason.is_none(),
        resize_refusal_reason: reason,
        resize_refusal_guest_errno: reason.map(|r| r.guest_errno()),
    };
    if reason.is_some() || !inputs.should_attempt_control_open() {
        return Ok(report);
    }
    const BLOCK: usize = 4096;
    const INITIAL: usize = 1024;
    const TARGET: usize = 2 * INITIAL;
    const TAIL: [u8; BLOCK] = [0x59; BLOCK];
    let geo = BlockVolumeGeometryRecord::new(BlockVolumeId::new(1), BLOCK, TARGET, 1);
    let dir = tempfile::tempdir()
        .map_err(|e| AppError::new(format!("create resize probe directory: {e}")))?;
    let path = dir.path().join("grow.img");
    let file = std::fs::File::create_new(&path)
        .map_err(|e| AppError::new(format!("create resize probe image: {e}")))?;
    let bytes = (TARGET * BLOCK) as u64;
    let tail_offset = bytes - BLOCK as u64;
    file.set_len(bytes)
        .and_then(|_| file.write_all_at(&TAIL, tail_offset))
        .map_err(|e| AppError::new(format!("prepare resize probe image: {e}")))?;
    drop(file);
    let image = BlockVolumeFileImage::reopen_read_only(&path, geo)
        .map_err(|e| AppError::new(format!("open resize probe image: {e}")))?;
    let params = build_ublk_parameter_spec_report_with_geometry(geo, 1, 16, true)
        .map_err(|e| AppError::new(format!("prepare resize parameters: {e:?}")))?
        .params;
    report.original_dev_sectors = (INITIAL * BLOCK / 512) as u64;
    report.resized_dev_sectors = params.basic.dev_sectors;
    let (_, service) = inspect_read_only_image(image, Some(INITIAL), |disk, receipt| {
        let sys = block_sysfs::directory(receipt.dev_id);
        let size = std::fs::File::open(sys.join("size"))?;
        if block_sysfs::read_attribute::<u64>(&sys, "diskseq")? != receipt.diskseq {
            return Err(std::io::Error::from_raw_os_error(libc::ESTALE));
        }
        report.observed_before = sectors(&size);
        if report.observed_before != Some(report.original_dev_sectors) {
            return Err(std::io::Error::other(
                "probe did not start at the expected capacity",
            ));
        }
        let control = open_control_device_file(&inputs.control_path)
            .map_err(|e| std::io::Error::other(format!("open resize control: {e:?}")))?;
        report.start_dev_target_dev_id = Some(receipt.dev_id);
        report.update_size_attempted = true;
        let input =
            UblkControlUpdateSizeInput::from_kernel_dev_id_and_params(receipt.dev_id, params);
        match issue_update_size(control.as_fd(), input) {
            Ok(outcome) => {
                report.update_size_outcome = Some(outcome);
                report.update_size_completed = true;
                report.failure_class =
                    UblkControlResizeSmokeFailureClass::UpdateSizeUringCmdCompleted;
            }
            Err(e) => {
                report.update_size_errno = e.errno();
                report.update_size_error = Some(e);
                report.failure_class = UblkControlResizeSmokeFailureClass::UpdateSizeFailed;
            }
        }
        report.observed_after = sectors(&size);
        if report.update_size_completed && report.observed_after == Some(report.resized_dev_sectors)
        {
            let mut actual = [0; BLOCK];
            disk.read_exact_at(&mut actual, tail_offset)?;
            report.tail_verified = actual == TAIL;
        }
        Ok(())
    })?;
    report.start_dev_uring_cmd_completed = service.start_dev_uring_cmd_completed;
    report.ublk_device_pair_deleted = service.ublk_device_pair_deleted;
    Ok(report)
}
