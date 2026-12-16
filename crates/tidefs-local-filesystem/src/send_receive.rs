// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::directory_table::{directory_inode, load_directory, DirectoryTable};
use std::collections::{BTreeMap, BTreeSet};
use std::convert::TryFrom;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tidefs_local_object_store::pool::{is_strict_read_authority_error, Pool};
use tidefs_local_object_store::{
    checksum64, IntegrityDigest64, LocalObjectStore, ObjectKey, StoreError, StoreOptions,
};
use tidefs_pool_runtime::PoolRuntime;
use tidefs_receive_stream::receive_persistence::{
    validate_receive_contract, BaseRootPinLookup, ReceiveContract, ReceivePersistenceError,
};
use tidefs_types_vfs_core::{InodeId, NodeKind};

use crate::constants::*;
use crate::content::*;
use crate::encoding::*;
use crate::encoding::{decode_dedup_redirect, is_dedup_redirect};
use crate::error::{
    FileSystemError, IncrementalReceiveBaseRootIdentity,
    INCREMENTAL_RECEIVE_BASE_ROOT_CONFLICT_OPERATOR_ACTIONS,
};
use crate::object_keys::*;
use crate::persist_received_transaction_objects;
use crate::persistence::get_pool_transaction_manifest_payload;
use crate::receive_persistence::should_import_object;
use crate::records::*;
use crate::root_commit_from_summary;
use crate::roots_with_snapshot_roots;
use crate::types::*;
use crate::validate_namespace_invariants;
use crate::{
    DatasetInodeAuthority, FileSystemState, LocalFileSystem, QuotaTable, Result, ROOT_DATASET_ID,
};
use tidefs_space_accounting::SpaceAccounting;
use tidefs_types_space_accounting_core::SpaceDomainId;

fn fs_io_error(operation: &'static str, path: &Path, source: std::io::Error) -> FileSystemError {
    FileSystemError::Store(StoreError::Io {
        operation,
        path: path.to_path_buf(),
        source,
    })
}

type LoadedStateWithObjectMaps = (
    FileSystemState,
    BTreeMap<InodeId, ObjectKey>,
    BTreeMap<InodeId, ObjectKey>,
);

#[derive(Clone, Debug)]
pub(crate) struct PreparedChangedRecordExport {
    current_identity: RootIdentity,
    roots: Vec<PreparedChangedRecordRoot>,
    total_records: u64,
    payload_bytes: u64,
    stream_version: u16,
    /// Placement epoch from the decoded export; None when sender did not track it.
    placement_epoch: Option<u64>,
    transform_contract: ChangedRecordTransformContract,
}

pub(crate) fn export_changed_records_from_root(
    pool: &mut Pool,
    current_root: &CommittedRootSummary,
    current_state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
    placement_epoch: Option<u64>,
) -> Result<ChangedRecordExport> {
    let roots = send_export_roots(current_root, current_state, None).iter()
        .map(|root| export_changed_record_root(pool, root, root_authentication_key))
        .collect::<Result<Vec<_>>>()?;

    let total_records = roots
        .iter()
        .map(|root| root.records.len() as u64)
        .sum::<u64>();
    let payload_bytes =
        roots
            .iter()
            .flat_map(|root| root.records.iter())
            .try_fold(0_u64, |sum, record| {
                sum.checked_add(record.payload.len() as u64)
                    .ok_or(FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })
            })?;

    Ok(ChangedRecordExport {
        spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
        stream_version: SEND_RECEIVE_STREAM_VERSION,
        current_root: current_root.clone(),
        roots,
        total_records,
        payload_bytes,
        production_fsck_required: false,
        from_root: None,
        incremental: false,
        placement_epoch,
        transform_contract: ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
    })
}

fn send_export_roots(
    current_root: &CommittedRootSummary, state: &FileSystemState,
    base: Option<&CommittedRootSummary>,
) -> Vec<CommittedRootSummary> {
    let mut roots = base.cloned().into_iter().collect::<Vec<_>>();
    roots.push(current_root.clone());
    let mut roots = roots_with_snapshot_roots(roots, state);
    roots.sort_by_key(|root| root.transaction_id);
    let mut seen = BTreeSet::new();
    roots.retain(|root| seen.insert(RootIdentity::from_summary(root)));
    roots
}

#[cfg(target_os = "linux")]
pub(crate) struct SendFileSummary {
    pub(crate) bytes: u64,
    pub(crate) total_records: u64,
    pub(crate) payload_bytes: u64,
    pub(crate) roots: usize,
}

#[cfg(target_os = "linux")]
pub(crate) fn write_export_from_root(
    pool: &mut Pool, current_root: &CommittedRootSummary, state: &FileSystemState,
    base: Option<&CommittedRootSummary>,
    key: RootAuthenticationKey, placement_epoch: Option<u64>, path: &Path,
    file: &mut fs::File,
) -> Result<SendFileSummary> {
    use std::io::{BufWriter, Seek, SeekFrom, Write};

    let unchanged = base.map(|base| incremental_base_content(pool, base, current_root, key)).transpose()?;
    let roots = send_export_roots(current_root, state, base);
    let mut out = BufWriter::with_capacity(64 * 1024, file);
    let output_error = |error| fs_io_error("stage VFSSEND1 stream", path, error);
    out.write_all(&encode_changed_record_header(
        current_root, base, placement_epoch,
        ChangedRecordTransformContract::StoredFrameNoDeviceTransforms, roots.len(),
    )).map_err(output_error)?;
    let mut total_records = 0;
    let mut payload_bytes = 0_u64;
    let mut prefix = Vec::new();
    for root in &roots {
        prefix.clear();
        encode_committed_root_summary(&mut prefix, root);
        out.write_all(&prefix).map_err(output_error)?;
        let count_pos = out.stream_position().map_err(output_error)?;
        out.write_all(&[0; 8]).map_err(output_error)?;
        let mut count = 0_u64;
        visit_changed_records(pool, root, key, |record| {
            if unchanged.as_ref().is_some_and(|base| unchanged_content(base, &record)) {
                return Ok(());
            }
            write_changed_record(&mut out, &mut prefix, &record).map_err(output_error)?;
            count += 1;
            payload_bytes = payload_bytes.checked_add(record.payload.len() as u64)
                .ok_or(FileSystemError::SizeOverflow { requested: u64::MAX })?;
            Ok(())
        })?;
        let end = out.stream_position().map_err(output_error)?;
        out.seek(SeekFrom::Start(count_pos)).map_err(output_error)?;
        out.write_all(&count.to_le_bytes()).map_err(output_error)?;
        out.seek(SeekFrom::Start(end)).map_err(output_error)?;
        total_records += count;
    }
    if base.is_some() {
        require_incremental_records(total_records)?;
    }
    out.flush().map_err(output_error)?;
    let bytes = out.stream_position().map_err(output_error)?;
    Ok(SendFileSummary { bytes, total_records, payload_bytes, roots: roots.len() })
}

/// Export only new or changed records between two committed roots.
///
/// Records present in both roots with the same key and checksum are omitted
/// from the stream, dramatically reducing bandwidth for large datasets with
/// small changes.  This mirrors ZFS `zfs send -i <base> <target>`.
///
/// The receiver must already possess the `from_root` state; only new or
/// modified objects (by object key + checksum) are included.
pub(crate) fn export_incremental_changed_records(
    pool: &mut Pool,
    from_root: &CommittedRootSummary,
    to_root: &CommittedRootSummary,
    current_state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
    placement_epoch: Option<u64>,
) -> Result<ChangedRecordExport> {
    let unchanged = incremental_base_content(pool, from_root, to_root, root_authentication_key)?;
    let mut incremental_roots = Vec::new();
    for source_root in send_export_roots(to_root, current_state, Some(from_root)) {
        let mut records = Vec::new();
        visit_changed_records(pool, &source_root, root_authentication_key, |record| {
            if !unchanged_content(&unchanged, &record) {
                records.push(record);
            }
            Ok(())
        })?;
        // Always include the root for snapshot catalog validation.
        incremental_roots.push(ChangedRecordRoot { source_root, records });
    }

    let total_records = incremental_roots
        .iter()
        .map(|root| root.records.len() as u64)
        .sum::<u64>();
    require_incremental_records(total_records)?;
    let payload_bytes = incremental_roots
        .iter()
        .flat_map(|root| root.records.iter())
        .try_fold(0_u64, |sum, record| {
            sum.checked_add(record.payload.len() as u64)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })
        })?;

    Ok(ChangedRecordExport {
        spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
        stream_version: 2,
        from_root: Some(from_root.clone()),
        current_root: to_root.clone(),
        roots: incremental_roots,
        total_records,
        payload_bytes,
        production_fsck_required: false,
        incremental: true,
        placement_epoch,
        transform_contract: ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
    })
}

type BaseContent = BTreeSet<(ObjectKey, IntegrityDigest64)>;

fn incremental_base_content(
    pool: &mut Pool, from_root: &CommittedRootSummary, to_root: &CommittedRootSummary,
    root_authentication_key: RootAuthenticationKey,
) -> Result<BaseContent> {
    if !from_root.has_transaction_manifest || !from_root.has_root_authentication {
        return Err(FileSystemError::Unsupported {
            operation: "incremental send/receive export",
            reason: "from_root must be manifest-backed and authenticated",
        });
    }
    if !to_root.has_transaction_manifest || !to_root.has_root_authentication {
        return Err(FileSystemError::Unsupported {
            operation: "incremental send/receive export",
            reason: "to_root must be manifest-backed and authenticated",
        });
    }
    if to_root.transaction_id <= from_root.transaction_id {
        return Err(FileSystemError::Unsupported {
            operation: "incremental send/receive export",
            reason: "to_root transaction_id must be greater than from_root transaction_id",
        });
    }

    // Build the set of (object_key, checksum) pairs from the base root.
    let from_root_commit = root_commit_from_summary(from_root);
    let from_manifest_bytes = get_pool_transaction_manifest_payload(
        pool,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
        &from_root_commit,
    )?
    .ok_or(FileSystemError::CorruptState {
        reason: "incremental send: from_root is missing its transaction manifest",
    })?;
    let authentication =
        validate_root_authentication_record(&from_root_commit, root_authentication_key)?;
    if checksum64(&from_manifest_bytes) != from_root_commit.manifest_checksum
        || root_authentication_digest(ROOT_AUTHENTICATION_MANIFEST_DOMAIN, &from_manifest_bytes)
            != authentication.manifest_digest
    {
        return Err(FileSystemError::CorruptState {
            reason: "incremental send base manifest does not match authenticated root",
        });
    }
    let from_manifest = decode_transaction_manifest(&from_manifest_bytes)?;
    Ok(from_manifest
        .entries
        .iter()
        .map(|e| (e.object_key, e.checksum))
        .collect())
}

// Called only after visit_changed_records verifies the payload. Matching a
// base manifest entry is permission to omit bytes, not to skip verification.
fn unchanged_content(base: &BaseContent, record: &ChangedObjectRecord) -> bool {
    matches!(record.role, ChangedRecordObjectRole::VersionedContent | ChangedRecordObjectRole::VersionedContentChunk)
        && base.contains(&(record.object_key, record.checksum))
}

fn require_incremental_records(total_records: u64) -> Result<()> {
    if total_records <= 1 {
        return Err(FileSystemError::Unsupported {
            operation: "incremental send",
            reason: "no changed records between base and target snapshots",
        });
    }
    Ok(())
}

pub(crate) fn export_changed_record_root(
    pool: &mut Pool,
    source_root: &CommittedRootSummary,
    root_authentication_key: RootAuthenticationKey,
) -> Result<ChangedRecordRoot> {
    let mut records = Vec::new();
    visit_changed_records(pool, source_root, root_authentication_key, |record| {
        records.push(record);
        Ok(())
    })?;
    Ok(ChangedRecordRoot { source_root: source_root.clone(), records })
}

fn visit_changed_records(
    pool: &mut Pool,
    source_root: &CommittedRootSummary,
    root_authentication_key: RootAuthenticationKey,
    mut emit: impl FnMut(ChangedObjectRecord) -> Result<()>,
) -> Result<()> {
    if !source_root.has_transaction_manifest || !source_root.has_root_authentication {
        return Err(FileSystemError::Unsupported {
            operation: "send/receive export",
            reason: "only manifest-backed authenticated committed roots can be exported",
        });
    }

    let root = root_commit_from_summary(source_root);
    let _validated_state =
        crate::recovery::load_state_from_transaction_pool(pool, &root, root_authentication_key)?;
    let manifest_key = transaction_manifest_object_key(root.transaction_id);
    let manifest_bytes = get_pool_transaction_manifest_payload(
        pool,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
        &root,
    )?
    .ok_or(FileSystemError::CorruptState {
        reason: "send/receive export root is missing its transaction manifest",
    })?;
    let authentication = validate_root_authentication_record(&root, root_authentication_key)?;
    if checksum64(&manifest_bytes) != root.manifest_checksum
        || root_authentication_digest(ROOT_AUTHENTICATION_MANIFEST_DOMAIN, &manifest_bytes)
            != authentication.manifest_digest
    {
        return Err(FileSystemError::CorruptState {
            reason: "send/receive export manifest does not match authenticated root",
        });
    }
    let manifest = decode_transaction_manifest(&manifest_bytes)?;
    if manifest.transaction_id != root.transaction_id || manifest.generation != root.generation {
        return Err(FileSystemError::CorruptState {
            reason: "send/receive export manifest does not match root",
        });
    }

    emit(ChangedObjectRecord {
        role: ChangedRecordObjectRole::TransactionManifest,
        object_key: manifest_key,
        checksum: checksum64(&manifest_bytes),
        payload: manifest_bytes,
    })?;
    let mut canonical_dedup_keys: BTreeSet<ObjectKey> = BTreeSet::new();
    for entry in manifest.entries {
        let class = if manifest_role_is_content(entry.role) {
            tidefs_local_object_store::DeviceIoClass::Data
        } else {
            tidefs_local_object_store::DeviceIoClass::Metadata
        };
        let payload = pool
            .get_with_current_receipt(class, entry.object_key)?
            .map(|(payload, _)| payload)
            .ok_or(FileSystemError::CorruptState {
                reason: "send/receive export manifest references a missing object",
            })?;
        if checksum64(&payload) != entry.checksum {
            return Err(FileSystemError::CorruptState {
                reason: "send/receive export object checksum does not match manifest",
            });
        }
        // Collect canonical dedup targets so they are included in the
        // export even though the transaction manifest only tracks
        // per-inode keys (not content-addressed canonical keys).
        if entry.role == TransactionManifestObjectRole::VersionedContentChunk
            && is_dedup_redirect(&payload)
        {
            if let Ok(canonical_key) = decode_dedup_redirect(&payload) {
                canonical_dedup_keys.insert(canonical_key);
            }
        }
        emit(ChangedObjectRecord {
            role: ChangedRecordObjectRole::from_manifest_role(entry.role),
            object_key: entry.object_key,
            checksum: entry.checksum,
            payload,
        })?;
    }

    // Include canonical dedup objects in the export.  These are not
    // tracked by the transaction manifest because they are content-
    // addressed and may be shared across files/versions.  Without
    // them the receive side cannot resolve dedup redirects.
    for canonical_key in &canonical_dedup_keys {
        if let Some((payload, _receipt)) = pool.get_with_current_receipt(
            tidefs_local_object_store::DeviceIoClass::Data,
            *canonical_key,
        )? {
            emit(ChangedObjectRecord {
                role: ChangedRecordObjectRole::VersionedContentChunk,
                object_key: *canonical_key,
                checksum: checksum64(&payload),
                payload,
            })?;
        }
    }

    Ok(())
}

/// Validate sender authority evidence carried by a receive stream.
///
/// VFSSEND1 changed-record streams always carry [`SenderAuthorityEvidence::AbsentLocalOnly`]
/// and pass through this gate unchanged.  When VFSSEND2 streams arrive with
/// [`SenderAuthorityEvidence::Distributed`] evidence, this function performs the
/// fail-closed cross-pool authorization check:
///
/// 1. Same-pool: sender UUID matches the local pool → proceed.
/// 2. Cross-pool with authorization: every field must match the provided
///    [`CrossPoolReceiveAuthorization`] exactly → proceed.
/// 3. Cross-pool without authorization → [`FileSystemError::CrossPoolReceiveUnauthorized`].
/// 4. Authorization mismatch → [`FileSystemError::CrossPoolReceiveAuthorizationMismatch`].
///
/// This check does not replace the existing full/incremental target classification,
/// base-root, omitted-content, root-authentication, checksum, namespace, or publish
/// validation — all of those remain required after authorization passes.
pub(crate) fn validate_sender_authority_for_receive(
    authority_evidence: SenderAuthorityEvidence,
    target_pool_uuid: Id128,
    target_dataset_uuid: Id128,
    authorization: Option<&CrossPoolReceiveAuthorization>,
) -> Result<()> {
    match authority_evidence {
        SenderAuthorityEvidence::AbsentLocalOnly => {
            // Legacy local-only stream: no distributed claim, no authorization
            // needed.  Proceed directly to existing receive validation.
            Ok(())
        }
        SenderAuthorityEvidence::Distributed(sender) => {
            // Same-pool shortcut: sender is the local pool.
            if sender.sender_pool_uuid == target_pool_uuid {
                return Ok(());
            }
            // Cross-pool: require exact per-receive authorization.
            let auth = authorization.ok_or(FileSystemError::CrossPoolReceiveUnauthorized {
                sender_pool_uuid: sender.sender_pool_uuid,
            })?;
            if !auth.matches(&sender) {
                // Determine which field mismatched for operator diagnostics.
                let mismatch_field = if auth.sender_pool_uuid != sender.sender_pool_uuid {
                    "sender_pool_uuid"
                } else if auth.sender_pool_epoch != sender.sender_pool_epoch {
                    "sender_pool_epoch"
                } else {
                    "sender_membership_generation"
                };
                return Err(FileSystemError::CrossPoolReceiveAuthorizationMismatch {
                    field: mismatch_field,
                });
            }
            // Cross-pool authorization matches; proceed to existing validation.
            let _ = target_dataset_uuid;
            Ok(())
        }
    }
}

pub(crate) fn validate_changed_record_transform_contract(
    contract: ChangedRecordTransformContract,
) -> Result<()> {
    ChangedRecordTypedTransformMetadata::for_contract(contract).validate_import()
}

const CHANGED_RECORD_MOUNTED_TRANSFORM_METADATA_REQUIRED_REASON: &str =
    "mounted device transforms require typed transform metadata before changed-record streams can be imported";

impl ChangedRecordTypedTransformMetadata {
    fn validate_import(self) -> Result<()> {
        if self.refusal_state == ChangedRecordTransformRefusalState::MissingTypedTransformMetadata {
            return Err(FileSystemError::Unsupported {
                operation: "send/receive transform contract",
                reason: CHANGED_RECORD_MOUNTED_TRANSFORM_METADATA_REQUIRED_REASON,
            });
        }

        debug_assert_eq!(
            self,
            ChangedRecordTypedTransformMetadata::for_contract(
                ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
            )
        );

        if self.stored_frame_contract
            != ChangedRecordStoredFrameContract::StoredFrameNoDeviceTransforms
        {
            return Err(FileSystemError::Unsupported {
                operation: "send/receive transform contract",
                reason: CHANGED_RECORD_MOUNTED_TRANSFORM_METADATA_REQUIRED_REASON,
            });
        }

        if self.plaintext_identity
            != ChangedRecordPlaintextIdentity::StoredFrameBytesAreMountedPlaintext
            || self.transform_frame_identity
                != ChangedRecordTransformFrameIdentity::NotApplicableNoDeviceTransforms
            || self.checksum_layer != ChangedRecordChecksumLayer::StoredFrameBytes
        {
            return Err(FileSystemError::Unsupported {
                operation: "send/receive transform contract",
                reason: CHANGED_RECORD_MOUNTED_TRANSFORM_METADATA_REQUIRED_REASON,
            });
        }

        Ok(())
    }
}

pub(crate) fn validate_changed_record_export(
    export: &ChangedRecordExport,
    is_incremental: bool,
) -> Result<PreparedChangedRecordExport> {
    if export.spec != SEND_RECEIVE_CHANGED_RECORD_SPEC {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive stream",
            reason: "unsupported stream spec",
        });
    }
    // stream_version: 1=full, 2=incremental, 3=full+epoch, 4=incremental+epoch
    if export.stream_version > 4 || export.stream_version == 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive stream",
            reason: "unsupported stream version",
        });
    }
    validate_changed_record_transform_contract(export.transform_contract)?;
    if export.roots.is_empty() {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive stream",
            reason: "stream contains no committed roots",
        });
    }

    let current_identity = RootIdentity::from_summary(&export.current_root);
    if is_incremental {
        if !export.incremental {
            return Err(FileSystemError::Unsupported {
                operation: "incremental receive",
                reason: "stream is a full export; use full receive into a fresh target",
            });
        }
        let from_root = export.from_root.as_ref().ok_or(FileSystemError::Decode {
            object: "local filesystem send/receive stream",
            reason: "incremental stream is missing from_root",
        })?;
        if !from_root.has_transaction_manifest || !from_root.has_root_authentication {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "incremental from_root is not manifest-backed and authenticated",
            });
        }
        if export.current_root.transaction_id <= from_root.transaction_id {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "incremental current root is not newer than from_root",
            });
        }
        if RootIdentity::from_summary(from_root) == current_identity {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "incremental current root matches from_root",
            });
        }
        if !export
            .roots
            .iter()
            .any(|root| committed_root_stream_identity_matches(&root.source_root, from_root))
        {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "incremental from_root is not present in stream roots",
            });
        }
    } else if export.incremental || export.from_root.is_some() {
        return Err(FileSystemError::Unsupported {
            operation: "send/receive import",
            reason: "incremental stream requires incremental receive into an existing target",
        });
    }

    let mut seen_roots = BTreeSet::new();
    let mut prepared_roots = Vec::new();
    for root in &export.roots {
        let identity = RootIdentity::from_summary(&root.source_root);
        if !seen_roots.insert(identity) {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "duplicate committed root in stream",
            });
        }
        prepared_roots.push(prepare_changed_record_root(root, is_incremental)?);
    }

    let current = prepared_roots
        .iter()
        .find(|root| RootIdentity::from_summary(&root.source_root) == current_identity)
        .ok_or(FileSystemError::Decode {
            object: "local filesystem send/receive stream",
            reason: "current root is not present in stream roots",
        })?;

    for snapshot in current.state.snapshots.values() {
        if !crate::snapshot::snapshot_record_retains_data(snapshot) {
            continue;
        }
        let snapshot_identity = RootIdentity::from_summary(&snapshot.root);
        if snapshot.root.transaction_id >= export.current_root.transaction_id {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "current snapshot catalog references a future committed root",
            });
        }
        if !seen_roots.contains(&snapshot_identity) {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "current snapshot catalog references a root missing from the stream",
            });
        }
    }

    let total_records = prepared_roots
        .iter()
        .map(|root| root.records.len() as u64)
        .sum::<u64>();
    let payload_bytes = prepared_roots
        .iter()
        .flat_map(|root| root.records.values())
        .try_fold(0_u64, |sum, record| {
            sum.checked_add(record.payload.len() as u64)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })
        })?;
    if total_records != export.total_records || payload_bytes != export.payload_bytes {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive stream",
            reason: "stream record totals do not match encoded roots",
        });
    }

    Ok(PreparedChangedRecordExport {
        current_identity,
        roots: prepared_roots,
        total_records,
        payload_bytes,
        stream_version: export.stream_version,
        placement_epoch: export.placement_epoch,
        transform_contract: export.transform_contract,
    })
}

