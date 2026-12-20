// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Imported-pool live-owner routing helpers.
//!
//! A pool name is an identity for state already owned by a runtime, not a
//! filesystem path. Explicit storage arguments are not override handles once
//! a kernel, FUSE, or ublk runtime owns the imported pool. The live owner
//! interface is the reachable kernel/daemon endpoint, not a stale runtime
//! manifest file. Cached ACTIVE label state is not the live interface either,
//! but it is enough evidence to fail closed until an owner handles the request
//! or the operator enters a recovery path that creates/cleans that owner state.

use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, Instant};

use tidefs_posix_filesystem_adapter_daemon::live_owner::MAX_LIVE_OWNER_MANIFEST_BYTES;
use tidefs_vfs_engine::{
    LivePoolAdminArg, LivePoolAdminArgs, LivePoolAdminCommand, LivePoolAdminError,
    LivePoolAdminErrorKind, LivePoolAdminOutput, LivePoolAdminRequest, LivePoolAdminResponse,
    LivePoolAdminResponseBody, MAX_LIVE_POOL_ADMIN_REQUEST_BYTES,
};

#[derive(Debug, Clone)]
pub(crate) struct LivePoolRoute<'a> {
    pub(crate) command: &'a str,
    pub(crate) operation: &'a str,
    pub(crate) pool: &'a str,
    pub(crate) pool_uuid: Option<[u8; 16]>,
    pub(crate) json: bool,
    pub(crate) args: LivePoolAdminArgs,
}

