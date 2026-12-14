// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! `tidefsctl diag` -- support bundle and diagnostics command.
//!
//! Collects a redacted support bundle with source-qualified operator evidence.
//! Passive host probes, command classification, explicit offline device scans,
//! live-owner facts, and unavailable placeholders are labeled separately so a
//! bundle is not mistaken for storage authority or validation evidence.

use std::path::PathBuf;
use std::process;

use tidefs_types_pool_label_core::PoolState;
use tidefs_validation::support_bundle::{
    self, CommandSurfaceSection, CommandSurfaceSummary, EvidenceAvailability, EvidenceSection,
    EvidenceSource, PoolSummary, ValidationSummary,
};

/// Handle the `tidefsctl diag` subcommand.
pub fn handle_diag(output_dir: Option<PathBuf>, device_paths: &[PathBuf], json: bool) {
    let bundle = build_diag_bundle(device_paths);

    if json {
        match serde_json::to_string_pretty(&bundle) {
            Ok(raw) => println!("{raw}"),
            Err(err) => {
                eprintln!("tidefsctl diag: failed to format support bundle: {err}");
                process::exit(1);
            }
        }
        return;
    }

    let output_dir = output_dir.unwrap_or_else(|| PathBuf::from("."));
    match support_bundle::write_bundle_json(&bundle, &output_dir) {
        Ok(output_path) => {
            eprintln!("{}", command_registry_status_line(&bundle.command_surface));
            eprintln!(
                "tidefsctl diag: source={} maturity={} redacted={}",
                bundle.report_source.source.label(),
                bundle.maturity.label,
                bundle.redacted
            );
            eprintln!(
                "tidefsctl diag: support bundle written to {}",
                output_path.display()
            );
        }
        Err(err) => {
            eprintln!("tidefsctl diag: failed to write support bundle: {err}");
            process::exit(1);
        }
    }
}

fn command_registry_status_line(section: &CommandSurfaceSection) -> String {
    format!(
        "tidefsctl diag: registry={} source={} digest={}",
        section.registry_marker, section.registry_source_path, section.registry_digest,
    )
}

fn build_diag_bundle(device_paths: &[PathBuf]) -> support_bundle::SupportBundle {
    let mut bundle = support_bundle::new_support_bundle();
    bundle.command_surface = build_command_surface_section();
    bundle.pools = collect_pool_section_from_devices(device_paths);
    bundle.datasets = EvidenceSection::unavailable(
        "dataset catalog facts require a live-owner source; diag does not reopen cached imported-pool state or offline devices as dataset authority",
    );
    bundle.validation_summary = build_validation_summary();
    bundle
}

fn build_command_surface_section() -> CommandSurfaceSection {
    let entries = super::classification::COMMAND_SURFACES
        .iter()
        .map(|surface| {
            let admission = super::authz::command_admission(surface.path)
                .expect("classified command surface admission");
            CommandSurfaceSummary {
                source: EvidenceSource::CommandClassificationRegistry,
                command: surface.path.to_string(),
                class: surface.class.label().to_string(),
                routing: surface.routing.label().to_string(),
                admission: admission.label().to_string(),
                help: if surface.visible_in_root_help() {
                    "visible".to_string()
                } else {
                    "hidden".to_string()
                },
                summary: surface.summary.to_string(),
            }
        })
        .collect();

    CommandSurfaceSection {
        source: EvidenceSource::CommandClassificationRegistry,
        registry_marker: super::classification::COMMAND_CLASSIFICATION_DOC_MARKER.to_string(),
        registry_source_path: super::classification::COMMAND_CLASSIFICATION_SOURCE_PATH.to_string(),
        registry_digest: super::classification::compute_command_registry_digest(),
        entries,
    }
}

