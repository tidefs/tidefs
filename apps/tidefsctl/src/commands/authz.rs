// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Local-only admission for privileged `tidefsctl` command handlers.

#[cfg(test)]
use crate::commands::classification::COMMAND_SURFACES;
use tidefs_auth::local_only::{LocalOnlyError, LocalOnlyGuard};
use tidefs_auth::{
    AuthorizationOutcome, RemotePrivilegedAuthorizationEvidence, RemotePrivilegedRefusalReason,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommandAdmission {
    LocalOnly,
    LocalOnlyWhenMutating,
    Unguarded,
}

impl CommandAdmission {
    #[cfg(test)]
    pub(crate) const fn requires_local_only(self) -> bool {
        matches!(self, Self::LocalOnly | Self::LocalOnlyWhenMutating)
    }

    #[cfg(any(feature = "diagnostics", test))]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::LocalOnly => "local-only",
            Self::LocalOnlyWhenMutating => "local-only-when-mutating",
            Self::Unguarded => "unguarded",
        }
    }
}

pub(crate) enum PrivilegedAdmission<'a> {
    LocalOnly(LocalOnlyGuard),
    Remote(RemotePrivilegedAdmission<'a>),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RemotePrivilegedAdmission<'a> {
    pub(crate) evidence: &'a RemotePrivilegedAuthorizationEvidence,
}

impl RemotePrivilegedAdmission<'_> {
    #[cfg(test)]
    pub(crate) const fn evidence(&self) -> &RemotePrivilegedAuthorizationEvidence {
        self.evidence
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RemoteAdmissionRefusal {
    MissingRemoteAuthorizationContext,
    MissingAuditRecord,
    CommandNotPrivileged {
        command: &'static str,
    },
    CommandMismatch {
        expected: &'static str,
        got: String,
    },
    DecisionDenied {
        reason: RemotePrivilegedRefusalReason,
    },
}

impl std::fmt::Display for RemoteAdmissionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingRemoteAuthorizationContext => {
                write!(f, "missing remote authorization context")
            }
            Self::MissingAuditRecord => write!(f, "missing remote authorization audit record"),
            Self::CommandNotPrivileged { command } => {
                write!(f, "`{command}` is not a privileged admission entry")
            }
            Self::CommandMismatch { expected, got } => {
                write!(
                    f,
                    "remote authorization is for `{got}`, expected `{expected}`"
                )
            }
            Self::DecisionDenied { reason } => write!(f, "{reason}"),
        }
    }
}

const LOCAL_ONLY_COMMANDS: &[&str] = &[
    "pool cache-pack-pages",
    "pool cache-ram-slots",
    "pool create",
    "pool import",
    "pool export",
    "pool destroy",
    "pool set",
    "pool repair",
    "device offline",
    "device online",
    "device remove",
    "device replace",
    "device rebuild",
    "snapshot create",
    "snapshot destroy",
    "snapshot export",
    "snapshot extract",
    "snapshot rollback",
    #[cfg(feature = "replication-io")]
    "snapshot send",
    "snapshot clone create",
    "snapshot clone delete",
    "snapshot clone promote",
    "snapshot bookmark create",
    "snapshot bookmark delete",
    "snapshot hold",
    "snapshot release",
    "snapshot prune",
    "snapshot prune-scheduled enable",
    "snapshot prune-scheduled disable",
    "block attach",
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    "block attach-reader",
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    "block attach-writer",
    #[cfg(all(feature = "cluster", target_os = "linux", target_endian = "little"))]
    "block cluster-guest",
    #[cfg(all(target_os = "linux", target_endian = "little"))]
    "block guest",
    #[cfg(target_os = "linux")]
    "block checkpoint-native",
    #[cfg(target_os = "linux")]
    "block local-packs",
    #[cfg(target_os = "linux")]
    "block pack-move",
    #[cfg(target_os = "linux")]
    "block reclaim",
    #[cfg(target_os = "linux")]
    "block snapshot",
    #[cfg(all(target_os = "linux", target_endian = "little"))]
    "block guest-read-only",
    #[cfg(all(target_os = "linux", target_endian = "little"))]
    "block guest-writable",
    "block detach",
    "dataset create filesystem",
    "dataset create volume",
    "dataset defrag",
    "filesystem create",
    #[cfg(all(feature = "virtiofs", target_os = "linux", target_endian = "little"))]
    "filesystem guest",
    "filesystem mount",
    "filesystem probe-canonical-fuse",
    "filesystem probe-selected-root",
    "filesystem umount",
    "filesystem destroy",
    "filesystem rename",
    "filesystem seal-key",
    "filesystem upgrade",
    "filesystem set",
    "volume attach",
    "volume detach",
    "volume create",
    "volume resize",
    "volume destroy",
    "volume rename",
    "volume seal-key",
    "volume set",
    "pool rotate-key",
    "storage-intent policy set",
    "storage-intent policy clear",
    #[cfg(feature = "cluster")]
    "cluster identity create",
    #[cfg(feature = "cluster")]
    "cluster fuse-client",
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    "cluster volume-install-seed",
    #[cfg(all(feature = "cluster", target_os = "linux"))]
    "cluster volume-create-deployment",
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux"))]
    "cluster volume-recover-return",
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux"))]
    "cluster volume-recall",
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux"))]
    "cluster volume-cancel-writer-ticket",
    #[cfg(all(feature = "cluster", feature = "block-volume", target_os = "linux"))]
    "cluster volume-retire-holder",
    "cluster volume-maintenance",
    "cluster volume-learner",
    "defrag",
];

