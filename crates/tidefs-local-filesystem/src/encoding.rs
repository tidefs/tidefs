// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::borrow::Cow;
use std::collections::{hash_map::Entry, BTreeMap, HashMap};
use tidefs_local_object_store::{checksum64, IntegrityDigest64, ObjectKey};
use tidefs_types_space_accounting_core::DatasetSpaceCountersV1;
use tidefs_types_vfs_core::{Generation, InodeId, NodeKind};

use crate::constants::*;
use crate::error::FileSystemError;
use crate::helpers::validate_snapshot_name;
use crate::records::SnapshotKind;
use crate::types::*;
use crate::Result;
use crate::{
    ContentChunkObject, ContentChunkRef, ContentManifestObject, ContentObject, RootCommitRecord,
    SnapshotRecord, SuperblockRecord,
};
use tidefs_types_polymorphic_xattr_core::{XATTR_BTREE_ROOT_MAGIC, XATTR_BUNDLE_MAGIC};

pub(crate) fn root_authentication_digest(domain: &[u8], bytes: &[u8]) -> RootAuthenticationDigest {
    let mut hasher = root_authentication_digest_hasher(domain, bytes.len() as u64);
    hasher.update(bytes);
    RootAuthenticationDigest::from_bytes32(*hasher.finalize().as_bytes())
}

pub(crate) fn root_authentication_digest_hasher(domain: &[u8], len: u64) -> blake3::Hasher {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(&len.to_le_bytes());
    hasher
}

pub(crate) fn root_authentication_record_for_bytes(
    superblock_bytes: &[u8],
    manifest_bytes: Option<&[u8]>,
) -> RootAuthenticationRecord {
    RootAuthenticationRecord {
        record_version: ROOT_AUTHENTICATION_RECORD_VERSION,
        algorithm_suite_id: ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID,
        policy_epoch: ROOT_AUTHENTICATION_POLICY_EPOCH,
        superblock_digest: root_authentication_digest(
            ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN,
            superblock_bytes,
        ),
        manifest_digest: manifest_bytes
            .map(|bytes| root_authentication_digest(ROOT_AUTHENTICATION_MANIFEST_DOMAIN, bytes))
            .unwrap_or(RootAuthenticationDigest::ZERO),
        authentication_code: RootAuthenticationCode::ZERO,
    }
}

pub(crate) fn root_authentication_code(
    root: &RootCommitRecord,
    authentication: &RootAuthenticationRecord,
    key: RootAuthenticationKey,
) -> RootAuthenticationCode {
    let mut hasher = blake3::Hasher::new_keyed(&key.as_bytes32());
    crate::root_authentication_wire::RootTranscript {
        format_version: FILESYSTEM_FORMAT_VERSION,
        record_version: authentication.record_version,
        algorithm_suite: authentication.algorithm_suite_id,
        policy_epoch: authentication.policy_epoch,
        slot: root.slot,
        transaction: root.transaction_id,
        generation: root.generation,
        next_inode: root.next_inode_id,
        inode_count: root.inode_count,
        superblock_checksum: root.superblock_checksum.get(),
        manifest_checksum: root.manifest_checksum.get(),
        manifest_entries: root.manifest_entry_count,
        superblock_digest: &authentication.superblock_digest.as_bytes32(),
        manifest_digest: &authentication.manifest_digest.as_bytes32(),
    }
    .feed(|bytes| {
        hasher.update(bytes);
    });
    RootAuthenticationCode::from_bytes32(*hasher.finalize().as_bytes())
}

pub(crate) fn sign_root_commit(
    root: &RootCommitRecord,
    key: RootAuthenticationKey,
) -> Result<RootCommitRecord> {
    let mut signed = root.clone();
    let mut authentication = signed
        .root_authentication
        .ok_or(FileSystemError::CorruptState {
            reason: "root commit cannot be published without root authentication digests",
        })?;
    authentication.authentication_code = root_authentication_code(&signed, &authentication, key);
    signed.root_authentication = Some(authentication);
    Ok(signed)
}

pub(crate) fn validate_root_authentication_record(
    root: &RootCommitRecord,
    key: RootAuthenticationKey,
) -> Result<RootAuthenticationRecord> {
    let authentication = root
        .root_authentication
        .ok_or(FileSystemError::CorruptState {
            reason: "root commit is missing a root authentication record",
        })?;
    if authentication.record_version != ROOT_AUTHENTICATION_RECORD_VERSION {
        return Err(FileSystemError::CorruptState {
            reason: "root authentication record version is not supported",
        });
    }
    if authentication.algorithm_suite_id != ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID {
        return Err(FileSystemError::CorruptState {
            reason: "root authentication algorithm suite is not supported",
        });
    }
    if authentication.policy_epoch != ROOT_AUTHENTICATION_POLICY_EPOCH {
        return Err(FileSystemError::CorruptState {
            reason: "root authentication policy epoch is not supported",
        });
    }
    let expected = root_authentication_code(root, &authentication, key);
    if expected != authentication.authentication_code {
        return Err(FileSystemError::CorruptState {
            reason: "root authentication code does not validate root commit",
        });
    }
    Ok(authentication)
}

pub(crate) fn encode_root_commit(root: &RootCommitRecord) -> Vec<u8> {
    use crate::root_authentication_wire::{Authentication, Commit};

    let mut out = Vec::new();
    Commit {
        slot: root.slot,
        transaction: root.transaction_id,
        generation: root.generation,
        next_inode: root.next_inode_id,
        inode_count: root.inode_count,
        superblock_checksum: root.superblock_checksum.get(),
        manifest_checksum: root.manifest_checksum.get(),
        manifest_entries: root.manifest_entry_count,
        authentication: root.root_authentication.map(|auth| Authentication {
            record_version: auth.record_version,
            algorithm_suite: auth.algorithm_suite_id,
            policy_epoch: auth.policy_epoch,
            superblock_digest: auth.superblock_digest.as_bytes32(),
            manifest_digest: auth.manifest_digest.as_bytes32(),
            code: auth.authentication_code.as_bytes32(),
        }),
    }.encode(|bytes| out.extend_from_slice(bytes));
    out
}

pub(crate) fn decode_root_commit(bytes: &[u8]) -> Result<RootCommitRecord> {
    use crate::root_authentication_wire::{Commit, FrameError};

    let wire = Commit::decode(bytes)
        .map_err(|error| match error {
            FrameError::FutureVersion(version) => FileSystemError::FormatVersionIncompatible {
                running_version: FILESYSTEM_FORMAT_VERSION,
                filesystem_min: version,
                filesystem_max: version,
            },
            FrameError::Invalid(reason) => FileSystemError::Decode {
                object: "local filesystem root commit",
                reason,
            },
        })?;
    Ok(RootCommitRecord {
        slot: wire.slot,
        transaction_id: wire.transaction,
        generation: wire.generation,
        next_inode_id: wire.next_inode,
        inode_count: wire.inode_count,
        superblock_checksum: IntegrityDigest64(wire.superblock_checksum),
        manifest_checksum: IntegrityDigest64(wire.manifest_checksum),
        manifest_entry_count: wire.manifest_entries,
        root_authentication: wire.authentication.map(|auth| RootAuthenticationRecord {
            record_version: auth.record_version,
            algorithm_suite_id: auth.algorithm_suite,
            policy_epoch: auth.policy_epoch,
            superblock_digest: RootAuthenticationDigest::from_bytes32(auth.superblock_digest),
            manifest_digest: RootAuthenticationDigest::from_bytes32(auth.manifest_digest),
            authentication_code: RootAuthenticationCode::from_bytes32(auth.code),
        }),
    })
}

pub(crate) fn digest_from_decoder(decoder: &mut Decoder<'_>) -> Result<RootAuthenticationDigest> {
    let bytes = decoder.read_bytes(ROOT_AUTHENTICATION_DIGEST_LEN)?;
    let mut out = [0_u8; ROOT_AUTHENTICATION_DIGEST_LEN];
    out.copy_from_slice(bytes);
    Ok(RootAuthenticationDigest::from_bytes32(out))
}

pub(crate) fn root_authentication_code_from_decoder(
    decoder: &mut Decoder<'_>,
) -> Result<RootAuthenticationCode> {
    let bytes = decoder.read_bytes(ROOT_AUTHENTICATION_CODE_LEN)?;
    let mut out = [0_u8; ROOT_AUTHENTICATION_CODE_LEN];
    out.copy_from_slice(bytes);
    Ok(RootAuthenticationCode::from_bytes32(out))
}

pub(crate) fn encode_transaction_manifest(manifest: &TransactionManifestRecord) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&TRANSACTION_MANIFEST_MAGIC);
    push_u16(&mut out, FILESYSTEM_FORMAT_VERSION);
    push_u16(&mut out, 0); // reserved
    push_u64(&mut out, manifest.transaction_id);
    push_u64(&mut out, manifest.generation);
    push_u64(&mut out, manifest.entries.len() as u64);
    for entry in &manifest.entries {
        push_u16(&mut out, entry.role.as_u16());
        push_u16(&mut out, 0); // reserved
        out.extend_from_slice(&entry.object_key.as_bytes32());
        push_u64(&mut out, entry.checksum.get());
    }
    out
}

/// Exact key-to-row positions from the same pass that rejects duplicates.
/// Logical order belongs to the decoded record, never to the lookup table.
pub(crate) struct IndexedTransactionManifest {
    manifest: TransactionManifestRecord,
    positions: HashMap<ObjectKey, usize>,
}

impl IndexedTransactionManifest {
    pub(crate) fn manifest(&self) -> &TransactionManifestRecord {
        &self.manifest
    }

    pub(crate) fn position(&self, key: ObjectKey) -> Option<usize> {
        self.positions.get(&key).copied()
    }

    pub(crate) fn entry(&self, key: ObjectKey) -> Option<&TransactionManifestEntry> {
        self.position(key).map(|pos| &self.manifest.entries[pos])
    }
}

pub(crate) fn duplicate_manifest_key() -> FileSystemError {
    FileSystemError::Decode {
        object: "local filesystem transaction manifest",
        reason: "duplicate manifest object key",
    }
}

pub(crate) fn decode_transaction_manifest(bytes: &[u8]) -> Result<TransactionManifestRecord> {
    Ok(decode_indexed_transaction_manifest(bytes)?.manifest)
}

pub(crate) fn decode_indexed_transaction_manifest(
    bytes: &[u8],
) -> Result<IndexedTransactionManifest> {
    let mut decoder = Decoder::new("local filesystem transaction manifest", bytes);
    let (transaction_id, generation) = decode_transaction_manifest_header(&mut decoder)?;
    let count = decoder.read_count_bounded(
        decoder.remaining() / crate::root_authentication_wire::MANIFEST_ROW_BYTES,
    )?;
    let mut entries = Vec::with_capacity(count);
    let mut positions = HashMap::with_capacity(count);
    for position in 0..count {
        let entry = decode_transaction_manifest_entry(&mut decoder)?;
        match positions.entry(entry.object_key) {
            Entry::Vacant(slot) => {
                slot.insert(position);
            }
            Entry::Occupied(_) => return Err(duplicate_manifest_key()),
        }
        entries.push(entry);
    }
    decoder.finish()?;
    Ok(IndexedTransactionManifest {
        manifest: TransactionManifestRecord {
            transaction_id,
            generation,
            entries,
        },
        positions,
    })
}

pub(crate) fn decode_transaction_manifest_header(decoder: &mut Decoder<'_>) -> Result<(u64, u64)> {
    decoder.expect_magic(TRANSACTION_MANIFEST_MAGIC)?;
    let version = decoder.read_u16()?;
    if version != FILESYSTEM_FORMAT_VERSION {
        return Err(FileSystemError::Decode {
            object: "local filesystem transaction manifest",
            reason: "unsupported format version",
        });
    }
    if decoder.read_u16()? != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem transaction manifest",
            reason: "reserved field is non-zero",
        });
    }
    let transaction_id = decoder.read_u64()?;
    let generation = decoder.read_u64()?;
    Ok((transaction_id, generation))
}

pub(crate) fn decode_transaction_manifest_entry(decoder: &mut Decoder<'_>) -> Result<TransactionManifestEntry> {
    let raw_role = decoder.read_u16()?;
    let role = TransactionManifestObjectRole::try_from(raw_role).map_err(|_| {
        FileSystemError::Decode {
            object: "local filesystem transaction manifest",
            reason: "unknown manifest object role",
        }
    })?;
    if decoder.read_u16()? != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem transaction manifest",
            reason: "reserved entry field is non-zero",
        });
    }
    let mut key_bytes = [0_u8; 32];
    key_bytes.copy_from_slice(decoder.read_bytes(32)?);
    Ok(TransactionManifestEntry {
        role,
        object_key: ObjectKey::from_bytes32(key_bytes),
        checksum: IntegrityDigest64(decoder.read_u64()?),
    })
}