/// Scan explicit offline device inputs without turning them into live authority.
fn collect_pool_section_from_devices(device_paths: &[PathBuf]) -> EvidenceSection<PoolSummary> {
    if device_paths.is_empty() {
        return EvidenceSection::unavailable(
            "no explicit --devices were provided and no live-owner diagnostic path was requested",
        );
    }

    let scan = match tidefs_pool_scan::scan_diagnostic_pools(device_paths) {
        Ok(scan) => scan,
        Err(_) => {
            return EvidenceSection {
                source: EvidenceSource::OfflineDeviceScan,
                availability: EvidenceAvailability::Unavailable,
                source_count: 1,
                entries: Vec::new(),
                note: Some(
                    "explicit offline device scan failed; path and device-error details are redacted"
                        .to_string(),
                ),
            };
        }
    };

    let unlabeled = scan.devices_without_valid_labels;
    let no_valid_label_note = match unlabeled {
        0 => None,
        1 => Some("1 supplied device had no valid TideFS label".to_string()),
        count => Some(format!("{count} supplied devices had no valid TideFS labels")),
    };
    if scan.pools.is_empty() {
        return EvidenceSection {
            source: EvidenceSource::OfflineDeviceScan,
            availability: EvidenceAvailability::Unavailable,
            source_count: 1,
            entries: Vec::new(),
            note: no_valid_label_note,
        };
    }

    let mut summaries = Vec::new();
    let mut limited = false;
    let mut selection_failed = false;
    for (pool_guid, selected) in scan.pools {
        let Ok(selected) = selected else {
            selection_failed = true;
            continue;
        };
        let (summary, availability) = pool_summary_from_label_group(pool_guid, selected);
        limited |= availability != EvidenceAvailability::Available;
        summaries.push(summary);
    }

    let mut notes = Vec::new();
    if selection_failed {
        notes.push("one or more Pools were omitted after label selection failed".to_string());
    }
    if let Some(note) = no_valid_label_note {
        notes.push(note);
    }
    if limited {
        notes.push("see each entry's fact_set for limits on reported Pool evidence".to_string());
    }

    if summaries.is_empty() {
        EvidenceSection {
            source: EvidenceSource::OfflineDeviceScan,
            availability: EvidenceAvailability::Unavailable,
            source_count: 1,
            entries: summaries,
            note: Some(notes.join("; ")),
        }
    } else if !notes.is_empty() {
        EvidenceSection::limited(
            EvidenceSource::OfflineDeviceScan,
            summaries,
            notes.join("; "),
        )
    } else {
        EvidenceSection::available(EvidenceSource::OfflineDeviceScan, summaries)
    }
}

fn pool_summary_from_label_group(
    pool_guid: [u8; 16],
    selected: tidefs_pool_scan::SelectedLabels,
) -> (PoolSummary, EvidenceAvailability) {
    use tidefs_pool_scan::{PoolAssembler, PoolScanConfig, PoolScanner};
    use tidefs_types_pool_label_core::features::ENCRYPTION_INCOMPAT;

    let has_store_layout = !selected.device_layouts().is_empty();
    let encrypted = selected.conflicting_features().is_none()
        && selected.features.incompat & ENCRYPTION_INCOMPAT != 0;
    let entries: Vec<_> = selected
        .entries
        .into_iter()
        .filter(|entry| entry.label_valid)
        .collect();

    let name = entries.first().and_then(|entry| entry.pool_name.as_deref());
    let state = entries.first().and_then(|entry| entry.pool_state);
    let states_agree = entries.iter().all(|entry| entry.pool_state == state);
    let mut summary = PoolSummary {
        source: EvidenceSource::OfflineDeviceScan,
        fact_set: String::new(),
        live_owner_required: entries
            .iter()
            .any(|entry| entry.pool_state == Some(PoolState::Active)),
        name: name
            .filter(|name| {
                entries
                    .iter()
                    .all(|entry| entry.pool_name.as_deref() == Some(*name))
            })
            .unwrap_or("unknown")
            .to_string(),
        guid: hex_encode(&pool_guid),
        state: state
            .filter(|_| states_agree)
            .map_or_else(|| "UNKNOWN".to_string(), |state| state.to_string()),
        device_count: entries
            .iter()
            .filter_map(|entry| entry.device_count)
            .max()
            .map_or(entries.len(), |count| count as usize),
        committed_root_count: 0,
        latest_txg: None,
        selected_composition_generation: None,
    };

    if states_agree && state == Some(PoolState::Exported) {
        // Discovery can rule out keyless Store inspection before custody.
        // Successful discovery still needs the checks on the retained members.
        let refusal = match PoolAssembler::assemble(&entries, Some(pool_guid)) {
            Err(_) => Some("exported-label-only-roster-rejected"),
            Ok(config) if has_store_layout && !config.is_complete() => {
                Some("exported-label-only-roster-incomplete")
            }
            Ok(_) if has_store_layout && encrypted => {
                Some("exported-label-only-encryption-key-required")
            }
            Ok(_) => None,
        };
        if let Some(fact_set) = refusal {
            summary.fact_set = fact_set.into();
            return (summary, EvidenceAvailability::Limited);
        }
    }

    let fact_set = match state {
        _ if !states_agree => "conflicting-label-state",
        Some(PoolState::Active) => "imported-active-label-only",
        Some(PoolState::Exported) if has_store_layout => {
            let paths: Vec<_> = entries
                .iter()
                .map(|entry| entry.device_path.clone())
                .collect();
            match inspect_selected_composition(&paths, pool_guid, &summary.name) {
                #[cfg(target_os = "linux")]
                CompositionEvidence::Selected(generation) => {
                    summary.fact_set = "exported-offline-selected-composition".into();
                    summary.committed_root_count = 1;
                    summary.selected_composition_generation = Some(generation);
                    return (summary, EvidenceAvailability::Available);
                }
                #[cfg(target_os = "linux")]
                CompositionEvidence::Unpublished => "exported-label-only-no-selected-composition",
                #[cfg(target_os = "linux")]
                CompositionEvidence::OwnerRequired => {
                    summary.live_owner_required = true;
                    "exported-label-only-import-claim-held"
                }
                #[cfg(target_os = "linux")]
                CompositionEvidence::RecoveryRequired => "exported-label-only-import-recovery-required",
                CompositionEvidence::Unavailable => "exported-label-only-composition-unavailable",
            }
        }
        Some(PoolState::Exported) => {
            let config = PoolScanConfig::new(
                entries
                    .iter()
                    .map(|entry| entry.device_path.clone())
                    .collect(),
            );
            match PoolScanner::scan(&config) {
                Ok(result)
                    if result.pool_guid != pool_guid
                        || result.pool_state != PoolState::Exported =>
                {
                    summary.state = "UNKNOWN".to_string();
                    summary.live_owner_required = result.pool_state == PoolState::Active;
                    "label-state-changed-during-scan"
                }
                Ok(result) if result.conflicting_roots => "exported-label-only-conflicting-roots",
                Ok(result) => match result.committed_txg() {
                    Some(txg) => {
                        summary.fact_set = "exported-offline-device-scan".to_string();
                        summary.device_count = result.devices.len();
                        summary.committed_root_count = 1;
                        summary.latest_txg = Some(txg);
                        return (summary, EvidenceAvailability::Available);
                    }
                    None => "exported-label-only-no-committed-root",
                },
                Err(_) => "exported-label-only-scan-unavailable",
            }
        }
        _ => "non-exported-label-only",
    };
    summary.fact_set = fact_set.to_string();
    (summary, EvidenceAvailability::Limited)
}