pub(crate) trait LivePoolOwnerClient {
    fn route_live_pool(self, route: LivePoolRoute<'_>) -> !;
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct ImportedBackingDirOwner {
    pub(crate) pool: String,
    pub(crate) pool_uuid: [u8; 16],
    pub(crate) reachable: bool,
}

impl ImportedBackingDirOwner {
    pub(crate) fn pool_uuid_hex(&self) -> String {
        hex_uuid(&self.pool_uuid)
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum ImportedBackingDirDecision {
    Exact(ImportedBackingDirOwner),
    Foreign(ImportedBackingDirOwner),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MissingLivePoolOwnerClient;

impl LivePoolOwnerClient for MissingLivePoolOwnerClient {
    fn route_live_pool(self, route: LivePoolRoute<'_>) -> ! {
        match send_live_owner_request(&route) {
            Ok(exit_code) => process::exit(exit_code),
            Err(LiveOwnerRequestError::Unavailable(err)) => exit_unavailable(route, &err),
            Err(LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            }) => exit_owner_error(route, exit_code, &message, detail.as_ref()),
        }
    }
}

#[derive(Debug)]
enum LiveOwnerRequestError {
    Unavailable(String),
    Owner {
        exit_code: i32,
        message: String,
        detail: Option<serde_json::Value>,
    },
}

#[derive(Debug)]
enum NamedOwnerLookupError {
    Unavailable(String),
    Ambiguous(Vec<[u8; 16]>),
}

/// Resolve a name-only operator request to one reachable Pool UUID before
/// selecting an owner endpoint or constructing the request.
///
/// This is for live-owner-only operations whose CLI has no device argument.
/// When two reachable owners publish the same name, ambiguity fails closed.
/// Once a unique UUID is established, the ordinary exact-UUID route revalidates
/// both the selected manifest and the daemon request.
pub(crate) fn route_unique_reachable_owner_with_format_and_args(
    command: &str,
    operation: &str,
    pool: &str,
    json: bool,
    args: LivePoolAdminArgs,
) -> ! {
    let pool_uuid = match unique_reachable_owner_uuid_by_pool_at(&pool_runtime_root(), pool) {
        Ok(pool_uuid) => pool_uuid,
        Err(NamedOwnerLookupError::Unavailable(message)) => exit_unavailable(
            LivePoolRoute {
                command,
                operation,
                pool,
                pool_uuid: None,
                json,
                args,
            },
            &message,
        ),
        Err(NamedOwnerLookupError::Ambiguous(pool_uuids)) => {
            exit_ambiguous_live_owner(command, operation, pool, json, &pool_uuids)
        }
    };
    route_imported_with_format_and_args(command, operation, pool, pool_uuid, json, args)
}

pub(crate) fn route_with_args(
    command: &str,
    operation: &str,
    pool: &str,
    args: LivePoolAdminArgs,
) -> ! {
    route_with_format_and_args(command, operation, pool, false, args)
}

pub(crate) fn route_with_format_and_args(
    command: &str,
    operation: &str,
    pool: &str,
    json: bool,
    args: LivePoolAdminArgs,
) -> ! {
    MissingLivePoolOwnerClient.route_live_pool(LivePoolRoute {
        command,
        operation,
        pool,
        pool_uuid: None,
        json,
        args,
    })
}

pub(crate) fn route_if_owner_exists_with_format_and_args(
    command: &str,
    operation: &str,
    pool: &str,
    json: bool,
    args: LivePoolAdminArgs,
) {
    let root = pool_runtime_root();
    if named_owner_reachable_or_exit(&root, command, operation, pool, json) {
        route_unique_reachable_owner_with_format_and_args(command, operation, pool, json, args);
    }
    if owner_record_cached_by_pool_at(&root, pool) {
        refuse_cached_without_owner(command, operation, pool, None, json);
    }
}

pub(crate) fn route_if_owner_exists_for_pool_backing_dir_with_args(
    command: &str,
    operation: &str,
    pool: &str,
    backing_dir: &Path,
    args: LivePoolAdminArgs,
) {
    let root = pool_runtime_root();
    match imported_backing_dir_decision_at(&root, pool, backing_dir) {
        Some(ImportedBackingDirDecision::Exact(owner)) if owner.reachable => {
            route_imported_with_format_and_args(
                command,
                operation,
                pool,
                owner.pool_uuid,
                false,
                args,
            );
        }
        Some(ImportedBackingDirDecision::Exact(owner)) => {
            refuse_cached_without_owner(command, operation, pool, Some(owner.pool_uuid), false);
        }
        Some(ImportedBackingDirDecision::Foreign(owner)) => {
            refuse_foreign_imported_backing_dir(command, operation, pool, backing_dir, &owner);
        }
        None => {}
    }
}

pub(crate) fn route_if_owner_exists_for_backing_dir_with_args(
    command: &str,
    operation: &str,
    backing_dir: &Path,
    args: LivePoolAdminArgs,
) {
    let root = pool_runtime_root();
    match imported_owner_by_backing_dir_at(&root, backing_dir) {
        Some(owner) if owner.reachable => {
            route_imported_with_format_and_args(
                command,
                operation,
                &owner.pool,
                owner.pool_uuid,
                false,
                args,
            );
        }
        Some(owner) => {
            refuse_cached_without_owner(
                command,
                operation,
                &owner.pool,
                Some(owner.pool_uuid),
                false,
            );
        }
        None => {}
    }
}

pub(crate) fn route_or_refuse_active_for_uuid_with_args(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: [u8; 16],
    active_label: bool,
    args: LivePoolAdminArgs,
) {
    route_or_refuse_active_for_uuid_with_format_and_args(
        command,
        operation,
        pool,
        pool_uuid,
        active_label,
        false,
        args,
    );
}

pub(crate) fn route_or_refuse_active_for_uuid_with_format_and_args(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: [u8; 16],
    active_label: bool,
    json: bool,
    args: LivePoolAdminArgs,
) {
    route_or_refuse_active_for_uuid_with_lazy_args(
        command, operation, pool, pool_uuid, active_label, json, || args,
    );
}

/// Construct live-only arguments only when a live owner will be called.
pub(crate) fn route_or_refuse_active_for_uuid_with_lazy_args(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: [u8; 16],
    active_label: bool,
    json: bool,
    args: impl FnOnce() -> LivePoolAdminArgs,
) {
    let root = pool_runtime_root();
    if owner_reachable_or_exit(command, operation, pool, pool_uuid, json) {
        route_imported_with_format_and_args(command, operation, pool, pool_uuid, json, args());
    }
    if owner_record_cached_for_uuid_at(&root, pool, &pool_uuid) {
        refuse_cached_without_owner(command, operation, pool, Some(pool_uuid), json);
    }
    if active_label {
        refuse_active_without_owner(command, operation, pool, pool_uuid, json);
    }
}

/// Route to a reachable owner, and refuse a busy matching owner without importing.
///
/// A cached owner record or `ACTIVE` device label is not import ownership.
/// When no endpoint is reachable, the caller must proceed to `pool_import` so
/// its exclusive lock can either establish ownership or reject a live owner.
#[cfg(feature = "block-volume")]
pub(crate) fn route_reachable_owner_for_uuid_with_format_and_args(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: [u8; 16],
    json: bool,
    args: LivePoolAdminArgs,
) {
    if owner_reachable_or_exit(command, operation, pool, pool_uuid, json) {
        route_imported_with_format_and_args(command, operation, pool, pool_uuid, json, args);
    }
}

/// Return false only on the ordinary unreachable path, never on a full queue.
pub(crate) fn owner_reachable_or_exit(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: [u8; 16],
    json: bool,
) -> bool {
    owner_interface_reachable_for_uuid_at(&pool_runtime_root(), pool, &pool_uuid).unwrap_or_else(
        |error| {
            exit_unavailable(
                LivePoolRoute {
                    command,
                    operation,
                    pool,
                    pool_uuid: Some(pool_uuid),
                    json,
                    args: LivePoolAdminArgs::default(),
                },
                &request_error_message(error),
            )
        },
    )
}

pub(crate) fn route_imported_with_format_and_args(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: [u8; 16],
    json: bool,
    args: LivePoolAdminArgs,
) -> ! {
    MissingLivePoolOwnerClient.route_live_pool(LivePoolRoute {
        command,
        operation,
        pool,
        pool_uuid: Some(pool_uuid),
        json,
        args,
    })
}

pub(crate) fn live_admin_args(
    entries: impl IntoIterator<Item = (&'static str, LivePoolAdminArg)>,
) -> LivePoolAdminArgs {
    LivePoolAdminArgs(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

pub(crate) fn live_admin_optional_string(value: Option<String>) -> LivePoolAdminArg {
    value
        .map(LivePoolAdminArg::String)
        .unwrap_or(LivePoolAdminArg::Null)
}

pub(crate) fn live_admin_optional_u64(value: Option<u64>) -> LivePoolAdminArg {
    value
        .map(LivePoolAdminArg::U64)
        .unwrap_or(LivePoolAdminArg::Null)
}

#[cfg(feature = "cluster")]
pub(crate) fn refuse_unavailable_cluster_status(pool: &str, json: bool) -> ! {
    if !named_owner_reachable_or_exit(&pool_runtime_root(), "cluster", "status", pool, json) {
        refuse_no_live_status_evidence("cluster", "status", pool, json);
    }
    // Reachability is not evidence that the protocol supports cluster status.
    let source = super::classification::StatusSource::UnsupportedOrOffline.label();
    let error = "this CLI cannot request live cluster status; the live-owner protocol does not support it";
    if json {
        let out = serde_json::json!({
            "ok": false,
            "command": "cluster",
            "operation": "status",
            "pool_name": pool,
            "owner_required": true,
            "kind": "unsupported_command",
            "source_classification": source,
            "source:status": source,
            "error": error,
        });
        write_live_owner_routing_refusal("cluster", "status", format_args!("{out}"));
    } else {
        eprintln!("tidefsctl cluster status: [{source}] pool '{pool}': {error}");
    }
    process::exit(1);
}

pub(crate) fn route_unique_device_status(pool: &str, json: bool) -> ! {
    // Keep the source-classified no-owner diagnostic for device status.
    if !named_owner_reachable_or_exit(&pool_runtime_root(), "device", "status", pool, json) {
        refuse_no_live_status_evidence("device", "status", pool, json);
    }
    route_unique_reachable_owner_with_format_and_args(
        "device", "status", pool, json, LivePoolAdminArgs::default(),
    )
}

/// Refuse a cluster or device status request with a source-classified
/// message that states no live status evidence was obtained. Cached
/// metadata is identified as non-authoritative.
fn refuse_no_live_status_evidence(
    command: &str,
    operation: &str,
    pool: &str,
    json: bool,
) -> ! {
    if json {
        let out = no_live_status_refusal_json(command, operation, pool);
        write_live_owner_routing_refusal(command, operation, format_args!("{out:#}"));
    } else {
        for line in no_live_status_refusal_lines(command, operation, pool) {
            eprintln!("{line}");
        }
    }
    process::exit(1);
}

fn no_live_status_refusal_json(command: &str, operation: &str, pool: &str) -> serde_json::Value {
    let unavailable = super::classification::StatusSource::UnavailableLiveOwner.label();
    let unsupported = super::classification::StatusSource::UnsupportedLocalMode.label();
    serde_json::json!({
        "ok": false,
        "command": command,
        "operation": operation,
        "pool_name": pool,
        "source_classification": unavailable,
        "source:status": unavailable,
        "local_mode_classification": unsupported,
        "error": "no live status evidence obtained; cached local metadata is non-authoritative for live cluster/device state",
        "recovery": "start or repair the kernel UAPI or userspace daemon that owns this pool; do not treat cached metadata as live truth",
    })
}

fn no_live_status_refusal_lines(command: &str, operation: &str, pool: &str) -> Vec<String> {
    vec![
        format!("tidefsctl {command} {operation}: no live status evidence obtained for pool '{pool}'"),
        format!(
            "tidefsctl {command} {operation}: [{}] no reachable live owner",
            super::classification::StatusSource::UnavailableLiveOwner.label()
        ),
        format!(
            "tidefsctl {command} {operation}: [{}] local/offline status mode is unsupported for live cluster/device state",
            super::classification::StatusSource::UnsupportedLocalMode.label()
        ),
        format!(
            "tidefsctl {command} {operation}: cached local metadata, command-line parse results, and static configuration are non-authoritative for live cluster/device state"
        ),
        format!(
            "tidefsctl {command} {operation}: refusing to present cached data as live status truth"
        ),
    ]
}
fn refuse_active_without_owner(
    command: &str,
    operation: &str,
    pool: &str,

    pool_uuid: [u8; 16],
    json: bool,
) -> ! {
    let pool_uuid_hex = hex_uuid(&pool_uuid);
    if json {
        let out = serde_json::json!({
            "ok": false,
            "command": command,
            "operation": operation,
            "pool_name": pool,
            "pool_uuid": pool_uuid_hex,
            "state": "ACTIVE",
            "owner_required": true,
            "source:status": super::classification::StatusSource::UnsupportedOrOffline.label(),
            "error": "devices identify an imported pool but no live owner interface is reachable",
            "recovery": "repair or restart the kernel UAPI or userspace daemon owner before operating on live state; do not open cached imported-pool state directly",
        });
        write_live_owner_routing_refusal(command, operation, format_args!("{out:#}"));
    } else {
        eprintln!(
            "tidefsctl {command} {operation}: devices identify imported pool '{pool}' uuid {pool_uuid_hex}, but no live owner interface is reachable"
        );
        eprintln!(
            "tidefsctl {command} {operation}: [source:unsupported-or-offline] no reachable live owner; device labels report ACTIVE state"
        );
        eprintln!(
            "tidefsctl {command} {operation}: imported pool state is cached and must be owned by the kernel UAPI or userspace daemon"
        );
        eprintln!(
            "tidefsctl {command} {operation}: refusing direct device access; repair or restart the owner before live-state operations"
        );
    }
    process::exit(1);
}

fn refuse_cached_without_owner(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: Option<[u8; 16]>,
    json: bool,
) -> ! {
    if json {
        let out = cached_without_owner_json(command, operation, pool, pool_uuid);
        write_live_owner_routing_refusal(command, operation, format_args!("{out:#}"));
    } else {
        for line in cached_without_owner_lines(command, operation, pool, pool_uuid) {
            eprintln!("{line}");
        }
    }
    process::exit(1);
}

fn cached_without_owner_json(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: Option<[u8; 16]>,
) -> serde_json::Value {
    let mut out = serde_json::json!({
        "ok": false,
        "command": command,
        "operation": operation,
        "pool_name": pool,
        "cached_import_state": true,
        "owner_required": true,
        "source:status": super::classification::StatusSource::CachedLocalMetadata.label(),
        "error": "cached imported-pool state exists but no live owner interface is reachable",
        "recovery": "start or repair the kernel UAPI or userspace daemon that owns this imported pool; do not open the cached state directly",
    });
    if let Some(pool_uuid) = pool_uuid {
        out["pool_uuid"] = serde_json::Value::String(hex_uuid(&pool_uuid));
    }
    out
}

fn cached_without_owner_lines(
    command: &str,
    operation: &str,
    pool: &str,
    pool_uuid: Option<[u8; 16]>,
) -> Vec<String> {
    let mut lines = vec![format!(
        "tidefsctl {command} {operation}: cached imported-pool state exists for '{pool}', but no live owner interface is reachable"
    )];
    lines.push(format!(
        "tidefsctl {command} {operation}: [source:cached-local-metadata] cached owner record exists but no reachable live owner interface"
    ));
    if let Some(pool_uuid) = pool_uuid {
        lines.push(format!(
            "tidefsctl {command} {operation}: cached pool uuid {}",
            hex_uuid(&pool_uuid)
        ));
    }
    lines.push(format!(
        "tidefsctl {command} {operation}: live state must be handled by the kernel UAPI or userspace daemon that owns the import"
    ));
    lines.push(format!(
        "tidefsctl {command} {operation}: refusing direct access to cached imported-pool state"
    ));
    lines
}

fn refuse_foreign_imported_backing_dir(
    command: &str,
    operation: &str,
    requested_pool: &str,
    backing_dir: &Path,
    owner: &ImportedBackingDirOwner,
) -> ! {
    let state = if owner.reachable {
        "reachable live owner"
    } else {
        "cached owner record"
    };
    eprintln!(
        "tidefsctl {command} {operation}: {} is imported-pool state for pool '{}' uuid {}, not requested pool '{requested_pool}' ({state})",
        backing_dir.display(),
        owner.pool,
        owner.pool_uuid_hex(),
    );
    eprintln!(
        "tidefsctl {command} {operation}: [source:cached-local-metadata] backing dir belongs to a different pool; refusing to use as exported/offline storage"
    );
    eprintln!(
        "tidefsctl {command} {operation}: live state must be handled by the kernel UAPI or userspace daemon that owns pool '{}'",
        owner.pool
    );
    eprintln!(
        "tidefsctl {command} {operation}: refusing to treat cached imported-pool state as exported/offline storage"
    );
    process::exit(1);
}

const AMBIGUOUS_OWNER_RECOVERY: &str = "use --devices to select the intended Pool if this command supports it, or retry when only one live Pool has this name";

fn ambiguous_live_owner_message(pool: &str, candidates: &[String]) -> String {
    format!(
        "ambiguous live-owner identity for pool '{pool}': distinct reachable Pool UUIDs {}; refusing name-only routing",
        candidates.join(", "),
    )
}

fn exit_ambiguous_live_owner(
    command: &str,
    operation: &str,
    pool: &str,
    json: bool,
    pool_uuids: &[[u8; 16]],
) -> ! {
    let candidates: Vec<_> = pool_uuids.iter().map(hex_uuid).collect();
    let error = ambiguous_live_owner_message(pool, &candidates);
    let recovery = AMBIGUOUS_OWNER_RECOVERY;
    if json {
        let out = serde_json::json!({
            "ok": false,
            "command": command,
            "operation": operation,
            "pool_name": pool,
            "owner_required": true,
            "source:status": super::classification::StatusSource::AmbiguousLiveOwner.label(),
            "kind": "ambiguous_live_owner",
            "candidate_pool_uuids": candidates,
            "error": error,
            "recovery": recovery,
        });
        write_live_owner_routing_refusal(command, operation, format_args!("{out:#}"));
    } else {
        eprintln!("tidefsctl {command} {operation}: {error}");
        eprintln!("tidefsctl {command} {operation}: {recovery}");
    }
    process::exit(1);
}

fn exit_unavailable(route: LivePoolRoute<'_>, lookup_error: &str) -> ! {
    let command = route.command;
    let operation = route.operation;
    let pool = route.pool;
    if route.json {
        let mut out = serde_json::json!({
            "ok": false,
            "command": command,
            "operation": operation,
            "pool_name": pool,
            "owner_required": true,
            "source:status": super::classification::StatusSource::UnsupportedOrOffline.label(),
            "error": format!("cannot use a live-owner interface for imported pool '{pool}': {lookup_error}"),
            "recovery": "repair or restart the kernel UAPI or userspace daemon owner before operating on live state; do not open cached imported-pool state directly",
        });
        if let Some(pool_uuid) = route.pool_uuid {
            out["pool_uuid"] = serde_json::Value::String(hex_uuid(&pool_uuid));
        }
        write_live_owner_routing_refusal(command, operation, format_args!("{out:#}"));
        process::exit(1);
    }
    eprintln!(
        "tidefsctl {command} {operation}: cannot use a live-owner interface for imported pool '{pool}': {lookup_error}"
    );
    eprintln!(
        "tidefsctl {command} {operation}: [source:unsupported-or-offline] no reachable live owner interface"
    );
    if let Some(pool_uuid) = route.pool_uuid {
        eprintln!(
            "tidefsctl {command} {operation}: request identified pool uuid {}",
            hex_uuid(&pool_uuid)
        );
    }
    eprintln!(
        "tidefsctl {command} {operation}: cached imported-pool state is evidence, not an authority interface"
    );
    eprintln!(
        "tidefsctl {command} {operation}: live state must be requested through the kernel UAPI client in kernel mode, or the FUSE/ublk daemon owner in userspace mode"
    );
    eprintln!(
        "tidefsctl {command} {operation}: use explicit --devices only for offline, discovery, owner-creating import-and-mount, or not-yet-imported pool media"
    );
    process::exit(1);
}

fn write_live_owner_routing_refusal(command: &str, operation: &str, refusal: std::fmt::Arguments<'_>) {
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{refusal}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "tidefsctl {command} {operation}: failed to write live owner routing refusal to stdout: {error}");
        let _ = writeln!(stderr, "{refusal}");
    }
}

fn exit_owner_error(
    route: LivePoolRoute<'_>,
    exit_code: i32,
    message: &str,
    detail: Option<&serde_json::Value>,
) -> ! {
    let command = route.command;
    let operation = route.operation;
    let pool = route.pool;
    if route.json {
        let mut out = detail.map_or_else(
            || {
                serde_json::json!({
                    "ok": false,
                    "command": command,
                    "operation": operation,
                    "pool_name": pool,
                    "owner_required": true,
                    "error": message,
                    "recovery": "use the live owner response as authoritative; tidefsctl will not fall back to direct device access for imported pool state",
                })
            },
            |detail| live_owner_error_detail_json(&route, message, detail),
        );
        if let Some(pool_uuid) = route.pool_uuid {
            out["pool_uuid"] = serde_json::Value::String(hex_uuid(&pool_uuid));
        }
        annotate_live_owner_status_refusal_json(&route, detail, &mut out);
        if is_direct_status_route(&route) {
            write_live_report_json_or_exit(&route, &out, "status", Some(message));
        } else if (command, operation) == ("block", "local-packs") {
            write_live_report_json_or_exit(&route, &out, "local-pack refusal", Some(message));
        } else if is_property_read_route(&route) {
            write_live_report_json_or_exit(&route, &out, "property", Some(message));
        } else if is_scoped_inventory_route(&route) {
            write_live_report_json_or_exit(&route, &out, "inventory", Some(message));
        } else if matches!((command, operation), ("pool", "import" | "export" | "destroy")) {
            write_live_pool_lifecycle_json_or_exit(&route, &out, message);
        } else if is_filesystem_carrier_route(&route) {
            let target = filesystem_carrier_target(&route);
            let outcome = format!("filesystem '{target}': {message}");
            write_live_report_json_or_exit(&route, &out, &format!("filesystem {operation}"), Some(&outcome));
        } else if is_scrub_route(&route) {
            write_live_report_json_or_exit(&route, &out, "scrub", Some(message));
        } else if is_pool_check_route(&route) {
            write_live_report_json_or_exit(&route, &out, operation, Some(message));
        } else if is_device_state_route(&route) {
            write_live_report_json_or_exit(&route, &out, "device state", Some(message));
        } else if let Some(subject) = live_device_topology_subject(&route) {
            write_live_report_json_or_exit(&route, &out, subject, Some(message));
        } else if (command, operation) == ("dataset", "destroy") {
            let target = match route.args.0.get("target") {
                Some(LivePoolAdminArg::String(target)) => target.as_str(),
                _ => pool,
            };
            let outcome = format!("dataset '{target}': {message}");
            write_live_report_json_or_exit(&route, &out, "dataset destroy", Some(&outcome));
        } else if is_dataset_create_or_resize_route(&route) {
            write_live_report_json_or_exit(&route, &out, "dataset", Some(message));
        } else if is_dataset_set_route(&route) {
            write_live_report_json_or_exit(&route, &out, "property update", Some(message));
        } else {
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
        }
        process::exit(if exit_code == 0 { 1 } else { exit_code });
    }
    for line in live_owner_status_refusal_human_lines(&route, detail) {
        eprintln!("{line}");
    }
    eprintln!(
        "tidefsctl {command} {operation}: live owner for imported pool '{pool}' refused request: {message}"
    );
    eprintln!(
        "tidefsctl {command} {operation}: refusing to fall back to direct device access for imported pool state"
    );
    process::exit(if exit_code == 0 { 1 } else { exit_code });
}

fn write_live_report_json(value: &serde_json::Value) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{value:#}").and_then(|()| stdout.flush())
}

fn write_live_report_json_or_exit(
    route: &LivePoolRoute<'_>,
    value: &serde_json::Value,
    report: &str,
    outcome: Option<&str>,
) {
    if let Err(error) = write_live_report_json(value) {
        let command = route.command;
        let operation = route.operation;
        eprintln!("tidefsctl {command} {operation}: failed to write live {report} JSON to stdout: {error}");
        if let Some(message) = outcome {
            eprintln!("tidefsctl {command} {operation}: {message}");
        }
        process::exit(1);
    }
}

fn deliver_live_scrub_json(route: &LivePoolRoute<'_>, report: &serde_json::Value, exit_code: i32) -> i32 {
    if let Err(error) = write_live_report_json(report) {
        let mut stderr = io::stderr().lock();
        let command = route.command;
        let _ = writeln!(stderr, "tidefsctl {command} scrub: failed to write live scrub JSON to stdout: {error}");
        let _ = writeln!(stderr, "{report}");
        return 1;
    }
    exit_code
}

fn write_live_pool_lifecycle_json_or_exit(
    route: &LivePoolRoute<'_>,
    value: &serde_json::Value,
    outcome: &str,
) {
    let pool = route.pool;
    let context = match route.pool_uuid {
        Some(uuid) => format!("Pool '{pool}' ({}): {outcome}", hex_uuid(&uuid)),
        None => format!("Pool '{pool}': {outcome}"),
    };
    let report = format!("Pool {}", route.operation);
    write_live_report_json_or_exit(route, value, &report, Some(&context));
}

fn write_live_pool_lifecycle_text_or_exit(
    route: &LivePoolRoute<'_>,
    report: std::fmt::Arguments<'_>,
    outcome: impl FnOnce() -> String,
) {
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{report}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let mut stderr = io::stderr().lock();
        let operation = route.operation;
        let pool = route.pool;
        let uuid = hex_uuid(&route.pool_uuid.expect("validated Pool UUID"));
        let _ = writeln!(stderr, "tidefsctl pool {operation}: failed to write live Pool {operation} text to stdout: {error}");
        let _ = writeln!(stderr, "tidefsctl pool {operation}: Pool {pool:?} ({uuid}): {}", outcome());
        process::exit(1);
    }
}

fn live_owner_error_detail_json(
    route: &LivePoolRoute<'_>,
    message: &str,
    detail: &serde_json::Value,
) -> serde_json::Value {
    let mut out = match detail {
        serde_json::Value::Object(_) => detail.clone(),
        other => serde_json::json!({
            "detail": other,
        }),
    };
    let Some(object) = out.as_object_mut() else {
        return serde_json::json!({
            "ok": false,
            "command": route.command,
            "operation": route.operation,
            "pool_name": route.pool,
            "owner_required": true,
            "error": message,
            "detail": detail,
        });
    };
    object.insert("ok".to_string(), serde_json::Value::Bool(false));
    object
        .entry("command".to_string())
        .or_insert_with(|| serde_json::Value::String(route.command.to_string()));
    object
        .entry("operation".to_string())
        .or_insert_with(|| serde_json::Value::String(route.operation.to_string()));
    object
        .entry("pool_name".to_string())
        .or_insert_with(|| serde_json::Value::String(route.pool.to_string()));
    object
        .entry("owner_required".to_string())
        .or_insert(serde_json::Value::Bool(true));
    object
        .entry("error".to_string())
        .or_insert_with(|| serde_json::Value::String(message.to_string()));
    out
}

fn send_live_owner_request(route: &LivePoolRoute<'_>) -> Result<i32, LiveOwnerRequestError> {
    send_live_owner_request_at(&pool_runtime_root(), route)
}

fn send_live_owner_request_at(
    root: &Path,
    route: &LivePoolRoute<'_>,
) -> Result<i32, LiveOwnerRequestError> {
    let response = request_from_live_owner(root, route, live_owner_request(route)?)?;
    print_live_owner_response(response, route)
}

fn request_from_live_owner(
    root: &Path,
    route: &LivePoolRoute<'_>,
    request: LivePoolAdminRequest,
) -> Result<LivePoolAdminResponse, LiveOwnerRequestError> {
    let manifest = find_live_owner_manifest_at(root, route)?;
    let socket_path = manifest_socket_endpoint(&manifest, route)?;
    let exact = route.pool_uuid.is_some();
    let stream = if exact {
        try_connect_owner_socket(&socket_path)
    } else {
        UnixStream::connect(&socket_path)
    }
    .map_err(|err| {
        if exact && err.kind() == io::ErrorKind::WouldBlock {
            owner_queue_full(&socket_path)
        } else {
            LiveOwnerRequestError::Unavailable(format!("connect {}: {err}", socket_path.display()))
        }
    })?;
    match request.command {
        LivePoolAdminCommand::PoolStatus | LivePoolAdminCommand::DeviceStatus => {
            exchange_live_owner_readout(stream, &request, "status")
        }
        LivePoolAdminCommand::DatasetList => {
            exchange_live_owner_readout(stream, &request, "inventory")
        }
        LivePoolAdminCommand::SnapshotList => {
            exchange_live_owner_readout(stream, &request, "snapshot list")
        }
        LivePoolAdminCommand::SnapshotHolds => {
            exchange_live_owner_readout(stream, &request, "snapshot holds")
        }
        LivePoolAdminCommand::PoolGet
        | LivePoolAdminCommand::PoolListProps
        | LivePoolAdminCommand::DatasetGet
        | LivePoolAdminCommand::DatasetListProps
        | LivePoolAdminCommand::SnapshotGet
        | LivePoolAdminCommand::DeviceGet => {
            exchange_live_owner_readout(stream, &request, "property")
        }
        _ => exchange_live_owner_request(stream, &request),
    }
}

pub(crate) fn watch_cache_activity(
    pool: &str,
    args: LivePoolAdminArgs,
    interval_ms: u64,
) -> Result<(), String> {
    let root = pool_runtime_root();
    let uuid =
        unique_reachable_owner_uuid_by_pool_at(&root, pool).map_err(|error| match error {
            NamedOwnerLookupError::Unavailable(message) => message,
            NamedOwnerLookupError::Ambiguous(uuids) => {
                let candidates: Vec<_> = uuids.iter().map(hex_uuid).collect();
                ambiguous_live_owner_message(pool, &candidates)
            }
        })?;
    let route = LivePoolRoute {
        command: "pool",
        operation: "status",
        pool,
        pool_uuid: Some(uuid),
        json: true,
        args,
    };
    let manifest = find_live_owner_manifest_at(&root, &route).map_err(request_error_message)?;
    let socket = manifest_socket_endpoint(&manifest, &route).map_err(request_error_message)?;
    let request = live_owner_request(&route).map_err(request_error_message)?;
    let interval = Duration::from_millis(interval_ms);
    // Busy polls can span an export and reimport before the first reply.
    // Older manifests without an ID still pin the first validated sample.
    let mut import = manifest["cache_import_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let mut skipped_owner_busy = 0u64;
    // Only Linux currently classifies a full owner listener as a skipped poll.
    #[cfg(target_os = "linux")]
    let mut skipped_queue_full = 0u64;
    #[cfg(not(target_os = "linux"))]
    let skipped_queue_full = 0u64;
    let mut out = io::stdout().lock();
    #[cfg(target_os = "linux")]
    let pipe = rustix::fs::fstat(&out).is_ok_and(|stat| {
        rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Fifo
    });
    #[cfg(not(target_os = "linux"))]
    let pipe = false;
    let origin = Instant::now();
    loop {
        let started = Instant::now();
        // Reuse discovery, not the stream. Each readout keeps the ordinary
        // deadline and exact Pool UUID check at the owner.
        let sample = match try_connect_owner_socket(&socket) {
            Ok(stream) => {
                let reply = exchange_live_owner_readout(stream, &request, "status")
                    .map_err(request_error_message)?;
                let sample = cache_watch_sample(reply, &route, &mut import)?;
                if sample.is_none() {
                    skipped_owner_busy = skipped_owner_busy.saturating_add(1);
                }
                sample
            }
            // A full Linux listener queue refused this poll before it reached
            // the owner. Keep its discovery and import pin, with no observation.
            #[cfg(target_os = "linux")]
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                skipped_queue_full = skipped_queue_full.saturating_add(1);
                None
            }
            Err(err) => return Err(format!("connect {}: {err}", socket.display())),
        };
        if let Some(mut sample) = sample {
            let received = Instant::now();
            let elapsed_ns =
                u64::try_from(received.duration_since(origin).as_nanos()).unwrap_or(u64::MAX);
            let poll_ns =
                u64::try_from(received.duration_since(started).as_nanos()).unwrap_or(u64::MAX);
            sample["cache_watch"] = serde_json::json!({
                "elapsed_ns": elapsed_ns,
                "poll_ns": poll_ns,
                "skipped_owner_busy": skipped_owner_busy,
                "skipped_queue_full": skipped_queue_full,
            });
            annotate_live_owner_status_json(&route, &mut sample);
            match writeln!(out, "{sample}").and_then(|()| out.flush()) {
                Err(err) if err.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                Err(err) => return Err(format!("write cache activity to stdout: {err}")),
                Ok(()) => (),
            }
        } else if !pipe {
            // A skipped poll has no write to detect a reader closing the pipe.
            use rustix::event::{poll, PollFd, PollFlags, Timespec};
            let mut fd = [PollFd::new(&out, PollFlags::empty())];
            let now = Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            if poll(&mut fd, Some(&now)).is_ok()
                && fd[0].revents().intersects(PollFlags::ERR | PollFlags::HUP)
            {
                return Ok(());
            }
        }
        // Do not catch up with back-to-back samples after a slow reply.
        let wait = interval
            .checked_sub(started.elapsed())
            .filter(|wait| !wait.is_zero())
            .unwrap_or(interval);
        #[cfg(target_os = "linux")]
        if pipe {
            if wait_for_cache_watch_output_close(&out, wait) {
                return Ok(());
            }
            continue;
        }
        std::thread::sleep(wait);
    }
}

#[cfg(target_os = "linux")]
fn wait_for_cache_watch_output_close(out: &io::StdoutLock<'_>, wait: Duration) -> bool {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    use rustix::io::Errno;

    let deadline = Instant::now() + wait;
    // Do not ask for writable readiness: an open output is usually writable
    // and would wake before the next poll is due. ERR/HUP need no request.
    let mut fd = [PollFd::new(out, PollFlags::empty())];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let timeout = Timespec {
            tv_sec: remaining.as_secs() as i64,
            tv_nsec: remaining.subsec_nanos().into(),
        };
        match poll(&mut fd, Some(&timeout)) {
            Ok(0) | Err(Errno::INTR) => (),
            Ok(_) if fd[0].revents().intersects(PollFlags::ERR | PollFlags::HUP) => return true,
            _ => {
                // If readiness cannot be observed, keep the cadence and let
                // the next write report any stdout error as before.
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                return false;
            }
        }
    }
}

fn cache_watch_sample(
    reply: LivePoolAdminResponse,
    route: &LivePoolRoute<'_>,
    import: &mut Option<String>,
) -> Result<Option<serde_json::Value>, String> {
    let body = match reply.body {
        LivePoolAdminResponseBody::MachineJson(body) => body,
        LivePoolAdminResponseBody::Error {
            message,
            machine_json,
        } => {
            if reply.exit_code == 1
                && matches!(
                    machine_json.as_deref().and_then(|json| serde_json::from_str(json).ok()),
                    Some(LivePoolAdminErrorKind::OwnerBusy { command, operation, retryable: true })
                        if command == route.command && operation == route.operation
                )
            {
                // A refusal is a gap, not an observation of the import or its counters.
                return Ok(None);
            }
            return Err(message);
        }
        _ => return Err("expected a live cache activity report".into()),
    };
    let sample = parse_live_owner_machine_json(&body).map_err(request_error_message)?;
    if reply.exit_code != 0
        || !reply_confirms_pool(&sample, route)
        || sample["cache_only"].as_bool() != Some(true)
        || sample["activity_only"].as_bool() != Some(true)
    {
        return Err(
            "live reply did not confirm the requested Pool and cache activity report".into(),
        );
    }
    let id = sample["mounted_read_cache"]["import_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("live cache activity report lacks an import ID")?;
    match import {
        Some(first) if first != id => {
            return Err("live Pool cache import changed; restart the watch".into())
        }
        None => *import = Some(id.to_owned()),
        _ => (),
    }
    Ok(Some(sample))
}

#[cfg(target_os = "linux")]
pub(crate) fn request_live_snapshot_spool(pool: &str, args: LivePoolAdminArgs) -> Result<(), String> {
    let root = pool_runtime_root();
    let uuid = unique_reachable_owner_uuid_by_pool_at(&root, pool).map_err(|error| match error {
        NamedOwnerLookupError::Unavailable(message) => message,
        NamedOwnerLookupError::Ambiguous(uuids) => {
            let candidates: Vec<_> = uuids.iter().map(hex_uuid).collect();
            format!("{}; {AMBIGUOUS_OWNER_RECOVERY}", ambiguous_live_owner_message(pool, &candidates))
        }
    })?;
    let route = LivePoolRoute {
        command: "snapshot",
        operation: "extract",
        pool,
        pool_uuid: Some(uuid),
        json: false,
        args,
    };
    let mut request = live_owner_request(&route).map_err(request_error_message)?;
    request.output = LivePoolAdminOutput::SnapshotSpool;
    let response = request_from_live_owner(&root, &route, request).map_err(request_error_message)?;
    match response.body {
        LivePoolAdminResponseBody::Empty => Ok(()),
        LivePoolAdminResponseBody::Error { message, .. } => Err(message),
        _ => Err("live owner did not acknowledge a completed stdout spool".into()),
    }
}

const READOUT_REPLY_BUDGET: Duration = Duration::from_secs(5);

fn exchange_live_owner_readout(
    stream: UnixStream,
    request: &LivePoolAdminRequest,
    report: &str,
) -> Result<LivePoolAdminResponse, LiveOwnerRequestError> {
    let deadline = Instant::now() + READOUT_REPLY_BUDGET;
    let response = exchange_live_owner_request(DeadlineSocket { stream, deadline }, request);
    if Instant::now() >= deadline {
        return Err(LiveOwnerRequestError::Unavailable(format!(
            "live owner did not finish its {report} reply within five seconds",
        )));
    }
    response
}

/// A cached manifest locates a candidate; only its live endpoint answers an inventory query.
pub(crate) fn report_inventory(
    command: &str,
    operation: &str,
    json: bool,
    args: LivePoolAdminArgs,
) {
    let root = pool_runtime_root();
    let mut errors = Vec::new();
    let mut pools = Vec::new();
    match std::fs::read_dir(&root) {
        Ok(entries) => {
            for entry in entries {
                match entry.and_then(|entry| Ok((entry.file_type()?, entry.file_name()))) {
                    Ok((kind, name)) if kind.is_dir() => {
                        if let Some(uuid) = name.to_str().and_then(parse_hex_uuid) {
                            pools.push(uuid);
                        }
                    }
                    Ok(_) => (),
                    Err(err) => errors.push(format!("read {} entry: {err}", root.display())),
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
        Err(err) => errors.push(format!("read {}: {err}", root.display())),
    }
    pools.sort_unstable();
    pools.dedup();
    let list_pools = (command, operation) == ("pool", "list");
    let status_pools = (command, operation) == ("pool", "status");
    let owner_operation = if list_pools { "status" } else { operation };
    let owner_json = json || list_pools;
    let mut rows = Vec::new();
    let mut found = false;
    let mut text_output = Ok(());
    // Avoid serial connection deadlines without starting a thread or holding a
    // response buffer for every registered Pool. Merge in UUID order, not
    // reply order, and keep stdout outside the workers.
    const READOUTS_AT_ONCE: usize = 4;
    let readouts = pools.chunks(READOUTS_AT_ONCE).flat_map(|batch| {
        let get = |uuid| read_inventory_owner(&root, command, owner_operation, owner_json, &args, uuid);
        if let &[uuid] = batch {
            return vec![(uuid, get(uuid))];
        }
        std::thread::scope(|scope| {
            let workers: Vec<_> = batch.iter().map(|&uuid| (uuid,
                std::thread::Builder::new().spawn_scoped(scope, move || get(uuid)),
            )).collect();
            workers.into_iter().map(|(uuid, worker)| {
                let result = match worker {
                    Ok(worker) => worker.join().unwrap_or_else(|_| Err(format!(
                        "{}: inventory readout worker failed", hex_uuid(&uuid),
                    ))),
                    // If the host cannot create a thread, this slot can run on
                    // the caller without increasing the batch's concurrency.
                    Err(_) => get(uuid),
                };
                (uuid, result)
            }).collect::<Vec<_>>()
        })
    });
    for (uuid, result) in readouts {
        let (pool, response) = match result {
            Ok(Some(observation)) => observation,
            Ok(None) => continue,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let route = LivePoolRoute {
            command,
            operation: owner_operation,
            pool: &pool,
            pool_uuid: Some(uuid),
            json: owner_json,
            args: args.clone(),
        };
        let result = if response.exit_code != 0 {
            match response.body {
                LivePoolAdminResponseBody::Error { message, .. }
                | LivePoolAdminResponseBody::Text(message) => Err(message),
                _ => Err(format!("owner returned exit code {}", response.exit_code)),
            }
        } else if list_pools {
            parse_identified_status_reply(&response.body, &route).map(|_| {
                if json {
                    rows.push(serde_json::json!({"pool_name": pool, "pool_uuid": hex_uuid(&uuid)}));
                } else if text_output.is_ok() {
                    // Output failure must not stop discovery or replace an owner error.
                    text_output = (|| {
                        let mut stdout = io::stdout().lock();
                        if !found {
                            writeln!(stdout, "{:<24} POOL UUID", "NAME")?;
                        }
                        writeln!(stdout, "{pool:<24} {}", hex_uuid(&uuid))
                    })();
                }
            }).map_err(request_error_message)
        } else if json {
            append_inventory_json(&route, response.body, &mut rows)
        } else if status_pools {
            parse_identified_status_reply(&response.body, &route)
                .and_then(|value| {
                    let text = live_status_text(&value)?;
                    if text_output.is_ok() {
                        text_output = (|| {
                            let mut stdout = io::stdout().lock();
                            if found {
                                writeln!(stdout)?;
                            }
                            write_live_status_text(&mut stdout, &route, text)
                        })();
                    }
                    Ok(())
                })
                .map_err(request_error_message)
        } else {
            aggregate_dataset_inventory_text(response.body, &route).map(|report| {
                if text_output.is_ok() {
                    text_output = (|| {
                        let mut stdout = io::stdout().lock();
                        if found {
                            writeln!(stdout)?;
                        }
                        report.write_to(&mut stdout)
                    })();
                }
            })
        };
        match result {
            Ok(()) => found = true,
            Err(err) => errors.push(format!("{pool} ({}): {err}", hex_uuid(&uuid))),
        }
    }
    if json {
        let key = if command == "dataset" {
            "items"
        } else {
            "pools"
        };
        let report = serde_json::json!({"ok": errors.is_empty(), (key): rows, "errors": errors});
        let output = {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{report}").and_then(|()| stdout.flush())
        };
        if let Err(error) = output {
            eprintln!("tidefsctl {command} {operation}: failed to write live inventory JSON to stdout: {error}");
            for error in &errors {
                eprintln!("tidefsctl {command} {operation}: {error}");
            }
            process::exit(1);
        }
    } else {
        let output = text_output.and_then(|()| {
            let mut stdout = io::stdout().lock();
            if !found && errors.is_empty() {
                writeln!(stdout, "No live pools.")?;
            }
            stdout.flush()
        });
        let mut stderr = io::stderr().lock();
        if let Err(error) = &output {
            let _ = writeln!(stderr, "tidefsctl {command} {operation}: failed to write live inventory text to stdout: {error}");
        }
        for error in &errors {
            let _ = writeln!(stderr, "tidefsctl {command} {operation}: {error}");
        }
        if output.is_err() {
            process::exit(1);
        }
    }
    if !errors.is_empty() {
        process::exit(1);
    }
}

fn read_inventory_owner(
    root: &Path,
    command: &str,
    operation: &str,
    json: bool,
    args: &LivePoolAdminArgs,
    uuid: [u8; 16],
) -> Result<Option<(String, LivePoolAdminResponse)>, String> {
    let Some(manifest) = read_manifest_if_exists(&owner_manifest_path(root, &uuid))
        .map_err(request_error_message)? else {
        return Ok(None);
    };
    // The socket protocol is the userspace carrier, not a kernel UAPI client.
    if !matches!(manifest_owner_kind(&manifest), Some("fuse" | "ublk" | "daemon" | "userspace") | None) {
        return Ok(None);
    }
    let pool = manifest_pool_name(&manifest).filter(|_| manifest_uuid_matches(&manifest, &uuid))
        .ok_or_else(|| format!("invalid live-owner manifest identity for {}", hex_uuid(&uuid)))?;
    let route = LivePoolRoute { command, operation, pool, pool_uuid: Some(uuid), json, args: args.clone() };
    let result = manifest_socket_endpoint(&manifest, &route).and_then(|path| {
        match try_connect_owner_socket(&path) {
            Ok(stream) => {
                let request = live_owner_request(&route)?;
                exchange_live_owner_readout(stream, &request, "inventory").map(Some)
            }
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Err(LiveOwnerRequestError::Unavailable(format!(
                "connect {}: live owner connection queue is full; retry inventory", path.display(),
            ))),
            Err(err) => Err(LiveOwnerRequestError::Unavailable(format!("connect {}: {err}", path.display()))),
        }
    });
    result.map(|response| response.map(|reply| (pool.to_owned(), reply)))
        .map_err(|error| format!("{pool} ({}): {}", hex_uuid(&uuid), request_error_message(error)))
}

enum AggregateDatasetInventoryText {
    Lines(Vec<String>),
    Bytes(Vec<u8>),
}

impl AggregateDatasetInventoryText {
    fn write_to(self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Lines(lines) => {
                for line in lines {
                    writeln!(out, "{line}")?;
                }
                Ok(())
            }
            Self::Bytes(bytes) => out.write_all(&bytes),
        }
    }
}

fn aggregate_dataset_inventory_text(
    body: LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<AggregateDatasetInventoryText, String> {
    use AggregateDatasetInventoryText::{Bytes, Lines};
    Ok(match body {
        LivePoolAdminResponseBody::Text(text) => Lines(vec![text]),
        LivePoolAdminResponseBody::Empty => Lines(Vec::new()),
        LivePoolAdminResponseBody::MachineJson(encoded) => {
            let value = parse_live_owner_machine_json(&encoded).map_err(request_error_message)?;
            Lines(live_owner_machine_json_human_lines(route, &value))
        }
        LivePoolAdminResponseBody::BytesHex { bytes_hex, bytes: declared_bytes } => {
            Bytes(decode_live_owner_bytes(&bytes_hex, declared_bytes).map_err(request_error_message)?)
        }
        LivePoolAdminResponseBody::Error { message, machine_json } => {
            if let Some(encoded) = machine_json {
                parse_live_owner_machine_json(&encoded).map_err(request_error_message)?;
            }
            return Err(message);
        }
    })
}

fn parse_identified_status_reply(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON Pool status reply"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) {
        return Err(malformed("live status reply did not confirm the requested Pool name and UUID"));
    }
    if matches!(route.args.0.get("cache_only"), Some(LivePoolAdminArg::Bool(true)))
        && value.get("cache_only").and_then(serde_json::Value::as_bool) != Some(true)
    {
        return Err(malformed("live owner did not return the requested cache-only report"));
    }
    if matches!(route.args.0.get("activity_only"), Some(LivePoolAdminArg::Bool(true)))
        && value.get("activity_only").and_then(serde_json::Value::as_bool) != Some(true)
    {
        return Err(malformed("live owner did not return the requested cache activity-only report"));
    }
    Ok(value)
}

fn reply_confirms_pool(value: &serde_json::Value, route: &LivePoolRoute<'_>) -> bool {
    route.pool_uuid.is_some()
        && manifest_pool_name(value) == Some(route.pool)
        && manifest_pool_uuid_bytes(value) == route.pool_uuid
}

fn parse_live_dataset_inventory(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON dataset inventory"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live dataset inventory did not confirm the requested Pool name and UUID"));
    }
    let Some(items) = value["items"].as_array().filter(|_| value["ok"].as_bool() == Some(true)) else {
        return Err(malformed("live dataset inventory did not contain a successful items array"));
    };
    let requested_kind = match route.args.0.get("type") {
        Some(LivePoolAdminArg::String(kind)) => Some(kind.as_str()),
        _ => None,
    };
    let out_of_scope = || malformed("live dataset inventory contained a row outside the requested Pool or type");
    let root_id = tidefs_pool_runtime::ROOT_DATASET_ID.to_string();
    let mut paths = HashSet::new();
    let mut ids = HashSet::new();
    for row in items {
        let (Some(name), Some(path), Some(kind)) = (
            row["name"].as_str(), row["path"].as_str(), row["type"].as_str(),
        ) else { return Err(out_of_scope()); };
        let name_matches = if path.is_empty() {
            name == route.pool && kind == "filesystem"
        } else {
            name.strip_prefix(route.pool).and_then(|suffix| suffix.strip_prefix('/')) == Some(path)
        };
        if row["pool"].as_str() != Some(route.pool) || manifest_pool_uuid_bytes(row) != route.pool_uuid
            || !name_matches || !matches!(kind, "filesystem" | "volume" | "snapshot")
            || requested_kind.is_some_and(|requested| kind != requested)
        {
            return Err(out_of_scope());
        }
        let valid_id = if path.is_empty() {
            row["id"].as_str() == Some(root_id.as_str())
        } else {
            valid_live_dataset_id(&row["id"])
        };
        let Some(id) = row["id"].as_str().filter(|_| valid_id) else {
            return Err(malformed("live dataset inventory contained an invalid dataset ID"));
        };
        if !paths.insert(path) || !ids.insert(id) {
            return Err(malformed("live dataset inventory contained a duplicate dataset path or ID"));
        }
    }
    Ok(value)
}

fn append_inventory_json(
    route: &LivePoolRoute<'_>,
    body: LivePoolAdminResponseBody,
    rows: &mut Vec<serde_json::Value>,
) -> Result<(), String> {
    let mut value = if (route.command, route.operation) == ("dataset", "list") {
        parse_live_dataset_inventory(&body, route).map_err(request_error_message)?
    } else if live_owner_status_scope(route).is_some() {
        parse_identified_status_reply(&body, route).map_err(request_error_message)?
    } else {
        let LivePoolAdminResponseBody::MachineJson(body) = body else {
            return Err("unexpected owner inventory response".into());
        };
        parse_live_owner_machine_json(&body).map_err(request_error_message)?
    };
    if route.command == "dataset" {
        let items = value
            .get_mut("items")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(|| "missing items in owner dataset response".to_owned())?;
        rows.append(items);
    } else {
        annotate_live_owner_status_json(route, &mut value);
        rows.push(serde_json::json!({"pool_name": route.pool, "pool_uuid": route.pool_uuid.as_ref().map(hex_uuid), "status": value}));
    }
    Ok(())
}

/// Return the new owner's effective read-only mode only after it is ready.
pub(crate) fn launched_owner_read_only(
    pool: &str,
    uuid: [u8; 16],
    pid: u32,
    mountpoint: Option<&Path>,
    requested_read_only: bool,
    deadline: Instant,
) -> Option<bool> {
    launched_owner_read_only_at(
        &pool_runtime_root(), pool, uuid, pid, mountpoint, requested_read_only, deadline,
    )
}

fn launched_owner_read_only_at(
    root: &Path,
    pool: &str,
    uuid: [u8; 16],
    pid: u32,
    mountpoint: Option<&Path>,
    requested_read_only: bool,
    deadline: Instant,
) -> Option<bool> {
    let route = LivePoolRoute {
        command: "pool",
        operation: "status",
        pool,
        pool_uuid: Some(uuid),
        json: true,
        args: LivePoolAdminArgs::default(),
    };
    let request = || {
        let manifest = read_manifest(&owner_manifest_path(root, &uuid))?;
        let path = manifest_socket_endpoint(&manifest, &route)?;
        let stream = try_connect_owner_socket(&path)
            .map_err(|err| LiveOwnerRequestError::Unavailable(err.to_string()))?;
        exchange_live_owner_request(
            DeadlineSocket { stream, deadline },
            &live_owner_request(&route)?,
        )
    };
    let LivePoolAdminResponse { exit_code: 0, body, .. } = request().ok()? else {
        return None;
    };
    let value = parse_identified_status_reply(&body, &route).ok()?;
    let mount_matches = match (mountpoint, value.get("mountpoint")) {
        (Some(expected), Some(serde_json::Value::String(actual))) => Path::new(actual) == expected,
        (None, Some(serde_json::Value::Null)) => true,
        _ => false,
    };
    if value["pid"].as_u64() != Some(u64::from(pid))
        || value["owner_kind"].as_str() != Some("fuse")
        || !mount_matches
        || Instant::now() >= deadline
    {
        return None;
    }
    match value["access"].as_str() {
        Some("ReadOnly") => Some(true),
        Some("ReadWrite") if !requested_read_only => Some(false),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn try_connect_owner_socket(path: &Path) -> io::Result<UnixStream> {
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
    use rustix::net::{connect, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

    let address = SocketAddrUnix::new(path)?;
    let socket = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    // Let the caller handle a full listener queue, but keep the connected
    // stream's blocking read and write semantics.
    connect(&socket, &address)?;
    fcntl_setfl(&socket, fcntl_getfl(&socket)? & !OFlags::NONBLOCK)?;
    Ok(UnixStream::from(socket))
}

#[cfg(not(target_os = "linux"))]
fn try_connect_owner_socket(path: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(path)
}

// Socket timeouts are relative to each syscall. Recompute the remainder so
// partial progress cannot extend the exchange budget.
struct DeadlineSocket {
    stream: UnixStream,
    deadline: Instant,
}

impl DeadlineSocket {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "live owner exchange deadline elapsed")
            })
    }
}

impl Read for DeadlineSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf)
    }
}