pub(crate) fn encode_snapshot_record(snapshot: &SnapshotRecord) -> Vec<u8> {
    let mut out = Vec::new();
    push_u32(&mut out, snapshot.name.len() as u32);
    out.extend_from_slice(&snapshot.name);
    push_u64(&mut out, snapshot.created_at_generation);
    encode_committed_root_summary(&mut out, &snapshot.root);
    out.extend_from_slice(&SNAPSHOT_RECORD_V3_MAGIC_BYTES);
    push_u16(&mut out, snapshot.kind as u16);
    if let Some(ref origin) = snapshot.origin {
        push_u16(&mut out, 1);
        push_u32(&mut out, origin.len() as u32);
        out.extend_from_slice(origin);
    } else {
        push_u16(&mut out, 0); // reserved
    }
    push_u32(&mut out, snapshot.hold_count);
    // V3: write optional hold tag
    if let Some(ref tag) = snapshot.hold_tag {
        push_u16(&mut out, 1);
        push_u32(&mut out, tag.len() as u32);
        out.extend_from_slice(tag.as_bytes());
    } else {
        push_u16(&mut out, 0);
    }
    out
}

pub(crate) fn decode_snapshot_record(bytes: &[u8]) -> Result<SnapshotRecord> {
    let mut decoder = Decoder::new("snapshot record", bytes);
    let name_len = decoder.read_name_len()?;
    let name = decoder.read_bytes(name_len)?.to_vec();
    validate_snapshot_name(&name)?;
    let created_at_generation = decoder.read_u64()?;
    let root = decode_committed_root_summary(&mut decoder)?;
    let (kind, origin, hold_count, hold_tag) =
        if decoder.try_peek_magic(SNAPSHOT_RECORD_V3_MAGIC_BYTES) {
            // V3: includes hold_tag
            decoder.expect_magic(SNAPSHOT_RECORD_V3_MAGIC_BYTES)?;
            let kind_val = decoder.read_u16()?;
            let kind = match kind_val {
                0 => SnapshotKind::Snapshot,
                1 => SnapshotKind::Clone,
                2 => SnapshotKind::Bookmark,
                _ => SnapshotKind::Snapshot,
            };
            let origin = if decoder.read_u16()? == 1 {
                let origin_len = decoder.read_u32()? as usize;
                Some(decoder.read_bytes(origin_len)?.to_vec())
            } else {
                None
            };
            let hold_count = decoder.read_u32()?;
            let hold_tag = if decoder.read_u16()? == 1 {
                let tag_len = decoder.read_u32()? as usize;
                Some(String::from_utf8_lossy(decoder.read_bytes(tag_len)?).into_owned())
            } else {
                None
            };
            (kind, origin, hold_count, hold_tag)
        } else if decoder.try_peek_magic(SNAPSHOT_RECORD_V2_MAGIC_BYTES) {
            // V2: no hold_tag field
            decoder.expect_magic(SNAPSHOT_RECORD_V2_MAGIC_BYTES)?;
            let kind_val = decoder.read_u16()?;
            let kind = match kind_val {
                0 => SnapshotKind::Snapshot,
                1 => SnapshotKind::Clone,
                2 => SnapshotKind::Bookmark,
                _ => SnapshotKind::Snapshot,
            };
            let origin = if decoder.read_u16()? == 1 {
                let origin_len = decoder.read_u32()? as usize;
                Some(decoder.read_bytes(origin_len)?.to_vec())
            } else {
                None
            };
            let hold_count = decoder.read_u32()?;
            (kind, origin, hold_count, None)
        } else {
            (SnapshotKind::Snapshot, None, 0, None)
        };
    decoder.finish()?;
    Ok(SnapshotRecord {
        name,
        root,
        created_at_generation,
        kind,
        origin,
        hold_count,
        hold_tag,
    })
}

pub(crate) fn encode_superblock(superblock: &SuperblockRecord) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&SUPERBLOCK_MAGIC);
    push_u16(&mut out, FILESYSTEM_FORMAT_VERSION);
    push_u16(&mut out, 0); // reserved
    push_u64(&mut out, superblock.next_inode_id);
    push_u64(&mut out, superblock.generation);
    push_u64(&mut out, superblock.inode_count);
    push_u64(&mut out, superblock.inode_allocation_bitmap.len() as u64);
    for word in &superblock.inode_allocation_bitmap {
        push_u64(&mut out, *word);
    }
    // Format-version-range extension (always written for v2+).
    out.extend_from_slice(&FORMAT_VERSION_EXTENSION_MAGIC_BYTES);
    push_u16(&mut out, superblock.format_version_min);
    push_u16(&mut out, superblock.format_version_max);
    let counters = &superblock.space_counters;
    for value in [
        counters.logical_used_bytes,
        counters.physical_used_bytes,
        counters.pinned_snapshot_bytes,
        counters.reserved_bytes,
        counters.orphan_bytes,
        counters.quota_bytes,
        counters.slop_bytes,
        counters.quota_soft_limit,
    ] {
        push_u64(&mut out, value);
    }
    out
}

pub(crate) fn decode_superblock(bytes: &[u8]) -> Result<SuperblockRecord> {
    let mut decoder = Decoder::new("local filesystem superblock", bytes);
    decoder.expect_magic(SUPERBLOCK_MAGIC)?;
    let version = decoder.read_u16()?;
    if version != FILESYSTEM_FORMAT_VERSION {
        return Err(FileSystemError::Decode {
            object: "local filesystem superblock",
            reason: "unsupported format version",
        });
    }
    if decoder.read_u16()? != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem superblock",
            reason: "reserved field is non-zero",
        });
    }
    let next_inode_id = decoder.read_u64()?;
    let generation = decoder.read_u64()?;
    let inode_count = decoder.read_u64()?;
    let max_bitmap_words = decoder.remaining() / 8; // u64 per word
    let bitmap_word_count = decoder.read_count_bounded(max_bitmap_words)?;
    let mut inode_allocation_bitmap = Vec::with_capacity(bitmap_word_count);
    for _ in 0..bitmap_word_count {
        inode_allocation_bitmap.push(decoder.read_u64()?);
    }
    // Snapshot catalogs are separate transaction objects. Retired pre-release
    // superblocks that embedded them are rejected by the version checks above.
    // Format-version-range extension (required for current format version).
    let (format_version_min, format_version_max) =
        if decoder.try_peek_magic(FORMAT_VERSION_EXTENSION_MAGIC_BYTES) {
            decoder.expect_magic(FORMAT_VERSION_EXTENSION_MAGIC_BYTES)?;
            (decoder.read_u16()?, decoder.read_u16()?)
        } else {
            return Err(FileSystemError::Decode {
                object: "local filesystem superblock",
                reason: "missing format-version-range extension",
            });
        };
    let space_counters = DatasetSpaceCountersV1 {
        logical_used_bytes: decoder.read_u64()?,
        physical_used_bytes: decoder.read_u64()?,
        pinned_snapshot_bytes: decoder.read_u64()?,
        reserved_bytes: decoder.read_u64()?,
        orphan_bytes: decoder.read_u64()?,
        quota_bytes: decoder.read_u64()?,
        slop_bytes: decoder.read_u64()?,
        quota_soft_limit: decoder.read_u64()?,
    };
    decoder.finish()?;
    Ok(SuperblockRecord {
        next_inode_id,
        generation,
        inode_count,
        inode_allocation_bitmap,
        space_counters,
        format_version_min,
        format_version_max,
    })
}

pub(crate) fn encode_committed_root_summary(out: &mut Vec<u8>, summary: &CommittedRootSummary) {
    push_u64(out, summary.slot);
    push_u64(out, summary.transaction_id);
    push_u64(out, summary.generation);
    push_u64(out, summary.next_inode_id);
    push_u64(out, summary.inode_count);
    push_u64(out, summary.superblock_checksum.get());
    push_u16(
        out,
        if summary.has_transaction_manifest {
            1
        } else {
            0
        },
    );
    push_u16(out, 0);
    push_u64(out, summary.manifest_checksum.get());
    push_u64(out, summary.manifest_entry_count);
    push_u16(
        out,
        if summary.has_root_authentication {
            1
        } else {
            0
        },
    );
    push_u16(
        out,
        summary.root_authentication_algorithm_suite_id.unwrap_or(0),
    );
    push_u64(out, summary.root_authentication_policy_epoch.unwrap_or(0));
    out.extend_from_slice(
        &summary
            .superblock_digest
            .unwrap_or(RootAuthenticationDigest::ZERO)
            .as_bytes32(),
    );
    out.extend_from_slice(
        &summary
            .manifest_digest
            .unwrap_or(RootAuthenticationDigest::ZERO)
            .as_bytes32(),
    );
    out.extend_from_slice(
        &summary
            .root_authentication_code
            .unwrap_or(RootAuthenticationCode::ZERO)
            .as_bytes32(),
    );
}

pub(crate) fn decode_committed_root_summary(
    decoder: &mut Decoder<'_>,
) -> Result<CommittedRootSummary> {
    let slot = decoder.read_u64()?;
    let transaction_id = decoder.read_u64()?;
    let generation = decoder.read_u64()?;
    let next_inode_id = decoder.read_u64()?;
    let inode_count = decoder.read_u64()?;
    let superblock_checksum = IntegrityDigest64(decoder.read_u64()?);
    let has_transaction_manifest = match decoder.read_u16()? {
        0 => false,
        1 => true,
        _ => {
            return Err(FileSystemError::Decode {
                object: "local filesystem superblock snapshot",
                reason: "invalid transaction-manifest flag",
            })
        }
    };
    if decoder.read_u16()? != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem superblock snapshot",
            reason: "reserved snapshot-root field is non-zero",
        });
    }
    let manifest_checksum = IntegrityDigest64(decoder.read_u64()?);
    let manifest_entry_count = decoder.read_u64()?;
    let has_root_authentication = match decoder.read_u16()? {
        0 => false,
        1 => true,
        _ => {
            return Err(FileSystemError::Decode {
                object: "local filesystem superblock snapshot",
                reason: "invalid root-authentication flag",
            })
        }
    };
    let algorithm_suite_id = decoder.read_u16()?;
    let policy_epoch = decoder.read_u64()?;
    let superblock_digest = digest_from_decoder(decoder)?;
    let manifest_digest = digest_from_decoder(decoder)?;
    let authentication_code = root_authentication_code_from_decoder(decoder)?;
    Ok(CommittedRootSummary {
        slot,
        transaction_id,
        generation,
        next_inode_id,
        inode_count,
        superblock_checksum,
        has_transaction_manifest,
        manifest_checksum,
        manifest_entry_count,
        has_root_authentication,
        root_authentication_policy_epoch: has_root_authentication.then_some(policy_epoch),
        root_authentication_algorithm_suite_id: has_root_authentication
            .then_some(algorithm_suite_id),
        superblock_digest: has_root_authentication.then_some(superblock_digest),
        manifest_digest: has_root_authentication.then_some(manifest_digest),
        root_authentication_code: has_root_authentication.then_some(authentication_code),
    })
}

#[cfg(feature = "replication-io")]
mod replication_encoding {
    use super::*;
    use std::io::{self, Write};

    pub(crate) fn encode_changed_record_export(export: &ChangedRecordExport) -> Vec<u8> {
        let mut out = encode_changed_record_header(
            &export.current_root, export.from_root.as_ref(), export.placement_epoch,
            export.transform_contract, export.roots.len(),
        );
        let mut prefix = Vec::new();
        for root in &export.roots {
            encode_committed_root_summary(&mut out, &root.source_root);
            push_u64(&mut out, root.records.len() as u64);
            for record in &root.records {
                write_changed_record(&mut out, &mut prefix, record).expect("writing to Vec cannot fail");
            }
        }
        out
    }

