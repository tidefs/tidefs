// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Command classification authority for `tidefsctl`.
//!
//! This module is the single source of truth for the public/operator,
//! harness, diagnostic, prototype, and removed command surfaces. Help text,
//! docs, and claim gates must either consume this registry or check their
//! wording against it.

use std::fmt;

pub(crate) const COMMAND_CLASSIFICATION_DOC_MARKER: &str = "tidefsctl-command-classification-v1";
pub(crate) const COMMAND_CLASSIFICATION_SOURCE_PATH: &str =
    "apps/tidefsctl/src/commands/classification.rs";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommandClass {
    PublicOperator,
    UserspaceHarness,
    OperatorDiagnostic,
    Prototype,
    DevelopmentDiagnostic,
    RemovedOrUnsupported,
}

impl CommandClass {
    const HELP_ORDER: [Self; 5] = [
        Self::PublicOperator,
        Self::UserspaceHarness,
        Self::OperatorDiagnostic,
        Self::Prototype,
        Self::DevelopmentDiagnostic,
    ];

    #[cfg(any(test, feature = "diagnostics"))]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::PublicOperator => "public-operator",
            Self::UserspaceHarness => "userspace-harness",
            Self::OperatorDiagnostic => "operator-diagnostic",
            Self::Prototype => "prototype",
            Self::DevelopmentDiagnostic => "development-diagnostic",
            Self::RemovedOrUnsupported => "removed-or-unsupported",
        }
    }

    const fn heading(self) -> &'static str {
        match self {
            Self::PublicOperator => "Public operator commands",
            Self::UserspaceHarness => "Userspace harnesses",
            Self::OperatorDiagnostic => "Diagnostics",
            Self::Prototype => "Prototype surfaces",
            Self::DevelopmentDiagnostic => "Development diagnostics",
            Self::RemovedOrUnsupported => "Removed or unsupported surfaces",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RoutingSemantics {
    NoLivePoolState,
    LiveOwner,
    LiveOwnerOrOfflineInput,
    OfflineDiscoveryOrImportInput,
    UserspaceHarness,
    #[cfg(any(
        feature = "diagnostics",
        feature = "receive-merge",
        feature = "storage-intent"
    ))]
    PassiveDiagnostic,
    #[cfg(feature = "cluster")]
    PrototypeOnly,
    #[cfg(feature = "cluster")]
    DevelopmentExercise,
    Removed,
}

impl RoutingSemantics {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::NoLivePoolState => "no-live-pool-state",
            Self::LiveOwner => "live-owner",
            Self::LiveOwnerOrOfflineInput => "live-owner-or-offline-input",
            Self::OfflineDiscoveryOrImportInput => "offline-discovery-or-import-input",
            Self::UserspaceHarness => "userspace-harness",
            #[cfg(any(
                feature = "diagnostics",
                feature = "receive-merge",
                feature = "storage-intent"
            ))]
            Self::PassiveDiagnostic => "passive-diagnostic",
            #[cfg(feature = "cluster")]
            Self::PrototypeOnly => "prototype-only",
            #[cfg(feature = "cluster")]
            Self::DevelopmentExercise => "development-exercise",
            Self::Removed => "removed",
        }
    }
}

impl fmt::Display for RoutingSemantics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Authority source for a reported status fact.
///
/// Every status fact emitted by `tidefsctl cluster status` or
/// `tidefsctl device status` must carry one of these classifications
/// so operators can distinguish live evidence from cached or
/// unavailable data.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StatusSource {
    /// Fact obtained directly from a reachable live owner (kernel,
    /// FUSE daemon, or ublk runtime).
    LiveOwner,
    /// Live-owner status was required, but no reachable owner could provide
    /// current evidence.
    UnavailableLiveOwner,
    /// Multiple reachable Pools match the requested name; no owner was selected.
    AmbiguousLiveOwner,
    /// Local or offline status mode is explicitly unsupported for this command.
    UnsupportedLocalMode,
    /// Fact read from a kernel UAPI control surface.
    KernelUapi,
    /// Fact obtained from a running userspace daemon endpoint.
    UserspaceDaemon,
    /// Topology read from admitted exported member labels, not a Store check.
    OfflineMemberLabels,
    /// Fact read from cached local metadata that is not a live
    /// runtime interface; non-authoritative for current cluster or
    /// device state.
    CachedLocalMetadata,
    /// Fact derived from command-line arguments; not cluster or
    /// device authority.
    CommandLineParse,
    /// Fact sourced from a static configuration file or embedded
    /// default; not live state evidence.
    StaticConfiguration,
    /// Fact is an unsupported or offline placeholder; no live
    /// evidence was obtained and the reported data is not
    /// authoritative.
    UnsupportedOrOffline,
}

impl StatusSource {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::LiveOwner => "source:live-owner",
            Self::UnavailableLiveOwner => "source:unavailable-live-owner",
            Self::AmbiguousLiveOwner => "source:ambiguous-live-owner",
            Self::UnsupportedLocalMode => "source:unsupported-local-mode",
            Self::KernelUapi => "source:kernel-uapi",
            Self::UserspaceDaemon => "source:userspace-daemon",
            Self::OfflineMemberLabels => "source:offline-member-labels",
            Self::CachedLocalMetadata => "source:cached-local-metadata",
            Self::CommandLineParse => "source:command-line-parse",
            Self::StaticConfiguration => "source:static-configuration",
            Self::UnsupportedOrOffline => "source:unsupported-or-offline",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CommandSurface {
    pub(crate) path: &'static str,
    pub(crate) class: CommandClass,
    pub(crate) routing: RoutingSemantics,
    pub(crate) summary: &'static str,
}

impl CommandSurface {
    pub(crate) fn visible_in_root_help(self) -> bool {
        !matches!(self.class, CommandClass::RemovedOrUnsupported)
            && self.path != "filesystem probe-selected-root"
    }
}

#[derive(Clone, Copy)]
#[cfg(any(feature = "diagnostics", test))]
struct CommandRegistryDigestEntry<'a> {
    path: &'a str,
    class: &'a str,
    routing: &'a str,
    admission: &'a str,
    visibility: &'a str,
    summary: &'a str,
}