fn committed_root_stream_identity_matches(
    candidate: &CommittedRootSummary,
    expected: &CommittedRootSummary,
) -> bool {
    candidate.transaction_id == expected.transaction_id
        && candidate.generation == expected.generation
        && candidate.next_inode_id == expected.next_inode_id
        && candidate.inode_count == expected.inode_count
        && candidate.superblock_checksum == expected.superblock_checksum
        && candidate.has_transaction_manifest
        && expected.has_transaction_manifest
        && candidate.manifest_checksum == expected.manifest_checksum
        && candidate.manifest_entry_count == expected.manifest_entry_count
        && candidate.has_root_authentication
        && expected.has_root_authentication
        && candidate.root_authentication_policy_epoch == expected.root_authentication_policy_epoch
        && candidate.root_authentication_algorithm_suite_id
            == expected.root_authentication_algorithm_suite_id
        && candidate.superblock_digest == expected.superblock_digest
        && candidate.manifest_digest == expected.manifest_digest
        && candidate.intent_coverage == expected.intent_coverage
        && candidate.root_authentication_code == expected.root_authentication_code
}

fn manifest_role_is_content(role: TransactionManifestObjectRole) -> bool {
    matches!(
        role,
        TransactionManifestObjectRole::VersionedContent
            | TransactionManifestObjectRole::VersionedContentChunk
    )
}

fn committed_root_incremental_base_identity_matches(
    candidate: &CommittedRootSummary,
    expected: &CommittedRootSummary,
) -> bool {
    candidate.transaction_id == expected.transaction_id
        && candidate.generation == expected.generation
        && candidate.next_inode_id == expected.next_inode_id
        && candidate.inode_count == expected.inode_count
        && candidate.superblock_checksum == expected.superblock_checksum
        && candidate.has_transaction_manifest
        && expected.has_transaction_manifest
        && candidate.has_root_authentication
        && expected.has_root_authentication
        && candidate.root_authentication_policy_epoch == expected.root_authentication_policy_epoch
        && candidate.root_authentication_algorithm_suite_id
            == expected.root_authentication_algorithm_suite_id
        && candidate.superblock_digest == expected.superblock_digest
}

fn receive_base_root_identity(root: &CommittedRootSummary) -> [u8; 32] {
    *blake3::hash(&encode_root_commit(&root_commit_from_summary(root))).as_bytes()
}

fn receive_dataset_lineage_identity(
    existing: &LocalFileSystem,
    record: &SnapshotRecord,
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"tidefs.local.receive.dataset-lineage.v1");
    hasher.update(&existing.mounted_dataset_id());
    hasher.update(crate::snapshot::snapshot_record_catalog_name(record).as_bytes());
    hasher.update(crate::snapshot::snapshot_record_dataset_id(record).as_bytes());
    hasher.update(&record.root.transaction_id.to_le_bytes());
    hasher.update(&record.root.generation.to_le_bytes());
    hasher.update(&record.root.superblock_checksum.0.to_le_bytes());
    hasher.update(&record.root.manifest_checksum.0.to_le_bytes());
    *hasher.finalize().as_bytes()
}

struct LocalReceiveBaseRootPinLookup<'a> {
    existing: &'a LocalFileSystem,
    authorized_base: &'a CommittedRootSummary,
    completed_generation: Option<u64>,
}

impl LocalReceiveBaseRootPinLookup<'_> {
    fn authorized_record_for_identity(
        &self,
        base_root_identity: &[u8; 32],
    ) -> Option<&SnapshotRecord> {
        if *base_root_identity != receive_base_root_identity(self.authorized_base) {
            return None;
        }
        if self
            .existing
            .ensure_snapshot_authority_consistent()
            .is_err()
        {
            return None;
        }
        self.existing.state.snapshots.values().find(|record| {
            crate::snapshot::snapshot_record_retains_data(record)
                && committed_root_incremental_base_identity_matches(
                    &record.root,
                    self.authorized_base,
                )
                && self
                    .existing
                    .ensure_snapshot_record_authority(record)
                    .is_ok()
        })
    }
}

impl BaseRootPinLookup for LocalReceiveBaseRootPinLookup<'_> {
    fn is_base_root_pinned(&self, base_root_identity: &[u8; 32]) -> bool {
        self.authorized_record_for_identity(base_root_identity)
            .is_some()
    }

    fn dataset_lineage_for_base_root(&self, base_root_identity: &[u8; 32]) -> Option<[u8; 32]> {
        self.authorized_record_for_identity(base_root_identity)
            .map(|record| receive_dataset_lineage_identity(self.existing, record))
    }

    fn latest_completed_receive_generation(
        &self,
        base_root_identity: &[u8; 32],
        dataset_lineage_identity: &[u8; 32],
    ) -> Option<u64> {
        let actual_lineage = self.dataset_lineage_for_base_root(base_root_identity)?;
        if &actual_lineage == dataset_lineage_identity {
            self.completed_generation
        } else {
            None
        }
    }
}

fn receive_contract_error(error: ReceivePersistenceError) -> FileSystemError {
    if let ReceivePersistenceError::ReceiveGenerationReplayed {
        receive_generation,
        completed_generation,
    } = error
    {
        return FileSystemError::ReceiveGenerationReplayed {
            receive_generation,
            completed_generation,
        };
    }
    if matches!(error, ReceivePersistenceError::Store(_)) {
        return FileSystemError::CorruptState {
            reason: "receive contract validation unexpectedly reached object-store persistence",
        };
    }
    FileSystemError::ReceiveStreamRefused {
        reason: error.receiver_refusal_reason(),
    }
}

fn validate_local_incremental_receive_contract(
    existing: &LocalFileSystem,
    audit: &RecoveryAuditReport,
    authorized_base: &CommittedRootSummary,
    export: &ChangedRecordExport,
) -> Result<()> {
    let pin_lookup = LocalReceiveBaseRootPinLookup {
        existing,
        authorized_base,
        completed_generation: audit
            .selected_root
            .as_ref()
            .map(|selected| selected.transaction_id),
    };
    let base_root_identity = receive_base_root_identity(authorized_base);
    let dataset_lineage_identity = pin_lookup
        .dataset_lineage_for_base_root(&base_root_identity)
        .ok_or_else(|| {
            receive_contract_error(ReceivePersistenceError::DatasetLineageUnavailable {
                base_root_identity,
            })
        })?;
    let contract = ReceiveContract {
        base_root_identity,
        dataset_lineage_identity,
        receive_generation: export.current_root.transaction_id,
    };
    validate_receive_contract(contract, &pin_lookup).map_err(receive_contract_error)
}

/// Diagnose an unpinned, previously prepared source without giving it any
/// selection authority. Receipt-backed transaction objects are not enough:
/// the matching destination-signed semantic object must also still exist.
fn has_unpinned_receive_source(
    existing: &LocalFileSystem,
    source: &CommittedRootSummary,
) -> Result<bool> {
    use tidefs_local_object_store::DeviceIoClass;
    use tidefs_pool_runtime::{DatasetRootKind, ROOT_DATASET_ID as ID};
    let pool = existing.store.pool();
    let tx = source.transaction_id;
    let Some((superblock, _)) = pool.get_with_current_receipt(
        DeviceIoClass::Metadata,
        transaction_superblock_object_key(tx),
    )?
    else {
        return Ok(false);
    };
    if Some(root_authentication_digest(
        ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN,
        &superblock,
    )) != source.superblock_digest
    {
        return Ok(false);
    }
    let mut local = root_commit_from_summary(source);
    let Some(manifest) = get_pool_transaction_manifest_payload(
        pool,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
        &local,
    )?
    else {
        return Ok(false);
    };
    local.manifest_checksum = checksum64(&manifest);
    local.root_authentication = Some(root_authentication_record_for_bytes(
        &superblock,
        Some(&manifest),
    ));
    let signed = sign_root_commit(&local, existing.root_authentication_key)?;
    let bytes = encode_root_commit(&signed);
    let reference = PoolRuntime::dataset_root_reference(
        ID,
        DatasetRootKind::Filesystem,
        signed.generation,
        &bytes,
    );
    Ok(pool
        .get_with_payload_digest(DeviceIoClass::Data, reference.object_key)?
        .is_some_and(|(body, digest)| digest == reference.digest && body == bytes))
}

fn verify_incremental_base_root_authority(
    existing: &LocalFileSystem,
    audit: &RecoveryAuditReport,
    from_root: &CommittedRootSummary,
) -> Result<CommittedRootSummary> {
    existing.ensure_snapshot_authority_consistent()?;
    for record in existing.state.snapshots.values() {
        if !crate::snapshot::snapshot_record_retains_data(record) {
            continue;
        }
        if committed_root_incremental_base_identity_matches(&record.root, from_root) {
            existing.ensure_snapshot_record_authority(record)?;
            return Ok(record.root.clone());
        }
    }

    let found_in_recovery_audit = audit
        .valid_committed_roots
        .iter()
        .any(|candidate| committed_root_incremental_base_identity_matches(candidate, from_root));

    Err(FileSystemError::IncrementalReceiveBaseRootConflict {
        from_root: IncrementalReceiveBaseRootIdentity::from_summary(from_root),
        found_in_recovery_audit,
        protected_by_data_retaining_snapshot_or_clone: false,
        operator_action_guidance: INCREMENTAL_RECEIVE_BASE_ROOT_CONFLICT_OPERATOR_ACTIONS,
    })
}

pub(crate) fn prepare_changed_record_root(
    root: &ChangedRecordRoot,
    is_incremental: bool,
) -> Result<PreparedChangedRecordRoot> {
    if !root.source_root.has_transaction_manifest || !root.source_root.has_root_authentication {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "root is not manifest-backed and authenticated",
        });
    }
    let mut records = BTreeMap::new();
    for record in &root.records {
        if checksum64(&record.payload) != record.checksum {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive root",
                reason: "changed-record checksum does not match payload",
            });
        }
        if records.insert(record.object_key, record.clone()).is_some() {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive root",
                reason: "duplicate changed-record object key",
            });
        }
    }

    let root_commit = root_commit_from_summary(&root.source_root);
    let manifest_key = transaction_manifest_object_key(root_commit.transaction_id);
    let manifest_record = records.get(&manifest_key).ok_or(FileSystemError::Decode {
        object: "local filesystem send/receive root",
        reason: "root is missing its transaction manifest record",
    })?;
    if manifest_record.role != ChangedRecordObjectRole::TransactionManifest
        || manifest_record.checksum != root_commit.manifest_checksum
    {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "transaction manifest record does not match root",
        });
    }
    let manifest = decode_transaction_manifest(&manifest_record.payload)?;
    if manifest.transaction_id != root_commit.transaction_id
        || manifest.generation != root_commit.generation
        || manifest.entries.len() as u64 != root_commit.manifest_entry_count
    {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "transaction manifest does not match root",
        });
    }

    for entry in &manifest.entries {
        let record = records.get(&entry.object_key);
        let record = match record {
            Some(r) => r,
            None => {
                // Incremental send/receive omits unchanged content records
                // (VersionedContent / VersionedContentChunk) from the stream.
                // The receiver already has them from the baseline state, so
                // skipping them here is correct.
                if is_incremental && manifest_role_is_content(entry.role) {
                    continue;
                }
                return Err(FileSystemError::Decode {
                    object: "local filesystem send/receive root",
                    reason: "manifest entry is missing from changed-record stream",
                });
            }
        };
        if record.role.to_manifest_role() != Some(entry.role) || record.checksum != entry.checksum {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive root",
                reason: "changed-record role or checksum does not match manifest",
            });
        }
    }
    // TFR-010: canonical dedup records are extra send/receive state.
    // The transaction manifest tracks per-inode chunk keys, but
    // content-addressed dedup redirects reference canonical keys
    // that are not part of the manifest.  The sender includes
    // them so the receiver can resolve dedup redirects.
    let min_expected_records = if is_incremental {
        // Incremental streams omit unchanged content records, so
        // the record count may be lower than manifest entry count.
        1 // at minimum: the manifest itself plus any structural records
    } else {
        manifest.entries.len().saturating_add(1)
    };
    if records.len() < min_expected_records {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "stream root is missing records referenced by the transaction manifest",
        });
    }

    let (state, inode_key_map, dir_key_map) =
        load_state_from_changed_records(&records, &root_commit, &manifest)?;
    validate_transaction_manifest_matches_changed_records(
        &records,
        &root_commit,
        &state,
        &manifest,
        &inode_key_map,
        &dir_key_map,
        is_incremental,
    )?;
    Ok(PreparedChangedRecordRoot {
        source_root: root.source_root.clone(),
        state,
        records,
        extent_edges: manifest.entries.iter()
            .filter(|entry| entry.role == TransactionManifestObjectRole::TransactionExtentMap)
            .map(|entry| entry.object_key)
            .collect(),
    })
}

pub(crate) fn load_state_from_changed_records(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    root: &RootCommitRecord,
    manifest: &TransactionManifestRecord,
) -> Result<LoadedStateWithObjectMaps> {
    let superblock_key = transaction_superblock_object_key(root.transaction_id);
    let superblock_bytes = changed_record_payload(records, superblock_key)?;
    if checksum64(superblock_bytes) != root.superblock_checksum {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "superblock checksum does not match root",
        });
    }
    let root_authentication = root.root_authentication.ok_or(FileSystemError::Decode {
        object: "local filesystem send/receive root",
        reason: "root authentication record is missing",
    })?;
    if root_authentication.record_version != ROOT_AUTHENTICATION_RECORD_VERSION
        || root_authentication.algorithm_suite_id != ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID
        || root_authentication.policy_epoch != ROOT_AUTHENTICATION_POLICY_EPOCH
    {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "unsupported root authentication parameters",
        });
    }
    let actual_superblock_digest =
        root_authentication_digest(ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN, superblock_bytes);
    if Some(actual_superblock_digest) != root.summary().superblock_digest {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "superblock digest does not match root authentication record",
        });
    }
    let manifest_bytes = changed_record_payload(
        records,
        transaction_manifest_object_key(root.transaction_id),
    )?;
    if checksum64(manifest_bytes) != root.manifest_checksum {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "manifest checksum does not match root",
        });
    }
    let actual_manifest_digest =
        root_authentication_digest(ROOT_AUTHENTICATION_MANIFEST_DOMAIN, manifest_bytes);
    if actual_manifest_digest != root_authentication.manifest_digest {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "manifest digest does not match root authentication record",
        });
    }

    let superblock = decode_superblock(superblock_bytes)?;
    if superblock.generation != root.generation
        || superblock.next_inode_id != root.next_inode_id
        || superblock.inode_count != root.inode_count
    {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "superblock fields do not match root",
        });
    }
    if manifest.transaction_id != root.transaction_id || manifest.generation != root.generation {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "manifest fields do not match root",
        });
    }
    let (state, inode_key_map, dir_key_map) = load_state_from_superblock_changed_records(
        records,
        &superblock,
        root.transaction_id,
        &manifest.entries,
    )?;
    Ok((state, inode_key_map, dir_key_map))
}

pub(crate) fn load_state_from_superblock_changed_records(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    superblock: &SuperblockRecord,
    transaction_id: u64,
    manifest_entries: &[TransactionManifestEntry],
) -> Result<LoadedStateWithObjectMaps> {
    // Build inode_id → object_key mappings from the manifest entries.
    // This is necessary because clean (unchanged) inodes and directories
    // may reference keys from previous transactions, not the current one.
    // The manifest is the authoritative source for which keys belong to
    // which logical objects.
    let mut inode_key_map: BTreeMap<InodeId, ObjectKey> = BTreeMap::new();
    let mut inode_rows = BTreeMap::new();
    let mut dir_key_map: BTreeMap<InodeId, ObjectKey> = BTreeMap::new();
    for entry in manifest_entries {
        match entry.role {
            TransactionManifestObjectRole::TransactionInode => {
                let record = records
                    .get(&entry.object_key)
                    .ok_or(FileSystemError::Decode {
                        object: "local filesystem send/receive root",
                        reason: "manifest inode entry is missing from changed-record stream",
                    })?;
                for inode in crate::transaction_inodes::decode_object(&record.payload)? {
                    let id = inode.inode_id;
                    if inode_rows.insert(id, inode).is_some() {
                        return Err(FileSystemError::CorruptState {
                            reason: "stream contains multiple objects for a transaction inode",
                        });
                    }
                    inode_key_map.insert(id, entry.object_key);
                }
            }
            TransactionManifestObjectRole::TransactionDirectory => {
                // Decode the directory payload to find its owning inode_id.
                let record = records
                    .get(&entry.object_key)
                    .ok_or(FileSystemError::Decode {
                        object: "local filesystem send/receive root",
                        reason: "manifest directory entry is missing from changed-record stream",
                    })?;
                let dir_inode_id = directory_inode(&record.payload)?;
                dir_key_map.insert(dir_inode_id, entry.object_key);
            }
            _ => {}
        }
    }

    let mut inodes = BTreeMap::new();
    let mut directories = BTreeMap::new();
    for (word_idx, word) in superblock.inode_allocation_bitmap.iter().enumerate() {
        let mut bits = *word;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let inode_id = InodeId::new((word_idx * 64 + bit as usize + 1) as u64);
            let inode = inode_rows.remove(&inode_id).ok_or(FileSystemError::Decode {
                object: "local filesystem send/receive root",
                reason: "inode allocated in superblock has no corresponding manifest entry",
            })?;
            if inode.kind() == NodeKind::Dir {
                let directory_key =
                    dir_key_map
                        .get(&inode_id)
                        .copied()
                        .ok_or(FileSystemError::Decode {
                            object: "local filesystem send/receive root",
                            reason: "directory inode has no corresponding directory manifest entry",
                        })?;
                let (directory, _) = load_changed_directory(&inode, records, directory_key, transaction_id)?;
                directories.insert(inode_id, directory);
            }
            inodes.insert(inode_id, inode);
        }
    }
    let crate::transaction_extent_map::LoadedMaps {
        maps: extent_maps, births: last_extent_map_write_tx, groups: selected_extent_groups,
    } = crate::transaction_extent_map::load_records(
        manifest_entries, transaction_id,
        crate::object_keys::FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
        &inodes, |key| {
            let record = records.get(&key).filter(|r| r.role == ChangedRecordObjectRole::TransactionExtentMap)
                .ok_or(FileSystemError::Decode {object: "local filesystem send/receive root", reason: "missing extent-map changed record or wrong role"})?;
            Ok(record.payload.clone())
        },
    )?;
    if !inode_rows.is_empty() {
        return Err(FileSystemError::CorruptState { reason: "stream contains an unallocated inode" });
    }
    // The following transaction-manifest comparison validates each carried file row.
    validate_namespace_invariants(&inodes, &directories)?;
    // v3+: snapshots are stored as separate catalog objects, not in the superblock.
    // Send/receive transports the catalog entries separately via changed records.
    let mut snapshots = BTreeMap::new();
    for record in records.values() {
        // Snapshot catalog entries have object keys matching the snapshot catalog prefix.
        // We detect them by checking the changed record role.
        if record.role == ChangedRecordObjectRole::TransactionSnapshotCatalogEntry {
            let snapshot = decode_snapshot_record(&record.payload)?;
            if snapshots.insert(snapshot.name.clone(), snapshot).is_some() {
                return Err(FileSystemError::Decode {
                    object: "local filesystem send/receive root",
                    reason: "duplicate snapshot name in changed records",
                });
            }
        }
    }
    let known_inode_ids: BTreeSet<InodeId> = inodes.keys().cloned().collect();
    let state = FileSystemState {
        inode_authority: DatasetInodeAuthority::from_recovered_inode_ids(
            ROOT_DATASET_ID,
            superblock.next_inode_id,
            known_inode_ids.iter().copied(),
        ),
        generation: superblock.generation.max(1),
        inodes: Arc::new(inodes),
        directories: Arc::new(directories),
        snapshots,
        dirty_content: BTreeSet::new(),
        dirty_inodes: BTreeSet::new(),
        dirty_dirs: BTreeSet::new(),
        committed_inode_keys: BTreeMap::new(),
        committed_directory_keys: BTreeMap::new(),
        quota_table: QuotaTable::new(),
        space_accounting: SpaceAccounting::new(superblock.space_counters, SpaceDomainId::NONE),
        known_inode_ids,
        corrupted_inodes: BTreeSet::new(),
        change_streams: BTreeMap::new(),
        extent_maps: Arc::new(Mutex::new(extent_maps)),
        dirty_extent_maps: BTreeSet::new(),
        last_extent_map_write_tx,
        selected_extent_groups: Arc::new(selected_extent_groups),
        content_compression_policy: ContentCompressionPolicy::default(),
    };
    Ok((state, inode_key_map, dir_key_map))
}

fn load_changed_directory(
    inode: &InodeRecord,
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    directory_key: ObjectKey,
    transaction_id: u64,
) -> Result<(DirectoryTable, Vec<TransactionManifestEntry>)> {
    load_directory(
        inode,
        changed_record_payload(records, directory_key)?,
        transaction_id,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
        |key| {
            let record = records.get(&key).filter(|record| record.role == ChangedRecordObjectRole::DirectoryPage)
                .ok_or(FileSystemError::CorruptState { reason: "stream omits a required directory page" })?;
            Ok(record.payload.clone())
        },
    )
}