    pub(crate) fn encode_changed_record_header(
        root: &CommittedRootSummary, from_root: Option<&CommittedRootSummary>,
        placement_epoch: Option<u64>, contract: ChangedRecordTransformContract, roots: usize,
    ) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend_from_slice(&SEND_RECEIVE_STREAM_MAGIC_BYTES);
        let stream_version = changed_record_stream_version(from_root.is_some(), placement_epoch.is_some());
        push_u16(&mut header, stream_version);
        push_u16(&mut header, CHANGED_RECORD_STREAM_HAS_TRANSFORM_CONTRACT);
        encode_committed_root_summary(&mut header, root);
        // For incremental streams (version >= 2), encode the baseline root.
        if let Some(from_root) = from_root {
            encode_committed_root_summary(&mut header, from_root);
        }
        // For placement-epoch streams (version >= 3), encode the epoch.
        if let Some(epoch) = placement_epoch {
            push_u64(&mut header, epoch);
        }
        push_u16(&mut header, contract.as_u16());
        push_u16(
            &mut header,
            encode_changed_record_typed_transform_metadata(
                ChangedRecordTypedTransformMetadata::for_contract(contract),
            ),
        );
        push_u64(&mut header, roots as u64);
        header
    }

    pub(crate) fn write_changed_record(out: &mut impl Write, prefix: &mut Vec<u8>, record: &ChangedObjectRecord) -> io::Result<()> {
        prefix.clear();
        push_u16(prefix, record.role.as_u16());
        push_u16(prefix, 0); // reserved
        prefix.extend_from_slice(&record.object_key.as_bytes32());
        push_u64(prefix, record.checksum.get());
        push_u64(prefix, record.payload.len() as u64);
        out.write_all(prefix)?;
        out.write_all(&record.payload)
    }

    pub(crate) fn decode_changed_record_export(bytes: &[u8]) -> Result<ChangedRecordExport> {
        let mut decoder = Decoder::new("local filesystem send/receive stream", bytes);
        decoder.expect_magic(SEND_RECEIVE_STREAM_MAGIC_BYTES)?;
        let stream_version = decoder.read_u16()?;
        let envelope = decode_changed_record_stream_version(stream_version)?;
        let flags = decoder.read_u16()?;
        if flags & !CHANGED_RECORD_STREAM_HAS_TRANSFORM_CONTRACT != 0 {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "reserved stream flags are set",
            });
        }
        let current_root = decode_committed_root_summary(&mut decoder)?;
        let from_root = if envelope.incremental {
            Some(decode_committed_root_summary(&mut decoder)?)
        } else {
            None
        };
        let placement_epoch = if envelope.has_placement_epoch {
            Some(decoder.read_u64()?)
        } else {
            None
        };
        if flags & CHANGED_RECORD_STREAM_HAS_TRANSFORM_CONTRACT == 0 {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "stream is missing transform contract",
            });
        }
        let transform_contract = ChangedRecordTransformContract::try_from(decoder.read_u16()?)?;
        let transform_metadata =
            decode_changed_record_typed_transform_metadata(decoder.read_u16()?)?;
        if transform_metadata
            != ChangedRecordTypedTransformMetadata::for_contract(transform_contract)
        {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "typed transform metadata does not match transform contract",
            });
        }
        let root_count = decoder.read_count()?;
        let mut roots = Vec::with_capacity(root_count);
        let mut total_records = 0_u64;
        let mut payload_bytes = 0_u64;
        for _ in 0..root_count {
            let source_root = decode_committed_root_summary(&mut decoder)?;
            let record_count = decoder.read_count()?;
            let mut records = Vec::with_capacity(record_count);
            for _ in 0..record_count {
                let role =
                    ChangedRecordObjectRole::try_from(decoder.read_u16()?).map_err(|_| {
                        FileSystemError::Decode {
                            object: "local filesystem send/receive stream",
                            reason: "unknown changed-record role",
                        }
                    })?;
                if decoder.read_u16()? != 0 {
                    return Err(FileSystemError::Decode {
                        object: "local filesystem send/receive stream",
                        reason: "reserved changed-record field is non-zero",
                    });
                }
                let mut key_bytes = [0_u8; 32];
                key_bytes.copy_from_slice(decoder.read_bytes(32)?);
                let checksum = IntegrityDigest64(decoder.read_u64()?);
                let payload_len = decoder.read_count()?;
                let payload = decoder.read_bytes(payload_len)?.to_vec();
                validate_changed_record_payload(role, &payload)?;
                payload_bytes = payload_bytes.checked_add(payload.len() as u64).ok_or(
                    FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    },
                )?;
                total_records = total_records.saturating_add(1);
                records.push(ChangedObjectRecord {
                    role,
                    object_key: ObjectKey::from_bytes32(key_bytes),
                    checksum,
                    payload,
                });
            }
            roots.push(ChangedRecordRoot {
                source_root,
                records,
            });
        }
        decoder.finish()?;
        let incremental = from_root.is_some();
        Ok(ChangedRecordExport {
            spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version,
            from_root,
            current_root,
            roots,
            total_records,
            payload_bytes,
            production_fsck_required: false,
            incremental,
            placement_epoch,
            transform_contract,
        })
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct ChangedRecordEnvelopeVersion {
        pub(crate) incremental: bool,
        pub(crate) has_placement_epoch: bool,
    }

    fn changed_record_stream_version(incremental: bool, has_placement_epoch: bool) -> u16 {
        match (incremental, has_placement_epoch) {
            (false, false) => 1,
            (true, false) => 2,
            (false, true) => 3,
            (true, true) => 4,
        }
    }

    const CHANGED_RECORD_STREAM_HAS_TRANSFORM_CONTRACT: u16 = 0x0001;

    // The existing transform-contract metadata word carries five independent
    // typed decisions. Zero remains the no-device-transform representation, so
    // transform-disabled stream bytes keep their current shape.
    const CHANGED_RECORD_PLAINTEXT_IDENTITY_REQUIRED: u16 = 1 << 0;
    const CHANGED_RECORD_TRANSFORM_FRAME_IDENTITY_REQUIRED: u16 = 1 << 1;
    const CHANGED_RECORD_TRANSFORM_CHECKSUM_REQUIRED: u16 = 1 << 2;
    const CHANGED_RECORD_RAW_MEDIA_NOT_CONTENT_AUTHORITY: u16 = 1 << 3;
    const CHANGED_RECORD_TRANSFORM_REFUSAL: u16 = 1 << 4;
    pub(crate) const CHANGED_RECORD_TYPED_TRANSFORM_METADATA_MASK: u16 =
        CHANGED_RECORD_PLAINTEXT_IDENTITY_REQUIRED
            | CHANGED_RECORD_TRANSFORM_FRAME_IDENTITY_REQUIRED
            | CHANGED_RECORD_TRANSFORM_CHECKSUM_REQUIRED
            | CHANGED_RECORD_RAW_MEDIA_NOT_CONTENT_AUTHORITY
            | CHANGED_RECORD_TRANSFORM_REFUSAL;

    pub(crate) fn encode_changed_record_typed_transform_metadata(
        metadata: ChangedRecordTypedTransformMetadata,
    ) -> u16 {
        let mut bits = 0_u16;
        if metadata.plaintext_identity
            == ChangedRecordPlaintextIdentity::RequiresTypedMountedContentIdentity
        {
            bits |= CHANGED_RECORD_PLAINTEXT_IDENTITY_REQUIRED;
        }
        if metadata.transform_frame_identity
            == ChangedRecordTransformFrameIdentity::MissingTypedCompressionEncryptionFrameIdentity
        {
            bits |= CHANGED_RECORD_TRANSFORM_FRAME_IDENTITY_REQUIRED;
        }
        if metadata.checksum_layer
            == ChangedRecordChecksumLayer::RequiresTypedMountedTransformChecksum
        {
            bits |= CHANGED_RECORD_TRANSFORM_CHECKSUM_REQUIRED;
        }
        if metadata.stored_frame_contract
            == ChangedRecordStoredFrameContract::RawMediaBytesNotMountedContentAuthority
        {
            bits |= CHANGED_RECORD_RAW_MEDIA_NOT_CONTENT_AUTHORITY;
        }
        if metadata.refusal_state
            == ChangedRecordTransformRefusalState::MissingTypedTransformMetadata
        {
            bits |= CHANGED_RECORD_TRANSFORM_REFUSAL;
        }
        bits
    }

    pub(crate) fn decode_changed_record_typed_transform_metadata(
        bits: u16,
    ) -> Result<ChangedRecordTypedTransformMetadata> {
        if bits & !CHANGED_RECORD_TYPED_TRANSFORM_METADATA_MASK != 0 {
            return Err(FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "reserved typed transform metadata bits are set",
            });
        }

        Ok(ChangedRecordTypedTransformMetadata {
            plaintext_identity: if bits & CHANGED_RECORD_PLAINTEXT_IDENTITY_REQUIRED != 0 {
                ChangedRecordPlaintextIdentity::RequiresTypedMountedContentIdentity
            } else {
                ChangedRecordPlaintextIdentity::StoredFrameBytesAreMountedPlaintext
            },
            transform_frame_identity: if bits & CHANGED_RECORD_TRANSFORM_FRAME_IDENTITY_REQUIRED
                != 0
            {
                ChangedRecordTransformFrameIdentity::MissingTypedCompressionEncryptionFrameIdentity
            } else {
                ChangedRecordTransformFrameIdentity::NotApplicableNoDeviceTransforms
            },
            checksum_layer: if bits & CHANGED_RECORD_TRANSFORM_CHECKSUM_REQUIRED != 0 {
                ChangedRecordChecksumLayer::RequiresTypedMountedTransformChecksum
            } else {
                ChangedRecordChecksumLayer::StoredFrameBytes
            },
            stored_frame_contract: if bits & CHANGED_RECORD_RAW_MEDIA_NOT_CONTENT_AUTHORITY != 0 {
                ChangedRecordStoredFrameContract::RawMediaBytesNotMountedContentAuthority
            } else {
                ChangedRecordStoredFrameContract::StoredFrameNoDeviceTransforms
            },
            refusal_state: if bits & CHANGED_RECORD_TRANSFORM_REFUSAL != 0 {
                ChangedRecordTransformRefusalState::MissingTypedTransformMetadata
            } else {
                ChangedRecordTransformRefusalState::ReplayReady
            },
        })
    }

    pub(crate) fn decode_changed_record_stream_version(
        stream_version: u16,
    ) -> Result<ChangedRecordEnvelopeVersion> {
        let envelope = match stream_version {
            1 => ChangedRecordEnvelopeVersion {
                incremental: false,
                has_placement_epoch: false,
            },
            2 => ChangedRecordEnvelopeVersion {
                incremental: true,
                has_placement_epoch: false,
            },
            3 => ChangedRecordEnvelopeVersion {
                incremental: false,
                has_placement_epoch: true,
            },
            4 => ChangedRecordEnvelopeVersion {
                incremental: true,
                has_placement_epoch: true,
            },
            _ => {
                return Err(FileSystemError::Decode {
                    object: "local filesystem send/receive stream",
                    reason: "unsupported stream version",
                })
            }
        };
        Ok(envelope)
    }

    fn validate_changed_record_payload(
        role: ChangedRecordObjectRole,
        payload: &[u8],
    ) -> Result<()> {
        match role {
            ChangedRecordObjectRole::TransactionManifest => {
                decode_transaction_manifest(payload)?;
            }
            ChangedRecordObjectRole::TransactionSuperblock => {
                decode_superblock(payload)?;
            }
            ChangedRecordObjectRole::TransactionInode => {
                crate::transaction_inodes::decode_object(payload)?;
            }
            ChangedRecordObjectRole::TransactionDirectory => {
                crate::directory_table::validate_root_record(payload)?;
            }
            ChangedRecordObjectRole::DirectoryPage => {
                crate::directory_table::validate_page_record(payload)?;
            }
            ChangedRecordObjectRole::VersionedContent => {
                if payload.starts_with(&CONTENT_MANIFEST_MAGIC)
                    || payload.starts_with(&CONTENT_MANIFEST_SPARSE_MAGIC)
                {
                    decode_content_manifest(payload)?;
                } else {
                    decode_content(payload)?;
                }
            }
            ChangedRecordObjectRole::VersionedContentChunk => {
                if is_dedup_redirect(payload) {
                    decode_dedup_redirect(payload)?;
                } else {
                    decode_content_chunk(payload)?;
                }
            }
            ChangedRecordObjectRole::TransactionSnapshotCatalogEntry => {
                decode_snapshot_record(payload)?;
            }
            ChangedRecordObjectRole::TransactionExtentMap => {
                crate::transaction_extent_map::validate_record(payload).map_err(|error| FileSystemError::Decode {
                    object: "local filesystem send/receive stream",
                    reason: match error {
                        FileSystemError::CorruptState { reason: "transaction extent map has trailing bytes" } => "extent-map changed-record payload has trailing bytes",
                        _ => "extent-map changed-record payload did not decode",
                    },
                })?;
            }
        }
        Ok(())
    }
}

#[cfg(feature = "replication-io")]
pub(crate) use replication_encoding::*;

// ── Polymorphic xattr encode/decode ────────────────────────────────────────

fn encode_xattr_bundle_v1(out: &mut Vec<u8>, xattrs: &BTreeMap<Vec<u8>, Vec<u8>>) {
    out.extend_from_slice(XATTR_BUNDLE_MAGIC);
    let entry_count = xattrs.len() as u16;
    let total_value_bytes: u32 = xattrs.values().map(|v| v.len() as u32).sum();
    push_u16(out, entry_count);
    push_u32(out, total_value_bytes);
    out.push(0); // flags
    out.extend_from_slice(&[0u8; 5]); // reserved
    for (name, value) in xattrs {
        push_u16(out, name.len() as u16);
        push_u32(out, value.len() as u32);
        out.extend_from_slice(name);
        out.extend_from_slice(value);
    }
}

fn decode_xattr_bundle_v1(decoder: &mut Decoder) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let mut magic = [0u8; 4];
    let magic_bytes = decoder.read_bytes(4)?;
    magic.copy_from_slice(magic_bytes);
    if magic != *XATTR_BUNDLE_MAGIC {
        return Err(FileSystemError::Decode {
            object: "XattrBundleV1",
            reason: "magic bytes do not match",
        });
    }
    let entry_count = decoder.read_u16()? as usize;
    let _total_value_bytes = decoder.read_u32()?;
    let _flags = decoder.read_u8()?;
    decoder.read_bytes(5)?; // reserved
    let mut xattrs = BTreeMap::new();
    for _ in 0..entry_count {
        let name_len = decoder.read_u16()? as usize;
        let value_len = decoder.read_u32()? as usize;
        let name = decoder.read_bytes(name_len)?.to_vec();
        let value = decoder.read_bytes(value_len)?.to_vec();
        xattrs.insert(name, value);
    }
    Ok(xattrs)
}

fn encode_xattr_btree_root_v1(
    _out: &mut Vec<u8>,
    _xattrs: &BTreeMap<Vec<u8>, Vec<u8>>,
) -> Result<()> {
    Err(FileSystemError::Unsupported {
        operation: "encode external xattr B-tree root",
        reason: "external xattr B-tree storage is not implemented",
    })
}