impl Write for DeadlineSocket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn request_error_message(error: LiveOwnerRequestError) -> String {
    match error {
        LiveOwnerRequestError::Unavailable(message)
        | LiveOwnerRequestError::Owner { message, .. } => message,
    }
}

fn exchange_live_owner_request(
    mut stream: impl Read + Write,
    request: &LivePoolAdminRequest,
) -> Result<LivePoolAdminResponse, LiveOwnerRequestError> {
    let encoded = serde_json::to_string(request).map_err(|err| LiveOwnerRequestError::Owner {
        exit_code: 2,
        message: format!("encode live-owner request: {err}"),
        detail: None,
    })?;
    if encoded.len() >= MAX_LIVE_POOL_ADMIN_REQUEST_BYTES {
        return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(format!(
            "live-owner request exceeds {MAX_LIVE_POOL_ADMIN_REQUEST_BYTES} bytes"
        ))));
    }
    stream
        .write_all(encoded.as_bytes())
        .map_err(|err| {
            LiveOwnerRequestError::Unavailable(format!("write live-owner request: {err}"))
        })?;
    stream.write_all(b"\n").map_err(|err| {
        LiveOwnerRequestError::Unavailable(format!("finish live-owner request: {err}"))
    })?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let read = if request.output == LivePoolAdminOutput::SnapshotSpool {
        // A spool acknowledgement or error never contains file bytes.
        std::io::Read::take(reader, 64 * 1024).read_line(&mut line)
    } else {
        reader.read_line(&mut line)
    };
    read.map_err(|err| {
        LiveOwnerRequestError::Unavailable(format!("read live-owner response: {err}"))
    })?;
    if request.output == LivePoolAdminOutput::SnapshotSpool && !line.ends_with('\n') {
        return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
            "incomplete or oversized live snapshot spool reply",
        )));
    }
    if line.trim().is_empty() {
        return Err(live_admin_error_to_request_error(
            LivePoolAdminError::malformed("empty live-owner response"),
        ));
    }
    if !line.ends_with('\n') {
        return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
            "incomplete live-owner response: missing newline terminator",
        )));
    }
    let response =
        decode_live_pool_admin_response(&line).map_err(live_admin_error_to_request_error)?;
    validate_live_owner_response_envelope(&response)?;
    Ok(response)
}

fn print_live_owner_response(
    response: LivePoolAdminResponse,
    route: &LivePoolRoute<'_>,
) -> Result<i32, LiveOwnerRequestError> {
    let exit_code = response.exit_code;
    let command = route.command;
    let operation = route.operation;
    if (command, operation) == ("block", "local-packs") && exit_code == 0 {
        return deliver_local_pack_report(&response.body, route);
    }
    let snapshot_file_operation = match (command, operation) {
        ("snapshot", "extract") => true,
        ("snapshot", "send") => !matches!(route.args.0.get("target_addr"), Some(LivePoolAdminArg::String(_))),
        _ => false,
    };
    let snapshot_file_output = snapshot_file_operation
        && matches!(route.args.0.get("output"), Some(LivePoolAdminArg::String(_)));
    let block_close_prefix = match (command, operation) {
        ("volume", "detach") => Some(("Detached ", "detach confirmation")),
        ("volume" | "block", "attach") => Some(("block export stopped: ", "attach completion")),
        _ => None,
    };
    if let Some((prefix, subject)) = block_close_prefix.filter(|_| {
        !matches!(&response.body, LivePoolAdminResponseBody::Error { .. })
    }) {
        let text = named_block_close_confirmation(&response, route, prefix)?;
        let result = {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{text}").and_then(|()| stdout.flush())
        };
        if let Err(error) = result {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "tidefsctl {command} {operation}: failed to write {subject} to stdout: {error}");
            let _ = writeln!(stderr, "tidefsctl {command} {operation}: {text}");
            return Ok(1);
        }
        return Ok(exit_code);
    }
    let pool_destroy = (route.command, route.operation) == ("pool", "destroy");
    if pool_destroy && (exit_code == 0 || !matches!(&response.body, LivePoolAdminResponseBody::Error { .. })) {
        return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
            "live Pool destroy must report a refusal, not a result",
        )));
    }
    let volume_scrub_json = route.json && (route.command, route.operation) == ("volume", "scrub");
    if volume_scrub_json && !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
        let report = parse_live_volume_scrub_report(&response.body, route, exit_code == 0)?;
        return Ok(deliver_live_scrub_json(route, &report, exit_code));
    }
    let pool_scrub_json = route.json && (route.command, route.operation) == ("pool", "scrub");
    if route.json && matches!((route.command, route.operation), ("pool" | "snapshot", "scrub"))
        && !matches!(&response.body, LivePoolAdminResponseBody::Error { .. })
    {
        let malformed = |message| {
            live_admin_error_to_request_error(LivePoolAdminError::malformed(message))
        };
        let LivePoolAdminResponseBody::MachineJson(body) = &response.body else {
            return Err(malformed("expected a machine JSON scrub report"));
        };
        let value = parse_live_owner_machine_json(body)?;
        if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
            return Err(malformed(
                "live scrub report did not confirm the requested Pool name and UUID",
            ));
        }
        if route.command == "snapshot" {
            let Some(LivePoolAdminArg::String(target)) = route.args.0.get("target") else {
                return Err(malformed("missing requested snapshot target"));
            };
            let qualified = format!("{}/{target}", route.pool);
            let matches_target = match (value.get("snapshot"), value.get("target")) {
                (Some(snapshot), None) => {
                    // The filesystem report prints the root as POOL@SNAPSHOT.
                    let filesystem = target
                        .strip_prefix("root@")
                        .map(|name| format!("{}@{name}", route.pool));
                    snapshot.as_str() == Some(filesystem.as_deref().unwrap_or(&qualified))
                }
                // Volume scans and unresolved sources keep the full selector.
                (None, Some(target)) => target.as_str() == Some(qualified.as_str()),
                _ => false,
            };
            if !matches_target {
                return Err(malformed("live scrub report did not confirm the requested snapshot"));
            }
            if value["pass"].as_bool() != Some(exit_code == 0) {
                return Err(malformed("live snapshot scrub verdict did not match the exit status"));
            }
        } else {
            if value["scope"].as_str() != Some("mounted-filesystem-content")
                || value["state_source"].as_str() != Some("live-owner")
                || value["repair_attempted"].as_bool() != Some(false)
                || value["repair_writeback"].as_bool() != Some(false)
            {
                return Err(malformed("live Pool scrub report did not confirm a read-only mounted-content scan"));
            }
            if value["pass"].as_bool() != Some(exit_code == 0) {
                return Err(malformed("live Pool scrub verdict did not match the exit status"));
            }
        }
        return Ok(deliver_live_scrub_json(route, &value, exit_code));
    }
    let pool_import_or_export = matches!((route.command, route.operation), ("pool", "import" | "export"));
    if pool_import_or_export {
        if exit_code == 0 {
            if route.operation == "import" {
                print_live_import_receipt(&response.body, route)?;
            } else {
                print_live_export_receipt(&response.body, route)?;
            }
            return Ok(exit_code);
        }
        // Unlike scrub, these operations have no findings report on failure.
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(format!(
                "failed live Pool {} response must carry an error, not a report",
                route.operation,
            ))));
        }
    }
    if route.json && (route.command, route.operation) == ("pool", "integrity-check")
        && (exit_code == 0 || !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }))
    {
        let value = parse_live_integrity_report(&response.body, route, exit_code == 0)?;
        let verdict = if exit_code == 0 { "passed" } else { "reported issues" };
        let outcome = format!("Pool '{}': live integrity check {verdict}", route.pool);
        write_live_report_json_or_exit(route, &value, "integrity-check", Some(&outcome));
        return Ok(exit_code);
    }
    if route.json && (route.command, route.operation) == ("pool", "repair")
        && (exit_code == 0 || !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }))
    {
        let value = parse_live_repair_report(&response.body, route, exit_code == 0)?;
        let outcome = value["outcome"].as_str().expect("validated repair outcome");
        let reason = match outcome {
            "refused" => value["refusal"]["message"].as_str(),
            "incomplete" => value["failure"]["message"].as_str(),
            _ => None,
        };
        let mut summary = format!("Pool '{}': live repair {outcome}", route.pool);
        if let Some(reason) = reason {
            summary.push_str(": ");
            summary.push_str(reason);
        }
        write_live_report_json_or_exit(route, &value, "repair", Some(&summary));
        return Ok(exit_code);
    }
    let device_state = is_device_state_route(route);
    let device_state_json = route.json && device_state;
    if device_state_json {
        if exit_code == 0 {
            let value = parse_live_device_state_receipt(&response.body, route)?;
            let member = value["device_guid"].as_str().expect("validated member GUID");
            let state = value["operational_state"].as_str().expect("validated member state");
            let outcome = format!("Pool '{}': member {member} is {state}; transition completed", route.pool);
            write_live_report_json_or_exit(route, &value, "device state", Some(&outcome));
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live device state change must carry an error, not a receipt",
            )));
        }
    }
    let filesystem_carrier = is_filesystem_carrier_route(route);
    let filesystem_carrier_json = route.json && filesystem_carrier;
    if filesystem_carrier_json {
        if exit_code == 0 {
            let value = parse_live_filesystem_carrier_receipt(&response.body, route)?;
            let target = filesystem_carrier_target(route);
            let operation = route.operation;
            let outcome = if operation == "mount" {
                let path = value["mountpoint"].as_str().expect("validated mountpoint");
                let read_only = value["read_only"].as_bool().expect("validated access mode");
                let access = if read_only { "read-only" } else { "read-write" };
                format!("filesystem '{target}' mounted at {path} ({access})")
            } else {
                format!("filesystem '{target}' unmounted")
            };
            write_live_report_json_or_exit(route, &value, &format!("filesystem {operation}"), Some(&outcome));
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live filesystem carrier change must carry an error, not a receipt",
            )));
        }
    }
    let device_topology = live_device_topology_subject(route);
    let device_topology_json = device_topology.filter(|_| route.json);
    let device_remove_json = device_topology_json.is_some() && route.operation == "remove";
    let device_replace_json = device_topology_json.is_some() && route.operation == "replace";
    let device_rebuild_json = device_topology_json.is_some() && route.operation == "rebuild";
    if let Some(subject) = device_topology_json {
        if exit_code == 0 {
            let LivePoolAdminResponseBody::MachineJson(body) = &response.body else {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    format!("expected a machine JSON {subject} receipt"),
                )));
            };
            let value = parse_live_owner_machine_json(body)?;
            let change = if device_rebuild_json {
                validate_live_device_rebuild_report(&value, route, true)?;
                format!("missing member {} rebuilt onto {} at {}",
                    value["missing_device_guid"], value["new_device_guid"], value["new_device_path"])
            } else if device_replace_json {
                validate_live_device_replacement_report(&value, route, true)?;
                format!("member {} replaced by {}; old member may be detached",
                    value["old_device_path"], value["new_device_path"])
            } else {
                validate_live_device_removal_report(&value, route, true)?;
                format!("member {} removed", value["device_path"])
            };
            let outcome = format!("Pool '{}': {change}; topology committed", route.pool);
            write_live_report_json_or_exit(route, &value, subject, Some(&outcome));
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                format!("failed live {subject} must carry an error, not a receipt"),
            )));
        }
    }
    let snapshot_list_json = route.json && (route.command, route.operation) == ("snapshot", "list");
    if snapshot_list_json {
        if exit_code == 0 {
            let value = parse_live_snapshot_inventory(&response.body, route)?;
            write_live_report_json_or_exit(route, &value, "inventory", None);
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live snapshot list must carry an error, not inventory rows",
            )));
        }
    }
    let dataset_list_json = route.json && (route.command, route.operation) == ("dataset", "list");
    if dataset_list_json {
        if exit_code == 0 {
            let value = parse_live_dataset_inventory(&response.body, route)?;
            write_live_report_json_or_exit(route, &value, "inventory", None);
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live dataset list must carry an error, not inventory rows",
            )));
        }
    }
    let dataset_create_or_resize = is_dataset_create_or_resize_route(route);
    let dataset_write_json = route.json && dataset_create_or_resize;
    let dataset_create_json = dataset_write_json && route.operation == "create";
    let volume_resize_json = dataset_write_json && route.operation == "resize";
    if dataset_create_json || volume_resize_json {
        if exit_code == 0 {
            let (receipt, outcome) = if volume_resize_json {
                let receipt = parse_live_volume_resize_receipt(&response.body, route)?;
                let outcome = format!("volume {} resized to {} bytes", receipt["name"], receipt["size"]);
                (receipt, outcome)
            } else {
                let receipt = parse_live_dataset_creation_receipt(&response.body, route)?;
                let outcome = if receipt["type"] == "volume" {
                    format!("volume {} created with {} bytes", receipt["name"], receipt["size"])
                } else {
                    format!("filesystem {} created", receipt["name"])
                };
                (receipt, outcome)
            };
            let outcome = format!("Pool '{}': {outcome}", route.pool);
            write_live_report_json_or_exit(route, &receipt, "dataset", Some(&outcome));
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                if volume_resize_json {
                    "failed live volume resize must carry an error, not a receipt"
                } else {
                    "failed live dataset creation must carry an error, not a receipt"
                },
            )));
        }
    }
    let dataset_destroy_json = route.json && (route.command, route.operation) == ("dataset", "destroy");
    if dataset_destroy_json {
        if exit_code == 0 {
            let receipt = parse_live_dataset_destroy_receipt(&response.body, route)?;
            let kind = receipt["type"].as_str().expect("validated dataset type");
            let name = receipt["name"].as_str().expect("validated dataset name");
            let id = receipt["id"].as_str().expect("validated dataset ID");
            let target = tidefs_dataset_lifecycle::qualified_dataset_name(route.pool, name);
            let outcome = format!("{kind} '{target}' (ID {id}) logically destroyed");
            write_live_report_json_or_exit(route, &receipt, "dataset destroy", Some(&outcome));
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live dataset destroy must carry an error, not a receipt",
            )));
        }
    }
    let dataset_set = is_dataset_set_route(route);
    let dataset_set_json = route.json && dataset_set;
    if dataset_set_json {
        if exit_code == 0 {
            let receipt = parse_live_dataset_property_receipt(&response.body, route)?;
            let kind = receipt["type"].as_str().expect("validated dataset type");
            let name = receipt["name"].as_str().expect("validated dataset name");
            let property = &receipt["property"];
            let target = tidefs_dataset_lifecycle::qualified_dataset_name(route.pool, name);
            let action = if receipt["clear"] == true { "cleared" } else { "set" };
            let outcome = format!("property {property} {action} on {kind} {target:?}");
            write_live_report_json_or_exit(route, &receipt, "property update", Some(&outcome));
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live dataset set must carry an error, not a receipt",
            )));
        }
    }
    let dataset_get_json = route.json && (route.command, route.operation) == ("dataset", "get");
    if dataset_get_json {
        if exit_code == 0 {
            let value = parse_live_dataset_property_report(&response.body, route)?;
            write_live_report_json_or_exit(route, &value, "property", None);
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live dataset get must carry an error, not property values",
            )));
        }
    }
    let pool_get_json = route.json && (route.command, route.operation) == ("pool", "get");
    if pool_get_json {
        if exit_code == 0 {
            let value = parse_live_pool_property_report(&response.body, route)?;
            write_live_report_json_or_exit(route, &value, "property", None);
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live Pool get must carry an error, not property values",
            )));
        }
    }
    let device_get_json = route.json && (route.command, route.operation) == ("device", "get");
    if device_get_json {
        if exit_code == 0 {
            let value = parse_live_device_property_report(&response.body, route)?;
            write_live_report_json_or_exit(route, &value, "property", None);
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live device get must carry an error, not property values",
            )));
        }
    }
    let snapshot_get_json = route.json && (route.command, route.operation) == ("snapshot", "get");
    if snapshot_get_json {
        if exit_code == 0 {
            let value = parse_live_snapshot_property_report(&response.body, route)?;
            write_live_report_json_or_exit(route, &value, "property", None);
            return Ok(exit_code);
        }
        if !matches!(&response.body, LivePoolAdminResponseBody::Error { .. }) {
            return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                "failed live snapshot get must carry an error, not property values",
            )));
        }
    }
    let identified_status = is_direct_status_route(route);
    if identified_status && exit_code != 0
        && !matches!(&response.body, LivePoolAdminResponseBody::Error { .. })
    {
        return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
            "failed live status response must carry an error, not a report",
        )));
    }
    if exit_code == 0 && identified_status {
        let mut value = parse_identified_status_reply(&response.body, route)?;
        if route.json {
            annotate_live_owner_status_json(route, &mut value);
            write_live_report_json_or_exit(route, &value, "status", None);
        } else {
            let text = live_status_text(&value)?;
            let delivery = (|| {
                let mut stdout = io::stdout().lock();
                write_live_status_text(&mut stdout, route, text)?;
                stdout.flush()
            })();
            if let Err(error) = delivery {
                let _ = writeln!(io::stderr().lock(),
                    "tidefsctl {} status: failed to write live status text to stdout: {error}", route.command);
                return Ok(1);
            }
        }
        return Ok(exit_code);
    }
    match response.body {
        LivePoolAdminResponseBody::BytesHex {
            bytes_hex,
            bytes: declared_bytes,
        } => {
            let bytes = decode_live_owner_bytes(&bytes_hex, declared_bytes)?;
            let response_json = live_owner_bytes_json(&bytes_hex, declared_bytes);
            if route.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&response_json).map_err(|err| {
                        LiveOwnerRequestError::Owner {
                            exit_code: 2,
                            message: format!("format live-owner bytes JSON: {err}"),
                            detail: None,
                        }
                    })?
                );
            } else {
                let mut stdout = std::io::stdout().lock();
                stdout
                    .write_all(&bytes)
                    .map_err(|err| LiveOwnerRequestError::Owner {
                        exit_code: 1,
                        message: format!("write live-owner byte response to stdout: {err}"),
                        detail: None,
                    })?;
            }
            Ok(exit_code)
        }
        LivePoolAdminResponseBody::MachineJson(machine_json) => {
            let mut value = parse_live_owner_machine_json(&machine_json)?;
            if route.json {
                annotate_live_owner_status_json(route, &mut value);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).map_err(|err| {
                        LiveOwnerRequestError::Owner {
                            exit_code: 2,
                            message: format!("format live-owner JSON: {err}"),
                            detail: None,
                        }
                    })?
                );
            } else {
                annotate_live_owner_status_json(route, &mut value);
                for line in live_owner_machine_json_human_lines(route, &value) {
                    println!("{line}");
                }
            }
            Ok(exit_code)
        }
        LivePoolAdminResponseBody::Text(text)
            if !route.json && route.command == "snapshot"
                && matches!(route.operation, "hold" | "holds" | "release") =>
        {
            let result = {
                let mut stdout = io::stdout().lock();
                writeln!(stdout, "{text}").and_then(|()| stdout.flush())
            };
            if let Err(error) = result {
                let mut stderr = io::stderr().lock();
                let operation = route.operation;
                let pool = route.pool;
                let _ = writeln!(
                    stderr,
                    "tidefsctl snapshot {operation}: failed to write live hold report to stdout: {error}"
                );
                if operation != "holds" && exit_code == 0 {
                    let _ = writeln!(stderr, "tidefsctl snapshot {operation}: Pool '{pool}' confirmed: {text}");
                }
                return Ok(1);
            }
            Ok(exit_code)
        }
        LivePoolAdminResponseBody::Text(text)
            if !route.json && (is_property_read_route(route) || is_scoped_inventory_route(route)
                || matches!((command, operation), ("pool" | "dataset", "list-props"))) =>
        {
            let result = {
                let mut stdout = io::stdout().lock();
                writeln!(stdout, "{text}").and_then(|()| stdout.flush())
            };
            if let Err(error) = result {
                let report = if is_scoped_inventory_route(route) { "inventory" } else { "property" };
                let _ = writeln!(io::stderr().lock(),
                    "tidefsctl {command} {operation}: failed to write live {report} text to stdout: {error}");
                return Ok(1);
            }
            Ok(exit_code)
        }
        LivePoolAdminResponseBody::Text(text)
            if !route.json && (is_scrub_route(route) || is_pool_check_route(route)
                || (exit_code == 0 && (filesystem_carrier || device_state
                    || device_topology.is_some() || dataset_create_or_resize || dataset_set
                    || snapshot_file_output))) =>
        {
            let result = {
                let mut stdout = io::stdout().lock();
                writeln!(stdout, "{text}").and_then(|()| stdout.flush())
            };
            if let Err(error) = result {
                let mut stderr = io::stderr().lock();
                if dataset_set {
                    let _ = writeln!(stderr, "tidefsctl dataset set: failed to write live property update text to stdout: {error}");
                    // The human receipt can contain the assigned value. Identify
                    // the completed request without copying that value to stderr.
                    let args = &route.args.0;
                    if let (
                        Some(LivePoolAdminArg::String(kind)),
                        Some(LivePoolAdminArg::String(name)),
                        Some(LivePoolAdminArg::String(property)),
                        Some(LivePoolAdminArg::Bool(clear)),
                    ) = (args.get("type"), args.get("name"), args.get("property"), args.get("clear")) {
                        let target = tidefs_dataset_lifecycle::qualified_dataset_name(route.pool, name);
                        let action = if *clear { "cleared" } else { "set" };
                        let _ = writeln!(stderr, "tidefsctl dataset set: property {property:?} {action} on {kind} {target:?}");
                    }
                } else {
                    let _ = writeln!(stderr, "tidefsctl {command} {operation}: failed to write live {operation} text to stdout: {error}");
                    let _ = writeln!(stderr, "{text}");
                }
                return Ok(1);
            }
            Ok(exit_code)
        }
        LivePoolAdminResponseBody::Text(text) => {
            let response_json = live_owner_status_text_json(route, &text);
            if route.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&response_json).map_err(|err| {
                        LiveOwnerRequestError::Owner {
                            exit_code: 2,
                            message: format!("format live-owner JSON: {err}"),
                            detail: None,
                        }
                    })?
                );
            } else if matches!(
                (route.command, route.operation),
                ("pool", "set")
                    | ("dataset", "defrag" | "destroy" | "rename" | "set-strategy" | "upgrade")
                    | ("snapshot", "create" | "destroy" | "prune" | "rollback")
                    | ("snapshot", "bookmark create" | "bookmark delete")
                    | ("snapshot", "clone-create" | "clone-promote" | "clone-delete")
            ) {
                let result = {
                    let mut stdout = io::stdout().lock();
                    writeln!(stdout, "{text}").and_then(|()| stdout.flush())
                };
                if let Err(error) = result {
                    let mut stderr = io::stderr().lock();
                    let _ = writeln!(stderr, "tidefsctl {} {}: failed to write live {} receipt to stdout: {error}",
                        route.command, route.operation, route.operation);
                    let _ = writeln!(stderr, "{text}");
                    return Ok(1);
                }
            } else {
                print_live_owner_status_classification(route);
                println!("{text}");
            }
            Ok(exit_code)
        }
        LivePoolAdminResponseBody::Empty => {
            let response_json = live_owner_status_text_json(route, "");
            if route.json && is_status_route(route) {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&response_json).map_err(|err| {
                        LiveOwnerRequestError::Owner {
                            exit_code: 2,
                            message: format!("format live-owner JSON: {err}"),
                            detail: None,
                        }
                    })?
                );
            } else {
                print_live_owner_status_classification(route);
            }
            Ok(exit_code)
        }
        LivePoolAdminResponseBody::Error {
            message,
            machine_json,
        } => {
            let detail = machine_json
                .as_deref()
                .map(parse_live_owner_machine_json)
                .transpose()?;
            let detail = if identified_status && route.json {
                detail.map(|detail| live_typed_error_detail(detail, route,
                    "live status error did not contain a valid diagnostic for the requested command",
                )).transpose()?
            } else if pool_import_or_export && route.json {
                detail.map(|detail| live_typed_error_detail(detail, route,
                    "live Pool import or export error did not contain a valid diagnostic for the requested command",
                )).transpose()?
            } else if pool_destroy && route.json {
                detail.map(|detail| live_pool_destroy_error_detail(detail, route)).transpose()?
            } else if pool_scrub_json {
                detail.map(|detail| live_typed_error_detail(detail, route,
                    "live Pool scrub error did not contain a valid diagnostic for the requested command",
                )).transpose()?
            } else if filesystem_carrier_json {
                detail.map(|detail| live_typed_error_detail(detail, route,
                    "live filesystem mount or unmount error did not contain a valid diagnostic for the requested command",
                )).transpose()?
            } else if device_state_json {
                detail.map(|detail| live_device_state_error_detail(detail, route, &message)).transpose()?
            } else {
                detail
            };
            if volume_scrub_json && detail.as_ref().is_some_and(|value| {
                value.get("pass").is_some() || value.get("scan_error").is_some()
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "typed volume scrub error must not carry scan findings",
                )));
            }
            if snapshot_list_json && detail.as_ref().is_some_and(|value| {
                value.get("snapshots").is_some() || value.get("volume_snapshots").is_some()
                    || value["ok"].as_bool() == Some(true)
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live snapshot list must carry an error, not inventory rows",
                )));
            }
            if dataset_list_json && detail.as_ref().is_some_and(|value| value.get("items").is_some()) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live dataset list must carry an error, not inventory rows",
                )));
            }
            if dataset_get_json && detail.as_ref().is_some_and(|value| {
                value.get("items").is_some() || value.get("value").is_some() || value["ok"].as_bool() == Some(true)
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live dataset get must carry an error, not property values",
                )));
            }
            if pool_get_json && detail.as_ref().is_some_and(|value| {
                value.get("items").is_some() || value.get("value").is_some()
                    || value.get("display_value").is_some() || value["ok"].as_bool() == Some(true)
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live Pool get must carry an error, not property values",
                )));
            }
            if device_get_json && detail.as_ref().is_some_and(|value| {
                value.get("items").is_some() || value.get("value").is_some()
                    || value["ok"].as_bool() == Some(true)
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live device get must carry an error, not property values",
                )));
            }
            if snapshot_get_json && detail.as_ref().is_some_and(|value| {
                !value.is_object() || value.get("items").is_some() || value.get("value").is_some()
                    || value.get("display_value").is_some() || value["ok"].as_bool() == Some(true)
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live snapshot get must carry an error, not property values",
                )));
            }
            if dataset_set_json && detail.as_ref().is_some_and(|value| {
                value["ok"].as_bool() == Some(true) || value.get("value").is_some()
                    || value.get("display_value").is_some() || value.get("clear").is_some()
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live dataset set must carry an error, not a receipt",
                )));
            }
            if dataset_create_json && detail.as_ref().is_some_and(|value| {
                value["ok"].as_bool() == Some(true) || value.get("id").is_some()
                    || value.get("mountpoint").is_some() || value.get("block_size").is_some()
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live dataset creation must carry an error, not a receipt",
                )));
            }
            if volume_resize_json && detail.as_ref().is_some_and(|value| {
                value["ok"].as_bool() == Some(true) || value.get("size").is_some()
                    || value.get("block_size").is_some() || value.get("resize_generation").is_some()
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live volume resize must carry an error, not a receipt",
                )));
            }
            if dataset_destroy_json && detail.as_ref().is_some_and(|value| {
                value["ok"].as_bool() == Some(true) || value.get("id").is_some()
                    || value.get("destroyed_entries").is_some() || value.get("reclaim").is_some()
            }) {
                return Err(live_admin_error_to_request_error(LivePoolAdminError::malformed(
                    "failed live dataset destroy must carry an error, not a receipt",
                )));
            }
            if device_remove_json {
                if let Some(value) = detail.as_ref().filter(|value| {
                    matches!(value["status"].as_str(), Some("evacuation_incomplete" | "removed"))
                        || value.get("topology_committed").is_some()
                }) {
                    validate_live_device_removal_report(value, route, false)?;
                }
            }
            if device_replace_json {
                if let Some(value) = &detail {
                    validate_live_device_replacement_report(value, route, false)?;
                }
            }
            if device_rebuild_json {
                if let Some(value) = &detail {
                    validate_live_device_rebuild_report(value, route, false)?;
                }
            }
            Err(LiveOwnerRequestError::Owner { exit_code, message, detail })
        }
    }
}