pub(crate) fn validate_transaction_manifest_matches_changed_records(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    root: &RootCommitRecord,
    state: &FileSystemState,
    manifest: &TransactionManifestRecord,
    inode_key_map: &BTreeMap<InodeId, ObjectKey>,
    dir_key_map: &BTreeMap<InodeId, ObjectKey>,
    is_incremental: bool,
) -> Result<()> {
    let mut expected = Vec::new();
    let mut previous_inode_key = None;
    for inode in state.inodes.values() {
        if inode.is_file_like() {
            expected.extend(transaction_manifest_entries_for_content_changed_records(
                records,
                inode,
                is_incremental,
            )?);
        }

        let inode_key =
            inode_key_map
                .get(&inode.inode_id)
                .copied()
                .ok_or(FileSystemError::Decode {
                    object: "local filesystem send/receive root",
                    reason: "inode has no corresponding key in manifest",
                })?;
        if previous_inode_key != Some(inode_key) {
            expected.push(TransactionManifestEntry {
                role: TransactionManifestObjectRole::TransactionInode,
                object_key: inode_key,
                checksum: checksum64(changed_record_payload(records, inode_key)?),
            });
        }
        previous_inode_key = Some(inode_key);

        if inode.kind() == NodeKind::Dir {
            let directory_key =
                dir_key_map
                    .get(&inode.inode_id)
                    .copied()
                    .ok_or(FileSystemError::Decode {
                        object: "local filesystem send/receive root",
                        reason: "directory inode has no corresponding key in manifest",
                    })?;
            expected.push(TransactionManifestEntry {
                role: TransactionManifestObjectRole::TransactionDirectory,
                object_key: directory_key,
                checksum: checksum64(changed_record_payload(records, directory_key)?),
            });
            let (_, pages) = load_changed_directory(inode, records, directory_key, root.transaction_id)?;
            expected.extend(pages);
        }
    }

    for entry in manifest
        .entries
        .iter()
        .filter(|entry| entry.role == TransactionManifestObjectRole::TransactionExtentMap)
    {
        expected.push(TransactionManifestEntry {
            role: TransactionManifestObjectRole::TransactionExtentMap,
            object_key: entry.object_key,
            checksum: checksum64(changed_record_payload(records, entry.object_key)?),
        });
    }

    let superblock_key = transaction_superblock_object_key(root.transaction_id);
    expected.push(TransactionManifestEntry {
        role: TransactionManifestObjectRole::TransactionSuperblock,
        object_key: superblock_key,
        checksum: checksum64(changed_record_payload(records, superblock_key)?),
    });

    // Include snapshot catalog entries in the expected manifest.
    // v3+ snapshots are stored as separate catalog objects per
    // transaction; the manifest must account for them.
    for (snapshot_name, _snapshot) in state.snapshots.iter() {
        let snap_key =
            transaction_snapshot_catalog_entry_object_key(root.transaction_id, snapshot_name);
        expected.push(TransactionManifestEntry {
            role: TransactionManifestObjectRole::TransactionSnapshotCatalogEntry,
            object_key: snap_key,
            checksum: checksum64(changed_record_payload(records, snap_key)?),
        });
    }

    // For incremental streams, the expected set excludes content
    // entries for unchanged objects (which the sender omitted).
    // Filter the manifest to match the expected scope before comparing.
    let compare_entries: Vec<&TransactionManifestEntry> = if is_incremental {
        manifest
            .entries
            .iter()
            .filter(|e| {
                !matches!(
                    e.role,
                    TransactionManifestObjectRole::VersionedContent
                        | TransactionManifestObjectRole::VersionedContentChunk
                ) || expected.iter().any(|x| x.object_key == e.object_key)
            })
            .collect()
    } else {
        manifest.entries.iter().collect()
    };
    if compare_entries.len() != expected.len()
        || compare_entries
            .iter()
            .zip(expected.iter())
            .any(|(a, b)| *a != b)
    {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "manifest does not exactly match changed-record payloads",
        });
    }
    Ok(())
}

pub(crate) fn transaction_manifest_entries_for_content_changed_records(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    inode: &InodeRecord,
    is_incremental: bool,
) -> Result<Vec<TransactionManifestEntry>> {
    let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let content_bytes = match records.get(&content_key) {
        Some(record) => record.payload.as_slice(),
        None => {
            if inode.size == 0 {
                return Ok(Vec::new());
            }
            // Incremental streams omit unchanged content records.
            // Return an empty manifest entry set for this inode.
            if is_incremental {
                return Ok(Vec::new());
            }
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive root",
                reason: "changed-record object is missing",
            });
        }
    };
    let layout = decode_content_layout(content_bytes)?;
    validate_content_layout(inode.inode_id, inode, &layout)?;

    let mut entries = vec![TransactionManifestEntry {
        role: TransactionManifestObjectRole::VersionedContent,
        object_key: content_key,
        checksum: checksum64(content_bytes),
    }];
    if let ContentLayout::Chunked(manifest) = layout {
        for chunk_ref in manifest.chunks.iter().filter(|row| !row.is_hole()) {
            let object_key = content_chunk_object_key_for_version(
                manifest.inode_id,
                chunk_ref.data_version,
                chunk_ref.chunk_index,
            );
            if !is_incremental || records.contains_key(&object_key) {
                read_content_chunk_from_changed_records(records, manifest.inode_id, chunk_ref)?;
            }
            // Even when omitted, require the exact key and checksum in the
            // incoming transaction manifest before consulting a retained base.
            entries.push(TransactionManifestEntry {
                role: TransactionManifestObjectRole::VersionedContentChunk,
                object_key,
                checksum: chunk_ref.checksum,
            });
        }
    }
    Ok(entries)
}

pub(crate) fn read_content_layout_from_changed_records(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    inode_id: InodeId,
    record: &InodeRecord,
) -> Result<ContentLayout> {
    let bytes = changed_record_payload(
        records,
        content_object_key_for_version(inode_id, record.data_version),
    )?;
    let layout = decode_content_layout(bytes)?;
    validate_content_layout(inode_id, record, &layout)?;
    Ok(layout)
}

pub(crate) fn read_content_chunk_from_changed_records(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
) -> Result<ContentChunkObject> {
    // Hole (sparse) chunks have no backing data in the changed-record stream.
    if chunk_ref.is_hole() {
        let bytes = vec![0_u8; chunk_ref.len as usize];
        return Ok(ContentChunkObject {
            inode_id,
            data_version: 0,
            chunk_index: chunk_ref.chunk_index,
            bytes,
        });
    }
    let key = content_chunk_object_key_for_version(
        inode_id,
        chunk_ref.data_version,
        chunk_ref.chunk_index,
    );
    let bytes = changed_record_payload(records, key)?;
    if checksum64(bytes) != chunk_ref.checksum {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "content chunk checksum does not match manifest",
        });
    }
    let chunk_bytes: &[u8] = if is_dedup_redirect(bytes) {
        let canonical_key = decode_dedup_redirect(bytes)?;
        records
            .get(&canonical_key)
            .map(|rec| rec.payload.as_slice())
            .ok_or(FileSystemError::Decode {
                object: "local filesystem send/receive root",
                reason: "dedup redirect references a missing canonical changed-record object",
            })?
    } else {
        bytes
    };
    let chunk = decode_content_chunk_exact(chunk_bytes, chunk_ref.len)?;
    // For dedup-resolved chunks, skip inode_id, data_version, and
    // chunk_index checks: the canonical data may differ on all three
    // fields from the redirect reference (#841).
    let dedup_resolved = is_dedup_redirect(bytes);
    if (!dedup_resolved
        && (chunk.inode_id != inode_id
            || chunk.data_version != chunk_ref.data_version
            || chunk.chunk_index != chunk_ref.chunk_index))
        || chunk.bytes.len() != chunk_ref.len as usize
    {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "content chunk fields do not match manifest",
        });
    }
    Ok(chunk)
}

pub(crate) fn changed_record_payload(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    key: ObjectKey,
) -> Result<&[u8]> {
    records
        .get(&key)
        .map(|record| record.payload.as_slice())
        .ok_or(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "changed-record object is missing",
        })
}

fn validate_incremental_content_entry_payload(
    pool: &Pool,
    entry: &TransactionManifestEntry,
    missing_reason: &'static str,
    checksum_reason: &'static str,
) -> Result<()> {
    let payload = pool
        .get_with_current_receipt(
            tidefs_local_object_store::DeviceIoClass::Data,
            entry.object_key,
        )?
        .map(|(payload, _receipt)| payload)
        .ok_or(FileSystemError::Decode {
            object: "local filesystem incremental receive target",
            reason: missing_reason,
        })?;
    if checksum64(&payload) != entry.checksum && !matches_materialized_redirect(entry, &payload)? {
        return Err(FileSystemError::Decode {
            object: "local filesystem incremental receive target",
            reason: checksum_reason,
        });
    }
    Ok(())
}

/// Recover the sender's redirect identity from a strictly receipted local
/// frame, not from an unreferenced canonical object or a matching offset.
fn matches_materialized_redirect(entry: &TransactionManifestEntry, payload: &[u8]) -> Result<bool> {
    if entry.role != TransactionManifestObjectRole::VersionedContentChunk
        || !payload.starts_with(&CONTENT_CHUNK_MAGIC)
    {
        return Ok(false);
    }
    let frame = decode_content_chunk(payload)?;
    if content_chunk_object_key_for_version(frame.inode_id, frame.data_version, frame.chunk_index)
        != entry.object_key
    {
        return Ok(false);
    }
    let canonical = content_dedup_object_key(&compute_content_fingerprint(&frame.bytes));
    Ok(checksum64(&encode_dedup_redirect(canonical)) == entry.checksum)
}

fn validate_omitted_incremental_content_manifest(
    pool: &Pool,
    root: &PreparedChangedRecordRoot,
    entry: &TransactionManifestEntry,
) -> Result<()> {
    let inode = root
        .state
        .inodes
        .values()
        .find(|inode| {
            inode.is_file_like()
                && content_object_key_for_version(inode.inode_id, inode.data_version)
                    == entry.object_key
        })
        .ok_or(FileSystemError::Decode {
            object: "local filesystem incremental receive target",
            reason: "omitted content manifest has no matching file inode",
        })?;

    let layout = MountedContentReadAuthority::new(pool).read_layout(inode.inode_id, inode)?;
    pool_content_graph(pool, inode, &layout)?;
    Ok(())
}

/// Complete a carried content manifest from the *authorized destination snapshot*,
/// not by looking up arbitrary keys left on the target. Stream byte/record totals
/// were checked before this step and continue to describe only the transport.
fn complete_incremental_file_chunks(
    pool: &Pool,
    base: &FileSystemState,
    prepared: &mut PreparedChangedRecordExport,
) -> Result<()> {
    let authority = MountedContentReadAuthority::new(pool);
    let not_in_base = || FileSystemError::CorruptState {
        reason: "omitted chunk does not match the retained incremental base",
    };
    for root in &mut prepared.roots {
        for inode in root.state.inodes.values().filter(|i| i.is_file_like()) {
            let id = inode.inode_id;
            let key = content_object_key_for_version(id, inode.data_version);
            let Some(record) = root.records.get(&key) else {
                continue;
            };
            let ContentLayout::Chunked(layout) = decode_content_layout(&record.payload)? else {
                continue;
            };
            let mut missing = layout
                .chunks
                .iter()
                .filter_map(|row| {
                    let key =
                        content_chunk_object_key_for_version(id, row.data_version, row.chunk_index);
                    (!row.is_hole() && !root.records.contains_key(&key)).then_some((row, key))
                })
                .peekable();
            if missing.peek().is_none() {
                continue;
            }
            let old_inode = base.inodes.get(&id).ok_or_else(not_in_base)?;
            let ContentLayout::Chunked(old_layout) = authority.read_layout(id, old_inode)? else {
                return Err(not_in_base());
            };
            if old_layout.chunk_size != layout.chunk_size {
                return Err(not_in_base());
            }
            let rows = &old_layout.chunks;
            let mut resolved = Vec::new();
            for (row, key) in missing {
                let index = rows
                    .binary_search_by_key(&row.chunk_index, |r| r.chunk_index)
                    .map_err(|_| not_in_base())?;
                let old = &rows[index];
                if old.data_version != row.data_version || old.len != row.len {
                    return Err(not_in_base());
                }
                let mut payload = authority.read_stored_chunk(id, old)?;
                if checksum64(&payload) != old.checksum {
                    return Err(not_in_base());
                }
                if old.checksum != row.checksum {
                    let frame = authority.read_chunk(id, old)?;
                    let canonical =
                        content_dedup_object_key(&compute_content_fingerprint(&frame.bytes));
                    payload = encode_dedup_redirect(canonical);
                    if checksum64(&payload) != row.checksum {
                        return Err(not_in_base());
                    }
                }
                resolved.push((
                    key,
                    ChangedObjectRecord {
                        role: ChangedRecordObjectRole::VersionedContentChunk,
                        object_key: key,
                        checksum: row.checksum,
                        payload,
                    },
                ));
            }
            root.records.extend(resolved);
        }
    }
    Ok(())
}