fn decode_xattr_btree_root_v1(decoder: &mut Decoder) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let mut magic = [0u8; 4];
    let magic_bytes = decoder.read_bytes(4)?;
    magic.copy_from_slice(magic_bytes);
    if magic != *XATTR_BTREE_ROOT_MAGIC {
        return Err(FileSystemError::Decode {
            object: "XattrBtreeRootV1",
            reason: "magic bytes do not match",
        });
    }
    let entry_count = decoder.read_u64()?;
    let _total_value_bytes = decoder.read_u64()?;
    let root_page_locator = decoder.read_u64()?;
    let _depth = decoder.read_u8()?;
    let _flags = decoder.read_u8()?;
    if decoder.read_bytes(6)?.iter().any(|byte| *byte != 0) {
        return Err(FileSystemError::Decode {
            object: "XattrBtreeRootV1",
            reason: "reserved field is non-zero",
        });
    }
    if root_page_locator == 0 {
        return Err(FileSystemError::Decode {
            object: "XattrBtreeRootV1",
            reason: "external xattr B-tree root locator is zero",
        });
    }
    if entry_count > 0 {
        return Err(FileSystemError::Decode {
            object: "XattrBtreeRootV1",
            reason: "external xattr B-tree page traversal is not implemented",
        });
    }
    Err(FileSystemError::Decode {
        object: "XattrBtreeRootV1",
        reason: "external xattr B-tree storage is not implemented",
    })
}

pub(crate) fn try_encode_inode(inode: &InodeRecord) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_inode_into(inode, &mut out)?;
    Ok(out)
}

/// Encode only this inode, replacing any bytes left by the preceding use.
pub(crate) fn encode_inode_into(inode: &InodeRecord, out: &mut Vec<u8>) -> Result<()> {
    out.clear();
    append_encoded_inode(inode, out)
}

pub(crate) fn append_encoded_inode(inode: &InodeRecord, out: &mut Vec<u8>) -> Result<()> {
    out.extend_from_slice(&INODE_MAGIC);
    push_u16(out, FILESYSTEM_FORMAT_VERSION);
    push_u16(out, u16::from(inode.xattr_storage_kind));
    push_u64(out, inode.inode_id.get());
    push_u64(out, inode.generation.get());
    push_u32(out, inode.kind().as_u32());
    push_u32(out, inode.mode);
    push_u32(out, inode.uid);
    push_u32(out, inode.gid);
    push_u32(out, inode.nlink);
    push_u32(out, u32::from(inode.dir_storage_kind));
    push_u64(out, inode.size);
    push_u64(out, inode.data_version);
    push_u64(out, inode.metadata_version);
    push_u32(out, inode.rdev);
    push_i64(out, inode.posix_time.atime_ns);
    push_i64(out, inode.posix_time.mtime_ns);
    push_i64(out, inode.posix_time.ctime_ns);
    push_i64(out, inode.posix_time.btime_ns);
    match inode.xattr_storage_kind {
        0 => encode_xattr_bundle_v1(out, &inode.xattrs),
        1 => encode_xattr_btree_root_v1(out, &inode.xattrs)?,
        _ => {
            return Err(FileSystemError::Decode {
                object: "local filesystem inode",
                reason: "unknown xattr storage kind",
            })
        }
    }
    push_u64(out, inode.subtree_rev);
    push_u64(out, inode.dir_rev);
    Ok(())
}
pub(crate) fn decode_inode(bytes: &[u8]) -> Result<InodeRecord> {
    let mut decoder = Decoder::new("local filesystem inode", bytes);
    decoder.expect_magic(INODE_MAGIC)?;
    let version = decoder.read_u16()?;
    if !(FORMAT_COMPAT_WINDOW_MIN..=FILESYSTEM_FORMAT_VERSION).contains(&version) {
        return Err(FileSystemError::Decode {
            object: "local filesystem inode",
            reason: "unsupported format version",
        });
    }
    let xattr_raw = decoder.read_u16()?;
    let xattr_storage_kind = (xattr_raw & 0xFF) as u8;
    if xattr_raw & !0xFFu16 != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem inode",
            reason: "reserved bytes in xattr_storage field are non-zero",
        });
    }
    let inode_id = InodeId::new(decoder.read_u64()?);
    let generation = Generation::new(decoder.read_u64()?);
    let kind_raw = decoder.read_u32()?;
    let kind = NodeKind::try_from(kind_raw).map_err(|_| FileSystemError::Decode {
        object: "local filesystem inode",
        reason: "unknown node kind",
    })?;
    let mode = decoder.read_u32()?;
    let uid = decoder.read_u32()?;
    let gid = decoder.read_u32()?;
    let nlink = decoder.read_u32()?;
    let dir_storage_raw = decoder.read_u32()?;
    let dir_storage_kind = (dir_storage_raw & 0xFF) as u8;
    if dir_storage_raw & !0xFFu32 != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem inode",
            reason: "reserved bytes in dir_storage field are non-zero",
        });
    }
    let size = decoder.read_u64()?;
    let data_version = decoder.read_u64()?;
    let metadata_version = decoder.read_u64()?;
    let rdev = if version >= 4 { decoder.read_u32()? } else { 0 };
    // Versions before 5 did not store explicit POSIX timestamps and
    // attempted to derive them from storage versions/generations.  That
    // authority shortcut has been removed; reject the old format.
    if version < 5 {
        return Err(FileSystemError::Decode {
            object: "local filesystem inode",
            reason: "format version below 5 lacks explicit POSIX timestamps; re-create with current format",
        });
    }
    let posix_time = PosixTimeRecord::new(
        decoder.read_i64()?,
        decoder.read_i64()?,
        decoder.read_i64()?,
        decoder.read_i64()?,
    );
    let xattrs = match xattr_storage_kind {
        0 => {
            // Try new bundle format first (magic XATB), fall back to old count-based format
            if decoder.bytes.len() - decoder.offset >= 4
                && &decoder.bytes[decoder.offset..decoder.offset + 4] == XATTR_BUNDLE_MAGIC
            {
                decode_xattr_bundle_v1(&mut decoder)?
            } else {
                decode_xattrs(&mut decoder)?
            }
        }
        1 => decode_xattr_btree_root_v1(&mut decoder)?,
        _ => {
            return Err(FileSystemError::Decode {
                object: "local filesystem inode",
                reason: "unknown xattr storage kind",
            })
        }
    };
    // Backward-compatible tail extension: if at least 16 bytes remain after
    // the xattrs block, read subtree_rev and dir_rev.  Records written by
    // FILESYSTEM_FORMAT_VERSION 6 before this extension have no tail bytes,
    // so both counters default to 0 (which is correct: they will be advanced
    // on the next mount first mutation).
    let (subtree_rev, dir_rev) = if decoder.remaining() >= 16 {
        (
            decoder.read_u64().unwrap_or(0),
            decoder.read_u64().unwrap_or(0),
        )
    } else {
        (0, 0)
    };
    Ok(InodeRecord {
        inode_id,
        generation,
        facets: kind.to_facets(),
        mode,
        uid,
        gid,
        nlink,
        size,
        data_version,
        metadata_version,
        posix_time,
        xattrs,
        dir_storage_kind,
        xattr_storage_kind,
        subtree_rev,
        dir_rev,
        rdev,
    })
}

fn decode_xattrs(decoder: &mut Decoder) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let count = decoder.read_u32()? as usize;
    let mut xattrs = BTreeMap::new();
    for _ in 0..count {
        let name_len = decoder.read_u32()? as usize;
        let value_len = decoder.read_u32()? as usize;
        let name = decoder.read_bytes(name_len)?.to_vec();
        let value = decoder.read_bytes(value_len)?.to_vec();
        xattrs.insert(name, value);
    }
    Ok(xattrs)
}

/// Split inline content bytes into body and optional checksum.
///
/// If the encoding version in the header is >= 1, the last 8 bytes are a
/// checksum covering all preceding bytes.
pub(crate) fn split_inline_checksum(bytes: &[u8]) -> Result<(&[u8], Option<IntegrityDigest64>)> {
    // Need at least 12 bytes to inspect the encoding version:
    // 8 (magic) + 2 (format version) + 2 (encoding version)
    if bytes.len() < 12 {
        return Ok((bytes, None));
    }
    let encoding_version = u16::from_le_bytes([bytes[10], bytes[11]]);
    if encoding_version == 0 {
        return Ok((bytes, None));
    }
    if bytes.len() < 20 {
        return Err(FileSystemError::Decode {
            object: "local filesystem content",
            reason: "record too short for checksum suffix",
        });
    }
    let split = bytes.len() - 8;
    let body = &bytes[..split];
    let checksum_raw: [u8; 8] = bytes[split..]
        .try_into()
        .map_err(|_| FileSystemError::Decode {
            object: "local filesystem content",
            reason: "checksum suffix is the wrong length",
        })?;
    let checksum = IntegrityDigest64(u64::from_le_bytes(checksum_raw));
    Ok((body, Some(checksum)))
}

pub(crate) fn encode_content(inode: &InodeRecord, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&CONTENT_MAGIC);
    push_u16(&mut out, FILESYSTEM_FORMAT_VERSION);
    push_u16(&mut out, CONTENT_INLINE_CHECKSUM_ENCODING_VERSION);
    push_u64(&mut out, inode.inode_id.get());
    push_u64(&mut out, inode.data_version);
    push_u64(&mut out, bytes.len() as u64);
    out.extend_from_slice(bytes);
    let checksum = checksum64(&out);
    push_u64(&mut out, checksum.get());
    out
}

pub(crate) fn decode_content(bytes: &[u8]) -> Result<ContentObject> {
    let (body, stored_checksum) = split_inline_checksum(bytes)?;
    let mut decoder = Decoder::new("local filesystem content", body);
    decoder.expect_magic(CONTENT_MAGIC)?;
    let version = decoder.read_u16()?;
    if version != FILESYSTEM_FORMAT_VERSION {
        return Err(FileSystemError::Decode {
            object: "local filesystem content",
            reason: "unsupported format version",
        });
    }
    let encoding_version = decoder.read_u16()?;
    if encoding_version > CONTENT_INLINE_CHECKSUM_ENCODING_VERSION {
        return Err(FileSystemError::Decode {
            object: "local filesystem content",
            reason: "unsupported content encoding version",
        });
    }
    if encoding_version == 0 && stored_checksum.is_some() {
        return Err(FileSystemError::Decode {
            object: "local filesystem content",
            reason: "checksum present but encoding version is 0",
        });
    }
    let inode_id = InodeId::new(decoder.read_u64()?);
    let data_version = decoder.read_u64()?;
    let len = decoder.read_count()?;
    let payload = decoder.read_bytes(len)?.to_vec();
    decoder.finish()?;
    if let Some(expected) = stored_checksum {
        let actual = checksum64(body);
        if actual != expected {
            return Err(FileSystemError::CorruptState {
                reason: "inline content checksum does not match",
            });
        }
    }
    Ok(ContentObject {
        inode_id,
        data_version,
        bytes: payload,
    })
}

pub(crate) fn encode_content_manifest(manifest: &ContentManifestObject) -> Vec<u8> {
    encode_content_manifest_impl(manifest, false)
}

pub(crate) fn encode_content_manifest_sparse(manifest: &ContentManifestObject) -> Vec<u8> {
    encode_content_manifest_impl(manifest, true)
}

pub(super) const MANIFEST_ENTRY_WIRE_BYTES: u64 = 4 * 8 + 2 * 4;
pub(super) fn manifest_wire_len(entries: u64) -> Option<u64> {
    entries
        .checked_mul(MANIFEST_ENTRY_WIRE_BYTES)?
        .checked_add(8 + 2 * 2 + 4 * 8 + 2 * 4)
}

fn encode_content_manifest_impl(manifest: &ContentManifestObject, sparse: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if sparse {
        out.extend_from_slice(&CONTENT_MANIFEST_SPARSE_MAGIC);
    } else {
        out.extend_from_slice(&CONTENT_MANIFEST_MAGIC);
    }
    push_u16(&mut out, FILESYSTEM_FORMAT_VERSION);
    push_u16(&mut out, if sparse { 1 } else { 0 });
    push_u64(&mut out, manifest.inode_id.get());
    push_u64(&mut out, manifest.data_version);
    push_u64(&mut out, manifest.file_size);
    push_u32(&mut out, manifest.chunk_size);
    push_u32(&mut out, 0);
    // Format v6: each chunk entry carries a placement receipt generation
    // for durable pool placement authority.
    push_u64(&mut out, manifest.chunks.len() as u64);
    for chunk in &manifest.chunks {
        push_u64(&mut out, chunk.chunk_index);
        push_u64(&mut out, chunk.data_version);
        push_u32(&mut out, chunk.len);
        push_u32(&mut out, 0);
        push_u64(&mut out, chunk.checksum.get());
        push_u64(&mut out, chunk.placement_receipt_generation);
    }
    out
}