const LOCAL_ONLY_WHEN_MUTATING_COMMANDS: &[&str] = &["filesystem set-strategy"];

const UNGUARDED_COMMANDS: &[&str] = &[
    "pool scan",
    "pool status",
    "pool get",
    "pool list-props",
    "snapshot list",
    "snapshot holds",
    "snapshot get",
    "snapshot scrub",
    "volume scrub",
    "snapshot prune-scheduled policy",
    "snapshot prune-scheduled plan",
    "snapshot prune-scheduled status",
    "snapshot prune-scheduled refusals",
    "snapshot prune-scheduled results",
    "block list",
    "dataset list",
    "filesystem list",
    "filesystem get",
    "filesystem list-props",
    "volume list",
    "volume get",
    "volume list-props",
    "storage-intent explain",
    "storage-intent policy show",
    "storage-intent policy dry-run",
    "merge resolve",
    "merge validate",
    "merge show",
    "pool mount",
    "pool integrity-check",
    "pool scrub",
    "kernel status",
    "cluster status",
    "cluster volume-status",
    // These local CLI handlers validate their own inputs and access. They do
    // not call LocalOnlyGuard and are not remote privileged-action entries.
    "cluster volume-voter",
    #[cfg(target_os = "linux")]
    "cluster volume-credentials init-ca",
    #[cfg(target_os = "linux")]
    "cluster volume-credentials request",
    #[cfg(target_os = "linux")]
    "cluster volume-credentials issue",
    "device get",
    "device status",
    "diag",
    #[cfg(feature = "replication-io")]
    "snapshot receive",
    "cluster pool create",
    "cluster placement exercise",
    "cluster heal exercise",
    "pool list",
    "directory-backed pool media",
    "pool integrity-check --backing-dir",
    "snapshot --backing-dir",
    "block --backing-dir",
    "device remove --backing-dir",
    "device remove --surviving-dirs",
];

pub(crate) fn command_admission(command: &str) -> Option<CommandAdmission> {
    if !command_is_enabled(command) {
        None
    } else if LOCAL_ONLY_COMMANDS.contains(&command) {
        Some(CommandAdmission::LocalOnly)
    } else if LOCAL_ONLY_WHEN_MUTATING_COMMANDS.contains(&command) {
        Some(CommandAdmission::LocalOnlyWhenMutating)
    } else if UNGUARDED_COMMANDS.contains(&command) {
        Some(CommandAdmission::Unguarded)
    } else {
        None
    }
}