fn validate_incremental_content_objects(
    pool: &Pool,
    prepared: &PreparedChangedRecordExport,
    normalized: Option<&BTreeSet<(RootIdentity, ObjectKey)>>,
) -> Result<()> {
    for root in &prepared.roots {
        let manifest_key = transaction_manifest_object_key(root.source_root.transaction_id);
        let manifest_record = root
            .records
            .get(&manifest_key)
            .ok_or(FileSystemError::Decode {
                object: "local filesystem send/receive root",
                reason: "incremental receive root is missing its transaction manifest record",
            })?;
        let manifest = decode_transaction_manifest(&manifest_record.payload)?;

        for entry in manifest
            .entries
            .iter()
            .filter(|entry| manifest_role_is_content(entry.role))
        {
            let stream_carries_entry = root.records.contains_key(&entry.object_key);
            if stream_carries_entry {
                // After a cut, an already normalized local layout may carry
                // different placement generations. Only skip the sender-wire
                // checksum for a key proved in both complete, equal graphs.
                if normalized.is_none_or(|keys| {
                    keys.contains(&(
                        RootIdentity::from_summary(&root.source_root),
                        entry.object_key,
                    ))
                }) {
                    continue;
                }
                // Stream preparation validated the wire checksum. A materialized
                // row (or its manifest) has a distinct prepared local checksum.
                let local = TransactionManifestEntry {
                    checksum: root.records[&entry.object_key].checksum,
                    ..entry.clone()
                };
                validate_incremental_content_entry_payload(
                    pool,
                    &local,
                    "content object required by incoming manifest is missing from target",
                    "content object required by incoming manifest failed checksum validation",
                )?;
                continue;
            }

            match entry.role {
                TransactionManifestObjectRole::VersionedContent => {
                    validate_omitted_incremental_content_manifest(pool, root, entry)?;
                }
                TransactionManifestObjectRole::VersionedContentChunk => {
                    validate_incremental_content_entry_payload(
                        pool,
                        entry,
                        "omitted content object required by incremental base is missing from target",
                        "omitted content object required by incremental base failed checksum validation",
                    )?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn incremental_receive_placement_verified_stable(
    local_epoch: Option<u64>,
    stream_epoch: Option<u64>,
) -> Result<bool> {
    match (local_epoch, stream_epoch) {
        (Some(local_epoch), Some(stream_epoch)) if local_epoch == stream_epoch => Ok(true),
        (Some(_), Some(_)) => Err(FileSystemError::Unsupported {
            operation: "incremental receive",
            reason: "stream placement epoch does not match target placement epoch",
        }),
        _ => Ok(false),
    }
}

pub(crate) fn receive_changed_records_into_empty_root(
    root: &Path,
    options: StoreOptions,
    export: &ChangedRecordExport,
    root_authentication_key: RootAuthenticationKey,
    target_pool_uuid: Id128,
    target_dataset_uuid: Id128,
    authorization: Option<&CrossPoolReceiveAuthorization>,
) -> Result<ChangedRecordImportReport> {
    if export.incremental || export.from_root.is_some() {
        return Err(FileSystemError::Unsupported {
            operation: "send/receive import",
            reason: "incremental stream requires incremental receive into an existing target",
        });
    }
    require_absent_receive_target(root)?;
    let prepared = validate_changed_record_export(export, false)?;

    // Validate sender authority before staging any object payloads.
    // VFSSEND1 streams are always AbsentLocalOnly and pass through.
    validate_sender_authority_for_receive(
        export.sender_authority(),
        target_pool_uuid,
        target_dataset_uuid,
        authorization,
    )?;
    let parent = receive_parent(root);
    fs::create_dir_all(parent).map_err(|source| fs_io_error("create_dir_all", parent, source))?;
    let guard = lock_receive_parent(parent)?;
    require_absent_receive_target(root)?;
    let staging = receive_staging_root(root)?;

    // Try to resume from an interrupted prior attempt.
    let completed = match staging.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => {
            require_owned_receive_staging(&staging)?;
            let export_id = compute_export_identity(export);
            match try_load_checkpoint_for_resume(&staging, &options, export_id, prepared.total_records) {
                Ok(Some(cp)) => Some(cp.completed_keys),
                Ok(None) | Err(_) => {
                    // A fresh start must not reuse a directory we failed to remove.
                    fs::remove_dir_all(&staging)
                        .map_err(|error| fs_io_error("remove stale receive staging", &staging, error))?;
                    None
                }
            }
        }
        Ok(_) => return Err(FileSystemError::Unsupported {
            operation: "send/receive import",
            reason: "receive staging entry is not a directory",
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(fs_io_error("inspect receive staging", &staging, error)),
    };
    let skip_keys = match completed {
        Some(keys) => keys,
        None => {
            create_receive_staging(&staging)?;
            BTreeSet::new()
        }
    };

    let result = receive_changed_records_into_staging_with_skip(
        &guard,
        root,
        &staging,
        options,
        prepared,
        root_authentication_key,
        &skip_keys,
    );
    match result {
        Ok((report, _newly_persisted)) => Ok(report),
        Err(e) => {
            // Per RECEIVE_STREAM_MERGE_POLICY §2.2: preserve staging
            // and checkpoint on retryable errors so a retry can resume;
            // remove staging on non-retryable errors that make the
            // checkpoint unrecoverable (export identity mismatch,
            // decode failure, target pool corruption).
            // After rename there is no staged receive to clean up or resume.
            if !matches!(e, FileSystemError::ReceiveParentSyncFailed { .. })
                && !is_receive_error_retryable(&e)
            {
                let _ = fs::remove_dir_all(&staging);
            }
            // Return the original error unchanged regardless of cleanup;
            // the caller decides whether to retry.
            Err(e)
        }
    }
}

/// Prepare all received transaction objects first. Only the single Pool root
/// below can make the new filesystem, its snapshots and its grants reachable.
fn publish_received_roots(
    runtime: &mut PoolRuntime,
    roots: Vec<PreparedChangedRecordRoot>,
    current: RootIdentity,
    auth: RootAuthenticationKey,
) -> Result<(CommittedRootSummary, usize)> {
    use crate::snapshot::{
        reconcile_snapshot_record_catalog_entry, remove_snapshot_record_catalog_entry,
        snapshot_record_dataset_id, snapshot_record_retains_data,
        snapshot_record_typed_root_for_dataset,
    };
    use tidefs_pool_runtime::{DatasetRootKind, DatasetRootUpdate, ROOT_DATASET_ID as ID};
    let mut imported = BTreeMap::new();
    let mut selected = None;
    for incoming in roots {
        let identity = RootIdentity::from_summary(&incoming.source_root);
        let mut state = incoming.state;
        rewrite_snapshot_roots_for_import(&mut state, &imported, identity == current)?;
        let extent_records = incoming.extent_edges.iter().map(|&key| {
            let record = incoming.records.get(&key)
                .filter(|record| record.role == ChangedRecordObjectRole::TransactionExtentMap)
                .ok_or(FileSystemError::CorruptState {
                    reason: "validated receive extent edge is missing its record",
                })?;
            Ok((key, record.payload.as_slice()))
        }).collect::<Result<Vec<_>>>()?;
        let unsigned = persist_received_transaction_objects(
            runtime.pool_mut(),
            &state,
            &incoming.source_root,
            &extent_records,
        )?;
        let signed = sign_root_commit(&unsigned, auth)?;
        // Resolve every staged graph through the same receipt and root checks
        // as a cold mount, before changing any selected catalog entry.
        crate::recovery::load_state_from_transaction_pool_for_dataset(
            runtime.pool(),
            ID,
            &signed,
            auth,
        )?;
        if identity == current {
            selected = Some((signed.clone(), state));
        } else {
            runtime.prepare_snapshot_source_root(
                ID,
                DatasetRootKind::Filesystem,
                signed.generation,
                &encode_root_commit(&signed),
            )?;
        }
        imported.insert(identity, signed.summary());
    }
    let (signed, state) = selected.ok_or(FileSystemError::CorruptState {
        reason: "receive has no current filesystem root",
    })?;
    let reserved = state.space_accounting.counters().reserved_bytes;
    if reserved != crate::committed_extent_usage(&state)?.unwrap_or_default().1 {
        return Err(FileSystemError::CorruptState {
            reason: "received filesystem accounting does not match unwritten extents",
        });
    }
    let held = runtime.filesystem_reserved_bytes(ID);
    if reserved > held {
        runtime.check_unwritten_growth(ID, held, reserved - held, std::iter::empty())?;
    }
    if runtime.dataset_root(ID).is_some() {
        let (previous, _) =
            crate::recovery::load_canonical_committed_state_for_dataset(runtime, ID, auth)?;
        for (name, record) in &previous.snapshots {
            if !state
                .snapshots
                .get(name)
                .is_some_and(snapshot_record_retains_data)
            {
                remove_snapshot_record_catalog_entry(
                    runtime.dataset_catalog_mut()?,
                    record,
                    "root",
                )?;
            }
        }
    } else {
        runtime
            .dataset_catalog_mut()?
            .create(
                "root",
                ID,
                crate::DatasetType::Filesystem,
                signed.generation,
                Vec::new(),
                crate::DatasetFlags::NONE,
                crate::SyncGuarantee::default(),
            )
            .map_err(tidefs_pool_runtime::PoolRuntimeError::from)?;
    }
    let mut snapshots = Vec::new();
    for record in state
        .snapshots
        .values()
        .filter(|r| snapshot_record_retains_data(r))
    {
        let root = snapshot_record_typed_root_for_dataset(record, ID)?;
        runtime.load_root_reference(root.source_reference)?;
        reconcile_snapshot_record_catalog_entry(
            runtime.dataset_catalog_mut()?,
            record,
            "root",
            ID,
        )?;
        snapshots.push((
            snapshot_record_dataset_id(record),
            root.snapshot_generation,
            root.encode(),
        ));
    }
    let live_bytes = encode_root_commit(&signed);
    let mut updates = vec![DatasetRootUpdate {
        dataset_id: ID,
        kind: DatasetRootKind::Filesystem,
        semantic_generation: signed.generation,
        bytes: &live_bytes,
        unwritten_bytes: reserved,
    }];
    updates.extend(
        snapshots
            .iter()
            .map(|(id, generation, bytes)| DatasetRootUpdate {
                dataset_id: *id,
                kind: DatasetRootKind::Snapshot,
                semantic_generation: *generation,
                bytes,
                unwritten_bytes: 0,
            }),
    );
    crate::crash_hooks::check_crash_hook(
        tidefs_local_object_store::CrashInjectionPoint::CommitGroupBeforeCommit,
    );
    runtime.publish_metadata_with_roots(&updates)?;
    crate::crash_hooks::check_crash_hook(
        tidefs_local_object_store::CrashInjectionPoint::CommitGroupAfterCommit,
    );
    let (_, reopened) =
        crate::recovery::load_canonical_committed_state_for_dataset(runtime, ID, auth)?;
    if reopened != signed {
        return Err(FileSystemError::CorruptState {
            reason: "Pool did not select the received filesystem root",
        });
    }
    Ok((signed.summary(), state.snapshots.len()))
}

pub(crate) fn rewrite_snapshot_roots_for_import(
    state: &mut FileSystemState,
    imported_summaries: &BTreeMap<RootIdentity, CommittedRootSummary>,
    require_all: bool,
) -> Result<()> {
    for snapshot in state.snapshots.values_mut() {
        if !crate::snapshot::snapshot_record_retains_data(snapshot) {
            continue;
        }
        let identity = RootIdentity::from_summary(&snapshot.root);
        if let Some(imported) = imported_summaries.get(&identity) {
            snapshot.root = imported.clone();
        } else if require_all {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "current snapshot root was not imported before the current root",
            });
        }
    }
    Ok(())
}

#[derive(Default)]
struct ReceivedContentGraph {
    keys: BTreeSet<ObjectKey>,
}

fn validate_received_canonical_dedup_payload(
    canonical_key: ObjectKey,
    payload: &[u8],
) -> Result<()> {
    let chunk = decode_content_chunk(payload)?;
    let fingerprint = compute_content_fingerprint(&chunk.bytes);
    if content_dedup_object_key(&fingerprint) != canonical_key {
        return Err(FileSystemError::Decode {
            object: "local filesystem send/receive root",
            reason: "canonical dedup payload does not match its content-addressed key",
        });
    }
    Ok(())
}

fn changed_record_content_graph(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    inode: &InodeRecord,
    layout: &ContentLayout,
) -> Result<ReceivedContentGraph> {
    let mut graph = ReceivedContentGraph::default();
    graph.keys.insert(content_object_key_for_version(
        inode.inode_id,
        inode.data_version,
    ));
    let ContentLayout::Chunked(manifest) = layout else {
        return Ok(graph);
    };

    for chunk_ref in &manifest.chunks {
        if chunk_ref.is_hole() {
            continue;
        }
        let chunk_key = content_chunk_object_key_for_version(
            inode.inode_id,
            chunk_ref.data_version,
            chunk_ref.chunk_index,
        );
        let payload = changed_record_payload(records, chunk_key)?;
        graph.keys.insert(chunk_key);
        if is_dedup_redirect(payload) {
            let canonical_key = decode_dedup_redirect(payload)?;
            let canonical_record = records.get(&canonical_key).ok_or(FileSystemError::Decode {
                object: "local filesystem send/receive root",
                reason: "dedup redirect references a missing canonical changed-record object",
            })?;
            validate_received_canonical_dedup_payload(canonical_key, &canonical_record.payload)?;
            graph.keys.insert(canonical_key);
        }
    }
    Ok(graph)
}

fn pool_content_graph(
    pool: &Pool,
    inode: &InodeRecord,
    layout: &ContentLayout,
) -> Result<ReceivedContentGraph> {
    let authority = MountedContentReadAuthority::new(pool);
    let mut graph = ReceivedContentGraph::default();
    graph.keys.insert(content_object_key_for_version(
        inode.inode_id,
        inode.data_version,
    ));
    let ContentLayout::Chunked(manifest) = layout else {
        return Ok(graph);
    };

    for chunk_ref in &manifest.chunks {
        if chunk_ref.is_hole() {
            continue;
        }
        let chunk_key = content_chunk_object_key_for_version(
            inode.inode_id,
            chunk_ref.data_version,
            chunk_ref.chunk_index,
        );
        let (payload, _receipt) = authority.read_current_object(chunk_key)?.ok_or(
            FileSystemError::ReceiptAuthorityUnavailable {
                object_key: chunk_key,
                expected_generation: chunk_ref.placement_receipt_generation,
            },
        )?;
        let _validated_chunk = authority.read_chunk(inode.inode_id, chunk_ref)?;
        graph.keys.insert(chunk_key);
        if is_dedup_redirect(&payload) {
            let canonical_key = decode_dedup_redirect(&payload)?;
            graph.keys.insert(canonical_key);
        }
    }
    Ok(graph)
}

fn logical_receive_probe_is_incomplete(error: &FileSystemError) -> bool {
    match error {
        FileSystemError::Store(store_error) => {
            is_strict_read_authority_error(store_error)
                || crate::is_skippable_store_error(store_error)
        }
        FileSystemError::Decode { .. }
        | FileSystemError::CorruptState { .. }
        | FileSystemError::ReceiptAuthorityUnavailable { .. }
        | FileSystemError::ReceiptAuthorityMissing { .. }
        | FileSystemError::ReceiptAuthorityStale { .. }
        | FileSystemError::ReceiptAuthoritySynthetic { .. }
        | FileSystemError::ReceiptAuthorityMalformedPolicy { .. }
        | FileSystemError::ReceiptAuthorityUnderWidth { .. }
        | FileSystemError::ReceiptAuthorityOverWidth { .. } => true,
        _ => false,
    }
}

fn logically_completed_received_content_keys(
    pool: &Pool,
    prepared: &PreparedChangedRecordExport,
    completed: &BTreeSet<ObjectKey>,
) -> Result<BTreeSet<(RootIdentity, ObjectKey)>> {
    let mut logically_completed = BTreeSet::new();
    for root in &prepared.roots {
        let root_identity = RootIdentity::from_summary(&root.source_root);
        for inode in root.state.inodes.values() {
            if !inode.is_file_like() || inode.size == 0 {
                continue;
            }
            let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
            if !records_and_checkpoint_contain(&root.records, completed, content_key) {
                continue;
            }

            let sender_layout =
                read_content_layout_from_changed_records(&root.records, inode.inode_id, inode)?;
            if let ContentLayout::Chunked(map) = sender_layout {
                if map.chunks.iter().filter(|r| !r.is_hole()).any(|row| {
                    let key = content_chunk_object_key_for_version(
                        inode.inode_id,
                        row.data_version,
                        row.chunk_index,
                    );
                    !records_and_checkpoint_contain(&root.records, completed, key)
                }) {
                    continue;
                }
            }
            // Every prepared child must be byte-identical on this Pool before
            // skipping a manifest with destination-local receipt fields.
            let expected = match rebound_content_manifest(pool, &root.records, inode) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(error) if logical_receive_probe_is_incomplete(&error) => continue,
                Err(error) => return Err(error),
            };
            match MountedContentReadAuthority::new(pool).read_current_object(content_key) {
                Ok(Some((stored, _))) if stored == expected => {
                    logically_completed.insert((root_identity, content_key));
                }
                Ok(_) => {}
                Err(error) if logical_receive_probe_is_incomplete(&error) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(logically_completed)
}

fn records_and_checkpoint_contain(
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    completed: &BTreeSet<ObjectKey>,
    key: ObjectKey,
) -> bool {
    records.contains_key(&key) && completed.contains(&key)
}

fn received_content_candidate_keys(
    prepared: &PreparedChangedRecordExport,
) -> Result<BTreeSet<ObjectKey>> {
    let mut candidates = BTreeSet::new();
    let mut stream_payload_by_key = BTreeMap::new();
    for root in &prepared.roots {
        let mut allowed_stream_keys = BTreeSet::new();
        for inode in root.state.inodes.values() {
            if !inode.is_file_like() {
                continue;
            }
            let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
            if !root.records.contains_key(&content_key) {
                continue;
            }

            let sender_layout =
                read_content_layout_from_changed_records(&root.records, inode.inode_id, inode)?;
            let sender_graph = changed_record_content_graph(&root.records, inode, &sender_layout)?;
            allowed_stream_keys.extend(sender_graph.keys.iter().copied());
            candidates.extend(sender_graph.keys);
        }

        for record in root.records.values().filter(|record| {
            matches!(
                record.role,
                ChangedRecordObjectRole::VersionedContent
                    | ChangedRecordObjectRole::VersionedContentChunk
            )
        }) {
            if stream_payload_by_key
                .insert(record.object_key, record.payload.as_slice())
                .is_some_and(|existing| existing != record.payload.as_slice())
            {
                return Err(FileSystemError::Decode {
                    object: "local filesystem send/receive stream",
                    reason: "deterministic content key has conflicting payloads across roots",
                });
            }
            if !allowed_stream_keys.contains(&record.object_key) {
                // Incremental export can retain a canonical dedup object even
                // when its unchanged per-inode redirect was omitted. Accept
                // only a genuinely content-addressed canonical payload.
                validate_received_canonical_dedup_payload(record.object_key, &record.payload)?;
            }
            candidates.insert(record.object_key);
        }
    }
    Ok(candidates)
}

/// The stream carries canonical bytes, not a transfer of the source's reference
/// counts. Materialize new redirect keys before staging. Only a redirect already
/// selected by this Pool can be reused without acquiring a new durable owner.
fn prepare_destination_frames(
    pool: &Pool,
    protected: &BTreeSet<ObjectKey>,
    prepared: &mut PreparedChangedRecordExport,
) -> Result<()> {
    for root in &mut prepared.roots {
        let manifest = decode_transaction_manifest(changed_record_payload(
            &root.records,
            transaction_manifest_object_key(root.source_root.transaction_id),
        )?)?;
        let mut members = BTreeSet::new();
        for entry in manifest
            .entries
            .iter()
            .filter(|e| e.role == TransactionManifestObjectRole::VersionedContentChunk)
        {
            members.insert(entry.object_key);
        }
        for inode in root
            .state
            .inodes
            .values()
            .filter(|inode| inode.is_file_like())
        {
            let key = content_object_key_for_version(inode.inode_id, inode.data_version);
            let Some(sender) = root.records.get(&key) else {
                continue;
            };
            let sparse = sender.payload.starts_with(&CONTENT_MANIFEST_SPARSE_MAGIC);
            let ContentLayout::Chunked(mut map) = decode_content_layout(&sender.payload)? else {
                continue;
            };
            let mut changed = false;
            for row in map.chunks.iter_mut().filter(|r| !r.is_hole()) {
                let key = content_chunk_object_key_for_version(
                    inode.inode_id,
                    row.data_version,
                    row.chunk_index,
                );
                let sender = changed_record_payload(&root.records, key)?;
                if !is_dedup_redirect(sender) {
                    continue;
                }
                let canonical = decode_dedup_redirect(sender)?;
                if protected.contains(&key)
                    && receive_completed_content_record_is_valid(pool, &root.records[&key])?
                {
                    // The selected target already owns this exact redirect. Its
                    // canonical frame can differ in encoding, not content.
                    let body = MountedContentReadAuthority::new(pool)
                        .read_current_object(canonical)?
                        .ok_or(FileSystemError::CorruptState {
                            reason: "protected dedup redirect has no canonical target",
                        })?
                        .0;
                    validate_received_canonical_dedup_payload(canonical, &body)?;
                    continue;
                }
                let chunk =
                    read_content_chunk_from_changed_records(&root.records, inode.inode_id, row)?;
                let mut owner = inode.clone();
                owner.data_version = row.data_version;
                let bytes = encode_content_chunk(
                    &owner,
                    row.chunk_index,
                    &chunk.bytes,
                    &ContentCompressionPolicy::default(),
                )?;
                row.checksum = checksum64(&bytes);
                root.records.insert(
                    key,
                    ChangedObjectRecord {
                        role: ChangedRecordObjectRole::VersionedContentChunk,
                        object_key: key,
                        checksum: row.checksum,
                        payload: bytes,
                    },
                );
                changed = true;
            }
            if changed {
                let bytes = if sparse {
                    encode_content_manifest_sparse(&map)
                } else {
                    encode_content_manifest(&map)
                };
                root.records.insert(
                    key,
                    ChangedObjectRecord {
                        role: ChangedRecordObjectRole::VersionedContent,
                        object_key: key,
                        checksum: checksum64(&bytes),
                        payload: bytes,
                    },
                );
            }
        }
        // Auxiliary canonical frames are transport inputs, never new local owners.
        root.records.retain(|key, record| {
            record.role != ChangedRecordObjectRole::VersionedContentChunk || members.contains(key)
        });
    }
    Ok(())
}

fn protected_received_target_keys(
    runtime: &mut PoolRuntime,
    auth: RootAuthenticationKey,
) -> Result<BTreeSet<ObjectKey>> {
    let id = tidefs_pool_runtime::ROOT_DATASET_ID;
    if runtime.dataset_root(id).is_none() {
        return Ok(BTreeSet::new());
    }
    let bytes = runtime.load_dataset_root(id, tidefs_pool_runtime::DatasetRootKind::Filesystem)?;
    let selected = decode_root_commit(&bytes)?.summary();
    protected_committed_content_keys(runtime.pool_mut(), &[selected], auth)
}

fn protected_committed_content_keys(
    pool: &mut Pool,
    audit_roots: &[CommittedRootSummary],
    root_authentication_key: RootAuthenticationKey,
) -> Result<BTreeSet<ObjectKey>> {
    let mut protected = BTreeSet::new();
    let mut pending = audit_roots.to_vec();
    let mut visited = BTreeSet::new();

    while let Some(summary) = pending.pop() {
        let identity = RootIdentity::from_summary(&summary);
        if !visited.insert(identity) {
            continue;
        }
        let root = root_commit_from_summary(&summary);
        let state = crate::recovery::load_state_from_transaction_pool(
            pool,
            &root,
            root_authentication_key,
        )?;
        for inode in state.inodes.values() {
            if !inode.is_file_like() {
                continue;
            }
            let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
            // Absence is part of the committed authority for an empty file.
            // Protect the deterministic key even when the committed root has
            // no object there, otherwise receive could stage nonempty bytes at
            // that key and invalidate the formerly mountable root.
            protected.insert(content_key);
            let authority = MountedContentReadAuthority::new(pool);
            let current = authority.read_current_object(content_key)?;
            if current.is_none() && inode.size == 0 {
                continue;
            }
            if current.is_none() {
                return Err(FileSystemError::ReceiptAuthorityUnavailable {
                    object_key: content_key,
                    expected_generation: 0,
                });
            }
            let layout = authority.read_layout(inode.inode_id, inode)?;
            let graph = pool_content_graph(pool, inode, &layout)?;
            protected.extend(graph.keys);
        }
        for snapshot in state.snapshots.values() {
            if crate::snapshot::snapshot_record_retains_data(snapshot) {
                pending.push(snapshot.root.clone());
            }
        }
    }
    Ok(protected)
}

fn receive_completed_content_record_is_valid(
    pool: &Pool,
    record: &ChangedObjectRecord,
) -> Result<bool> {
    match pool.get_with_current_receipt(
        tidefs_local_object_store::DeviceIoClass::Data,
        record.object_key,
    ) {
        Ok(Some((payload, _receipt))) => {
            Ok(payload == record.payload && checksum64(&payload) == record.checksum)
        }
        Ok(None) => Ok(false),
        Err(error) if is_strict_read_authority_error(&error) => Ok(false),
        Err(error) => Err(FileSystemError::Store(error)),
    }
}

/// Stage one validated stream payload without overwriting an existing
/// deterministic content key with different bytes.
fn stage_received_content_record(
    pool: &mut Pool,
    record: &ChangedObjectRecord,
    proven_uncommitted_keys: &BTreeSet<ObjectKey>,
) -> Result<bool> {
    if receive_completed_content_record_is_valid(pool, record)? {
        return Ok(false);
    }
    if !proven_uncommitted_keys.contains(&record.object_key) {
        return Err(FileSystemError::CorruptState {
            reason: "received content conflicts with protected committed authority",
        });
    }

    // INTEGRITY: replaceable_keys is the exact candidate-key difference from
    // every recursively retained committed content graph. Stream preparation
    // has already authenticated this record's exact key, checksum, and bytes;
    // Pool additionally refuses to replace a different receipt-backed value.
    let _receipt =
        pool.ensure_prepublication_data_object_with_receipt(record.object_key, &record.payload)?;
    if receive_completed_content_record_is_valid(pool, record)? {
        Ok(true)
    } else {
        Err(FileSystemError::CorruptState {
            reason: "received content staging did not preserve exact receipt authority",
        })
    }
}

/// No file offsets or frame identities change domains on receive. Rebind the
/// manifest's non-hole receipt fields to the *same* bytes on this Pool.
fn rebound_content_manifest(
    pool: &Pool,
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    inode: &InodeRecord,
) -> Result<Option<Vec<u8>>> {
    let key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let sender = changed_record_payload(records, key)?;
    let layout = decode_content_layout(sender)?;
    validate_content_layout(inode.inode_id, inode, &layout)?;
    let ContentLayout::Chunked(mut map) = layout else {
        return Ok(None);
    };
    let authority = MountedContentReadAuthority::new(pool);
    for row in map.chunks.iter_mut().filter(|r| !r.is_hole()) {
        let key =
            content_chunk_object_key_for_version(inode.inode_id, row.data_version, row.chunk_index);
        let expected = changed_record_payload(records, key)?;
        let (stored, receipt) =
            authority
                .read_current_object(key)?
                .ok_or(FileSystemError::CorruptState {
                    reason: "received file mapping references an unstaged frame",
                })?;
        if receipt.generation == 0 || stored != expected || checksum64(&stored) != row.checksum {
            return Err(FileSystemError::CorruptState {
                reason: "received frame does not match the authenticated sender mapping",
            });
        }
        if is_dedup_redirect(&stored) {
            let canonical = decode_dedup_redirect(&stored)?;
            let (body, _) =
                authority
                    .read_current_object(canonical)?
                    .ok_or(FileSystemError::CorruptState {
                        reason: "received file mapping references an unstaged canonical frame",
                    })?;
            validate_received_canonical_dedup_payload(canonical, &body)?;
        }
        row.placement_receipt_generation = receipt.generation;
    }
    Ok(Some(
        if sender.starts_with(&CONTENT_MANIFEST_SPARSE_MAGIC) {
            encode_content_manifest_sparse(&map)
        } else {
            encode_content_manifest(&map)
        },
    ))
}

fn normalize_received_content_receipts(
    pool: &mut Pool,
    state: &FileSystemState,
    records: &BTreeMap<ObjectKey, ChangedObjectRecord>,
    normalized_content: &mut BTreeSet<ObjectKey>,
    replaceable_keys: &BTreeSet<ObjectKey>,
    merge_plan: Option<&crate::receive_merge_planner::ReceiveMergePlan>,
) -> Result<()> {
    for inode in state.inodes.values() {
        if !inode.is_file_like() || inode.size == 0 {
            continue;
        }
        let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
        if !records.contains_key(&content_key) {
            // Incremental streams omit unchanged content. Its existing target
            // Pool authority is validated before import and must not be
            // rewritten as if it were received payload.
            continue;
        }
        // A deterministic content identity shared by several imported roots
        // must be normalized exactly once. Rewriting it for a later root
        // would rotate receipt generations and invalidate the manifest
        // checksum already committed for the earlier snapshot root.
        if !normalized_content.insert(content_key) {
            continue;
        }
        if !should_import_object(merge_plan, &content_key) {
            // KeepLocal preserves the target's complete, strictly receipted
            // content graph. It must not be bypassed by the target-generation
            // normalization pass that follows ordinary record staging.
            let authority = MountedContentReadAuthority::new(pool);
            let layout = authority.read_layout(inode.inode_id, inode)?;
            pool_content_graph(pool, inode, &layout)?;
            continue;
        }
        let Some(expected) = rebound_content_manifest(pool, records, inode)? else {
            continue;
        };
        let authority = MountedContentReadAuthority::new(pool);
        let (current, _) =
            authority
                .read_current_object(content_key)?
                .ok_or(FileSystemError::CorruptState {
                    reason: "received normalization lost staged content authority",
                })?;
        if current == expected {
            continue;
        }
        // Never rotate a retained root's receipt or replace unrelated bytes.
        if !replaceable_keys.contains(&content_key)
            || current != changed_record_payload(records, content_key)?
        {
            return Err(FileSystemError::CorruptState {
                reason: "received normalization would replace committed or unrelated content",
            });
        }
        pool.put_with_receipt(
            tidefs_local_object_store::DeviceIoClass::Data,
            content_key,
            &expected,
        )?;
    }
    Ok(())
}

fn receive_parent(root: &Path) -> &Path {
    root.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn lock_receive_parent(parent: &Path) -> Result<fs::File> {
    use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};
    use rustix::io::Errno;

    // Lock an existing directory inode, not staging (which can be renamed or
    // removed). Sibling destinations share the same nonblocking guard.
    let directory = open(parent, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
        .map_err(|err| fs_io_error("open receive parent", parent, err.into()))?;
    flock(&directory, FlockOperation::NonBlockingLockExclusive).map_err(|err| match err {
        Errno::WOULDBLOCK => FileSystemError::Unsupported {
            operation: "receive",
            reason: "another receive holds the destination parent",
        },
        _ => fs_io_error("lock receive parent", parent, err.into()),
    })?;
    Ok(directory.into())
}

pub(crate) fn receive_staging_root(root: &Path) -> Result<PathBuf> {
    let parent = receive_parent(root);
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("tidefs-receive");
    Ok(parent.join(format!(".{name}.receive-staging")))
}

fn require_absent_receive_target(target: &Path) -> Result<()> {
    match target.symlink_metadata() {
        Ok(_) => Err(FileSystemError::Unsupported {
            operation: "send/receive import",
            reason: "receive target root must not already exist",
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(fs_io_error("inspect receive target", target, error)),
    }
}

const RECEIVE_STAGING_MARKER: &str = ".tidefs-receive-staging-v1";
const RECEIVE_STAGING_MAGIC: &[u8] = b"TideFS full receive staging v1\n";

fn create_receive_staging(path: &Path) -> Result<()> {
    use std::io::Write as _;

    fs::create_dir(path)
        .map_err(|error| fs_io_error("create receive staging", path, error))?;
    let marker = path.join(RECEIVE_STAGING_MARKER);
    fs::OpenOptions::new().write(true).create_new(true).open(&marker)
        .and_then(|mut file| {
            file.write_all(RECEIVE_STAGING_MAGIC)?;
            file.sync_all()
        })
        .and_then(|()| fs::File::open(path)?.sync_all())
        .map_err(|error| fs_io_error("mark receive staging", &marker, error))
}

fn require_owned_receive_staging(path: &Path) -> Result<()> {
    use rustix::fs::{open, Mode, OFlags};
    use std::io::Read as _;

    let marker = path.join(RECEIVE_STAGING_MARKER);
    let unowned = || FileSystemError::Unsupported {
        operation: "send/receive import",
        reason: "receive staging directory has no valid ownership marker; inspect it before retrying",
    };
    let file = match open(&marker, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK, Mode::empty()) {
        Ok(fd) => fs::File::from(fd),
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => return Err(unowned()),
        Err(error) => return Err(fs_io_error("open receive staging marker", &marker, error.into())),
    };
    let metadata = file.metadata().map_err(|error| fs_io_error("inspect receive staging marker", &marker, error))?;
    if !metadata.is_file() || metadata.len() != RECEIVE_STAGING_MAGIC.len() as u64 {
        return Err(unowned());
    }
    let mut contents = [0; RECEIVE_STAGING_MAGIC.len()];
    file.take(contents.len() as u64).read_exact(&mut contents)
        .map_err(|error| fs_io_error("read receive staging marker", &marker, error))?;
    if contents != RECEIVE_STAGING_MAGIC {
        return Err(unowned());
    }
    Ok(())
}

fn publish_receive_directory(parent: &fs::File, staging: &Path, target: &Path) -> Result<()> {
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    {
        use rustix::fs::{renameat_with, RenameFlags};
        let invalid = |path: &Path| FileSystemError::InvalidPath {
            path: path.display().to_string(),
            reason: "receive publication requires a directory name",
        };
        let source = staging.file_name().ok_or_else(|| invalid(staging))?;
        let dest = target.file_name().ok_or_else(|| invalid(target))?;
        // The atomic rename, not the preflight, decides whether the name is free.
        renameat_with(parent, source, parent, dest, RenameFlags::NOREPLACE).map_err(|error| {
            if error == rustix::io::Errno::EXIST {
                FileSystemError::Unsupported {
                    operation: "send/receive import",
                    reason: "receive target root appeared before publication",
                }
            } else {
                fs_io_error("publish receive without replacement", target, error.into())
            }
        })?;
        parent.sync_all().map_err(|source| FileSystemError::ReceiveParentSyncFailed {
            target: target.to_path_buf(),
            source,
        })
    }
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    {
        let _ = (parent, staging, target);
        Err(FileSystemError::Unsupported {
            operation: "send/receive import",
            reason: "atomic no-replace directory publication is unavailable",
        })
    }
}

/// Classify a receive error as retryable (staging checkpoint preserved)
/// or non-retryable (staging checkpoint discarded).
///
/// Retryable errors include transient storage failures that can plausibly
/// succeed on retry. Non-retryable errors include export identity mismatches,
/// stream decode failures, deterministic store/configuration failures, and
/// target pool corruption that permanently invalidates the receive checkpoint.
///
/// Per `docs/RECEIVE_STREAM_MERGE_POLICY.md` §2.2.
fn is_receive_error_retryable(err: &FileSystemError) -> bool {
    match err {
        FileSystemError::Store(store_err) => is_receive_store_error_retryable(store_err),
        // I/O errors during the publish step are retryable.
        FileSystemError::PublishOutcomeUncertain { .. } => true,
        // Decode errors mean the stream is malformed — not retryable.
        FileSystemError::Decode { .. } => false,
        // Unsupported operations mean the stream is structurally wrong.
        FileSystemError::Unsupported { .. } => false,
        // Target pool corruption invalidates the base root.
        FileSystemError::CorruptState { .. } => false,
        // All other errors default to non-retryable (fail closed).
        _ => false,
    }
}

fn is_receive_store_error_retryable(err: &StoreError) -> bool {
    matches!(
        err,
        StoreError::Io { .. } | StoreError::NoSpace | StoreError::PressureRefused { .. }
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn receive_incremental_changed_records(
    root: &Path,
    options: StoreOptions,
    export: &ChangedRecordExport,
    root_authentication_key: RootAuthenticationKey,
    target_pool_uuid: Id128,
    target_dataset_uuid: Id128,
    authorization: Option<&CrossPoolReceiveAuthorization>,
    merge_plan: Option<&crate::receive_merge_planner::ReceiveMergePlan>,
) -> Result<ChangedRecordImportReport> {
    // No staging directory and no checkpoint — this function persists
    // directly to the target object store.  Errors propagate without
    // cleanup because partial object puts are unreferenced until a root
    // slot is published.  See `is_receive_error_retryable` for error
    // classification shared with the empty-target staging path.
    if !export.incremental {
        return Err(FileSystemError::Unsupported {
            operation: "incremental receive",
            reason: "stream is not an incremental export",
        });
    }
    let from_root = export.from_root.as_ref().ok_or(FileSystemError::Decode {
        object: "local filesystem send/receive stream",
        reason: "incremental stream is missing from_root",
    })?;
    if !root.exists() {
        return Err(FileSystemError::Unsupported {
            operation: "incremental receive",
            reason: "target filesystem must already exist (containing the base snapshot)",
        });
    }

    let mut prepared = validate_changed_record_export(export, true)?;

    // Validate sender authority before staging any object payloads.
    // VFSSEND1 streams are always AbsentLocalOnly and pass through.
    validate_sender_authority_for_receive(
        export.sender_authority(),
        target_pool_uuid,
        target_dataset_uuid,
        authorization,
    )?;

    let _guard = lock_receive_parent(receive_parent(root))?;
    if !root.exists() {
        return Err(FileSystemError::Unsupported {
            operation: "incremental receive",
            reason: "target filesystem must already exist (containing the base snapshot)",
        });
    }
    // Keep the Pool owner that authorized the receive until its publication.
    // Quiesce mounted mutation and Drop before replacing that owner's state.
    let mut existing =
        LocalFileSystem::open_with_root_authentication_key(root, options, root_authentication_key)?;
    existing.close_mounted()?;
    let placement_verified_stable = incremental_receive_placement_verified_stable(
        existing.placement_epoch,
        export.placement_epoch,
    )?;
    if merge_plan.is_none() {
        let audit = existing.recovery_audit_pool_authority()?;
        let lineage = crate::receive_merge_planner::ReceiveMergeStreamLineageManifest::from_changed_record_export(export);
        if let Err(no_ancestor) =
            crate::receive_merge_planner::locate_common_ancestor(&lineage, &audit)
        {
            if has_unpinned_receive_source(&existing, from_root)? {
                return Err(FileSystemError::IncrementalReceiveBaseRootConflict {
                    from_root: IncrementalReceiveBaseRootIdentity::from_summary(from_root),
                    found_in_recovery_audit: true,
                    protected_by_data_retaining_snapshot_or_clone: false,
                    operator_action_guidance:
                        INCREMENTAL_RECEIVE_BASE_ROOT_CONFLICT_OPERATOR_ACTIONS,
                });
            }
            return Err(no_ancestor.into());
        }
        let authorized_base = verify_incremental_base_root_authority(&existing, &audit, from_root)?;
        validate_local_incremental_receive_contract(&existing, &audit, &authorized_base, export)?;
        let base_state = crate::recovery::load_state_from_transaction_pool(
            existing.store.pool(),
            &root_commit_from_summary(&authorized_base),
            root_authentication_key,
        )?;
        complete_incremental_file_chunks(existing.store.pool(), &base_state, &mut prepared)?;
        validate_incremental_content_objects(existing.store.pool(), &prepared, None)?;
    }
    let runtime = &mut existing.store;
    let candidate_keys = received_content_candidate_keys(&prepared)?;
    let protected_keys = protected_received_target_keys(runtime, root_authentication_key)?;
    prepare_destination_frames(runtime.pool(), &protected_keys, &mut prepared)?;
    let pool = runtime.pool_mut();
    let replaceable_keys: BTreeSet<ObjectKey> = candidate_keys
        .difference(&protected_keys)
        .copied()
        .collect();
    let normalized = logically_completed_received_content_keys(pool, &prepared, &candidate_keys)?;
    for root_rec in &prepared.roots {
        let identity = RootIdentity::from_summary(&root_rec.source_root);
        for record in root_rec.records.values() {
            if !matches!(
                record.role,
                ChangedRecordObjectRole::VersionedContent
                    | ChangedRecordObjectRole::VersionedContentChunk
            ) {
                continue;
            }
            // When a merge plan is present, consult it for per-object import
            // decisions. Existing same-key content must match byte-for-byte;
            // receive never raw-overwrites committed deterministic keys.
            if !should_import_object(merge_plan, &record.object_key)
                || normalized.contains(&(identity, record.object_key))
            {
                continue;
            }
            let _newly_persisted = stage_received_content_record(pool, record, &replaceable_keys)?;
        }
    }
    if merge_plan.is_none() {
        validate_incremental_content_objects(pool, &prepared, Some(&normalized))?;
    }

    // Normalize every received content graph before any transaction object or
    // root slot can name it, then make that content durable on every Pool
    // device.
    let mut roots = prepared.roots;
    roots.sort_by_key(|r| r.source_root.transaction_id);
    let mut normalized_content = BTreeSet::new();
    for root_rec in &roots {
        normalize_received_content_receipts(
            pool,
            &root_rec.state,
            &root_rec.records,
            &mut normalized_content,
            &replaceable_keys,
            merge_plan,
        )?;
    }
    pool.sync_all()?;

    let imported_roots = roots.len() as u64;
    let (selected, snapshot_catalog_entries) = publish_received_roots(
        runtime,
        roots,
        prepared.current_identity,
        root_authentication_key,
    )?;

    Ok(ChangedRecordImportReport {
        spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
        target_root: root.to_path_buf(),
        imported_roots,
        imported_records: prepared.total_records,
        imported_payload_bytes: prepared.payload_bytes,
        selected_generation: selected.generation,
        selected_transaction_id: selected.transaction_id,
        snapshot_catalog_entries,
        stream_version: prepared.stream_version,
        staging_validated_before_publish: true,
        destination_root_reauthentication: true,
        production_fsck_required: false,
        placement_epoch: export.placement_epoch,
        placement_verified_stable,
    })
}

/// Verify that the placement epoch in an import report matches the
/// local placement epoch.  Returns `true` when the stream was exported
/// under the same placement version that the receiver currently holds.
///
/// Callers should check this after every receive to detect placement
/// changes that occurred between export and import.
#[must_use]
pub fn verify_placement_stable(
    local_epoch: Option<u64>,
    report: &ChangedRecordImportReport,
) -> bool {
    matches!(
        (local_epoch, report.placement_epoch),
        (Some(local_epoch), Some(stream_epoch)) if local_epoch == stream_epoch
    )
}

// ── Receive checkpoint: durable resume for interrupted streams ──────────────

/// Persistent checkpoint written to the staging store during receive so that
/// a crashed or interrupted stream can resume from the last persisted object
/// without duplicating or dropping records.
///
/// The checkpoint records the export identity (a digest of spec, stream
/// version, and root identities) plus the set of [`ObjectKey`]s already
/// persisted. On resume the receiver loads the checkpoint, verifies the export
/// matches, and skips keys already present.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReceiveCheckpoint {
    /// Digest that uniquely identifies the export being received.
    pub export_identity: IntegrityDigest64,
    /// Total number of changed-object records expected across all roots.
    pub total_records: u64,
    /// Object keys already successfully persisted.
    pub completed_keys: BTreeSet<ObjectKey>,
}

/// Compute a stable export-identity digest from the key fields of a
/// [`ChangedRecordExport`].  Two exports with the same spec, stream version,
/// current-root identity, and root-identity set produce the same digest.
pub(crate) fn compute_export_identity(export: &ChangedRecordExport) -> IntegrityDigest64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(export.spec.as_bytes());
    hasher.update(&export.stream_version.to_le_bytes());
    hasher.update(&export.transform_contract.as_u16().to_le_bytes());
    // Hash the sorted root identities so order does not matter.
    let mut root_ids: Vec<RootIdentity> = export
        .roots
        .iter()
        .map(|r| RootIdentity::from_summary(&r.source_root))
        .collect();
    root_ids.sort_by_key(|r| r.transaction_id);
    for id in &root_ids {
        hasher.update(&id.transaction_id.to_le_bytes());
        hasher.update(&id.generation.to_le_bytes());
        hasher.update(&id.superblock_checksum.to_le_bytes());
    }
    checksum64(hasher.finalize().as_bytes())
}

/// Encode a [`ReceiveCheckpoint`] to bytes for persistent storage.
///
/// Wire format:
/// ```text
/// magic         [u8; 8]  = "VFSRCPT1"
/// version       u16 LE
/// export_id     u64 LE
/// total_records u64 LE
/// key_count     u32 LE
/// keys          [u8; 32] × key_count
/// ```
pub(crate) fn encode_receive_checkpoint(checkpoint: &ReceiveCheckpoint) -> Vec<u8> {
    let key_count = u32::try_from(checkpoint.completed_keys.len())
        .expect("receive checkpoint key count overflow");
    let mut buf = Vec::with_capacity(8 + 2 + 8 + 8 + 4 + (checkpoint.completed_keys.len() * 32));
    buf.extend_from_slice(&RECEIVE_CHECKPOINT_MAGIC_BYTES);
    buf.extend_from_slice(&RECEIVE_CHECKPOINT_VERSION.to_le_bytes());
    buf.extend_from_slice(&checkpoint.export_identity.0.to_le_bytes());
    buf.extend_from_slice(&checkpoint.total_records.to_le_bytes());
    buf.extend_from_slice(&key_count.to_le_bytes());
    for key in &checkpoint.completed_keys {
        buf.extend_from_slice(key.as_bytes());
    }
    buf
}

/// Error decoding a receive checkpoint.
#[derive(Debug)]
pub(crate) enum ReceiveCheckpointDecodeError {
    Truncated,
    BadMagic { got: [u8; 8] },
    BadVersion { got: u16 },
    KeyCountOverflow,
}

impl std::fmt::Display for ReceiveCheckpointDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated => write!(f, "receive checkpoint truncated"),
            Self::BadMagic { got } => {
                write!(f, "receive checkpoint bad magic: {got:02X?}")
            }
            Self::BadVersion { got } => {
                write!(f, "receive checkpoint unsupported version: {got}")
            }
            Self::KeyCountOverflow => {
                write!(f, "receive checkpoint key count overflow")
            }
        }
    }
}

/// Decode a [`ReceiveCheckpoint`] from bytes.
pub(crate) fn decode_receive_checkpoint(
    data: &[u8],
) -> std::result::Result<ReceiveCheckpoint, ReceiveCheckpointDecodeError> {
    let min_len = 8 + 2 + 8 + 8 + 4; // magic + version + export_id + total + key_count
    if data.len() < min_len {
        return Err(ReceiveCheckpointDecodeError::Truncated);
    }
    let magic: [u8; 8] = data[0..8].try_into().unwrap();
    if magic != RECEIVE_CHECKPOINT_MAGIC_BYTES {
        return Err(ReceiveCheckpointDecodeError::BadMagic { got: magic });
    }
    let version = u16::from_le_bytes(data[8..10].try_into().unwrap());
    if version != RECEIVE_CHECKPOINT_VERSION {
        return Err(ReceiveCheckpointDecodeError::BadVersion { got: version });
    }
    let export_id = u64::from_le_bytes(data[10..18].try_into().unwrap());
    let total_records = u64::from_le_bytes(data[18..26].try_into().unwrap());
    let key_count = u32::from_le_bytes(data[26..30].try_into().unwrap()) as usize;

    let keys_end = 30_usize
        .checked_add(
            key_count
                .checked_mul(32)
                .ok_or(ReceiveCheckpointDecodeError::KeyCountOverflow)?,
        )
        .ok_or(ReceiveCheckpointDecodeError::KeyCountOverflow)?;
    if data.len() < keys_end {
        return Err(ReceiveCheckpointDecodeError::Truncated);
    }

    let mut completed_keys = BTreeSet::new();
    for i in 0..key_count {
        let start = 30 + i * 32;
        let key_bytes: [u8; 32] = data[start..start + 32].try_into().unwrap();
        completed_keys.insert(ObjectKey::from_bytes32(key_bytes));
    }

    Ok(ReceiveCheckpoint {
        export_identity: IntegrityDigest64(export_id),
        total_records,
        completed_keys,
    })
}

/// Public wrapper for fuzz testing: feed arbitrary bytes to the receive
/// checkpoint decoder. Must never panic; the fuzz crate calls this directly.
#[doc(hidden)]
pub fn fuzz_decode_receive_checkpoint(data: &[u8]) {
    let _ = decode_receive_checkpoint(data);
}

/// Persist a receive checkpoint to the staging store under the well-known
/// named key.
pub(crate) fn write_receive_checkpoint(
    store: &mut LocalObjectStore,
    checkpoint: &ReceiveCheckpoint,
) -> Result<()> {
    let encoded = encode_receive_checkpoint(checkpoint);
    store
        .put_named(RECEIVE_CHECKPOINT_NAMED_KEY, &encoded)
        .map_err(FileSystemError::Store)?;
    Ok(())
}

/// Load a receive checkpoint from the staging store, returning `None` when
/// no checkpoint has been written yet.
pub(crate) fn load_receive_checkpoint(
    store: &mut LocalObjectStore,
) -> Result<Option<ReceiveCheckpoint>> {
    match store.get_named(RECEIVE_CHECKPOINT_NAMED_KEY) {
        Ok(Some(data)) => {
            let checkpoint =
                decode_receive_checkpoint(&data).map_err(|_| FileSystemError::Decode {
                    object: "receive checkpoint",
                    reason: "checkpoint decode failed",
                })?;
            Ok(Some(checkpoint))
        }
        Ok(None) => Ok(None),
        Err(e) => Err(FileSystemError::Store(e)),
    }
}

/// Try to load a receive checkpoint from a staging directory for resume.
///
/// Opens the staging store, reads the checkpoint, and verifies the export
/// identity matches. Returns `Ok(Some(cp))` when a valid matching checkpoint
/// exists, `Ok(None)` when no checkpoint or a mismatched checkpoint is found.
fn try_load_checkpoint_for_resume(
    staging_root: &Path,
    options: &StoreOptions,
    expected_export_id: IntegrityDigest64,
    expected_total_records: u64,
) -> Result<Option<ReceiveCheckpoint>> {
    let mut pool = LocalFileSystem::default_development_pool(staging_root, options, None, None)?;
    let store = pool.raw_primary_store_mut();
    match load_receive_checkpoint(store)? {
        Some(cp)
            if cp.export_identity == expected_export_id
                && cp.total_records == expected_total_records =>
        {
            Ok(Some(cp))
        }
        _ => Ok(None),
    }
}

/// Remove the receive checkpoint from the staging store after a successful
/// receive.
pub(crate) fn remove_receive_checkpoint(store: &mut LocalObjectStore) -> Result<()> {
    store
        .delete_named(RECEIVE_CHECKPOINT_NAMED_KEY)
        .map_err(FileSystemError::Store)?;
    Ok(())
}

/// Modified version of [`receive_changed_records_into_staging`] that supports
/// resume via a set of already-persisted [`ObjectKey`]s.  Keys present in
/// `skip_keys` are not re-written, avoiding duplicate writes after a crash.
///
/// Returns the set of keys that were actually persisted during this call
/// (new keys not already in `skip_keys`).
fn receive_changed_records_into_staging_with_skip(
    parent: &fs::File,
    target_root: &Path,
    staging_root: &Path,
    options: StoreOptions,
    mut prepared: PreparedChangedRecordExport,
    root_authentication_key: RootAuthenticationKey,
    skip_keys: &BTreeSet<ObjectKey>,
) -> Result<(ChangedRecordImportReport, BTreeSet<ObjectKey>)> {
    let mut runtime = PoolRuntime::open(LocalFileSystem::default_development_pool(
        staging_root,
        &options,
        None,
        None,
    )?)?;
    let pool = runtime.pool_mut();
    let export_identity = compute_export_identity_from_prepared(&prepared);

    // Load any existing checkpoint and merge with caller-provided skip set.
    let mut completed = skip_keys.clone();
    let mut newly_persisted = BTreeSet::new();
    {
        let store = pool.raw_primary_store_mut();
        if let Some(existing_cp) = load_receive_checkpoint(store)? {
            if existing_cp.export_identity == export_identity
                && existing_cp.total_records == prepared.total_records
            {
                completed.extend(existing_cp.completed_keys);
            }
        }
    }

    let candidate_keys = received_content_candidate_keys(&prepared)?;
    let protected_keys = protected_received_target_keys(&mut runtime, root_authentication_key)?;
    prepare_destination_frames(runtime.pool(), &protected_keys, &mut prepared)?;
    let pool = runtime.pool_mut();
    let replaceable_keys: BTreeSet<ObjectKey> = candidate_keys
        .difference(&protected_keys)
        .copied()
        .collect();
    let logically_completed =
        logically_completed_received_content_keys(pool, &prepared, &completed)?;

    // A staging key may be repaired only when no valid committed root in the
    // staging pool (including recursively retained snapshot/clone roots)
    // protects it. Checkpoint skips are root-scoped because normalization can
    // legitimately change sender-local receipt fields.
    for root in &prepared.roots {
        let root_identity = RootIdentity::from_summary(&root.source_root);
        for record in root.records.values() {
            if !matches!(
                record.role,
                ChangedRecordObjectRole::VersionedContent
                    | ChangedRecordObjectRole::VersionedContentChunk
            ) {
                continue;
            }
            if completed.contains(&record.object_key) {
                if logically_completed.contains(&(root_identity, record.object_key))
                    || receive_completed_content_record_is_valid(pool, record)?
                {
                    continue;
                }
            }
            if stage_received_content_record(pool, record, &replaceable_keys)? {
                newly_persisted.insert(record.object_key);
            }
            completed.insert(record.object_key);
        }
    }

    // Persist checkpoint after all content objects are receipted.
    {
        let store = pool.raw_primary_store_mut();
        let checkpoint = ReceiveCheckpoint {
            export_identity,
            total_records: prepared.total_records,
            completed_keys: completed.clone(),
        };
        write_receive_checkpoint(store, &checkpoint)?;
    }

    // Normalize every received content graph before any transaction object or
    // root slot can name it, then make that content durable on every Pool
    // device.
    let mut roots = prepared.roots;
    roots.sort_by_key(|r| r.source_root.transaction_id);
    let mut normalized_content = BTreeSet::new();
    for root in &roots {
        normalize_received_content_receipts(
            pool,
            &root.state,
            &root.records,
            &mut normalized_content,
            &replaceable_keys,
            None,
        )?;
    }
    pool.sync_all()?;

    let imported_roots = roots.len() as u64;
    let (selected, snapshot_catalog_entries) = publish_received_roots(
        &mut runtime,
        roots,
        prepared.current_identity,
        root_authentication_key,
    )?;
    remove_receive_checkpoint(runtime.pool_mut().raw_primary_store_mut())?;
    drop(runtime);

    // A published filesystem directory must not authorize later staging cleanup.
    fs::remove_file(staging_root.join(RECEIVE_STAGING_MARKER))
        .and_then(|()| fs::File::open(staging_root)?.sync_all())
        .map_err(|error| fs_io_error("retire receive staging marker", staging_root, error))?;
    publish_receive_directory(parent, staging_root, target_root)?;

    Ok((
        ChangedRecordImportReport {
            spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
            target_root: target_root.to_path_buf(),
            imported_roots,
            imported_records: prepared.total_records,
            imported_payload_bytes: prepared.payload_bytes,
            selected_generation: selected.generation,
            selected_transaction_id: selected.transaction_id,
            snapshot_catalog_entries,
            stream_version: prepared.stream_version,
            staging_validated_before_publish: true,
            destination_root_reauthentication: true,
            production_fsck_required: false,
            placement_epoch: prepared.placement_epoch,
            placement_verified_stable: false,
        },
        newly_persisted,
    ))
}

/// Compute export identity from a prepared export (avoids re-deriving from
/// the export struct when it's already been validated).
fn compute_export_identity_from_prepared(
    prepared: &PreparedChangedRecordExport,
) -> IntegrityDigest64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(SEND_RECEIVE_CHANGED_RECORD_SPEC.as_bytes());
    hasher.update(&prepared.stream_version.to_le_bytes());
    hasher.update(&prepared.transform_contract.as_u16().to_le_bytes());
    let mut root_ids: Vec<RootIdentity> = prepared
        .roots
        .iter()
        .map(|r| RootIdentity::from_summary(&r.source_root))
        .collect();
    root_ids.sort_by_key(|r| r.transaction_id);
    for id in &root_ids {
        hasher.update(&id.transaction_id.to_le_bytes());
        hasher.update(&id.generation.to_le_bytes());
        hasher.update(&id.superblock_checksum.to_le_bytes());
    }
    checksum64(hasher.finalize().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[cfg(target_os = "linux")]
    #[test]
    fn receive_publication_refuses_a_late_empty_directory() {
        use std::os::unix::fs::MetadataExt as _;

        let directory = tempfile::tempdir().unwrap();
        let parent = lock_receive_parent(directory.path()).unwrap();
        let target = directory.path().join("received");
        let staging = receive_staging_root(&target).unwrap();
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("witness"), b"staged data").unwrap();
        require_absent_receive_target(&target).unwrap();

        // A separate local operation need not respect the receive lock.
        fs::create_dir(&target).unwrap();
        let incumbent = target.metadata().unwrap().ino();
        let error = publish_receive_directory(&parent, &staging, &target).unwrap_err();
        assert!(error.to_string().contains("receive target root appeared before publication"));
        assert_eq!(target.metadata().unwrap().ino(), incumbent);
        assert_eq!(target.read_dir().unwrap().count(), 0);
        assert_eq!(fs::read(staging.join("witness")).unwrap(), b"staged data");

        fs::remove_dir(&target).unwrap();
        publish_receive_directory(&parent, &staging, &target).unwrap();
        assert!(!staging.exists());
        assert_eq!(fs::read(target.join("witness")).unwrap(), b"staged data");
    }

    fn receive_test_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "tidefs-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos()
        ))
    }

    #[test]
    fn committed_empty_file_protects_absent_content_key_from_receive_staging() {
        let root = receive_test_root("receive-protected-empty-content-key");
        let options = StoreOptions::test_fast();
        let root_key = RootAuthenticationKey::from_bytes32([0xA7; ROOT_AUTHENTICATION_KEY_LEN]);
        let (summary, content_key) = {
            let mut fs = LocalFileSystem::open_with_root_authentication_key(
                &root,
                options.clone(),
                root_key,
            )
            .expect("open target filesystem");
            let inode = fs.create_file("/empty", 0o644).expect("create empty file");
            fs.commit().expect("commit empty file");
            let content_key = {
                let committed = fs
                    .state
                    .inodes
                    .get(&inode.inode_id)
                    .expect("committed empty inode");
                content_object_key_for_version(committed.inode_id, committed.data_version)
            };
            let summary = fs
                .selected_current_root_summary()
                .expect("select committed root");
            (summary, content_key)
        };

        let mut pool = LocalFileSystem::default_development_pool(&root, &options, None, None)
            .expect("open target pool");
        assert_eq!(
            pool.get_with_current_receipt(
                tidefs_local_object_store::DeviceIoClass::Data,
                content_key,
            )
            .expect("probe empty content key"),
            None,
            "a committed empty inode has negative content-key authority"
        );
        let protected = protected_committed_content_keys(&mut pool, &[summary], root_key)
            .expect("collect protected committed keys");
        assert!(
            protected.contains(&content_key),
            "receive must reserve an absent deterministic key named by a committed empty inode"
        );

        drop(pool);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn incremental_receive_reconstructs_a_changed_file_with_retained_chunks() {
        let source_root = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let target_root = target_dir.path().join("received");
        let options = StoreOptions::test_fast();
        let source_key = RootAuthenticationKey::from_bytes32([0xC1; ROOT_AUTHENTICATION_KEY_LEN]);
        let target_key = RootAuthenticationKey::from_bytes32([0xC2; ROOT_AUTHENTICATION_KEY_LEN]);
        let mut source = LocalFileSystem::open_with_root_authentication_key(
            source_root.path(),
            options.clone(),
            source_key,
        )
        .unwrap();
        source.create_file("/f", 0o600).unwrap();
        let grain = content_chunk_size() as usize;
        let mut expected = vec![0x31; 3 * grain];
        expected[grain..2 * grain].fill(0x55);
        source.write_file("/f", 0, &expected).unwrap();
        source.sync_all().unwrap();
        let base = source.create_snapshot("base").unwrap().source_root;
        let full = source.export_changed_records().unwrap();
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            options.clone(),
            &full,
            target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .unwrap();
        let read = || {
            LocalFileSystem::open_with_root_authentication_key(
                &target_root,
                options.clone(),
                target_key,
            )
            .unwrap()
            .read_file("/f")
            .unwrap()
        };
        let selected = || {
            LocalFileSystem::open_with_root_authentication_key(
                &target_root,
                options.clone(),
                target_key,
            )
            .unwrap()
            .selected_current_root_summary()
            .unwrap()
        };
        let old_root = selected();
        let old = read();
        assert_eq!(old, expected);
        let pos = 2 * grain;
        expected[pos..pos + 4096].fill(0x9b);
        source
            .write_file("/f", pos as u64, &expected[pos..pos + 4096])
            .unwrap();
        source.sync_all().unwrap();
        let delta = source.export_incremental_changed_records(&base).unwrap();
        let current = delta
            .roots
            .iter()
            .find(|r| r.source_root.transaction_id == delta.current_root.transaction_id)
            .unwrap();
        let carried = current
            .records
            .iter()
            .filter(|r| r.role == ChangedRecordObjectRole::VersionedContentChunk)
            .count();
        assert_eq!(
            carried, 1,
            "two unchanged chunks should come from the retained base"
        );
        // A missing changed child cannot borrow the previous contents at the
        // same offset. Keep wire totals consistent to exercise chunk authority.
        let mut incomplete = delta.clone();
        let root = incomplete
            .roots
            .iter_mut()
            .find(|r| r.source_root.transaction_id == delta.current_root.transaction_id)
            .unwrap();
        let index = root
            .records
            .iter()
            .position(|r| r.role == ChangedRecordObjectRole::VersionedContentChunk)
            .unwrap();
        let missing = root.records.remove(index);
        incomplete.total_records -= 1;
        incomplete.payload_bytes -= missing.payload.len() as u64;
        // A prepublication copy of those exact bytes may already exist from an
        // earlier interrupted receive. A current Pool receipt is not a base pin.
        {
            let mut pool =
                LocalFileSystem::default_development_pool(&target_root, &options, None, None).unwrap();
            pool.ensure_prepublication_data_object_with_receipt(missing.object_key, &missing.payload)
                .unwrap();
            pool.sync_all().unwrap();
        }
        let error = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
            &target_root,
            options.clone(),
            &incomplete,
            target_key,
            [0; 16],
            [0; 16],
            None,
            None,
        )
        .expect_err("exact unselected bytes cannot replace a missing changed stream record");
        assert!(
            matches!(
                error,
                FileSystemError::CorruptState {
                    reason: "omitted chunk does not match the retained incremental base"
                }
            ),
            "{error}"
        );
        assert_eq!(selected(), old_root);
        assert_eq!(read(), old);
        {
            let _guard = lock_receive_parent(target_dir.path()).unwrap();
            let busy = LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
                &target_root, options.clone(), &delta, target_key, [0; 16], [0; 16], None, None,
            ).expect_err("a second receiver cannot change the selected base");
            assert!(matches!(busy, FileSystemError::Unsupported {
                operation: "receive", reason: "another receive holds the destination parent",
            }), "{busy}");
            assert_eq!(selected(), old_root);
            assert_eq!(read(), old);
        }
        LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
            &target_root,
            options.clone(),
            &delta,
            target_key,
            [0; 16],
            [0; 16],
            None,
            None,
        )
        .unwrap();
        assert_eq!(read(), expected);
    }

    #[test]
    fn full_receive_retains_absent_ranges_and_granted_bytes() {
        let source_root = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("received");
        let options = StoreOptions::test_fast();
        let source_key = RootAuthenticationKey::from_bytes32([0x61; ROOT_AUTHENTICATION_KEY_LEN]);
        let target_key = RootAuthenticationKey::from_bytes32([0x62; ROOT_AUTHENTICATION_KEY_LEN]);
        let mut source = LocalFileSystem::open_with_root_authentication_key(
            source_root.path(),
            options.clone(),
            source_key,
        )
        .unwrap();
        let inode = source.create_file("/f", 0o600).unwrap().inode_id;
        let grain = content_chunk_size() as usize;
        let mut expected = vec![0; grain * 6];
        source
            .fallocate_file("/f", 0, expected.len() as u64)
            .unwrap();
        for (index, fill) in [(1, 0x31), (4, 0x45)] {
            let start = index * grain;
            expected[start..start + grain].fill(fill);
            source
                .write_file("/f", start as u64, &expected[start..start + grain])
                .unwrap();
        }
        source.sync_all().unwrap();
        assert_eq!(source.read_file("/f").unwrap(), expected);
        let verify = |fs: &LocalFileSystem, indices: &[u64], remaining: usize| {
            let record = fs.state.inodes.get(&inode).unwrap();
            let layout = MountedContentReadAuthority::new(fs.store.pool())
                .read_layout(inode, record)
                .unwrap();
            let ContentLayout::Chunked(map) = layout else {
                panic!("expected a chunk map")
            };
            // The grant may use smaller records than the surrounding files.
            // Verify every occupied byte and every hole, not a row numbering
            // scheme that only holds for the default write grain.
            let mut occupied = vec![false; 6 * grain];
            for row in map.chunks.iter().filter(|row| !row.is_hole()) {
                let start = row.chunk_index as usize * map.chunk_size as usize;
                occupied[start..start + row.len as usize].fill(true);
            }
            for (i, range) in occupied.chunks_exact(grain).enumerate() {
                let present = indices.contains(&(i as u64));
                assert!(range.iter().all(|&b| b == present), "sparse range {i}");
            }
            assert_eq!(
                fs.store
                    .filesystem_reserved_bytes(tidefs_pool_runtime::ROOT_DATASET_ID),
                (grain * remaining) as u64
            );
        };
        verify(&source, &[1, 4], 4);
        let base = source.create_snapshot("base").unwrap().source_root;
        let wire = source.export_vfssend2([1; 16], [2; 16]).unwrap();
        let full = crate::vfssend2_bridge::receive_vfssend2_to_changed_records(&wire).unwrap();
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &destination,
            options.clone(),
            &full,
            target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .expect("receive file with unpublished holes and charged unwritten ranges");
        let reopened = LocalFileSystem::open_with_root_authentication_key(
            &destination,
            options.clone(),
            target_key,
        )
        .unwrap();
        assert_eq!(reopened.read_file("/f").unwrap(), expected);
        verify(&reopened, &[1, 4], 4);
        drop(reopened);
        let predecessor = expected.clone();
        expected[3 * grain..4 * grain].fill(0x9b);
        source
            .write_file("/f", (3 * grain) as u64, &expected[3 * grain..4 * grain])
            .unwrap();
        source.sync_all().unwrap();
        let wire = source
            .export_incremental_vfssend2([1; 16], [2; 16], &base)
            .unwrap();
        let delta = crate::vfssend2_bridge::receive_vfssend2_to_changed_records(&wire).unwrap();
        LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
            &destination,
            options.clone(),
            &delta,
            target_key,
            [0; 16],
            [0; 16],
            None,
            None,
        )
        .expect("consume one more record of the same grant");
        let mut reopened =
            LocalFileSystem::open_with_root_authentication_key(&destination, options, target_key)
                .unwrap();
        assert_eq!(reopened.read_file("/f").unwrap(), expected);
        verify(&reopened, &[1, 3, 4], 3);
        assert_eq!(
            reopened
                .extract_snapshot_file_from_open_pool("base", "/f")
                .unwrap(),
            predecessor
        );
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn received_dedup_frames_have_durable_owners_or_are_materialized() {
        let source_root = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("received");
        let options = StoreOptions::test_fast();
        let sk = RootAuthenticationKey::from_bytes32([0x61; ROOT_AUTHENTICATION_KEY_LEN]);
        let tk = RootAuthenticationKey::from_bytes32([0x62; ROOT_AUTHENTICATION_KEY_LEN]);
        let mut source =
            LocalFileSystem::open_with_root_authentication_key(source_root.path(), options.clone(), sk)
                .unwrap();
        source.set_dedup_enabled(true).unwrap();
        let bytes = vec![0x63; content_chunk_size() as usize];
        let fp = compute_content_fingerprint(&bytes);
        let mut inodes = Vec::new();
        for path in ["/first", "/second"] {
            inodes.push(source.create_file(path, 0o600).unwrap().inode_id);
            source.write_file(path, 0, &bytes).unwrap();
            source.sync_all().unwrap();
        }
        let check_lifetime = |fs: &LocalFileSystem| {
            let pool = fs.store.pool();
            let a = MountedContentReadAuthority::new(pool);
            let mut redirects = 0;
            for id in &inodes {
                let record = fs.state.inodes.get(id).unwrap();
                let ContentLayout::Chunked(map) = a.read_layout(*id, record).unwrap() else {
                    panic!("expected stored chunk")
                };
                assert_eq!(map.chunks.len(), 1);
                let frame = a.read_stored_chunk(*id, &map.chunks[0]).unwrap();
                if is_dedup_redirect(&frame) {
                    assert_eq!(
                        decode_dedup_redirect(&frame).unwrap(),
                        content_dedup_object_key(&fp)
                    );
                    redirects += 1;
                }
            }
            assert_eq!(
                crate::dedup_refcount::DedupRefCount::read(pool.raw_primary_store(), &fp).unwrap(),
                redirects,
                "each retained redirect must have a durable owner"
            );
            redirects
        };
        assert_eq!(check_lifetime(&source), 2);
        let base = source.create_snapshot("base").unwrap().source_root;
        let wire = source.export_vfssend2([1; 16], [2; 16]).unwrap();
        let full = crate::vfssend2_bridge::receive_vfssend2_to_changed_records(&wire).unwrap();
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &destination,
            options.clone(),
            &full,
            tk,
            [0; 16],
            [0; 16],
            None,
        )
        .unwrap();
        let reopened =
            LocalFileSystem::open_with_root_authentication_key(&destination, options.clone(), tk)
                .unwrap();
        assert_eq!(reopened.read_file("/first").unwrap(), bytes);
        assert_eq!(reopened.read_file("/second").unwrap(), bytes);
        assert_eq!(check_lifetime(&reopened), 0);
        assert!(
            MountedContentReadAuthority::new(reopened.store.pool())
                .read_current_object(content_dedup_object_key(&fp))
                .unwrap()
                .is_none(),
            "do not stage an ownerless canonical object"
        );
        drop(reopened);
        source
            .write_file("/first", bytes.len() as u64, &bytes)
            .unwrap();
        source.sync_all().unwrap();
        let wire = source
            .export_incremental_vfssend2([1; 16], [2; 16], &base)
            .unwrap();
        let delta = crate::vfssend2_bridge::receive_vfssend2_to_changed_records(&wire).unwrap();
        LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
            &destination,
            options.clone(),
            &delta,
            tk,
            [0; 16],
            [0; 16],
            None,
            None,
        )
        .expect("increment with an omitted sender redirect and independently materialized base");
        let mut reopened =
            LocalFileSystem::open_with_root_authentication_key(&destination, options, tk).unwrap();
        assert_eq!(reopened.read_file("/first").unwrap(), bytes.repeat(2));
        assert_eq!(reopened.read_file("/second").unwrap(), bytes);
        assert_eq!(
            reopened
                .extract_snapshot_file_from_open_pool("base", "/first")
                .unwrap(),
            bytes
        );
        assert!(
            MountedContentReadAuthority::new(reopened.store.pool())
                .read_current_object(content_dedup_object_key(&fp))
                .unwrap()
                .is_none()
        );
    }

    // Build a stream fixture without enabling grouped-map writes in any
    // mounted carrier. The send/receive APIs still consume real Pool media.
    fn group_transferred_extent_maps(
        export: &mut ChangedRecordExport,
        key: RootAuthenticationKey,
    ) -> (ObjectKey, Vec<u8>) {
        use crate::transaction_extent_map::{encode_group, object_key};
        let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
        let current = RootIdentity::from_summary(&export.current_root);
        let mut current_page = None;
        for stream_root in &mut export.roots {
            let identity = RootIdentity::from_summary(&stream_root.source_root);
            let mut root = root_commit_from_summary(&stream_root.source_root);
            let manifest_key = keyspace.transaction_manifest(root.transaction_id);
            let superblock = changed_record_payload_for_fixture(
                stream_root, keyspace.transaction_superblock(root.transaction_id),
            );
            let mut manifest = decode_transaction_manifest(&changed_record_payload_for_fixture(
                stream_root, manifest_key,
            )).unwrap();
            let extent_role = TransactionManifestObjectRole::TransactionExtentMap;
            let old_keys: Vec<_> = manifest.entries.iter().filter(|e| e.role == extent_role)
                .map(|e| e.object_key).collect();
            let records: Vec<_> = old_keys.iter()
                .map(|&key| changed_record_payload_for_fixture(stream_root, key)).collect();
            assert_eq!(records.len(), 2);
            let bytes = encode_group(&[&records[0], &records[1]]).unwrap();
            let page_key = object_key(keyspace, &bytes);
            let start = manifest.entries.iter().position(|row| row.role == extent_role).unwrap();
            manifest.entries.retain(|row| row.role != extent_role);
            manifest.entries.insert(start, TransactionManifestEntry {
                role: extent_role, object_key: page_key, checksum: checksum64(&bytes),
            });
            let transcript = encode_transaction_manifest(&manifest);
            root.manifest_checksum = checksum64(&transcript);
            root.manifest_entry_count = manifest.entries.len() as u64;
            root.root_authentication = Some(root_authentication_record_for_bytes(
                &superblock, Some(&transcript),
            ));
            stream_root.source_root = sign_root_commit(&root, key).unwrap().summary();
            if identity == current {
                export.current_root = stream_root.source_root.clone();
                current_page = Some((page_key, bytes.clone()));
            }
            if export.from_root.as_ref().is_some_and(|base| RootIdentity::from_summary(base) == identity) {
                export.from_root = Some(stream_root.source_root.clone());
            }
            stream_root.records.retain(|record| !old_keys.contains(&record.object_key));
            let marker = stream_root.records.iter_mut().find(|r| r.object_key == manifest_key).unwrap();
            marker.payload = transcript;
            marker.checksum = root.manifest_checksum;
            stream_root.records.push(ChangedObjectRecord {
                role: ChangedRecordObjectRole::TransactionExtentMap,
                object_key: page_key, checksum: checksum64(&bytes), payload: bytes,
            });
        }
        export.total_records = export.roots.iter().map(|root| root.records.len() as u64).sum();
        export.payload_bytes = export.roots.iter().flat_map(|root| &root.records)
            .map(|record| record.payload.len() as u64).sum();
        current_page.unwrap()
    }

    fn changed_record_payload_for_fixture(root: &ChangedRecordRoot, key: ObjectKey) -> Vec<u8> {
        root.records.iter().find(|record| record.object_key == key).unwrap().payload.clone()
    }

    #[test]
    fn full_and_incremental_receive_keep_exact_grouped_extent_pages() {
        let source_root = tempfile::tempdir().unwrap();
        let target_root = tempfile::tempdir().unwrap();
        let target = target_root.path().join("received");
        let options = StoreOptions::test_fast();
        let source_key = RootAuthenticationKey::from_bytes32([0xC1; ROOT_AUTHENTICATION_KEY_LEN]);
        let target_key = RootAuthenticationKey::from_bytes32([0xC2; ROOT_AUTHENTICATION_KEY_LEN]);
        let mut source = LocalFileSystem::open_with_root_authentication_key(
            source_root.path(), options.clone(), source_key,
        ).unwrap();
        source.create_file("/left", 0o600).unwrap();
        source.create_file("/right", 0o600).unwrap();
        source.write_file("/left", 0, &[1; 4096]).unwrap();
        source.write_file("/right", 0, &[2; 4096]).unwrap();
        source.sync_all().unwrap();
        let base = source.create_snapshot("base").unwrap().source_root;
        let mut full = source.export_changed_records().unwrap();
        let before = group_transferred_extent_maps(&mut full, source_key);
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target, options.clone(), &full, target_key, [0;16], [0;16], None,
        ).unwrap();
        let verify = |first, page: &(ObjectKey, Vec<u8>)| {
            let mut received = LocalFileSystem::open_with_root_authentication_key(
                &target, options.clone(), target_key,
            ).unwrap();
            assert_eq!(received.read_file("/left").unwrap(), &[first; 4096]);
            assert_eq!(received.read_file("/right").unwrap(), &[2; 4096]);
            let selected = received.export_changed_records().unwrap();
            let records = &selected.roots.iter().find(|root|
                RootIdentity::from_summary(&root.source_root) == RootIdentity::from_summary(&selected.current_root)
            ).unwrap().records;
            let maps: Vec<_> = records.iter().filter(|r| r.role == ChangedRecordObjectRole::TransactionExtentMap)
                .map(|r| (r.object_key, r.payload.as_slice())).collect();
            assert_eq!(maps, [(page.0, page.1.as_slice())]);
        };
        verify(1, &before);

        source.write_file("/left", 0, &[3; 4096]).unwrap();
        source.sync_all().unwrap();
        let mut delta = source.export_incremental_changed_records(&base).unwrap();
        let after = group_transferred_extent_maps(&mut delta, source_key);
        assert_ne!(before, after);
        let mut damaged = delta.clone();
        damaged.roots.iter_mut().flat_map(|root| &mut root.records)
            .find(|record| record.object_key == after.0).unwrap().payload.pop();
        assert!(LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
            &target, options.clone(), &damaged, target_key, [0;16], [0;16], None, None,
        ).is_err());
        verify(1, &before);
        LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
            &target, options.clone(), &delta, target_key, [0;16], [0;16], None, None,
        ).unwrap();
        verify(3, &after);
    }

    #[test]
    fn full_and_incremental_receive_preserve_paged_extent_maps_and_grants() {
        let source_root = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let target_root = target_dir.path().join("received");
        let options = StoreOptions::test_fast();
        let source_key = RootAuthenticationKey::from_bytes32([0xC1; ROOT_AUTHENTICATION_KEY_LEN]);
        let target_key = RootAuthenticationKey::from_bytes32([0xC2; ROOT_AUTHENTICATION_KEY_LEN]);
        let mut source = LocalFileSystem::open_with_root_authentication_key(
            source_root.path(), options.clone(), source_key,
        ).unwrap();
        source.create_file("/f", 0o600).unwrap();
        source.set_auto_commit(false).unwrap();
        let page = 4096usize;
        let mut expected = vec![0; 320 * page];
        source.fallocate_file("/f", 0, expected.len() as u64).unwrap();
        for i in (0..320).step_by(2) {
            let start = i * page;
            expected[start..start + page].fill((1 + i % 251) as u8);
            source.write_file("/f", start as u64, &expected[start..start + page]).unwrap();
        }
        source.sync_all().unwrap();
        let base = source.create_snapshot("base").unwrap().source_root;
        let full = source.export_changed_records().unwrap();
        let page_keys = |export: &ChangedRecordExport| -> BTreeSet<_> {
            export.roots.iter().find(|r| r.source_root.transaction_id == export.current_root.transaction_id)
                .unwrap().records.iter().filter(|r| r.payload.starts_with(b"VFSEMPAG"))
                .map(|r| r.object_key).collect()
        };
        let first = page_keys(&full);
        assert!(first.len() > 2, "must transfer an actual multi-page map");
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root, options.clone(), &full, target_key, [0;16], [0;16], None,
        ).unwrap();
        let verify = |expected: &[u8], unspent: usize| {
            let reopened = LocalFileSystem::open_with_root_authentication_key(
                &target_root, options.clone(), target_key,
            ).unwrap();
            assert_eq!(reopened.read_file("/f").unwrap(), expected);
            assert_eq!(reopened.store.filesystem_reserved_bytes(tidefs_pool_runtime::ROOT_DATASET_ID), unspent as u64);
        };
        verify(&expected, 160 * page);
        expected[319 * page..].fill(0x9b);
        source.write_file("/f", (319 * page) as u64, &expected[319 * page..]).unwrap();
        source.sync_all().unwrap();
        let delta = source.export_incremental_changed_records(&base).unwrap();
        let next = page_keys(&delta);
        assert!(first.intersection(&next).next().is_some(), "unchanged map pages must retain their keys");
        assert!(next.difference(&first).next().is_some(), "the edited page must change");
        LocalFileSystem::receive_incremental_changed_records_with_root_authentication_key(
            &target_root, options.clone(), &delta, target_key, [0;16], [0;16], None, None,
        ).unwrap();
        verify(&expected, 159 * page);
    }

    #[test]
    fn received_immutable_extent_maps_keep_the_incremental_base_identity() {
        let source_root = receive_test_root("receive-immutable-extent-source");
        let target_dir = tempfile::tempdir().unwrap();
        let target_root = target_dir.path().join("received");
        let options = StoreOptions::test_fast();
        let source_key = RootAuthenticationKey::from_bytes32([0xC1; ROOT_AUTHENTICATION_KEY_LEN]);
        let target_key = RootAuthenticationKey::from_bytes32([0xC2; ROOT_AUTHENTICATION_KEY_LEN]);
        let chunk = u64::from(content_chunk_size());
        let export = {
            let mut source = LocalFileSystem::open_with_root_authentication_key(
                &source_root,
                options.clone(),
                source_key,
            )
            .unwrap();
            source.create_file("/f", 0o600).unwrap();
            source.write_file("/f", 0, &[0xA7; 4096]).unwrap();
            source.fallocate_keep_size("/f", 2 * chunk, chunk).unwrap();
            source.sync_all().unwrap();
            source.create_dir("/other", 0o755).unwrap();
            source.sync_all().unwrap();
            source.export_changed_records().unwrap()
        };
        let source = &export.current_root;
        assert_eq!(
            source.root_authentication_policy_epoch,
            Some(ROOT_AUTHENTICATION_POLICY_EPOCH)
        );
        LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            options.clone(),
            &export,
            target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .unwrap();

        let mut received =
            LocalFileSystem::open_with_root_authentication_key(&target_root, options, target_key)
                .unwrap();
        let selected = received.selected_current_root_summary().unwrap();
        assert!(committed_root_incremental_base_identity_matches(
            &selected, source
        ));
        let root = root_commit_from_summary(&selected);
        assert!(validate_root_authentication_record(&root, source_key).is_err());
        assert_eq!(
            received
                .store
                .filesystem_reserved_bytes(tidefs_pool_runtime::ROOT_DATASET_ID),
            chunk
        );
        let state = &received.state;
        let maps = state.extent_maps.lock().unwrap();
        assert_eq!(maps.len(), 1);
        let (&inode, map) = maps.first_key_value().unwrap();
        assert!(state.last_extent_map_write_tx[&inode] < root.transaction_id);
        assert!(map.lookup_range(chunk, chunk).unwrap().is_empty());
        let reserved = map.lookup_range(2 * chunk, chunk).unwrap();
        assert_eq!(reserved.len(), 1);
        assert!(reserved[0].is_unwritten());
        drop(maps);
        drop(received);
        std::fs::remove_dir_all(&source_root).unwrap();
        std::fs::remove_dir_all(&target_root).unwrap();
    }

    #[test]
    fn receive_normalization_preserves_keep_local_content() {
        let source_root = receive_test_root("receive-normalize-keep-local-source");
        let target_dir = tempfile::tempdir().unwrap();
        let target_root = target_dir.path().join("received");
        let options = StoreOptions::test_fast();
        let source_key = RootAuthenticationKey::from_bytes32([0xB1; ROOT_AUTHENTICATION_KEY_LEN]);
        let target_key = RootAuthenticationKey::from_bytes32([0xB2; ROOT_AUTHENTICATION_KEY_LEN]);

        let export = {
            let mut source = LocalFileSystem::open_with_root_authentication_key(
                &source_root,
                options.clone(),
                source_key,
            )
            .expect("open source filesystem");
            source.create_file("/f", 0o644).expect("create source file");
            source
                .write_file("/f", 0, b"remote payload")
                .expect("write source payload");
            source.commit().expect("commit source payload");
            source.export_changed_records().expect("export source")
        };
        let target_content_key = {
            let mut target = LocalFileSystem::open_with_root_authentication_key(
                &target_root,
                options.clone(),
                target_key,
            )
            .expect("open target filesystem");
            let created = target.create_file("/f", 0o644).expect("create target file");
            target
                .write_file("/f", 0, b"local payload!")
                .expect("write target payload");
            target.commit().expect("commit target payload");
            let inode = target
                .state
                .inodes
                .get(&created.inode_id)
                .expect("target inode");
            content_object_key_for_version(inode.inode_id, inode.data_version)
        };

        let prepared = validate_changed_record_export(&export, false).expect("prepare export");
        let prepared_root = prepared
            .roots
            .iter()
            .find(|root| RootIdentity::from_summary(&root.source_root) == prepared.current_identity)
            .expect("prepared current root");
        let remote_inode = prepared_root
            .state
            .inodes
            .values()
            .find(|inode| inode.is_file_like())
            .expect("remote file inode");
        let content_key =
            content_object_key_for_version(remote_inode.inode_id, remote_inode.data_version);
        assert_eq!(
            content_key, target_content_key,
            "fixture must exercise one conflicting deterministic content key"
        );

        let mut pool =
            LocalFileSystem::default_development_pool(&target_root, &options, None, None)
                .expect("open target pool");
        let audit_roots = crate::recovery::audit_recovery_pool(&mut pool, target_key)
            .expect("audit target roots")
            .valid_committed_roots;
        let protected = protected_committed_content_keys(&mut pool, &audit_roots, target_key)
            .expect("collect target protection");
        let candidates = received_content_candidate_keys(&prepared).expect("collect candidates");
        let replaceable: BTreeSet<ObjectKey> = candidates.difference(&protected).copied().collect();
        let merge_plan = crate::receive_merge_planner::ReceiveMergePlan {
            policy: crate::receive_merge_planner::ReceiveMergePolicy::KeepLocal,
            common_ancestor_transaction_id: 1,
            common_ancestor_generation: 1,
            decisions: vec![crate::receive_merge_planner::ReceiveMergeDecision::KeepLocal],
            requires_operator: false,
            keep_local_keys: BTreeSet::from([content_key]),
        };
        let mut normalized = BTreeSet::new();
        normalize_received_content_receipts(
            &mut pool,
            &prepared_root.state,
            &prepared_root.records,
            &mut normalized,
            &replaceable,
            Some(&merge_plan),
        )
        .expect("KeepLocal normalization must preserve strict target authority");
        drop(pool);

        let target =
            LocalFileSystem::open_with_root_authentication_key(&target_root, options, target_key)
                .expect("reopen target");
        assert_eq!(
            target.read_file("/f").expect("read target payload"),
            b"local payload!",
            "normalization must not rewrite a KeepLocal content object from sender bytes"
        );
        drop(target);

        let _ = std::fs::remove_dir_all(&source_root);
        let _ = std::fs::remove_dir_all(&target_root);
    }

    /// Round-trip encode/decode of an empty ReceiveCheckpoint.
    #[test]
    fn checkpoint_encode_decode_empty_roundtrip() {
        let cp = ReceiveCheckpoint {
            export_identity: IntegrityDigest64(0xABCD_EF01_2345_6789),
            total_records: 42,
            completed_keys: BTreeSet::new(),
        };
        let encoded = encode_receive_checkpoint(&cp);
        let decoded = decode_receive_checkpoint(&encoded).unwrap();
        assert_eq!(decoded.export_identity, cp.export_identity);
        assert_eq!(decoded.total_records, cp.total_records);
        assert!(decoded.completed_keys.is_empty());
    }

    /// Round-trip encode/decode of a ReceiveCheckpoint with completed keys.
    #[test]
    fn checkpoint_encode_decode_with_keys_roundtrip() {
        let key1 = ObjectKey::from_bytes32([0x01; 32]);
        let key2 = ObjectKey::from_bytes32([0x42; 32]);
        let key3 = ObjectKey::from_bytes32([0xFF; 32]);
        let mut completed = BTreeSet::new();
        completed.insert(key1);
        completed.insert(key2);
        completed.insert(key3);

        let cp = ReceiveCheckpoint {
            export_identity: IntegrityDigest64(0xDEAD_BEEF_CAFE_BABE),
            total_records: 100,
            completed_keys: completed,
        };
        let encoded = encode_receive_checkpoint(&cp);
        let decoded = decode_receive_checkpoint(&encoded).unwrap();
        assert_eq!(decoded.export_identity, cp.export_identity);
        assert_eq!(decoded.total_records, cp.total_records);
        assert_eq!(decoded.completed_keys.len(), 3);
        assert!(decoded.completed_keys.contains(&key1));
        assert!(decoded.completed_keys.contains(&key2));
        assert!(decoded.completed_keys.contains(&key3));
    }

    /// Different export identities produce different checkpoints.
    #[test]
    fn checkpoint_export_identity_differs() {
        let cp_a = ReceiveCheckpoint {
            export_identity: IntegrityDigest64(1),
            total_records: 1,
            completed_keys: BTreeSet::new(),
        };
        let cp_b = ReceiveCheckpoint {
            export_identity: IntegrityDigest64(2),
            total_records: 1,
            completed_keys: BTreeSet::new(),
        };
        let enc_a = encode_receive_checkpoint(&cp_a);
        let enc_b = encode_receive_checkpoint(&cp_b);
        assert_ne!(enc_a, enc_b);

        let dec_a = decode_receive_checkpoint(&enc_a).unwrap();
        let dec_b = decode_receive_checkpoint(&enc_b).unwrap();
        assert_ne!(dec_a.export_identity, dec_b.export_identity);
    }

    /// Decoding truncated data returns an error.
    #[test]
    fn checkpoint_decode_truncated() {
        assert!(decode_receive_checkpoint(&[0u8; 10]).is_err());
        // Header (8+2+8+8+4=30 bytes) with key_count=1 but no key data
        let mut header = Vec::new();
        header.extend_from_slice(&RECEIVE_CHECKPOINT_MAGIC_BYTES);
        header.extend_from_slice(&RECEIVE_CHECKPOINT_VERSION.to_le_bytes());
        header.extend_from_slice(&0u64.to_le_bytes()); // export_id
        header.extend_from_slice(&1u64.to_le_bytes()); // total_records
        header.extend_from_slice(&1u32.to_le_bytes()); // key_count=1
                                                       // no key bytes
        assert!(decode_receive_checkpoint(&header).is_err());
    }

    /// Decoding with bad magic returns an error.
    #[test]
    fn checkpoint_decode_bad_magic() {
        let mut buf = vec![0u8; 30];
        buf[0] = 0xFF;
        assert!(decode_receive_checkpoint(&buf).is_err());
    }

    /// Decoding with unsupported version returns an error.
    #[test]
    fn checkpoint_decode_bad_version() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&RECEIVE_CHECKPOINT_MAGIC_BYTES);
        buf.extend_from_slice(&99u16.to_le_bytes()); // wrong version
        buf.extend_from_slice(&0u64.to_le_bytes()); // export_id
        buf.extend_from_slice(&0u64.to_le_bytes()); // total_records
        buf.extend_from_slice(&0u32.to_le_bytes()); // key_count=0
        assert!(decode_receive_checkpoint(&buf).is_err());
    }

    /// compute_export_identity produces stable output.
    #[test]
    fn export_identity_stable_for_same_export() {
        use crate::types::CommittedRootSummary;
        let summary = CommittedRootSummary {
            slot: 0,
            transaction_id: 1,
            generation: 1,
            next_inode_id: 2,
            inode_count: 1,
            superblock_checksum: IntegrityDigest64(0xABCD),
            has_transaction_manifest: true,
            manifest_checksum: IntegrityDigest64(0x1234),
            manifest_entry_count: 2,
            has_root_authentication: true,
            root_authentication_policy_epoch: Some(1),
            root_authentication_algorithm_suite_id: Some(1),
            superblock_digest: None,
            manifest_digest: None,
            intent_coverage: None,
            root_authentication_code: None,
        };
        let root = ChangedRecordRoot {
            source_root: summary.clone(),
            records: vec![],
        };
        let export = ChangedRecordExport {
            spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: SEND_RECEIVE_STREAM_VERSION,
            current_root: summary.clone(),
            roots: vec![root.clone()],
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root: None,
            incremental: false,
            placement_epoch: None,
            transform_contract: ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        };
        let id1 = compute_export_identity(&export);
        let id2 = compute_export_identity(&export);
        assert_eq!(id1, id2, "same export must produce same identity");

        let mut transform_required = export.clone();
        transform_required.transform_contract =
            ChangedRecordTransformContract::MountedDeviceTransformsRequireTypedMetadata;
        assert_ne!(
            compute_export_identity(&export),
            compute_export_identity(&transform_required),
            "receive checkpoint identity must include the transform contract"
        );
    }

    #[test]
    fn transform_disabled_changed_record_contract_uses_stored_frame_metadata() {
        let metadata = ChangedRecordTypedTransformMetadata::for_contract(
            ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        );

        assert_eq!(
            metadata,
            ChangedRecordTypedTransformMetadata {
                plaintext_identity:
                    ChangedRecordPlaintextIdentity::StoredFrameBytesAreMountedPlaintext,
                transform_frame_identity:
                    ChangedRecordTransformFrameIdentity::NotApplicableNoDeviceTransforms,
                checksum_layer: ChangedRecordChecksumLayer::StoredFrameBytes,
                stored_frame_contract:
                    ChangedRecordStoredFrameContract::StoredFrameNoDeviceTransforms,
                refusal_state: ChangedRecordTransformRefusalState::ReplayReady,
            }
        );
        validate_changed_record_transform_contract(
            ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        )
        .expect("stored-frame/no-device-transform streams remain importable");
    }

    #[test]
    fn transform_required_changed_record_contract_records_typed_refusal() {
        let metadata = ChangedRecordTypedTransformMetadata::for_contract(
            ChangedRecordTransformContract::MountedDeviceTransformsRequireTypedMetadata,
        );

        assert_eq!(
            metadata,
            ChangedRecordTypedTransformMetadata {
                plaintext_identity: ChangedRecordPlaintextIdentity::RequiresTypedMountedContentIdentity,
                transform_frame_identity:
                    ChangedRecordTransformFrameIdentity::MissingTypedCompressionEncryptionFrameIdentity,
                checksum_layer: ChangedRecordChecksumLayer::RequiresTypedMountedTransformChecksum,
                stored_frame_contract:
                    ChangedRecordStoredFrameContract::RawMediaBytesNotMountedContentAuthority,
                refusal_state: ChangedRecordTransformRefusalState::MissingTypedTransformMetadata,
            }
        );

        let err = validate_changed_record_transform_contract(
            ChangedRecordTransformContract::MountedDeviceTransformsRequireTypedMetadata,
        )
        .expect_err("transform-required streams must fail without typed metadata");
        assert!(matches!(
            err,
            FileSystemError::Unsupported {
                operation: "send/receive transform contract",
                reason: CHANGED_RECORD_MOUNTED_TRANSFORM_METADATA_REQUIRED_REASON,
            }
        ));
    }

    #[test]
    fn transform_required_changed_record_streams_fail_closed() {
        use crate::types::CommittedRootSummary;

        let summary = CommittedRootSummary {
            slot: 0,
            transaction_id: 1,
            generation: 1,
            next_inode_id: 2,
            inode_count: 1,
            superblock_checksum: IntegrityDigest64(0xABCD),
            has_transaction_manifest: true,
            manifest_checksum: IntegrityDigest64(0x1234),
            manifest_entry_count: 0,
            has_root_authentication: true,
            root_authentication_policy_epoch: Some(1),
            root_authentication_algorithm_suite_id: Some(1),
            superblock_digest: None,
            manifest_digest: None,
            intent_coverage: None,
            root_authentication_code: None,
        };
        let export = ChangedRecordExport {
            spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: SEND_RECEIVE_STREAM_VERSION,
            current_root: summary,
            roots: Vec::new(),
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root: None,
            incremental: false,
            placement_epoch: None,
            transform_contract:
                ChangedRecordTransformContract::MountedDeviceTransformsRequireTypedMetadata,
        };

        let encoded = export.encode();
        let decoded = ChangedRecordExport::decode(&encoded)
            .expect("typed transform refusal metadata must survive the stream codec");

        let err = validate_changed_record_export(&decoded, false)
            .expect_err("transform-required stream must fail before import");
        assert!(matches!(
            err,
            FileSystemError::Unsupported {
                operation: "send/receive transform contract",
                reason: CHANGED_RECORD_MOUNTED_TRANSFORM_METADATA_REQUIRED_REASON,
            }
        ));

        let mut incremental_without_base = decoded;
        incremental_without_base.roots = vec![ChangedRecordRoot {
            source_root: incremental_without_base.current_root.clone(),
            records: Vec::new(),
        }];
        incremental_without_base.incremental = true;

        let err = validate_changed_record_export(&incremental_without_base, true)
            .expect_err("transform-required stream must fail before incremental base checks");
        assert!(matches!(
            err,
            FileSystemError::Unsupported {
                operation: "send/receive transform contract",
                reason: CHANGED_RECORD_MOUNTED_TRANSFORM_METADATA_REQUIRED_REASON,
            }
        ));
    }

    /// compute_export_identity differs for different exports.
    #[test]
    fn export_identity_differs_for_different_export() {
        use crate::types::CommittedRootSummary;
        let summary1 = CommittedRootSummary {
            slot: 0,
            transaction_id: 1,
            generation: 1,
            next_inode_id: 2,
            inode_count: 1,
            superblock_checksum: IntegrityDigest64(0xAAAA),
            has_transaction_manifest: true,
            manifest_checksum: IntegrityDigest64(0x1111),
            manifest_entry_count: 1,
            has_root_authentication: true,
            root_authentication_policy_epoch: Some(1),
            root_authentication_algorithm_suite_id: Some(1),
            superblock_digest: None,
            manifest_digest: None,
            intent_coverage: None,
            root_authentication_code: None,
        };
        let summary2 = CommittedRootSummary {
            slot: 0,
            transaction_id: 2, // different tx
            generation: 1,
            next_inode_id: 2,
            inode_count: 1,
            superblock_checksum: IntegrityDigest64(0xBBBB),
            has_transaction_manifest: true,
            manifest_checksum: IntegrityDigest64(0x2222),
            manifest_entry_count: 1,
            has_root_authentication: true,
            root_authentication_policy_epoch: Some(1),
            root_authentication_algorithm_suite_id: Some(1),
            superblock_digest: None,
            manifest_digest: None,
            intent_coverage: None,
            root_authentication_code: None,
        };
        let root1 = ChangedRecordRoot {
            source_root: summary1.clone(),
            records: vec![],
        };
        let root2 = ChangedRecordRoot {
            source_root: summary2.clone(),
            records: vec![],
        };
        let export1 = ChangedRecordExport {
            spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: SEND_RECEIVE_STREAM_VERSION,
            current_root: summary1,
            roots: vec![root1],
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root: None,
            incremental: false,
            placement_epoch: None,
            transform_contract: ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        };
        let export2 = ChangedRecordExport {
            spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: SEND_RECEIVE_STREAM_VERSION,
            current_root: summary2,
            roots: vec![root2],
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root: None,
            incremental: false,
            placement_epoch: None,
            transform_contract: ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        };
        assert_ne!(
            compute_export_identity(&export1),
            compute_export_identity(&export2),
            "different exports must produce different identities"
        );
    }

    #[test]
    fn receive_error_retryability_preserves_staging_for_transient_store_errors() {
        use tidefs_local_object_store::IoClass;

        let io_error = FileSystemError::Store(StoreError::Io {
            operation: "write",
            path: std::path::PathBuf::from("segment"),
            source: std::io::Error::from(std::io::ErrorKind::Interrupted),
        });
        assert!(is_receive_error_retryable(&io_error));
        assert!(is_receive_error_retryable(&FileSystemError::Store(
            StoreError::NoSpace
        )));
        assert!(is_receive_error_retryable(&FileSystemError::Store(
            StoreError::PressureRefused {
                class: IoClass::Metadata,
            }
        )));
    }

    #[test]
    fn receive_error_retryability_discards_staging_for_deterministic_store_errors() {
        assert!(!is_receive_error_retryable(&FileSystemError::Store(
            StoreError::PayloadTooLarge {
                len: 65_536,
                max: 16_384,
            }
        )));
        assert!(!is_receive_error_retryable(&FileSystemError::Store(
            StoreError::InvalidOptions {
                reason: "bad receive store options",
            }
        )));
        assert!(!is_receive_error_retryable(&FileSystemError::Store(
            StoreError::ReadOnly { operation: "write" }
        )));
        assert!(!is_receive_error_retryable(&FileSystemError::Store(
            StoreError::CorruptHeader {
                segment_id: 1,
                offset: 0,
                reason: "bad header",
            }
        )));
    }

    // ── Tier 3: mounted userspace resume validation ────────────────────────

    /// End-to-end test: receive resume from a durable checkpoint.
    ///
    /// 1. Create a source filesystem with files and a snapshot.
    /// 2. Export changed records and validate.
    /// 3. Pre-populate staging and checkpoint every sender content key.
    /// 4. Normalize those objects into target-local receipt generations, then
    ///    stop before publishing any root, modelling the real crash window.
    /// 5. Retry through the public API and prove logical checkpoint completion
    ///    does not mistake normalized bytes for a sender-payload collision.
    /// 6. Open the received filesystem and verify all files match.
    #[test]
    fn receive_resume_from_checkpoint_skips_completed_keys() {
        let source_root = std::env::temp_dir().join(format!(
            "tidefs-resume-test-source-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let target_dir = tempfile::tempdir().unwrap();
        let target_root = target_dir.path().join("received");
        let source_key = crate::types::RootAuthenticationKey::from_bytes32(
            [0xAA_u8; crate::constants::ROOT_AUTHENTICATION_KEY_LEN],
        );
        let target_key = crate::types::RootAuthenticationKey::from_bytes32(
            [0xBB_u8; crate::constants::ROOT_AUTHENTICATION_KEY_LEN],
        );

        let opts = StoreOptions {
            max_segment_bytes: 256 * 1024,
            sync_on_write: false,
            repair_torn_tail: true,
            mirror_path: None,
            replica_paths: Vec::new(),
            segment_rotation_interval_secs: 0,
            segment_rotation_write_limit: 0,
            fault_injection_config: None,
            background_scrub_interval_secs: 0,
            segment_count: 65536,
            reclaim_enabled: true,
            write_throttle_enabled: false,
            durability_layout: None,
            verify_read_checksums: true,
            worker_budget: tidefs_local_object_store::worker_budget::WorkerBudget::unlimited(),
        };

        // 1. Create source filesystem with data large enough to produce
        //    content objects (exceeding content_chunk_size so content is
        //    stored externally, not inline in the inode).
        let chunk_sz = crate::constants::content_chunk_size() as usize;
        let mut source = crate::LocalFileSystem::open_with_root_authentication_key(
            &source_root,
            opts.clone(),
            source_key,
        )
        .expect("open source fs");
        source.create_dir("/data", 0o755).expect("create /data");
        source
            .create_file("/data/big.bin", 0o644)
            .expect("create big.bin");
        let data_big = vec![0x41_u8; chunk_sz * 2 + 17];
        source
            .write_file("/data/big.bin", 0, &data_big)
            .expect("write big.bin");
        source.sync_all().expect("sync source");
        source.create_snapshot("snap1").expect("create snapshot");
        drop(source);

        // 2. Export.
        let mut source2 = crate::LocalFileSystem::open_with_root_authentication_key(
            &source_root,
            opts.clone(),
            source_key,
        )
        .expect("reopen source");
        let export = source2.export_changed_records().expect("export");
        assert!(export.total_records > 0, "export must have records");
        drop(source2);

        // 3. Validate and compute export identity.
        let prepared = validate_changed_record_export(&export, false).expect("validate export");
        let export_id = compute_export_identity(&export);

        // 4. Collect all content-object keys and their payloads.
        let all_content: Vec<(ObjectKey, Vec<u8>)> = prepared
            .roots
            .iter()
            .flat_map(|r| r.records.values())
            .filter(|rec| {
                matches!(
                    rec.role,
                    crate::types::ChangedRecordObjectRole::VersionedContent
                        | crate::types::ChangedRecordObjectRole::VersionedContentChunk
                )
            })
            .map(|rec| (rec.object_key, rec.payload.clone()))
            .collect();

        assert!(
            all_content.len() >= 2,
            "need at least 2 content objects; chunk file should produce them"
        );

        // 5. Create staging, pre-populate with all sender content objects,
        //    checkpoint them, and normalize their receipt generations without
        //    publishing a committed root.
        let staging = receive_staging_root(&target_root).expect("staging root");
        create_receive_staging(&staging).expect("create owned staging dir");
        let all_keys: BTreeSet<ObjectKey> = all_content.iter().map(|(k, _)| *k).collect();
        let sender_manifest = prepared
            .roots
            .iter()
            .flat_map(|root| root.records.values())
            .find(|record| record.role == ChangedRecordObjectRole::VersionedContent)
            .map(|record| (record.object_key, record.payload.clone()))
            .expect("chunked export has a content manifest");
        {
            let mut pool = LocalFileSystem::default_development_pool(&staging, &opts, None, None)
                .expect("open staging pool");
            for (key, payload) in &all_content {
                pool.put_with_receipt(
                    tidefs_local_object_store::DeviceIoClass::Data,
                    *key,
                    payload,
                )
                .expect("put receipted content");
            }
            let cp = ReceiveCheckpoint {
                export_identity: export_id,
                total_records: prepared.total_records,
                completed_keys: all_keys.clone(),
            };
            write_receive_checkpoint(pool.raw_primary_store_mut(), &cp).expect("write checkpoint");

            let candidate_keys = received_content_candidate_keys(&prepared)
                .expect("collect normalization candidate keys");
            let protected_keys = protected_committed_content_keys(&mut pool, &[], target_key)
                .expect("empty staging has no protected roots");
            let replaceable_keys: BTreeSet<ObjectKey> = candidate_keys
                .difference(&protected_keys)
                .copied()
                .collect();
            let mut normalized = BTreeSet::new();
            for root in &prepared.roots {
                normalize_received_content_receipts(
                    &mut pool,
                    &root.state,
                    &root.records,
                    &mut normalized,
                    &replaceable_keys,
                    None,
                )
                .expect("normalize staged sender content");
            }
            let normalized_manifest = pool
                .get_with_current_receipt(
                    tidefs_local_object_store::DeviceIoClass::Data,
                    sender_manifest.0,
                )
                .expect("read normalized manifest")
                .expect("normalized manifest remains receipted")
                .0;
            assert_ne!(
                normalized_manifest, sender_manifest.1,
                "fixture must reach post-normalization sender-byte divergence"
            );
            pool.raw_primary_store_mut()
                .sync_all()
                .expect("sync normalized staging state");
        }

        // 6. Retry through the public API. It discovers the durable checkpoint
        //    and accepts root-scoped logical equivalence before publication.
        let report =
            crate::LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            opts.clone(),
            &export,
            target_key,
            [0; 16],
            [0; 16],
            None,
        )
        .expect("resume receive");

        assert_eq!(report.imported_records, export.total_records);
        assert_eq!(report.imported_payload_bytes, export.payload_bytes);
        assert!(report.staging_validated_before_publish);
        assert!(report.destination_root_reauthentication);

        // 7. Open the received filesystem and verify content.
        let received = crate::LocalFileSystem::open_with_root_authentication_key(
            &target_root,
            opts,
            target_key,
        )
        .expect("open received fs");
        let stat = received.stat("/data/big.bin").expect("stat big.bin");
        assert_eq!(stat.size, data_big.len() as u64, "file size must match");
        let read_back = received.read_file("/data/big.bin").expect("read big.bin");
        assert_eq!(read_back, data_big, "content must match");
        let snapshots = received.list_snapshots();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].name, "snap1");
        drop(received);

        let _ = std::fs::remove_dir_all(&source_root);
        let _ = std::fs::remove_dir_all(&target_root);
    }

    #[test]
    fn receive_accepts_bookmark_without_retained_snapshot_root() {
        let source_root = std::env::temp_dir().join(format!(
            "tidefs-bookmark-send-source-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let target_dir = tempfile::tempdir().unwrap();
        let target_root = target_dir.path().join("received");
        let auth_key = crate::types::RootAuthenticationKey::from_bytes32(
            [0xEE_u8; crate::constants::ROOT_AUTHENTICATION_KEY_LEN],
        );
        let opts = StoreOptions::test_fast();

        let mut source = crate::LocalFileSystem::open_with_root_authentication_key(
            &source_root,
            opts.clone(),
            auth_key,
        )
        .expect("open source fs");
        source.create_dir("/data", 0o755).expect("create /data");
        source
            .create_file("/data/f", 0o644)
            .expect("create /data/f");
        source
            .write_file("/data/f", 0, b"bookmark-only-send")
            .expect("write /data/f");
        source.sync_all().expect("sync source");
        let snapshot = source.create_snapshot("snap1").expect("create snapshot");
        source
            .create_bookmark("bookmark1", "snap1")
            .expect("create bookmark");
        source
            .delete_snapshot("snap1")
            .expect("delete bookmarked snapshot");

        let export = source
            .export_changed_records()
            .expect("export changed records");
        let bookmark_root = RootIdentity::from_summary(&snapshot.source_root);
        assert!(
            export
                .roots
                .iter()
                .all(|root| RootIdentity::from_summary(&root.source_root) != bookmark_root),
            "bookmark roots must not be exported as data-retaining roots"
        );
        validate_changed_record_export(&export, false).expect("validate bookmark-only export");
        drop(source);

        crate::LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            opts.clone(),
            &export,
            auth_key,
        [0; 16], [0; 16], None)
        .expect("receive bookmark-only export");

        let received =
            crate::LocalFileSystem::open_with_root_authentication_key(&target_root, opts, auth_key)
                .expect("open received fs");
        let bookmarks = received.list_bookmarks();
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].name, "bookmark1");
        assert_eq!(bookmarks[0].source_snapshot, "snap1");
        let descriptors = received.list_snapshots_extended();
        assert_eq!(descriptors.len(), 1);
        assert_eq!(descriptors[0].kind, crate::records::SnapshotKind::Bookmark);
        drop(received);

        let _ = std::fs::remove_dir_all(&source_root);
        let _ = std::fs::remove_dir_all(&target_root);
    }

    #[test]
    fn resume_ignores_stale_checkpoint_from_different_export() {
        let source_root = std::env::temp_dir().join(format!(
            "tidefs-stale-cp-source-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let target_dir = tempfile::tempdir().unwrap();
        let target_root = target_dir.path().join("received");
        let source_key = crate::types::RootAuthenticationKey::from_bytes32(
            [0xCC_u8; crate::constants::ROOT_AUTHENTICATION_KEY_LEN],
        );
        let target_key = crate::types::RootAuthenticationKey::from_bytes32(
            [0xDD_u8; crate::constants::ROOT_AUTHENTICATION_KEY_LEN],
        );

        let opts = StoreOptions {
            max_segment_bytes: 16 * 1024,
            sync_on_write: false,
            repair_torn_tail: true,
            mirror_path: None,
            replica_paths: Vec::new(),
            segment_rotation_interval_secs: 0,
            segment_rotation_write_limit: 0,
            fault_injection_config: None,
            background_scrub_interval_secs: 0,
            segment_count: 65536,
            reclaim_enabled: true,
            write_throttle_enabled: false,
            durability_layout: None,
            verify_read_checksums: true,
            worker_budget: tidefs_local_object_store::worker_budget::WorkerBudget::unlimited(),
        };

        // Create source filesystem and export.
        let mut source = crate::LocalFileSystem::open_with_root_authentication_key(
            &source_root,
            opts.clone(),
            source_key,
        )
        .expect("open source fs");
        source.create_dir("/d", 0o755).expect("create /d");
        source.create_file("/d/f", 0o644).expect("create /d/f");
        source.write_file("/d/f", 0, b"hello").expect("write f");
        source.sync_all().expect("sync");
        source.create_snapshot("s1").expect("snapshot");
        drop(source);

        let mut source2 = crate::LocalFileSystem::open_with_root_authentication_key(
            &source_root,
            opts.clone(),
            source_key,
        )
        .expect("reopen source");
        let export = source2.export_changed_records().expect("export");
        drop(source2);

        // Pre-populate a staging directory with a checkpoint that has a WRONG
        // export identity (different from the real export).
        let staging = receive_staging_root(&target_root).expect("staging root");
        create_receive_staging(&staging).expect("create owned staging dir");
        {
            let mut store = LocalObjectStore::open_with_options(&staging, opts.clone())
                .expect("open staging store");
            let stale_cp = ReceiveCheckpoint {
                export_identity: IntegrityDigest64(0xDEAD_BEEF_CAFE_BABE),
                total_records: 999,
                completed_keys: BTreeSet::new(),
            };
            write_receive_checkpoint(&mut store, &stale_cp).expect("write stale cp");
            drop(store);
        }

        // The public receive API should detect the stale checkpoint (identity
        // mismatch) and still complete successfully by starting fresh.
        let report =
            crate::LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
                &target_root,
                opts.clone(),
                &export,
                target_key,
            [0; 16], [0; 16], None)
            .expect("receive with stale checkpoint must succeed");

        assert_eq!(report.imported_records, export.total_records);
        assert!(report.staging_validated_before_publish);

        // Verify received filesystem integrity.
        let received = crate::LocalFileSystem::open_with_root_authentication_key(
            &target_root,
            opts,
            target_key,
        )
        .expect("open received fs");
        let read = received.read_file("/d/f").expect("read /d/f");
        assert_eq!(read, b"hello");
        let snapshots = received.list_snapshots();
        assert_eq!(snapshots.len(), 1);
        drop(received);

        let _ = std::fs::remove_dir_all(&source_root);
        let _ = std::fs::remove_dir_all(&target_root);
    }
    #[test]
    fn placement_epoch_encodes_and_decodes_roundtrip() {
        use crate::encoding::{decode_changed_record_export, encode_changed_record_export};

        fn make_summary(txid: u64) -> crate::types::CommittedRootSummary {
            crate::types::CommittedRootSummary {
                slot: 0,
                transaction_id: txid,
                generation: 1,
                next_inode_id: 2,
                inode_count: 1,
                superblock_checksum: crate::IntegrityDigest64(0xABCD + txid),
                has_transaction_manifest: true,
                manifest_checksum: crate::IntegrityDigest64(0x1234 + txid),
                manifest_entry_count: 2,
                has_root_authentication: true,
                root_authentication_policy_epoch: Some(1),
                root_authentication_algorithm_suite_id: Some(1),
                superblock_digest: None,
                manifest_digest: None,
                intent_coverage: None,
                root_authentication_code: None,
            }
        }

        let root = crate::ChangedRecordRoot {
            source_root: make_summary(1),
            records: vec![],
        };
        let export = crate::ChangedRecordExport {
            spec: crate::SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: 1,
            current_root: make_summary(1),
            roots: vec![root],
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root: None,
            incremental: false,
            placement_epoch: Some(7),
            transform_contract:
                crate::ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        };

        let encoded = encode_changed_record_export(&export);
        assert!(!encoded.is_empty());

        let decoded = decode_changed_record_export(&encoded)
            .expect("decode full export with placement_epoch");
        assert_eq!(decoded.placement_epoch, Some(7));
        assert_eq!(decoded.stream_version, 3);
        assert!(!decoded.incremental);
    }

    #[test]
    fn placement_epoch_none_keeps_base_stream_version() {
        use crate::encoding::{decode_changed_record_export, encode_changed_record_export};

        fn make_summary(txid: u64) -> crate::types::CommittedRootSummary {
            crate::types::CommittedRootSummary {
                slot: 0,
                transaction_id: txid,
                generation: 1,
                next_inode_id: 2,
                inode_count: 1,
                superblock_checksum: crate::IntegrityDigest64(0xABCD + txid),
                has_transaction_manifest: true,
                manifest_checksum: crate::IntegrityDigest64(0x1234 + txid),
                manifest_entry_count: 2,
                has_root_authentication: true,
                root_authentication_policy_epoch: Some(1),
                root_authentication_algorithm_suite_id: Some(1),
                superblock_digest: None,
                manifest_digest: None,
                intent_coverage: None,
                root_authentication_code: None,
            }
        }

        let root = crate::ChangedRecordRoot {
            source_root: make_summary(1),
            records: vec![],
        };
        let export = crate::ChangedRecordExport {
            spec: crate::SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: 1,
            current_root: make_summary(1),
            roots: vec![root],
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root: None,
            incremental: false,
            placement_epoch: None,
            transform_contract:
                crate::ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        };

        let encoded = encode_changed_record_export(&export);
        let decoded = decode_changed_record_export(&encoded)
            .expect("decode full export without placement_epoch");
        assert_eq!(decoded.placement_epoch, None);
        assert_eq!(decoded.stream_version, 1);
        assert!(!decoded.incremental);
    }

    #[test]
    fn placement_epoch_roundtrip_incremental() {
        use crate::encoding::{decode_changed_record_export, encode_changed_record_export};

        fn make_summary(txid: u64) -> crate::types::CommittedRootSummary {
            crate::types::CommittedRootSummary {
                slot: 0,
                transaction_id: txid,
                generation: 1,
                next_inode_id: 2,
                inode_count: 1,
                superblock_checksum: crate::IntegrityDigest64(0xABCD + txid),
                has_transaction_manifest: true,
                manifest_checksum: crate::IntegrityDigest64(0x1234 + txid),
                manifest_entry_count: 2,
                has_root_authentication: true,
                root_authentication_policy_epoch: Some(1),
                root_authentication_algorithm_suite_id: Some(1),
                superblock_digest: None,
                manifest_digest: None,
                intent_coverage: None,
                root_authentication_code: None,
            }
        }

        let base = make_summary(1);
        let target = make_summary(2);
        let root = crate::ChangedRecordRoot {
            source_root: target.clone(),
            records: vec![],
        };
        let export = crate::ChangedRecordExport {
            spec: crate::SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: 2,
            current_root: target,
            roots: vec![root],
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root: Some(base),
            incremental: true,
            placement_epoch: Some(42),
            transform_contract:
                crate::ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        };

        let encoded = encode_changed_record_export(&export);
        let decoded = decode_changed_record_export(&encoded)
            .expect("decode incremental export with placement_epoch");
        assert_eq!(decoded.placement_epoch, Some(42));
        assert_eq!(decoded.stream_version, 4);
        assert!(decoded.incremental);
        assert!(decoded.from_root.is_some());
    }

    #[test]
    fn placement_epoch_mismatch_not_silently_dropped() {
        use crate::encoding::encode_changed_record_export;

        fn make_summary(txid: u64) -> crate::types::CommittedRootSummary {
            crate::types::CommittedRootSummary {
                slot: 0,
                transaction_id: txid,
                generation: 1,
                next_inode_id: 2,
                inode_count: 1,
                superblock_checksum: crate::IntegrityDigest64(0xABCD + txid),
                has_transaction_manifest: true,
                manifest_checksum: crate::IntegrityDigest64(0x1234 + txid),
                manifest_entry_count: 2,
                has_root_authentication: true,
                root_authentication_policy_epoch: Some(1),
                root_authentication_algorithm_suite_id: Some(1),
                superblock_digest: None,
                manifest_digest: None,
                intent_coverage: None,
                root_authentication_code: None,
            }
        }

        let root = crate::ChangedRecordRoot {
            source_root: make_summary(1),
            records: vec![],
        };
        let export = crate::ChangedRecordExport {
            spec: crate::SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: 1,
            current_root: make_summary(1),
            roots: vec![root],
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root: None,
            incremental: false,
            placement_epoch: Some(100),
            transform_contract:
                crate::ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        };

        let encoded = encode_changed_record_export(&export);
        let decoded = crate::ChangedRecordExport::decode(&encoded).expect("decode via public API");
        assert_eq!(decoded.placement_epoch, Some(100));
    }

    #[test]
    fn placement_epoch_end_to_end_export_import_roundtrip() {
        let source_root = std::env::temp_dir().join(format!(
            "tidefs-pe-send-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let target_dir = tempfile::tempdir().unwrap();
        let target_root = target_dir.path().join("received");
        let auth_key = crate::types::RootAuthenticationKey::from_bytes32(
            [0xEE_u8; crate::constants::ROOT_AUTHENTICATION_KEY_LEN],
        );
        let opts = crate::StoreOptions {
            max_segment_bytes: 64 * 1024,
            sync_on_write: false,
            repair_torn_tail: true,
            mirror_path: None,
            replica_paths: Vec::new(),
            segment_rotation_interval_secs: 0,
            segment_rotation_write_limit: 0,
            fault_injection_config: None,
            background_scrub_interval_secs: 0,
            segment_count: 65536,
            reclaim_enabled: true,
            write_throttle_enabled: false,
            durability_layout: None,
            verify_read_checksums: true,
            worker_budget: tidefs_local_object_store::worker_budget::WorkerBudget::unlimited(),
        };

        // 1. Create source filesystem and populate with data.
        let mut source = crate::LocalFileSystem::open_with_root_authentication_key(
            &source_root,
            opts.clone(),
            auth_key,
        )
        .expect("open source fs");
        source.create_dir("/data", 0o755).expect("mkdir /data");
        source.create_file("/data/f1", 0o644).expect("create f1");
        source
            .write_file("/data/f1", 0, b"epoch-tracked stream")
            .expect("write f1");
        source.sync_all().expect("sync source");

        // 2. Set placement epoch on the source before export.
        source
            .set_placement_epoch(99)
            .expect("test setup mutation must be admitted");
        assert!(
            source.placement_epoch == Some(99),
            "placement_epoch should be set on source"
        );

        // 3. Export and verify placement_epoch is in the export.
        let export = source.export_changed_records().expect("export");
        assert_eq!(export.placement_epoch, Some(99));
        assert!(!export.incremental);
        // Encoding should produce stream version 3 (full + epoch)
        let encoded = export.encode();
        assert!(!encoded.is_empty());
        drop(source);

        // 4. Decode and verify placement_epoch survives wire encoding.
        let decoded = crate::ChangedRecordExport::decode(&encoded).expect("decode export");
        assert_eq!(decoded.placement_epoch, Some(99));
        assert_eq!(decoded.stream_version, 3);

        // 5. Import into target filesystem.
        let report = crate::LocalFileSystem::receive_changed_records_into_empty_root_with_root_authentication_key(
            &target_root,
            opts.clone(),
            &decoded,
            auth_key,
        [0; 16], [0; 16], None)
        .expect("import");

        // 6. Verify the import report carries placement_epoch.
        assert_eq!(report.placement_epoch, Some(99));
        assert!(
            !report.placement_verified_stable,
            "placement_verified_stable is false (caller must compare)"
        );
        assert!(report.staging_validated_before_publish);
        assert!(report.destination_root_reauthentication);

        // 7. Open the received filesystem and verify data integrity.
        let received =
            crate::LocalFileSystem::open_with_root_authentication_key(&target_root, opts, auth_key)
                .expect("open received fs");
        let data = received.read_file("/data/f1").expect("read f1");
        assert_eq!(data, b"epoch-tracked stream");
        let stat = received.stat("/data/f1").expect("stat f1");
        assert_eq!(stat.size, 20);
        drop(received);

        // Cleanup.
        let _ = std::fs::remove_dir_all(&source_root);
        let _ = std::fs::remove_dir_all(&target_root);
    }

    #[test]
    fn verify_placement_stable_match() {
        let report = crate::ChangedRecordImportReport {
            spec: crate::SEND_RECEIVE_CHANGED_RECORD_SPEC,
            target_root: std::path::PathBuf::from("/tmp/test"),
            imported_roots: 1,
            imported_records: 1,
            imported_payload_bytes: 0,
            selected_generation: 1,
            selected_transaction_id: 1,
            snapshot_catalog_entries: 0,
            stream_version: 3,
            staging_validated_before_publish: true,
            destination_root_reauthentication: true,
            production_fsck_required: false,
            placement_epoch: Some(7),
            placement_verified_stable: false,
        };
        assert!(verify_placement_stable(Some(7), &report));
        assert!(!verify_placement_stable(Some(8), &report));
        assert!(!verify_placement_stable(None, &report));
    }

    #[test]
    fn incremental_receive_placement_match_reports_stable() {
        let stable = incremental_receive_placement_verified_stable(Some(7), Some(7))
            .expect("matching placement epochs should be stable");
        assert!(stable);
    }

    #[test]
    fn incremental_receive_placement_mismatch_refuses() {
        let err = incremental_receive_placement_verified_stable(Some(7), Some(8))
            .expect_err("mismatched placement epochs must fail closed");
        assert!(
            err.to_string()
                .contains("stream placement epoch does not match target placement epoch"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn incremental_receive_placement_absent_is_unknown() {
        assert!(!incremental_receive_placement_verified_stable(None, None)
            .expect("absent placement epochs should be reported as unknown"));
        assert!(
            !incremental_receive_placement_verified_stable(Some(7), None)
                .expect("missing stream placement epoch should be reported as unknown")
        );
        assert!(
            !incremental_receive_placement_verified_stable(None, Some(7))
                .expect("missing target placement epoch should be reported as unknown")
        );
    }

    #[test]
    fn verify_placement_stable_none_is_unknown() {
        let report = crate::ChangedRecordImportReport {
            spec: crate::SEND_RECEIVE_CHANGED_RECORD_SPEC,
            target_root: std::path::PathBuf::from("/tmp/test"),
            imported_roots: 1,
            imported_records: 1,
            imported_payload_bytes: 0,
            selected_generation: 1,
            selected_transaction_id: 1,
            snapshot_catalog_entries: 0,
            stream_version: 1,
            staging_validated_before_publish: true,
            destination_root_reauthentication: true,
            production_fsck_required: false,
            placement_epoch: None,
            placement_verified_stable: false,
        };
        // Missing placement evidence is unknown/unstable, not proof of stability.
        assert!(!verify_placement_stable(None, &report));
        assert!(!verify_placement_stable(Some(1), &report));
    }
}