fn deliver_local_pack_report(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<i32, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let Some(LivePoolAdminArg::String(action)) = route.args.0.get("action") else {
        return Err(malformed("missing local-pack report action"));
    };
    let (format, report) = match body {
        LivePoolAdminResponseBody::Text(text) if !route.json && !text.is_empty() => {
            ("text", std::borrow::Cow::Borrowed(text.as_str()))
        }
        LivePoolAdminResponseBody::MachineJson(encoded) if route.json => {
            let value = parse_live_owner_machine_json(encoded)?;
            ("JSON", std::borrow::Cow::Owned(format!("{value:#}")))
        }
        _ => return Err(malformed("local-pack reply does not contain the requested report")),
    };
    let delivery = {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{report}").and_then(|()| stdout.flush())
    };
    if let Err(error) = delivery {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "tidefsctl block local-packs: failed to write live {action} {format} report to stdout: {error}");
        if matches!(action.as_str(), "configure" | "move" | "coalesce" | "retire") {
            let _ = writeln!(stderr, "tidefsctl block local-packs: owner reported {action}: {report}");
            let _ = writeln!(stderr, "tidefsctl block local-packs: inspect status before retrying");
        }
        return Ok(1);
    }
    Ok(0)
}

fn named_block_close_confirmation<'a>(
    response: &'a LivePoolAdminResponse,
    route: &LivePoolRoute<'_>,
    prefix: &str,
) -> Result<&'a str, LiveOwnerRequestError> {
    let malformed = || live_admin_error_to_request_error(LivePoolAdminError::malformed(
        format!("live {} {} did not confirm close of the requested volume", route.command, route.operation),
    ));
    let Some(LivePoolAdminArg::String(volume)) = route.args.0.get("volume") else {
        return Err(malformed());
    };
    let LivePoolAdminResponseBody::Text(text) = &response.body else {
        return Err(malformed());
    };
    if response.exit_code != 0 || text != &format!("{prefix}{}/{volume}", route.pool) {
        return Err(malformed());
    }
    Ok(text)
}

fn live_pool_destroy_error_detail(
    detail: serde_json::Value,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    if detail["code"].as_str() != Some("live-owner-pool-destroy-refused") {
        return live_typed_error_detail(detail, route,
            "live Pool destroy did not contain a valid refusal diagnostic",
        );
    }
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    if !reply_confirms_pool(&detail, route) || detail["operation"].as_str() != Some("destroy") {
        return Err(malformed("live Pool destroy refusal did not confirm the requested Pool and operation"));
    }
    let enabled = |arg| matches!(route.args.0.get(arg), Some(LivePoolAdminArg::Bool(true)));
    if detail["force_requested"].as_bool() != Some(enabled("force"))
        || detail["zero_superblock_requested"].as_bool() != Some(enabled("zero_superblock"))
    {
        return Err(malformed("live Pool destroy refusal did not confirm the requested flags"));
    }
    let state = match detail.get("mounted_dataset_refusal") {
        Some(serde_json::Value::Bool(true)) => "DestroyRefusedLiveOwnerMounted",
        Some(serde_json::Value::Bool(false) | serde_json::Value::Null) => "DestroyRefusedLiveOwner",
        _ => return Err(malformed("live Pool destroy refusal did not report its mount observation")),
    };
    if detail["ok"].as_bool() != Some(false) || detail["state"].as_str() != Some(state)
        || detail["shutdown_requested"].as_bool() != Some(false)
        || detail["label_superblock_action"].as_str() != Some("none")
    {
        return Err(malformed("live Pool destroy refusal did not confirm that no teardown was started"));
    }
    Ok(detail)
}

fn live_typed_error_detail(
    detail: serde_json::Value,
    route: &LivePoolRoute<'_>,
    invalid_diagnostic: &str,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = || live_admin_error_to_request_error(LivePoolAdminError::malformed(
        invalid_diagnostic,
    ));
    // Keep protocol diagnostics separate from command-specific reports.
    let kind: LivePoolAdminErrorKind = serde_json::from_value(detail).map_err(|_| malformed())?;
    match &kind {
        LivePoolAdminErrorKind::UnsupportedCommand { command, operation }
        | LivePoolAdminErrorKind::OwnerBusy { command, operation, .. }
            if command != route.command || operation != route.operation => return Err(malformed()),
        _ => {}
    }
    serde_json::to_value(kind).map_err(|_| malformed())
}

fn decode_live_pool_admin_response(
    line: &str,
) -> Result<LivePoolAdminResponse, LivePoolAdminError> {
    let value: serde_json::Value = serde_json::from_str(line).map_err(|err| {
        LivePoolAdminError::malformed(format!("decode live-owner response: {err}"))
    })?;
    let version = decode_live_pool_admin_response_version(&value)?;
    if version != tidefs_vfs_engine::LIVE_POOL_ADMIN_PROTOCOL_VERSION {
        return Err(LivePoolAdminError::unsupported_response_version(version));
    }

    serde_json::from_value(value)
        .map_err(|err| LivePoolAdminError::malformed(format!("decode live-owner response: {err}")))
}

fn decode_live_pool_admin_response_version(
    value: &serde_json::Value,
) -> Result<u16, LivePoolAdminError> {
    let Some(version) = value.get("version") else {
        return Err(LivePoolAdminError::malformed(
            "decode live-owner response: missing version",
        ));
    };
    let Some(version) = version
        .as_u64()
        .and_then(|version| u16::try_from(version).ok())
    else {
        return Err(LivePoolAdminError::malformed(
            "decode live-owner response: malformed version",
        ));
    };

    Ok(version)
}

fn validate_live_owner_response_envelope(
    response: &LivePoolAdminResponse,
) -> Result<(), LiveOwnerRequestError> {
    let malformed = || {
        live_admin_error_to_request_error(LivePoolAdminError::malformed(
            "live-owner response exit code is inconsistent with response body",
        ))
    };

    match &response.body {
        LivePoolAdminResponseBody::Error { .. } if response.exit_code == 0 => Err(malformed()),
        LivePoolAdminResponseBody::Error { .. } => Ok(()),
        LivePoolAdminResponseBody::BytesHex { .. } | LivePoolAdminResponseBody::Empty
            if response.exit_code != 0 =>
        {
            Err(malformed())
        }
        LivePoolAdminResponseBody::Text(_) | LivePoolAdminResponseBody::MachineJson(_) => Ok(()),
        _ => Ok(()),
    }
}

fn parse_live_owner_machine_json(value: &str) -> Result<serde_json::Value, LiveOwnerRequestError> {
    serde_json::from_str(value).map_err(|err| LiveOwnerRequestError::Owner {
        exit_code: 2,
        message: format!("decode live-owner machine JSON: {err}"),
        detail: None,
    })
}

fn live_owner_bytes_json(bytes_hex: &str, bytes: usize) -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "bytes": bytes,
        "bytes_hex": bytes_hex,
    })
}

fn is_dataset_set_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("dataset", "set"))
}

fn is_dataset_create_or_resize_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("dataset", "create" | "resize"))
}

fn live_device_topology_subject(route: &LivePoolRoute<'_>) -> Option<&'static str> {
    match (route.command, route.operation) {
        ("device", "remove") => Some("device removal"),
        ("device", "replace") => Some("device replacement"),
        ("device", "rebuild") => Some("device rebuild"),
        _ => None,
    }
}

fn is_device_state_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("device", "offline" | "online"))
}

fn is_pool_check_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("pool", "integrity-check" | "repair"))
}

fn is_scrub_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("pool" | "volume" | "snapshot", "scrub"))
}

fn is_scoped_inventory_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("dataset" | "snapshot", "list"))
}

fn is_property_read_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("pool" | "device" | "dataset" | "snapshot", "get"))
}

fn is_filesystem_carrier_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("filesystem", "mount" | "unmount"))
}

fn filesystem_carrier_target(route: &LivePoolRoute<'_>) -> String {
    match route.args.0.get("dataset") {
        Some(LivePoolAdminArg::String(path)) => tidefs_dataset_lifecycle::qualified_dataset_name(route.pool, path),
        _ => route.pool.into(),
    }
}

fn is_direct_status_route(route: &LivePoolRoute<'_>) -> bool {
    matches!((route.command, route.operation), ("pool" | "device", "status"))
}

fn is_status_route(route: &LivePoolRoute<'_>) -> bool {
    route.operation == "status" && matches!(route.command, "pool" | "cluster" | "device")
}

fn live_owner_status_scope(route: &LivePoolRoute<'_>) -> Option<&'static str> {
    matches!((route.command, route.operation), ("pool", "status")).then_some("local-pool")
}

fn is_exact_live_owner_status_refusal(
    route: &LivePoolRoute<'_>,
    detail: Option<&serde_json::Value>,
) -> bool {
    if !matches!((route.command, route.operation), ("pool", "status")) {
        return false;
    }
    let Some(detail) = detail.and_then(serde_json::Value::as_object) else {
        return false;
    };
    let recognized = match detail.get("kind").and_then(serde_json::Value::as_str) {
        Some("unsupported_command") => true,
        Some("owner_busy") => {
            detail.get("retryable").and_then(serde_json::Value::as_bool) == Some(true)
        }
        _ => false,
    };
    recognized && detail.get("command").and_then(serde_json::Value::as_str) == Some("pool")
        && detail.get("operation").and_then(serde_json::Value::as_str) == Some("status")
}

fn annotate_live_owner_status_refusal_json(
    route: &LivePoolRoute<'_>,
    detail: Option<&serde_json::Value>,
    value: &mut serde_json::Value,
) {
    if !is_exact_live_owner_status_refusal(route, detail) {
        return;
    }
    let source = super::classification::StatusSource::LiveOwner.label();
    let Some(object) = value.as_object_mut() else {
        return;
    };
    object.insert(
        "source_classification".to_string(),
        serde_json::Value::String(source.to_string()),
    );
    object.insert(
        "source:status".to_string(),
        serde_json::Value::String(source.to_string()),
    );
    object.insert(
        "owner_response".to_string(),
        serde_json::Value::String("refused".to_string()),
    );
    object.insert(
        "status_facts_accepted".to_string(),
        serde_json::Value::Bool(false),
    );
    if let Some(scope) = live_owner_status_scope(route) {
        object.insert(
            "scope".to_string(),
            serde_json::Value::String(scope.to_string()),
        );
    }
}

fn live_owner_status_refusal_human_lines(
    route: &LivePoolRoute<'_>,
    detail: Option<&serde_json::Value>,
) -> Vec<String> {
    if !is_exact_live_owner_status_refusal(route, detail) {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "path:       tidefsctl {} {}",
        route.command, route.operation
    )];
    if let Some(scope) = live_owner_status_scope(route) {
        lines.push(format!("scope:      {scope}"));
    }
    lines.push("response:   refused".to_string());
    lines.push(format!(
        "source_classification: {}",
        super::classification::StatusSource::LiveOwner.label()
    ));
    lines.push(format!(
        "tidefsctl {} {}: no {} status facts were accepted",
        route.command, route.operation, route.command
    ));
    lines
}

fn annotate_live_owner_status_json(route: &LivePoolRoute<'_>, value: &mut serde_json::Value) {
    if !is_status_route(route) {
        return;
    }

    let source = super::classification::StatusSource::LiveOwner.label();
    if !value.is_object() {
        let original = std::mem::take(value);
        *value = serde_json::json!({"ok": true, "value": original});
    }
    let Some(object) = value.as_object_mut() else {
        return;
    };
    object.insert(
        "source_classification".to_string(),
        serde_json::Value::String(source.to_string()),
    );
    if let Some(scope) = live_owner_status_scope(route) {
        object.insert(
            "scope".to_string(),
            serde_json::Value::String(scope.to_string()),
        );
    }
}

fn live_owner_status_text_json(route: &LivePoolRoute<'_>, text: &str) -> serde_json::Value {
    if is_status_route(route) {
        let source = super::classification::StatusSource::LiveOwner.label();
        let mut value = serde_json::json!({
            "ok": true,
            "command": route.command,
            "operation": route.operation,
            "pool_name": route.pool,
            "source_classification": source,
            "text": text,
        });
        if let Some(scope) = live_owner_status_scope(route) {
            value["scope"] = serde_json::Value::String(scope.to_string());
        }
        value
    } else {
        serde_json::json!({
            "ok": true,
            "text": text,
        })
    }
}

fn live_owner_machine_json_human_lines(
    route: &LivePoolRoute<'_>,
    value: &serde_json::Value,
) -> Vec<String> {
    let mut lines = live_owner_status_human_lines(route);

    if let Some(object) = value.as_object() {
        for key in ["text", "message", "error"] {
            if let Some(text) = object.get(key).and_then(serde_json::Value::as_str) {
                let message_lines: Vec<String> = text
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                if !message_lines.is_empty() {
                    lines.extend(message_lines);
                    return lines;
                }
            }
        }
    }

    lines.push(format!(
        "tidefsctl {} {}: live owner returned machine JSON; rerun with --json for details",
        route.command, route.operation
    ));
    lines
}

fn live_status_text(value: &serde_json::Value) -> Result<&str, LiveOwnerRequestError> {
    value.get("text").and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| live_admin_error_to_request_error(LivePoolAdminError::malformed(
            "live status reply is missing its human report",
        )))
}

fn write_live_status_text(out: &mut impl Write, route: &LivePoolRoute<'_>, text: &str) -> io::Result<()> {
    for line in live_owner_status_human_lines(route) {
        writeln!(out, "{line}")?;
    }
    writeln!(out, "{text}")
}

fn live_owner_status_human_lines(route: &LivePoolRoute<'_>) -> Vec<String> {
    if !is_status_route(route) {
        return Vec::new();
    }

    let mut lines = vec![format!(
        "path:       tidefsctl {} {}",
        route.command, route.operation
    )];
    if let Some(scope) = live_owner_status_scope(route) {
        lines.push(format!("scope:      {scope}"));
    }
    lines.push(format!(
        "source_classification: {}",
        super::classification::StatusSource::LiveOwner.label()
    ));
    lines
}

fn decode_live_owner_bytes(value: &str, declared_bytes: usize) -> Result<Vec<u8>, LiveOwnerRequestError> {
    let bytes = decode_live_owner_hex(value)?;
    if bytes.len() != declared_bytes {
        return Err(live_admin_error_to_request_error(
            LivePoolAdminError::malformed(format!(
                "live-owner byte response length mismatch: declared {declared_bytes}, decoded {}",
                bytes.len()
            )),
        ));
    }
    Ok(bytes)
}

fn decode_live_owner_hex(value: &str) -> Result<Vec<u8>, LiveOwnerRequestError> {
    let hex = value.strip_prefix("0x").unwrap_or(value);
    if !hex.len().is_multiple_of(2) {
        return Err(LiveOwnerRequestError::Owner {
            exit_code: 2,
            message: "decode live-owner byte response: odd-length hex".to_string(),
            detail: None,
        });
    }
    hex.as_bytes()
        .chunks(2)
        .map(|chunk| {
            let part = std::str::from_utf8(chunk).map_err(|err| LiveOwnerRequestError::Owner {
                exit_code: 2,
                message: format!("decode live-owner byte response: invalid UTF-8: {err}"),
                detail: None,
            })?;
            u8::from_str_radix(part, 16).map_err(|err| LiveOwnerRequestError::Owner {
                exit_code: 2,
                message: format!("decode live-owner byte response: invalid hex byte {part}: {err}"),
                detail: None,
            })
        })
        .collect()
}

fn print_live_owner_status_classification(route: &LivePoolRoute<'_>) {
    for line in live_owner_status_human_lines(route) {
        println!("{line}");
    }
}

fn parse_live_volume_scrub_report(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
    success: bool,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON volume scrub report"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live volume scrub report did not confirm the requested Pool name and UUID"));
    }
    let Some(LivePoolAdminArg::String(volume)) = route.args.0.get("volume") else {
        return Err(malformed("missing requested volume scrub target"));
    };
    let returned = value["target"].as_str().and_then(|target| target.split_once('/'));
    if returned != Some((route.pool, volume.as_str())) {
        return Err(malformed("live volume scrub report did not confirm the requested volume"));
    }
    if value["scope"].as_str() != Some("committed-volume")
        || value["state_source"].as_str() != Some("live-owner")
        || value["repair_attempted"].as_bool() != Some(false)
    {
        return Err(malformed("live volume scrub report did not confirm a read-only committed-volume scan"));
    }
    let scan_error_matches = if success {
        value.get("scan_error").is_some_and(serde_json::Value::is_null)
    } else {
        value["scan_error"].as_str().is_some_and(|error| !error.is_empty())
    };
    if value["pass"].as_bool() != Some(success) || !scan_error_matches {
        return Err(malformed("live volume scrub report verdict did not match the exit code"));
    }
    Ok(value)
}

fn parse_live_integrity_report(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
    success: bool,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON Pool integrity report"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live integrity report did not confirm the requested Pool name and UUID"));
    }
    if value["scope"].as_str() != Some("filesystem-dataset")
        || value["state_source"].as_str() != Some("live-owner")
    {
        return Err(malformed("live integrity report did not confirm a live filesystem check"));
    }
    if value["pass"].as_bool() != Some(success) {
        return Err(malformed("live integrity report verdict did not match the exit code"));
    }
    Ok(value)
}

fn parse_live_repair_report(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
    success: bool,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON Pool repair report"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live repair report did not confirm the requested Pool name and UUID"));
    }
    if value["state_source"].as_str() != Some("live-owner") {
        return Err(malformed("live repair report did not identify its source as the live owner"));
    }
    let outcome_matches = matches!(
        (success, value["outcome"].as_str()),
        (true, Some("completed")) | (false, Some("refused" | "incomplete"))
    );
    if !outcome_matches || value["pass"].as_bool() != Some(success)
        || value["repair_completed"].as_bool() != Some(success)
    {
        return Err(malformed("live repair report did not confirm an outcome matching the exit code"));
    }
    Ok(value)
}

fn parse_live_pool_property_report(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON Pool property report"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route)
        || value["pool"].as_str() != Some(route.pool)
        || value["name"].as_str() != Some(route.pool)
    {
        return Err(malformed("live Pool property report did not confirm the requested Pool name and UUID"));
    }
    let Some(LivePoolAdminArg::String(property)) = route.args.0.get("property") else {
        return Err(malformed("missing requested Pool property"));
    };
    let matches_selector = if property == "all" {
        value["items"].as_array().is_some_and(|rows| !rows.is_empty() && rows.iter().all(|row| {
            row["property"].as_str().is_some_and(|name| !name.is_empty()) && row.get("value").is_some()
        })) && value.get("property").is_none() && value.get("value").is_none()
            && value.get("display_value").is_none()
    } else {
        value["property"].as_str() == Some(property.as_str()) && value.get("value").is_some()
            && value.get("items").is_none()
    };
    if value["ok"].as_bool() != Some(true)
        || value["type"].as_str() != Some("pool")
        || value["operation"].as_str() != Some("get")
        || !matches_selector
    {
        return Err(malformed("live Pool property report did not confirm the requested property selection"));
    }
    Ok(value)
}

fn parse_live_dataset_creation_receipt(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON dataset creation receipt"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live dataset creation receipt did not confirm the requested Pool name and UUID"));
    }
    let arg = |field| match route.args.0.get(field) {
        Some(LivePoolAdminArg::String(value)) => Some(value.as_str()),
        _ => None,
    };
    let (Some((pool, name)), Some(parent), Some(kind @ ("filesystem" | "volume"))) = (
        arg("target").and_then(|target| target.split_once('/')), arg("parent"), arg("type"),
    ) else {
        return Err(malformed("missing requested dataset path, parent, or type"));
    };
    if pool != route.pool || value["name"].as_str() != Some(name)
        || value["parent"].as_str() != Some(parent) || value["type"].as_str() != Some(kind)
        || value["ok"].as_bool() != Some(true) || value["operation"].as_str() != Some("create")
        || !valid_live_dataset_id(&value["id"])
    {
        return Err(malformed("live dataset creation receipt did not confirm the requested object"));
    }
    let mount_requested = matches!(route.args.0.get("mount"), Some(LivePoolAdminArg::Bool(true)));
    let mount_matches = if mount_requested {
        let (_, leaf) = crate::parser::dataset_parent_and_leaf(name);
        value["mountpoint"].as_str().is_some_and(|path| {
            let path = Path::new(path);
            path.is_absolute() && path.file_name().and_then(|part| part.to_str()) == Some(leaf)
        })
    } else {
        value["mountpoint"].is_null()
    };
    let geometry_matches = if kind == "volume" {
        reply_confirms_volume_geometry(&value, route)
    } else {
        value["size"].is_null() && value["block_size"].is_null()
    };
    if !mount_matches || !geometry_matches {
        return Err(malformed("live dataset creation receipt did not confirm the requested mount or volume geometry"));
    }
    Ok(value)
}