fn command_is_enabled(command: &str) -> bool {
    if command == "block cluster-guest" {
        cfg!(all(
            feature = "block-volume",
            feature = "cluster",
            target_os = "linux",
            target_endian = "little"
        ))
    } else if matches!(command, "block attach-reader" | "block attach-writer") {
        cfg!(all(
            feature = "block-volume",
            feature = "cluster",
            target_os = "linux"
        ))
    } else if command == "block local-packs" {
        cfg!(all(feature = "block-volume", target_os = "linux"))
    } else if command.starts_with("block ") || matches!(command, "volume attach" | "volume detach") {
        cfg!(feature = "block-volume")
    } else if command.starts_with("cluster ") {
        cfg!(feature = "cluster")
    } else if matches!(command, "diag" | "kernel status") {
        cfg!(feature = "diagnostics")
    } else if command.starts_with("merge ") {
        cfg!(feature = "receive-merge")
    } else if matches!(command, "snapshot send" | "snapshot receive") {
        cfg!(feature = "replication-io")
    } else if command.starts_with("storage-intent ") {
        cfg!(feature = "storage-intent")
    } else {
        true
    }
}

#[cfg(test)]
pub(crate) fn command_surface_authority_table() -> String {
    let mut out = String::from("| Command | Class | Routing | Admission | Help | Summary |\n");
    out.push_str("|---|---|---|---|---|---|\n");

    for surface in COMMAND_SURFACES {
        let admission =
            command_admission(surface.path).expect("classified command surface admission");
        out.push_str("| `");
        out.push_str(surface.path);
        out.push_str("` | `");
        out.push_str(surface.class.label());
        out.push_str("` | `");
        out.push_str(surface.routing.label());
        out.push_str("` | `");
        out.push_str(admission.label());
        out.push_str("` | `");
        out.push_str(if surface.visible_in_root_help() {
            "visible"
        } else {
            "hidden"
        });
        out.push_str("` | ");
        out.push_str(surface.summary);
        out.push_str(" |\n");
    }

    out
}

pub(crate) fn require_local_only(command: &'static str) -> LocalOnlyGuard {
    debug_assert!(
        matches!(
            command_admission(command),
            Some(CommandAdmission::LocalOnly | CommandAdmission::LocalOnlyWhenMutating)
        ),
        "missing local-only admission for privileged command {command}"
    );
    match require_privileged_admission(command, None) {
        PrivilegedAdmission::LocalOnly(guard) => guard,
        PrivilegedAdmission::Remote(remote) => unreachable!(
            "remote context for {} was supplied unexpectedly",
            remote.evidence.command
        ),
    }
}

fn require_local_only_guard(command: &'static str) -> LocalOnlyGuard {
    LocalOnlyGuard::new(command).unwrap_or_else(|err| refuse(command, err))
}

pub(crate) fn require_privileged_admission<'a>(
    command: &'static str,
    remote_authorization: Option<&'a RemotePrivilegedAuthorizationEvidence>,
) -> PrivilegedAdmission<'a> {
    if let Some(evidence) = remote_authorization {
        match remote_privileged_admission(command, Some(evidence)) {
            Ok(admission) => PrivilegedAdmission::Remote(admission),
            Err(err) => refuse_remote(command, err),
        }
    } else {
        PrivilegedAdmission::LocalOnly(require_local_only_guard(command))
    }
}