enum CompositionEvidence {
    #[cfg(target_os = "linux")]
    Selected(u64),
    #[cfg(target_os = "linux")]
    Unpublished,
    #[cfg(target_os = "linux")]
    OwnerRequired,
    #[cfg(target_os = "linux")]
    RecoveryRequired,
    Unavailable,
}

#[cfg(target_os = "linux")]
fn inspect_selected_composition(
    paths: &[PathBuf],
    pool_guid: [u8; 16],
    expected_name: &str,
) -> CompositionEvidence {
    use std::path::Path;
    use tidefs_pool_import::ImportError;

    let Ok(scratch) = tempfile::tempdir() else {
        return CompositionEvidence::Unavailable;
    };
    let observed = tidefs_pool_import::with_exported_pool_diagnostics(
        paths,
        Path::new("/run/tidefs/import"),
        pool_guid,
        scratch.path(),
        &tidefs_local_object_store::StoreOptions::default(),
        |pool| {
            if pool.config().name != expected_name || pool.topology_status().missing_members != 0 {
                return CompositionEvidence::Unavailable;
            }
            match tidefs_pool_runtime::PoolRuntime::inspect_selected_generation(&pool) {
                Ok(Some(generation)) => CompositionEvidence::Selected(generation),
                Ok(None) => CompositionEvidence::Unpublished,
                Err(_) => CompositionEvidence::Unavailable,
            }
        },
    );
    match observed {
        Ok(evidence) => evidence,
        Err(ImportError::AlreadyImported { .. }) => CompositionEvidence::OwnerRequired,
        Err(ImportError::ImportRecoveryRequired { .. } | ImportError::CarrierRecoveryRequired { .. }) => {
            CompositionEvidence::RecoveryRequired
        }
        Err(_) => CompositionEvidence::Unavailable,
    }
}

#[cfg(not(target_os = "linux"))]
fn inspect_selected_composition(_: &[PathBuf], _: [u8; 16], _: &str) -> CompositionEvidence {
    CompositionEvidence::Unavailable
}