fn reply_confirms_volume_geometry(value: &serde_json::Value, route: &LivePoolRoute<'_>) -> bool {
    let Some(LivePoolAdminArg::U64(size)) = route.args.0.get("size") else {
        return false;
    };
    tidefs_pool_runtime::VolumeGeometry::new(*size).is_ok_and(|geometry| {
        value["size"].as_u64() == Some(geometry.capacity_bytes)
            && value["block_size"].as_u64() == Some(u64::from(geometry.block_size_bytes))
    })
}

fn parse_live_volume_resize_receipt(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON volume resize receipt"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live volume resize receipt did not confirm the requested Pool name and UUID"));
    }
    let Some(LivePoolAdminArg::String(name)) = route.args.0.get("name") else {
        return Err(malformed("missing requested volume name"));
    };
    if value["name"].as_str() != Some(name.as_str()) || value["type"].as_str() != Some("volume")
        || value["operation"].as_str() != Some("resize") || value["ok"].as_bool() != Some(true)
    {
        return Err(malformed("live volume resize receipt did not confirm the requested volume and operation"));
    }
    if !reply_confirms_volume_geometry(&value, route)
        || !matches!((value["generation"].as_u64(), value["resize_generation"].as_u64()),
            (Some(current), Some(resize)) if resize > 0 && current >= resize)
    {
        return Err(malformed("live volume resize receipt did not confirm the requested geometry and valid generations"));
    }
    Ok(value)
}

fn valid_live_dataset_id(value: &serde_json::Value) -> bool {
    value.as_str().filter(|id| id.is_ascii()).is_some_and(|id| {
        tidefs_dataset_lifecycle::DatasetId::from_uuid_str(id).is_some_and(|parsed| {
            parsed.as_bytes() != &[0; 16] && parsed.to_string() == id
        })
    })
}

fn parse_live_dataset_destroy_receipt(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let kind = match route.args.0.get("type") {
        Some(LivePoolAdminArg::String(kind)) if matches!(kind.as_str(), "filesystem" | "volume") => kind.as_str(),
        _ => return Err(malformed("missing requested dataset type".to_owned())),
    };
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed(format!("expected a machine JSON {kind} destroy receipt")));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed(format!("live {kind} destroy receipt did not confirm the requested Pool name and UUID")));
    }
    let Some(LivePoolAdminArg::String(name)) = route.args.0.get("name") else {
        return Err(malformed(format!("missing requested {kind} name")));
    };
    if value["name"].as_str() != Some(name.as_str()) || value["type"].as_str() != Some(kind)
        || value["operation"].as_str() != Some("destroy") || !valid_live_dataset_id(&value["id"])
    {
        return Err(malformed(format!("live {kind} destroy receipt did not confirm the requested {kind} and operation")));
    }
    let one_delete = value["ok"].as_bool() == Some(true) && value["destroyed_entries"].as_u64() == Some(1);
    if kind == "volume" {
        let reclaim = &value["reclaim"];
        if !one_delete || reclaim["authority"].as_str() != Some("pool-delete")
            || reclaim["secure_erasure"].as_bool() != Some(false)
        {
            return Err(malformed("live volume destroy receipt did not confirm one logical deletion without secure erasure".to_owned()));
        }
    } else {
        let force = matches!(route.args.0.get("force"), Some(LivePoolAdminArg::Bool(true)));
        if !one_delete || name == "root" || value["force"].as_bool() != Some(force)
            || value["child_count"].as_u64() != Some(0) || value["snapshot_count"].as_u64() != Some(0)
            || value["live_mount"].as_bool() != Some(false)
        {
            return Err(malformed("live filesystem destroy receipt did not confirm deletion of one detached filesystem without children or snapshots using the requested force flag".to_owned()));
        }
    }
    Ok(value)
}

fn property_value_matches_arg(value: &serde_json::Value, arg: &LivePoolAdminArg) -> bool {
    match arg {
        LivePoolAdminArg::Null => value.is_null(),
        LivePoolAdminArg::Bool(expected) => value.as_bool() == Some(*expected),
        LivePoolAdminArg::I64(expected) => value.as_i64() == Some(*expected),
        LivePoolAdminArg::U64(expected) => value.as_u64() == Some(*expected),
        LivePoolAdminArg::String(expected) => value.as_str() == Some(expected),
        // Raw byte properties travel as an array of unsigned integers.
        LivePoolAdminArg::Array(expected) => value.as_array().is_some_and(|values| {
            values.len() == expected.len() && values.iter().zip(expected).all(|(value, arg)| {
                matches!(arg, LivePoolAdminArg::U64(byte) if *byte <= u64::from(u8::MAX)
                    && value.as_u64() == Some(*byte))
            })
        }),
        LivePoolAdminArg::Object(_) => false,
    }
}

fn parse_live_dataset_property_receipt(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON dataset set receipt"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live dataset set receipt did not confirm the requested Pool name and UUID"));
    }
    let arg = |field| route.args.0.get(field);
    let matches_string = |field| {
        matches!(arg(field), Some(LivePoolAdminArg::String(expected))
            if value[field].as_str() == Some(expected.as_str()))
    };
    if !matches_string("name") || !matches_string("type") || !matches_string("property")
        || value["ok"].as_bool() != Some(true) || value["operation"].as_str() != Some("set")
    {
        return Err(malformed("live dataset set receipt did not confirm the requested object and property"));
    }
    if !matches!(arg("clear"), Some(LivePoolAdminArg::Bool(clear)) if value["clear"].as_bool() == Some(*clear))
        || !value.get("value").zip(arg("value")).is_some_and(|(value, arg)| property_value_matches_arg(value, arg))
        || !matches_string("display_value")
    {
        return Err(malformed("live dataset set receipt did not confirm the requested property value and clear mode"));
    }
    Ok(value)
}

fn parse_live_dataset_property_report(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON dataset property report"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live dataset property report did not confirm the requested Pool name and UUID"));
    }
    let arg = |field| match route.args.0.get(field) {
        Some(LivePoolAdminArg::String(value)) => Some(value.as_str()),
        _ => None,
    };
    let (Some(name), Some(kind @ ("filesystem" | "volume")), Some(property)) =
        (arg("name"), arg("type"), arg("property"))
    else {
        return Err(malformed("missing requested dataset name, type, or property"));
    };
    if value["name"].as_str() != Some(name) || value["type"].as_str() != Some(kind) {
        return Err(malformed("live dataset property report did not confirm the requested dataset name and type"));
    }
    let matches_selector = if property == "all" {
        value["items"].as_array().is_some_and(|rows| rows.iter().all(|row| {
            row["property"].as_str().is_some_and(|name| !name.is_empty()) && row.get("value").is_some()
        })) && value.get("property").is_none() && value.get("value").is_none()
    } else {
        value["property"].as_str() == Some(property) && value.get("value").is_some() && value.get("items").is_none()
    };
    if value["ok"].as_bool() != Some(true) || value["operation"].as_str() != Some("get") || !matches_selector {
        return Err(malformed("live dataset property report did not confirm the requested property selection"));
    }
    Ok(value)
}

fn parse_live_snapshot_inventory(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON snapshot inventory"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) {
        return Err(malformed("live snapshot inventory did not confirm the requested Pool name and UUID"));
    }
    let (Some(filesystems), Some(volumes)) = (value["snapshots"].as_array(), value["volume_snapshots"].as_array()) else {
        return Err(malformed("live snapshot inventory is missing its row arrays"));
    };
    let mut names = HashSet::new();
    for row in filesystems {
        let Some(name) = row["name"].as_str().filter(|_| valid_live_filesystem_snapshot_row(row)) else {
            return Err(malformed("live snapshot inventory contains an invalid filesystem snapshot row"));
        };
        if !names.insert(name) {
            return Err(malformed("live snapshot inventory contains a duplicate filesystem snapshot name"));
        }
    }
    let mut paths = HashSet::new();
    let mut ids = HashSet::new();
    for row in volumes {
        let (Some(path), Some(id)) = (row["path"].as_str(), row["id"].as_str()) else {
            return Err(malformed("live snapshot inventory contains an invalid volume snapshot row"));
        };
        if !valid_live_volume_snapshot_row(row) {
            return Err(malformed("live snapshot inventory contains an invalid volume snapshot row"));
        }
        if !paths.insert(path) || !ids.insert(id) {
            return Err(malformed("live snapshot inventory contains a duplicate volume snapshot path or ID"));
        }
    }
    Ok(value)
}

fn valid_live_filesystem_snapshot_row(row: &serde_json::Value) -> bool {
    let named = |name: &str| !name.is_empty() && !name.contains('\0');
    row["name"].as_str().is_some_and(named)
        && matches!(row["kind"].as_str(), Some("snapshot" | "clone" | "bookmark"))
        && row.get("origin").is_some_and(|origin| origin.is_null() || origin.as_str().is_some_and(named))
        && row["hold_count"].as_u64().is_some_and(|count| u32::try_from(count).is_ok())
        && ["source_transaction_id", "source_generation", "created_at_generation"].iter()
            .all(|field| row[*field].is_u64())
}

fn valid_live_volume_snapshot_row(row: &serde_json::Value) -> bool {
    let target_matches = row["path"].as_str().and_then(|path| path.rsplit_once('@'))
        .is_some_and(|(source, leaf)| {
            row["source"].as_str() == Some(source) && !source.contains('@')
                && !source.contains('\0') && source.split('/').all(|part| !matches!(part, "" | "." | ".."))
                && !leaf.is_empty() && !leaf.contains(['/', '\0']) && !matches!(leaf, "." | "..")
        });
    let geometry_matches = row["size"].as_u64()
        .and_then(|size| tidefs_pool_runtime::VolumeGeometry::new(size).ok())
        .is_some_and(|geometry| row["block_size"].as_u64() == Some(u64::from(geometry.block_size_bytes)));
    target_matches && row["source_kind"].as_str() == Some("volume")
        && valid_live_dataset_id(&row["id"]) && valid_live_dataset_id(&row["source_id"])
        && row["id"] != row["source_id"] && row["source_generation"].is_u64()
        && row["snapshot_generation"].as_u64().is_some_and(|generation| generation > 0)
        && geometry_matches
}

fn parse_live_snapshot_property_report(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON snapshot property report"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live snapshot property report did not confirm the requested Pool name and UUID"));
    }
    let Some(LivePoolAdminArg::String(target)) = route.args.0.get("target") else {
        return Err(malformed("missing requested snapshot target"));
    };
    if value["ok"].as_bool() != Some(true)
        || value["type"].as_str() != Some("snapshot")
        || value["operation"].as_str() != Some("get")
        || value["name"].as_str() != Some(target.as_str())
    {
        return Err(malformed("live snapshot property report did not confirm the requested snapshot"));
    }
    let Some(LivePoolAdminArg::String(property)) = route.args.0.get("property") else {
        return Err(malformed("missing requested snapshot property"));
    };
    let matches_selector = if property == "all" {
        value["items"].as_array().is_some_and(|rows| {
            !rows.is_empty() && rows.iter().all(|row| {
                row["property"].as_str().is_some_and(|name| !name.is_empty()) && row.get("value").is_some()
            })
        }) && value.get("property").is_none() && value.get("value").is_none()
    } else {
        value["property"].as_str() == Some(property.as_str())
            && value.get("value").is_some()
            && value.get("items").is_none()
    };
    if !matches_selector {
        return Err(malformed("live snapshot property report did not confirm the requested property selection"));
    }
    Ok(value)
}

fn parse_live_device_property_report(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON device property report"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) || value["pool"].as_str() != Some(route.pool) {
        return Err(malformed("live device property report did not confirm the requested Pool name and UUID"));
    }
    let Some(guid) = value["name"].as_str().and_then(parse_hex_uuid) else {
        return Err(malformed("live device property report is missing a resolved member GUID"));
    };
    let (Some(LivePoolAdminArg::String(member)), Some(LivePoolAdminArg::String(property))) = (
        route.args.0.get("member"), route.args.0.get("property"),
    ) else {
        return Err(malformed("missing requested member or device property"));
    };
    let member_path = value["member_path"].as_str();
    if parse_hex_uuid(member) != Some(guid) && member_path.map(Path::new) != Some(Path::new(member)) {
        return Err(malformed("live device property report did not confirm the requested member"));
    }
    let valid_row = |row: &serde_json::Value| {
        let Some(name) = row["property"].as_str().filter(|name| !name.is_empty()) else { return false };
        row.get("value").is_some() && match name {
            "identity.guid" => row["value"].as_str().and_then(parse_hex_uuid) == Some(guid),
            "identity.path" if member_path.is_some() => row["value"].as_str() == member_path,
            _ => true,
        }
    };
    let selection_matches = if property == "all" {
        value["items"].as_array().is_some_and(|rows| !rows.is_empty() && rows.iter().all(valid_row))
            && value.get("property").is_none() && value.get("value").is_none()
    } else {
        value["property"].as_str() == Some(property.as_str()) && value.get("items").is_none() && valid_row(&value)
    };
    if value["ok"].as_bool() != Some(true)
        || value["type"].as_str() != Some("device")
        || value["operation"].as_str() != Some("get")
        || !selection_matches
    {
        return Err(malformed("live device property report did not confirm the requested property selection"));
    }
    Ok(value)
}

fn parse_live_device_state_receipt(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON device state receipt"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) {
        return Err(malformed("live device state receipt did not confirm the requested Pool name and UUID"));
    }
    if exact_live_device_state_member(&value, route).is_none() {
        return Err(malformed("live device state receipt did not confirm the requested member GUID"));
    }
    let state_matches = matches!(
        (route.operation, value["operational_state"].as_str()),
        ("offline", Some("Offline")) | ("online", Some("Online" | "Degraded"))
    );
    if value["status"].as_str() != Some("completed")
        || value["operation"].as_str() != Some(route.operation) || !state_matches
    {
        return Err(malformed("live device state receipt did not confirm the requested transition"));
    }
    Ok(value)
}

fn exact_live_device_state_member(value: &serde_json::Value, route: &LivePoolRoute<'_>) -> Option<[u8; 16]> {
    let Some(LivePoolAdminArg::String(guid)) = route.args.0.get("device_guid") else {
        return None;
    };
    let expected = parse_hex_uuid(guid)?;
    (value["device_guid"].as_str().and_then(parse_hex_uuid) == Some(expected)).then_some(expected)
}

fn live_device_state_error_detail(
    detail: serde_json::Value,
    route: &LivePoolRoute<'_>,
    message: &str,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    if detail.get("status").is_none() {
        return live_typed_error_detail(detail, route,
            "live device state error did not contain a valid diagnostic for the requested command",
        );
    }
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    if !reply_confirms_pool(&detail, route) {
        return Err(malformed("live device state refusal did not confirm the requested Pool name and UUID"));
    }
    let Some(member) = exact_live_device_state_member(&detail, route) else {
        return Err(malformed("live device state refusal did not confirm the requested member GUID"));
    };
    if detail["status"].as_str() != Some("refused") || detail["operation"].as_str() != Some(route.operation) {
        return Err(malformed("live device state refusal did not confirm a refusal of the requested operation"));
    }
    Ok(serde_json::json!({
        "status": "refused", "operation": route.operation, "device_guid": hex_uuid(&member),
        "message": message,
    }))
}

fn validate_live_device_removal_report(
    value: &serde_json::Value,
    route: &LivePoolRoute<'_>,
    success: bool,
) -> Result<(), LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    if !reply_confirms_pool(value, route) {
        return Err(malformed("live device removal report did not confirm the requested Pool name and UUID"));
    }
    let Some(LivePoolAdminArg::String(path)) = route.args.0.get("device_path") else {
        return Err(malformed("missing requested device removal path"));
    };
    if value["device_path"].as_str() != Some(path.as_str()) || value["operation"].as_str() != Some("remove") {
        return Err(malformed("live device removal report did not confirm the requested member path and operation"));
    }
    let truthful = if success {
        value["status"].as_str() == Some("removed")
            && value["topology_committed"].as_bool() == Some(true)
            && value["objects_failed"].as_u64() == Some(0)
            && value["remanence_guarantee"].as_bool() == Some(false)
    } else {
        value["status"].as_str() == Some("evacuation_incomplete")
            && value["topology_committed"].as_bool() == Some(false)
            && value["target_attached"].as_bool() == Some(true)
            && value["target_allocation_fenced"].as_bool() == Some(true)
            && value["marker_retained"].as_bool() == Some(true)
    };
    if !truthful {
        return Err(malformed("live device removal report did not confirm an outcome matching the exit code"));
    }
    Ok(())
}

fn validate_live_device_replacement_report(
    value: &serde_json::Value,
    route: &LivePoolRoute<'_>,
    success: bool,
) -> Result<(), LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    if !reply_confirms_pool(value, route) {
        return Err(malformed("live device replacement report did not confirm the requested Pool name and UUID"));
    }
    let path_matches = |field| match route.args.0.get(field) {
        Some(LivePoolAdminArg::String(path)) => value[field].as_str() == Some(path.as_str()),
        _ => false,
    };
    if value["operation"].as_str() != Some("replace")
        || !path_matches("old_device_path") || !path_matches("new_device_path")
    {
        return Err(malformed("live device replacement report did not confirm both requested paths and operation"));
    }
    let media_claims = ["media_privacy_claimed", "secure_erase_claimed", "sanitization_claimed", "decommissioning_claimed"];
    let truthful = if success {
        let old = value["old_device_guid"].as_str().and_then(parse_hex_uuid);
        let new = value["new_device_guid"].as_str().and_then(parse_hex_uuid);
        value["status"].as_str() == Some("completed")
            && old.is_some() && new.is_some() && old != new
            && value["objects_failed"].as_u64() == Some(0)
    } else {
        matches!(value["status"].as_str(), Some("refused" | "incomplete"))
    };
    if !truthful || value["topology_committed"].as_bool() != Some(success)
        || value["old_device_detach_allowed"].as_bool() != Some(success)
        || media_claims.into_iter().any(|field| match value.get(field) {
            Some(claim) => claim.as_bool() != Some(false),
            None => success,
        })
    {
        return Err(malformed("live device replacement report did not confirm an outcome matching the exit code"));
    }
    Ok(())
}

fn validate_live_device_rebuild_report(
    value: &serde_json::Value,
    route: &LivePoolRoute<'_>,
    success: bool,
) -> Result<(), LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    if !reply_confirms_pool(value, route) {
        return Err(malformed("live device rebuild report did not confirm the requested Pool name and UUID"));
    }
    let (Some(LivePoolAdminArg::String(missing)), Some(LivePoolAdminArg::String(path))) = (
        route.args.0.get("missing_device_guid"), route.args.0.get("new_device_path"),
    ) else {
        return Err(malformed("missing requested rebuild member or replacement path"));
    };
    let missing = parse_hex_uuid(missing);
    if missing.is_none() || value["missing_device_guid"].as_str().and_then(parse_hex_uuid) != missing
        || value["new_device_path"].as_str() != Some(path.as_str())
    {
        return Err(malformed("live device rebuild report did not confirm the requested missing member and replacement path"));
    }
    if value["operation"].as_str() != Some("rebuild")
        || value["recovery_mode"].as_str() != Some("device-rebuild-only")
        || value["namespace_read_only"].as_bool() != Some(true)
    {
        return Err(malformed("live device rebuild report did not confirm a rebuild-only, read-only namespace"));
    }
    let coherent = if success {
        let new = value["new_device_guid"].as_str().and_then(parse_hex_uuid);
        value["status"].as_str() == Some("completed") && new.is_some() && new != missing
            && value["objects_failed"].as_u64() == Some(0)
    } else {
        matches!(value["status"].as_str(), Some("refused" | "incomplete"))
    };
    if !coherent || value["topology_committed"].as_bool() != Some(success) {
        return Err(malformed("live device rebuild report did not confirm an outcome matching the exit code"));
    }
    Ok(())
}

fn parse_live_filesystem_carrier_receipt(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON filesystem carrier receipt"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) {
        return Err(malformed("live filesystem carrier receipt did not confirm the requested Pool name and UUID"));
    }
    let Some(LivePoolAdminArg::String(dataset)) = route.args.0.get("dataset") else {
        return Err(malformed("missing requested filesystem"));
    };
    // Mount reports a catalog path; unmount reports the qualified name.
    let qualified;
    let expected = if route.operation == "mount" {
        dataset.as_str()
    } else {
        qualified = tidefs_dataset_lifecycle::qualified_dataset_name(route.pool, dataset);
        qualified.as_str()
    };
    if value["ok"].as_bool() != Some(true)
        || value["operation"].as_str() != Some(route.operation)
        || value["dataset"].as_str() != Some(expected)
    {
        return Err(malformed("live filesystem carrier receipt did not confirm the requested operation and filesystem"));
    }
    if route.operation == "mount" {
        let Some(LivePoolAdminArg::String(path)) = route.args.0.get("mountpoint") else {
            return Err(malformed("missing requested filesystem mountpoint"));
        };
        if value["mountpoint"].as_str().map(Path::new) != Some(Path::new(path)) {
            return Err(malformed("live filesystem mount receipt did not confirm the requested mountpoint"));
        }
        let requested_read_only = matches!(route.args.0.get("read_only"), Some(LivePoolAdminArg::Bool(true)));
        if !value["read_only"].as_bool().is_some_and(|read_only| read_only || !requested_read_only) {
            return Err(malformed("live filesystem mount receipt did not confirm an allowed access mode"));
        }
    }
    Ok(value)
}

fn print_live_import_receipt(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<(), LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON Pool import receipt"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) {
        return Err(malformed(
            "live import receipt did not confirm the requested Pool name and UUID",
        ));
    }
    if value["operation"].as_str() != Some("import")
        || value["state"].as_str() != Some("Active")
        || value["already_owned"].as_bool() != Some(true)
    {
        return Err(malformed("live import receipt did not confirm reuse of an active Pool owner"));
    }
    let (Some(kind), Some(pid), Some(read_only)) = (
        value["owner_kind"].as_str(),
        value["pid"].as_u64(),
        value["read_only"].as_bool(),
    ) else {
        return Err(malformed("live import receipt is missing owner details"));
    };
    let mountpoint = match value.get("mountpoint") {
        Some(serde_json::Value::Null) => "not mounted",
        Some(serde_json::Value::String(path)) => path,
        _ => return Err(malformed("live import receipt is missing its mountpoint field")),
    };
    if matches!(route.args.0.get("read_only"), Some(LivePoolAdminArg::Bool(true))) && !read_only {
        return Err(malformed("live import receipt did not confirm the requested read-only mode"));
    }
    if matches!(route.args.0.get("no_mount"), Some(LivePoolAdminArg::Bool(true)))
        && !value["mountpoint"].is_null()
    {
        return Err(malformed("live import receipt did not confirm the requested no-mount mode"));
    }
    if let Some(LivePoolAdminArg::String(requested)) = route.args.0.get("mountpoint") {
        // The owner compares the resolved request with its registered mount
        // and reports that path, not the caller's spelling of it.
        let requested = Path::new(requested).canonicalize().ok();
        let reported = value["mountpoint"].as_str().map(Path::new);
        if requested.is_none() || requested.as_deref() != reported {
            return Err(malformed("live import receipt did not confirm the requested mountpoint"));
        }
    }
    let mode = if read_only { "read-only" } else { "read-write" };
    let outcome = || format!("already imported; reused {kind:?} owner (pid {pid}), {mode}, mountpoint {mountpoint:?}");
    if route.json {
        write_live_pool_lifecycle_json_or_exit(route, &value, &outcome());
    } else {
        let pool = route.pool;
        write_live_pool_lifecycle_text_or_exit(
            route,
            format_args!("pool already imported: {pool}\n  owner:      {kind} (pid {pid})\n  mountpoint: {mountpoint}\n  import mode: {mode}"),
            outcome,
        );
    }
    Ok(())
}

fn print_live_export_receipt(
    body: &LivePoolAdminResponseBody,
    route: &LivePoolRoute<'_>,
) -> Result<(), LiveOwnerRequestError> {
    let malformed = |message| live_admin_error_to_request_error(LivePoolAdminError::malformed(message));
    let LivePoolAdminResponseBody::MachineJson(body) = body else {
        return Err(malformed("expected a machine JSON Pool export receipt"));
    };
    let value = parse_live_owner_machine_json(body)?;
    if !reply_confirms_pool(&value, route) {
        return Err(malformed(
            "live export receipt did not confirm the requested Pool name and UUID",
        ));
    }
    if value["operation"].as_str() != Some("export")
        || value["state"].as_str() != Some("Exported")
        || value["shutdown_requested"].as_bool() != Some(true)
        || value["shutdown_completed"].as_bool() != Some(true)
    {
        return Err(malformed("live export receipt did not confirm completed shutdown and export"));
    }
    let (Some(kind), Some(pid), Some(mountpoint)) = (
        value["owner_kind"].as_str(),
        value["pid"].as_u64(),
        value["mountpoint"].as_str(),
    ) else {
        return Err(malformed("live export receipt is missing owner details"));
    };
    let outcome = "live owner shutdown and Pool export completed";
    if route.json {
        write_live_pool_lifecycle_json_or_exit(route, &value, outcome);
    } else {
        write_live_pool_lifecycle_text_or_exit(
            route,
            format_args!("pool exported: {}\n  owner:      {kind} (pid {pid})\n  mountpoint: {mountpoint}\n  action:     {outcome}", route.pool),
            || format!("{outcome}; {kind:?} owner (pid {pid})"),
        );
    }
    Ok(())
}

fn live_owner_request(
    route: &LivePoolRoute<'_>,
) -> Result<LivePoolAdminRequest, LiveOwnerRequestError> {
    let command = LivePoolAdminCommand::from_parts(route.command, route.operation)
        .map_err(live_admin_error_to_request_error)?;
    let mut request = LivePoolAdminRequest::new(command, route.pool);
    // Both output modes need a structured lifecycle receipt.
    request.output = if route.json
        || matches!(command, LivePoolAdminCommand::PoolImport | LivePoolAdminCommand::PoolExport)
    {
        LivePoolAdminOutput::MachineJson
    } else {
        LivePoolAdminOutput::Human
    };
    if let Some(pool_uuid) = route.pool_uuid {
        request.pool_uuid = Some(hex_uuid(&pool_uuid));
    }
    if !route.json {
        request.byte_units = crate::output::units();
    }
    request.args = route.args.clone();
    Ok(request)
}

