// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

use tidefs_block_volume_adapter_ublk_control_runtime::{
    build_add_dev_spec, TIDEFS_UBLK_ADD_DEV_REQUIRED_FEATURES, TIDEFS_UBLK_FIXED_FEATURES,
};

/// Refuse an invalid named attachment request before changing Pool custody.
pub fn validate_named_export_queues(nr_hw_queues: u16, queue_depth: u16) -> Result<(), AppError> {
    let input = UblkControlAddDevInput::from_nr_hw_queues_and_depth(nr_hw_queues, queue_depth);
    build_add_dev_spec(input).map(|_| ()).map_err(|error| {
        AppError::new(format!(
            "invalid ublk queue geometry (queues={nr_hw_queues} depth={queue_depth}): {}",
            error.as_str()
        ))
    })
}

/// Refuse an unusable graceful-shutdown budget before taking custody.
pub fn validate_ublk_drain_deadline(seconds: u64) -> Result<(), AppError> {
    if !(1..=300).contains(&seconds) {
        return Err(AppError::new(format!(
            "ublk drain deadline must be 1..=300 seconds, got {seconds}"
        )));
    }
    Ok(())
}

/// Check the fixed profile without creating a device or opening a volume.
pub fn check_fixed_export_host() -> Result<(), AppError> {
    check_export_host(TIDEFS_UBLK_FIXED_FEATURES).map(|_| ())
}

/// Check the recovery-capable named profile before acquiring Pool custody.
/// The serving loop must still check its actual control fd.
pub fn check_standalone_export_host() -> Result<(), AppError> {
    require_safe_stop(check_export_host(TIDEFS_UBLK_ADD_DEV_REQUIRED_FEATURES)?)
}

/// Check a local owner's attach profile before registering an attachment.
pub fn check_attached_export_host() -> Result<(), AppError> {
    require_safe_stop(check_export_host(TIDEFS_UBLK_FIXED_FEATURES)?)
}

pub(super) fn require_safe_stop(available: UblkFeatureFlags) -> Result<(), AppError> {
    if !available.contains(UblkFeatureFlags::SAFE_STOP_DEV) {
        return Err(AppError::new(
            "kernel does not support ublk TRY_STOP_DEV; cannot safely exclude block openers",
        ));
    }
    Ok(())
}

fn check_export_host(required: UblkFeatureFlags) -> Result<UblkFeatureFlags, AppError> {
    let inputs = UblkControlOpenInputs::read_host()?;
    if let Some(reason) =
        inputs.preliminary_refusal(UblkControlOpenInputs::kernel_below_baseline_allowed())
    {
        return Err(AppError::new(format!(
            "ublk host preflight: {reason:?} (kernel {}, control {})",
            inputs.kernel_release,
            inputs.control_path.display()
        )));
    }
    let control = open_control_device_file(&inputs.control_path).map_err(|e| {
        AppError::new(format!(
            "ublk host preflight: open {}: {}",
            inputs.control_path.display(),
            e.as_str()
        ))
    })?;
    let available = issue_get_features(control.as_fd())
        .map_err(|e| AppError::new(format!("ublk host preflight: GET_FEATURES: {}", e.as_str())))?
        .features;
    if !available.contains(required) {
        return Err(AppError::new(format!(
            "ublk host preflight: missing required device features (need {:#x}, found {:#x})",
            required.bits(),
            available.bits()
        )));
    }
    Ok(available)
}

pub fn run_ublk_control_open_preflight() -> Result<UblkControlOpenReport, AppError> {
    let mut inputs = UblkControlOpenInputs::read_host()?;
    if inputs.should_attempt_control_open() {
        inputs.control_open_result = Some(open_control_device(&inputs.control_path));
    }
    Ok(evaluate_ublk_control_open_preflight(&inputs))
}
pub(crate) fn evaluate_ublk_control_open_preflight(
    inputs: &UblkControlOpenInputs,
) -> UblkControlOpenReport {
    let kernel_class = classify_kernel_release_str(&inputs.kernel_release);
    let degraded_missing_sysfs_mirror =
        !inputs.sys_module_ublk_drv_present || !inputs.sys_class_ublk_char_present;

    // The diagnostic report describes baseline conformance, not an operator override.
    let preliminary_refusal = inputs.preliminary_refusal(false);

    let (admission_class, refusal_class, control_open_attempted, control_opened, open_error_class) =
        if let Some(refusal_class) = preliminary_refusal {
            (
                UblkControlOpenAdmissionClass::Refused,
                refusal_class,
                false,
                false,
                None,
            )
        } else {
            match inputs.control_open_result {
                Some(Ok(())) => {
                    let admission_class = if degraded_missing_sysfs_mirror {
                        UblkControlOpenAdmissionClass::Degraded
                    } else {
                        UblkControlOpenAdmissionClass::Admitted
                    };
                    (
                        admission_class,
                        UblkControlOpenRefusalClass::None,
                        true,
                        true,
                        None,
                    )
                }
                Some(Err(error_class)) => (
                    UblkControlOpenAdmissionClass::Refused,
                    UblkControlOpenRefusalClass::ControlOpenFailed,
                    true,
                    false,
                    Some(error_class),
                ),
                None => (
                    UblkControlOpenAdmissionClass::Refused,
                    UblkControlOpenRefusalClass::ControlOpenNotAttempted,
                    false,
                    false,
                    None,
                ),
            }
        };

    UblkControlOpenReport {
        kernel_release: inputs.kernel_release.clone(),
        kernel_class,
        observe_baseline_satisfied: kernel_class == HostKernelClass::Linux700OrNewer,
        control_path: inputs.control_path.clone(),
        control_path_present: inputs.control_path_present,
        control_path_is_char_device: inputs.control_path_is_char_device,
        sys_module_ublk_drv_present: inputs.sys_module_ublk_drv_present,
        sys_class_ublk_char_present: inputs.sys_class_ublk_char_present,
        sys_class_block_present: inputs.sys_class_block_present,
        degraded_missing_sysfs_mirror,
        admission_class,
        refusal_class,
        control_open_attempted,
        control_opened,
        control_open_error_class: open_error_class,
        read_only_probe_ioctl_issued: false,
        mutating_ioctl_issued: false,
        ublk_device_created: false,
        host_identity: inputs.host_identity,
    }
}