pub(crate) fn remote_privileged_admission<'a>(
    command: &'static str,
    remote_authorization: Option<&'a RemotePrivilegedAuthorizationEvidence>,
) -> Result<RemotePrivilegedAdmission<'a>, RemoteAdmissionRefusal> {
    // These commands act on local pack custody. A CLI admission entry does
    // not register a remote operation for either one.
    if matches!(command, "block local-packs" | "pool cache-pack-pages")
        || !matches!(
            command_admission(command),
            Some(CommandAdmission::LocalOnly | CommandAdmission::LocalOnlyWhenMutating)
        )
    {
        return Err(RemoteAdmissionRefusal::CommandNotPrivileged { command });
    }

    let evidence =
        remote_authorization.ok_or(RemoteAdmissionRefusal::MissingRemoteAuthorizationContext)?;

    if evidence.command != command {
        return Err(RemoteAdmissionRefusal::CommandMismatch {
            expected: command,
            got: evidence.command.clone(),
        });
    }

    if evidence.audit_event_id.0 == 0 {
        return Err(RemoteAdmissionRefusal::MissingAuditRecord);
    }

    match &evidence.decision.outcome {
        AuthorizationOutcome::Allowed | AuthorizationOutcome::AllowedWithOverride { .. }
            if evidence.refusal.is_none() =>
        {
            Ok(RemotePrivilegedAdmission { evidence })
        }
        _ => Err(RemoteAdmissionRefusal::DecisionDenied {
            reason: evidence.refusal.clone().unwrap_or_else(|| {
                RemotePrivilegedRefusalReason::AuthorizationDenied {
                    reason: "remote authorization decision denied".into(),
                }
            }),
        }),
    }
}

pub(crate) fn require_local_only_when_mutating(
    command: &'static str,
    mutating: bool,
) -> Option<LocalOnlyGuard> {
    if mutating {
        Some(require_local_only(command))
    } else {
        None
    }
}

fn refuse(command: &'static str, err: LocalOnlyError) -> ! {
    eprintln!("tidefsctl {command}: {err}");
    std::process::exit(1);
}