#[cfg(any(feature = "diagnostics", test))]
impl<'a> CommandRegistryDigestEntry<'a> {
    fn from_surface(surface: &'a CommandSurface) -> Self {
        let admission = crate::commands::authz::command_admission(surface.path)
            .expect("classified command surface admission");
        let visibility = if surface.visible_in_root_help() {
            "visible"
        } else {
            "hidden"
        };

        Self {
            path: surface.path,
            class: surface.class.label(),
            routing: surface.routing.label(),
            admission: admission.label(),
            visibility,
            summary: surface.summary,
        }
    }
}

/// Compute a deterministic blake3 digest of the command classification registry.
///
/// The digest covers, for each command sorted by path: path, class label,
/// routing label, admission label, visibility label, and summary text. Each
/// canonical field is length-prefixed so adjacent fields cannot alias.
/// This ensures the digest changes when a meaningful registry field changes
/// but remains stable across map iteration order or JSON formatting changes.
#[cfg(any(feature = "diagnostics", test))]
pub(crate) fn compute_command_registry_digest() -> String {
    compute_command_registry_digest_for_surfaces(COMMAND_SURFACES)
}

#[cfg(any(feature = "diagnostics", test))]
pub(crate) fn compute_command_registry_digest_for_surfaces(surfaces: &[CommandSurface]) -> String {
    let entries = surfaces
        .iter()
        .map(CommandRegistryDigestEntry::from_surface)
        .collect();
    compute_command_registry_digest_from_entries(entries)
}

#[cfg(any(feature = "diagnostics", test))]
fn compute_command_registry_digest_from_entries(
    mut entries: Vec<CommandRegistryDigestEntry<'_>>,
) -> String {
    entries.sort_by(|left, right| {
        (
            left.path,
            left.class,
            left.routing,
            left.admission,
            left.visibility,
            left.summary,
        )
            .cmp(&(
                right.path,
                right.class,
                right.routing,
                right.admission,
                right.visibility,
                right.summary,
            ))
    });

    let mut hasher = blake3::Hasher::new();
    update_registry_digest_field(
        &mut hasher,
        "format",
        "tidefsctl-command-registry-digest-v1",
    );
    update_registry_digest_field(&mut hasher, "entry-count", &entries.len().to_string());

    for entry in entries {
        update_registry_digest_field(&mut hasher, "path", entry.path);
        update_registry_digest_field(&mut hasher, "class", entry.class);
        update_registry_digest_field(&mut hasher, "routing", entry.routing);
        update_registry_digest_field(&mut hasher, "admission", entry.admission);
        update_registry_digest_field(&mut hasher, "visibility", entry.visibility);
        update_registry_digest_field(&mut hasher, "summary", entry.summary);
    }

    hasher.finalize().to_hex().to_string()
}

#[cfg(any(feature = "diagnostics", test))]
fn update_registry_digest_field(hasher: &mut blake3::Hasher, name: &str, value: &str) {
    update_registry_digest_bytes(hasher, name.as_bytes());
    update_registry_digest_bytes(hasher, value.as_bytes());
}

