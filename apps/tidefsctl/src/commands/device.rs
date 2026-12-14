// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! `tidefsctl device` subcommands: operator-triggered device lifecycle
//! requests routed through TideFS pool authority.
//!
//! ## Media authority
//!
//! Device status routes to the live owner before this module opens any store.
//! Device removal, present-member replacement, and missing-member rebuild route
//! only to the reachable mounted pool owner, which owns receipt-backed
//! evacuation/rebuild and durable topology-label publication. Retired directory
//! object-store evacuation arguments fail closed instead of acting as operator
//! pool media.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use tidefs_vfs_engine::LivePoolAdminArg;

/// Device management subcommands.
#[derive(Subcommand, Debug)]
pub enum DeviceCommand {
    /// Replace a present readable member with a blank same-backing device.
    ///
    /// Routed only to the live owner for receipt-backed rebuild, mounted-root
    /// reconciliation, and same-cardinality topology publication.
    Replace {
        /// Pool whose mounted owner has replacement authority.
        pool_name: String,

        /// Exact current member path to replace.
        old_device_path: PathBuf,

        /// Distinct blank replacement device path.
        new_device_path: PathBuf,

        /// Output the typed replacement result as JSON.
        #[arg(long = "json")]
        json: bool,
    },

    /// Remove a device from a pool.
    ///
    /// Routed to the live owner for receipt-backed evacuation and detach.
    #[command(visible_alias = "rm")]
    Remove {
        /// Pool whose live-owner detach authority is required.
        pool_name: String,

        /// Path to the block device to remove.
        device_path: PathBuf,

        /// Retired directory object-store backing mode.
        #[arg(
            short = 'b',
            long = "backing-dir",
            hide = true,
            value_parser = crate::commands::reject_directory_pool_media_value
        )]
        backing_dir: Option<PathBuf>,

        /// Retired directory object-store survivor mode.
        #[arg(
            short = 'S',
            long = "surviving-dirs",
            hide = true,
            value_delimiter = ',',
            value_parser = crate::commands::reject_directory_pool_media_value
        )]
        surviving_dirs: Vec<PathBuf>,

        /// Output the typed removal result as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Get one or all read-only properties for an exact live pool member.
    Get {
        /// Pool served by the live owner.
        pool_name: String,
        /// Durable member GUID (32 hexadecimal digits), or its exact reported runtime path.
        member: String,
        /// Property name or `all`.
        property: String,
        /// Output typed properties as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Administratively exclude one exact present member from allocation.
    Offline {
        /// Pool whose mounted live owner has device-state authority.
        pool_name: String,

        /// Exact durable member GUID (32 hexadecimal digits).
        device_guid: String,

        /// Output the typed transition result as JSON.
        #[arg(long = "json")]
        json: bool,
    },

    /// Verify and administratively readmit one exact offline member.
    Online {
        /// Pool whose mounted live owner has device-state authority.
        pool_name: String,

        /// Exact durable member GUID (32 hexadecimal digits).
        device_guid: String,

        /// Output the typed transition result as JSON.
        #[arg(long = "json")]
        json: bool,
    },

    /// Query live device status with source classification.
    ///
    /// Imported pools route to the live owner; fail closed when
    /// no live owner is reachable.
    Status {
        /// Pool name for live-owner routing.
        pool_name: String,

        /// Output as JSON.
        #[arg(long = "json")]
        json: bool,
    },
    /// Rebuild one exact absent member through a recovery-only mounted owner.
    ///
    /// The Pool must already be mounted with `--read-only --rebuild-only` from
    /// its one surviving member. The mounted namespace remains read-only.
    Rebuild {
        /// Pool whose recovery-only mounted owner has rebuild authority.
        pool_name: String,

        /// Exact durable GUID of the absent member (32 hexadecimal digits).
        missing_device_guid: String,

        /// Distinct blank replacement device path.
        new_device_path: std::path::PathBuf,

        /// Output the typed rebuild result or refusal as JSON.
        #[arg(long = "json")]
        json: bool,
    },
}