pub(crate) fn decode_manifest_header(
    bytes: &[u8],
) -> Result<(Decoder<'_>, ContentManifestObject, usize)> {
    let mut decoder = Decoder::new("local filesystem content manifest", bytes);
    let sparse = if bytes.len() >= 8 && bytes[0..8] == CONTENT_MANIFEST_SPARSE_MAGIC {
        decoder.expect_magic(CONTENT_MANIFEST_SPARSE_MAGIC)?;
        true
    } else {
        decoder.expect_magic(CONTENT_MANIFEST_MAGIC)?;
        false
    };
    let version = decoder.read_u16()?;
    if version != FILESYSTEM_FORMAT_VERSION {
        return Err(FileSystemError::Decode {
            object: "local filesystem content manifest",
            reason: "unsupported format version",
        });
    }
    let _sparse_flag = decoder.read_u16()?;
    if !sparse && _sparse_flag != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem content manifest",
            reason: "reserved field is non-zero",
        });
    }
    let inode_id = InodeId::new(decoder.read_u64()?);
    let data_version = decoder.read_u64()?;
    let file_size = decoder.read_u64()?;
    let chunk_size = decoder.read_u32()?;
    if decoder.read_u32()? != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem content manifest",
            reason: "reserved chunk-size field is non-zero",
        });
    }
    // A row always contains its receipt field, including an explicit zero
    // for a hole. Check the entire frame before allocating or projecting it.
    let count = decoder.read_count()?;
    if count.checked_mul(MANIFEST_ENTRY_WIRE_BYTES as usize) != Some(decoder.remaining()) {
        return Err(FileSystemError::Decode {
            object: "local filesystem content manifest",
            reason: "chunk count does not match manifest row bytes",
        });
    }
    if count > file_size as usize {
        return Err(FileSystemError::Decode {
            object: "local filesystem content manifest",
            reason: "chunk count exceeds file size",
        });
    }
    let manifest = ContentManifestObject {
        inode_id,
        data_version,
        file_size,
        chunk_size,
        chunks: Vec::new(),
    };
    Ok((decoder, manifest, count))
}

pub(crate) fn decode_manifest_row(decoder: &mut Decoder<'_>) -> Result<ContentChunkRef> {
    let chunk_index = decoder.read_u64()?;
    let chunk_data_version = decoder.read_u64()?;
    let len = decoder.read_u32()?;
    if decoder.read_u32()? != 0 {
        return Err(FileSystemError::Decode {
            object: "local filesystem content manifest",
            reason: "reserved chunk entry field is non-zero",
        });
    }
    let checksum = IntegrityDigest64(decoder.read_u64()?);
    let placement_receipt_generation = decoder.read_u64()?;
    Ok(ContentChunkRef {
        chunk_index,
        data_version: chunk_data_version,
        len,
        checksum,
        placement_receipt_generation,
    })
}

pub(crate) fn decode_content_manifest(bytes: &[u8]) -> Result<ContentManifestObject> {
    let (mut decoder, mut manifest, count) = decode_manifest_header(bytes)?;
    manifest.chunks.reserve_exact(count);
    for _ in 0..count {
        manifest.chunks.push(decode_manifest_row(&mut decoder)?);
    }
    decoder.finish()?;
    Ok(manifest)
}

const CONTENT_CHUNK_HEADER_LEN: usize = CONTENT_CHUNK_MAGIC.len() + 2 * 2 + 4 * 8;

/// Maximum encoded length: compression is only selected if smaller.
pub(super) fn chunk_wire_len(payload: u64) -> u64 {
    payload + CONTENT_CHUNK_HEADER_LEN as u64
}

pub(crate) fn encode_content_chunk(
    inode: &InodeRecord,
    chunk_index: u64,
    bytes: &[u8],
    policy: &ContentCompressionPolicy,
) -> Result<Vec<u8>> {
    prepare_chunk_payload(bytes, policy).map(|payload| {
        payload.bind(inode.inode_id, inode.data_version, chunk_index)
    })
}

/// Codec output has no inode, allocation, or publication identity.
/// Keep plain bytes borrowed so binding needs only the final frame copy.
struct PreparedChunkPayload<'a> {
    algorithm: ContentCompressionAlgorithm,
    stored: Cow<'a, [u8]>,
}

impl PreparedChunkPayload<'_> {
    fn bind(self, inode: InodeId, data_version: u64, chunk_index: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(CONTENT_CHUNK_HEADER_LEN + self.stored.len());
        out.extend_from_slice(&CONTENT_CHUNK_MAGIC);
        push_u16(&mut out, FILESYSTEM_FORMAT_VERSION);
        push_u16(&mut out, self.algorithm.as_u16());
        push_u64(&mut out, inode.get());
        push_u64(&mut out, data_version);
        push_u64(&mut out, chunk_index);
        push_u64(&mut out, self.stored.len() as u64);
        out.extend_from_slice(&self.stored);
        out
    }
}

fn prepare_chunk_payload<'a>(
    bytes: &'a [u8],
    policy: &ContentCompressionPolicy,
) -> Result<PreparedChunkPayload<'a>> {
    policy
        .validate()
        .map_err(|reason| FileSystemError::Unsupported {
            operation: "encode content with invalid compression policy",
            reason,
        })?;

    // Only an accepted compressed result needs a separate owned payload.
    let (algorithm, stored): (_, Cow<'_, [u8]>) = match policy.algorithm {
        ContentCompressionAlgorithm::None => {
            (ContentCompressionAlgorithm::None, Cow::Borrowed(bytes))
        }
        ContentCompressionAlgorithm::Zstd => {
            #[cfg(not(feature = "data-policy"))]
            return Err(FileSystemError::Unsupported {
                operation: "encode zstd-compressed content",
                reason: "zstd content encoding requires the data-policy feature",
            });
            #[cfg(feature = "data-policy")]
            if bytes.len() >= policy.min_savings_bytes {
                match zstd::encode_all(bytes, policy.level) {
                    Ok(compressed) if compressed.len() + policy.min_savings_bytes < bytes.len() => {
                        (ContentCompressionAlgorithm::Zstd, Cow::Owned(compressed))
                    }
                    _ => (ContentCompressionAlgorithm::None, Cow::Borrowed(bytes)),
                }
            } else {
                (ContentCompressionAlgorithm::None, Cow::Borrowed(bytes))
            }
        }
        ContentCompressionAlgorithm::Lz4 => {
            #[cfg(not(feature = "data-policy"))]
            return Err(FileSystemError::Unsupported {
                operation: "encode lz4-compressed content",
                reason: "lz4 content encoding requires the data-policy feature",
            });
            #[cfg(feature = "data-policy")]
            if bytes.len() >= policy.min_savings_bytes {
                // lz4_flex compress_prepend_size embeds the original size in the
                // compressed output; decompress_size_prepended recovers it.
                let compressed = lz4_flex::block::compress_prepend_size(bytes);
                if compressed.len() + policy.min_savings_bytes < bytes.len() {
                    (ContentCompressionAlgorithm::Lz4, Cow::Owned(compressed))
                } else {
                    (ContentCompressionAlgorithm::None, Cow::Borrowed(bytes))
                }
            } else {
                (ContentCompressionAlgorithm::None, Cow::Borrowed(bytes))
            }
        }
    };

    Ok(PreparedChunkPayload { algorithm, stored })
}

pub(crate) struct ContentChunkFrame<'a> {
    pub(crate) inode_id: InodeId,
    pub(crate) data_version: u64,
    pub(crate) chunk_index: u64,
    pub(crate) algorithm: ContentCompressionAlgorithm,
    pub(crate) payload: &'a [u8],
}

pub(crate) fn decode_content_chunk_frame(bytes: &[u8]) -> Result<ContentChunkFrame<'_>> {
    let mut decoder = Decoder::new("local filesystem content chunk", bytes);
    decoder.expect_magic(CONTENT_CHUNK_MAGIC)?;
    let version = decoder.read_u16()?;
    if version != FILESYSTEM_FORMAT_VERSION {
        return Err(FileSystemError::Decode {
            object: "local filesystem content chunk",
            reason: "unsupported format version",
        });
    }
    let algorithm_raw = decoder.read_u16()?;
    let algorithm =
        ContentCompressionAlgorithm::from_u16(algorithm_raw).ok_or(FileSystemError::Decode {
            object: "local filesystem content chunk",
            reason: "unknown compression algorithm",
        })?;
    let inode_id = InodeId::new(decoder.read_u64()?);
    let data_version = decoder.read_u64()?;
    let chunk_index = decoder.read_u64()?;
    let stored_len = decoder.read_count()?;
    let payload = decoder.read_bytes(stored_len)?;
    decoder.finish()?;
    Ok(ContentChunkFrame { inode_id, data_version, chunk_index, algorithm, payload })
}

pub(crate) fn decode_content_chunk(bytes: &[u8]) -> Result<ContentChunkObject> {
    decode_content_chunk_frame(bytes)?.into_chunk(None)
}

#[cfg(any(test, feature = "replication-io"))]
pub(crate) fn decode_content_chunk_exact(
    bytes: &[u8],
    expected_len: u32,
) -> Result<ContentChunkObject> {
    decode_content_chunk_frame(bytes)?.decode_exact(expected_len)
}

impl ContentChunkFrame<'_> {
    /// The manifest, not the encoded frame, sets the output allocation.
    pub(crate) fn decode_exact(self, expected_len: u32) -> Result<ContentChunkObject> {
        self.into_chunk(Some(expected_len))
    }

    fn into_chunk(self, expected: Option<u32>) -> Result<ContentChunkObject> {
        let bytes = decode_chunk_payload(self.algorithm, self.payload, expected)?;
        Ok(ContentChunkObject {
            inode_id: self.inode_id,
            data_version: self.data_version,
            chunk_index: self.chunk_index,
            bytes,
        })
    }
}

// The codec needs only the algorithm, payload and caller's output bound.
fn decode_chunk_payload(
    algorithm: ContentCompressionAlgorithm,
    payload: &[u8],
    expected: Option<u32>,
) -> Result<Vec<u8>> {
    let mismatch = || FileSystemError::CorruptState {
        reason: "decoded content chunk length does not match manifest",
    };
    let result_bytes = match algorithm {
        ContentCompressionAlgorithm::None => {
            if expected.is_some_and(|len| payload.len() != len as usize) {
                return Err(mismatch());
            }
            payload.to_vec()
        }
        ContentCompressionAlgorithm::Zstd => {
            #[cfg(not(feature = "data-policy"))]
            return Err(FileSystemError::Unsupported {
                operation: "decode zstd-compressed content",
                reason: "zstd content decoding requires the data-policy feature",
            });
            #[cfg(feature = "data-policy")]
            {
                let failure = |_| FileSystemError::CorruptState {
                    reason: "zstd decompression of content chunk payload failed",
                };
                if let Some(len) = expected {
                    decode_zstd_exact(payload, len as usize)?
                } else {
                    zstd::decode_all(payload).map_err(failure)?
                }
            }
        }
        ContentCompressionAlgorithm::Lz4 => {
            #[cfg(not(feature = "data-policy"))]
            return Err(FileSystemError::Unsupported {
                operation: "decode lz4-compressed content",
                reason: "lz4 content decoding requires the data-policy feature",
            });
            #[cfg(feature = "data-policy")]
            {
                let failure = |_| FileSystemError::CorruptState {
                    reason: "lz4 decompression of content chunk payload failed",
                };
                if let Some(len) = expected {
                    let Some((declared, block)) = payload.split_at_checked(4) else {
                        return Err(mismatch());
                    };
                    if declared != len.to_le_bytes() {
                        return Err(mismatch());
                    }
                    let mut out = vec![0; len as usize];
                    let decoded = lz4_flex::block::decompress_into(block, &mut out).map_err(failure)?;
                    if decoded != out.len() {
                        return Err(mismatch());
                    }
                    out
                } else {
                    lz4_flex::block::decompress_size_prepended(payload).map_err(failure)?
                }
            }
        }
    };

    Ok(result_bytes)
}

#[cfg(feature = "data-policy")]
fn decode_zstd_exact(payload: &[u8], len: usize) -> Result<Vec<u8>> {
    use zstd::zstd_safe::{DCtx, DParameter, InBuffer, OutBuffer};

    let corrupt = || FileSystemError::CorruptState {
        reason: "zstd decompression of content chunk payload failed",
    };
    let mut context = DCtx::try_create().ok_or_else(corrupt)?;
    // Keep the streaming decoder's frame checks, but use the final output
    // as history. Do not change the slice or rewind its cursor mid-stream.
    context
        .set_parameter(DParameter::StableOutBuffer(true))
        .map_err(|_| corrupt())?;
    let mut bytes = vec![0; len];
    let mut input = InBuffer { src: payload, pos: 0 };
    let mut output = OutBuffer::around(bytes.as_mut_slice());
    loop {
        let before = (input.pos, output.pos());
        let remaining = context
            .decompress_stream(&mut output, &mut input)
            .map_err(|_| corrupt())?;
        if remaining == 0 && input.pos == payload.len() {
            break;
        }
        if before == (input.pos, output.pos()) {
            return Err(corrupt());
        }
    }
    if output.pos() != len {
        return Err(FileSystemError::CorruptState {
            reason: "decoded content chunk length does not match manifest",
        });
    }
    Ok(bytes)
}

pub(crate) struct Decoder<'a> {
    pub(crate) object: &'static str,
    pub(crate) bytes: &'a [u8],
    pub(crate) offset: usize,
}