fn refuse_remote(command: &'static str, err: RemoteAdmissionRefusal) -> ! {
    eprintln!("tidefsctl {command}: remote authorization refused: {err}");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::classification::{CommandClass, RoutingSemantics};
    use tidefs_auth::{
        ActionClass, AuditEventId, AuthorizationDecision, AuthorizationRequest, Principal,
        PrincipalClass, PrincipalId, ScopeSelector,
    };

    fn allowed_remote_evidence(command: &str) -> RemotePrivilegedAuthorizationEvidence {
        let principal = Principal::new(
            PrincipalId::new(7),
            PrincipalClass::HumanOperator,
            11,
            Vec::new(),
        );
        RemotePrivilegedAuthorizationEvidence {
            command: command.into(),
            decision: AuthorizationDecision {
                request: AuthorizationRequest::new(
                    principal,
                    44,
                    ActionClass::Publish,
                    ScopeSelector::All,
                ),
                outcome: AuthorizationOutcome::Allowed,
                matched_roles: vec!["operator".into()],
                decided_at_millis: 123,
                decider_node_id: 9,
            },
            audit_event_id: AuditEventId::new(1),
            chain_anchor: None,
            refusal: None,
        }
    }

    #[test]
    fn issue_239_privileged_commands_require_local_only() {
        for command in [
            "pool create",
            "pool destroy",
            "pool repair",
            "device offline",
            "device online",
            "device remove",
            "device replace",
            "device rebuild",
            "snapshot create",
            "snapshot destroy",
            "snapshot export",
            "snapshot extract",
            "snapshot clone create",
            "snapshot clone delete",
            "snapshot clone promote",
            "snapshot bookmark create",
            "snapshot bookmark delete",
            "snapshot hold",
            "snapshot release",
            "snapshot prune",
            #[cfg(feature = "block-volume")]
            "block attach",
            #[cfg(all(feature = "block-volume", feature = "cluster", target_os = "linux"))]
            "block attach-reader",
            #[cfg(all(feature = "block-volume", feature = "cluster", target_os = "linux"))]
            "block attach-writer",
            #[cfg(all(
                feature = "block-volume",
                feature = "cluster",
                target_os = "linux",
                target_endian = "little"
            ))]
            "block cluster-guest",
            #[cfg(all(feature = "block-volume", target_os = "linux"))]
            "block checkpoint-native",
            #[cfg(all(feature = "block-volume", target_os = "linux"))]
            "block pack-move",
            #[cfg(all(feature = "block-volume", target_os = "linux"))]
            "block reclaim",
            #[cfg(all(feature = "block-volume", target_os = "linux"))]
            "block snapshot",
            #[cfg(all(
                feature = "block-volume",
                target_os = "linux",
                target_endian = "little"
            ))]
            "block guest-read-only",
            #[cfg(all(
                feature = "block-volume",
                target_os = "linux",
                target_endian = "little"
            ))]
            "block guest-writable",
            #[cfg(feature = "block-volume")]
            "block detach",
            "dataset create filesystem",
            "dataset create volume",
            "dataset defrag",
            "filesystem create",
            "filesystem mount",
            "filesystem umount",
            "filesystem destroy",
            "filesystem rename",
            "filesystem set-strategy",
            "filesystem seal-key",
            "filesystem upgrade",
            "filesystem set",
            #[cfg(feature = "block-volume")]
            "volume attach",
            #[cfg(feature = "block-volume")]
            "volume detach",
            "volume create",
            "volume resize",
            "volume destroy",
            "volume rename",
            "volume seal-key",
            "volume set",
            "pool rotate-key",
            "defrag",
        ] {
            let admission = command_admission(command).expect("classified command admission");
            assert!(
                admission.requires_local_only(),
                "{command} should require LocalOnlyGuard"
            );
        }
    }

    #[test]
    fn read_only_and_diagnostic_commands_stay_unguarded() {
        for command in [
            "pool scan",
            "pool status",
            "pool get",
            "pool list-props",
            "snapshot list",
            "snapshot holds",
            "snapshot get",
            "snapshot scrub",
            "volume scrub",
            #[cfg(feature = "block-volume")]
            "block list",
            "filesystem list",
            "filesystem get",
            "filesystem list-props",
            "volume list",
            "volume get",
            "volume list-props",
            #[cfg(feature = "storage-intent")]
            "storage-intent explain",
            "pool integrity-check",
            "pool scrub",
            #[cfg(feature = "diagnostics")]
            "kernel status",
            #[cfg(feature = "cluster")]
            "cluster status",
            "device get",
            "device status",
            #[cfg(feature = "diagnostics")]
            "diag",
            #[cfg(feature = "cluster")]
            "cluster pool create",
            #[cfg(feature = "cluster")]
            "cluster placement exercise",
            #[cfg(feature = "cluster")]
            "cluster heal exercise",
        ] {
            assert_eq!(
                command_admission(command),
                Some(CommandAdmission::Unguarded),
                "{command} should not acquire the privileged guard"
            );
        }
    }

    #[test]
    #[cfg(not(feature = "replication-io"))]
    fn disabled_replication_io_has_no_admission_surface() {
        assert_eq!(command_admission("snapshot send"), None);
        assert_eq!(command_admission("snapshot receive"), None);
    }

    #[test]
    fn filesystem_set_strategy_only_guards_mutation_mode() {
        assert_eq!(
            command_admission("filesystem set-strategy"),
            Some(CommandAdmission::LocalOnlyWhenMutating)
        );
    }

    #[cfg(feature = "cluster")]
    #[test]
    fn block_voter_and_credentials_do_not_enter_remote_privileged_admission() {
        for command in [
            "cluster volume-voter",
            #[cfg(target_os = "linux")]
            "cluster volume-credentials init-ca",
            #[cfg(target_os = "linux")]
            "cluster volume-credentials request",
            #[cfg(target_os = "linux")]
            "cluster volume-credentials issue",
        ] {
            assert_eq!(command_admission(command), Some(CommandAdmission::Unguarded));
            let evidence = allowed_remote_evidence(command);
            assert!(matches!(
                remote_privileged_admission(command, Some(&evidence)),
                Err(RemoteAdmissionRefusal::CommandNotPrivileged { command: refused })
                    if refused == command
            ));
        }
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn unavailable_snapshot_receive_is_not_remote_privileged() {
        let command = "snapshot receive";
        assert_eq!(command_admission(command), Some(CommandAdmission::Unguarded));
        let evidence = allowed_remote_evidence(command);
        assert!(matches!(
            remote_privileged_admission(command, Some(&evidence)),
            Err(RemoteAdmissionRefusal::CommandNotPrivileged { command: refused })
                if refused == command
        ));
    }

    #[test]
    fn all_command_surfaces_have_an_admission_decision() {
        for surface in COMMAND_SURFACES {
            assert!(
                command_admission(surface.path).is_some(),
                "missing admission decision for {}",
                surface.path
            );
        }
    }

    /// Return true when `path` names a command that mutates pool, device,
    /// dataset, snapshot, block, or cluster state.
    ///
    /// Matches on individual space-separated words so that read-only
    /// variants (e.g. "snapshot holds" vs the mutation "snapshot hold")
    /// are not misclassified.
    #[cfg(test)]
    fn is_mutating_command_path(path: &str) -> bool {
        const MUTATION_VERBS: &[&str] = &[
            "create",
            "destroy",
            "delete",
            "set",
            "remove",
            "attach",
            "detach",
            "send",
            "receive",
            "rollback",
            "prune",
            "defrag",
            "rename",
            "seal-key",
            "rotate-key",
            "upgrade",
            "promote",
            "hold",
            "release",
            "import",
            "export",
            "repair",
            "rebuild",
            "offline",
            "online",
        ];
        path.split_whitespace()
            .any(|word| MUTATION_VERBS.contains(&word))
    }

    #[test]
    fn public_operator_mutations_are_not_silent_unguarded_entries() {
        for surface in COMMAND_SURFACES
            .iter()
            .filter(|surface| surface.class == CommandClass::PublicOperator)
        {
            let admission = command_admission(surface.path).unwrap_or_else(|| {
                panic!(
                    "public operator command {} lacks admission metadata",
                    surface.path
                )
            });
            // Mutating public-operator commands must not be Unguarded.
            if is_mutating_command_path(surface.path) {
                assert!(
                    admission.requires_local_only(),
                    "mutating public operator command `{}` is silently unguarded \
                     (admission: {}); privileged mutation must require local-only",
                    surface.path,
                    admission.label()
                );
            }
        }
    }

    #[test]
    fn volume_carrier_authority_requires_the_block_feature() {
        for command in ["volume attach", "volume detach"] {
            assert_eq!(
                command_admission(command),
                cfg!(feature = "block-volume").then_some(CommandAdmission::LocalOnly),
            );
        }
    }

    #[test]
    fn named_local_packs_only_admit_the_local_block_cli() {
        let command = "block local-packs";
        let enabled = cfg!(all(feature = "block-volume", target_os = "linux"));
        assert_eq!(
            command_admission(command),
            enabled.then_some(CommandAdmission::LocalOnly)
        );
        let surface = COMMAND_SURFACES.iter().find(|surface| surface.path == command);
        assert_eq!(
            surface.map(|surface| surface.routing),
            enabled.then_some(RoutingSemantics::LiveOwner)
        );
        let evidence = allowed_remote_evidence(command);
        assert!(matches!(
            remote_privileged_admission(command, Some(&evidence)),
            Err(RemoteAdmissionRefusal::CommandNotPrivileged { command: refused }) if refused == command
        ));
    }

    #[test]
    fn node_pack_policy_refuses_remote_authorization() {
        let command = "pool cache-pack-pages";
        assert_eq!(command_admission(command), Some(CommandAdmission::LocalOnly));
        let evidence = allowed_remote_evidence(command);
        assert!(matches!(
            remote_privileged_admission(command, Some(&evidence)),
            Err(RemoteAdmissionRefusal::CommandNotPrivileged { command: refused }) if refused == command
        ));
    }

    #[test]
    fn admission_entries_all_point_at_registered_command_surfaces() {
        for command in LOCAL_ONLY_COMMANDS
            .iter()
            .copied()
            .chain(LOCAL_ONLY_WHEN_MUTATING_COMMANDS.iter().copied())
            .chain(UNGUARDED_COMMANDS.iter().copied())
            .filter(|command| command_is_enabled(command))
        {
            assert!(
                COMMAND_SURFACES
                    .iter()
                    .any(|surface| surface.path == command),
                "admission entry {command} is missing from COMMAND_SURFACES"
            );
        }
    }

    #[test]
    fn non_final_and_removed_surfaces_do_not_inherit_privileged_claims() {
        for surface in COMMAND_SURFACES.iter().filter(|surface| {
            matches!(
                surface.class,
                CommandClass::Prototype
                    | CommandClass::DevelopmentDiagnostic
                    | CommandClass::RemovedOrUnsupported
            )
        }) {
            assert_eq!(
                command_admission(surface.path),
                Some(CommandAdmission::Unguarded),
                "{} should stay explicitly unguarded rather than borrowing privileged/public claims",
                surface.path
            );
        }
    }

    #[test]
    fn remote_privileged_admission_requires_explicit_context() {
        assert_eq!(
            remote_privileged_admission("pool destroy", None).unwrap_err(),
            RemoteAdmissionRefusal::MissingRemoteAuthorizationContext
        );
    }

    #[test]
    fn remote_privileged_admission_rejects_missing_audit_record() {
        let mut evidence = allowed_remote_evidence("pool destroy");
        evidence.audit_event_id = AuditEventId::new(0);

        assert_eq!(
            remote_privileged_admission("pool destroy", Some(&evidence)).unwrap_err(),
            RemoteAdmissionRefusal::MissingAuditRecord
        );
    }

    #[test]
    fn remote_privileged_admission_rejects_unguarded_command() {
        let evidence = allowed_remote_evidence("pool status");

        assert_eq!(
            remote_privileged_admission("pool status", Some(&evidence)).unwrap_err(),
            RemoteAdmissionRefusal::CommandNotPrivileged {
                command: "pool status"
            }
        );
    }

    #[test]
    fn remote_privileged_admission_rejects_mismatched_command() {
        let evidence = allowed_remote_evidence("pool export");

        assert_eq!(
            remote_privileged_admission("pool destroy", Some(&evidence)).unwrap_err(),
            RemoteAdmissionRefusal::CommandMismatch {
                expected: "pool destroy",
                got: "pool export".into()
            }
        );
    }

    #[test]
    fn remote_privileged_admission_rejects_denied_decision() {
        let mut evidence = allowed_remote_evidence("pool destroy");
        let reason = RemotePrivilegedRefusalReason::MissingCapability {
            capability: "publish".into(),
        };
        evidence.decision.outcome = AuthorizationOutcome::Denied(reason.to_string());
        evidence.refusal = Some(reason.clone());

        assert_eq!(
            remote_privileged_admission("pool destroy", Some(&evidence)).unwrap_err(),
            RemoteAdmissionRefusal::DecisionDenied { reason }
        );
    }

    #[test]
    fn remote_privileged_admission_accepts_allowed_audited_decision() {
        let evidence = allowed_remote_evidence("pool destroy");
        let admission =
            remote_privileged_admission("pool destroy", Some(&evidence)).expect("admission");

        assert_eq!(admission.evidence().audit_event_id, AuditEventId::new(1));
        assert!(admission.evidence().is_allowed());
    }

    #[test]
    fn command_surface_authority_table_carries_registry_and_admission_facts() {
        let table = command_surface_authority_table();
        assert!(table.contains("| Command | Class | Routing | Admission | Help | Summary |"));

        for surface in COMMAND_SURFACES {
            assert!(
                table.contains(surface.path),
                "authority table missing command {}",
                surface.path
            );
            assert!(
                table.contains(surface.class.label()),
                "authority table missing class {}",
                surface.class.label()
            );
            assert!(
                table.contains(surface.routing.label()),
                "authority table missing routing {}",
                surface.routing.label()
            );
            let admission = command_admission(surface.path).expect("admission decision");
            assert!(
                table.contains(admission.label()),
                "authority table missing admission {}",
                admission.label()
            );
            assert!(
                table.contains(surface.summary),
                "authority table missing summary for {}",
                surface.path
            );
        }
    }

    #[cfg(feature = "full")]
    #[test]
    fn operator_authz_boundary_contains_exact_command_authority_table() {
        let doc_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/security/operator-authz-boundary.md");
        let doc = std::fs::read_to_string(&doc_path).expect("read operator authz boundary doc");
        let table = command_surface_authority_table();

        assert!(
            doc.contains(&table),
            "operator authz boundary doc must carry the exact command registry/admission table"
        );
    }
}