/// Handle the `tidefsctl device` subcommand.
pub fn handle_device(cmd: DeviceCommand) {
    match cmd {
        DeviceCommand::Get { pool_name, member, property, json } => {
            use tidefs_vfs_engine::LivePoolAdminArg::String;
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "device", "get", &pool_name, json,
                super::live_owner::live_admin_args([("member", String(member)), ("property", String(property))]),
            );
        }
        DeviceCommand::Replace {
            pool_name,
            old_device_path,
            new_device_path,
            json,
        } => {
            let _guard = super::authz::require_local_only("device replace");
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "device",
                "replace",
                &pool_name,
                json,
                super::live_owner::live_admin_args([
                    (
                        "old_device_path",
                        device_path_arg_or_exit(
                            device_path_arg(&old_device_path),
                            "replace",
                            &pool_name,
                            json,
                        ),
                    ),
                    (
                        "new_device_path",
                        device_path_arg_or_exit(
                            device_destination_arg(&new_device_path),
                            "replace",
                            &pool_name,
                            json,
                        ),
                    ),
                ]),
            );
        }

        DeviceCommand::Remove {
            pool_name,
            device_path,
            backing_dir,
            surviving_dirs,
            json,
        } => {
            let _guard = super::authz::require_local_only("device remove");
            if let Err(e) = handle_remove(
                &pool_name,
                &device_path,
                backing_dir.as_ref(),
                &surviving_dirs,
                json,
            ) {
                exit_device_error("remove", &pool_name, json, e.to_string());
            }
        }

        DeviceCommand::Status { pool_name, json } => {
            super::live_owner::route_unique_device_status(&pool_name, json);
        }

        DeviceCommand::Offline {
            pool_name,
            device_guid,
            json,
        } => {
            let _guard = super::authz::require_local_only("device offline");
            route_administrative_state("offline", &pool_name, device_guid, json);
        }

        DeviceCommand::Online {
            pool_name,
            device_guid,
            json,
        } => {
            let _guard = super::authz::require_local_only("device online");
            route_administrative_state("online", &pool_name, device_guid, json);
        }

        DeviceCommand::Rebuild {
            pool_name,
            missing_device_guid,
            new_device_path,
            json,
        } => {
            let _guard = super::authz::require_local_only("device rebuild");
            super::live_owner::route_unique_reachable_owner_with_format_and_args(
                "device",
                "rebuild",
                &pool_name,
                json,
                super::live_owner::live_admin_args([
                    (
                        "missing_device_guid",
                        tidefs_vfs_engine::LivePoolAdminArg::String(missing_device_guid),
                    ),
                    (
                        "new_device_path",
                        device_path_arg_or_exit(
                            device_destination_arg(&new_device_path),
                            "rebuild",
                            &pool_name,
                            json,
                        ),
                    ),
                ]),
            );
        }
    }
}

// Owner requests carry paths as strings. Never route a different path by
// substituting bytes that the protocol cannot represent.
fn device_path_arg(path: &Path) -> Result<LivePoolAdminArg, String> {
    path.to_str()
        .map(|exact| LivePoolAdminArg::String(exact.to_owned()))
        .ok_or_else(|| format!("non-UTF-8 device path {path:?} cannot be sent to a live owner"))
}

fn device_destination_arg(path: &Path) -> Result<LivePoolAdminArg, String> {
    if path.is_absolute() {
        return device_path_arg(path);
    }
    // The owner opens new media. Anchor it here without looking up the
    // destination or changing existing-member locator selectors.
    let caller = std::env::current_dir()
        .map_err(|error| format!("resolve relative device destination {path:?}: {error}"))?;
    device_path_arg(&caller.join(path))
}

fn device_path_arg_or_exit(
    arg: Result<LivePoolAdminArg, String>,
    operation: &str,
    pool: &str,
    json: bool,
) -> LivePoolAdminArg {
    arg.unwrap_or_else(|error| exit_device_error(operation, pool, json, error))
}

fn exit_device_error(operation: &str, pool: &str, json: bool, error: String) -> ! {
    if json {
        let report = serde_json::json!({
            "ok": false, "command": "device", "operation": operation,
            "pool_name": pool, "error": error,
        });
        let delivery = {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{report}").and_then(|()| stdout.flush())
        };
        if let Err(delivery_error) = delivery {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "tidefsctl device {operation}: Pool '{pool}': {error}");
            let _ = writeln!(stderr, "tidefsctl device {operation}: failed to write JSON refusal to stdout: {delivery_error}");
        }
    } else {
        eprintln!("tidefsctl device {operation}: {error}");
    }
    std::process::exit(1);
}