impl<'a> Decoder<'a> {
    pub(crate) fn new(object: &'static str, bytes: &'a [u8]) -> Self {
        Self {
            object,
            bytes,
            offset: 0,
        }
    }

    pub(crate) fn expect_magic(&mut self, magic: [u8; 8]) -> Result<()> {
        let actual = self.read_bytes(8)?;
        if actual != &magic[..] {
            return Err(FileSystemError::Decode {
                object: self.object,
                reason: "magic bytes do not match",
            });
        }
        Ok(())
    }

    /// Peek ahead without advancing the offset: returns true if the next 8 bytes match magic.
    pub(crate) fn try_peek_magic(&self, magic: [u8; 8]) -> bool {
        let end = match self.offset.checked_add(8) {
            Some(e) => e,
            None => return false,
        };
        if end > self.bytes.len() {
            return false;
        }
        self.bytes[self.offset..end] == magic[..]
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8> {
        let bytes = self.read_bytes(1)?;
        Ok(bytes[0])
    }

    pub(crate) fn read_u16(&mut self) -> Result<u16> {
        let bytes = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    pub(crate) fn read_u32(&mut self) -> Result<u32> {
        let bytes = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub(crate) fn read_u64(&mut self) -> Result<u64> {
        let bytes = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    pub(crate) fn read_i64(&mut self) -> Result<i64> {
        let bytes = self.read_bytes(8)?;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    pub(crate) fn read_count(&mut self) -> Result<usize> {
        let value = self.read_u64()?;
        usize::try_from(value).map_err(|_| FileSystemError::Decode {
            object: self.object,
            reason: "count does not fit in usize",
        })
    }

    /// Read a count value with an explicit upper bound, preventing OOM from
    /// malicious or corrupt count fields that would cause oversized allocations.
    pub(crate) fn read_count_bounded(&mut self, max: usize) -> Result<usize> {
        let count = self.read_count()?;
        if count > max {
            return Err(FileSystemError::Decode {
                object: self.object,
                reason: "count exceeds maximum allowed value",
            });
        }
        Ok(count)
    }

    pub(crate) fn read_name_len(&mut self) -> Result<usize> {
        let value = self.read_u32()?;
        let len = usize::try_from(value).map_err(|_| FileSystemError::Decode {
            object: self.object,
            reason: "name length does not fit in usize",
        })?;
        if len == 0 || len > MAX_NAME_BYTES {
            return Err(FileSystemError::Decode {
                object: self.object,
                reason: "directory entry name length is invalid",
            });
        }
        Ok(len)
    }

    pub(crate) fn read_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(FileSystemError::Decode {
                object: self.object,
                reason: "offset overflow",
            })?;
        if end > self.bytes.len() {
            return Err(FileSystemError::Decode {
                object: self.object,
                reason: "record ended early",
            });
        }
        let slice = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(slice)
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    pub(crate) fn finish(&self) -> Result<()> {
        if self.offset != self.bytes.len() {
            return Err(FileSystemError::Decode {
                object: self.object,
                reason: "trailing bytes after record",
            });
        }
        Ok(())
    }
}

pub(crate) fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn push_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(crate) fn compute_content_fingerprint(
    uncompressed_bytes: &[u8],
) -> crate::types::ContentFingerprint {
    let mut hasher = blake3::Hasher::new();
    hasher.update(crate::constants::CONTENT_DEDUP_FINGERPRINT_DOMAIN);
    hasher.update(&(uncompressed_bytes.len() as u64).to_le_bytes());
    hasher.update(uncompressed_bytes);
    crate::types::ContentFingerprint::from_bytes32(hasher.finalize().into())
}

pub(crate) fn is_dedup_redirect(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes[..8] == crate::constants::CONTENT_DEDUP_MAGIC_BYTES
}

pub(crate) fn encode_dedup_redirect(canonical_key: ObjectKey) -> Vec<u8> {
    use crate::encoding::push_u16;
    let mut out = Vec::with_capacity(crate::constants::CONTENT_DEDUP_REDIRECT_RECORD_BYTES);
    out.extend_from_slice(&crate::constants::CONTENT_DEDUP_MAGIC_BYTES);
    push_u16(
        &mut out,
        crate::constants::CONTENT_DEDUP_REDIRECT_FORMAT_VERSION,
    );
    push_u16(&mut out, 0); // reserved
    out.extend_from_slice(&canonical_key.as_bytes32());
    out
}

// encoding.rs imports above need ObjectKey and Decoder
pub(crate) fn decode_dedup_redirect(bytes: &[u8]) -> crate::Result<ObjectKey> {
    use crate::encoding::Decoder;
    let mut decoder = Decoder::new("content dedup redirect", bytes);
    decoder.expect_magic(crate::constants::CONTENT_DEDUP_MAGIC_BYTES)?;
    let version = decoder.read_u16()?;
    if version != crate::constants::CONTENT_DEDUP_REDIRECT_FORMAT_VERSION {
        return Err(crate::FileSystemError::Decode {
            object: "content dedup redirect",
            reason: "unsupported redirect format version",
        });
    }
    if decoder.read_u16()? != 0 {
        return Err(crate::FileSystemError::Decode {
            object: "content dedup redirect",
            reason: "reserved field is non-zero",
        });
    }
    let mut key_bytes = [0_u8; 32];
    key_bytes.copy_from_slice(decoder.read_bytes(32)?);
    decoder.finish()?;
    Ok(ObjectKey::from_bytes32(key_bytes))
}
// ── Conflict inventory types for receive merge planner (§1 taxonomy) ────────

#[allow(dead_code)]
/// Top-level conflict axis defined by the receive merge planner design §1.
#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize, serde::Deserialize,
)]
pub enum ConflictClass {
    /// Inode identity conflict (§1.1): same inode_id, different record fields.
    InodeIdentity = 1,
    /// Directory entry conflict (§1.2): per-directory child-namespace divergences.
    DirectoryEntry = 2,
    /// Extent map conflict (§1.3): per-inode byte-range layout divergences.
    ExtentMap = 3,
    /// Snapshot catalog conflict (§1.4): name/root/hold divergences.
    SnapshotCatalog = 4,
    /// Generation ordering conflict (§1.5): txg/generation sequence divergences.
    GenerationOrdering = 5,
}

/// Divergence sub-classification for inode identity conflicts (§1.1).
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code, clippy::enum_variant_names)]
pub enum InodeIdentityDivergence {
    /// Different file type (InodeRecord::kind mismatch).
    DifferentFileType,
    /// Different content identity (content_manifest_id, extent layout, or checksum root).
    DifferentContentIdentity,
    /// Different permissions, uid, gid, or ACL fields.
    DifferentPermissionsOwnership,
    /// Different size with same content identity.
    DifferentSize,
}

/// Divergence sub-classification for directory entry conflicts (§1.2).
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub enum DirectoryEntryDivergence {
    /// Child entry present in one namespace, absent in the other.
    ChildAddedOneSideOnly { present_in_stream: bool },
    /// Entry absent in one namespace, present in the other.
    ChildDeletedOneSideOnly { present_in_stream: bool },
    /// Same entry name maps to different inode_id on each side.
    SameNameDifferentInode,
    /// Both sides agree on the entry→inode mapping but the inode itself diverged.
    SameNameSameInodeButInodeDiverged,
    /// Same entries, different order (usually not a correctness conflict).
    DirectoryEntryReordering,
}

/// Divergence sub-classification for extent map conflicts (§1.3).
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub enum ExtentMapDivergence {
    /// Same logical offset, different content chunk identity.
    ContentChunkReplaced,
    /// Different Extent shape (offset, length, content ref).
    ExtentBoundariesDiffer,
    /// One side has a hole at an offset, the other has data.
    HoleVsData,
    /// Same content, different physical block locations.
    AllocationOnlyDifference,
}

/// Divergence sub-classification for snapshot catalog conflicts (§1.4).
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub enum SnapshotCatalogDivergence {
    /// Same snapshot name maps to different committed-root digests.
    SameNameDifferentRoot,
    /// Side A has snapshots side B does not, or vice versa.
    DifferentNameSets { present_in_stream: bool },
    /// Clone origin or promotion state differs.
    CloneLineageDivergence,
    /// Different hold sets or lifecycle pin state for the same snapshot.
    HoldPinDivergence,
    /// Side A deleted a snapshot, side B still has it.
    CatalogEntryLifespan { present_in_stream: bool },
}

/// Divergence sub-classification for generation ordering conflicts (§1.5).
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub enum GenerationOrderingDivergence {
    /// Both pools accepted writes after divergence; no shared post-ancestor txg.
    IndependentTxgAdvance,
    /// A txg exists on both sides but commits different objects.
    SameTxgDifferentContent,
    /// The txg sequence has gaps relative to the other side's sequence.
    MissingTxgStride,
}

/// Unified divergence wrapper carrying the axis-specific subclass.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub enum ConflictDivergence {
    InodeIdentity(InodeIdentityDivergence),
    DirectoryEntry(DirectoryEntryDivergence),
    ExtentMap(ExtentMapDivergence),
    SnapshotCatalog(SnapshotCatalogDivergence),
    GenerationOrdering(GenerationOrderingDivergence),
}

/// A single named entry in the conflict inventory.
///
/// Each entry names the conflict class, the object identity on each side,
/// and the specific divergence kind.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub struct ConflictEntry {
    /// The conflict axis this entry belongs to.
    pub class: ConflictClass,
    /// Axis-specific divergence classification.
    pub divergence: ConflictDivergence,
    /// Human-readable identity of the object on the stream side.
    pub stream_identity: String,
    /// Human-readable identity of the object on the target side.
    pub target_identity: String,
    /// Transaction-group id of the last change on the stream side, if known.
    ///
    /// Used by merge-latest policy for per-object txg comparison.
    pub stream_txg: Option<u64>,
    /// Transaction-group id of the last change on the target side, if known.
    ///
    /// Used by merge-latest policy for per-object txg comparison.
    pub target_txg: Option<u64>,
    /// Object key of the stream-side object, when known.
    ///
    /// Populated by the conflict inventory builder so the receive execution
    /// path can map per-object decisions (keep-local, keep-remote) to
    /// concrete objects in the stream.
    #[serde(default)]
    pub stream_object_key: Option<ObjectKey>,
    /// Object key of the target-side object, when known.
    #[serde(default)]
    pub target_object_key: Option<ObjectKey>,
}

/// Machine-readable conflict inventory produced by the merge planner.
///
/// Classifies every divergent object into the five-axis taxonomy defined
/// by `docs/RECEIVE_MERGE_PLANNER_DESIGN.md` §1.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub struct ConflictInventory {
    /// Identity of the common ancestor transaction group.
    pub common_ancestor_transaction_id: u64,
    /// Identity of the common ancestor generation.
    pub common_ancestor_generation: u64,
    /// All classified conflict entries across all five axes.
    pub entries: Vec<ConflictEntry>,
}

#[allow(dead_code)]
impl ConflictInventory {
    /// Create an empty inventory anchored at the given common-ancestor identity.
    #[must_use]
    pub fn empty(ancestor_transaction_id: u64, ancestor_generation: u64) -> Self {
        Self {
            common_ancestor_transaction_id: ancestor_transaction_id,
            common_ancestor_generation: ancestor_generation,
            entries: Vec::new(),
        }
    }