#[cfg(any(feature = "diagnostics", test))]
fn update_registry_digest_bytes(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

pub(crate) const COMMAND_SURFACES: &[CommandSurface] = &[
    CommandSurface {
        path: "pool cache-ram-slots",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "initialize Linux host RAM cache slots or change the count after reservations drain",
    },
    CommandSurface {
        path: "pool create",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "create a pool and mount its root, or leave it exported with --no-mount",
    },
    CommandSurface {
        path: "pool scan",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "scan explicit devices for pool labels",
    },
    CommandSurface {
        path: "pool list",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "list discovered live userspace pools",
    },
    CommandSurface {
        path: "pool status",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "query one or all live owners, or scan explicit offline devices",
    },
    CommandSurface {
        path: "pool import",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "start a userspace owner and mount the root, or query the existing owner",
    },
    CommandSurface {
        path: "pool export",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "export through the live owner, or operate on exported explicit devices",
    },
    CommandSurface {
        path: "pool destroy",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "destroy through the live owner, or operate on exported explicit devices",
    },
    CommandSurface {
        path: "pool get",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "read pool properties through owner authority or explicit offline devices",
    },
    CommandSurface {
        path: "pool set",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "set pool properties through owner authority or explicit offline devices",
    },
    CommandSurface {
        path: "pool list-props",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "list pool property definitions and effective values",
    },
    CommandSurface {
        path: "pool scrub",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "scan current mounted Pool-backed filesystem content through the live owner",
    },
    CommandSurface {
        path: "pool repair",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "repair a replica through its owner or verified root copies on an offline canonical member",
    },
    CommandSurface {
        path: "snapshot create",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "create snapshots through the live owner or explicit offline devices",
    },
    CommandSurface {
        path: "snapshot list",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary:
            "list local snapshot catalog entries with kind, origin, hold, and generation metadata",
    },
    CommandSurface {
        path: "snapshot clone create",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "create writable local volume clones from canonical volume snapshots; filesystem snapshot aliases are explicitly unsupported",
    },
    CommandSurface {
        path: "snapshot clone delete",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "delete unpromoted writable volume clones through the live owner or explicit offline devices",
    },
    CommandSurface {
        path: "snapshot clone promote",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "promote writable volume clones into independent volumes through canonical Pool authority",
    },
    CommandSurface {
        path: "snapshot bookmark create",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary:
            "create local snapshot bookmarks through the live owner or explicit offline devices",
    },
    CommandSurface {
        path: "snapshot bookmark delete",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary:
            "delete local snapshot bookmarks through the live owner or explicit offline devices",
    },
    CommandSurface {
        path: "snapshot hold",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "place local deletion-prevention holds on snapshots or clones",
    },
    CommandSurface {
        path: "snapshot release",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "release local deletion-prevention holds on snapshots or clones",
    },
    CommandSurface {
        path: "snapshot holds",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "inspect local snapshot and clone hold counts",
    },
    CommandSurface {
        path: "snapshot prune",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary:
            "prune regular local snapshots by retention policy while excluding clones and bookmarks",
    },
    CommandSurface {
        path: "snapshot prune-scheduled policy",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "inspect live scheduled snapshot prune policy admission state",
    },
    CommandSurface {
        path: "snapshot prune-scheduled plan",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "inspect live scheduled snapshot prune dry-run plans",
    },
    CommandSurface {
        path: "snapshot prune-scheduled enable",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "admit destructive scheduled snapshot prune execution through live authority",
    },
    CommandSurface {
        path: "snapshot prune-scheduled disable",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "disable destructive scheduled snapshot prune execution through live authority",
    },
    CommandSurface {
        path: "snapshot prune-scheduled status",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "inspect live scheduled snapshot prune job status",
    },
    CommandSurface {
        path: "snapshot prune-scheduled refusals",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "inspect live scheduled snapshot prune refusal reasons",
    },
    CommandSurface {
        path: "snapshot prune-scheduled results",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "inspect live scheduled snapshot prune result summaries",
    },
    CommandSurface {
        path: "snapshot destroy",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "destroy snapshots through the live owner or explicit offline devices",
    },
    CommandSurface {
        path: "snapshot export",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "mount a retained snapshot read-only from exported Pool members",
    },
    CommandSurface {
        path: "snapshot extract",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "extract one regular file from a snapshot through the live owner",
    },
    CommandSurface {
        path: "snapshot get",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "query read-only properties of an exact committed snapshot through the live owner or explicit exported members",
    },
    CommandSurface {
        path: "snapshot scrub",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "verify a retained filesystem or volume snapshot without repair through the live owner or explicit exported members",
    },
    CommandSurface {
        path: "snapshot rollback",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "roll back through the live owner or explicit offline devices",
    },
    #[cfg(feature = "replication-io")]
    CommandSurface {
        path: "snapshot send",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "export snapshot streams through owner authority or explicit offline devices",
    },
    #[cfg(feature = "replication-io")]
    CommandSurface {
        path: "snapshot receive",
        class: CommandClass::RemovedOrUnsupported,
        routing: RoutingSemantics::Removed,
        summary: "snapshot stream receive is unavailable; use snapshot rollback for a retained local snapshot",
    },
    CommandSurface {
        path: "device remove",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "require live-owner authority but refuse dispatch until evacuation receipts and topology/label updates are durable",
    },
    CommandSurface {
        path: "device replace",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "rebuild a present readable replicated member through the live owner before same-cardinality topology commit",
    },
    CommandSurface {
        path: "device rebuild",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "rebuild one exact absent two-copy Pool member through a recovery-only read-only mounted owner",
    },
    CommandSurface {
        path: "device offline",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "durably exclude one exact present member from allocation through the live owner",
    },
    CommandSurface {
        path: "device online",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "verify and readmit one exact administratively offline member through the live owner",
    },
    CommandSurface {
        path: "device get",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "query read-only properties for an exact member through the live owner",
    },
    CommandSurface {
        path: "device status",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "query live device status through the live owner; fail closed when no live owner is reachable",
    },
    CommandSurface {
        path: "defrag",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "request online extent-map defragmentation for a path",
    },
    #[cfg(feature = "block-volume")]
    CommandSurface {
        path: "block attach",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "export a named Pool volume through the live owner or explicit offline devices",
    },
    #[cfg(all(feature = "block-volume", feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "block attach-writer",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "attach a managed Linux ublk writer authorized by the configured quorum",
    },
    #[cfg(all(feature = "block-volume", feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "block attach-reader",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "attach a read-only clustered volume with quorum authority and RDMA payloads",
    },
    #[cfg(all(feature = "block-volume", feature = "cluster", target_os = "linux", target_endian = "little"))]
    CommandSurface {
        path: "block cluster-guest",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "serve a quorum-owned writer to one local vhost-user-blk VMM",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux", target_endian = "little"))]
    CommandSurface {
        path: "block guest",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "serve one ordinary local Pool volume to a private local VMM socket",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux", target_endian = "little"))]
    CommandSurface {
        path: "block guest-read-only",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "serve one verified read-only volume from an explicit member to a private local VMM socket",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux", target_endian = "little"))]
    CommandSurface {
        path: "block guest-writable",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "serve an exclusively owned canonical volume to a private local VMM socket",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "block local-packs",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "observe or manage sealed local packs on the original named ublk attachment",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "block reclaim",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "observe or control reclaim on an exact live canonical block attachment",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "block snapshot",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "capture a volume snapshot on an exact live canonical block attachment",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "block snapshot-status",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "observe a snapshot on its exact live canonical block attachment",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "block checkpoint-native",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "fold a quiesced native replayable block volume before unload",
    },
    #[cfg(all(feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "block pack-move",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "inspect or queue a verified replica move directly on a native pack-backed disk",
    },
    #[cfg(feature = "block-volume")]
    CommandSurface {
        path: "block detach",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "remove a dead, unowned ublk slot by numeric id",
    },
    #[cfg(feature = "block-volume")]
    CommandSurface {
        path: "block list",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "list attached ublk devices",
    },
    CommandSurface {
        path: "filesystem create",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "create mountable filesystems through owner authority or explicit devices",
    },
    CommandSurface {
        path: "dataset list",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "list datasets in one or all live pools, or inspect explicit offline devices",
    },
    CommandSurface {
        path: "dataset create filesystem",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "create a filesystem using the same options as filesystem create",
    },
    CommandSurface {
        path: "dataset create volume",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "create a volume using the same options as volume create",
    },
    CommandSurface {
        path: "dataset defrag",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "merge compatible extent-map entries in a named mounted filesystem",
    },
    #[cfg(all(feature = "virtiofs", target_os = "linux", target_endian = "little"))]
    CommandSurface {
        path: "filesystem guest",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "serve one exclusively owned local filesystem to a preauthorized virtiofs peer",
    },
    CommandSurface {
        path: "filesystem mount",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "mount a filesystem through the imported Pool owner",
    },
    CommandSurface {
        path: "filesystem umount",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "unmount a filesystem without exporting its Pool",
    },
    CommandSurface {
        path: "filesystem list",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "list filesystems through owner authority or explicit devices",
    },
    CommandSurface {
        path: "filesystem destroy",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "destroy filesystems through owner authority or explicit devices",
    },
    CommandSurface {
        path: "filesystem rename",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "rename filesystems through owner authority or explicit devices",
    },
    CommandSurface {
        path: "filesystem set-strategy",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "set filesystem feature strategy through owner authority or explicit devices",
    },
    CommandSurface {
        path: "filesystem seal-key",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "seal filesystem keys through the imported Pool owner; explicit devices only identify the owner",
    },
    CommandSurface {
        path: "filesystem upgrade",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "enable supported filesystem features through owner authority or explicit devices",
    },
    CommandSurface {
        path: "filesystem get",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "read filesystem properties through owner authority or explicit devices",
    },
    CommandSurface {
        path: "filesystem set",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "set filesystem properties through owner authority or explicit devices",
    },
    CommandSurface {
        path: "filesystem list-props",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "list filesystem property definitions and effective values",
    },
    CommandSurface {
        path: "volume create",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "create block volumes through owner authority or explicit devices",
    },
    #[cfg(feature = "block-volume")]
    CommandSurface {
        path: "volume attach",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "expose one named block volume through its imported Pool owner",
    },
    #[cfg(feature = "block-volume")]
    CommandSurface {
        path: "volume detach",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "drain one named block volume without exporting its Pool",
    },
    CommandSurface {
        path: "volume scrub",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "verify one committed local volume without repair",
    },
    CommandSurface {
        path: "volume list",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "list block volumes through owner authority or explicit devices",
    },
    CommandSurface {
        path: "volume resize",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "resize block volumes through owner authority or explicit devices",
    },
    CommandSurface {
        path: "volume destroy",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "destroy block volumes through owner authority or explicit devices",
    },
    CommandSurface {
        path: "volume rename",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "rename block volumes through owner authority or explicit devices",
    },
    CommandSurface {
        path: "volume seal-key",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "seal volume keys through the imported Pool owner; explicit devices only identify the owner",
    },
    CommandSurface {
        path: "volume get",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "read volume properties through owner authority or explicit devices",
    },
    CommandSurface {
        path: "volume set",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "set volume properties through owner authority or explicit devices",
    },
    CommandSurface {
        path: "volume list-props",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "list volume property definitions and effective values",
    },
    CommandSurface {
        path: "pool rotate-key",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "rotate the wrapping key through the imported Pool owner; explicit devices only identify the owner",
    },
    #[cfg(feature = "receive-merge")]
    CommandSurface {
        path: "merge resolve",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "resolve receive conflicts into a local inventory document",
    },
    #[cfg(feature = "receive-merge")]
    CommandSurface {
        path: "merge validate",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::PassiveDiagnostic,
        summary: "validate a resolved receive conflict inventory read-only",
    },
    #[cfg(feature = "receive-merge")]
    CommandSurface {
        path: "merge show",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::PassiveDiagnostic,
        summary: "display a receive conflict inventory read-only",
    },
    #[cfg(feature = "storage-intent")]
    CommandSurface {
        path: "storage-intent explain",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::PassiveDiagnostic,
        summary:
            "render supplied storage-intent policy, receipt, and evidence-query records read-only",
    },
    #[cfg(feature = "storage-intent")]
    CommandSurface {
        path: "storage-intent policy set",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "stage filesystem or volume prefetch/residency policy source through #855 without activation",
    },
    #[cfg(feature = "storage-intent")]
    CommandSurface {
        path: "storage-intent policy clear",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "stage filesystem or volume prefetch/residency policy clears through #855 without activation",
    },
    #[cfg(feature = "storage-intent")]
    CommandSurface {
        path: "storage-intent policy show",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::PassiveDiagnostic,
        summary: "render staged filesystem or volume prefetch/residency policy source documents",
    },
    #[cfg(feature = "storage-intent")]
    CommandSurface {
        path: "storage-intent policy dry-run",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::PassiveDiagnostic,
        summary:
            "compile staged filesystem or volume prefetch/residency policy source and render blocked support",
    },
    CommandSurface {
        path: "filesystem probe-canonical-fuse",
        class: CommandClass::UserspaceHarness,
        routing: RoutingSemantics::UserspaceHarness,
        summary: "probe exactly one canonical filesystem member through FUSE without importing a pool",
    },
    CommandSurface {
        path: "filesystem probe-selected-root",
        class: CommandClass::UserspaceHarness,
        routing: RoutingSemantics::UserspaceHarness,
        summary: "exercise a legacy selected-root fixture on exactly one regular file",
    },
    CommandSurface {
        path: "pool mount",
        class: CommandClass::RemovedOrUnsupported,
        routing: RoutingSemantics::Removed,
        summary: "use pool import to activate and filesystem mount to attach a dataset",
    },
    CommandSurface {
        path: "pool integrity-check",
        class: CommandClass::OperatorDiagnostic,
        routing: RoutingSemantics::LiveOwnerOrOfflineInput,
        summary: "run live-owner or explicit-device integrity diagnostics",
    },
    #[cfg(feature = "diagnostics")]
    CommandSurface {
        path: "kernel status",
        class: CommandClass::OperatorDiagnostic,
        routing: RoutingSemantics::PassiveDiagnostic,
        summary: "passively inspect the declared kernel control endpoint",
    },
    #[cfg(feature = "diagnostics")]
    CommandSurface {
        path: "diag",
        class: CommandClass::OperatorDiagnostic,
        routing: RoutingSemantics::PassiveDiagnostic,
        summary: "collect a redacted diagnostic support bundle",
    },
    #[cfg(feature = "cluster")]
    CommandSurface {
        path: "cluster fuse-client",
        class: CommandClass::UserspaceHarness,
        routing: RoutingSemantics::UserspaceHarness,
        summary: "mount the authenticated VFS RPC frontend without opening local Pool members",
    },
    #[cfg(feature = "cluster")]
    CommandSurface {
        path: "cluster identity create",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "create a host-local node credential and separate shareable public identity",
    },
    #[cfg(feature = "cluster")]
    CommandSurface {
        path: "cluster volume-voter",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "start or check a fixed-roster block voter from one shared deployment; check is not quorum status",
    },
    #[cfg(feature = "cluster")]
    CommandSurface {
        path: "cluster volume-status",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "query authenticated block quorum reservations without opening local Pool or holder state",
    },
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-recover-return",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "replay a checkpointed block holder return without reopening admission",
    },
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "cluster filesystem-recover-return",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "replay a checkpointed filesystem holder return without reopening admission",
    },
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-recall",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "request an exact block grant recall without confirming drain or return",
    },
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-maintenance",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "quorum-confirmed block acquisition hold or exact resume",
    },
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-learner",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "admit, serve or confirm a nonvoting block learner without changing quorum",
    },
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-cancel-writer-ticket",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "quorum-confirm exact writer ticket cancellation without opening holder state or returning a grant",
    },
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-retire-holder",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "commit permanent retirement for this block holder without releasing any grants",
    },
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-create-deployment",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "publish a checked public block deployment bundle without changing membership",
    },
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-install-seed",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::OfflineDiscoveryOrImportInput,
        summary: "install one exact exported block seed onto a blank Linux member without enrollment",
    },
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-credentials init-ca",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "create a new private offline block deployment signer",
    },
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-credentials request",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "generate a host-local private key and shareable certificate request",
    },
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    CommandSurface {
        path: "cluster volume-credentials issue",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::NoLivePoolState,
        summary: "sign a block deployment leaf offline without enrolling it",
    },
    #[cfg(feature = "cluster")]
    CommandSurface {
        path: "cluster pool create",
        class: CommandClass::Prototype,
        routing: RoutingSemantics::PrototypeOnly,
        summary: "prototype clustered pool creation; not final distributed operator UAPI",
    },
    #[cfg(feature = "cluster")]
    CommandSurface {
        path: "cluster placement exercise",
        class: CommandClass::DevelopmentDiagnostic,
        routing: RoutingSemantics::DevelopmentExercise,
        summary: "development diagnostic exercise for placement-map code",
    },
    #[cfg(feature = "cluster")]
    CommandSurface {
        path: "cluster heal exercise",
        class: CommandClass::DevelopmentDiagnostic,
        routing: RoutingSemantics::DevelopmentExercise,
        summary: "development diagnostic exercise for placement-heal code",
    },
    #[cfg(feature = "cluster")]
    CommandSurface {
        path: "cluster status",
        class: CommandClass::PublicOperator,
        routing: RoutingSemantics::LiveOwner,
        summary: "fail closed without live cluster status evidence; the current live-owner protocol does not support this request",
    },
    CommandSurface {
        path: "directory-backed pool media",
        class: CommandClass::RemovedOrUnsupported,
        routing: RoutingSemantics::Removed,
        summary: "directory object-store pool media is retired for operator pool commands",
    },
    CommandSurface {
        path: "pool integrity-check --backing-dir",
        class: CommandClass::RemovedOrUnsupported,
        routing: RoutingSemantics::Removed,
        summary:
            "directory object-store integrity scan mode is retired; use --devices or live owner",
    },
    CommandSurface {
        path: "snapshot --backing-dir",
        class: CommandClass::RemovedOrUnsupported,
        routing: RoutingSemantics::Removed,
        summary: "directory object-store snapshot mode is retired",
    },
    #[cfg(feature = "block-volume")]
    CommandSurface {
        path: "block --backing-dir",
        class: CommandClass::RemovedOrUnsupported,
        routing: RoutingSemantics::Removed,
        summary: "directory object-store block-volume mode is retired",
    },
    CommandSurface {
        path: "device remove --backing-dir",
        class: CommandClass::RemovedOrUnsupported,
        routing: RoutingSemantics::Removed,
        summary: "offline directory device removal is retired",
    },
    CommandSurface {
        path: "device remove --surviving-dirs",
        class: CommandClass::RemovedOrUnsupported,
        routing: RoutingSemantics::Removed,
        summary: "offline directory survivor-device removal is retired",
    },
];