/// Build a validation summary that does not imply measured evidence.
fn build_validation_summary() -> ValidationSummary {
    support_bundle::unavailable_validation_summary()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diag_bundle_labels_all_static_sections() {
        let bundle = build_diag_bundle(&[]);

        assert_eq!(
            bundle.report_source.source,
            EvidenceSource::PassiveHostProbe
        );
        assert_eq!(bundle.system.source, EvidenceSource::PassiveHostProbe);
        assert_eq!(bundle.environment.source, EvidenceSource::PassiveHostProbe);
        assert_eq!(
            bundle.command_surface.source,
            EvidenceSource::CommandClassificationRegistry
        );
        assert_eq!(bundle.pools.source, EvidenceSource::Unavailable);
        assert_eq!(bundle.datasets.source, EvidenceSource::Unavailable);
        assert_eq!(
            bundle.validation_summary.source,
            EvidenceSource::Unavailable
        );
        assert_eq!(bundle.validation_summary.source_count, 0);
        assert!(!bundle.validation_summary.claims_advanced);
    }

    #[test]
    fn command_surface_evidence_comes_from_classification_registry() {
        let section = build_command_surface_section();
        let diag = section
            .entries
            .iter()
            .find(|entry| entry.command == "diag")
            .expect("diag command surface");

        assert_eq!(diag.source, EvidenceSource::CommandClassificationRegistry);
        assert_eq!(diag.class, "operator-diagnostic");
        assert_eq!(diag.routing, "passive-diagnostic");
        assert_eq!(diag.admission, "unguarded");
        assert_eq!(
            section.registry_marker,
            super::super::classification::COMMAND_CLASSIFICATION_DOC_MARKER
        );
        assert_eq!(
            section.registry_source_path,
            super::super::classification::COMMAND_CLASSIFICATION_SOURCE_PATH
        );
    }

    #[test]
    fn command_registry_status_line_names_source_and_digest() {
        let section = build_command_surface_section();
        let status = command_registry_status_line(&section);

        assert!(status.contains(&section.registry_marker));
        assert!(status.contains(&section.registry_source_path));
        assert!(status.contains(&section.registry_digest));
    }

    #[test]
    fn explicit_device_scan_section_is_source_labeled_and_redacted_on_failure() {
        let device = PathBuf::from("/definitely/not/a/tidefs/device");
        let section = collect_pool_section_from_devices(&[device]);

        assert_eq!(section.source, EvidenceSource::OfflineDeviceScan);
        assert_eq!(section.source_count, 1);
        assert!(matches!(
            section.availability,
            EvidenceAvailability::Unavailable | EvidenceAvailability::Limited
        ));
        let note = section.note.unwrap_or_default();
        assert!(!note.contains("/definitely/"));
    }

    #[test]
    fn active_label_scan_reports_label_only_live_owner_required() {
        let pool_guid = [0x42; 16];
        let entry = tidefs_pool_scan::DeviceScanEntry {
            device_path: PathBuf::from("/redacted/device"),
            size_bytes: 0,
            kind: tidefs_pool_scan::DeviceKind::Unknown,
            device_backing: None,
            discard_capability: tidefs_pool_scan::DiscardCapability::Unknown,
            model: None,
            serial: None,
            has_tidefs_label: true,
            pool_guid: Some(pool_guid),
            pool_name: Some("tank".to_string()),
            pool_state: Some(PoolState::Active),
            device_guid: Some([0x24; 16]),
            label_valid: true,
            label_status: "valid".to_string(),
            device_index: Some(0),
            device_count: Some(1),
            topology_generation: None,
            device_class: None,
            device_capacity_bytes: None,
            device_health: None,
            device_read_errors: None,
            device_write_errors: None,
            device_checksum_errors: None,
            redundancy_policy: None,
            completed_evacuations: vec![],
        };

        let (summary, availability) = pool_summary_from_label_group(pool_guid, &[entry]);

        assert_eq!(availability, EvidenceAvailability::Limited);
        assert_eq!(summary.source, EvidenceSource::OfflineDeviceScan);
        assert_eq!(summary.fact_set, "imported-active-label-only");
        assert!(summary.live_owner_required);
        assert_eq!(summary.committed_root_count, 0);
        assert_eq!(summary.latest_txg, None);
    }

    #[test]
    fn command_registry_digest_is_stable_across_calls() {
        let digest_a = super::super::classification::compute_command_registry_digest();
        let digest_b = super::super::classification::compute_command_registry_digest();

        assert_eq!(
            digest_a, digest_b,
            "registry digest must be deterministic across repeated calls"
        );
        assert!(!digest_a.is_empty(), "registry digest must be non-empty");
        // blake3 hex output is always 64 chars (32 bytes)
        assert_eq!(
            digest_a.len(),
            64,
            "registry digest must be a blake3 hex digest (64 hex chars)"
        );
    }

    #[test]
    fn json_bundle_contains_registry_digest_field() {
        let bundle = build_diag_bundle(&[]);
        let json = serde_json::to_value(&bundle).expect("support bundle must serialize to JSON");

        let digest = json["command_surface"]["registry_digest"]
            .as_str()
            .expect("command_surface.registry_digest must be a JSON string field");
        assert!(
            !digest.is_empty(),
            "registry_digest must be non-empty in JSON"
        );
    }

    #[test]
    fn validation_summary_is_unavailable_when_no_rows_are_consulted() {
        let summary = build_validation_summary();

        assert_eq!(summary.source, EvidenceSource::Unavailable);
        assert_eq!(summary.availability, EvidenceAvailability::Unavailable);
        assert_eq!(summary.source_count, 0);
        assert!(summary.by_status.is_empty());
        assert!(summary.by_tier.is_empty());
    }
}