    /// True when no conflicts were found.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of conflict entries in the inventory.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Serialize this inventory to a stable JSON string.
    ///
    /// The output is a machine-readable, line-oriented JSON document suitable
    /// for saving to disk, operator inspection, and `tidefsctl merge resolve`.
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }

    /// Deserialize a conflict inventory from a JSON string previously produced
    /// by [`to_json`](Self::to_json).
    ///
    /// Returns an error if the JSON is malformed, missing required fields, or
    /// contains unknown variant tags.
    pub fn from_json(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }

    /// Serialize this inventory as compact (single-line) JSON.
    pub fn to_json_compact(&self) -> serde_json::Result<String> {
        serde_json::to_string(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_positions_preserve_wire_order_and_reject_duplicate_keys() {
        let entry = |name: &[u8], role, checksum| TransactionManifestEntry {
            role,
            object_key: ObjectKey::from_name(name),
            checksum: IntegrityDigest64(checksum),
        };
        let mut rows = vec![
            entry(
                b"owner",
                TransactionManifestObjectRole::TransactionInode,
                17,
            ),
            entry(
                b"content",
                TransactionManifestObjectRole::VersionedContent,
                23,
            ),
            entry(
                b"chunk",
                TransactionManifestObjectRole::VersionedContentChunk,
                42,
            ),
        ];
        rows.sort_by(|left, right| right.object_key.cmp(&left.object_key));
        let mut manifest = TransactionManifestRecord {
            transaction_id: 8,
            generation: 3,
            entries: rows,
        };
        let bytes = encode_transaction_manifest(&manifest);
        let indexed = decode_indexed_transaction_manifest(&bytes).unwrap();
        assert_eq!(indexed.manifest(), &manifest);
        assert_eq!(decode_transaction_manifest(&bytes).unwrap(), manifest);
        for (pos, row) in manifest.entries.iter().enumerate() {
            assert_eq!(indexed.position(row.object_key), Some(pos));
            assert_eq!(indexed.entry(row.object_key), Some(row));
        }
        assert!(indexed
            .entry(ObjectKey::from_name(b"not in manifest"))
            .is_none());

        let mut duplicate = manifest.entries[0].clone();
        duplicate.role = TransactionManifestObjectRole::TransactionDirectory;
        duplicate.checksum = IntegrityDigest64(91);
        manifest.entries.push(duplicate);
        let bytes = encode_transaction_manifest(&manifest);
        assert!(matches!(
            decode_indexed_transaction_manifest(&bytes),
            Err(FileSystemError::Decode {
                reason: "duplicate manifest object key",
                ..
            })
        ));
    }

    fn expected_chunk_frame(
        inode: &InodeRecord,
        index: u64,
        algorithm: u16,
        bytes: &[u8],
    ) -> Vec<u8> {
        [
            &b"VFSCHNK1"[..],
            &6_u16.to_le_bytes(),
            &algorithm.to_le_bytes(),
            &inode.inode_id.get().to_le_bytes(),
            &inode.data_version.to_le_bytes(),
            &index.to_le_bytes(),
            &(bytes.len() as u64).to_le_bytes(),
            bytes,
        ]
        .concat()
    }

    #[test]
    fn chunk_frame_plain_bytes_match_the_wire_format() {
        let mut inode = sample_file_inode(0, BTreeMap::new());
        inode.data_version = 0x0102_0304_0506_0708;
        let bytes = vec![0xBC; 128 * 1024 + 29];
        for input in [&[][..], &bytes[..1], &bytes[..]] {
            let frame =
                encode_content_chunk(&inode, 257, input, &ContentCompressionPolicy::default())
                    .unwrap();
            assert_eq!(frame, expected_chunk_frame(&inode, 257, 0, input));
            assert_eq!(chunk_wire_len(input.len() as u64), frame.len() as u64);
        }
    }

    #[test]
    fn chunk_frame_binding_uses_the_selected_identity_and_borrows_plain_bytes() {
        let bytes = b"detached chunk payload";
        let policy = ContentCompressionPolicy::default();
        let mut inode = sample_file_inode(0, BTreeMap::new());
        for (id, version, index) in [(12, 4, 1), (93, 7, 42)] {
            let payload = prepare_chunk_payload(bytes, &policy).unwrap();
            assert!(matches!(&payload.stored, Cow::Borrowed(input) if input.as_ptr() == bytes.as_ptr()));
            inode.inode_id = InodeId::new(id);
            inode.data_version = version;
            assert_eq!(
                payload.bind(inode.inode_id, version, index),
                expected_chunk_frame(&inode, index, 0, bytes),
            );
        }
    }

    #[test]
    fn chunk_frame_invalid_policy_is_refused_before_codec_dispatch() {
        let inode = sample_file_inode(0, BTreeMap::new());
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Zstd,
            level: 0,
            min_savings_bytes: 0,
        };
        assert!(matches!(
            encode_content_chunk(&inode, 7, b"plain", &policy),
            Err(FileSystemError::Unsupported {
                operation: "encode content with invalid compression policy",
                reason: "zstd level must be in 1..=22",
            })
        ));
    }

    #[cfg(not(feature = "data-policy"))]
    #[test]
    fn chunk_frame_plain_build_refuses_either_compressed_policy() {
        let inode = sample_file_inode(0, BTreeMap::new());
        for (algorithm, operation, reason) in [
            (
                ContentCompressionAlgorithm::Zstd,
                "encode zstd-compressed content",
                "zstd content encoding requires the data-policy feature",
            ),
            (
                ContentCompressionAlgorithm::Lz4,
                "encode lz4-compressed content",
                "lz4 content encoding requires the data-policy feature",
            ),
        ] {
            let policy = ContentCompressionPolicy {
                algorithm,
                level: 1,
                min_savings_bytes: 99,
            };
            assert!(matches!(encode_content_chunk(&inode, 7, b"short", &policy),
                Err(FileSystemError::Unsupported { operation: got, reason: why })
                if got == operation && why == reason
            ));
        }
    }

    #[cfg(feature = "data-policy")]
    #[test]
    fn chunk_frame_compression_uses_strict_savings_without_changing_bytes() {
        let inode = sample_file_inode(0, BTreeMap::new());
        let bytes = vec![b'x'; 4096];
        for (algorithm, compressed) in [
            (
                ContentCompressionAlgorithm::Zstd,
                zstd::encode_all(bytes.as_slice(), 1).unwrap(),
            ),
            (
                ContentCompressionAlgorithm::Lz4,
                lz4_flex::block::compress_prepend_size(&bytes),
            ),
        ] {
            let saved = bytes.len() - compressed.len();
            assert!(saved > 0);
            let mut policy = ContentCompressionPolicy {
                algorithm,
                level: 1,
                min_savings_bytes: saved - 1,
            };
            let accepted = encode_content_chunk(&inode, 7, &bytes, &policy).unwrap();
            assert_eq!(
                accepted,
                expected_chunk_frame(&inode, 7, algorithm.as_u16(), &compressed)
            );
            for threshold in [saved, bytes.len() + 1] {
                policy.min_savings_bytes = threshold;
                let fallback = encode_content_chunk(&inode, 7, &bytes, &policy).unwrap();
                assert_eq!(fallback, expected_chunk_frame(&inode, 7, 0, &bytes));
            }
        }
    }

    #[test]
    fn manifest_length_bounds_plain_chunk_output() {
        let inode = sample_file_inode(0, BTreeMap::new());
        let bytes = b"plain chunk";
        let stored = encode_content_chunk(&inode, 7, bytes, &ContentCompressionPolicy::default())
            .unwrap();
        let len = bytes.len() as u32;
        assert_eq!(decode_content_chunk_exact(&stored, len).unwrap().bytes, bytes);
        assert!(decode_content_chunk_exact(&stored, len - 1).is_err());
        assert!(decode_content_chunk_exact(&stored, len + 1).is_err());
    }

    #[cfg(feature = "data-policy")]
    #[test]
    fn manifest_length_bounds_compressed_chunk_output() {
        let inode = sample_file_inode(0, BTreeMap::new());
        let bytes = vec![b'x'; 128 * 1024 + 29];
        let len = bytes.len() as u32;
        for (algorithm, level) in [(ContentCompressionAlgorithm::Zstd, 3),
                                   (ContentCompressionAlgorithm::Lz4, 0)] {
            let policy = ContentCompressionPolicy { algorithm, level, min_savings_bytes: 64 };
            let mut stored = encode_content_chunk(&inode, 7, &bytes, &policy).unwrap();
            assert_eq!(decode_content_chunk_frame(&stored).unwrap().algorithm, algorithm);
            let decoded = decode_content_chunk_exact(&stored, len).unwrap();
            assert_eq!(decoded.bytes, bytes);
            assert_eq!(decoded.inode_id, inode.inode_id);
            assert_eq!(decoded.data_version, inode.data_version);
            assert_eq!(decoded.chunk_index, 7);
            assert!(decode_content_chunk_exact(&stored, len - 1).is_err());
            assert!(decode_content_chunk_exact(&stored, len + 1).is_err());
            // Shorten the payload and repair its outer framing length. The
            // decoder must reject the incomplete compressed block itself.
            stored.pop();
            let payload_len = (stored.len() - 44) as u64;
            stored[36..44].copy_from_slice(&payload_len.to_le_bytes());
            assert!(decode_content_chunk_frame(&stored).is_ok());
            assert!(decode_content_chunk_exact(&stored, len).is_err());
        }
    }

    #[cfg(feature = "data-policy")]
    #[test]
    fn bounded_zstd_checks_the_full_payload_after_filling_the_output() {
        use std::io::Write;

        let inode = sample_file_inode(0, BTreeMap::new());
        let plain = vec![b'x'; 128 * 1024 + 29];
        let len = plain.len() as u32;
        let mut writer = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
        writer.include_checksum(true).unwrap();
        writer.write_all(&plain).unwrap();
        let encoded = writer.finish().unwrap();
        let decode = |payload: &[u8], expected| {
            let frame = expected_chunk_frame(
                &inode, 7, ContentCompressionAlgorithm::Zstd.as_u16(), payload,
            );
            decode_content_chunk_exact(&frame, expected)
        };
        assert_eq!(decode(&encoded, len).unwrap().bytes, plain);
        assert!(decode(&encoded, len - 1).is_err());
        assert!(decode(&encoded, len + 1).is_err());
        assert!(decode(&encoded[..encoded.len() - 1], len).is_err());
        let mut damaged = encoded.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(decode(&damaged, len).is_err());

        // A skippable frame and a subsequent data frame are both legal.
        let skipped = [0x50, 0x2a, 0x4d, 0x18, 2, 0, 0, 0, b'A', b'B'];
        let tagged = [encoded.as_slice(), skipped.as_slice()].concat();
        assert_eq!(decode(&tagged, len).unwrap().bytes, plain);
        assert!(decode(&tagged[..tagged.len() - 1], len).is_err());

        let second = zstd::encode_all(b"second".as_slice(), 3).unwrap();
        let joined = [tagged.as_slice(), second.as_slice()].concat();
        let chunk = decode(&joined, len + 6).unwrap();
        assert_eq!(&chunk.bytes[..len as usize], plain.as_slice());
        assert_eq!(&chunk.bytes[len as usize..], b"second");
        assert!(decode(&joined, len).is_err());
        assert!(decode(&[encoded.as_slice(), b"garbage"].concat(), len).is_err());
    }

    #[cfg(feature = "data-policy")]
    #[test]
    fn bounded_zstd_reads_high_level_chunks_from_the_existing_encoder() {
        let inode = sample_file_inode(0, BTreeMap::new());
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Zstd,
            level: 22,
            min_savings_bytes: 32,
        };
        for size in [512usize, 128 * 1024 + 29, 1024 * 1024] {
            let plain: Vec<u8> = (0..size)
                .map(|p| ((p % 1009) * 13 + (p / 1024) % 31) as u8)
                .collect();
            let stored = encode_content_chunk(&inode, 7, &plain, &policy).unwrap();
            let frame = decode_content_chunk_frame(&stored).unwrap();
            assert_eq!(frame.algorithm, ContentCompressionAlgorithm::Zstd);
            let chunk = frame.decode_exact(size as u32).unwrap();
            assert_eq!(chunk.bytes, plain);
        }
    }

    #[cfg(feature = "data-policy")]
    #[test]
    fn bounded_zstd_preserves_stream_window_and_frame_end_checks() {
        use std::io::{Read, Write};

        let plain = [b'X'; 512];
        let mut writer = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
        writer.write_all(&plain).unwrap();
        let mut compressed = writer.finish().unwrap();
        // No content size or single-segment flag: byte 5 is the window
        // descriptor, and a larger window does not change this data block.
        assert_eq!(compressed[4] >> 5, 0);
        compressed[5] = (27 - 10) << 3;
        let at_limit = compressed.clone();
        compressed[5] += 1;
        let empty_frame = zstd::encode_all(b"".as_slice(), 3).unwrap();
        let empty_trailer = [at_limit.as_slice(), empty_frame.as_slice()].concat();
        let over_limit_trailer = [empty_frame.as_slice(), compressed.as_slice()].concat();
        for (frame, expected, accepted) in [
            (at_limit.as_slice(), plain.as_slice(), true),
            (compressed.as_slice(), plain.as_slice(), false),
            (empty_trailer.as_slice(), plain.as_slice(), true),
            (over_limit_trailer.as_slice(), plain.as_slice(), false),
            (empty_frame.as_slice(), &[], true),
            (&[], &[], false),
            (&empty_frame[..empty_frame.len() - 1], &[], false),
        ] {
            let control = (|| -> std::io::Result<Vec<u8>> {
                let mut bytes = vec![0; expected.len()];
                let mut reader = zstd::stream::read::Decoder::with_buffer(frame)?;
                reader.read_exact(&mut bytes)?;
                if reader.read(&mut [0])? != 0 {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                Ok(bytes)
            })();
            let candidate = decode_zstd_exact(frame, expected.len());
            assert_eq!(control.ok().as_deref(), accepted.then_some(expected));
            assert_eq!(candidate.ok().as_deref(), accepted.then_some(expected));
        }
    }

    fn sample_file_inode(
        xattr_storage_kind: u8,
        xattrs: BTreeMap<Vec<u8>, Vec<u8>>,
    ) -> InodeRecord {
        InodeRecord {
            dir_storage_kind: 0,
            inode_id: InodeId::new(42),
            generation: Generation::new(7),
            facets: NodeKind::File.to_facets(),
            mode: 0o100644,
            uid: 1000,
            gid: 1000,
            nlink: 1,
            size: 0,
            data_version: 1,
            metadata_version: 1,
            posix_time: PosixTimeRecord::new(11, 12, 13, 14),
            xattr_storage_kind,
            xattrs,
            dir_rev: 17,
            subtree_rev: 19,
            rdev: 0,
        }
    }

    fn external_xattr_inode_bytes(
        entry_count: u64,
        total_value_bytes: u64,
        root_page_locator: u64,
    ) -> Vec<u8> {
        let inode = sample_file_inode(0, BTreeMap::new());
        let mut bytes = try_encode_inode(&inode).expect("encode inline inode");
        let xattr_kind_offset = INODE_MAGIC.len() + 2;
        bytes[xattr_kind_offset..xattr_kind_offset + 2].copy_from_slice(&1_u16.to_le_bytes());
        let payload_offset = bytes
            .windows(XATTR_BUNDLE_MAGIC.len())
            .position(|window| window == XATTR_BUNDLE_MAGIC)
            .expect("inline xattr payload is present");
        bytes.truncate(payload_offset);
        bytes.extend_from_slice(XATTR_BTREE_ROOT_MAGIC);
        push_u64(&mut bytes, entry_count);
        push_u64(&mut bytes, total_value_bytes);
        push_u64(&mut bytes, root_page_locator);
        bytes.push(0);
        bytes.push(0);
        bytes.extend_from_slice(&[0_u8; 6]);
        push_u64(&mut bytes, inode.subtree_rev);
        push_u64(&mut bytes, inode.dir_rev);
        bytes
    }

    fn assert_xattr_root_decode_refusal(bytes: &[u8], expected_reason: &'static str) {
        let err = decode_inode(bytes).expect_err("external xattr root must be refused");
        assert!(matches!(
            err,
            FileSystemError::Decode {
                object: "XattrBtreeRootV1",
                reason
            } if reason == expected_reason
        ));
    }

    #[cfg(feature = "replication-io")]
    fn root_summary(transaction_id: u64) -> CommittedRootSummary {
        CommittedRootSummary {
            slot: 0,
            transaction_id,
            generation: transaction_id,
            next_inode_id: 2,
            inode_count: 1,
            superblock_checksum: IntegrityDigest64(0x1000 + transaction_id),
            has_transaction_manifest: true,
            manifest_checksum: IntegrityDigest64(0x2000 + transaction_id),
            manifest_entry_count: 0,
            has_root_authentication: false,
            root_authentication_policy_epoch: None,
            root_authentication_algorithm_suite_id: None,
            superblock_digest: None,
            manifest_digest: None,
            root_authentication_code: None,
        }
    }

    #[cfg(feature = "replication-io")]
    fn changed_record_export(
        from_root: Option<CommittedRootSummary>,
        placement_epoch: Option<u64>,
        records: Vec<ChangedObjectRecord>,
    ) -> ChangedRecordExport {
        let incremental = from_root.is_some();
        let current_root = root_summary(2);
        ChangedRecordExport {
            spec: SEND_RECEIVE_CHANGED_RECORD_SPEC,
            stream_version: 0,
            current_root: current_root.clone(),
            roots: vec![ChangedRecordRoot {
                source_root: current_root,
                records,
            }],
            total_records: 0,
            payload_bytes: 0,
            production_fsck_required: false,
            from_root,
            incremental,
            placement_epoch,
            transform_contract: ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
        }
    }

    #[cfg(feature = "replication-io")]
    fn encoded_stream_version(encoded: &[u8]) -> u16 {
        u16::from_le_bytes(
            encoded
                [SEND_RECEIVE_STREAM_MAGIC_BYTES.len()..SEND_RECEIVE_STREAM_MAGIC_BYTES.len() + 2]
                .try_into()
                .unwrap(),
        )
    }

    #[cfg(feature = "replication-io")]
    fn changed_record_transform_metadata_bits_offset(encoded: &[u8]) -> usize {
        let mut decoder = Decoder::new("local filesystem send/receive stream", encoded);
        decoder
            .expect_magic(SEND_RECEIVE_STREAM_MAGIC_BYTES)
            .expect("stream magic");
        let envelope =
            decode_changed_record_stream_version(decoder.read_u16().expect("stream version"))
                .expect("supported stream version");
        let _flags = decoder.read_u16().expect("stream flags");
        decode_committed_root_summary(&mut decoder).expect("current root");
        if envelope.incremental {
            decode_committed_root_summary(&mut decoder).expect("from root");
        }
        if envelope.has_placement_epoch {
            decoder.read_u64().expect("placement epoch");
        }
        decoder.read_u16().expect("transform contract");
        decoder.offset
    }

    #[test]
    fn inline_xattr_inode_roundtrips_current_bundle_encoding() {
        let mut xattrs = BTreeMap::new();
        xattrs.insert(b"user.alpha".to_vec(), b"alpha-value".to_vec());
        xattrs.insert(b"user.beta".to_vec(), b"beta-value".to_vec());
        let inode = sample_file_inode(0, xattrs.clone());

        let encoded = try_encode_inode(&inode).expect("inline xattrs encode");
        let decoded = decode_inode(&encoded).expect("inline xattrs decode");

        assert_eq!(decoded.xattr_storage_kind, 0);
        assert_eq!(decoded.xattrs, xattrs);
        assert_eq!(decoded.subtree_rev, inode.subtree_rev);
        assert_eq!(decoded.dir_rev, inode.dir_rev);
    }

    #[test]
    fn inode_encoding_scratch_replaces_longer_and_rejected_rows() {
        let small = sample_file_inode(0, BTreeMap::new());
        let large = sample_file_inode(
            0,
            BTreeMap::from([(b"user.alpha".to_vec(), vec![0x2a; 512])]),
        );
        let mut scratch = vec![0x99; 2048];
        encode_inode_into(&large, &mut scratch).unwrap();
        assert_eq!(decode_inode(&scratch).unwrap(), large);
        assert_eq!(scratch, try_encode_inode(&large).unwrap());
        let capacity = scratch.capacity();

        let mut unsupported = large;
        unsupported.xattr_storage_kind = 1;
        assert!(matches!(
            encode_inode_into(&unsupported, &mut scratch),
            Err(FileSystemError::Unsupported { .. })
        ));
        encode_inode_into(&small, &mut scratch).unwrap();
        assert_eq!(decode_inode(&scratch).unwrap(), small);
        assert_eq!(scratch, try_encode_inode(&small).unwrap());
        assert_eq!(scratch.capacity(), capacity);
    }

    #[test]
    fn external_xattr_selection_path_refuses_encode_before_publish() {
        let mut xattrs = BTreeMap::new();
        xattrs.insert(b"user.large".to_vec(), vec![7_u8; 4097]);
        let inode = sample_file_inode(1, xattrs);

        let err = try_encode_inode(&inode).expect_err("external xattrs must not encode");
        assert!(matches!(
            err,
            FileSystemError::Unsupported {
                operation: "encode external xattr B-tree root",
                reason: "external xattr B-tree storage is not implemented"
            }
        ));
    }

    #[test]
    fn external_xattr_root_with_zero_locator_refuses_decode() {
        let bytes = external_xattr_inode_bytes(1, 5, 0);
        assert_xattr_root_decode_refusal(&bytes, "external xattr B-tree root locator is zero");
    }

    #[test]
    fn external_xattr_root_with_nonzero_locator_refuses_without_traversal() {
        let bytes = external_xattr_inode_bytes(1, 5, 42);
        assert_xattr_root_decode_refusal(
            &bytes,
            "external xattr B-tree page traversal is not implemented",
        );
    }

    #[test]
    fn external_xattr_root_with_reserved_bytes_refuses_decode() {
        let mut bytes = external_xattr_inode_bytes(1, 5, 42);
        let reserved_offset = bytes
            .windows(XATTR_BTREE_ROOT_MAGIC.len())
            .position(|window| window == XATTR_BTREE_ROOT_MAGIC)
            .expect("external root is present")
            + XATTR_BTREE_ROOT_MAGIC.len()
            + 8
            + 8
            + 8
            + 1
            + 1;
        bytes[reserved_offset] = 1;

        assert_xattr_root_decode_refusal(&bytes, "reserved field is non-zero");
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn changed_record_version_authority_derives_vfssend1_envelope_versions() {
        for (from_root, placement_epoch, expected_version) in [
            (None, None, 1),
            (Some(root_summary(1)), None, 2),
            (None, Some(7), 3),
            (Some(root_summary(1)), Some(7), 4),
        ] {
            let export = changed_record_export(from_root.clone(), placement_epoch, Vec::new());
            let encoded = encode_changed_record_export(&export);
            assert_eq!(encoded_stream_version(&encoded), expected_version);

            let decoded = decode_changed_record_export(&encoded).expect("decode export");
            assert_eq!(decoded.stream_version, expected_version);
            assert_eq!(decoded.incremental, from_root.is_some());
            assert_eq!(decoded.from_root, from_root);
            assert_eq!(decoded.placement_epoch, placement_epoch);
            assert_eq!(
                decoded.transform_contract,
                ChangedRecordTransformContract::StoredFrameNoDeviceTransforms
            );
        }
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn changed_record_version_authority_rejects_missing_transform_contract() {
        let export = changed_record_export(None, None, Vec::new());
        let mut encoded = encode_changed_record_export(&export);
        let flags_offset = SEND_RECEIVE_STREAM_MAGIC_BYTES.len() + 2;
        encoded[flags_offset..flags_offset + 2].copy_from_slice(&0_u16.to_le_bytes());

        let err = decode_changed_record_export(&encoded).expect_err("missing transform contract");
        assert!(matches!(
            err,
            FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "stream is missing transform contract",
            }
        ));
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn changed_record_typed_transform_metadata_roundtrips_each_contract() {
        for (contract, expected_bits) in [
            (
                ChangedRecordTransformContract::StoredFrameNoDeviceTransforms,
                0,
            ),
            (
                ChangedRecordTransformContract::MountedDeviceTransformsRequireTypedMetadata,
                CHANGED_RECORD_TYPED_TRANSFORM_METADATA_MASK,
            ),
        ] {
            let expected = ChangedRecordTypedTransformMetadata::for_contract(contract);
            let bits = encode_changed_record_typed_transform_metadata(expected);
            assert_eq!(bits, expected_bits);
            let decoded = decode_changed_record_typed_transform_metadata(bits)
                .expect("decode typed transform metadata");
            assert_eq!(decoded, expected);
        }
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn changed_record_decode_rejects_transform_metadata_contract_mismatch() {
        let mut export = changed_record_export(None, None, Vec::new());
        export.transform_contract =
            ChangedRecordTransformContract::MountedDeviceTransformsRequireTypedMetadata;
        let mut encoded = encode_changed_record_export(&export);
        let metadata_offset = changed_record_transform_metadata_bits_offset(&encoded);
        encoded[metadata_offset..metadata_offset + 2].copy_from_slice(&0_u16.to_le_bytes());

        let err = decode_changed_record_export(&encoded)
            .expect_err("transform metadata must match its contract");
        assert!(matches!(
            err,
            FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "typed transform metadata does not match transform contract",
            }
        ));
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn changed_record_version_authority_rejects_unsupported_vfssend1_envelope_version() {
        let export = changed_record_export(None, None, Vec::new());
        let mut encoded = encode_changed_record_export(&export);
        let version_offset = SEND_RECEIVE_STREAM_MAGIC_BYTES.len();
        encoded[version_offset..version_offset + 2].copy_from_slice(&5_u16.to_le_bytes());

        let err = decode_changed_record_export(&encoded).expect_err("unsupported version");
        assert!(matches!(
            err,
            FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "unsupported stream version",
            }
        ));
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn changed_record_version_authority_rejects_inode_payload_without_explicit_posix_timestamps() {
        let payload = inode_payload_with_format_version(4);
        let record = ChangedObjectRecord {
            role: ChangedRecordObjectRole::TransactionInode,
            object_key: ObjectKey::from_bytes32([3_u8; 32]),
            checksum: checksum64(&payload),
            payload,
        };
        let export = changed_record_export(None, None, vec![record]);
        let encoded = encode_changed_record_export(&export);

        let err = decode_changed_record_export(&encoded).expect_err("pre-v5 inode payload");
        assert!(matches!(
            err,
            FileSystemError::Decode {
                object: "local filesystem inode",
                reason: "format version below 5 lacks explicit POSIX timestamps; re-create with current format",
            }
        ));
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn changed_record_version_authority_rejects_extent_map_payload_trailing_bytes() {
        let mut payload = crate::transaction_extent_map::encode(
            InodeId::new(7), 3, &tidefs_extent_map::ExtentMap::default(),
        ).expect("encode a valid bound extent map");
        payload.push(0);
        let record = ChangedObjectRecord {
            role: ChangedRecordObjectRole::TransactionExtentMap,
            object_key: ObjectKey::from_bytes32([4_u8; 32]),
            checksum: checksum64(&payload),
            payload,
        };
        let export = changed_record_export(None, None, vec![record]);
        let encoded = encode_changed_record_export(&export);

        let err = decode_changed_record_export(&encoded).expect_err("trailing extent-map bytes");
        assert!(matches!(
            err,
            FileSystemError::Decode {
                object: "local filesystem send/receive stream",
                reason: "extent-map changed-record payload has trailing bytes",
            }
        ));
    }

    #[cfg(feature = "replication-io")]
    fn inode_payload_with_format_version(version: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&INODE_MAGIC);
        push_u16(&mut out, version);
        push_u16(&mut out, 0);
        push_u64(&mut out, 42);
        push_u64(&mut out, 77);
        push_u32(&mut out, NodeKind::File.as_u32());
        push_u32(&mut out, 0o100644);
        push_u32(&mut out, 1000);
        push_u32(&mut out, 1000);
        push_u32(&mut out, 1);
        push_u32(&mut out, 0);
        push_u64(&mut out, 0);
        push_u64(&mut out, 17);
        push_u64(&mut out, 23);
        if version >= 4 {
            push_u32(&mut out, 0);
        }
        out
    }
}