#[cfg(test)]
pub(crate) fn find_surface(path: &str) -> Option<&'static CommandSurface> {
    COMMAND_SURFACES.iter().find(|surface| surface.path == path)
}

#[cfg(test)]
pub(crate) fn removed_surface_error(path: &str) -> String {
    match find_surface(path) {
        Some(surface) if surface.class == CommandClass::RemovedOrUnsupported => format!(
            "tidefsctl {path}: removed or unsupported command surface; {}",
            surface.summary
        ),
        Some(surface) => format!(
            "tidefsctl {path}: command is classified as {}; refusing removed-surface error generation",
            surface.class.label()
        ),
        None => format!("tidefsctl {path}: unknown command surface"),
    }
}

pub(crate) fn root_long_about() -> String {
    let mut out = String::from(
        "TideFS command-line interface.\n\n\
         Command classification source of truth: ",
    );
    out.push_str(COMMAND_CLASSIFICATION_SOURCE_PATH);
    out.push_str(" (");
    out.push_str(COMMAND_CLASSIFICATION_DOC_MARKER);
    out.push_str(").\n\n");

    for class in CommandClass::HELP_ORDER {
        push_help_section(&mut out, class);
    }

    out.push_str(
        "Pool routing rule:\n  A pool name identifies an imported pool. Imported state is cached and must\n  be queried or changed through the live owner: the kernel UAPI in kernel\n  mode, or the userspace daemon owner in userspace mode. Explicit --devices,\n  --backing-dir, and similar inputs are for offline, discovery, import, or\n  not-yet-imported work; they are not overrides for an imported pool.\n  Directory object-store backing is not pool media.\n\n\
         Removed/unsupported surfaces are hidden from command help and fail closed.\n\n\
         TideFS is pre-alpha. Help text marks harnesses and prototypes instead of\n  treating them as final kernel or distributed operator UAPI.",
    );

    out
}