fn route_administrative_state(
    operation: &'static str,
    pool_name: &str,
    device_guid: String,
    json: bool,
) {
    super::live_owner::route_unique_reachable_owner_with_format_and_args(
        "device",
        operation,
        pool_name,
        json,
        super::live_owner::live_admin_args([(
            "device_guid",
            tidefs_vfs_engine::LivePoolAdminArg::String(device_guid),
        )]),
    );
}

fn handle_remove(
    pool_name: &str,
    device_path: &PathBuf,
    backing_dir: Option<&PathBuf>,
    surviving_dirs: &[PathBuf],
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let online_refusal = online_device_removal_refusal(pool_name, device_path);

    if let Some(backing_dir) = backing_dir {
        return Err(format!(
            "offline device removal through --backing-dir {} is retired; \
             {online_refusal}",
            backing_dir.display(),
        )
        .into());
    }

    if let Some(surviving_dir) = surviving_dirs.first() {
        return Err(format!(
            "offline device removal through --surviving-dirs {} is retired; \
             {online_refusal}",
            surviving_dir.display()
        )
        .into());
    }

    super::live_owner::route_if_owner_exists_with_format_and_args(
        "device",
        "remove",
        pool_name,
        json,
        super::live_owner::live_admin_args([
            ("device_path", device_path_arg(device_path)?),
            ("force", tidefs_vfs_engine::LivePoolAdminArg::Bool(false)),
        ]),
    );

    Err(online_refusal.into())
}

fn online_device_removal_refusal(pool_name: &str, device_path: &PathBuf) -> String {
    format!(
        "online device removal for pool '{pool_name}' device '{}' requires a reachable live owner; none was found, so no device state was changed. Retry while the pool is mounted. Device removal does not establish secure erase, media-remanence, or decommissioning guarantees.",
        device_path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_without_live_owner_refuses_without_mutation() {
        let result = handle_remove("testpool", &PathBuf::from("/dev/disk0"), None, &[], false);

        assert!(result.is_err(), "online removal requires a live owner");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("requires a reachable live owner")
                && msg.contains("none was found")
                && msg.contains("no device state was changed")
                && msg.contains("Retry while the pool is mounted")
                && msg.contains("does not establish secure erase")
                && msg.contains("media-remanence")
                && msg.contains("decommissioning guarantees"),
            "expected unavailable-owner refusal, got {msg}"
        );
    }

    #[test]
    fn removal_with_offline_backing_dir_fails_before_store_open() {
        let dir = tempfile::tempdir().unwrap();
        let target_dir = dir.path().join("missing-target");

        let result = handle_remove(
            "testpool",
            &PathBuf::from("/dev/disk0"),
            Some(&target_dir),
            &[],
            false,
        );

        assert!(result.is_err(), "offline target store must fail closed");
        assert!(
            !target_dir.exists(),
            "retired offline removal must not create or open target stores"
        );
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("offline device removal through --backing-dir"),
            "unexpected error: {msg}"
        );
        assert!(
            msg.contains("requires a reachable live owner")
                && msg.contains("no device state was changed"),
            "retired mode must report the shared no-mutation boundary: {msg}"
        );
    }

    #[test]
    fn removal_with_surviving_dirs_fails_before_store_open() {
        let dir = tempfile::tempdir().unwrap();
        let surviving_dir = dir.path().join("missing-survivor");

        let result = handle_remove(
            "testpool",
            &PathBuf::from("/dev/disk0"),
            None,
            std::slice::from_ref(&surviving_dir),
            false,
        );

        assert!(result.is_err(), "offline survivor store must fail closed");
        assert!(
            !surviving_dir.exists(),
            "retired offline removal must not create or open survivor stores"
        );
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("offline device removal through --surviving-dirs"),
            "unexpected error: {msg}"
        );
        assert!(
            msg.contains("requires a reachable live owner")
                && msg.contains("no device state was changed"),
            "retired mode must report the shared no-mutation boundary: {msg}"
        );
    }
}