fn live_admin_error_to_request_error(err: LivePoolAdminError) -> LiveOwnerRequestError {
    LiveOwnerRequestError::Owner {
        exit_code: err.exit_code,
        message: err.message,
        detail: serde_json::to_value(err.kind).ok(),
    }
}

fn find_live_owner_manifest_at(
    root: &Path,
    route: &LivePoolRoute<'_>,
) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let mut cached_match: Option<serde_json::Value> = None;
    let mut exact_mismatch: Option<String> = None;
    let reachable = |manifest: &serde_json::Value| {
        if route.pool_uuid.is_some() {
            probe_owner_interface(manifest)
        } else {
            Ok(manifest_has_reachable_interface(manifest))
        }
    };

    if let Some(pool_uuid) = route.pool_uuid {
        let manifest_path = owner_manifest_path(root, &pool_uuid);
        if let Some(manifest) = read_manifest_if_exists(&manifest_path)? {
            if manifest_matches_route(&manifest, route) {
                if reachable(&manifest)? {
                    return Ok(manifest);
                }
                cached_match = Some(manifest);
            } else {
                exact_mismatch = Some(format!(
                    "live owner manifest {} does not match pool '{}' uuid {}",
                    manifest_path.display(),
                    route.pool,
                    hex_uuid(&pool_uuid)
                ));
            }
        }
    }

    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(err) => {
            if cached_match.is_some() {
                return Err(cached_without_reachable_interface(route));
            }
            if let Some(message) = exact_mismatch {
                return Err(LiveOwnerRequestError::Unavailable(message));
            }
            return Err(LiveOwnerRequestError::Unavailable(format!(
                "read {}: {err}",
                root.display()
            )));
        }
    };
    for entry in entries {
        let entry = entry.map_err(|err| {
            LiveOwnerRequestError::Unavailable(format!("read {} entry: {err}", root.display()))
        })?;
        let path = entry.path().join("owner.json");
        let Ok(manifest) = read_manifest(&path) else {
            continue;
        };
        if manifest_matches_route(&manifest, route) {
            if reachable(&manifest)? {
                return Ok(manifest);
            }
            if cached_match.is_none() {
                cached_match = Some(manifest);
            }
        }
    }
    if cached_match.is_some() {
        return Err(cached_without_reachable_interface(route));
    }
    if let Some(message) = exact_mismatch {
        return Err(LiveOwnerRequestError::Unavailable(message));
    }
    Err(LiveOwnerRequestError::Unavailable(format!(
        "no live owner manifest for pool '{pool}'",
        pool = route.pool
    )))
}

fn unique_reachable_owner_uuid_by_pool_at(
    root: &Path,
    pool: &str,
) -> Result<[u8; 16], NamedOwnerLookupError> {
    let entries = std::fs::read_dir(root).map_err(|err| {
        NamedOwnerLookupError::Unavailable(format!("read {}: {err}", root.display()))
    })?;
    let mut cached_match = false;
    let mut reachable_uuids = Vec::new();

    for entry in entries {
        let entry = entry.map_err(|err| {
            NamedOwnerLookupError::Unavailable(format!("read {} entry: {err}", root.display()))
        })?;
        let file_type = entry.file_type().map_err(|err| {
            NamedOwnerLookupError::Unavailable(format!(
                "inspect {} entry {}: {err}",
                root.display(),
                entry.path().display()
            ))
        })?;
        if !file_type.is_dir() {
            continue;
        }
        let path = entry.path().join("owner.json");
        match path.try_exists() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(err) => {
                return Err(NamedOwnerLookupError::Unavailable(format!(
                    "inspect live owner manifest {}: {err}",
                    path.display()
                )))
            }
        }
        let manifest = read_manifest(&path)
            .map_err(|err| NamedOwnerLookupError::Unavailable(request_error_message(err)))?;
        if manifest_pool_name(&manifest) != Some(pool) {
            continue;
        }
        cached_match = true;
        let reachable = if manifest_owner_kind(&manifest) == Some("kernel") {
            manifest_has_reachable_interface(&manifest)
        } else if let Ok(socket) = manifest_socket_path(&manifest) {
            match try_connect_owner_socket(&socket) {
                Ok(_) => true,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    // This owner cannot be ruled out. Don't select a sibling.
                    return Err(NamedOwnerLookupError::Unavailable(format!(
                        "connect {}: live owner connection queue is full; retry name-only lookup",
                        socket.display()
                    )));
                }
                Err(_) => false,
            }
        } else {
            false
        };
        if !reachable {
            continue;
        }
        let pool_uuid = manifest_pool_uuid_bytes(&manifest).ok_or_else(|| {
            NamedOwnerLookupError::Unavailable(format!(
                "reachable live owner manifest {} for pool '{pool}' has no valid Pool UUID",
                path.display()
            ))
        })?;
        if !reachable_uuids.contains(&pool_uuid) {
            reachable_uuids.push(pool_uuid);
        }
    }

    reachable_uuids.sort_unstable();
    match reachable_uuids.as_slice() {
        [pool_uuid] => Ok(*pool_uuid),
        [] if cached_match => Err(NamedOwnerLookupError::Unavailable(format!(
            "cached imported-pool state exists for pool '{pool}', but no live owner interface is reachable"
        ))),
        [] => Err(NamedOwnerLookupError::Unavailable(format!(
            "no live owner manifest for pool '{pool}'"
        ))),
        _ => Err(NamedOwnerLookupError::Ambiguous(reachable_uuids)),
    }
}

fn cached_without_reachable_interface(route: &LivePoolRoute<'_>) -> LiveOwnerRequestError {
    let mut message = format!(
        "cached imported-pool state exists for pool '{}', but no live owner interface is reachable",
        route.pool
    );
    if let Some(pool_uuid) = route.pool_uuid {
        message.push_str(&format!(" (uuid {})", hex_uuid(&pool_uuid)));
    }
    LiveOwnerRequestError::Unavailable(message)
}

fn manifest_matches_route(manifest: &serde_json::Value, route: &LivePoolRoute<'_>) -> bool {
    let name_matches = manifest
        .get("pool_name")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|name| name == route.pool);
    if !name_matches {
        return false;
    }

    let Some(pool_uuid) = route.pool_uuid else {
        return true;
    };
    let expected = hex_uuid(&pool_uuid);
    manifest
        .get("pool_uuid")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|uuid| uuid.eq_ignore_ascii_case(&expected))
}

fn owner_interface_reachable_by_uuid_at(
    root: &Path,
    uuid: &[u8; 16],
) -> Result<bool, LiveOwnerRequestError> {
    let manifest_path = owner_manifest_path(root, uuid);
    let Ok(Some(manifest)) = read_manifest_if_exists(&manifest_path) else {
        return Ok(false);
    };
    if !manifest_uuid_matches(&manifest, uuid) {
        return Ok(false);
    }
    probe_owner_interface(&manifest)
}

fn owner_interface_reachable_by_pool_uuid_at(
    root: &Path,
    pool: &str,
    uuid: &[u8; 16],
) -> Result<bool, LiveOwnerRequestError> {
    let expected_uuid = hex_uuid(uuid);
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return Ok(false),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path().join("owner.json");
        match path.try_exists() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => continue,
        }
        let Ok(manifest) = read_manifest(&path) else {
            continue;
        };
        let name_matches = manifest
            .get("pool_name")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|name| name == pool);
        let uuid_matches = manifest
            .get("pool_uuid")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|manifest_uuid| manifest_uuid.eq_ignore_ascii_case(&expected_uuid));
        if name_matches && uuid_matches && probe_owner_interface(&manifest)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn owner_interface_reachable_for_uuid_at(
    root: &Path,
    pool: &str,
    uuid: &[u8; 16],
) -> Result<bool, LiveOwnerRequestError> {
    if owner_interface_reachable_by_uuid_at(root, uuid)? {
        return Ok(true);
    }
    owner_interface_reachable_by_pool_uuid_at(root, pool, uuid)
}

fn owner_record_cached_by_pool_at(root: &Path, pool: &str) -> bool {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return false,
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path().join("owner.json");
        match path.try_exists() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => continue,
        }
        let Ok(manifest) = read_manifest(&path) else {
            continue;
        };
        if manifest_pool_name(&manifest).is_some_and(|name| name == pool) {
            return true;
        }
    }
    false
}

fn owner_record_cached_for_uuid_at(root: &Path, pool: &str, uuid: &[u8; 16]) -> bool {
    match owner_manifest_path(root, uuid).try_exists() {
        Ok(true) => return true,
        Ok(false) => {}
        Err(_) => return true,
    }

    let expected_uuid = hex_uuid(uuid);
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return false,
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path().join("owner.json");
        match path.try_exists() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => continue,
        }
        let Ok(manifest) = read_manifest(&path) else {
            continue;
        };
        let name_matches = manifest_pool_name(&manifest).is_some_and(|name| name == pool);
        let uuid_matches = manifest
            .get("pool_uuid")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|manifest_uuid| manifest_uuid.eq_ignore_ascii_case(&expected_uuid));
        if name_matches && uuid_matches {
            return true;
        }
    }
    false
}

fn named_owner_reachable_or_exit(
    root: &Path,
    command: &str,
    operation: &str,
    pool: &str,
    json: bool,
) -> bool {
    owner_interface_reachable_by_pool_at(root, pool).unwrap_or_else(|error| {
        exit_unavailable(
            LivePoolRoute {
                command,
                operation,
                pool,
                pool_uuid: None,
                json,
                args: LivePoolAdminArgs::default(),
            },
            &request_error_message(error),
        )
    })
}

fn owner_interface_reachable_by_pool_at(
    root: &Path,
    pool: &str,
) -> Result<bool, LiveOwnerRequestError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return Ok(false),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path().join("owner.json");
        match path.try_exists() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => continue,
        }
        let Ok(manifest) = read_manifest(&path) else {
            continue;
        };
        if manifest_pool_name(&manifest) == Some(pool) && probe_owner_interface(&manifest)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
fn owner_interface_reachable_by_pool_backing_dir_at(
    root: &Path,
    pool: &str,
    backing_dir: &Path,
) -> Option<[u8; 16]> {
    owner_interface_reachable_by_backing_dir_at(root, backing_dir).and_then(|(owner_pool, uuid)| {
        if owner_pool == pool {
            Some(uuid)
        } else {
            None
        }
    })
}

#[cfg(test)]
fn cached_owner_by_pool_backing_dir_at(
    root: &Path,
    pool: &str,
    backing_dir: &Path,
) -> Option<[u8; 16]> {
    cached_owner_by_backing_dir_at(root, backing_dir).and_then(|(owner_pool, uuid)| {
        if owner_pool == pool {
            Some(uuid)
        } else {
            None
        }
    })
}

fn owner_interface_reachable_by_backing_dir_at(
    root: &Path,
    backing_dir: &Path,
) -> Option<(String, [u8; 16])> {
    owner_by_backing_dir_at(root, backing_dir, true)
}

fn cached_owner_by_backing_dir_at(root: &Path, backing_dir: &Path) -> Option<(String, [u8; 16])> {
    owner_by_backing_dir_at(root, backing_dir, false)
}

fn imported_owner_by_backing_dir_at(
    root: &Path,
    backing_dir: &Path,
) -> Option<ImportedBackingDirOwner> {
    if let Some((pool, pool_uuid)) = owner_interface_reachable_by_backing_dir_at(root, backing_dir)
    {
        return Some(ImportedBackingDirOwner {
            pool,
            pool_uuid,
            reachable: true,
        });
    }
    cached_owner_by_backing_dir_at(root, backing_dir).map(|(pool, pool_uuid)| {
        ImportedBackingDirOwner {
            pool,
            pool_uuid,
            reachable: false,
        }
    })
}

fn imported_backing_dir_decision_at(
    root: &Path,
    pool: &str,
    backing_dir: &Path,
) -> Option<ImportedBackingDirDecision> {
    imported_owner_by_backing_dir_at(root, backing_dir).map(|owner| {
        if owner.pool == pool {
            ImportedBackingDirDecision::Exact(owner)
        } else {
            ImportedBackingDirDecision::Foreign(owner)
        }
    })
}

fn owner_by_backing_dir_at(
    root: &Path,
    backing_dir: &Path,
    require_reachable_socket: bool,
) -> Option<(String, [u8; 16])> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return None,
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let path = entry.path().join("owner.json");
        match path.try_exists() {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => continue,
        }
        let Ok(manifest) = read_manifest(&path) else {
            continue;
        };
        if !manifest_backing_dir_matches(&manifest, backing_dir) {
            continue;
        }
        let Some(pool_name) = manifest_pool_name(&manifest) else {
            continue;
        };
        let Some(pool_uuid) = manifest_pool_uuid_bytes(&manifest) else {
            continue;
        };
        if require_reachable_socket && !manifest_has_reachable_interface(&manifest) {
            continue;
        }
        return Some((pool_name.to_string(), pool_uuid));
    }
    None
}

fn owner_manifest_path(root: &Path, uuid: &[u8; 16]) -> PathBuf {
    root.join(hex_uuid(uuid)).join("owner.json")
}

fn read_manifest_file(path: &Path) -> io::Result<String> {
    use rustix::fs::{open, Mode, OFlags};

    // A FIFO can block on open before we can inspect it. Check the same
    // descriptor we'll read, so replacing the pathname cannot bypass the check.
    let file = std::fs::File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "manifest must be a regular file",
        ));
    }
    // Read one extra byte to distinguish an exact fit from a truncated record.
    let mut bytes = Vec::new();
    file.take(MAX_LIVE_OWNER_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_LIVE_OWNER_MANIFEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("manifest exceeds {MAX_LIVE_OWNER_MANIFEST_BYTES} bytes"),
        ));
    }
    String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn read_manifest_if_exists(
    path: &Path,
) -> Result<Option<serde_json::Value>, LiveOwnerRequestError> {
    let text = match read_manifest_file(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(LiveOwnerRequestError::Unavailable(format!(
                "read live owner manifest {}: {err}",
                path.display()
            )))
        }
    };
    serde_json::from_str(&text).map(Some).map_err(|err| {
        LiveOwnerRequestError::Unavailable(format!("decode {}: {err}", path.display()))
    })
}

fn read_manifest(path: &Path) -> Result<serde_json::Value, LiveOwnerRequestError> {
    let text = read_manifest_file(path).map_err(|err| {
        LiveOwnerRequestError::Unavailable(format!(
            "read live owner manifest {}: {err}",
            path.display()
        ))
    })?;
    serde_json::from_str(&text).map_err(|err| {
        LiveOwnerRequestError::Unavailable(format!("decode {}: {err}", path.display()))
    })
}

fn manifest_socket_path(manifest: &serde_json::Value) -> Result<PathBuf, LiveOwnerRequestError> {
    manifest
        .get("socket_path")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| {
            LiveOwnerRequestError::Unavailable("live owner manifest has no socket_path".to_string())
        })
}

fn manifest_socket_endpoint(
    manifest: &serde_json::Value,
    route: &LivePoolRoute<'_>,
) -> Result<PathBuf, LiveOwnerRequestError> {
    match manifest_owner_kind(manifest) {
        Some("kernel") => {
            let endpoint = manifest_kernel_uapi_path(manifest)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "undeclared kernel UAPI endpoint".to_string());
            Err(LiveOwnerRequestError::Unavailable(format!(
                "kernel live owner for imported pool '{}' is declared at {endpoint}, but tidefsctl has no kernel UAPI admin client wired yet",
                route.pool
            )))
        }
        Some("fuse" | "ublk" | "daemon" | "userspace") | None => manifest_socket_path(manifest),
        Some(other) => Err(LiveOwnerRequestError::Unavailable(format!(
            "unsupported live owner kind '{other}' for imported pool '{}'",
            route.pool
        ))),
    }
}

fn owner_queue_full(socket: &Path) -> LiveOwnerRequestError {
    LiveOwnerRequestError::Unavailable(format!(
        "connect {}: live owner connection queue is full; retry the command",
        socket.display()
    ))
}

fn probe_owner_interface(manifest: &serde_json::Value) -> Result<bool, LiveOwnerRequestError> {
    if manifest_owner_kind(manifest) == Some("kernel") {
        return Ok(manifest_has_reachable_interface(manifest));
    }
    let Ok(socket) = manifest_socket_path(manifest) else {
        return Ok(false);
    };
    match try_connect_owner_socket(&socket) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => Err(owner_queue_full(&socket)),
        Err(_) => Ok(false),
    }
}

fn manifest_has_reachable_interface(manifest: &serde_json::Value) -> bool {
    if matches!(manifest_owner_kind(manifest), Some("kernel")) {
        return manifest_kernel_uapi_path(manifest).is_some_and(|path| path.exists());
    }
    let Ok(socket_path) = manifest_socket_path(manifest) else {
        return false;
    };
    UnixStream::connect(socket_path).is_ok()
}

fn manifest_owner_kind(manifest: &serde_json::Value) -> Option<&str> {
    manifest
        .get("owner_kind")
        .and_then(serde_json::Value::as_str)
}

fn manifest_kernel_uapi_path(manifest: &serde_json::Value) -> Option<PathBuf> {
    manifest
        .get("kernel_uapi_path")
        .or_else(|| manifest.get("uapi_path"))
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
}

fn manifest_uuid_matches(manifest: &serde_json::Value, uuid: &[u8; 16]) -> bool {
    let expected = hex_uuid(uuid);
    manifest
        .get("pool_uuid")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|manifest_uuid| manifest_uuid.eq_ignore_ascii_case(&expected))
}

fn manifest_pool_uuid_bytes(manifest: &serde_json::Value) -> Option<[u8; 16]> {
    manifest
        .get("pool_uuid")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_hex_uuid)
}

fn manifest_pool_name(manifest: &serde_json::Value) -> Option<&str> {
    manifest
        .get("pool_name")
        .and_then(serde_json::Value::as_str)
}

fn manifest_backing_dir_matches(manifest: &serde_json::Value, backing_dir: &Path) -> bool {
    let Some(manifest_backing_dir) = manifest
        .get("backing_dir")
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    paths_refer_to_same_location(Path::new(manifest_backing_dir), backing_dir)
}

pub(super) fn parse_hex_uuid(value: &str) -> Option<[u8; 16]> {
    if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0_u8; 16];
    for (idx, byte) in out.iter_mut().enumerate() {
        let start = idx * 2;
        let end = start + 2;
        *byte = u8::from_str_radix(&value[start..end], 16).ok()?;
    }
    Some(out)
}

fn paths_refer_to_same_location(left: &Path, right: &Path) -> bool {
    if let (Ok(left), Ok(right)) = (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        return left == right;
    }
    left == right
}

fn pool_runtime_root() -> PathBuf {
    PathBuf::from("/run/tidefs/pools")
}