pub(crate) fn root_after_help() -> &'static str {
    #[cfg(feature = "diagnostics")]
    {
        "Start with `tidefsctl pool --help`, `tidefsctl filesystem --help`, `tidefsctl volume --help`, `tidefsctl kernel --help`, or `tidefsctl diag --help`. Command classification is checked by the repo authority docs and claims gate."
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        "Start with `tidefsctl pool --help`, `tidefsctl filesystem --help`, `tidefsctl volume --help`, or `tidefsctl snapshot --help`. Command classification is checked by the repo authority docs and claims gate."
    }
}

fn push_help_section(out: &mut String, class: CommandClass) {
    out.push_str(class.heading());
    out.push_str(":\n");
    for surface in COMMAND_SURFACES
        .iter()
        .filter(|surface| surface.class == class && surface.visible_in_root_help())
    {
        out.push_str("  ");
        out.push_str(surface.path);
        out.push_str(" [");
        out.push_str(surface.routing.label());
        out.push_str("] - ");
        out.push_str(surface.summary);
        out.push('\n');
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_surface_paths_are_unique() {
        for (index, surface) in COMMAND_SURFACES.iter().enumerate() {
            assert!(
                COMMAND_SURFACES
                    .iter()
                    .skip(index + 1)
                    .all(|other| other.path != surface.path),
                "duplicate command classification path {}",
                surface.path
            );
        }
    }

    #[test]
    fn classification_covers_required_stability_classes() {
        for class in [
            CommandClass::PublicOperator,
            CommandClass::UserspaceHarness,
            CommandClass::OperatorDiagnostic,
            #[cfg(feature = "cluster")]
            CommandClass::Prototype,
            #[cfg(feature = "cluster")]
            CommandClass::DevelopmentDiagnostic,
            CommandClass::RemovedOrUnsupported,
        ] {
            assert!(
                COMMAND_SURFACES
                    .iter()
                    .any(|surface| surface.class == class),
                "missing classification class {}",
                class.label()
            );
        }
    }

    #[cfg(feature = "cluster")]
    #[test]
    fn cluster_exercises_are_not_public_operator_uapi() {
        for path in ["cluster placement exercise", "cluster heal exercise"] {
            let surface = find_surface(path).expect("classified cluster exercise");
            assert_eq!(surface.class, CommandClass::DevelopmentDiagnostic);
            assert_eq!(surface.routing, RoutingSemantics::DevelopmentExercise);
            assert!(
                surface.summary.contains("development diagnostic"),
                "exercise summary should stay diagnostic: {}",
                surface.summary
            );
        }

        let cluster_create = find_surface("cluster pool create").expect("cluster pool classified");
        assert_eq!(cluster_create.class, CommandClass::Prototype);
        assert!(
            cluster_create
                .summary
                .contains("not final distributed operator UAPI"),
            "cluster pool create must not claim final distributed UAPI"
        );
    }

    #[test]
    fn imported_pool_commands_keep_live_owner_routing_classification() {
        for path in [
            "pool status",
            "pool export",
            "pool destroy",
            "pool get",
            "pool set",
            "pool list-props",
            "pool scrub",
            "pool repair",
            "dataset create filesystem",
            "dataset create volume",
            "dataset defrag",
            "filesystem create",
            "volume resize",
            "snapshot create",
            "snapshot clone create",
            "snapshot bookmark create",
            "snapshot prune",
            "snapshot prune-scheduled policy",
            "snapshot prune-scheduled plan",
            "snapshot prune-scheduled enable",
            "snapshot prune-scheduled disable",
            "snapshot prune-scheduled status",
            "snapshot prune-scheduled refusals",
            "snapshot prune-scheduled results",
            "device remove",
            "device replace",
            "device offline",
            "device online",
            #[cfg(feature = "block-volume")]
            "block attach",
        ] {
            let surface = find_surface(path).expect("classified imported-pool command");
            assert!(
                matches!(
                    surface.routing,
                    RoutingSemantics::LiveOwner | RoutingSemantics::LiveOwnerOrOfflineInput
                ),
                "{path} must route imported pools through the live owner, got {}",
                surface.routing
            );
        }
    }

    #[test]
    #[cfg(feature = "replication-io")]
    fn snapshot_receive_classification_is_unsupported() {
        let surface = find_surface("snapshot receive").expect("snapshot receive classified");
        assert_eq!(surface.class, CommandClass::RemovedOrUnsupported);
        assert_eq!(surface.routing, RoutingSemantics::Removed);
        assert!(!surface.visible_in_root_help());
    }

    #[test]
    #[cfg(not(feature = "replication-io"))]
    fn disabled_replication_io_has_no_classified_command_surface() {
        assert!(find_surface("snapshot send").is_none());
        assert!(find_surface("snapshot receive").is_none());
    }

    #[test]
    fn snapshot_export_classification_requires_offline_input() {
        let surface = find_surface("snapshot export").expect("snapshot export classified");
        assert_eq!(surface.class, CommandClass::PublicOperator);
        assert_eq!(surface.routing, RoutingSemantics::OfflineDiscoveryOrImportInput);
        assert!(surface.summary.contains("exported Pool members"));
    }

    #[test]
    fn snapshot_extract_classification_is_live_owner_runtime() {
        let surface = find_surface("snapshot extract").expect("snapshot extract classified");
        assert_eq!(surface.class, CommandClass::PublicOperator);
        assert_eq!(surface.routing, RoutingSemantics::LiveOwner);
        assert!(surface.summary.contains("regular file"));
        assert!(surface.summary.contains("live owner"));
        assert!(!surface.summary.contains("runtime-pending"));
    }

    #[test]
    fn removed_surfaces_are_classified_and_error_clearly() {
        for path in [
            "directory-backed pool media",
            "pool integrity-check --backing-dir",
        ] {
            let surface = find_surface(path).expect("classified removed surface");
            assert_eq!(surface.class, CommandClass::RemovedOrUnsupported);
            assert_eq!(surface.routing, RoutingSemantics::Removed);
            let error = removed_surface_error(path);
            assert!(error.contains("removed or unsupported"));
            assert!(error.contains(surface.summary));
        }
    }

    #[test]
    fn root_long_help_is_generated_from_classification() {
        let help = root_long_about();
        assert!(help.contains(COMMAND_CLASSIFICATION_SOURCE_PATH));
        assert!(help.contains(COMMAND_CLASSIFICATION_DOC_MARKER));

        for surface in COMMAND_SURFACES
            .iter()
            .filter(|surface| surface.visible_in_root_help())
        {
            assert!(
                help.contains(surface.path),
                "root help missing classified command {}",
                surface.path
            );
            assert!(
                help.contains(surface.routing.label()),
                "root help missing routing label {}",
                surface.routing.label()
            );
        }

        assert!(!help.contains("pool list [removed]"));
        assert!(!help.contains("device rebuild [removed]"));
        assert!(help.contains("device rebuild [live-owner]"));
    }

    #[test]
    fn command_registry_digest_is_independent_of_surface_order() {
        let digest = compute_command_registry_digest();
        let mut reversed = COMMAND_SURFACES.to_vec();
        reversed.reverse();

        assert_eq!(
            digest,
            compute_command_registry_digest_for_surfaces(&reversed),
            "registry digest must be independent of source-file entry order"
        );
    }

    #[test]
    fn command_registry_digest_changes_for_each_canonical_field() {
        let base = CommandRegistryDigestEntry {
            path: "pool status",
            class: "public-operator",
            routing: "live-owner-or-offline-input",
            admission: "local-only",
            visibility: "visible",
            summary: "query the live owner by pool name",
        };
        let base_digest = compute_command_registry_digest_from_entries(vec![base]);

        for (field, changed) in [
            (
                "path",
                CommandRegistryDigestEntry {
                    path: "pool status changed",
                    ..base
                },
            ),
            (
                "class",
                CommandRegistryDigestEntry {
                    class: "operator-diagnostic",
                    ..base
                },
            ),
            (
                "routing",
                CommandRegistryDigestEntry {
                    routing: "passive-diagnostic",
                    ..base
                },
            ),
            (
                "admission",
                CommandRegistryDigestEntry {
                    admission: "unguarded",
                    ..base
                },
            ),
            (
                "visibility",
                CommandRegistryDigestEntry {
                    visibility: "hidden",
                    ..base
                },
            ),
            (
                "summary",
                CommandRegistryDigestEntry {
                    summary: "query a changed live-owner status summary",
                    ..base
                },
            ),
        ] {
            assert_ne!(
                base_digest,
                compute_command_registry_digest_from_entries(vec![changed]),
                "registry digest must change when {field} changes"
            );
        }
    }

    #[test]
    fn command_registry_digest_preserves_field_boundaries() {
        let first = CommandRegistryDigestEntry {
            path: "ab",
            class: "c",
            routing: "d",
            admission: "e",
            visibility: "f",
            summary: "g",
        };
        let second = CommandRegistryDigestEntry {
            path: "a",
            class: "bc",
            routing: "d",
            admission: "e",
            visibility: "f",
            summary: "g",
        };

        assert_ne!(
            compute_command_registry_digest_from_entries(vec![first]),
            compute_command_registry_digest_from_entries(vec![second]),
            "adjacent field bytes must not collapse into the same digest input"
        );
    }

    // -- StatusSource tests --

    #[test]
    fn status_source_labels_are_distinct_and_stable() {
        use super::StatusSource;
        let sources = [
            (StatusSource::LiveOwner, "source:live-owner"),
            (
                StatusSource::UnavailableLiveOwner,
                "source:unavailable-live-owner",
            ),
            (
                StatusSource::UnsupportedLocalMode,
                "source:unsupported-local-mode",
            ),
            (StatusSource::KernelUapi, "source:kernel-uapi"),
            (StatusSource::UserspaceDaemon, "source:userspace-daemon"),
            (StatusSource::OfflineMemberLabels, "source:offline-member-labels"),
            (
                StatusSource::CachedLocalMetadata,
                "source:cached-local-metadata",
            ),
            (StatusSource::CommandLineParse, "source:command-line-parse"),
            (
                StatusSource::StaticConfiguration,
                "source:static-configuration",
            ),
            (
                StatusSource::UnsupportedOrOffline,
                "source:unsupported-or-offline",
            ),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for (source, label) in &sources {
            assert_eq!(source.label(), *label, "StatusSource label mismatch");
            assert!(
                seen.insert(*label),
                "duplicate StatusSource label: {}",
                label
            );
        }
        assert_eq!(
            seen.len(),
            sources.len(),
            "all StatusSource labels must be covered"
        );
    }

    #[test]
    fn cluster_and_device_status_are_classified_as_public_operator_live_owner() {
        for path in [
            #[cfg(feature = "cluster")]
            "cluster status",
            "device status",
        ] {
            let surface = super::find_surface(path)
                .unwrap_or_else(|| panic!("classified command surface for {path}"));
            assert_eq!(
                surface.class,
                super::CommandClass::PublicOperator,
                "{path} must be public-operator"
            );
            assert_eq!(
                surface.routing,
                super::RoutingSemantics::LiveOwner,
                "{path} must route through live owner"
            );
            assert!(
                surface.summary.contains("fail closed"),
                "{path} summary must state fail-closed behavior"
            );
        }
    }

    #[test]
    fn status_commands_appear_in_root_help() {
        let help = super::root_long_about();
        for path in [
            #[cfg(feature = "cluster")]
            "cluster status",
            "device status",
        ] {
            assert!(
                help.contains(path),
                "root help must include classified command {path}"
            );
        }
    }

    #[test]
    fn help_command_paths_are_all_registered() {
        let help = super::root_long_about();
        let extracted = extract_help_command_paths(&help);
        for path in &extracted {
            assert!(
                super::find_surface(path).is_some(),
                "help lists command `{path}` that is missing from COMMAND_SURFACES"
            );
        }
        // Sanity: the help must mention at least the non-removed surfaces.
        assert!(
            extracted.len()
                >= super::COMMAND_SURFACES
                    .iter()
                    .filter(|s| s.visible_in_root_help())
                    .count(),
            "help extracted {} paths, expected at least {} visible surfaces",
            extracted.len(),
            super::COMMAND_SURFACES
                .iter()
                .filter(|s| s.visible_in_root_help())
                .count()
        );
    }

    #[test]
    fn prototype_devdiag_removed_surfaces_dont_inherit_public_operator_wording() {
        let forbidden_claim_words = [
            "production operator",
            "final operator",
            "production uapi",
            "final uapi",
            "release-ready",
        ];
        for surface in super::COMMAND_SURFACES.iter().filter(|s| {
            matches!(
                s.class,
                super::CommandClass::Prototype
                    | super::CommandClass::DevelopmentDiagnostic
                    | super::CommandClass::RemovedOrUnsupported
            )
        }) {
            let summary_lower = surface.summary.to_lowercase();
            for word in &forbidden_claim_words {
                assert!(
                    !summary_lower.contains(word),
                    "{} surface `{}` summary claims `{word}`",
                    surface.class.label(),
                    surface.path,
                );
            }
            // Prototype summaries must carry a "not final" qualifier.
            if surface.class == super::CommandClass::Prototype {
                assert!(
                    summary_lower.contains("not final") || summary_lower.contains("prototype"),
                    "prototype surface `{}` summary does not state prototype/not-final status: {}",
                    surface.path,
                    surface.summary
                );
            }
            // Development-diagnostic summaries must stay diagnostic.
            if surface.class == super::CommandClass::DevelopmentDiagnostic {
                assert!(
                    summary_lower.contains("development") || summary_lower.contains("diagnostic"),
                    "development-diagnostic surface `{}` summary does not state diagnostic scope: {}",
                    surface.path,
                    surface.summary
                );
            }
        }
    }
}

/// Extract command paths from `root_long_about()` help text.
/// Command lines match the pattern `  <path> [<routing>] - <summary>`.
#[cfg(test)]
fn extract_help_command_paths(help: &str) -> Vec<&str> {
    let mut paths = Vec::new();
    for line in help.lines() {
        if let Some(rest) = line.strip_prefix("  ") {
            if let Some(idx) = rest.find(" [") {
                let candidate = &rest[..idx];
                if rest[idx..].contains("] - ") {
                    paths.push(candidate);
                }
            }
        }
    }
    paths
}