fn hex_uuid(uuid: &[u8; 16]) -> String {
    uuid.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn write_owner_manifest(root: &Path, socket_path: &Path) {
        let uuid = [0x42; 16];
        let manifest_path = owner_manifest_path(root, &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": socket_path,
            })
            .to_string(),
        )
        .unwrap();
    }

    fn spawn_owner_response(
        listener: UnixListener,
        response: LivePoolAdminResponse,
    ) -> thread::JoinHandle<LivePoolAdminRequest> {
        thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                if line.trim().is_empty() {
                    continue;
                }
                let request: LivePoolAdminRequest = serde_json::from_str(&line).unwrap();
                stream
                    .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                    .unwrap();
                stream.write_all(b"\n").unwrap();
                return request;
            }
            panic!("live-owner test did not receive request");
        })
    }

    fn spawn_owner_raw_response(
        listener: UnixListener,
        response: &'static [u8],
    ) -> thread::JoinHandle<LivePoolAdminRequest> {
        thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                if line.trim().is_empty() {
                    continue;
                }
                let request: LivePoolAdminRequest = serde_json::from_str(&line).unwrap();
                stream.write_all(response).unwrap();
                return request;
            }
            panic!("live-owner test did not receive request");
        })
    }

    #[test]
    fn oversized_request_is_refused_before_sending_bytes() {
        let request = LivePoolAdminRequest::new(
            LivePoolAdminCommand::PoolStatus,
            "x".repeat(MAX_LIVE_POOL_ADMIN_REQUEST_BYTES),
        );
        let mut stream = io::Cursor::new(Vec::new());
        let error = exchange_live_owner_request(&mut stream, &request).unwrap_err();
        assert!(stream.into_inner().is_empty());
        assert!(matches!(error, LiveOwnerRequestError::Owner { exit_code: 2, message, .. }
            if message.contains("request exceeds 1048576 bytes")));
    }

    #[test]
    fn background_readiness_requires_the_launched_pool_identity() {
        let mountpoint = Path::new("/fixture/mount");
        let uuid = "42424242424242424242424242424242";
        for (name, reply_uuid, ready) in [
            ("other", uuid, None),
            ("tank", "aabbccddeeff00112233445566778899", None),
            ("tank", uuid, Some(false)),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("owner.sock");
            let listener = UnixListener::bind(&path).unwrap();
            write_owner_manifest(root.path(), &path);
            let server = spawn_owner_response(listener, LivePoolAdminResponse::ok_machine_json(
                serde_json::json!({
                    "pool_name": name, "pool_uuid": reply_uuid, "pid": 4800,
                    "owner_kind": "fuse", "mountpoint": mountpoint, "access": "ReadWrite",
                }).to_string(),
            ));
            let actual = launched_owner_read_only_at(
                root.path(),
                "tank",
                [0x42; 16],
                4800,
                Some(mountpoint),
                false,
                Instant::now() + Duration::from_secs(2),
            );
            let request = server.join().unwrap();
            assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
            assert_eq!(request.output, LivePoolAdminOutput::MachineJson);
            assert_eq!(request.pool, "tank");
            assert_eq!(request.pool_uuid.as_deref(), Some(uuid));
            assert_eq!(actual, ready, "reply for {name} ({reply_uuid})");
        }
    }

    #[test]
    fn background_readiness_returns_only_an_allowed_effective_access() {
        for (requested, access, expected) in [
            (false, "ReadOnly", Some(true)),
            (true, "ReadOnly", Some(true)),
            (true, "ReadWrite", None),
            (false, "ReopenRequired", None),
            (false, "Unknown", None),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("owner.sock");
            let listener = UnixListener::bind(&path).unwrap();
            write_owner_manifest(root.path(), &path);
            let reply = serde_json::json!({
                "pool_name": "tank", "pool_uuid": hex_uuid(&[0x42; 16]),
                "pid": 4800, "owner_kind": "fuse", "mountpoint": null, "access": access,
            });
            let server = spawn_owner_response(
                listener, LivePoolAdminResponse::ok_machine_json(reply.to_string()),
            );
            let actual = launched_owner_read_only_at(
                root.path(), "tank", [0x42; 16], 4800, None, requested,
                Instant::now() + Duration::from_secs(2),
            );
            server.join().unwrap();
            assert_eq!(actual, expected, "requested_read_only={requested}, access={access}");
        }
    }

    #[test]
    fn background_readiness_closes_a_partial_reply_at_the_startup_deadline() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("owner.sock");
        let listener = UnixListener::bind(&path).unwrap();
        write_owner_manifest(root.path(), &path);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: LivePoolAdminRequest = serde_json::from_str(&line).unwrap();
            assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);

            let response = LivePoolAdminResponse::ok_machine_json(
                serde_json::json!({
                    "pool_name": "tank", "pool_uuid": "42424242424242424242424242424242",
                    "pid": 4800, "owner_kind": "fuse", "mountpoint": null, "access": "ReadWrite",
                })
                .to_string(),
            );
            let reply = format!("{}\n", serde_json::to_string(&response).unwrap());
            let bytes = reply.as_bytes();
            stream.write_all(&bytes[..1]).unwrap();
            // Both gaps are below the original timeout, but their sum is above it.
            thread::sleep(Duration::from_millis(400));
            stream.write_all(&bytes[1..2]).unwrap();
            thread::sleep(Duration::from_millis(400));
            stream.write_all(&bytes[2..])
        });
        let ready = launched_owner_read_only_at(
            root.path(),
            "tank",
            [0x42; 16],
            4800,
            None,
            false,
            Instant::now() + Duration::from_millis(600),
        );
        let late_write = server.join().unwrap();
        assert_eq!(ready, None, "a late reply was accepted as ready");
        assert_eq!(late_write.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn background_readiness_returns_when_the_listener_queue_is_full() {
        use rustix::io::Errno;
        use rustix::net::{
            bind, connect, listen, socket_with, AddressFamily, SocketAddrUnix, SocketFlags,
            SocketType,
        };
        use std::sync::mpsc;

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("owner.sock");
        let address = SocketAddrUnix::new(&path).unwrap();
        let socket = || {
            socket_with(
                AddressFamily::UNIX,
                SocketType::STREAM,
                SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
                None,
            )
            .unwrap()
        };
        let listener = socket();
        bind(&listener, &address).unwrap();
        listen(&listener, 0).unwrap();
        let queued = socket();
        connect(&queued, &address).unwrap();
        assert_eq!(connect(socket(), &address), Err(Errno::AGAIN));
        write_owner_manifest(root.path(), &path);

        let (send, receive) = mpsc::channel();
        let probe = thread::spawn(move || {
            let ready = launched_owner_read_only_at(
                root.path(), "tank", [0x42; 16], 4800, None, false,
                Instant::now() + Duration::from_secs(2),
            );
            send.send(ready).unwrap();
        });
        let before_listener_closed = receive.recv_timeout(Duration::from_secs(1));
        // Release the old blocking probe even when the assertion below fails.
        drop(listener);
        probe.join().unwrap();
        assert_eq!(before_listener_closed, Ok(None), "readiness waited for the full listener");
    }

    #[test]
    fn owner_interface_requires_decodable_manifest_and_reachable_socket() {
        let dir = tempfile::tempdir().unwrap();
        let uuid = [0x42; 16];
        let manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(&manifest_path, b"not json").unwrap();

        assert!(!owner_interface_reachable_by_uuid_at(dir.path(), &uuid).unwrap());

        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();

        assert!(!owner_interface_reachable_by_uuid_at(dir.path(), &uuid).unwrap());
    }

    #[test]
    fn unsupported_live_owner_response_version_precedes_future_shape() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let handle = spawn_owner_raw_response(
            listener,
            b"{\"version\":42,\"exit_code\":\"future\",\"body\":{\"kind\":\"future\"},\"unexpected\":true}\n",
        );
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            } => {
                assert_eq!(exit_code, 2);
                assert_eq!(
                    message,
                    "unsupported live-owner response version 42; expected 1"
                );
                assert_eq!(
                    detail
                        .as_ref()
                        .and_then(|value| value.get("kind"))
                        .and_then(serde_json::Value::as_str),
                    Some("unsupported_version")
                );
                assert_eq!(
                    detail
                        .as_ref()
                        .and_then(|value| value.get("version"))
                        .and_then(serde_json::Value::as_u64),
                    Some(42)
                );
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("reachable owner should return typed version refusal, got {message}");
            }
        }
    }

    #[test]
    fn successful_integrity_json_requires_exact_live_filesystem_evidence() {
        let route = LivePoolRoute {
            command: "pool",
            operation: "integrity-check",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };
        let exact = serde_json::json!({
            "pool": "tank",
            "pool_name": "tank",
            "pool_uuid": hex_uuid(&[0x42; 16]),
            "pass": true,
            "state_source": "live-owner",
            "scope": "filesystem-dataset",
        });
        let response = |value: &serde_json::Value| {
            LivePoolAdminResponse::ok_machine_json(value.to_string())
        };
        assert_eq!(print_live_owner_response(response(&exact), &route).unwrap(), 0);
        for (field, wrong) in [
            ("pool_uuid", serde_json::json!(hex_uuid(&[0x23; 16]))),
            ("pool_name", serde_json::json!("other")),
            ("pool", serde_json::json!("other")),
            ("scope", serde_json::json!("local-pool")),
            ("pass", serde_json::json!(false)),
        ] {
            let mut value = exact.clone();
            value[field] = wrong;
            assert!(print_live_owner_response(response(&value), &route).is_err(), "{value}");
        }
        let mut missing = exact;
        missing.as_object_mut().unwrap().remove("pool_uuid");
        assert!(print_live_owner_response(response(&missing), &route).is_err());
    }

    #[test]
    fn nonzero_integrity_report_preserves_identified_findings_and_exit_status() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let response = LivePoolAdminResponse::command_report_machine_json(
            1,
            serde_json::json!({
                "pool": "tank",
                "pool_name": "tank",
                "pool_uuid": hex_uuid(&[0x42; 16]),
                "pass": false,
                "state_source": "live-owner",
                "scope": "filesystem-dataset",
                "verifier": {"issues": ["corrupt root"]},
            })
            .to_string(),
        );
        let handle = spawn_owner_response(listener, response);
        let route = LivePoolRoute {
            command: "pool",
            operation: "integrity-check",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let exit_code = send_live_owner_request_at(dir.path(), &route).unwrap();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolIntegrityCheck);
        assert_eq!(exit_code, 1);
    }

    #[test]
    fn pool_scrub_machine_report_preserves_findings_and_exit_status() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let response = LivePoolAdminResponse::command_report_machine_json(
            1,
            serde_json::json!({
                "pool": "tank",
                "pool_name": "tank",
                "pool_uuid": hex_uuid(&[0x42; 16]),
                "pass": false,
                "state_source": "live-owner",
                "scope": "mounted-filesystem-content",
                "repair_attempted": false,
                "repair_writeback": false,
                "blocks_scanned": 1,
                "findings": [{
                    "block_id": {"inode_id": 7, "data_version": 3, "kind": "content-chunk"},
                    "outcome": {"kind": "corrupt"},
                }],
            })
            .to_string(),
        );
        let handle = spawn_owner_response(listener, response);
        let route = LivePoolRoute {
            command: "pool",
            operation: "scrub",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let exit_code = send_live_owner_request_at(dir.path(), &route).unwrap();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolScrub);
        assert_eq!(exit_code, 1);
    }

    #[test]
    fn snapshot_inventory_requires_the_selected_pool_even_with_no_rows() {
        let route = LivePoolRoute {
            command: "snapshot",
            operation: "list",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };
        let reply = |uuid| LivePoolAdminResponse::ok_machine_json(serde_json::json!({
            "pool_name": "tank", "pool_uuid": uuid,
            "snapshots": [], "volume_snapshots": [],
        }).to_string());
        let other_pool = reply(hex_uuid(&[0x43; 16]));
        assert!(matches!(print_live_owner_response(other_pool, &route),
            Err(LiveOwnerRequestError::Owner { message, .. }) if message.contains("requested Pool name and UUID")));
        let expected = reply(hex_uuid(&[0x42; 16]));
        assert_eq!(print_live_owner_response(expected, &route).unwrap(), 0);
    }

    #[test]
    fn snapshot_property_report_refuses_another_pool_or_snapshot() {
        let route = LivePoolRoute {
            command: "snapshot",
            operation: "get",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: live_admin_args([("target", LivePoolAdminArg::String("root@saved".into()))]),
        };
        let requested_uuid = hex_uuid(&[0x42; 16]);
        let other_uuid = hex_uuid(&[0x43; 16]);
        for (uuid, target, diagnostic) in [
            (&other_uuid, "root@saved", "requested Pool name and UUID"),
            (&requested_uuid, "child@saved", "requested snapshot"),
        ] {
            let reply = LivePoolAdminResponse::ok_machine_json(serde_json::json!({
                "ok": true, "operation": "get", "type": "snapshot", "name": target,
                "pool": "tank", "pool_name": "tank", "pool_uuid": uuid, "items": [],
            }).to_string());
            assert!(matches!(print_live_owner_response(reply, &route),
                Err(LiveOwnerRequestError::Owner { message, .. }) if message.contains(diagnostic)));
        }
    }

    #[test]
    fn snapshot_property_report_does_not_publish_values_after_failure() {
        use serde_json::json;

        let refusal = "snapshot 'saved' not found";
        let replies = [
            (LivePoolAdminResponse::command_report_machine_json(1, json!({
                "ok": true, "property": "state.generation", "value": 3,
            }).to_string()), true),
            (LivePoolAdminResponse::error_machine_json(1, refusal, json!({
                "items": [{"property": "state.generation", "value": 3}],
            }).to_string()), true),
            (LivePoolAdminResponse::error_machine_json(1, refusal, json!({"ok": true}).to_string()), true),
            (LivePoolAdminResponse::error_machine_json(1, refusal, json!({"display_value": "3"}).to_string()), true),
            (LivePoolAdminResponse::error_machine_json(1, refusal, "[]"), true),
            (LivePoolAdminResponse::error_machine_json(1, refusal, json!({"kind": "missing_snapshot"}).to_string()), false),
            (LivePoolAdminResponse::error(1, refusal), false),
        ];
        for (reply, malformed) in replies {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("owner.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            write_owner_manifest(dir.path(), &socket);
            let owner = spawn_owner_response(listener, reply);
            let route = LivePoolRoute {
                command: "snapshot",
                operation: "get",
                pool: "tank",
                pool_uuid: Some([0x42; 16]),
                json: true,
                args: live_admin_args([
                    ("target", LivePoolAdminArg::String("root@saved".into())),
                    ("property", LivePoolAdminArg::String("state.generation".into())),
                ]),
            };
            let result = send_live_owner_request_at(dir.path(), &route);
            let request = owner.join().unwrap();
            assert_eq!(request.command, LivePoolAdminCommand::SnapshotGet);
            if malformed {
                assert!(matches!(result, Err(LiveOwnerRequestError::Owner { ref message, ref detail, .. })
                    if message.contains("failed live snapshot get must carry an error")
                        && detail.as_ref().is_none_or(|value| value.get("items").is_none() && value.get("value").is_none())), "{result:?}");
            } else {
                assert!(matches!(result, Err(LiveOwnerRequestError::Owner { exit_code: 1, ref message, .. })
                    if message == refusal), "{result:?}");
            }
        }
    }

    #[test]
    fn snapshot_property_report_requires_the_requested_selection() {
        use serde_json::json;

        let single = json!({"property": "state.generation", "value": 3});
        let all = json!({"items": [single.clone()]});
        for (requested, fields, accepted) in [
            ("state.generation", single.clone(), true),
            ("snapshot.source_generation", single.clone(), false),
            ("state.generation", all.clone(), false),
            ("all", single, false),
            ("all", all, true),
            ("all", json!({"items": []}), false),
            ("all", json!({"items": [{"property": "state.generation"}]}), false),
            ("state.generation", json!({"property": "state.generation"}), false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("owner.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            write_owner_manifest(dir.path(), &socket);
            let mut report = fields;
            report.as_object_mut().unwrap().extend([
                ("ok".into(), json!(true)), ("operation".into(), json!("get")),
                ("type".into(), json!("snapshot")), ("name".into(), json!("root@saved")),
                ("pool".into(), json!("tank")), ("pool_name".into(), json!("tank")),
                ("pool_uuid".into(), json!(hex_uuid(&[0x42; 16]))),
            ]);
            let owner = spawn_owner_response(listener, LivePoolAdminResponse::ok_machine_json(report.to_string()));
            let route = LivePoolRoute {
                command: "snapshot",
                operation: "get",
                pool: "tank",
                pool_uuid: Some([0x42; 16]),
                json: true,
                args: live_admin_args([
                    ("target", LivePoolAdminArg::String("root@saved".into())),
                    ("property", LivePoolAdminArg::String(requested.into())),
                ]),
            };
            let result = send_live_owner_request_at(dir.path(), &route);
            let request = owner.join().unwrap();
            assert_eq!(request.command, LivePoolAdminCommand::SnapshotGet);
            assert_eq!(request.args.0.get("property"), route.args.0.get("property"));
            if accepted {
                assert_eq!(result.unwrap(), 0, "{report}");
            } else {
                assert!(matches!(result, Err(LiveOwnerRequestError::Owner { ref message, .. })
                    if message.contains("requested property selection")), "{requested}: {report}: {result:?}");
            }
        }
    }

    #[test]
    fn device_property_report_requires_exact_pool_and_valid_member() {
        let member = hex_uuid(&[0x81; 16]);
        let route = LivePoolRoute {
            command: "device",
            operation: "get",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: live_admin_args([
                ("member", LivePoolAdminArg::String(member.clone())),
                ("property", LivePoolAdminArg::String("all".into())),
            ]),
        };
        let uuid = hex_uuid(&[0x42; 16]);
        let report = serde_json::json!({
            "ok": true, "operation": "get", "type": "device", "name": member,
            "pool": "tank", "pool_name": "tank", "pool_uuid": uuid,
            "items": [{"property": "identity.guid", "value": member}],
        });
        for (field, wrong, diagnostic) in [
            ("pool_uuid", serde_json::json!(hex_uuid(&[0x43; 16])), "requested Pool name and UUID"),
            ("pool_uuid", serde_json::Value::Null, "requested Pool name and UUID"),
            ("pool", serde_json::json!("other"), "requested Pool name and UUID"),
            ("name", serde_json::json!("bad-guid"), "resolved member GUID"),
        ] {
            let mut value = report.clone();
            value[field] = wrong;
            let reply = LivePoolAdminResponse::ok_machine_json(value.to_string());
            assert!(matches!(print_live_owner_response(reply, &route),
                Err(LiveOwnerRequestError::Owner { message, .. }) if message.contains(diagnostic)));
        }
        let reply = LivePoolAdminResponse::ok_machine_json(report.to_string());
        assert_eq!(parse_live_device_property_report(&reply.body, &route).unwrap(), report);
    }

    #[test]
    fn named_block_close_confirmation_requires_the_exact_target_and_success() {
        for (command, operation, prefix) in [
            ("volume", "detach", "Detached "),
            ("volume", "attach", "block export stopped: "),
            ("block", "attach", "block export stopped: "),
        ] {
            let route = LivePoolRoute {
                command,
                operation,
                pool: "tank",
                pool_uuid: Some([0x42; 16]),
                json: false,
                args: live_admin_args([("volume", LivePoolAdminArg::String("parent/vol".into()))]),
            };
            let matching = format!("{prefix}tank/parent/vol");
            let receipt = LivePoolAdminResponse::ok_text(&matching);
            assert_eq!(named_block_close_confirmation(&receipt, &route, prefix).unwrap(), matching);
            for response in [
                LivePoolAdminResponse::ok_text(format!("{prefix}other/parent/vol")),
                LivePoolAdminResponse::ok_text(format!("{matching}-other")),
                LivePoolAdminResponse::ok_machine_json("{}"),
                LivePoolAdminResponse { exit_code: 1, ..receipt },
            ] {
                let error = print_live_owner_response(response, &route).unwrap_err();
                assert!(matches!(error, LiveOwnerRequestError::Owner { exit_code: 2, .. }), "{error:?}");
            }
        }
    }

    #[test]
    fn filesystem_carrier_receipts_require_the_exact_request() {
        for operation in ["mount", "unmount"] {
            let route = LivePoolRoute {
                command: "filesystem",
                operation,
                pool: "tank",
                pool_uuid: Some([0x42; 16]),
                json: true,
                args: live_admin_args([
                    ("dataset", LivePoolAdminArg::String("child".into())),
                    ("mountpoint", LivePoolAdminArg::String("/mnt/child".into())),
                    ("read_only", LivePoolAdminArg::Bool(true)),
                ]),
            };
            let expected_dataset = if operation == "mount" { "child" } else { "tank/child" };
            let report = serde_json::json!({
                "ok": true, "operation": operation, "dataset": expected_dataset,
                "pool_name": "tank", "pool_uuid": hex_uuid(&[0x42; 16]),
                "mountpoint": "/mnt/child", "read_only": true,
            });
            let reply = LivePoolAdminResponse::ok_machine_json(report.to_string());
            assert_eq!(parse_live_filesystem_carrier_receipt(&reply.body, &route).unwrap(), report);
            let mut cases = vec![
                ("pool_uuid", serde_json::json!(hex_uuid(&[0x43; 16]))),
                ("dataset", serde_json::json!("other")),
                ("operation", serde_json::json!("status")),
            ];
            if operation == "mount" {
                cases.extend([
                    ("mountpoint", serde_json::json!("/mnt/other")),
                    ("read_only", serde_json::json!(false)),
                ]);
            }
            for (field, wrong) in cases {
                let mut value = report.clone();
                value[field] = wrong;
                assert!(print_live_owner_response(
                    LivePoolAdminResponse::ok_machine_json(value.to_string()), &route,
                ).is_err(), "accepted mismatched {field} for {operation}");
            }
            assert!(print_live_owner_response(
                LivePoolAdminResponse::command_report_machine_json(1, report.to_string()), &route,
            ).is_err(), "accepted a receipt on failed {operation}");
        }
    }

    #[test]
    fn snapshot_scrub_rejects_another_pools_report_even_after_a_failed_scan() {
        let route = LivePoolRoute {
            command: "snapshot",
            operation: "scrub",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };
        for exit in [0, 1] {
            let response = LivePoolAdminResponse::command_report_machine_json(exit, serde_json::json!({
                "pool": "tank",
                "pool_name": "tank",
                "pool_uuid": hex_uuid(&[0x43; 16]),
                "pass": exit == 0,
            }).to_string());
            assert!(matches!(print_live_owner_response(response, &route),
                Err(LiveOwnerRequestError::Owner { message, .. })
                    if message.contains("did not confirm the requested Pool name and UUID")));
        }
    }

    #[test]
    fn snapshot_scrub_requires_the_requested_target_and_scan_verdict() {
        use serde_json::json;

        for (requested, fields, exit, expected_error) in [
            ("root@saved", json!({"snapshot": "tank@saved", "pass": true}), 0, None),
            ("root@saved", json!({"snapshot": "tank@other", "pass": true}), 0, Some("requested snapshot")),
            ("child@saved", json!({"snapshot": "tank/child@saved", "pass": false}), 1, None),
            ("child@saved", json!({"snapshot": "tank/other@saved", "pass": false}), 1, Some("requested snapshot")),
            ("disk@saved", json!({"target": "tank/disk@saved", "pass": true}), 0, None),
            ("disk@saved", json!({"target": "tank/disk@other", "pass": false}), 1, Some("requested snapshot")),
            ("root@missing", json!({"target": "tank/root@missing", "scope": null, "pass": false}), 1, None),
            ("disk@saved", json!({"target": "tank/disk@saved", "snapshot": "tank/disk@other", "pass": true}), 0, Some("requested snapshot")),
            ("disk@saved", json!({"pass": true}), 0, Some("requested snapshot")),
            ("disk@saved", json!({"target": "tank/disk@saved", "pass": true}), 1, Some("exit status")),
            ("disk@saved", json!({"target": "tank/disk@saved", "pass": false}), 0, Some("exit status")),
            ("disk@saved", json!({"target": "tank/disk@saved"}), 1, Some("exit status")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let socket_path = dir.path().join("owner.sock");
            let listener = UnixListener::bind(&socket_path).unwrap();
            write_owner_manifest(dir.path(), &socket_path);
            let mut report = fields;
            report["pool"] = json!("tank");
            report["pool_name"] = json!("tank");
            report["pool_uuid"] = json!(hex_uuid(&[0x42; 16]));
            let response = LivePoolAdminResponse::command_report_machine_json(exit, report.to_string());
            let owner = spawn_owner_response(listener, response);
            let route = LivePoolRoute {
                command: "snapshot",
                operation: "scrub",
                pool: "tank",
                pool_uuid: Some([0x42; 16]),
                json: true,
                args: live_admin_args([("target", LivePoolAdminArg::String(requested.into()))]),
            };

            let result = send_live_owner_request_at(dir.path(), &route);
            let request = owner.join().unwrap();
            assert_eq!(request.command, LivePoolAdminCommand::SnapshotScrub);
            assert_eq!(request.args.0.get("target"), route.args.0.get("target"));
            if let Some(expected) = expected_error {
                assert!(matches!(result, Err(LiveOwnerRequestError::Owner { ref message, .. })
                    if message.contains(expected)), "{report}: {result:?}");
            } else {
                assert_eq!(result.unwrap(), exit, "{report}");
            }
        }
    }

    #[test]
    fn pool_repair_machine_report_uses_typed_live_owner_route() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let response = LivePoolAdminResponse::command_report_machine_json(
            0,
            serde_json::json!({
                "pool": "tank",
                "pool_name": "tank",
                "pool_uuid": hex_uuid(&[0x42; 16]),
                "pass": true,
                "state_source": "live-owner",
                "outcome": "completed",
                "repair_attempted": true,
                "repair_completed": true,
                "repair_writeback": true,
                "previous_receipt_generation": 7,
                "replacement_receipt_generation": 8,
            })
            .to_string(),
        );
        let handle = spawn_owner_response(listener, response);
        let route = LivePoolRoute {
            command: "pool",
            operation: "repair",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let exit_code = send_live_owner_request_at(dir.path(), &route).unwrap();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolRepair);
        assert_eq!(request.output, LivePoolAdminOutput::MachineJson);
        assert_eq!(request.pool, "tank");
        assert_eq!(exit_code, 0);
    }

    #[test]
    fn nonzero_human_report_preserves_body_and_exit_status() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let handle = spawn_owner_response(
            listener,
            LivePoolAdminResponse::command_report_text(
                1,
                "pool integrity-check: tank\n  pass: no\n  issues: corrupt root",
            ),
        );
        let route = LivePoolRoute {
            command: "pool",
            operation: "integrity-check",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let exit_code = send_live_owner_request_at(dir.path(), &route).unwrap();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolIntegrityCheck);
        assert_eq!(exit_code, 1);
    }

    #[test]
    fn zero_exit_error_live_owner_response_is_typed_malformed() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let mut response = LivePoolAdminResponse::error(1, "owner failed");
        response.exit_code = 0;
        let handle = spawn_owner_response(listener, response);
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            } => {
                assert_eq!(exit_code, 2);
                assert_eq!(
                    message,
                    "live-owner response exit code is inconsistent with response body"
                );
                assert_eq!(
                    detail
                        .as_ref()
                        .and_then(|value| value.get("kind"))
                        .and_then(serde_json::Value::as_str),
                    Some("malformed")
                );
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("reachable owner should return typed malformed refusal, got {message}");
            }
        }
    }

    #[test]
    #[cfg(feature = "replication-io")]
    fn live_owner_byte_response_rejects_declared_length_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let response = LivePoolAdminResponse::ok_bytes_hex("00", 2);
        let handle = spawn_owner_response(listener, response);
        let route = LivePoolRoute {
            command: "snapshot",
            operation: "send",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::SnapshotSend);
        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            } => {
                assert_eq!(exit_code, 2);
                assert_eq!(
                    message,
                    "live-owner byte response length mismatch: declared 2, decoded 1"
                );
                assert_eq!(
                    detail
                        .as_ref()
                        .and_then(|value| value.get("kind"))
                        .and_then(serde_json::Value::as_str),
                    Some("malformed")
                );
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("reachable owner should return typed malformed refusal, got {message}");
            }
        }
    }

    #[test]
    fn empty_live_owner_response_preserves_typed_malformed_detail() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let handle = spawn_owner_raw_response(listener, b"\n");
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            } => {
                assert_eq!(exit_code, 2);
                assert_eq!(message, "empty live-owner response");
                assert_eq!(
                    detail
                        .as_ref()
                        .and_then(|value| value.get("kind"))
                        .and_then(serde_json::Value::as_str),
                    Some("malformed")
                );
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("reachable owner should return typed malformed refusal, got {message}");
            }
        }
    }

    #[test]
    fn undecodable_live_owner_response_preserves_typed_malformed_detail() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let handle = spawn_owner_raw_response(listener, b"not-json\n");
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            } => {
                assert_eq!(exit_code, 2);
                assert!(message.starts_with("decode live-owner response:"));
                assert_eq!(
                    detail
                        .as_ref()
                        .and_then(|value| value.get("kind"))
                        .and_then(serde_json::Value::as_str),
                    Some("malformed")
                );
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("reachable owner should return typed malformed refusal, got {message}");
            }
        }
    }

    #[test]
    fn unknown_live_owner_response_field_preserves_typed_malformed_detail() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let handle = spawn_owner_raw_response(
            listener,
            b"{\"version\":1,\"exit_code\":0,\"body\":{\"kind\":\"text\",\"value\":\"ok\"},\"unexpected\":true}\n",
        );
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            } => {
                assert_eq!(exit_code, 2);
                assert!(message.starts_with("decode live-owner response:"));
                assert!(message.contains("unknown field `unexpected`"));
                assert_eq!(
                    detail
                        .as_ref()
                        .and_then(|value| value.get("kind"))
                        .and_then(serde_json::Value::as_str),
                    Some("malformed")
                );
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("reachable owner should return typed malformed refusal, got {message}");
            }
        }
    }

    #[test]
    fn invalid_live_owner_error_machine_json_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let handle = spawn_owner_response(
            listener,
            LivePoolAdminResponse::error_machine_json(1, "owner failed", "not-json"),
        );
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            } => {
                assert_eq!(exit_code, 2);
                assert!(message.starts_with("decode live-owner machine JSON:"));
                assert!(detail.is_none());
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("reachable owner should fail closed on malformed detail, got {message}");
            }
        }
    }

    #[test]
    fn pool_destroy_live_owner_request_preserves_destroy_boundary_args() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let handle = spawn_owner_response(
            listener,
            LivePoolAdminResponse::error_machine_json(
                1,
                "destroy refused",
                serde_json::json!({
                    "code": "live-owner-pool-destroy-refused",
                    "ok": false, "operation": "destroy", "pool_name": "tank",
                    "pool_uuid": "42424242424242424242424242424242",
                    "state": "DestroyRefusedLiveOwner", "mounted_dataset_refusal": false,
                    "shutdown_requested": false, "label_superblock_action": "none",
                    "force_requested": true,
                    "zero_superblock_requested": true
                })
                .to_string(),
            ),
        );
        let route = LivePoolRoute {
            command: "pool",
            operation: "destroy",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: live_admin_args([
                ("force", LivePoolAdminArg::Bool(true)),
                ("zero_superblock", LivePoolAdminArg::Bool(true)),
            ]),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolDestroy);
        assert_eq!(
            request.pool_uuid.as_deref(),
            Some("42424242424242424242424242424242")
        );
        assert_eq!(
            request.args.0.get("force"),
            Some(&LivePoolAdminArg::Bool(true))
        );
        assert_eq!(
            request.args.0.get("zero_superblock"),
            Some(&LivePoolAdminArg::Bool(true))
        );
        match err {
            LiveOwnerRequestError::Owner {
                message, detail, ..
            } => {
                assert_eq!(message, "destroy refused");
                assert_eq!(
                    detail
                        .as_ref()
                        .and_then(|value| value.get("code"))
                        .and_then(serde_json::Value::as_str),
                    Some("live-owner-pool-destroy-refused")
                );
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("reachable owner should receive destroy request, got {message}");
            }
        }
    }

    #[test]
    fn block_attach_live_owner_route_builds_typed_request() {
        let route = LivePoolRoute {
            command: "block",
            operation: "attach",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: live_admin_args([
                ("volume", LivePoolAdminArg::String("vol".to_string())),
                ("queue_depth", LivePoolAdminArg::U64(64)),
            ]),
        };

        let request = live_owner_request(&route).expect("build block live-owner request");

        assert_eq!(request.command, LivePoolAdminCommand::BlockAttach);
        assert_eq!(request.output, LivePoolAdminOutput::MachineJson);
        assert_eq!(
            request.pool_uuid.as_deref(),
            Some("42424242424242424242424242424242")
        );
        assert_eq!(
            request.args.0.get("volume"),
            Some(&LivePoolAdminArg::String("vol".to_string()))
        );
    }

    #[test]
    fn send_live_owner_request_rejects_unsupported_command_before_manifest_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let route = LivePoolRoute {
            command: "pool",
            operation: "unknown",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();

        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail,
            } => {
                assert_eq!(exit_code, 1);
                assert_eq!(
                    message,
                    "unsupported live-owner command tidefsctl pool unknown"
                );
                let detail = detail.expect("typed unsupported-command detail");
                assert_eq!(
                    detail.get("kind").and_then(serde_json::Value::as_str),
                    Some("unsupported_command")
                );
                assert_eq!(
                    detail.get("command").and_then(serde_json::Value::as_str),
                    Some("pool")
                );
                assert_eq!(
                    detail.get("operation").and_then(serde_json::Value::as_str),
                    Some("unknown")
                );
            }
            LiveOwnerRequestError::Unavailable(message) => {
                panic!("unsupported route should fail before socket lookup, got {message}");
            }
        }
    }

    #[test]
    fn status_json_refusal_names_unavailable_owner_and_unsupported_local_mode() {
        let json = no_live_status_refusal_json("device", "status", "tank");

        assert_eq!(json["ok"], false);
        assert_eq!(json["command"], "device");
        assert_eq!(json["operation"], "status");
        assert_eq!(json["pool_name"], "tank");
        assert_eq!(
            json.get("source_classification")
                .and_then(serde_json::Value::as_str),
            Some(super::super::classification::StatusSource::UnavailableLiveOwner.label())
        );
        assert_eq!(
            json.get("local_mode_classification")
                .and_then(serde_json::Value::as_str),
            Some(super::super::classification::StatusSource::UnsupportedLocalMode.label())
        );
        assert!(json["error"].as_str().is_some_and(|error| {
            error.contains("no live status evidence obtained")
                && error.contains("cached local metadata is non-authoritative")
        }));
        assert!(json["recovery"]
            .as_str()
            .is_some_and(|recovery| recovery.contains("start or repair")));

        let output = no_live_status_refusal_lines("device", "status", "tank").join("\n");
        assert!(output.contains("no live status evidence obtained"));
        assert!(output.contains("[source:unavailable-live-owner]"));
        assert!(output.contains("[source:unsupported-local-mode]"));
        assert!(output.contains("cached local metadata"));
        assert!(output.contains("non-authoritative"));
    }

    #[test]
    fn live_pool_status_reaches_owner_and_classifies_typed_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let owner_error = LivePoolAdminError::unsupported_command("pool", "status");
        let machine_json = serde_json::to_string(&owner_error.kind).unwrap();
        let handle = spawn_owner_response(
            listener,
            LivePoolAdminResponse::error_machine_json(
                owner_error.exit_code,
                owner_error.message,
                machine_json,
            ),
        );
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        assert_eq!(request.output, LivePoolAdminOutput::MachineJson);
        let (message, detail) = match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail: Some(detail),
            } => {
                assert_eq!(exit_code, 1);
                assert_eq!(detail["kind"], "unsupported_command");
                assert_eq!(detail["command"], "pool");
                assert_eq!(detail["operation"], "status");
                (message, detail)
            }
            other => panic!("expected typed live-owner refusal, got {other:?}"),
        };

        let mut value = live_owner_error_detail_json(&route, &message, &detail);

        annotate_live_owner_status_refusal_json(&route, Some(&detail), &mut value);

        assert_eq!(value["source_classification"], "source:live-owner");
        assert_eq!(value["owner_response"], "refused");
        assert_eq!(value["scope"], "local-pool");
        assert_eq!(value["status_facts_accepted"], false);

        let output = live_owner_status_refusal_human_lines(&route, Some(&detail)).join("\n");
        assert!(output.contains("path:       tidefsctl pool status"));
        assert!(output.contains("scope:      local-pool"));
        assert!(output.contains("response:   refused"));
        assert!(output.contains("no pool status facts were accepted"));
        assert!(!output.trim_start().starts_with('{'));
    }

    #[test]
    fn pool_status_refusal_requires_exact_owner_detail() {
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: None,
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        for detail in [
            None,
            Some(serde_json::json!("malformed")),
            Some(serde_json::json!({"kind": "malformed"})),
            Some(serde_json::json!({
                "kind": "unsupported_command",
                "command": "device",
                "operation": "status",
            })),
            Some(serde_json::json!({
                "kind": "unsupported_command",
                "command": "pool",
                "operation": "remove",
            })),
            Some(serde_json::json!({
                "kind": "owner_busy",
                "command": "pool",
                "operation": "status",
                "retryable": false,
            })),
            Some(serde_json::json!({
                "kind": "owner_busy",
                "command": "device",
                "operation": "status",
                "retryable": true,
            })),
        ] {
            let mut value = serde_json::json!({"ok": false});

            annotate_live_owner_status_refusal_json(&route, detail.as_ref(), &mut value);

            assert!(value.get("owner_response").is_none());
            assert!(value.get("status_facts_accepted").is_none());
            assert!(live_owner_status_refusal_human_lines(&route, detail.as_ref()).is_empty());
        }
    }

    #[test]
    fn device_status_refusal_remains_generic() {
        let route = LivePoolRoute {
            command: "device",
            operation: "status",
            pool: "tank",
            pool_uuid: None,
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        for (name, detail) in [
            ("missing", None),
            ("malformed", Some(serde_json::json!({"kind": "malformed"}))),
            (
                "unsupported-version",
                Some(serde_json::json!({
                    "kind": "unsupported_version",
                    "version": 42,
                })),
            ),
            (
                "exact-device-status",
                Some(serde_json::json!({
                    "kind": "unsupported_command",
                    "command": "device",
                    "operation": "status",
                })),
            ),
            (
                "wrong-command",
                Some(serde_json::json!({
                    "kind": "unsupported_command",
                    "command": "cluster",
                    "operation": "status",
                })),
            ),
            (
                "wrong-operation",
                Some(serde_json::json!({
                    "kind": "unsupported_command",
                    "command": "device",
                    "operation": "remove",
                })),
            ),
        ] {
            let mut value = serde_json::json!({"ok": false});

            annotate_live_owner_status_refusal_json(&route, detail.as_ref(), &mut value);

            assert!(
                value.get("owner_response").is_none(),
                "{name} owner error must not be classified as a status refusal"
            );
            assert!(
                value.get("status_facts_accepted").is_none(),
                "{name} owner error must not gain status-refusal fields"
            );
            assert!(
                live_owner_status_refusal_human_lines(&route, detail.as_ref()).is_empty(),
                "{name} owner error must not render exact-refusal lines"
            );
        }
    }

    #[test]
    fn device_status_reaches_owner_and_preserves_typed_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let owner_error = LivePoolAdminError::unsupported_command("device", "status");
        let machine_json = serde_json::to_string(&owner_error.kind).unwrap();
        let handle = spawn_owner_response(
            listener,
            LivePoolAdminResponse::error_machine_json(
                owner_error.exit_code,
                owner_error.message,
                machine_json,
            ),
        );
        let route = LivePoolRoute {
            command: "device",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let err = send_live_owner_request_at(dir.path(), &route).unwrap_err();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::DeviceStatus);
        assert_eq!(request.output, LivePoolAdminOutput::MachineJson);
        match err {
            LiveOwnerRequestError::Owner {
                exit_code,
                message,
                detail: Some(detail),
            } => {
                assert_eq!(exit_code, 1);
                assert_eq!(
                    message,
                    "unsupported live-owner command tidefsctl device status"
                );
                assert_eq!(detail["kind"], "unsupported_command");
                assert_eq!(detail["command"], "device");
                assert_eq!(detail["operation"], "status");
            }
            other => panic!("expected typed live-owner refusal, got {other:?}"),
        }
    }

    #[test]
    fn live_owner_status_json_is_annotated_when_owner_omits_source() {
        let route = LivePoolRoute {
            command: "device",
            operation: "status",
            pool: "tank",
            pool_uuid: None,
            json: true,
            args: LivePoolAdminArgs::default(),
        };
        let mut value = serde_json::json!({"ok": true, "devices": []});

        annotate_live_owner_status_json(&route, &mut value);

        assert_eq!(
            value
                .get("source_classification")
                .and_then(serde_json::Value::as_str),
            Some(super::super::classification::StatusSource::LiveOwner.label())
        );
        assert_eq!(value["devices"], serde_json::json!([]));
        assert!(value.get("scope").is_none());
    }

    #[test]
    fn live_pool_status_json_carries_local_scope() {
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: None,
            json: true,
            args: LivePoolAdminArgs::default(),
        };
        let mut value = serde_json::json!({
            "pool_name": "tank",
            "state": "Active",
            "statfs": {"total_blocks": 1024, "free_blocks": 768},
        });

        annotate_live_owner_status_json(&route, &mut value);

        assert_eq!(value["source_classification"], "source:live-owner");
        assert_eq!(value["scope"], "local-pool");
        assert_eq!(value["state"], "Active");
        assert_eq!(value["statfs"]["free_blocks"], 768);
    }

    #[test]
    fn live_pool_status_reaches_owner_through_typed_socket_path() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        write_owner_manifest(dir.path(), &socket_path);
        let handle = spawn_owner_response(
            listener,
            LivePoolAdminResponse::ok_machine_json(
                serde_json::json!({
                    "pool_name": "tank",
                    "pool_uuid": "42424242424242424242424242424242",
                    "state": "Active",
                    "statfs": {"total_blocks": 1024, "free_blocks": 768},
                })
                .to_string(),
            ),
        );
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        send_live_owner_request_at(dir.path(), &route).unwrap();
        let request = handle.join().unwrap();

        assert_eq!(request.command, LivePoolAdminCommand::PoolStatus);
        assert_eq!(request.output, LivePoolAdminOutput::MachineJson);
        assert_eq!(
            request.pool_uuid.as_deref(),
            Some("42424242424242424242424242424242")
        );
    }

    #[test]
    fn live_owner_status_text_json_carries_concise_source() {
        let route = LivePoolRoute {
            command: "cluster",
            operation: "status",
            pool: "tank",
            pool_uuid: None,
            json: true,
            args: LivePoolAdminArgs::default(),
        };

        let value = live_owner_status_text_json(&route, "healthy");

        assert_eq!(value["text"], "healthy");
        assert_eq!(value["command"], "cluster");
        assert_eq!(value["operation"], "status");
        assert_eq!(value["pool_name"], "tank");
        assert_eq!(value["source_classification"], "source:live-owner");
        assert!(value.get("scope").is_none());
    }

    #[test]
    fn live_owner_machine_json_human_lines_preserve_status_source() {
        let route = LivePoolRoute {
            command: "device",
            operation: "status",
            pool: "tank",
            pool_uuid: None,
            json: false,
            args: LivePoolAdminArgs::default(),
        };
        let value = serde_json::json!({
            "ok": true,
            "text": "live status\n\nready",
        });

        let lines = live_owner_machine_json_human_lines(&route, &value);
        let output = lines.join("\n");
        let expected_source = format!(
            "source_classification: {}",
            super::super::classification::StatusSource::LiveOwner.label()
        );

        assert!(output.contains("path:       tidefsctl device status"));
        assert!(lines.iter().any(|line| line == &expected_source));
        assert!(lines.iter().any(|line| line == "live status"));
        assert!(lines.iter().any(|line| line == "ready"));
        assert!(!output.trim_start().starts_with('{'));
    }

    #[test]
    fn live_pool_status_is_operator_readable_by_default() {
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: None,
            json: false,
            args: LivePoolAdminArgs::default(),
        };
        let value = serde_json::json!({
            "text": "pool: tank\nstate: Active",
        });

        let lines = live_owner_machine_json_human_lines(&route, &value);
        let output = lines.join("\n");

        assert!(output.contains("path:       tidefsctl pool status"));
        assert!(output.contains("scope:      local-pool"));
        assert!(output.contains("source_classification: source:live-owner"));
        assert!(lines.iter().any(|line| line == "pool: tank"));
        assert!(lines.iter().any(|line| line == "state: Active"));
        assert!(!output.trim_start().starts_with('{'));
    }

    #[test]
    fn live_owner_machine_json_human_lines_avoid_raw_json_fallback() {
        let route = LivePoolRoute {
            command: "dataset",
            operation: "list",
            pool: "tank",
            pool_uuid: None,
            json: false,
            args: LivePoolAdminArgs::default(),
        };
        let value = serde_json::json!({
            "ok": true,
            "devices": [],
        });

        let lines = live_owner_machine_json_human_lines(&route, &value);
        let output = lines.join("\n");

        assert!(!output.contains("devices"));
        assert!(!output.contains("[]"));
        assert!(output.contains("--json"));
    }

    #[test]
    fn cached_owner_record_for_uuid_does_not_require_reachable_socket() {
        let dir = tempfile::tempdir().unwrap();
        let uuid = [0x42; 16];
        let manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();

        assert!(owner_record_cached_for_uuid_at(dir.path(), "tank", &uuid));
        assert!(!owner_interface_reachable_for_uuid_at(
            dir.path(),
            "tank",
            &uuid
        ).unwrap());
    }

    #[test]
    fn exact_cached_owner_record_for_uuid_is_imported_state_even_when_stale() {
        let dir = tempfile::tempdir().unwrap();
        let uuid = [0x42; 16];
        let manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "old-name",
                "pool_uuid": "24242424242424242424242424242424",
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();

        assert!(owner_record_cached_for_uuid_at(dir.path(), "tank", &uuid));
        assert!(!owner_interface_reachable_for_uuid_at(
            dir.path(),
            "tank",
            &uuid
        ).unwrap());
    }

    #[test]
    fn owner_interface_reachable_by_pool_when_manifest_names_pool() {
        let dir = tempfile::tempdir().unwrap();
        let uuid = [0x24; 16];
        let socket_path = dir.path().join("owner.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "24242424242424242424242424242424",
                "socket_path": socket_path,
            })
            .to_string(),
        )
        .unwrap();

        assert!(owner_interface_reachable_by_pool_at(dir.path(), "tank").unwrap());
        assert!(!owner_interface_reachable_by_pool_at(dir.path(), "other").unwrap());
        assert!(owner_interface_reachable_by_pool_uuid_at(
            dir.path(),
            "tank",
            &[0x24; 16]
        ).unwrap());
        assert!(!owner_interface_reachable_by_pool_uuid_at(
            dir.path(),
            "tank",
            &[0x42; 16]
        ).unwrap());
    }

    #[test]
    fn unique_reachable_owner_resolution_binds_pool_uuid_before_request() {
        let dir = tempfile::tempdir().unwrap();
        let reachable_uuid = [0x42; 16];
        let stale_uuid = [0x24; 16];
        let reachable_socket = dir.path().join("reachable-owner.sock");
        let _listener = UnixListener::bind(&reachable_socket).unwrap();

        for (uuid, socket_path) in [
            (reachable_uuid, reachable_socket),
            (stale_uuid, dir.path().join("stale-owner.sock")),
        ] {
            let manifest_path = owner_manifest_path(dir.path(), &uuid);
            std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
            std::fs::write(
                manifest_path,
                serde_json::json!({
                    "pool_name": "tank",
                    "pool_uuid": hex_uuid(&uuid),
                    "socket_path": socket_path,
                })
                .to_string(),
            )
            .unwrap();
        }

        let resolved = unique_reachable_owner_uuid_by_pool_at(dir.path(), "tank").unwrap();
        let route = LivePoolRoute {
            command: "pool",
            operation: "repair",
            pool: "tank",
            pool_uuid: Some(resolved),
            json: true,
            args: LivePoolAdminArgs::default(),
        };
        let request = live_owner_request(&route).unwrap();

        assert_eq!(resolved, reachable_uuid);
        assert_eq!(
            request.pool_uuid.as_deref(),
            Some("42424242424242424242424242424242")
        );
    }

    #[test]
    fn unique_reachable_owner_resolution_refuses_same_name_distinct_uuids() {
        let dir = tempfile::tempdir().unwrap();
        let first_uuid = [0x42; 16];
        let second_uuid = [0x24; 16];
        let first_socket = dir.path().join("first-owner.sock");
        let second_socket = dir.path().join("second-owner.sock");
        let _first_listener = UnixListener::bind(&first_socket).unwrap();
        let _second_listener = UnixListener::bind(&second_socket).unwrap();

        for (uuid, socket_path) in [(first_uuid, first_socket), (second_uuid, second_socket)] {
            let manifest_path = owner_manifest_path(dir.path(), &uuid);
            std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
            std::fs::write(
                manifest_path,
                serde_json::json!({
                    "pool_name": "tank",
                    "pool_uuid": hex_uuid(&uuid),
                    "socket_path": socket_path,
                })
                .to_string(),
            )
            .unwrap();
        }

        let err = unique_reachable_owner_uuid_by_pool_at(dir.path(), "tank").unwrap_err();

        let NamedOwnerLookupError::Ambiguous(candidates) = err else {
            panic!("expected a structured ambiguity, got {err:?}");
        };
        assert_eq!(candidates, [second_uuid, first_uuid]);
    }

    #[test]
    fn owner_interface_reachable_for_uuid_uses_uuid_not_pool_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let matching_uuid = [0x42; 16];
        let other_uuid = [0x24; 16];
        let socket_path = dir.path().join("owner.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let manifest_path = dir.path().join("registry-entry").join("owner.json");
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": socket_path,
            })
            .to_string(),
        )
        .unwrap();

        assert!(owner_interface_reachable_for_uuid_at(
            dir.path(),
            "tank",
            &matching_uuid
        ).unwrap());
        assert!(!owner_interface_reachable_for_uuid_at(
            dir.path(),
            "tank",
            &other_uuid
        ).unwrap());
    }

    #[test]
    fn owner_interface_absent_when_runtime_root_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");

        assert!(!owner_interface_reachable_by_pool_at(&missing, "tank").unwrap());
        assert!(!owner_interface_reachable_by_uuid_at(&missing, &[0x11; 16]).unwrap());
        assert_eq!(
            owner_interface_reachable_by_pool_backing_dir_at(
                &missing,
                "tank",
                dir.path().join("backing").as_path()
            ),
            None
        );
    }

    #[test]
    fn owner_interface_reachable_by_pool_backing_dir_requires_exact_storage_owner() {
        let dir = tempfile::tempdir().unwrap();
        let backing_dir = dir.path().join("backing");
        let other_backing_dir = dir.path().join("other-backing");
        std::fs::create_dir_all(&backing_dir).unwrap();
        std::fs::create_dir_all(&other_backing_dir).unwrap();
        let uuid = [0x55; 16];
        let socket_path = dir.path().join("owner.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "55555555555555555555555555555555",
                "backing_dir": backing_dir,
                "socket_path": socket_path,
            })
            .to_string(),
        )
        .unwrap();

        assert_eq!(
            owner_interface_reachable_by_pool_backing_dir_at(dir.path(), "tank", &backing_dir),
            Some(uuid)
        );
        assert_eq!(
            owner_interface_reachable_by_backing_dir_at(dir.path(), &backing_dir),
            Some(("tank".to_string(), uuid))
        );
        assert_eq!(
            owner_interface_reachable_by_pool_backing_dir_at(
                dir.path(),
                "tank",
                &other_backing_dir
            ),
            None
        );
        assert_eq!(
            owner_interface_reachable_by_pool_backing_dir_at(dir.path(), "other", &backing_dir),
            None
        );
    }

    #[test]
    fn cached_owner_backing_dir_match_does_not_require_reachable_socket() {
        let dir = tempfile::tempdir().unwrap();
        let backing_dir = dir.path().join("backing");
        std::fs::create_dir_all(&backing_dir).unwrap();
        let uuid = [0x55; 16];
        let manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "55555555555555555555555555555555",
                "backing_dir": backing_dir,
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();

        assert_eq!(
            cached_owner_by_pool_backing_dir_at(dir.path(), "tank", &backing_dir),
            Some(uuid)
        );
        assert_eq!(
            owner_interface_reachable_by_pool_backing_dir_at(dir.path(), "tank", &backing_dir),
            None
        );
    }

    #[test]
    fn imported_backing_dir_owner_reports_cached_owner_record() {
        let dir = tempfile::tempdir().unwrap();
        let backing_dir = dir.path().join("backing");
        std::fs::create_dir_all(&backing_dir).unwrap();
        let uuid = [0x55; 16];
        let manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "55555555555555555555555555555555",
                "backing_dir": backing_dir,
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();

        let owner = imported_owner_by_backing_dir_at(dir.path(), &backing_dir).unwrap();

        assert_eq!(owner.pool, "tank");
        assert_eq!(owner.pool_uuid, uuid);
        assert!(!owner.reachable);
    }

    #[test]
    fn pool_specific_backing_dir_decision_refuses_foreign_imported_state() {
        let dir = tempfile::tempdir().unwrap();
        let backing_dir = dir.path().join("backing");
        std::fs::create_dir_all(&backing_dir).unwrap();
        let uuid = [0x65; 16];
        let manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "owner-pool",
                "pool_uuid": "65656565656565656565656565656565",
                "backing_dir": backing_dir,
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();

        let decision =
            imported_backing_dir_decision_at(dir.path(), "requested-pool", &backing_dir).unwrap();

        match decision {
            ImportedBackingDirDecision::Foreign(owner) => {
                assert_eq!(owner.pool, "owner-pool");
                assert_eq!(owner.pool_uuid, uuid);
                assert!(!owner.reachable);
            }
            ImportedBackingDirDecision::Exact(owner) => {
                panic!("foreign imported state was treated as exact: {owner:?}")
            }
        }
    }

    #[test]
    fn owner_lookup_with_uuid_falls_back_to_reachable_pool_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("owner.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let manifest_path = dir.path().join("registry-entry").join("owner.json");
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": socket_path,
            })
            .to_string(),
        )
        .unwrap();
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let manifest = find_live_owner_manifest_at(dir.path(), &route).unwrap();

        assert_eq!(
            manifest
                .get("pool_name")
                .and_then(serde_json::Value::as_str),
            Some("tank")
        );
    }

    #[test]
    fn owner_lookup_refuses_cached_manifest_without_reachable_interface() {
        let dir = tempfile::tempdir().unwrap();
        let manifest_path = dir.path().join("registry-entry").join("owner.json");
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let err = find_live_owner_manifest_at(dir.path(), &route).unwrap_err();

        match err {
            LiveOwnerRequestError::Unavailable(message) => {
                assert!(message.contains("cached imported-pool state exists"));
                assert!(message.contains("no live owner interface"));
            }
            LiveOwnerRequestError::Owner { .. } => panic!("cached state is not owner transport"),
        }
    }

    #[test]
    fn owner_lookup_prefers_reachable_uuid_owner_over_stale_cache() {
        let dir = tempfile::tempdir().unwrap();
        let uuid = [0x42; 16];
        let stale_manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(stale_manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &stale_manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();

        let socket_path = dir.path().join("reachable-owner.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let reachable_manifest_path = dir.path().join("registry-entry").join("owner.json");
        std::fs::create_dir_all(reachable_manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &reachable_manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": socket_path,
            })
            .to_string(),
        )
        .unwrap();
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some(uuid),
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let manifest = find_live_owner_manifest_at(dir.path(), &route).unwrap();
        let expected_socket = socket_path.display().to_string();

        assert_eq!(
            manifest
                .get("socket_path")
                .and_then(serde_json::Value::as_str),
            Some(expected_socket.as_str())
        );
    }

    #[test]
    fn owner_lookup_prefers_reachable_kernel_owner_over_stale_cache() {
        let dir = tempfile::tempdir().unwrap();
        let uuid = [0x42; 16];
        let stale_manifest_path = owner_manifest_path(dir.path(), &uuid);
        std::fs::create_dir_all(stale_manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &stale_manifest_path,
            serde_json::json!({
                "owner_kind": "fuse",
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "socket_path": dir.path().join("missing-owner.sock"),
            })
            .to_string(),
        )
        .unwrap();

        let kernel_uapi_path = dir.path().join("kernel-uapi");
        std::fs::write(&kernel_uapi_path, b"placeholder").unwrap();
        let reachable_manifest_path = dir.path().join("kernel-entry").join("owner.json");
        std::fs::create_dir_all(reachable_manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &reachable_manifest_path,
            serde_json::json!({
                "owner_kind": "kernel",
                "pool_name": "tank",
                "pool_uuid": "42424242424242424242424242424242",
                "kernel_uapi_path": kernel_uapi_path,
            })
            .to_string(),
        )
        .unwrap();
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some(uuid),
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let manifest = find_live_owner_manifest_at(dir.path(), &route).unwrap();

        assert_eq!(
            manifest
                .get("owner_kind")
                .and_then(serde_json::Value::as_str),
            Some("kernel")
        );
    }

    #[test]
    fn kernel_owner_manifest_refuses_socket_transport() {
        let dir = tempfile::tempdir().unwrap();
        let kernel_uapi_path = dir.path().join("kernel-uapi");
        std::fs::write(&kernel_uapi_path, b"placeholder").unwrap();
        let manifest = serde_json::json!({
            "owner_kind": "kernel",
            "pool_name": "tank",
            "pool_uuid": "42424242424242424242424242424242",
            "kernel_uapi_path": kernel_uapi_path,
        });
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let err = manifest_socket_endpoint(&manifest, &route).unwrap_err();

        match err {
            LiveOwnerRequestError::Unavailable(message) => {
                assert!(message.contains("kernel live owner"));
                assert!(message.contains("no kernel UAPI admin client"));
            }
            LiveOwnerRequestError::Owner { .. } => {
                panic!("kernel owner should not use socket transport")
            }
        }
    }

    #[test]
    fn owner_lookup_with_uuid_rejects_same_name_mismatched_uuid() {
        let dir = tempfile::tempdir().unwrap();
        let manifest_path = dir.path().join("registry-entry").join("owner.json");
        std::fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest_path,
            serde_json::json!({
                "pool_name": "tank",
                "pool_uuid": "24242424242424242424242424242424",
                "socket_path": "/run/tidefs/pools/tank/owner.sock",
            })
            .to_string(),
        )
        .unwrap();
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: Some([0x42; 16]),
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let err = find_live_owner_manifest_at(dir.path(), &route).unwrap_err();

        assert!(matches!(err, LiveOwnerRequestError::Unavailable(_)));
    }

    #[test]
    fn live_owner_request_carries_pool_uuid_when_known() {
        let route = LivePoolRoute {
            command: "device",
            operation: "remove",
            pool: "tank",
            pool_uuid: Some([0xab; 16]),
            json: false,
            args: live_admin_args([("device_path", LivePoolAdminArg::String("/dev/sdc".into()))]),
        };

        let request = live_owner_request(&route).unwrap();

        assert_eq!(
            request.pool_uuid.as_deref(),
            Some("abababababababababababababababab")
        );
    }

    #[test]
    fn live_owner_request_omits_pool_uuid_when_unknown() {
        let route = LivePoolRoute {
            command: "pool",
            operation: "status",
            pool: "tank",
            pool_uuid: None,
            json: false,
            args: LivePoolAdminArgs::default(),
        };

        let request = live_owner_request(&route).unwrap();

        assert!(request.pool_uuid.is_none());
    }
}
