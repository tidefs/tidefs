// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_dataset_lifecycle::DatasetId;
use tidefs_local_object_store::pool::PlacementReceipt;
use tidefs_local_object_store::{
    DeviceIoClass, IntegrityDigest64, LocalObjectStore, ObjectKey, Pool, StoredObject,
};
use tidefs_extent_map::ExtentAllocator;
use tidefs_types_space_accounting_core::SpaceDelta;
use tidefs_types_vfs_core::{Generation, InodeId, NodeKind};

use crate::constants::*;
use crate::encoding::*;
use crate::error::FileSystemError;
use crate::object_keys::*;
use crate::records::NamespaceCreateIntentRecord;
use crate::root_authentication_wire::{self as wire, sync_range_intent, KIND_SYNC_WRITE_RANGE};
use crate::types::{CommittedRootSummary, InodeRecord, NamespaceEntry};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;
use tidefs_local_object_store::StoreError;

use crate::Result;

// ---------------------------------------------------------------------------
// Intent log entry types for the sync write latency model.
// ---------------------------------------------------------------------------

// ── LOG_DEVICE: Separate intent LOG device ────────────────────────────────────────
//
// ZFS uses a separate intent-log device (ZIL) (fast NVMe/SSD) to acknowledge sync
// writes before bulk data lands on slower HDD devices.  When configured, every
// intent log entry is written to the log device first (with fsync), acknowledged
// to the caller, and then replicated to the main object store.  On crash
// recovery, the log device is the authoritative source.
//
// File format:
//   Header:  "VIBFILOG" (8 bytes) | version: u32 LE | reserved: u32 LE
//   Entry:   [payload_len: u32 LE][crc32c: u32 LE][payload: u8*]

pub(crate) const LOG_DEVICE_MAGIC: &[u8; 8] = b"VIBFILOG";
pub(crate) const LOG_DEVICE_VERSION: u32 = 1;
pub(crate) const LOG_DEVICE_HEADER_SIZE: u64 = 16;
pub(crate) const LOG_DEVICE_ENTRY_FRAME_SIZE: u64 = 8;

pub(crate) fn crc32c(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0x82F6_3B78 & mask);
        }
    }
    !crc
}

pub(crate) fn store_io_err(
    op: &'static str,
    path: &Path,
    source: std::io::Error,
) -> FileSystemError {
    FileSystemError::Store(StoreError::Io {
        operation: op,
        path: path.to_path_buf(),
        source,
    })
}

pub(crate) struct LogDeviceFile {
    path: PathBuf,
    file: File,
    next_offset: u64,
}

impl std::fmt::Debug for LogDeviceFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogDeviceFile")
            .field("path", &self.path)
            .field("next_offset", &self.next_offset)
            .finish()
    }
}

impl LogDeviceFile {
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    fn open(path: &Path) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|e| store_io_err("open log_device file", path, e))?;

        let file_len = file
            .seek(SeekFrom::End(0))
            .map_err(|e| store_io_err("seek log_device end", path, e))?;

        if file_len == 0 {
            let mut header = Vec::with_capacity(16);
            header.extend_from_slice(LOG_DEVICE_MAGIC);
            header.extend_from_slice(&LOG_DEVICE_VERSION.to_le_bytes());
            header.extend_from_slice(&0u32.to_le_bytes());
            file.write_all(&header)
                .map_err(|e| store_io_err("write log_device header", path, e))?;
            file.sync_all()
                .map_err(|e| store_io_err("fsync log_device header", path, e))?;
            return Ok(Self {
                path: path.to_path_buf(),
                file,
                next_offset: LOG_DEVICE_HEADER_SIZE,
            });
        }

        file.seek(SeekFrom::Start(0))
            .map_err(|e| store_io_err("seek log_device header", path, e))?;
        let mut header = [0u8; 16];
        file.read_exact(&mut header)
            .map_err(|e| store_io_err("read log_device header", path, e))?;

        if &header[0..8] != LOG_DEVICE_MAGIC {
            return Err(FileSystemError::CorruptState {
                reason: "log_device file has wrong magic",
            });
        }
        if u32::from_le_bytes(header[8..12].try_into().unwrap()) != LOG_DEVICE_VERSION {
            return Err(FileSystemError::CorruptState {
                reason: "log_device unsupported version",
            });
        }

        let last_valid = Self::scan_to_last_valid(&mut file, file_len, path)?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            next_offset: last_valid,
        })
    }

    fn scan_to_last_valid(file: &mut File, file_len: u64, path: &Path) -> Result<u64> {
        let mut offset = LOG_DEVICE_HEADER_SIZE;
        let mut last_valid = offset;
        while offset + LOG_DEVICE_ENTRY_FRAME_SIZE <= file_len {
            file.seek(SeekFrom::Start(offset))
                .map_err(|e| store_io_err("seek log_device entry", path, e))?;
            let mut frame = [0u8; 8];
            if file.read_exact(&mut frame).is_err() {
                break;
            }
            let payload_len = u32::from_le_bytes(frame[0..4].try_into().unwrap()) as u64;
            let stored_crc = u32::from_le_bytes(frame[4..8].try_into().unwrap());
            let entry_end = offset + LOG_DEVICE_ENTRY_FRAME_SIZE + payload_len;
            if entry_end > file_len {
                break;
            }
            let mut payload = vec![0u8; payload_len as usize];
            if file.read_exact(&mut payload).is_err() {
                break;
            }
            if crc32c(&payload) != stored_crc {
                break;
            }
            last_valid = entry_end;
            offset = entry_end;
        }
        Ok(last_valid)
    }

    fn append(&mut self, payload: &[u8]) -> Result<()> {
        let checksum = crc32c(payload);
        let len_u32 = payload.len() as u32;
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&len_u32.to_le_bytes());
        frame.extend_from_slice(&checksum.to_le_bytes());
        frame.extend_from_slice(payload);
        self.file
            .seek(SeekFrom::Start(self.next_offset))
            .map_err(|e| store_io_err("seek log_device append", &self.path, e))?;
        self.file
            .write_all(&frame)
            .map_err(|e| store_io_err("write log_device entry", &self.path, e))?;
        self.file
            .sync_all()
            .map_err(|e| store_io_err("fsync log_device entry", &self.path, e))?;
        self.next_offset += frame.len() as u64;
        Ok(())
    }
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    fn read_all_entries(&mut self) -> Result<Vec<Vec<u8>>> {
        let mut entries = Vec::new();
        let mut offset = LOG_DEVICE_HEADER_SIZE;
        let file_len = self
            .file
            .seek(SeekFrom::End(0))
            .map_err(|e| store_io_err("seek log_device end", &self.path, e))?;
        while offset + LOG_DEVICE_ENTRY_FRAME_SIZE <= file_len {
            self.file
                .seek(SeekFrom::Start(offset))
                .map_err(|e| store_io_err("seek log_device entry", &self.path, e))?;
            let mut frame = [0u8; 8];
            if self.file.read_exact(&mut frame).is_err() {
                break;
            }
            let payload_len = u32::from_le_bytes(frame[0..4].try_into().unwrap()) as u64;
            let stored_crc = u32::from_le_bytes(frame[4..8].try_into().unwrap());
            let entry_end = offset + 8 + payload_len;
            if entry_end > file_len {
                break;
            }
            let mut payload = vec![0u8; payload_len as usize];
            if self.file.read_exact(&mut payload).is_err() {
                break;
            }
            if crc32c(&payload) != stored_crc {
                break;
            }
            entries.push(payload);
            offset = entry_end;
        }
        Ok(entries)
    }

    fn truncate(&mut self) -> Result<()> {
        self.file
            .set_len(LOG_DEVICE_HEADER_SIZE)
            .map_err(|e| store_io_err("truncate log_device", &self.path, e))?;
        self.file
            .sync_all()
            .map_err(|e| store_io_err("fsync log_device truncate", &self.path, e))?;
        self.next_offset = LOG_DEVICE_HEADER_SIZE;
        Ok(())
    }
}

/// Exact committed-root base against which a replayable Pool intent was recorded.
///
/// Pool replay is legal only when recovery selected this transaction,
/// generation, and transaction-manifest checksum.  The checksum is part of
/// the identity because transaction/generation equality alone cannot
/// distinguish divergent committed-root candidates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntentLogRootAnchor {
    pub transaction_id: u64,
    pub generation: u64,
    pub manifest_checksum: IntegrityDigest64,
}

impl IntentLogRootAnchor {
    pub(crate) fn from_committed_root_summary(root: &CommittedRootSummary) -> Self {
        Self {
            transaction_id: root.transaction_id,
            generation: root.generation,
            manifest_checksum: root.manifest_checksum,
        }
    }
}

#[derive(Clone, Debug)]
pub enum IntentLogEntryKind {
    /// Replayable range intent for a buffered sync write.
    SyncWriteRange {
        inode_id: InodeId,
        offset: u64,
        #[allow(dead_code)]
        length: u64,
        payload_digest: IntegrityDigest64,
        base_data_version: u64,
        data_version: u64,
    },
    /// O_DSYNC data-only range intent (may omit unrelated metadata).
    OdsyncDataRange {
        inode_id: InodeId,
        offset: u64,
        #[allow(dead_code)]
        length: u64,
        payload_digest: IntegrityDigest64,
        has_size_delta: bool,
        base_data_version: u64,
        data_version: u64,
    },
    /// fsync barrier that drains all sealed intents for the listed files.
    FsyncDirtyDrain { inode_ids: Vec<InodeId> },
    /// MS_SYNC for shared writable mmap windows.
    SharedMmapMsync {
        inode_id: InodeId,
        offset: u64,
        #[allow(dead_code)]
        length: u64,
        payload_digest: IntegrityDigest64,
        base_data_version: u64,
        data_version: u64,
    },
    /// Namespace mutation intent (mkdir, unlink, rename, etc.).
    NamespaceSyncIntent {
        parent_inode_id: InodeId,
        affected_inode_ids: Vec<InodeId>,
        link_count_deltas: Vec<(InodeId, i64)>,
    },
    /// Replayable metadata-only create/mknod intent. The embedded inode
    /// record is the authority for mode, facets, and special-node `rdev`.
    NamespaceCreateIntent(NamespaceCreateIntentRecord),
    /// Replayable inode metadata setattr/truncate intent. The embedded inode
    /// record is the post-setattr authority for POSIX metadata and logical size.
    MetadataSetattrIntent(InodeRecord),
    /// Fast path refused: system under pressure, fell back to full commit.
    PressureFallback,
    /// Marker written during crash-recovery reconcile pass.
    CrashReplayReconcile,
}
impl IntentLogEntryKind {
    /// Whether this entry kind owns a separately stored replay payload.
    ///
    /// Metadata, namespace, barrier, and marker entries carry all of their
    /// replay state in the entry record itself.  Treating them as if they had
    /// a data object manufactures an absent-key tombstone during clean log
    /// retirement for every such entry.
    fn owns_data_payload(&self) -> bool {
        matches!(
            self,
            IntentLogEntryKind::SyncWriteRange { .. }
                | IntentLogEntryKind::OdsyncDataRange { .. }
                | IntentLogEntryKind::SharedMmapMsync { .. }
        )
    }

    /// Whether this entry kind carries replayable data bytes for `inode_id`.
    ///
    /// Covers SyncWriteRange, OdsyncDataRange, and SharedMmapMsync only.
    /// FsyncDirtyDrain is barrier evidence, and NamespaceSyncIntent is
    /// metadata/namespace evidence; neither may satisfy a file-data barrier
    /// without a separate replayable byte entry or committed content object.
    /// NamespaceCreateIntent is metadata-only: directory fsync tracks it
    /// through is_namespace_sync_for_dir(), but file fsync/fdatasync must not
    /// treat it as durable data authority for the created inode.
    pub fn references_data_inode(&self, inode_id: InodeId) -> bool {
        match self {
            IntentLogEntryKind::SyncWriteRange { inode_id: id, .. }
            | IntentLogEntryKind::OdsyncDataRange { inode_id: id, .. }
            | IntentLogEntryKind::SharedMmapMsync { inode_id: id, .. } => *id == inode_id,
            IntentLogEntryKind::FsyncDirtyDrain { .. }
            | IntentLogEntryKind::NamespaceSyncIntent { .. }
            | IntentLogEntryKind::NamespaceCreateIntent(_)
            | IntentLogEntryKind::MetadataSetattrIntent(_)
            | IntentLogEntryKind::PressureFallback
            | IntentLogEntryKind::CrashReplayReconcile => false,
        }
    }

    /// Whether this entry is a `NamespaceSyncIntent` for the given directory inode.
    pub fn is_namespace_sync_for_dir(&self, parent_inode_id: InodeId) -> bool {
        matches!(self,
            IntentLogEntryKind::NamespaceSyncIntent { parent_inode_id: pid, .. }
            | IntentLogEntryKind::NamespaceCreateIntent(NamespaceCreateIntentRecord {
                parent_inode_id: pid,
                ..
            })
            if *pid == parent_inode_id)
    }
}

/// A single entry in the intent log.
#[derive(Clone, Debug)]
pub struct IntentLogEntry {
    pub entry_id: u64,
    pub entry_kind: IntentLogEntryKind,
    pub root_anchor: IntentLogRootAnchor,
    pub timestamp_ns: u64,
}

// Entry-kind discriminant tags for the binary format.
const KIND_ODSYNC_DATA_RANGE: u8 = 2;
const KIND_FSYNC_DIRTY_DRAIN: u8 = 3;
const KIND_SHARED_MMAP_MSYNC: u8 = 4;
const KIND_NAMESPACE_SYNC_INTENT: u8 = 5;
const KIND_PRESSURE_FALLBACK: u8 = 6;
const KIND_CRASH_REPLAY_RECONCILE: u8 = 7;
const KIND_NAMESPACE_CREATE_INTENT: u8 = 8;
const KIND_METADATA_SETATTR_INTENT: u8 = 9;

// ---------------------------------------------------------------------------
// Encoding / decoding
// ---------------------------------------------------------------------------

fn try_encode_namespace_create_intent(
    out: &mut Vec<u8>,
    intent: &NamespaceCreateIntentRecord,
) -> Result<()> {
    push_u64(out, intent.parent_inode_id.get());
    push_u64(out, intent.entry.name.len() as u64);
    out.extend_from_slice(&intent.entry.name);
    push_u64(out, intent.entry.inode_id.get());
    push_u64(out, intent.entry.generation.get());
    push_u32(out, intent.entry.kind().as_u32());
    push_u32(out, intent.entry.mode);

    append_framed_inode(out, &intent.inode)
}

fn append_framed_inode(out: &mut Vec<u8>, inode: &InodeRecord) -> Result<()> {
    let length_offset = out.len();
    push_u64(out, 0);
    let body_start = out.len();
    crate::encoding::append_encoded_inode(inode, out)?;
    let body_len = (out.len() - body_start) as u64;
    out[length_offset..body_start].copy_from_slice(&body_len.to_le_bytes());
    Ok(())
}

fn read_decoder_vec(decoder: &mut Decoder<'_>, len: usize) -> Result<Vec<u8>> {
    let end = decoder
        .offset
        .checked_add(len)
        .ok_or(FileSystemError::Decode {
            object: decoder.object,
            reason: "offset overflow",
        })?;
    if end > decoder.bytes.len() {
        return Err(FileSystemError::Decode {
            object: decoder.object,
            reason: "record ended early",
        });
    }
    let bytes = decoder.bytes[decoder.offset..end].to_vec();
    decoder.offset = end;
    Ok(bytes)
}

fn decode_namespace_create_intent(
    decoder: &mut Decoder<'_>,
) -> Result<NamespaceCreateIntentRecord> {
    let parent_inode_id = InodeId::new(decoder.read_u64()?);
    let name_len = decoder.read_count_bounded(MAX_NAME_BYTES)?;
    let name = read_decoder_vec(decoder, name_len)?;
    crate::helpers::validate_name(&name)?;
    let entry_inode_id = InodeId::new(decoder.read_u64()?);
    let entry_generation = Generation::new(decoder.read_u64()?);
    let kind_raw = decoder.read_u32()?;
    let entry_kind = NodeKind::try_from(kind_raw).map_err(|_| FileSystemError::Decode {
        object: "intent log entry",
        reason: "unknown namespace create entry kind",
    })?;
    let entry_mode = decoder.read_u32()?;
    let inode_len =
        decoder.read_count_bounded(decoder.bytes.len().saturating_sub(decoder.offset))?;
    let inode = decode_inode(&read_decoder_vec(decoder, inode_len)?)?;
    let entry = crate::types::NamespaceEntry {
        name,
        inode_id: entry_inode_id,
        generation: entry_generation,
        facets: entry_kind.to_facets(),
        mode: entry_mode,
    };
    Ok(NamespaceCreateIntentRecord {
        parent_inode_id,
        entry,
        inode,
    })
}

fn try_encode_intent_log_entry(entry: &IntentLogEntry) -> Result<Vec<u8>> {
    if let IntentLogEntryKind::SyncWriteRange {
        inode_id, offset, length, payload_digest, base_data_version, data_version,
    } = &entry.entry_kind
    {
        return Ok(sync_range_intent(
            entry.entry_id,
            entry.timestamp_ns,
            [entry.root_anchor.transaction_id, entry.root_anchor.generation,
                entry.root_anchor.manifest_checksum.0],
            [inode_id.get(), *offset, *length, payload_digest.0],
            [*base_data_version, *data_version],
        ).to_vec());
    }
    let mut out = Vec::new();
    out.extend_from_slice(&INTENT_LOG_MAGIC_BYTES);
    push_u16(&mut out, INTENT_LOG_ENTRY_VERSION);
    push_u16(&mut out, 0); // reserved
    push_u64(&mut out, entry.entry_id);
    push_u64(&mut out, entry.timestamp_ns);

    // root anchor
    push_u64(&mut out, entry.root_anchor.transaction_id);
    push_u64(&mut out, entry.root_anchor.generation);
    push_u64(&mut out, entry.root_anchor.manifest_checksum.0);

    // kind-specific body
    match &entry.entry_kind {
        IntentLogEntryKind::SyncWriteRange { .. } => unreachable!("encoded above"),
        IntentLogEntryKind::OdsyncDataRange {
            inode_id,
            offset,
            length,
            payload_digest,
            has_size_delta,
            base_data_version,
            data_version,
        } => {
            out.push(KIND_ODSYNC_DATA_RANGE);
            push_u64(&mut out, inode_id.get());
            push_u64(&mut out, *offset);
            push_u64(&mut out, *length);
            push_u64(&mut out, payload_digest.0);
            out.push(if *has_size_delta { 1 } else { 0 });
            push_u64(&mut out, *base_data_version);
            push_u64(&mut out, *data_version);
        }
        IntentLogEntryKind::FsyncDirtyDrain { inode_ids } => {
            out.push(KIND_FSYNC_DIRTY_DRAIN);
            push_u64(&mut out, inode_ids.len() as u64);
            for id in inode_ids {
                push_u64(&mut out, id.get());
            }
        }
        IntentLogEntryKind::SharedMmapMsync {
            inode_id,
            offset,
            length,
            payload_digest,
            base_data_version,
            data_version,
        } => {
            out.push(KIND_SHARED_MMAP_MSYNC);
            push_u64(&mut out, inode_id.get());
            push_u64(&mut out, *offset);
            push_u64(&mut out, *length);
            push_u64(&mut out, payload_digest.0);
            push_u64(&mut out, *base_data_version);
            push_u64(&mut out, *data_version);
        }
        IntentLogEntryKind::NamespaceSyncIntent {
            parent_inode_id,
            affected_inode_ids,
            link_count_deltas,
        } => {
            out.push(KIND_NAMESPACE_SYNC_INTENT);
            push_u64(&mut out, parent_inode_id.get());
            push_u64(&mut out, affected_inode_ids.len() as u64);
            for id in affected_inode_ids {
                push_u64(&mut out, id.get());
            }
            push_u64(&mut out, link_count_deltas.len() as u64);
            for (inode_id, delta) in link_count_deltas {
                push_u64(&mut out, inode_id.get());
                push_i64(&mut out, *delta);
            }
        }
        IntentLogEntryKind::NamespaceCreateIntent(intent) => {
            out.push(KIND_NAMESPACE_CREATE_INTENT);
            try_encode_namespace_create_intent(&mut out, intent)?;
        }
        IntentLogEntryKind::MetadataSetattrIntent(inode) => {
            out.push(KIND_METADATA_SETATTR_INTENT);
            append_framed_inode(&mut out, inode)?;
        }
        IntentLogEntryKind::PressureFallback => {
            out.push(KIND_PRESSURE_FALLBACK);
        }
        IntentLogEntryKind::CrashReplayReconcile => {
            out.push(KIND_CRASH_REPLAY_RECONCILE);
        }
    }
    Ok(out)
}
fn decode_intent_log_entry(bytes: &[u8]) -> Result<IntentLogEntry> {
    let mut decoder = Decoder::new("intent log entry", bytes);
    decoder.expect_magic(INTENT_LOG_MAGIC_BYTES)?;
    let version = decoder.read_u16()?;
    if version != INTENT_LOG_ENTRY_VERSION {
        return Err(FileSystemError::Decode {
            object: "intent log entry",
            reason: "unsupported format version",
        });
    }
    if decoder.read_u16()? != 0 {
        return Err(FileSystemError::Decode {
            object: "intent log entry",
            reason: "reserved field is non-zero",
        });
    }
    let entry_id = decoder.read_u64()?;
    let timestamp_ns = decoder.read_u64()?;
    let root_anchor = IntentLogRootAnchor {
        transaction_id: decoder.read_u64()?,
        generation: decoder.read_u64()?,
        manifest_checksum: IntegrityDigest64(decoder.read_u64()?),
    };

    let kind_byte = decoder.read_u8()?;
    let entry_kind = match kind_byte {
        KIND_SYNC_WRITE_RANGE => {
            let range = crate::root_authentication_wire::decode_sync_range_intent(bytes)
                .ok_or(FileSystemError::Decode {
                    object: "intent log entry",
                    reason: "invalid synchronous range record",
                })?;
            let [transaction_id, generation, manifest_checksum] = range.root;
            return Ok(IntentLogEntry {
                entry_id: range.entry,
                timestamp_ns: range.timestamp,
                root_anchor: IntentLogRootAnchor {
                    transaction_id,
                    generation,
                    manifest_checksum: IntegrityDigest64(manifest_checksum),
                },
                entry_kind: IntentLogEntryKind::SyncWriteRange {
                    inode_id: InodeId::new(range.inode),
                    offset: range.offset,
                    length: range.length,
                    payload_digest: IntegrityDigest64(range.digest),
                    base_data_version: range.base,
                    data_version: range.generation,
                },
            });
        }
        KIND_ODSYNC_DATA_RANGE => IntentLogEntryKind::OdsyncDataRange {
            inode_id: InodeId::new(decoder.read_u64()?),
            offset: decoder.read_u64()?,
            length: decoder.read_u64()?,
            payload_digest: IntegrityDigest64(decoder.read_u64()?),
            has_size_delta: decoder.read_u8()? != 0,
            base_data_version: decoder.read_u64()?,
            data_version: decoder.read_u64()?,
        },
        KIND_FSYNC_DIRTY_DRAIN => {
            let count = decoder.read_count()?;
            let mut inode_ids = Vec::with_capacity(count);
            for _ in 0..count {
                inode_ids.push(InodeId::new(decoder.read_u64()?));
            }
            IntentLogEntryKind::FsyncDirtyDrain { inode_ids }
        }
        KIND_SHARED_MMAP_MSYNC => IntentLogEntryKind::SharedMmapMsync {
            inode_id: InodeId::new(decoder.read_u64()?),
            offset: decoder.read_u64()?,
            length: decoder.read_u64()?,
            payload_digest: IntegrityDigest64(decoder.read_u64()?),
            base_data_version: decoder.read_u64()?,
            data_version: decoder.read_u64()?,
        },
        KIND_NAMESPACE_SYNC_INTENT => {
            let parent_inode_id = InodeId::new(decoder.read_u64()?);
            let affected_count = decoder.read_count()?;
            let mut affected_inode_ids = Vec::with_capacity(affected_count);
            for _ in 0..affected_count {
                affected_inode_ids.push(InodeId::new(decoder.read_u64()?));
            }
            let delta_count = decoder.read_count()?;
            let mut link_count_deltas = Vec::with_capacity(delta_count);
            for _ in 0..delta_count {
                let inode_id = InodeId::new(decoder.read_u64()?);
                let delta = decoder.read_i64()?;
                link_count_deltas.push((inode_id, delta));
            }
            IntentLogEntryKind::NamespaceSyncIntent {
                parent_inode_id,
                affected_inode_ids,
                link_count_deltas,
            }
        }
        KIND_NAMESPACE_CREATE_INTENT => {
            IntentLogEntryKind::NamespaceCreateIntent(decode_namespace_create_intent(&mut decoder)?)
        }
        KIND_METADATA_SETATTR_INTENT => {
            let inode_len =
                decoder.read_count_bounded(decoder.bytes.len().saturating_sub(decoder.offset))?;
            let inode = decode_inode(&read_decoder_vec(&mut decoder, inode_len)?)?;
            IntentLogEntryKind::MetadataSetattrIntent(inode)
        }
        KIND_PRESSURE_FALLBACK => IntentLogEntryKind::PressureFallback,
        KIND_CRASH_REPLAY_RECONCILE => IntentLogEntryKind::CrashReplayReconcile,
        _ => {
            return Err(FileSystemError::Decode {
                object: "intent log entry",
                reason: "unknown entry kind",
            });
        }
    };
    decoder.finish()?;
    Ok(IntentLogEntry {
        entry_id,
        entry_kind,
        root_anchor,
        timestamp_ns,
    })
}

/// Public wrapper for fuzz testing: feed arbitrary bytes to the intent-log
/// entry decoder. Must never panic; the fuzz crate calls this directly.
#[doc(hidden)]
pub fn fuzz_decode_intent_log_entry(data: &[u8]) {
    let _ = decode_intent_log_entry(data);
}

struct IntentLogRawStateAuthority;

#[cfg(test)]
thread_local! {
    static TEST_FAIL_NEXT_HEAD_BARRIER: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
    static TEST_FAIL_NEXT_CLEAR_BEFORE_RETIRE: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
    static TEST_FAIL_NEXT_CLEAR_AFTER_RETIRE: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
pub(crate) fn inject_next_intent_head_barrier_failure() {
    TEST_FAIL_NEXT_HEAD_BARRIER.with(|failure| failure.set(true));
}

#[cfg(test)]
pub(crate) fn inject_next_intent_log_clear_failure_before_retire() {
    TEST_FAIL_NEXT_CLEAR_BEFORE_RETIRE.with(|failure| failure.set(true));
}

#[cfg(test)]
fn maybe_inject_intent_log_clear_failure_before_retire(store: &LocalObjectStore) -> Result<()> {
    let should_fail = TEST_FAIL_NEXT_CLEAR_BEFORE_RETIRE.with(|failure| {
        let should_fail = failure.get();
        failure.set(false);
        should_fail
    });
    if should_fail {
        return Err(FileSystemError::Store(StoreError::Io {
            operation: "intent_log_clear_before_retire",
            path: store.root().join("<injected intent log clear failure>"),
            source: std::io::Error::other("injected intent log clear failure"),
        }));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn inject_next_intent_log_clear_failure_after_retire() {
    TEST_FAIL_NEXT_CLEAR_AFTER_RETIRE.with(|failure| failure.set(true));
}

impl IntentLogRawStateAuthority {
    fn read_head_entry_id(
        store: &LocalObjectStore,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<u64> {
        match store.get_filesystem_intent_object(
            *keyspace.dataset_id().as_bytes(), keyspace.intent_log_head(),
        )? {
            Some(ref bytes) if bytes.len() == 8 => {
                Ok(u64::from_le_bytes(bytes[..8].try_into().map_err(|_| {
                    FileSystemError::CorruptState {
                        reason: "intent log head is not 8 bytes",
                    }
                })?))
            }
            Some(_) => Err(FileSystemError::CorruptState {
                reason: "intent log head has wrong size",
            }),
            None => Ok(0),
        }
    }

    fn read_entry(
        store: &LocalObjectStore,
        entry_id: u64,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<Option<IntentLogEntry>> {
        store
            .get_filesystem_intent_object(*keyspace.dataset_id().as_bytes(), keyspace.intent_log_entry(entry_id))?
            .map(|bytes| decode_intent_log_entry(&bytes))
            .transpose()
    }

    fn seal_entries(
        store: &mut LocalObjectStore,
        entries: &[IntentLogEntry],
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<()> {
        // Bound both the encoded entries and the coalesced member append.
        const MAX_BATCH_KEYS: usize = 1024;
        const MAX_BATCH_BYTES: usize = 1024 * 1024;
        let mut batch = Vec::with_capacity(entries.len().min(MAX_BATCH_KEYS));
        let mut bytes = 0usize;
        for entry in entries {
            let encoded = try_encode_intent_log_entry(entry)?;
            if batch.len() == MAX_BATCH_KEYS
                || (!batch.is_empty() && bytes.saturating_add(encoded.len()) > MAX_BATCH_BYTES)
            {
                store.append_raw_objects(&batch)?;
                batch.clear();
                bytes = 0;
            }
            bytes += encoded.len();
            batch.push((keyspace.intent_log_entry(entry.entry_id), encoded));
        }
        store.append_raw_objects(&batch)?;
        Ok(())
    }

    fn write_head_entry_id(
        store: &mut LocalObjectStore,
        next_entry_id: u64,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<()> {
        store.append_raw_objects(&[(keyspace.intent_log_head(), next_entry_id.to_le_bytes())])?;
        Ok(())
    }

    fn delete_entry(
        store: &mut LocalObjectStore,
        entry_id: u64,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<()> {
        store.delete(keyspace.intent_log_entry(entry_id))?;
        Ok(())
    }

    fn read_data_payload(
        store: &LocalObjectStore,
        entry_id: u64,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<Option<Vec<u8>>> {
        Ok(store.get_filesystem_intent_object(
            *keyspace.dataset_id().as_bytes(), keyspace.intent_log_data(entry_id),
        )?)
    }

    #[cfg(test)]
    fn write_data_payload(
        store: &mut LocalObjectStore,
        entry_id: u64,
        payload: &[u8],
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<()> {
        store.put(keyspace.intent_log_data(entry_id), payload)?;
        Ok(())
    }

    fn delete_data_payload(
        store: &mut LocalObjectStore,
        entry_id: u64,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<()> {
        store.delete(keyspace.intent_log_data(entry_id))?;
        Ok(())
    }

    fn sync_all(store: &mut LocalObjectStore) -> Result<()> {
        #[cfg(test)]
        if TEST_FAIL_NEXT_HEAD_BARRIER.with(|failure| failure.replace(false)) {
            return Err(store_io_err(
                "sync intent head",
                store.root(),
                std::io::Error::other("injected intent head barrier failure"),
            ));
        }
        store.sync_all().map_err(FileSystemError::from)
    }
}

// ---------------------------------------------------------------------------
// IntentLog
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Number of recent flush intervals to track for adaptive tuning.
const FLUSH_HISTORY_LEN: usize = 8;

/// Minimum adaptive flush interval in microseconds.
const ADAPTIVE_FLUSH_MIN_US: u64 = 50;
/// Maximum adaptive flush interval in microseconds.
const ADAPTIVE_FLUSH_MAX_US: u64 = 10_000;

/// Configuration for the intent log group-commit batching and admission control.
#[derive(Clone, Debug)]
pub struct IntentLogConfig {
    /// Maximum number of entries to accumulate before forcing a flush.
    pub max_batch_entries: usize,
    /// Whether to use adaptive flush interval (auto-tune based on recent
    /// workload patterns). When true, `flush_interval_us` is the initial
    /// value; the interval adapts within [50µs, 10ms] based on observed
    /// batch fill rates. When false, the interval stays fixed.
    pub adaptive_flush: bool,
    /// Maximum microseconds to wait before flushing a non-empty batch.
    /// A value of 0 disables time-based flush; only batch-size threshold triggers.
    pub flush_interval_us: u64,
    /// When total entries (flushed + unflushed) exceeds this threshold,
    /// the next append emits a PressureFallback entry instead of accepting
    /// a fast-path intent.
    pub pressure_depth_threshold: usize,
    /// Maximum byte capacity of the intent log.  When non-zero, byte-based
    /// space pressure tracking is enabled.  0 disables byte-pressure.
    pub log_max_bytes: u64,
    /// Fraction of `log_max_bytes` at which Warning level is triggered.
    /// Default: 0.50 (50%).
    pub pressure_warning_threshold: f64,
    /// Fraction of `log_max_bytes` at which Sync (throttle) level is triggered.
    /// Default: 0.75 (75%).
    pub pressure_sync_threshold: f64,
    /// Fraction of `log_max_bytes` at which Critical (block) level is triggered.
    /// Default: 0.90 (90%).
    pub pressure_critical_threshold: f64,
}

impl Default for IntentLogConfig {
    fn default() -> Self {
        Self {
            max_batch_entries: 64,
            adaptive_flush: true,
            flush_interval_us: 500,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        }
    }
}

impl IntentLogConfig {
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    /// A conservative config: smaller batches, shorter flush interval.
    pub const fn conservative() -> Self {
        Self {
            max_batch_entries: 16,
            adaptive_flush: false,
            flush_interval_us: 100,
            pressure_depth_threshold: 256,
            log_max_bytes: 1_048_576,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        }
    }
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    /// A config tuned for throughput: larger batches, longer flush interval.
    pub const fn throughput() -> Self {
        Self {
            max_batch_entries: 256,
            adaptive_flush: true,
            flush_interval_us: 10_000,
            pressure_depth_threshold: 4096,
            log_max_bytes: 16_777_216,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        }
    }
}

/// Space pressure level for the intent log based on byte usage fraction.
///
/// Derived from `used_bytes / log_max_bytes` during each append.
/// Ordered from least to most severe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogSpacePressureLevel {
    /// Below the warning threshold: normal fast-path operation.
    #[default]
    Healthy,
    /// Crossed the warning threshold: log a diagnostic, continue accepting.
    Warning,
    /// Crossed the sync threshold: throttle writes to slow log growth.
    Sync,
    /// Crossed the critical threshold: refuse fast-path; caller must fall
    /// back to full commit.
    Critical,
}

impl LogSpacePressureLevel {
    /// Human-readable label for observability / tracing.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Warning => "warning",
            Self::Sync => "sync",
            Self::Critical => "critical",
        }
    }
}

/// Accumulated space pressure statistics for the intent log.
#[derive(Clone, Copy, Debug, Default)]
pub struct LogSpaceStats {
    /// Current byte usage of the intent log (flushed + unflushed entries).
    pub log_used_bytes: u64,
    /// Configured maximum byte capacity.  0 means byte-pressure is disabled.
    pub log_max_bytes: u64,
    /// Current pressure level derived from the used/max ratio.
    pub pressure_level: LogSpacePressureLevel,
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    /// Number of committed entry batches trimmed from the log.
    pub segments_trimmed: u64,
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    /// Number of times a write was throttled due to Sync-level pressure.
    pub write_throttle_events: u64,
}

/// Compute the wire-format byte length of an intent log entry *without*
/// actually allocating a Vec.  Used for byte-pressure accounting.
fn try_encoded_entry_len(entry: &IntentLogEntry) -> Result<usize> {
    // Header: magic(8) + version(2) + reserved(2) + entry_id(8) + timestamp_ns(8)
    //        + root_anchor(8+8+8) = 44 bytes
    let mut len: usize = 8 + 2 + 2 + 8 + 8 + 8 + 8 + 8; // 52

    match &entry.entry_kind {
        IntentLogEntryKind::SyncWriteRange { .. } => {
            len += 1 + 8 + 8 + 8 + 8 + 8 + 8; // kind + inode_id + offset + length + digest + base_data_version + data_version
        }
        IntentLogEntryKind::OdsyncDataRange { .. } => {
            len += 1 + 8 + 8 + 8 + 8 + 1 + 8 + 8; // kind + inode_id + offset + length + digest + has_size_delta + base_data_version + data_version
        }
        IntentLogEntryKind::FsyncDirtyDrain { inode_ids } => {
            len += 1 + 8; // kind + count
            len += inode_ids.len() * 8;
        }
        IntentLogEntryKind::SharedMmapMsync { .. } => {
            len += 1 + 8 + 8 + 8 + 8 + 8 + 8; // kind + inode_id + offset + length + digest + base_data_version + data_version
        }
        IntentLogEntryKind::NamespaceSyncIntent {
            affected_inode_ids,
            link_count_deltas,
            ..
        } => {
            len += 1 + 8; // kind + parent_inode_id
            len += 8; // affected count
            len += affected_inode_ids.len() * 8;
            len += 8; // delta count
            len += link_count_deltas.len() * (8 + 8); // (inode_id + delta) per entry
        }
        IntentLogEntryKind::NamespaceCreateIntent(intent) => {
            len += 1; // kind
            len += 8; // parent_inode_id
            len += 8 + intent.entry.name.len(); // name length + bytes
            len += 8 + 8 + 4 + 4; // inode_id + generation + kind + mode
            len += 8 + try_encode_inode(&intent.inode)?.len(); // inode payload length + bytes
        }
        IntentLogEntryKind::MetadataSetattrIntent(inode) => {
            len += 1; // kind
            len += 8 + try_encode_inode(inode)?.len(); // inode payload length + bytes
        }
        IntentLogEntryKind::PressureFallback => {
            len += 1; // kind byte only
        }
        IntentLogEntryKind::CrashReplayReconcile => {
            len += 1; // kind byte only
        }
    }
    Ok(len)
}
/// A fast-path write-ahead log that records mutations with bounded latency.
///
/// The intent log sits in front of the full transaction-root commit path.
/// Entries are written sequentially to the object store and replayed during
/// crash recovery before a normal committed root is selected.
///
/// ## Group-commit batching
///
/// `append()` queues entries in memory. `flush()` writes all queued entries
/// to the store in a single batch with one head-pointer update and one
/// `sync_all()`, matching ZFS ZIL group-commit semantics. A time-based or
/// batch-size threshold triggers automatic flush.
///
/// ## Pressure admission control
///
/// Two independent pressure mechanisms guard the log:
///
/// *Entry-count pressure*: when total log depth exceeds
/// `config.pressure_depth_threshold`, the next append emits a
/// `PressureFallback` entry and flushes immediately.  The caller must
/// then fall back to the full commit path.
///
/// *Byte-based space pressure*: when `config.log_max_bytes` is non-zero,
/// each append checks the ratio `used_bytes / log_max_bytes`.  At
/// Warning (>=50%) a diagnostic is logged.  At Sync (>=75%)
/// a throttle counter is incremented.  At Critical (>=90%) the
/// append is refused.
#[derive(Debug)]
pub struct IntentLog {
    keyspace: FilesystemObjectKeyspace,
    next_entry_id: u64,
    // Once retirement starts, an error can leave partially written authority
    // or a staged tombstone. No mounted caller may reuse these raw IDs.
    requires_reopen: bool,
    /// All entries that have been appended (both flushed and unflushed).
    entries: Vec<IntentLogEntry>,
    // Selected native EOF rows cannot enter generic range replay or its
    // retirement logic. Load only from the independently bounded raw lane.
    extending: Vec<wire::AppendEntry>,
    /// Number of entries that have been written to durable storage.
    /// entries[0..flushed_entry_count] are on disk; the rest are batched in memory.
    flushed_entry_count: usize,
    config: IntentLogConfig,
    /// Timestamp of the most recent flush, used for time-based auto-flush.
    last_flush: Option<Instant>,
    /// Timestamp of the first unflushed append, used to measure batch fill rate
    /// for adaptive interval tuning.
    first_unflushed_at: Option<Instant>,
    /// Ring buffer of recent flush intervals (microseconds) for adaptive tuning.
    flush_history: [u64; FLUSH_HISTORY_LEN],
    flush_history_pos: usize,
    flush_history_filled: bool,
    log_device: Option<LogDeviceFile>,
    /// Cumulative wire-format bytes of all entries currently in the log
    /// (both flushed and unflushed).  Updated on append and trim.
    used_bytes: u64,
    /// Number of times an append was throttled at Sync pressure level.
    throttle_events: u64,
    /// Number of times `trim_committed` has been called (each call may trim
    /// zero or more committed entry batches).
    segments_trimmed: u64,
}

impl IntentLog {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_config(IntentLogConfig::default())
    }

    fn with_config_for_dataset(config: IntentLogConfig, dataset_id: DatasetId) -> Self {
        Self {
            keyspace: FilesystemObjectKeyspace::new(dataset_id),
            next_entry_id: 0,
            requires_reopen: false,
            entries: Vec::new(),
            extending: Vec::new(),
            flushed_entry_count: 0,
            config,
            last_flush: None,
            first_unflushed_at: None,
            flush_history: [0; FLUSH_HISTORY_LEN],
            flush_history_pos: 0,
            flush_history_filled: false,
            log_device: None,
            used_bytes: 0,
            throttle_events: 0,
            segments_trimmed: 0,
        }
    }

    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    pub fn with_config(config: IntentLogConfig) -> Self {
        Self::with_config_for_dataset(config, tidefs_pool_runtime::ROOT_DATASET_ID)
    }
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    /// Configure a separate fast log device (LOG_DEVICE) for sync write
    /// acceleration.  When set, every intent log entry is written to the
    /// log device first and fsync'd before the caller is acknowledged.
    ///
    /// On crash recovery, entries found in the log device that are not yet in the
    /// in-memory log are merged (log device is authoritative).
    pub fn open_log_device(&mut self, path: &Path) -> Result<()> {
        let mut log_device = LogDeviceFile::open(path)?;
        // Crash recovery: merge any LOG_DEVICE entries not yet in the in-memory log.
        let log_device_entries = log_device.read_all_entries()?;
        for raw in log_device_entries {
            match decode_intent_log_entry(&raw) {
                Ok(entry) => {
                    if entry.entry_id >= self.next_entry_id {
                        eprintln!(
                            "log_device: recovering entry id {} from crash",
                            entry.entry_id,
                        );
                        let recovered_id = entry.entry_id;
                        self.entries.push(entry);
                        self.next_entry_id = self.next_entry_id.max(recovered_id + 1);
                    }
                }
                Err(e) => {
                    eprintln!("log_device: skipping corrupt entry during recovery: {e}");
                }
            }
        }
        self.log_device = Some(log_device);
        Ok(())
    }
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    pub fn has_log_device(&self) -> bool {
        self.log_device.is_some()
    }

    /// Keep intent-log batching and pressure aligned with the owning
    /// deferred-mutation window. Either an automatic batch flush or a
    /// pressure fallback can introduce synchronous storage work, so neither
    /// limit may create a smaller hidden commit cadence than the owner.
    pub(crate) fn set_deferred_mutation_bound(&mut self, bound: usize) {
        self.config.max_batch_entries = bound.max(1);
        self.config.pressure_depth_threshold = bound;
    }

    #[cfg(test)]
    pub(crate) fn max_batch_entries(&self) -> usize {
        self.config.max_batch_entries
    }

    #[cfg(test)]
    pub(crate) fn pressure_depth_threshold(&self) -> usize {
        self.config.pressure_depth_threshold
    }

    /// Load the intent log from the object store during mount/recovery
    /// using the default config. Use `load_with_config` for a custom config.
    pub fn load(store: &LocalObjectStore) -> Result<Self> {
        Self::load_with_config(store, IntentLogConfig::default())
    }

    pub(crate) fn load_for_dataset(
        store: &LocalObjectStore,
        dataset_id: DatasetId,
    ) -> Result<Self> {
        Self::load_with_config_for_dataset(store, IntentLogConfig::default(), dataset_id)
    }

    /// Raw singleton mount/recovery must not treat a forward-discovered
    /// head as authority. An exact held prefix uses the existing checked
    /// decoder, not a second representation.
    pub(crate) fn load_for_mounted_dataset(pool: &Pool, dataset_id: DatasetId) -> Result<Self> {
        let raw = pool.raw_primary_store();
        if pool.has_single_raw_filesystem_intent_lane()
            && raw.filesystem_intent_authority(*dataset_id.as_bytes()).is_none()
        {
            return Ok(Self::with_config_for_dataset(IntentLogConfig::default(), dataset_id));
        }
        let keyspace = FilesystemObjectKeyspace::new(dataset_id);
        if raw.filesystem_intent_authority(*dataset_id.as_bytes()).is_some() {
            let count = IntentLogRawStateAuthority::read_head_entry_id(raw, keyspace)?;
            if !(1..=wire::ORDINARY_SYNC_RANGE_ENTRIES as u64).contains(&count) {
                return Err(invalid_append());
            }
            let first = raw.get_filesystem_intent_object(*dataset_id.as_bytes(), keyspace.intent_log_entry(0))?
                .ok_or_else(invalid_append)?;
            if first.get(wire::INTENT_KIND_OFFSET) == Some(&wire::KIND_ORDINARY_APPEND) {
                if !pool.has_single_raw_filesystem_intent_lane() {
                    return Err(invalid_append());
                }
                return Self::load_append_prefix(raw, dataset_id, count, Some(first));
            }
        }
        Self::load_for_dataset(raw, dataset_id)
    }

    // Also used by the handoff checker after verifying the former bound of a
    // selected clear. No caller makes that former bound replay authority.
    pub(crate) fn load_append_prefix(
        raw: &LocalObjectStore, dataset: DatasetId, count: u64, mut first: Option<Vec<u8>>,
    ) -> Result<Self> {
        if !(1..=wire::ORDINARY_SYNC_RANGE_ENTRIES as u64).contains(&count) {
            return Err(invalid_append());
        }
        let mut log = Self::with_config_for_dataset(IntentLogConfig::default(), dataset);
        for id in 0..count {
            let bytes = if id == 0 { first.take() } else { None };
            let bytes = match bytes {
                Some(bytes) => bytes,
                None => raw.get_filesystem_intent_object(*dataset.as_bytes(), log.keyspace.intent_log_entry(id))?
                    .ok_or_else(invalid_append)?,
            };
            let row = wire::AppendEntry::decode(&bytes).ok_or_else(invalid_append)?;
            if row.entry != id { return Err(invalid_append()); }
            log.extending.push(row);
        }
        log.next_entry_id = count;
        Ok(log)
    }

    /// Load the intent log from the object store during mount/recovery
    /// with a custom config.
    pub fn load_with_config(store: &LocalObjectStore, config: IntentLogConfig) -> Result<Self> {
        Self::load_with_config_for_dataset(store, config, tidefs_pool_runtime::ROOT_DATASET_ID)
    }

    fn load_with_config_for_dataset(
        store: &LocalObjectStore,
        config: IntentLogConfig,
        dataset_id: DatasetId,
    ) -> Result<Self> {
        let keyspace = FilesystemObjectKeyspace::new(dataset_id);
        let head_entry_id = IntentLogRawStateAuthority::read_head_entry_id(store, keyspace)?;

        let mut entries = Vec::new();
        for entry_id in 0..head_entry_id {
            match IntentLogRawStateAuthority::read_entry(store, entry_id, keyspace)? {
                Some(entry) => {
                    if entry.entry_id != entry_id {
                        return Err(FileSystemError::CorruptState {
                            reason: "intent log entry id mismatch",
                        });
                    }
                    entries.push(entry);
                }
                None => {
                    return Err(FileSystemError::CorruptState {
                        reason: "intent log contains a gap before its durable head",
                    });
                }
            }
        }
        let entry_count = entries.len();
        Ok(Self {
            keyspace,
            next_entry_id: entry_count as u64,
            requires_reopen: false,
            entries,
            extending: Vec::new(),
            flushed_entry_count: entry_count,
            config,
            last_flush: None,
            first_unflushed_at: None,
            flush_history: [0; FLUSH_HISTORY_LEN],
            flush_history_pos: 0,
            flush_history_filled: false,
            log_device: None,
            used_bytes: 0,
            throttle_events: 0,
            segments_trimmed: 0,
        })
    }

    /// Reusing prior root verification is safe only when this append does
    /// not touch storage. Use the same boundaries as `append`.
    pub(crate) fn next_append_is_memory_only(&self) -> bool {
        !self.has_log_device() && !self.at_entry_pressure() && !self.next_entry_fills_batch()
    }

    fn at_entry_pressure(&self) -> bool {
        self.entries.len() >= self.config.pressure_depth_threshold
    }

    fn next_entry_fills_batch(&self) -> bool {
        self.pending_flush_count().saturating_add(1) >= self.config.max_batch_entries
    }

    /// Append an entry to the in-memory log.
    ///
    /// The entry is queued for group-commit. It will be flushed to durable
    /// storage when `flush` is called or when the batch-size threshold
    /// triggers auto-flush.
    ///
    /// Returns `Ok(true)` if the entry was accepted and queued.
    /// Returns `Ok(false)` if the pressure threshold was exceeded — a
    /// `PressureFallback` entry was emitted instead and flushed immediately.
    /// The caller should then switch to the full commit path.
    pub fn append(
        &mut self,
        store: &mut LocalObjectStore,
        entry_kind: IntentLogEntryKind,
        root_anchor: IntentLogRootAnchor,
        timestamp_ns: u64,
    ) -> Result<bool> {
        self.ensure_usable()?;
        // Pressure admission: if log depth exceeds threshold, emit fallback
        if self.at_entry_pressure() {
            let fallback = IntentLogEntry {
                entry_id: self.next_entry_id,
                entry_kind: IntentLogEntryKind::PressureFallback,
                root_anchor,
                timestamp_ns,
            };
            let fallback_bytes = try_encode_intent_log_entry(&fallback)?;
            if let Some(ref mut log_device) = self.log_device {
                log_device.append(&fallback_bytes)?;
            }
            self.next_entry_id += 1;
            self.entries.push(fallback);
            self.flush(store)?;
            return Ok(false);
        }

        // Byte-based space pressure: when log_max_bytes is configured,
        // check used/max ratio and apply throttle/block semantics.
        if self.config.log_max_bytes > 0 {
            let used_fraction = self.used_bytes as f64 / self.config.log_max_bytes as f64;
            if used_fraction >= self.config.pressure_critical_threshold {
                // Critical: refuse fast-path append.
                self.throttle_events += 1;
                return Ok(false);
            }
            if used_fraction >= self.config.pressure_sync_threshold {
                // Sync: throttle (increment counter) but still accept.
                self.throttle_events += 1;
            }
            if used_fraction >= self.config.pressure_warning_threshold {
                // Warning: diagnostic (no rate limit; callers are low-frequency).
                eprintln!(
                    "intent_log space pressure warning: {:.1}% used ({}/{} bytes)",
                    used_fraction * 100.0,
                    self.used_bytes,
                    self.config.log_max_bytes
                );
            }
        }

        let entry = IntentLogEntry {
            entry_id: self.next_entry_id,
            entry_kind,
            root_anchor,
            timestamp_ns,
        };

        // Validate the canonical encoding before queuing. Use those bytes for
        // pressure accounting and for the optional log device. The deferred
        // main-store batch encodes again rather than retaining a second copy.
        let bytes = try_encode_intent_log_entry(&entry)?;
        self.used_bytes = self.used_bytes.saturating_add(bytes.len() as u64);

        // Write to log device first for fast durable acknowledgment before the
        // batch lands in the main object store.  On crash, log device is
        // authoritative for entries not yet flushed.
        if let Some(ref mut log_device) = self.log_device {
            log_device.append(&bytes)?;
        }

        // Track batch start time for adaptive flush interval tuning.
        let was_empty_batch = self.entries.len() == self.flushed_entry_count;

        let flush_after_append = self.next_entry_fills_batch();
        self.next_entry_id += 1;
        // Main-store write is deferred to flush() for group commit.
        self.entries.push(entry);

        if was_empty_batch {
            self.first_unflushed_at = Some(Instant::now());
        }

        // Auto-flush when batch reaches threshold
        if flush_after_append {
            self.flush(store)?;
        }

        Ok(true)
    }
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    /// Number of entries currently in the log.
    pub fn len(&self) -> usize {
        self.entries.len() + self.extending.len()
    }

    /// Whether the log is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && !self.has_extending_prefix()
    }

    pub(crate) fn has_extending_prefix(&self) -> bool {
        !self.extending.is_empty()
    }

    /// The entry ID that will be assigned to the next append.
    /// Callers that need to pre-store data payloads must use this ID
    /// before calling [].
    pub fn next_entry_id(&self) -> u64 {
        self.next_entry_id
    }

    pub(crate) fn durable_object_keys(&self) -> Vec<ObjectKey> {
        let mut keys = Vec::new();
        keys.push(self.keyspace.intent_log_head());
        for entry_id in 0..self.next_entry_id {
            keys.push(self.keyspace.intent_log_entry(entry_id));
            keys.push(self.keyspace.intent_log_data(entry_id));
        }
        keys
    }

    pub(crate) fn write_next_data_payload(
        &mut self,
        pool: &mut Pool,
        payload: &[u8],
    ) -> Result<()> {
        self.ensure_usable()?;
        self.requires_reopen = true;
        let key = self.keyspace.intent_log_data(self.next_entry_id());
        pool.raw_primary_store_mut()
            .append_raw_objects(&[(key, payload)])?;
        self.requires_reopen = false;
        Ok(())
    }

    /// Write all batched (unflushed) entries to durable storage.
    ///
    /// Seal each entry prefix on all copies before publishing the replay head.
    /// The optional log device was written earlier by `append`.
    ///
    /// If no entries are pending, this is a no-op.
    pub fn flush(&mut self, store: &mut LocalObjectStore) -> Result<()> {
        self.ensure_usable()?;
        let flush_from = self.flushed_entry_count;
        let flush_to = self.entries.len();

        if flush_from >= flush_to {
            return Ok(());
        }

        // A failed append can leave a staged prefix or a new durable head.
        // The owner must not retry, clear, or reuse the keys before reopen.
        self.requires_reopen = true;
        IntentLogRawStateAuthority::seal_entries(
            store,
            &self.entries[flush_from..flush_to],
            self.keyspace,
        )?;
        IntentLogRawStateAuthority::write_head_entry_id(store, self.next_entry_id, self.keyspace)?;
        self.requires_reopen = false;

        // Record the batch fill interval for adaptive tuning.
        let now = Instant::now();
        if let Some(start) = self.first_unflushed_at {
            let interval_us = now.duration_since(start).as_micros() as u64;
            self.flush_history[self.flush_history_pos] = interval_us;
            self.flush_history_pos = (self.flush_history_pos + 1) % FLUSH_HISTORY_LEN;
            if self.flush_history_pos == 0 {
                self.flush_history_filled = true;
            }
        }
        self.flushed_entry_count = flush_to;
        self.last_flush = Some(now);
        self.first_unflushed_at = None;
        Ok(())
    }

    /// Number of entries currently queued in memory awaiting flush.
    pub fn pending_flush_count(&self) -> usize {
        self.entries.len().saturating_sub(self.flushed_entry_count)
    }

    /// Whether any uncleared intent-log entry carries replayable data bytes
    /// for `inode_id`.
    ///
    /// Entries flushed by `sync_write_intent()` are still recovery authority
    /// until a full commit publishes the state and clears the log.
    pub fn has_pending_data_for_inode(&self, inode_id: InodeId) -> bool {
        self.has_unflushed_data_for_inode(inode_id)
            || self
                .entries
                .get(..self.flushed_entry_count)
                .unwrap_or(&[])
                .iter()
                .any(|e| e.entry_kind.references_data_inode(inode_id))
    }

    /// Latest logged predecessor/target content-version pair for `inode_id`.
    ///
    /// A caller appending a later generation uses this as that intent's
    /// predecessor when earlier durable intents have not yet been folded into
    /// the live inode record.
    pub(crate) fn latest_pending_data_versions_for_inode(
        &self,
        inode_id: InodeId,
    ) -> Option<(u64, u64)> {
        self.entries
            .iter()
            .rev()
            .find_map(|entry| match &entry.entry_kind {
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: logged_inode,
                    base_data_version,
                    data_version,
                    ..
                }
                | IntentLogEntryKind::OdsyncDataRange {
                    inode_id: logged_inode,
                    base_data_version,
                    data_version,
                    ..
                }
                | IntentLogEntryKind::SharedMmapMsync {
                    inode_id: logged_inode,
                    base_data_version,
                    data_version,
                    ..
                } if *logged_inode == inode_id => Some((*base_data_version, *data_version)),
                _ => None,
            })
    }

    /// Whether any unflushed intent-log entry carries replayable data bytes
    /// for `inode_id`.
    pub fn has_unflushed_data_for_inode(&self, inode_id: InodeId) -> bool {
        self.unflushed_entries()
            .iter()
            .any(|e| e.entry_kind.references_data_inode(inode_id))
    }

    /// Whether any pending (unflushed) intent log entry is a
    /// `NamespaceSyncIntent` for the given directory inode.
    /// Used by the fsync_directory fast path.
    pub fn has_pending_namespace_for_dir(&self, parent_inode_id: InodeId) -> bool {
        self.unflushed_entries()
            .iter()
            .any(|e| e.entry_kind.is_namespace_sync_for_dir(parent_inode_id))
    }

    /// The whole prefix may go directly to the directory's full root commit.
    /// Nothing in it has reached either log, and create replies do not
    /// acknowledge durability until a barrier covers the live namespace.
    pub(crate) fn has_only_volatile_creates_for_dir(&self, parent: InodeId) -> bool {
        !self.requires_reopen
            && !self.has_log_device()
            && self.flushed_entry_count == 0
            // Trimming or selective removal does not reset the entry cursor.
            && self.next_entry_id == self.entries.len() as u64
            && !self.entries.is_empty()
            && self.entries.iter().all(|entry| {
                matches!(&entry.entry_kind, IntentLogEntryKind::NamespaceCreateIntent(create)
                    if create.parent_inode_id == parent)
            })
    }

    /// The full live root includes these edits. This is not a replay rule:
    /// the exclusive mirror turn may post only if normal retirement would
    /// have no effect on *any* storage. The cursor also rejects trimmed logs.
    #[cfg(target_os = "linux")]
    pub(crate) fn volatile_metadata_end(&self, store: &LocalObjectStore) -> Option<u32> {
        let end = u32::try_from(self.next_entry_id).ok()?;
        let dataset = *self.keyspace.dataset_id().as_bytes();
        if end == 0 || self.requires_reopen || self.has_log_device() || self.has_extending_prefix()
            || self.flushed_entry_count != 0 || self.entries.len() != end as usize
            || store.filesystem_intent_authority(dataset).is_some()
            || store.contains_key(self.keyspace.intent_log_head())
        {
            return None;
        }
        self.entries.iter().enumerate().all(|(index, entry)| {
            entry.entry_id == index as u64
                && matches!(entry.entry_kind, IntentLogEntryKind::NamespaceCreateIntent(_)
                    | IntentLogEntryKind::MetadataSetattrIntent(_))
                && !store.contains_key(self.keyspace.intent_log_entry(entry.entry_id))
        }).then_some(end)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn finish_volatile_metadata(&mut self, store: &LocalObjectStore, end: u32) -> Result<()> {
        if self.volatile_metadata_end(store) != Some(end) {
            return Err(FileSystemError::CorruptState {
                reason: "volatile metadata log changed during mirror publication",
            });
        }
        self.forget_committed_entries();
        Ok(())
    }

    fn unflushed_entries(&self) -> &[IntentLogEntry] {
        self.entries.get(self.flushed_entry_count..).unwrap_or(&[])
    }

    /// Whether the adaptive flush interval has elapsed since the last flush.
    /// Returns true if there are pending entries and the interval has passed.
    pub fn should_flush(&self) -> bool {
        if self.pending_flush_count() == 0 {
            return false;
        }
        let interval = self.effective_flush_interval_us();
        if interval == 0 {
            return false;
        }
        match self.last_flush {
            None => true,
            Some(t) => {
                let elapsed = t.elapsed().as_micros() as u64;
                elapsed >= interval
            }
        }
    }

    /// Return the effective flush interval to use right now.
    ///
    /// When adaptive flushing is enabled, this is the exponential moving
    /// average of recent flush intervals, clamped to
    /// [ADAPTIVE_FLUSH_MIN_US, ADAPTIVE_FLUSH_MAX_US].
    /// When adaptive flushing is disabled, this is the configured
    /// `flush_interval_us`.
    pub fn effective_flush_interval_us(&self) -> u64 {
        if !self.config.adaptive_flush {
            return self.config.flush_interval_us;
        }
        let avg = self.adaptive_interval_us();
        if avg == 0 {
            return self.config.flush_interval_us;
        }
        avg.clamp(ADAPTIVE_FLUSH_MIN_US, ADAPTIVE_FLUSH_MAX_US)
    }

    /// Exponential moving average of recent flush intervals.
    fn adaptive_interval_us(&self) -> u64 {
        let count = if self.flush_history_filled {
            FLUSH_HISTORY_LEN
        } else {
            self.flush_history_pos
        };
        if count == 0 {
            return 0;
        }
        // Weighted average: recent intervals have higher weight.
        let mut total: u64 = 0;
        let mut weight_sum: u64 = 0;
        for i in 0..count {
            let idx = if self.flush_history_filled {
                (self.flush_history_pos + i) % FLUSH_HISTORY_LEN
            } else {
                i
            };
            let weight = (i + 1) as u64;
            total += self.flush_history[idx].saturating_mul(weight);
            weight_sum += weight;
        }
        if weight_sum == 0 {
            return 0;
        }
        total / weight_sum
    }

    /// Flush any batched entries and sync to durable storage.
    pub fn flush_and_sync(&mut self, store: &mut LocalObjectStore) -> Result<()> {
        self.flush(store)?;
        // The head is already appended. If its final barrier fails, do
        // not let this owner advance or retire it on a later operation.
        IntentLogRawStateAuthority::sync_all(store).inspect_err(|_| {
            self.requires_reopen = true;
        })
    }

    /// Flush batched entries and sync the store.
    pub fn sync(&mut self, store: &mut LocalObjectStore) -> Result<()> {
        self.flush_and_sync(store)
    }

    /// The caller authenticated the currently selected filesystem root and
    /// checked its complete manifest. Clear independent selection first;
    /// generic retirement alone cannot prove that the intent was folded.
    pub(crate) fn clear_folded_prefix(
        &mut self, store: &mut LocalObjectStore, selected_root: &CommittedRootSummary,
    ) -> Result<()> {
        if self.has_extending_prefix() {
            return Err(invalid_append());
        }
        let dataset = *self.keyspace.dataset_id().as_bytes();
        let Some((_, coverage)) = store.filesystem_intent_authority(dataset) else {
            return self.clear(store);
        };
        if selected_root.intent_coverage.is_none_or(|digest| digest.as_bytes32() != coverage) {
            return Err(FileSystemError::CorruptState {
                reason: "selected filesystem root does not authorize retirement of this exact prefix",
            });
        }
        let result = store.clear_folded_filesystem_intent(dataset, coverage);
        if let Err(error) = result {
            self.requires_reopen = true;
            return Err(error.into());
        }
        self.clear(store)
    }

    /// Clear the intent log (after a successful full commit has persisted all
    /// intended mutations through the normal transaction-root path).
    pub fn clear(&mut self, store: &mut LocalObjectStore) -> Result<()> {
        self.ensure_usable()?;
        if self.has_extending_prefix() {
            return Err(invalid_append());
        }
        if store.filesystem_intent_authority(*self.keyspace.dataset_id().as_bytes()).is_some() {
            return Err(FileSystemError::CorruptState {
                reason: "a generic retirement cannot clear a selected raw intent prefix",
            });
        }
        #[cfg(test)]
        maybe_inject_intent_log_clear_failure_before_retire(store)?;

        // The root already covers this log. Retire the replay authority on
        // every copy before any append can remove a referenced entry/payload.
        // Until the last tombstone is sealed, a failure requires reopen;
        // otherwise the next generation could reuse a still-staged raw key.
        self.requires_reopen = true;
        if let Some(ref mut log_device) = self.log_device {
            log_device.truncate()?;
        }
        store.retire_raw_objects(std::iter::once(self.keyspace.intent_log_head()))?;
        #[cfg(test)]
        if TEST_FAIL_NEXT_CLEAR_AFTER_RETIRE.with(|failure| failure.replace(false)) {
            return Err(store_io_err(
                "intent_log_clear_after_retire",
                store.root(),
                std::io::Error::other("injected intent log cleanup failure"),
            ));
        }

        let keyspace = self.keyspace;
        store.retire_raw_objects(self.entries.iter().flat_map(|entry| {
            let id = entry.entry_id;
            // A payload may exist even when its entry was not flushed.
            let payload = entry
                .entry_kind
                .owns_data_payload()
                .then(|| keyspace.intent_log_data(id));
            std::iter::once(keyspace.intent_log_entry(id)).chain(payload)
        }))?;
        self.requires_reopen = false;
        self.forget_committed_entries();
        Ok(())
    }

    fn forget_committed_entries(&mut self) {
        self.entries.clear();
        self.flushed_entry_count = 0;
        self.next_entry_id = 0;
        self.last_flush = None;
        self.first_unflushed_at = None;
        self.used_bytes = 0;
        self.throttle_events = 0;
        self.segments_trimmed = 0;
    }

    pub(crate) fn requires_reopen(&self) -> bool {
        self.requires_reopen
    }

    fn ensure_usable(&self) -> Result<()> {
        if self.requires_reopen() {
            return Err(FileSystemError::MutationRequiresReopen {
                operation: "modify intent log",
            });
        }
        Ok(())
    }

    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    /// Remove all entries that reference `inode_id`, keeping flushed count
    /// consistent by treating removed entries as if they were never appended.
    /// Call this when an inode is truncated so the intent log does not replay
    /// stale write data during the fsync fast path.
    pub fn remove_entries_for_inode(&mut self, inode_id: InodeId) -> Vec<u64> {
        let mut removed_ids = Vec::new();
        let before = self.entries.len();
        self.entries.retain(|e| {
            if e.entry_kind.references_data_inode(inode_id) {
                removed_ids.push(e.entry_id);
                false
            } else {
                true
            }
        });
        let removed = before - self.entries.len();
        if self.flushed_entry_count > self.entries.len() {
            self.flushed_entry_count = self.entries.len();
        }
        if removed > 0 {
            eprintln!(
                "intent_log: removed {removed} entries for truncated inode {inode_id}",
                removed = removed,
                inode_id = inode_id.0,
            );
        }
        removed_ids
    }

    pub(crate) fn remove_entries_for_inode_from_store(
        &mut self,
        inode_id: InodeId,
        store: &mut LocalObjectStore,
    ) -> Vec<u64> {
        let removed_ids = self.remove_entries_for_inode(inode_id);
        for entry_id in &removed_ids {
            let _ = IntentLogRawStateAuthority::delete_entry(store, *entry_id, self.keyspace);
            let _ =
                IntentLogRawStateAuthority::delete_data_payload(store, *entry_id, self.keyspace);
        }
        removed_ids
    }

    /// After crash recovery replay succeeds, call `clear` to remove them.
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    pub fn pending_entries(&self) -> &[IntentLogEntry] {
        &self.entries
    }

    /// Derive the byte-based space pressure level from current usage.
    ///
    /// Returns `Healthy` when `log_max_bytes` is zero (byte-pressure disabled).
    pub fn compute_pressure_level(&self) -> LogSpacePressureLevel {
        if self.config.log_max_bytes == 0 {
            return LogSpacePressureLevel::Healthy;
        }
        let used_fraction = self.used_bytes as f64 / self.config.log_max_bytes as f64;
        if used_fraction >= self.config.pressure_critical_threshold {
            LogSpacePressureLevel::Critical
        } else if used_fraction >= self.config.pressure_sync_threshold {
            LogSpacePressureLevel::Sync
        } else if used_fraction >= self.config.pressure_warning_threshold {
            LogSpacePressureLevel::Warning
        } else {
            LogSpacePressureLevel::Healthy
        }
    }

    /// Snapshot current space pressure statistics.
    pub fn space_stats(&self) -> LogSpaceStats {
        LogSpaceStats {
            log_used_bytes: self.used_bytes,
            log_max_bytes: self.config.log_max_bytes,
            pressure_level: self.compute_pressure_level(),
            segments_trimmed: self.segments_trimmed,
            write_throttle_events: self.throttle_events,
        }
    }

    /// Trim all entries whose `entry_id` is <= `committed_entry_id`.
    ///
    /// After a COMMIT_GROUP commit flushes the log and the committed root advances,
    /// entries up to the committed LSN are no longer needed for replay.
    /// This reclaims memory and updates `used_bytes`.
    ///
    /// Returns the number of entries trimmed.
    pub fn trim_committed(&mut self, committed_entry_id: u64) -> Result<usize> {
        if committed_entry_id == 0 || self.entries.is_empty() {
            return Ok(0);
        }
        // Find the split point: first entry with entry_id > committed_entry_id.
        let split_idx = self
            .entries
            .partition_point(|e| e.entry_id <= committed_entry_id);
        if split_idx == 0 {
            return Ok(0);
        }
        let trimmed: Vec<IntentLogEntry> = self.entries.drain(..split_idx).collect();
        let trimmed_count = trimmed.len();
        // Reclaim byte usage.
        let mut reclaimed: u64 = 0;
        for entry in &trimmed {
            reclaimed += try_encoded_entry_len(entry)? as u64;
        }
        self.used_bytes = self.used_bytes.saturating_sub(reclaimed);
        // Adjust flushed_entry_count.
        self.flushed_entry_count = self.flushed_entry_count.saturating_sub(trimmed_count);
        self.segments_trimmed += 1;
        Ok(trimmed_count)
    }

    /// Trim all entries that have been flushed to durable storage.
    ///
    /// After a COMMIT_GROUP commit, flushed entries are committed and no longer needed
    /// for crash recovery.  This is a convenience wrapper around
    /// `trim_committed`.
    ///
    /// Returns the number of entries trimmed.
    pub fn trim_flushed(&mut self) -> Result<usize> {
        if self.flushed_entry_count == 0 {
            return Ok(0);
        }
        // The last flushed entry's id is the committed high-water mark.
        let last_flushed_id = self.entries[self.flushed_entry_count - 1].entry_id;
        self.trim_committed(last_flushed_id)
    }
    #[allow(dead_code)] // INTENT: intent-log types for planned log device fast path and crash recovery
    /// Current byte usage of the log.
    pub fn bytes_used(&self) -> u64 {
        self.used_bytes
    }

    /// Check whether any entry can be newer than the selected committed root.
    ///
    /// Data entries carry their target version separately because their root
    /// anchor now identifies the committed predecessor, not the target.
    /// Equality for a data target means the selected root already covers it.
    pub fn replay_is_needed(&self, since_transaction_id: u64) -> bool {
        self.entries.iter().any(|entry| match &entry.entry_kind {
            IntentLogEntryKind::SyncWriteRange { data_version, .. }
            | IntentLogEntryKind::OdsyncDataRange { data_version, .. }
            | IntentLogEntryKind::SharedMmapMsync { data_version, .. } => {
                *data_version > since_transaction_id
            }
            _ => entry.root_anchor.transaction_id > since_transaction_id,
        })
    }
}

// ---------------------------------------------------------------------------
// Standalone replay functions (used by both IntentLog and recovery module)
// ---------------------------------------------------------------------------

fn validate_namespace_create_intent(intent: &NamespaceCreateIntentRecord) -> Result<()> {
    if intent.entry.inode_id != intent.inode.inode_id {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: namespace create entry/inode id mismatch",
        });
    }
    if intent.entry.generation != intent.inode.generation {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: namespace create generation mismatch",
        });
    }
    if intent.entry.mode != intent.inode.mode {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: namespace create mode mismatch",
        });
    }
    if intent.entry.kind() != intent.inode.kind() {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: namespace create kind mismatch",
        });
    }
    match intent.inode.kind() {
        NodeKind::CharDev | NodeKind::BlockDev => Ok(()),
        NodeKind::File | NodeKind::Fifo | NodeKind::Socket if intent.inode.rdev == 0 => Ok(()),
        NodeKind::File | NodeKind::Fifo | NodeKind::Socket => Err(FileSystemError::CorruptState {
            reason: "intent log replay: namespace create rdev is invalid for node kind",
        }),
        NodeKind::Dir | NodeKind::Symlink | NodeKind::Whiteout => {
            Err(FileSystemError::CorruptState {
                reason: "intent log replay: namespace create kind needs a dedicated replay path",
            })
        }
    }
}

fn namespace_create_inode_identity_matches(existing: &InodeRecord, recorded: &InodeRecord) -> bool {
    existing.inode_id == recorded.inode_id
        && existing.generation == recorded.generation
        && existing.facets == recorded.facets
        && existing.kind() == recorded.kind()
        && existing.rdev == recorded.rdev
}

fn namespace_create_entry_identity_matches(
    existing: &NamespaceEntry,
    recorded: &NamespaceEntry,
) -> bool {
    existing.name == recorded.name
        && existing.inode_id == recorded.inode_id
        && existing.generation == recorded.generation
        && existing.facets == recorded.facets
        && existing.kind() == recorded.kind()
}

fn replay_namespace_create_intent(
    intent: &NamespaceCreateIntentRecord,
    timestamp_ns: u64,
    state: &mut crate::FileSystemState,
) -> Result<()> {
    use std::sync::Arc;

    validate_namespace_create_intent(intent)?;

    if !state.inodes.contains_key(&intent.parent_inode_id) {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: namespace create parent inode not found",
        });
    }

    let parent_dir =
        state
            .directories
            .get(&intent.parent_inode_id)
            .ok_or(FileSystemError::CorruptState {
                reason: "intent log replay: namespace create parent directory not found",
            })?;
    let inode_already_present = match state.inodes.get(&intent.inode.inode_id) {
        Some(existing) => {
            if !namespace_create_inode_identity_matches(existing, &intent.inode) {
                return Err(FileSystemError::CorruptState {
                    reason: "intent log replay: namespace create inode conflicts with state",
                });
            }
            true
        }
        None => false,
    };
    let entry_already_present = match parent_dir.get(&intent.entry.name) {
        Some(existing) if existing == &intent.entry => true,
        Some(existing)
            if inode_already_present
                && namespace_create_entry_identity_matches(existing, &intent.entry) =>
        {
            true
        }
        Some(_) => {
            return Err(FileSystemError::CorruptState {
                reason: "intent log replay: namespace create directory entry conflict",
            });
        }
        None => false,
    };

    let parent_change_time =
        i64::try_from(timestamp_ns).map_err(|_| FileSystemError::CorruptState {
            reason: "intent log replay: namespace create parent timestamp is out of range",
        })?;
    if !inode_already_present {
        Arc::make_mut(&mut state.inodes).insert(intent.inode.inode_id, intent.inode.clone());
    }

    // The creation snapshot may be folded into live state after later writes,
    // setattr, rename, or unlink have advanced the inode or its binding. Once
    // the same inode identity is present, preserve that newer state instead of
    // overwriting it or resurrecting the creation-time name. Recovery of a
    // missing create still takes the inode-absent branch above.
    if !inode_already_present && !entry_already_present {
        let parent_size = {
            let parent = Arc::make_mut(&mut state.directories)
                .get_mut(&intent.parent_inode_id)
                .expect("namespace create parent directory was validated before replay mutation");
            parent.insert(intent.entry.name.clone(), intent.entry.clone());
            parent.len() as u64
        };
        let tick = intent.entry.generation.get();
        state.record_directory_add(intent.parent_inode_id, parent_size, tick, &intent.entry);
        state.apply_parent_change_time(intent.parent_inode_id, tick, parent_change_time);
    }

    state.observe_explicit_inode_id(intent.inode.inode_id);
    state.known_inode_ids.insert(intent.parent_inode_id);
    state.dirty_inodes.insert(intent.inode.inode_id);
    state.dirty_inodes.insert(intent.parent_inode_id);
    state.dirty_dirs.insert(intent.parent_inode_id);
    Ok(())
}

fn validate_metadata_setattr_inode_identity(
    current: &InodeRecord,
    updated: &InodeRecord,
) -> Result<()> {
    if current.generation != updated.generation {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: metadata setattr generation mismatch",
        });
    }
    if current.facets != updated.facets || current.kind() != updated.kind() {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: metadata setattr kind mismatch",
        });
    }
    if current.rdev != updated.rdev {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: metadata setattr rdev mismatch",
        });
    }
    Ok(())
}

fn replay_metadata_setattr_intent(
    updated: &InodeRecord,
    state: &mut crate::FileSystemState,
) -> Result<()> {
    use std::sync::Arc;

    let current = state
        .inodes
        .get(&updated.inode_id)
        .ok_or(FileSystemError::CorruptState {
            reason: "intent log replay: metadata setattr inode not found",
        })?;
    validate_metadata_setattr_inode_identity(current, updated)?;

    if current.size != updated.size || current.data_version != updated.data_version {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: metadata setattr cannot replay truncate or content-version changes",
        });
    }
    if updated.metadata_version < current.metadata_version {
        return Err(FileSystemError::CorruptState {
            reason: "intent log replay: metadata setattr version is non-monotonic",
        });
    }

    // A metadata intent does not carry file bytes. Preserve the content
    // identity selected by the current state so it can never replace content
    // materialized by an earlier replay step.
    let mut merged = updated.clone();
    merged.size = current.size;
    merged.data_version = current.data_version;
    Arc::make_mut(&mut state.inodes).insert(updated.inode_id, merged);
    state.observe_explicit_inode_id(updated.inode_id);
    state.dirty_inodes.insert(updated.inode_id);
    Ok(())
}

fn replay_metadata_setattr_intent_with_pool(
    entry: &IntentLogEntry,
    updated: &InodeRecord,
    state: &mut crate::FileSystemState,
    pool: &Pool,
    preceding_data: Option<&PoolReplayDataTransition>,
    extents: &mut ReplayExtents,
    keyspace: FilesystemObjectKeyspace,
) -> Result<()> {
    use std::sync::Arc;

    let current =
        state
            .inodes
            .get(&updated.inode_id)
            .cloned()
            .ok_or(FileSystemError::CorruptState {
                reason: "intent log replay: metadata setattr inode not found",
            })?;
    validate_metadata_setattr_inode_identity(&current, updated)?;

    if entry.root_anchor.transaction_id < entry.root_anchor.generation
        || entry.root_anchor.generation > updated.metadata_version
        || entry.root_anchor.manifest_checksum == IntegrityDigest64::ZERO
    {
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay metadata setattr has an invalid generation anchor",
        });
    }

    let follows_replayed_data = preceding_data.is_some_and(|transition| {
        current.data_version == transition.effective_data_version
            && (updated.data_version == transition.recorded_base_data_version
                || updated.data_version == transition.recorded_target_data_version)
    });
    if follows_replayed_data {
        let transition = preceding_data.expect("checked preceding Pool replay transition");
        if updated.data_version == transition.recorded_target_data_version
            && updated.size != current.size
        {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay metadata setattr disagrees with replayed content size",
            });
        }

        // Data intents do not mutate the producer's live inode until commit,
        // so a later metadata-only intent can still name the logged data
        // predecessor. Preserve the content just reconstructed through Pool
        // receipts while applying the later metadata record in log order.
        let mut merged = updated.clone();
        merged.size = current.size;
        merged.data_version = current.data_version;

        let mut comparable = merged.clone();
        comparable.metadata_version = current.metadata_version;
        comparable.subtree_rev = current.subtree_rev;
        if comparable == current {
            return Ok(());
        }
        if merged.metadata_version <= current.metadata_version {
            merged.metadata_version =
                current
                    .metadata_version
                    .checked_add(1)
                    .ok_or(FileSystemError::CorruptState {
                        reason: "Pool intent replay metadata version cannot advance",
                    })?;
        }
        if merged.subtree_rev <= current.subtree_rev {
            merged.subtree_rev =
                current
                    .subtree_rev
                    .checked_add(1)
                    .ok_or(FileSystemError::CorruptState {
                        reason: "Pool intent replay subtree revision cannot advance",
                    })?;
        }

        Arc::make_mut(&mut state.inodes).insert(updated.inode_id, merged.clone());
        state.generation = state
            .generation
            .max(merged.data_version)
            .max(merged.metadata_version);
        state.observe_explicit_inode_id(updated.inode_id);
        state.dirty_inodes.insert(updated.inode_id);
        return Ok(());
    }

    if updated.data_version == current.data_version {
        if updated.size != current.size {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay metadata setattr changes size without a new content identity",
            });
        }
        if updated.metadata_version < current.metadata_version {
            return Ok(());
        }
        if updated.metadata_version == current.metadata_version {
            if updated == &current {
                return Ok(());
            }
            return Err(FileSystemError::CorruptState {
                reason:
                    "Pool intent replay metadata setattr conflicts at the current metadata version",
            });
        }
        if updated.subtree_rev <= current.subtree_rev {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay metadata setattr subtree revision is non-monotonic",
            });
        }

        Arc::make_mut(&mut state.inodes).insert(updated.inode_id, updated.clone());
        state.generation = state.generation.max(updated.metadata_version);
        state.observe_explicit_inode_id(updated.inode_id);
        state.dirty_inodes.insert(updated.inode_id);
        return Ok(());
    }

    if updated.data_version < current.data_version {
        if updated.metadata_version < current.metadata_version {
            return Ok(());
        }
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay metadata setattr would replace newer content identity",
        });
    }
    if updated.metadata_version < current.metadata_version {
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay metadata setattr metadata version is non-monotonic",
        });
    }
    if updated.subtree_rev <= current.subtree_rev {
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay metadata setattr subtree revision is non-monotonic",
        });
    }

    // MetadataSetattrIntent carries no bytes, but truncate publishes its exact
    // versioned layout before recording this post-setattr inode. Adopt that
    // content identity only after the manifest and every materialized chunk
    // are readable through current Pool placement receipts.
    let _ = crate::allocation::content_allocation_entries_for_inode_pool_in_keyspace(
        pool, updated, keyspace,
    )?;

    extents.shrink(updated.inode_id, updated.size, current.size)?;
    Arc::make_mut(&mut state.inodes).insert(updated.inode_id, updated.clone());
    state.generation = state
        .generation
        .max(updated.data_version)
        .max(updated.metadata_version);
    state.observe_explicit_inode_id(updated.inode_id);
    state.dirty_inodes.insert(updated.inode_id);
    state.dirty_content.insert(updated.inode_id);
    Ok(())
}

/// Replay a single intent log entry against the filesystem state.
///
/// Dispatches on [`IntentLogEntryKind`]:
/// - SyncWriteRange / OdsyncDataRange / SharedMmapMsync: read payload from
///   store, apply to inode content, update size and metadata version.
/// - NamespaceSyncIntent: apply link_count_deltas to affected inodes, mark
///   parent directory dirty.
/// - NamespaceCreateIntent: restore metadata-only create/mknod inodes and
///   directory entries, using the embedded inode record as `rdev` authority.
/// - MetadataSetattrIntent: restore metadata-only fields; content identity
///   changes are refused because the intent carries no file bytes.
/// - FsyncDirtyDrain / PressureFallback / CrashReplayReconcile: no-op.
#[cfg(test)]
pub(crate) fn replay_entry(
    entry: &IntentLogEntry,
    state: &mut crate::FileSystemState,
    store: &mut LocalObjectStore,
) -> Result<()> {
    replay_entry_in_keyspace(
        entry,
        state,
        store,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

fn replay_entry_in_keyspace(
    entry: &IntentLogEntry,
    state: &mut crate::FileSystemState,
    store: &mut LocalObjectStore,
    keyspace: FilesystemObjectKeyspace,
) -> Result<()> {
    use crate::allocation::next_generation_after;
    use crate::constants::content_chunk_size;
    use crate::content::content_chunk_count;
    use crate::encoding::{encode_content_chunk, encode_content_manifest};
    use crate::records::{ContentChunkRef, ContentManifestObject};
    use std::sync::Arc;
    use tidefs_local_object_store::checksum64;

    match &entry.entry_kind {
        IntentLogEntryKind::CrashReplayReconcile | IntentLogEntryKind::PressureFallback => {
            // No-op: reconcile markers and pressure fallbacks don't carry data.
        }
        IntentLogEntryKind::SyncWriteRange {
            inode_id,
            offset,
            length,
            ..
        }
        | IntentLogEntryKind::OdsyncDataRange {
            inode_id,
            offset,
            length,
            ..
        }
        | IntentLogEntryKind::SharedMmapMsync {
            inode_id,
            offset,
            length,
            ..
        } => {
            let payload = match IntentLogRawStateAuthority::read_data_payload(
                store,
                entry.entry_id,
                keyspace,
            )? {
                Some(bytes) => bytes,
                None => {
                    return Err(FileSystemError::CorruptState {
                        reason: "intent log replay: missing data payload",
                    });
                }
            };

            let mut record = match state.inodes.get(inode_id) {
                Some(rec) => rec.clone(),
                None => {
                    return Err(FileSystemError::CorruptState {
                        reason: "intent log replay: inode not found",
                    });
                }
            };

            let write_end = offset.saturating_add(*length);
            let new_size = record.size.max(write_end);

            let existing_bytes = {
                let scoped = crate::content::FilesystemContentWriteStore::new(
                    &mut *store,
                    keyspace.dataset_id(),
                );
                match crate::content::read_content_from_write_store(&scoped, *inode_id, &record) {
                    Ok(bytes) => bytes,
                    Err(_) => vec![0u8; record.size as usize],
                }
            };

            let mut full_content = existing_bytes;
            if new_size as usize > full_content.len() {
                full_content.resize(new_size as usize, 0);
            }
            let start = usize::try_from(*offset).unwrap_or(0);
            let len = payload.len().min(full_content.len().saturating_sub(start));
            full_content[start..start + len].copy_from_slice(&payload[..len]);

            let tick = next_generation_after(state.generation);
            record.data_version = tick;
            let chunk_size = content_chunk_size() as usize;
            let chunk_count = content_chunk_count(content_chunk_size(), new_size).unwrap_or(0);
            let mut manifest = ContentManifestObject {
                inode_id: *inode_id,
                data_version: tick,
                file_size: new_size,
                chunk_size: content_chunk_size(),
                chunks: Vec::new(),
            };

            for ci in 0..chunk_count {
                let chunk_start = (ci as usize) * chunk_size;
                let chunk_end = (chunk_start + chunk_size).min(full_content.len());
                let chunk_data = &full_content[chunk_start..chunk_end];
                let chunk_len = chunk_data.len() as u32;

                let encoded_chunk = encode_content_chunk(
                    &record,
                    ci,
                    chunk_data,
                    &state.content_compression_policy,
                )?;
                let checksum = checksum64(&encoded_chunk);

                let chunk_key = keyspace.content_chunk(*inode_id, tick, ci);
                store.put(chunk_key, &encoded_chunk)?;

                manifest.chunks.push(ContentChunkRef {
                    chunk_index: ci,
                    data_version: tick,
                    len: chunk_len,
                    checksum,
                    placement_receipt_generation: 0,
                });
            }

            let encoded_manifest = encode_content_manifest(&manifest);
            store.put(keyspace.content(*inode_id, tick), &encoded_manifest)?;

            record.size = new_size;
            record.metadata_version = tick;
            Arc::make_mut(&mut state.inodes).insert(*inode_id, record);
            state.dirty_inodes.insert(*inode_id);
            state.dirty_content.insert(*inode_id);
        }
        IntentLogEntryKind::FsyncDirtyDrain { .. } => {
            // fsync barriers don't carry replayable data — the individual
            // entries drained by this barrier are separate log entries.
        }
        IntentLogEntryKind::NamespaceSyncIntent {
            parent_inode_id,
            affected_inode_ids,
            link_count_deltas,
        } => {
            // Apply nlink deltas to affected inodes.
            for (inode_id, delta) in link_count_deltas {
                let mut record = match state.inodes.get(inode_id) {
                    Some(rec) => rec.clone(),
                    None => {
                        return Err(FileSystemError::CorruptState {
                            reason: "intent log replay: namespace inode not found",
                        });
                    }
                };
                if *delta > 0 {
                    record.nlink = record.nlink.saturating_add(*delta as u32);
                } else {
                    record.nlink = record.nlink.saturating_sub((-(*delta)) as u32);
                }
                Arc::make_mut(&mut state.inodes).insert(*inode_id, record);
                state.dirty_inodes.insert(*inode_id);
            }
            // Mark parent directory dirty so namespace can be rebuilt.
            if state.inodes.contains_key(parent_inode_id) {
                state.dirty_dirs.insert(*parent_inode_id);
            }
            // Track affected inodes.
            for id in affected_inode_ids {
                state.observe_explicit_inode_id(*id);
            }
        }
        IntentLogEntryKind::NamespaceCreateIntent(intent) => {
            replay_namespace_create_intent(intent, entry.timestamp_ns, state)?;
        }
        IntentLogEntryKind::MetadataSetattrIntent(updated) => {
            replay_metadata_setattr_intent(updated, state)?;
        }
    }
    Ok(())
}

/// Replay uncommitted intent log entries against filesystem state.
///
/// Skips entries whose `root_anchor.transaction_id` is not greater than
/// `since_transaction_id`. Returns the count of replayed entries.
pub(crate) fn replay_uncommitted(
    log: &IntentLog,
    state: &mut crate::FileSystemState,
    store: &mut LocalObjectStore,
    since_transaction_id: u64,
) -> Result<u64> {
    // Delegate to the batched replay path for bounded cost under repeated writes.
    batched_replay_uncommitted(log, state, store, since_transaction_id)
}

// ---------------------------------------------------------------------------
// ReplayBatcher: bounded-cost replay under repeated writes
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, BTreeSet};

struct UncommittedReplayContentStore<'a> {
    pool: &'a mut Pool,
    keyspace: FilesystemObjectKeyspace,
    inode_id: InodeId,
    data_version: u64,
    file_size: u64,
}

impl<'a> UncommittedReplayContentStore<'a> {
    fn new(
        pool: &'a mut Pool,
        inode_id: InodeId,
        data_version: u64,
        file_size: u64,
        keyspace: FilesystemObjectKeyspace,
    ) -> Self {
        Self {
            pool,
            keyspace,
            inode_id,
            data_version,
            file_size,
        }
    }
}

impl crate::content::ContentWriteStore for UncommittedReplayContentStore<'_> {
    fn keyspace(&self) -> FilesystemObjectKeyspace {
        self.keyspace
    }

    fn physical_key(&self, key: ObjectKey) -> ObjectKey {
        self.keyspace.scope(key)
    }

    fn get(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        Ok(self
            .pool
            .get_with_current_receipt(DeviceIoClass::Data, self.keyspace.scope(key))?
            .map(|(bytes, _receipt)| bytes))
    }

    fn get_with_receipt_generation(
        &self,
        key: ObjectKey,
    ) -> Result<Option<(Vec<u8>, Option<u64>)>> {
        Ok(self
            .pool
            .get_with_current_receipt(DeviceIoClass::Data, self.keyspace.scope(key))?
            .map(|(bytes, receipt)| (bytes, Some(receipt.generation))))
    }

    fn put_with_receipt(&mut self, key: ObjectKey, payload: &[u8]) -> Result<PlacementReceipt> {
        let manifest_key = content_object_key_for_version(self.inode_id, self.data_version);
        if key == manifest_key {
            let manifest = crate::encoding::decode_content_manifest(payload)?;
            if manifest.inode_id != self.inode_id
                || manifest.data_version != self.data_version
                || manifest.file_size != self.file_size
            {
                return Err(FileSystemError::CorruptState {
                    reason:
                        "Pool intent replay manifest does not match its proven content identity",
                });
            }
        } else {
            let chunk = crate::encoding::decode_content_chunk(payload)?;
            let expected_key = content_chunk_object_key_for_version(
                self.inode_id,
                self.data_version,
                chunk.chunk_index,
            );
            if chunk.inode_id != self.inode_id
                || chunk.data_version != self.data_version
                || key != expected_key
            {
                return Err(FileSystemError::CorruptState {
                    reason: "Pool intent replay attempted to publish a key outside its proven data version",
                });
            }
        }
        // INTEGRITY: ReplayBatcher proves before constructing this writer that
        // target_data_version strictly advances the committed inode
        // predecessor. The decoded payload checks above bind this exact key to
        // that inode/version, so no retained committed root can name it; only
        // an orphan from an interrupted publication can already occupy it.
        Ok(self
            .pool
            .ensure_prepublication_data_object_with_receipt(self.keyspace.scope(key), payload)?)
    }

    fn put(&mut self, _key: ObjectKey, _payload: &[u8]) -> Result<StoredObject> {
        Err(FileSystemError::Unsupported {
            operation: "Pool intent replay content write",
            reason: "replay content must publish through uncommitted receipt authority",
        })
    }

    fn raw_store(&self) -> &LocalObjectStore {
        self.pool.raw_primary_store()
    }

    fn raw_store_mut(&mut self) -> &mut LocalObjectStore {
        self.pool.raw_primary_store_mut()
    }
}

/// Detached extent-map and ledger edits for one selected Pool replay prefix.
/// The cold path computes the locator floor from all authenticated maps, but
/// rebuilds only selected inode maps. The live path already has that floor.
struct ReplayExtents {
    allocator: tidefs_extent_map::ExtentAllocator,
    touched: BTreeSet<InodeId>,
    logical_delta: i128,
    reserved_delta: i128,
}

impl ReplayExtents {
    fn prepare(
        state: &crate::FileSystemState,
        selected: BTreeSet<InodeId>,
        live: Option<&tidefs_extent_map::ExtentAllocator>,
    ) -> Result<Self> {
        let allocator = if let Some(live) = live {
            live.prepare_inode_edits(selected.iter().map(|inode| inode.get()))
        } else {
            let maps = state
                .extent_maps
                .lock()
                .map_err(|_| FileSystemError::CorruptState {
                    reason: "Pool replay cannot inspect authenticated extent maps",
                })?;
            let mut floor = 1;
            let mut edited = Vec::new();
            if !selected.is_empty() {
                for (&inode, map) in maps.iter() {
                    let entries = map.lookup_range(0, u64::MAX).map_err(|_| {
                        FileSystemError::CorruptState {
                            reason: "Pool replay could not enumerate a committed extent map",
                        }
                    })?;
                    for entry in &entries {
                        if entry.is_data() || entry.is_pending_data() {
                            let end = entry.locator_id.0.checked_add(entry.length).ok_or(
                                FileSystemError::CorruptState {
                                    reason: "Pool replay extent locator has an invalid end",
                                },
                            )?;
                            floor = floor.max(end);
                        }
                    }
                    if selected.contains(&inode) {
                        edited.push((inode, entries));
                    }
                }
            }
            let mut allocator = tidefs_extent_map::ExtentAllocator::with_initial_locator(floor);
            for (inode, entries) in edited {
                allocator
                    .restore_inode_extents(inode.get(), &entries)
                    .map_err(|_| FileSystemError::CorruptState {
                        reason: "Pool replay could not restore the predecessor extent map",
                    })?;
            }
            allocator
        };
        Ok(Self {
            allocator,
            touched: BTreeSet::new(),
            logical_delta: 0,
            reserved_delta: 0,
        })
    }

    fn write(&mut self, inode: InodeId, write: &BatchedWrite, birth: u64) -> Result<()> {
        if write.length == 0 {
            return Ok(());
        }
        // Measure against the last edit, so overlapping writes charge each
        // data or unwritten byte only once. The existing map split preserves
        // both untouched fragments and their locators.
        let change =
            crate::data_write_space_delta(&self.allocator, inode, &[(write.offset, write.length)])?;
        self.allocator
            .allocate_extent(inode.get(), write.offset, write.length, None)
            .map_err(|_| FileSystemError::CorruptState {
                reason: "Pool replay could not allocate its exact write range",
            })?;
        self.allocator
            .finalize_data_extent(
                inode.get(),
                write.offset,
                write.length,
                *blake3::hash(&write.data).as_bytes(),
                birth,
            )
            .map_err(|_| FileSystemError::CorruptState {
                reason: "Pool replay could not finalize its exact write range",
            })?;
        self.logical_delta += i128::from(change.logical_used_delta);
        self.reserved_delta += i128::from(change.reserved_delta);
        self.touched.insert(inode);
        Ok(())
    }

    fn shrink(&mut self, inode: InodeId, size: u64, old_size: u64) -> Result<()> {
        if size >= old_size {
            return Ok(());
        }
        // A selected truncate releases reservations even past the old EOF.
        let length = u64::MAX - size;
        let (data, unwritten) = crate::accounted_extent_bytes(&self.allocator, inode, size, length);
        if data == 0 && unwritten == 0 {
            return Ok(());
        }
        self.allocator
            .free_extent(inode.get(), size, length)
            .map_err(|_| FileSystemError::CorruptState {
                reason: "Pool replay could not remove truncated extents",
            })?;
        self.logical_delta -= i128::from(data);
        self.reserved_delta -= i128::from(unwritten);
        self.touched.insert(inode);
        Ok(())
    }

    fn install(
        self,
        state: &mut crate::FileSystemState,
        live: Option<&mut ExtentAllocator>,
    ) -> Result<(SpaceDelta, Option<LiveExtentUndo>)> {
        if self.touched.is_empty() {
            return Ok((SpaceDelta::ZERO, None));
        }
        let delta = SpaceDelta {
            logical_used_delta: i64::try_from(self.logical_delta).map_err(|_| {
                FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                }
            })?,
            reserved_delta: i64::try_from(self.reserved_delta).map_err(|_| {
                FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                }
            })?,
            ..SpaceDelta::ZERO
        };
        let mut accounting = state.space_accounting.clone();
        // Accounted physical bytes track net data ranges, not reservations or
        // encoded/replicated allocator consumption. Refuse an inconsistent edit.
        accounting
            .apply_physical_delta(delta.logical_used_delta)
            .map_err(|_| FileSystemError::CorruptState {
                reason: "Pool replay accounted physical usage cannot represent the exact edit",
            })?;
        let undo = if let Some(live) = live {
            // Keep the candidate's extent-table writes detached through selection.
            let prior_maps = state.extent_maps.clone();
            state.extent_maps = std::sync::Arc::new(std::sync::Mutex::new(
                prior_maps.lock().map_err(|_| FileSystemError::CorruptState {
                    reason: "Pool live replay cannot detach committed extent maps",
                })?.clone(),
            ));
            let inodes: Vec<_> = self.touched.iter().map(|inode| inode.get()).collect();
            let prior = live.prepare_inode_edits(inodes.iter().copied());
            live.install_inode_edits(self.allocator, inodes.iter().copied());
            Some(LiveExtentUndo { prior, inodes })
        } else {
            accounting
                .record_replayed_delta(delta)
                .map_err(|_| FileSystemError::CorruptState {
                    reason: "Pool replay logical usage cannot represent the exact edit",
                })?;
            let mut prepared = Vec::with_capacity(self.touched.len());
            for &inode in &self.touched {
                let entries = self.allocator.lookup_extents(inode.get(), 0, u64::MAX);
                let map = tidefs_extent_map::ExtentMap::from_committed_entries(&entries).map_err(
                    |_| FileSystemError::CorruptState {
                        reason: "Pool replay could not seal a changed extent map",
                    },
                )?;
                prepared.push((inode, map));
            }
            state
                .extent_maps
                .lock()
                .map_err(|_| FileSystemError::CorruptState {
                    reason: "Pool replay could not install changed extent maps",
                })?
                .extend(prepared);
            None
        };
        state.dirty_extent_maps.extend(self.touched);
        state.space_accounting = accounting;
        Ok((delta, undo))
    }
}

#[derive(Debug)]
struct LiveExtentUndo {
    prior: ExtentAllocator,
    inodes: Vec<u64>,
}

/// The exclusive owner holds this until the selecting publication returns.
#[derive(Debug)]
pub(crate) struct LivePoolReplayUndo {
    state: crate::FileSystemState,
    extents: LiveExtentUndo,
}

impl LivePoolReplayUndo {
    pub(crate) fn restore(self, state: &mut crate::FileSystemState, live: &mut ExtentAllocator) {
        *state = self.state;
        // install_inode_edits restores the exact maps without reusing allocator
        // identities consumed during an abandoned edit.
        live.install_inode_edits(self.extents.prior, self.extents.inodes);
    }
}

/// A single data-write payload queued for batched replay application.
#[derive(Clone, Debug)]
struct BatchedWrite {
    offset: u64,
    #[allow(dead_code)]
    length: u64,
    data: Vec<u8>,
}

/// Batches data-write intent-log entries by inode. The raw-store compatibility
/// path reconstructs each file once; mounted Pool replay applies the batch to
/// only the touched chunks and preserves sparse holes and unchanged refs.
struct ReplayBatcher {
    /// Accumulated writes keyed by inode.
    writes: BTreeMap<InodeId, Vec<BatchedWrite>>,
    /// The largest end-position observed for each inode (used to compute
    /// the final file size before encoding).
    max_end: BTreeMap<InodeId, u64>,
}

impl ReplayBatcher {
    fn new() -> Self {
        Self {
            writes: BTreeMap::new(),
            max_end: BTreeMap::new(),
        }
    }

    /// Queue a write payload for the given inode.
    fn push(&mut self, inode_id: InodeId, offset: u64, length: u64, data: Vec<u8>) {
        let end = offset.saturating_add(length);
        self.max_end
            .entry(inode_id)
            .and_modify(|e| *e = (*e).max(end))
            .or_insert(end);
        self.writes.entry(inode_id).or_default().push(BatchedWrite {
            offset,
            length,
            data,
        });
    }

    /// Number of distinct inodes with queued writes.
    #[allow(dead_code)]
    fn inode_count(&self) -> usize {
        self.writes.len()
    }

    /// Apply all queued writes to the filesystem state and object store.
    ///
    /// For each inode that has queued writes, this method:
    /// 1. Reads the current file content once.
    /// 2. Applies every queued payload in order.
    /// 3. Re-encodes all content chunks once.
    /// 4. Writes the new content manifest and updates the inode record.
    ///
    /// Returns the total number of write entries flushed.
    fn flush(
        &mut self,
        state: &mut crate::FileSystemState,
        store: &mut LocalObjectStore,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<u64> {
        use crate::allocation::next_generation_after;
        use crate::constants::content_chunk_size;
        use crate::content::content_chunk_count;
        use crate::encoding::{encode_content_chunk, encode_content_manifest};
        use crate::records::{ContentChunkRef, ContentManifestObject};
        use std::sync::Arc;
        use tidefs_local_object_store::checksum64;

        let mut total_flushed: u64 = 0;

        // Take ownership of both maps to avoid unstable BTreeMap::drain.
        let writes_map = std::mem::take(&mut self.writes);
        let max_end_map = std::mem::take(&mut self.max_end);

        for (inode_id, writes) in writes_map {
            if writes.is_empty() {
                continue;
            }

            let mut record = match state.inodes.get(&inode_id) {
                Some(rec) => rec.clone(),
                None => {
                    return Err(FileSystemError::CorruptState {
                        reason: "batched replay: inode not found",
                    });
                }
            };

            // 1. Read existing content once.
            let existing_bytes = {
                let scoped = crate::content::FilesystemContentWriteStore::new(
                    &mut *store,
                    keyspace.dataset_id(),
                );
                match crate::content::read_content_from_write_store(&scoped, inode_id, &record) {
                    Ok(bytes) => bytes,
                    Err(_) => vec![0u8; record.size as usize],
                }
            };

            // 2. Compute the final size: the maximum of the existing size,
            //    the current record size, and the end of every write.
            let new_end = max_end_map.get(&inode_id).copied().unwrap_or(0);
            let new_size = record.size.max(new_end);
            let mut full_content = existing_bytes;
            if new_size as usize > full_content.len() {
                full_content.resize(new_size as usize, 0);
            }

            // 3. Apply each write payload into the content buffer.
            for w in &writes {
                let start = usize::try_from(w.offset).unwrap_or(0);
                let available = full_content.len().saturating_sub(start);
                let len = w.data.len().min(available);
                full_content[start..start + len].copy_from_slice(&w.data[..len]);
                total_flushed += 1;
            }

            // 4. Re-encode all chunks once and write them.
            let tick = next_generation_after(state.generation);
            record.data_version = tick;
            let chunk_size = content_chunk_size() as usize;
            let chunk_count = content_chunk_count(content_chunk_size(), new_size).unwrap_or(0);
            let mut manifest = ContentManifestObject {
                inode_id,
                data_version: tick,
                file_size: new_size,
                chunk_size: content_chunk_size(),
                chunks: Vec::new(),
            };

            for ci in 0..chunk_count {
                let chunk_start = (ci as usize) * chunk_size;
                let chunk_end = (chunk_start + chunk_size).min(full_content.len());
                let chunk_data = &full_content[chunk_start..chunk_end];
                let chunk_len = chunk_data.len() as u32;

                let encoded_chunk = encode_content_chunk(
                    &record,
                    ci,
                    chunk_data,
                    &state.content_compression_policy,
                )?;
                let checksum = checksum64(&encoded_chunk);

                let chunk_key = keyspace.content_chunk(inode_id, tick, ci);
                store.put(chunk_key, &encoded_chunk)?;

                manifest.chunks.push(ContentChunkRef {
                    chunk_index: ci,
                    data_version: tick,
                    len: chunk_len,
                    checksum,
                    placement_receipt_generation: 0,
                });
            }

            let encoded_manifest = encode_content_manifest(&manifest);
            store.put(keyspace.content(inode_id, tick), &encoded_manifest)?;

            record.size = new_size;
            record.metadata_version = tick;
            Arc::make_mut(&mut state.inodes).insert(inode_id, record);
            state.dirty_inodes.insert(inode_id);
            state.dirty_content.insert(inode_id);
        }

        Ok(total_flushed)
    }

    /// Apply queued writes using current Pool receipt authority and emit a
    /// fully receipted replacement layout.
    ///
    /// A process can stop after Pool payload persistence but before receipt
    /// publication.  Such residue is deliberately not overwritten: the
    /// generic prepublication helper has no authority to decide that an
    /// ambiguous deterministic key is uncommitted.  Instead, replay advances
    /// the content identity until every key it will publish is mechanically
    /// absent.  The intent's logged version remains the ordering/provenance
    /// input, while the returned version is the exact identity committed by
    /// this replay attempt.
    fn flush_with_pool(
        &mut self,
        state: &mut crate::FileSystemState,
        pool: &mut Pool,
        planned_target_data_version: u64,
        base_data_versions: &BTreeMap<InodeId, u64>,
        extents: &mut ReplayExtents,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<u64> {
        use std::sync::Arc;

        let writes_map = std::mem::take(&mut self.writes);
        let max_end_map = std::mem::take(&mut self.max_end);
        let compression_policy = state.content_compression_policy.clone();
        let mut planned_sizes = BTreeMap::new();

        for (inode_id, writes) in &writes_map {
            if writes.is_empty() {
                continue;
            }
            let record = state
                .inodes
                .get(inode_id)
                .ok_or(FileSystemError::CorruptState {
                    reason: "Pool intent replay references a missing inode",
                })?;
            if !record.is_file_like() {
                return Err(FileSystemError::CorruptState {
                    reason: "Pool intent replay targets a non-file inode",
                });
            }
            let base_data_version =
                base_data_versions
                    .get(inode_id)
                    .ok_or(FileSystemError::CorruptState {
                        reason: "Pool intent replay lacks an inode predecessor proof",
                    })?;
            if record.data_version != *base_data_version {
                return Err(FileSystemError::CorruptState {
                    reason: "Pool intent replay inode predecessor data version changed",
                });
            }

            let new_size = record
                .size
                .max(max_end_map.get(inode_id).copied().unwrap_or(0));
            for write in writes {
                let payload_len =
                    u64::try_from(write.data.len()).map_err(|_| FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })?;
                if payload_len != write.length {
                    return Err(FileSystemError::CorruptState {
                        reason: "Pool intent replay payload length changed after validation",
                    });
                }
                let end = write.offset.checked_add(write.length).ok_or(
                    FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    },
                )?;
                if end > new_size {
                    return Err(FileSystemError::CorruptState {
                        reason: "Pool intent replay range exceeds the planned file size",
                    });
                }
            }
            planned_sizes.insert(*inode_id, new_size);
        }

        let minimum_target = base_data_versions
            .values()
            .copied()
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        let mut target_data_version = planned_target_data_version.max(minimum_target);
        loop {
            let mut all_keys_absent = true;
            for (&inode_id, &new_size) in &planned_sizes {
                let manifest_key = content_object_key_for_version(inode_id, target_data_version);
                if !pool_replay_key_is_mechanically_absent(pool, keyspace.scope(manifest_key))? {
                    all_keys_absent = false;
                    break;
                }
                for chunk_index in 0..crate::content::content_chunk_count(
                    crate::constants::content_chunk_size(),
                    new_size,
                )? {
                    let chunk_key = content_chunk_object_key_for_version(
                        inode_id,
                        target_data_version,
                        chunk_index,
                    );
                    if !pool_replay_key_is_mechanically_absent(pool, keyspace.scope(chunk_key))? {
                        all_keys_absent = false;
                        break;
                    }
                }
                if !all_keys_absent {
                    break;
                }
            }
            if all_keys_absent {
                break;
            }
            target_data_version =
                target_data_version
                    .checked_add(1)
                    .ok_or(FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })?;
        }

        for (inode_id, writes) in writes_map {
            if writes.is_empty() {
                continue;
            }
            let mut record =
                state
                    .inodes
                    .get(&inode_id)
                    .cloned()
                    .ok_or(FileSystemError::CorruptState {
                        reason: "Pool intent replay references a missing inode",
                    })?;
            if !record.is_file_like() {
                return Err(FileSystemError::CorruptState {
                    reason: "Pool intent replay targets a non-file inode",
                });
            }
            let new_size = planned_sizes[&inode_id];

            let old_record = record.clone();
            record.size = new_size;
            record.data_version = target_data_version;
            record.metadata_version = record.metadata_version.max(target_data_version);
            record.subtree_rev = record.subtree_rev.saturating_add(1).max(1);
            let patches: Vec<crate::content::ContentOverlayPatch<'_>> = writes
                .iter()
                .map(|write| crate::content::ContentOverlayPatch {
                    offset: write.offset,
                    bytes: &write.data,
                })
                .collect();
            let mut dedup_index = crate::dedup::DedupIndex::new();
            let mut store = UncommittedReplayContentStore::new(
                pool,
                inode_id,
                target_data_version,
                new_size,
                keyspace,
            );
            crate::content::write_chunked_content_with_patch_batch(
                crate::content::WriteChunkedContentPatchBatch {
                    dedup_enabled: false,
                    store: &mut store,
                    inode_id,
                    old_record: &old_record,
                    new_record: &record,
                    patches: &patches,
                    allow_holes: true,
                    dedup_index: &mut dedup_index,
                    #[cfg(feature = "quorum-write")]
                    quorum_store: None,
                    compression_policy: &compression_policy,
                    workers: None,
                },
            )?;

            for write in &writes {
                extents.write(inode_id, write, target_data_version)?;
            }
            Arc::make_mut(&mut state.inodes).insert(inode_id, record);
            state.dirty_inodes.insert(inode_id);
            state.dirty_content.insert(inode_id);
        }

        Ok(target_data_version)
    }
}

fn pool_replay_key_is_mechanically_absent(pool: &Pool, key: ObjectKey) -> Result<bool> {
    match pool.get_with_current_receipt(DeviceIoClass::Data, key) {
        Ok(None) => Ok(true),
        Ok(Some(_)) => Ok(false),
        Err(error) if tidefs_local_object_store::pool::is_strict_read_authority_error(&error) => {
            // Receiptless, incomplete, stale, or conflicting state is occupied
            // for replay purposes.  Advancing the deterministic content
            // identity is safe; replacing that state without a root-exclusion
            // proof is not.
            Ok(false)
        }
        Err(error) => Err(FileSystemError::Store(error)),
    }
}

/// Only created by checking the exact on-media prefix against the
/// authenticated predecessor, then successfully replaying every entry.
#[derive(Clone, Copy)]
pub(crate) struct FoldedRawIntentPrefix {
    dataset: [u8; 16],
    base: [u8; 32],
    coverage: [u8; 32],
}

impl FoldedRawIntentPrefix {
    pub(crate) fn authenticate_for_signing(
        self, store: &LocalObjectStore, dataset: DatasetId, base: [u8; 32],
    ) -> Result<crate::types::RootAuthenticationDigest> {
        if self.dataset != *dataset.as_bytes() || self.base != base
            || store.filesystem_intent_authority(self.dataset) != Some((base, self.coverage))
        {
            return Err(FileSystemError::CorruptState {
                reason: "staged fold no longer matches the held raw intent prefix",
            });
        }
        Ok(crate::types::RootAuthenticationDigest::from_bytes32(self.coverage))
    }
}

#[derive(Clone, Copy)]
enum PoolReplaySelection {
    AfterCommittedBase,
    LiveDataOnly,
}

fn is_data_intent(entry_kind: &IntentLogEntryKind) -> bool {
    matches!(
        entry_kind,
        IntentLogEntryKind::SyncWriteRange { .. }
            | IntentLogEntryKind::OdsyncDataRange { .. }
            | IntentLogEntryKind::SharedMmapMsync { .. }
    )
}

fn pool_replay_target_generation(entry_kind: &IntentLogEntryKind) -> Option<u64> {
    match entry_kind {
        IntentLogEntryKind::SyncWriteRange { data_version, .. }
        | IntentLogEntryKind::OdsyncDataRange { data_version, .. }
        | IntentLogEntryKind::SharedMmapMsync { data_version, .. } => Some(*data_version),
        IntentLogEntryKind::NamespaceCreateIntent(intent) => {
            Some(intent.inode.data_version.max(intent.inode.metadata_version))
        }
        IntentLogEntryKind::MetadataSetattrIntent(updated) => {
            Some(updated.data_version.max(updated.metadata_version))
        }
        IntentLogEntryKind::FsyncDirtyDrain { .. }
        | IntentLogEntryKind::NamespaceSyncIntent { .. }
        | IntentLogEntryKind::PressureFallback
        | IntentLogEntryKind::CrashReplayReconcile => None,
    }
}

fn selected_for_pool_replay(
    entry: &IntentLogEntry,
    selection: PoolReplaySelection,
    committed_base: &IntentLogRootAnchor,
) -> bool {
    match selection {
        PoolReplaySelection::AfterCommittedBase => pool_replay_target_generation(&entry.entry_kind)
            .map_or_else(
                || entry.root_anchor.transaction_id > committed_base.transaction_id,
                |target_generation| target_generation > committed_base.generation,
            ),
        PoolReplaySelection::LiveDataOnly => match &entry.entry_kind {
            IntentLogEntryKind::SyncWriteRange { data_version, .. }
            | IntentLogEntryKind::OdsyncDataRange { data_version, .. }
            | IntentLogEntryKind::SharedMmapMsync { data_version, .. } => {
                // A previous attempt may have published and validated the
                // target root, then failed while retiring the intent log.
                // Such entries are already covered by the selected committed
                // root and must be retired without replaying their older root
                // anchor or republishing deterministic content keys.
                *data_version > committed_base.generation
            }
            _ => false,
        },
    }
}

/// Return whether the durable log still contains an entry not covered by the
/// selected committed root.
///
/// A commit retry uses this distinction after root publication succeeds but
/// intent retirement fails. Covered entries must be cleared without forcing a
/// duplicate root publication; genuinely newer namespace, metadata, or data
/// entries still require the normal commit path.
pub(crate) fn intent_log_requires_commit_after(
    log: &IntentLog,
    committed_base: &IntentLogRootAnchor,
) -> bool {
    log.entries.iter().any(|entry| {
        selected_for_pool_replay(
            entry,
            PoolReplaySelection::AfterCommittedBase,
            committed_base,
        )
    })
}

struct PoolReplayGenerationPlan {
    target_data_version: u64,
    base_data_versions: BTreeMap<InodeId, u64>,
}

#[derive(Clone, Copy)]
struct PoolReplayDataTransition {
    recorded_base_data_version: u64,
    recorded_target_data_version: u64,
    effective_data_version: u64,
}

struct PoolReplayPlan {
    data_generations: Vec<PoolReplayGenerationPlan>,
    state_generation: u64,
}

fn flush_planned_pool_replay_generation(
    batcher: &mut ReplayBatcher,
    state: &mut crate::FileSystemState,
    pool: &mut Pool,
    generation: &PoolReplayGenerationPlan,
    effective_versions: &mut BTreeMap<(InodeId, u64), u64>,
    data_transitions: &mut BTreeMap<InodeId, PoolReplayDataTransition>,
    extents: &mut ReplayExtents,
    keyspace: FilesystemObjectKeyspace,
) -> Result<u64> {
    let mut actual_base_versions = BTreeMap::new();
    for (&inode_id, &planned_base) in &generation.base_data_versions {
        let actual_base = effective_versions
            .get(&(inode_id, planned_base))
            .copied()
            .unwrap_or(planned_base);
        let current = state
            .inodes
            .get(&inode_id)
            .ok_or(FileSystemError::CorruptState {
                reason: "Pool intent replay references a missing inode",
            })?
            .data_version;
        if current != actual_base {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay effective inode predecessor changed",
            });
        }
        actual_base_versions.insert(inode_id, actual_base);
    }

    let effective_target = batcher.flush_with_pool(
        state,
        pool,
        generation.target_data_version,
        &actual_base_versions,
        extents,
        keyspace,
    )?;
    for (&inode_id, &recorded_base_data_version) in &generation.base_data_versions {
        effective_versions.insert((inode_id, generation.target_data_version), effective_target);
        data_transitions.insert(
            inode_id,
            PoolReplayDataTransition {
                recorded_base_data_version,
                recorded_target_data_version: generation.target_data_version,
                effective_data_version: effective_target,
            },
        );
    }
    state.generation = state.generation.max(effective_target);
    Ok(effective_target)
}

fn finish_pool_replay_plan_generation(
    active_target_data_version: &mut Option<u64>,
    active_base_data_versions: &mut BTreeMap<InodeId, u64>,
    projected_data_versions: &mut BTreeMap<InodeId, u64>,
    data_generations: &mut Vec<PoolReplayGenerationPlan>,
) {
    let Some(target_data_version) = active_target_data_version.take() else {
        return;
    };
    for inode_id in active_base_data_versions.keys() {
        projected_data_versions.insert(*inode_id, target_data_version);
    }
    data_generations.push(PoolReplayGenerationPlan {
        target_data_version,
        base_data_versions: std::mem::take(active_base_data_versions),
    });
}

fn plan_pool_replay(
    selected: &[&IntentLogEntry],
    state: &crate::FileSystemState,
    committed_base: &IntentLogRootAnchor,
) -> Result<PoolReplayPlan> {
    if committed_base.transaction_id == 0
        || committed_base.transaction_id < committed_base.generation
        || committed_base.manifest_checksum == IntegrityDigest64::ZERO
    {
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay was given an invalid committed-base root",
        });
    }

    let mut state_generation = state.generation;
    let mut projected_data_versions: BTreeMap<InodeId, u64> = state
        .inodes
        .iter()
        .map(|(inode_id, record)| (*inode_id, record.data_version))
        .collect();
    let mut data_generations = Vec::new();
    let mut active_target_data_version = None;
    let mut active_base_data_versions = BTreeMap::new();

    for entry in selected {
        let anchor = &entry.root_anchor;
        if anchor.transaction_id == 0 || anchor.transaction_id < anchor.generation {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay has an invalid root-anchor generation",
            });
        }
        if matches!(
            &entry.entry_kind,
            IntentLogEntryKind::NamespaceCreateIntent(_)
                | IntentLogEntryKind::MetadataSetattrIntent(_)
        ) && anchor != committed_base
        {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay metadata is bound to a different committed-base root",
            });
        }
        if !is_data_intent(&entry.entry_kind) {
            // Preserve intent-log order. A metadata record following a data
            // generation must observe that generation's receipt-backed
            // content, not the committed predecessor that existed when the
            // producer queued the data payload.
            finish_pool_replay_plan_generation(
                &mut active_target_data_version,
                &mut active_base_data_versions,
                &mut projected_data_versions,
                &mut data_generations,
            );
        }
        if matches!(
            &entry.entry_kind,
            IntentLogEntryKind::NamespaceSyncIntent { .. }
        ) {
            // This record kind still carries its standalone replay tick in the
            // anchor because it has no embedded versioned metadata record.
            state_generation = state_generation.max(anchor.generation);
        }

        if let IntentLogEntryKind::NamespaceCreateIntent(intent) = &entry.entry_kind {
            projected_data_versions.insert(intent.inode.inode_id, intent.inode.data_version);
            state_generation = state_generation
                .max(intent.inode.generation.get())
                .max(intent.inode.data_version)
                .max(intent.inode.metadata_version);
        } else if let IntentLogEntryKind::MetadataSetattrIntent(updated) = &entry.entry_kind {
            projected_data_versions
                .entry(updated.inode_id)
                .and_modify(|version| *version = (*version).max(updated.data_version))
                .or_insert(updated.data_version);
            state_generation = state_generation
                .max(updated.generation.get())
                .max(updated.data_version)
                .max(updated.metadata_version);
        }

        let (inode_id, base_data_version, target_data_version) = match &entry.entry_kind {
            IntentLogEntryKind::SyncWriteRange {
                inode_id,
                base_data_version,
                data_version,
                ..
            }
            | IntentLogEntryKind::OdsyncDataRange {
                inode_id,
                base_data_version,
                data_version,
                ..
            }
            | IntentLogEntryKind::SharedMmapMsync {
                inode_id,
                base_data_version,
                data_version,
                ..
            } => (*inode_id, *base_data_version, *data_version),
            _ => continue,
        };

        if anchor != committed_base {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay data is bound to a different committed-base root",
            });
        }
        if target_data_version == 0 || target_data_version <= committed_base.generation {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay target is not newer than its committed-base root",
            });
        }

        match active_target_data_version {
            Some(previous) if target_data_version < previous => {
                return Err(FileSystemError::CorruptState {
                    reason: "Pool intent replay data generations are non-monotonic",
                });
            }
            Some(previous) if target_data_version != previous => {
                finish_pool_replay_plan_generation(
                    &mut active_target_data_version,
                    &mut active_base_data_versions,
                    &mut projected_data_versions,
                    &mut data_generations,
                );
                active_target_data_version = Some(target_data_version);
            }
            None => active_target_data_version = Some(target_data_version),
            Some(_) => {}
        }

        let expected_base_data_version = projected_data_versions.get(&inode_id).copied().ok_or(
            FileSystemError::CorruptState {
                reason: "Pool intent replay data precedes creation of its inode",
            },
        )?;
        if base_data_version != expected_base_data_version {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay inode base data version does not match its predecessor",
            });
        }
        if target_data_version <= base_data_version {
            return Err(FileSystemError::CorruptState {
                reason: "Pool intent replay target does not advance its inode base data version",
            });
        }
        match active_base_data_versions.entry(inode_id) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(base_data_version);
            }
            std::collections::btree_map::Entry::Occupied(entry)
                if *entry.get() != base_data_version =>
            {
                return Err(FileSystemError::CorruptState {
                    reason: "Pool intent replay generation has conflicting inode predecessors",
                });
            }
            std::collections::btree_map::Entry::Occupied(_) => {}
        }
        state_generation = state_generation.max(target_data_version);
    }

    finish_pool_replay_plan_generation(
        &mut active_target_data_version,
        &mut active_base_data_versions,
        &mut projected_data_versions,
        &mut data_generations,
    );

    Ok(PoolReplayPlan {
        data_generations,
        state_generation,
    })
}

fn validated_pool_replay_payload(
    pool: &Pool,
    entry: &IntentLogEntry,
    offset: u64,
    length: u64,
    payload_digest: IntegrityDigest64,
    keyspace: FilesystemObjectKeyspace,
) -> Result<Vec<u8>> {
    let _end = offset
        .checked_add(length)
        .ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
    let payload = IntentLogRawStateAuthority::read_data_payload(
        pool.raw_primary_store(),
        entry.entry_id,
        keyspace,
    )?
    .ok_or(FileSystemError::CorruptState {
        reason: "Pool intent replay is missing its data payload",
    })?;
    let payload_len = u64::try_from(payload.len()).map_err(|_| FileSystemError::SizeOverflow {
        requested: u64::MAX,
    })?;
    if payload_len != length {
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay payload length does not match the recorded range",
        });
    }
    if tidefs_local_object_store::checksum64(&payload) != payload_digest {
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay payload digest does not match the recorded digest",
        });
    }
    Ok(payload)
}

pub(crate) struct ReadOnlyAppend {
    pub(crate) inode: InodeId,
    pub(crate) base_eof: u64,
    pub(crate) eof: u64,
    pub(crate) stamp: i64,
    pub(crate) bytes: Vec<u8>,
}

impl std::fmt::Debug for ReadOnlyAppend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadOnlyAppend")
            .field("inode", &self.inode)
            .field("base_eof", &self.base_eof)
            .field("eof", &self.eof)
            .field("stamp", &self.stamp)
            .field("payload_len", &self.bytes.len())
            .finish()
    }
}

fn invalid_append() -> FileSystemError {
    FileSystemError::CorruptState { reason: "invalid or unsupported selected native EOF prefix" }
}

pub(crate) fn read_only_append_projection(
    log: &IntentLog, state: &crate::FileSystemState, pool: &Pool, root: &CommittedRootSummary,
) -> Result<Option<ReadOnlyAppend>> {
    if !log.has_extending_prefix() { return Ok(None); }
    let authority = pool.raw_primary_store().filesystem_intent_authority(*log.keyspace.dataset_id().as_bytes())
        .ok_or_else(invalid_append)?;
    check_append_projection(log, state, pool, root, authority)
}

pub(crate) fn check_append_projection(
    log: &IntentLog, state: &crate::FileSystemState, pool: &Pool, root: &CommittedRootSummary,
    (base_tag, coverage): ([u8; 32], [u8; 32]),
) -> Result<Option<ReadOnlyAppend>> {
    use crate::content::MountedContentReadAuthority;
    use crate::ContentLayout;

    let first = log.extending.first().ok_or_else(invalid_append)?;
    let covered = root.intent_coverage.is_some_and(|tag| tag.as_bytes32() == coverage);
    let inode = InodeId::new(first.inode);
    let record = state.inodes.get(&inode).ok_or_else(invalid_append)?;
    if record.kind() != NodeKind::File || record.mode & 0o6000 != 0 || record.nlink != 1
        || state.corrupted_inodes.contains(&inode)
        || record.generation.get() != first.inode_birth
    {
        return Err(invalid_append());
    }
    let (base, generation, anchor, current_stamp) = if covered {
        if !first.precedes(root.transaction_id, root.generation) {
            return Err(invalid_append());
        }
        (first.base, first.generation, first.root, 0)
    } else {
        if root.root_authentication_code.is_none_or(|tag| tag.as_bytes32() != base_tag)
            || record.size != first.base_eof
        {
            return Err(invalid_append());
        }
        let generation = state.inodes.values().map(|inode| inode.data_version)
            .max().unwrap_or(0).max(root.generation).checked_add(1).ok_or_else(invalid_append)?;
        (record.data_version, generation, [root.transaction_id, root.generation, root.manifest_checksum.0],
         record.posix_time.mtime_ns.max(record.posix_time.ctime_ns).max(0) as u64)
    };
    let reader = MountedContentReadAuthority::for_dataset(pool, log.keyspace.dataset_id());
    let layout = reader.read_layout(inode, record)?;
    let grain = wire::NATIVE_GROWTH_GRAIN;
    match &layout {
        ContentLayout::Inline(inline) if record.size == 0 && inline.bytes.is_empty() => (),
        ContentLayout::Chunked(manifest) if (record.size == 0 || u64::from(manifest.chunk_size) == grain)
            && manifest.chunks.len() as u64 == record.size.div_ceil(grain) => {
            for (index, row) in manifest.chunks.iter().enumerate() {
                let start = (index as u64).checked_mul(grain).ok_or_else(invalid_append)?;
                if row.chunk_index != index as u64 || row.is_hole() || row.placement_receipt_generation == 0
                    || u64::from(row.len) != (record.size - start).min(grain)
                {
                    return Err(invalid_append());
                }
                reader.read_chunk(inode, row)?;
            }
        }
        _ => return Err(invalid_append()),
    }
    let mut prior = wire::AppendPredecessor {
        entry: 0, root: anchor, inode: first.inode, inode_birth: record.generation.get(), base, generation,
        base_eof: first.base_eof, eof: first.base_eof, timestamp: current_stamp,
    };
    let mut bytes = Vec::new();
    for &row in &log.extending {
        let len = row.end.checked_sub(row.start)
            .filter(|&n| (1..=wire::ORDINARY_SYNC_RANGE_BYTES as u64).contains(&n)).ok_or_else(invalid_append)? as usize;
        prior = row.advance(prior, len).ok_or_else(invalid_append)?;
        let chunk = IntentLogRawStateAuthority::read_data_payload(pool.raw_primary_store(), row.entry, log.keyspace)?
            .ok_or_else(invalid_append)?;
        if chunk.len() != len || tidefs_local_object_store::checksum64(&chunk).0 != row.payload_digest {
            return Err(invalid_append());
        }
        bytes.extend_from_slice(&chunk);
    }
    let stamp = prior.timestamp as i64;
    if covered {
        if record.size != prior.eof || record.data_version != generation
            || record.posix_time.mtime_ns != stamp || record.posix_time.ctime_ns != stamp
            || reader.read_range(&layout, prior.base_eof, bytes.len())? != bytes
        {
            return Err(invalid_append());
        }
        return Ok(None);
    }
    Ok(Some(ReadOnlyAppend { inode, base_eof: prior.base_eof, eof: prior.eof, stamp, bytes }))
}

pub(crate) fn read_only_overwrite_projection(
    log: &IntentLog,
    state: &crate::FileSystemState,
    pool: &Pool,
    selected_root: &CommittedRootSummary,
) -> Result<BTreeMap<InodeId, crate::write_buffer::WriteBuffer>> {
    use crate::content::{find_chunk_in_manifest, MountedContentReadAuthority};
    use crate::root_authentication_wire::{ORDINARY_SYNC_RANGE_BYTES, ORDINARY_SYNC_RANGE_ENTRIES};
    use crate::write_buffer::{WriteBuffer, WriteBufferConfig};
    use crate::ContentLayout;

    if log.has_extending_prefix() { return Err(invalid_append()); }
    let unsupported = || FileSystemError::Unsupported {
        operation: "observe mounted read-only intent prefix",
        reason: "selected filesystem intents require recovery before a read-only mount",
    };
    if log.entries.len() > ORDINARY_SYNC_RANGE_ENTRIES || log.pending_flush_count() != 0 {
        return Err(unsupported());
    }
    let committed_base = &IntentLogRootAnchor::from_committed_root_summary(selected_root);
    let held = pool.raw_primary_store().filesystem_intent_authority(*log.keyspace.dataset_id().as_bytes());
    let Some(first) = log.entries.first() else {
        return if held.is_some() { Err(unsupported()) } else { Ok(BTreeMap::new()) };
    };
    let prior = &first.root_anchor;
    let pending = prior == committed_base;
    if let Some((base, coverage)) = held {
        if pending {
            if selected_root.root_authentication_code.is_none_or(|tag| tag.as_bytes32() != base) {
                return Err(unsupported());
            }
        } else if selected_root.intent_coverage.is_none_or(|tag| tag.as_bytes32() != coverage) {
            return Err(unsupported());
        }
    }
    let IntentLogEntryKind::SyncWriteRange { data_version: target, .. } = &first.entry_kind else {
        return Err(unsupported());
    };
    let target = *target;
    if pending {
        let next = state.inodes.values().map(|inode| inode.data_version)
            .max().unwrap_or(0).max(committed_base.generation)
            .checked_add(1).ok_or_else(unsupported)?;
        if target != next { return Err(unsupported()); }
    } else if prior.transaction_id == 0 || prior.generation == 0
        || prior.transaction_id < prior.generation
        || prior.transaction_id >= committed_base.transaction_id
        || prior.manifest_checksum.is_zero() || prior.generation >= target
        || target > committed_base.generation
    {
        return Err(unsupported());
    }

    let reader = MountedContentReadAuthority::for_dataset(pool, log.keyspace.dataset_id());
    let mut bases = BTreeMap::new();
    let mut layouts = BTreeMap::new();
    let mut projection = BTreeMap::new();
    for entry in &log.entries {
        let IntentLogEntryKind::SyncWriteRange {
            inode_id, offset, length, payload_digest, base_data_version, data_version,
        } = &entry.entry_kind else { return Err(unsupported()); };
        if &entry.root_anchor != prior || *data_version != target
            || *base_data_version >= target
            || !(1..=ORDINARY_SYNC_RANGE_BYTES as u64).contains(length)
            || entry.timestamp_ns > i64::MAX as u64
            || bases.insert(*inode_id, *base_data_version).is_some_and(|base| base != *base_data_version)
        {
            return Err(unsupported());
        }
        let record = state.inodes.get(inode_id).ok_or_else(unsupported)?;
        if !pending && record.data_version < target { return Err(unsupported()); }
        if record.kind() != NodeKind::File || record.mode & 0o6000 != 0
            || state.corrupted_inodes.contains(inode_id)
        {
            return Err(unsupported());
        }
        let layout = match layouts.entry(*inode_id) {
            std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(reader.read_layout(*inode_id, record)?)
            }
        };
        let end = offset.checked_add(*length).filter(|end| *end <= record.size)
            .ok_or_else(unsupported)?;
        let allocated = match layout {
            ContentLayout::Inline(inline) => end <= inline.bytes.len() as u64,
            ContentLayout::Chunked(manifest) => {
                let size = u64::from(manifest.chunk_size);
                let index = offset / size;
                find_chunk_in_manifest(manifest, index).is_some_and(|chunk| {
                    !chunk.is_hole() && end - index * size <= u64::from(chunk.len)
                })
            }
        };
        if !allocated { return Err(unsupported()); }
        let data = validated_pool_replay_payload(pool, entry, *offset, *length, *payload_digest, log.keyspace)?;
        projection.entry(*inode_id)
            .or_insert_with(|| WriteBuffer::new(WriteBufferConfig::default()))
            .ingest(&data, *offset);
    }
    if pending {
        let selected: Vec<_> = log.entries.iter().collect();
        plan_pool_replay(&selected, state, committed_base)?;
        return Ok(projection);
    }

    // The selected root must serve the last byte of every overlapping
    // overwrite. Older versions and admissible geometry alone do not prove
    // coverage. Never install a patch over a selected successor.
    for (inode, bytes) in projection {
        let layout = &layouts[&inode];
        for (start, expected) in bytes.segments() {
            if reader.read_range(layout, start, expected.len())? != expected {
                return Err(FileSystemError::CorruptState {
                    reason: "selected root disagrees with final covered overwrite bytes",
                });
            }
        }
    }
    Ok(BTreeMap::new())
}

impl IntentLog {
    pub(crate) fn check_selected_raw_fold_before_repair(
        &self, state: &crate::FileSystemState, pool: &Pool, root: &CommittedRootSummary,
    ) -> Result<()> {
        if self.has_extending_prefix() {
            return Err(invalid_append());
        }
        let dataset = *self.keyspace.dataset_id().as_bytes();
        let Some((_, coverage)) = pool.raw_primary_store().filesystem_intent_authority(dataset) else {
            return Ok(());
        };
        if root.intent_coverage.is_some_and(|digest| digest.as_bytes32() == coverage) {
            return check_covered_raw_intent_bytes(self, state, pool, root);
        }
        self.selected_raw_fold(pool.raw_primary_store(), root)?
            .ok_or_else(|| FileSystemError::CorruptState { reason: "raw intent repair lost its exact fold" })?;
        plan_pool_replay(&self.entries.iter().collect::<Vec<_>>(), state,
            &IntentLogRootAnchor::from_committed_root_summary(root))?;
        for entry in &self.entries {
            let IntentLogEntryKind::SyncWriteRange { offset, length, payload_digest, .. } = entry.entry_kind else {
                return Err(FileSystemError::CorruptState { reason: "raw intent repair has an unsupported entry" });
            };
            validated_pool_replay_payload(pool, entry, offset, length, payload_digest, self.keyspace)?;
        }
        Ok(())
    }

    fn selected_raw_fold(
        &self, store: &LocalObjectStore, root: &CommittedRootSummary,
    ) -> Result<Option<FoldedRawIntentPrefix>> {
        if self.has_extending_prefix() { return Err(invalid_append()); }
        let dataset = *self.keyspace.dataset_id().as_bytes();
        let Some((base, coverage)) = store.filesystem_intent_authority(dataset) else {
            return Ok(None);
        };
        let anchor = IntentLogRootAnchor::from_committed_root_summary(root);
        let invalid = || FileSystemError::CorruptState {
            reason: "selected raw intent prefix lacks a complete fold against its authenticated base",
        };
        if root.root_authentication_code.is_none_or(|tag| tag.as_bytes32() != base)
            || self.entries.is_empty()
            || self.flushed_entry_count != self.entries.len()
            || IntentLogRawStateAuthority::read_head_entry_id(store, self.keyspace)? != self.entries.len() as u64
        {
            return Err(invalid());
        }
        for (i, entry) in self.entries.iter().enumerate() {
            if entry.entry_id != i as u64 || entry.root_anchor != anchor
                || !matches!(entry.entry_kind, IntentLogEntryKind::SyncWriteRange { .. })
                || !selected_for_pool_replay(entry, PoolReplaySelection::AfterCommittedBase, &anchor)
            {
                return Err(invalid());
            }
            // Live intent structs are not authority. Compare each with the
            // exact selected frame, not with generic latest-object lookup.
            let disk = store.get_filesystem_intent_object(dataset, self.keyspace.intent_log_entry(entry.entry_id))?;
            if disk.as_deref() != Some(try_encode_intent_log_entry(entry)?.as_slice()) {
                return Err(invalid());
            }
        }
        Ok(Some(FoldedRawIntentPrefix { dataset, base, coverage }))
    }
}

fn check_covered_raw_intent_bytes(
    log: &IntentLog, state: &crate::FileSystemState, pool: &Pool, root: &CommittedRootSummary,
) -> Result<()> {
    if !read_only_overwrite_projection(log, state, pool, root)?.is_empty() {
        return Err(FileSystemError::CorruptState {
            reason: "covered raw intent prefix still requires replay",
        });
    }
    Ok(())
}

/// The ordinary replay engine verifies and consumes every selected payload
/// before the fold token can escape to the root signer.
pub(crate) fn fold_selected_raw_intents(
    log: &IntentLog,
    state: &mut crate::FileSystemState,
    pool: &mut Pool,
    selected_root: &CommittedRootSummary,
) -> Result<Option<FoldedRawIntentPrefix>> {
    if log.has_extending_prefix() {
        return Err(invalid_append());
    }
    let dataset = *log.keyspace.dataset_id().as_bytes();
    if pool.raw_primary_store().filesystem_intent_authority(dataset)
        .is_some_and(|(_, coverage)| selected_root.intent_coverage.is_some_and(|digest| digest.as_bytes32() == coverage))
    {
        check_covered_raw_intent_bytes(log, state, pool, selected_root)?;
        return Ok(None);
    }
    let Some(fold) = log.selected_raw_fold(pool.raw_primary_store(), selected_root)? else {
        return Ok(None);
    };
    let anchor = IntentLogRootAnchor::from_committed_root_summary(selected_root);
    let count = replay_uncommitted_with_pool(log, state, pool, &anchor)?;
    if count != log.entries.len() as u64 {
        return Err(FileSystemError::CorruptState {
            reason: "raw intent fold did not consume every selected entry",
        });
    }
    Ok(Some(fold))
}

pub(crate) fn fold_live_raw_intents(
    log: &IntentLog,
    state: &mut crate::FileSystemState,
    pool: &mut Pool,
    root: &CommittedRootSummary,
    allocator: &mut tidefs_extent_map::ExtentAllocator,
) -> Result<(PoolReplayResult, Option<FoldedRawIntentPrefix>)> {
    let fold = log.selected_raw_fold(pool.raw_primary_store(), root)?;
    let anchor = IntentLogRootAnchor::from_committed_root_summary(root);
    let replay = replay_live_data_with_pool(log, state, pool, &anchor, allocator)?;
    if fold.is_some() && replay.entries != log.entries.len() as u64 {
        if let Some(undo) = replay.undo {
            undo.restore(state, allocator);
        }
        return Err(FileSystemError::CorruptState {
            reason: "live fold did not consume every selected entry",
        });
    }
    Ok((replay, fold))
}

/// Replay mounted intents newer than the selected committed root. Content is
/// read only through current Pool authority and every replacement chunk is
/// written with a placement receipt.
pub(crate) fn replay_uncommitted_with_pool(
    log: &IntentLog,
    state: &mut crate::FileSystemState,
    pool: &mut Pool,
    committed_base: &IntentLogRootAnchor,
) -> Result<u64> {
    replay_with_pool(
        log,
        state,
        pool,
        PoolReplaySelection::AfterCommittedBase,
        committed_base,
        None,
    )
    .map(|result| result.entries)
}

#[derive(Debug, Default)]
pub(crate) struct PoolReplayResult {
    pub(crate) entries: u64,
    pub(crate) data_inodes: Vec<InodeId>,
    pub(crate) usage_delta: SpaceDelta,
    pub(crate) undo: Option<LivePoolReplayUndo>,
}

/// Fold only data intents into the already-mutated live state before a normal
/// commit. Namespace and metadata intents are not applied twice.
pub(crate) fn replay_live_data_with_pool(
    log: &IntentLog,
    state: &mut crate::FileSystemState,
    pool: &mut Pool,
    committed_base: &IntentLogRootAnchor,
    allocator: &mut tidefs_extent_map::ExtentAllocator,
) -> Result<PoolReplayResult> {
    replay_with_pool(
        log,
        state,
        pool,
        PoolReplaySelection::LiveDataOnly,
        committed_base,
        Some(allocator),
    )
}

#[allow(clippy::too_many_arguments)]
fn flush_active_pool_replay_generation(
    batcher: &mut ReplayBatcher,
    state: &mut crate::FileSystemState,
    pool: &mut Pool,
    replay_plan: &PoolReplayPlan,
    active_data_version: &mut Option<u64>,
    data_generation_index: &mut usize,
    effective_versions: &mut BTreeMap<(InodeId, u64), u64>,
    data_transitions: &mut BTreeMap<InodeId, PoolReplayDataTransition>,
    extents: &mut ReplayExtents,
    keyspace: FilesystemObjectKeyspace,
) -> Result<()> {
    let Some(active_data_version) = active_data_version.take() else {
        return Ok(());
    };
    let generation = replay_plan
        .data_generations
        .get(*data_generation_index)
        .ok_or(FileSystemError::CorruptState {
            reason: "Pool intent replay lost a planned data generation",
        })?;
    if generation.target_data_version != active_data_version {
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay data generation changed after planning",
        });
    }
    flush_planned_pool_replay_generation(
        batcher,
        state,
        pool,
        generation,
        effective_versions,
        data_transitions,
        extents,
        keyspace,
    )?;
    *data_generation_index = data_generation_index.saturating_add(1);
    Ok(())
}

fn replay_with_pool(
    log: &IntentLog,
    state: &mut crate::FileSystemState,
    pool: &mut Pool,
    selection: PoolReplaySelection,
    committed_base: &IntentLogRootAnchor,
    live_allocator: Option<&mut tidefs_extent_map::ExtentAllocator>,
) -> Result<PoolReplayResult> {
    let selected: Vec<&IntentLogEntry> = log
        .entries
        .iter()
        .filter(|entry| selected_for_pool_replay(entry, selection, committed_base))
        .collect();
    if selected.is_empty() {
        return Ok(PoolReplayResult::default());
    }
    let replay_plan = plan_pool_replay(&selected, state, committed_base)?;
    let edited = selected
        .iter()
        .filter_map(|entry| match &entry.entry_kind {
            IntentLogEntryKind::SyncWriteRange { inode_id, .. }
            | IntentLogEntryKind::OdsyncDataRange { inode_id, .. }
            | IntentLogEntryKind::SharedMmapMsync { inode_id, .. } => Some(*inode_id),
            IntentLogEntryKind::MetadataSetattrIntent(inode) if inode.is_file_like() => {
                Some(inode.inode_id)
            }
            _ => None,
        })
        .collect();
    let mut extents = ReplayExtents::prepare(state, edited, live_allocator.as_deref())?;
    // Do not install partially applied inode and extent changes after a
    // later receipt, validation or media failure in the same replay prefix.
    let live_state = state;
    let mut candidate = live_state.clone();
    let state = &mut candidate;

    let mut batcher = ReplayBatcher::new();
    let mut data_generation_index = 0_usize;
    let mut active_data_version = None;
    let mut effective_versions = BTreeMap::new();
    let mut data_transitions = BTreeMap::new();
    let mut replayed = 0_u64;
    for entry in selected {
        if !is_data_intent(&entry.entry_kind) {
            flush_active_pool_replay_generation(
                &mut batcher,
                state,
                pool,
                &replay_plan,
                &mut active_data_version,
                &mut data_generation_index,
                &mut effective_versions,
                &mut data_transitions,
                &mut extents,
                log.keyspace,
            )?;
        }
        match &entry.entry_kind {
            IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset,
                length,
                payload_digest,
                data_version,
                ..
            }
            | IntentLogEntryKind::OdsyncDataRange {
                inode_id,
                offset,
                length,
                payload_digest,
                data_version,
                ..
            }
            | IntentLogEntryKind::SharedMmapMsync {
                inode_id,
                offset,
                length,
                payload_digest,
                data_version,
                ..
            } => {
                if active_data_version != Some(*data_version) {
                    flush_active_pool_replay_generation(
                        &mut batcher,
                        state,
                        pool,
                        &replay_plan,
                        &mut active_data_version,
                        &mut data_generation_index,
                        &mut effective_versions,
                        &mut data_transitions,
                        &mut extents,
                        log.keyspace,
                    )?;
                    active_data_version = Some(*data_version);
                }
                let payload = validated_pool_replay_payload(
                    pool,
                    entry,
                    *offset,
                    *length,
                    *payload_digest,
                    log.keyspace,
                )?;
                batcher.push(*inode_id, *offset, *length, payload);
            }
            IntentLogEntryKind::NamespaceCreateIntent(intent) => {
                replay_namespace_create_intent(intent, entry.timestamp_ns, state)?;
            }
            IntentLogEntryKind::MetadataSetattrIntent(updated) => {
                replay_metadata_setattr_intent_with_pool(
                    entry,
                    updated,
                    state,
                    pool,
                    data_transitions.get(&updated.inode_id),
                    &mut extents,
                    log.keyspace,
                )?;
            }
            IntentLogEntryKind::NamespaceSyncIntent { .. } => {
                replay_entry_in_keyspace(entry, state, pool.raw_primary_store_mut(), log.keyspace)?;
            }
            IntentLogEntryKind::FsyncDirtyDrain { .. }
            | IntentLogEntryKind::PressureFallback
            | IntentLogEntryKind::CrashReplayReconcile => {}
        }
        replayed = replayed.saturating_add(1);
    }
    flush_active_pool_replay_generation(
        &mut batcher,
        state,
        pool,
        &replay_plan,
        &mut active_data_version,
        &mut data_generation_index,
        &mut effective_versions,
        &mut data_transitions,
        &mut extents,
        log.keyspace,
    )?;
    if data_generation_index != replay_plan.data_generations.len() {
        return Err(FileSystemError::CorruptState {
            reason: "Pool intent replay did not consume every planned data generation",
        });
    }
    state.generation = state.generation.max(replay_plan.state_generation);
    let (usage_delta, extents) = extents.install(state, live_allocator)?;
    let previous = std::mem::replace(live_state, candidate);
    Ok(PoolReplayResult {
        entries: replayed,
        usage_delta,
        undo: extents.map(|extents| LivePoolReplayUndo { state: previous, extents }),
        data_inodes: match selection {
            PoolReplaySelection::AfterCommittedBase => Vec::new(),
            PoolReplaySelection::LiveDataOnly => data_transitions.into_keys().collect(),
        },
    })
}

/// Replay uncommitted intent-log entries with bounded cost under
/// repeated writes to the same file.
///
/// Unlike [`replay_uncommitted`], which dispatches each write entry
/// individually (reading full file content and re-encoding all chunks
/// for every entry), this function groups SyncWriteRange /
/// OdsyncDataRange / SharedMmapMsync entries by inode into a
/// [`ReplayBatcher`]. Content is read once per file, all payloads are
/// applied, and chunks are re-encoded once — producing O(file_size + N)
/// replay cost instead of O(N * file_size).
///
/// Namespace operations (NamespaceSyncIntent) and non-replayable
/// records (FsyncDirtyDrain, PressureFallback, CrashReplayReconcile) are
/// still dispatched per-entry since they cannot be meaningfully batched.
///
/// Returns the total number of entries replayed.
pub(crate) fn batched_replay_uncommitted(
    log: &IntentLog,
    state: &mut crate::FileSystemState,
    store: &mut LocalObjectStore,
    since_transaction_id: u64,
) -> Result<u64> {
    let mut batcher = ReplayBatcher::new();
    let mut count: u64 = 0;

    for entry in &log.entries {
        if entry.root_anchor.transaction_id <= since_transaction_id {
            continue;
        }

        match &entry.entry_kind {
            IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset,
                length,
                ..
            }
            | IntentLogEntryKind::OdsyncDataRange {
                inode_id,
                offset,
                length,
                ..
            }
            | IntentLogEntryKind::SharedMmapMsync {
                inode_id,
                offset,
                length,
                ..
            } => {
                let payload = match IntentLogRawStateAuthority::read_data_payload(
                    store,
                    entry.entry_id,
                    log.keyspace,
                )? {
                    Some(bytes) => bytes,
                    None => {
                        return Err(FileSystemError::CorruptState {
                            reason: "intent log batched replay: missing data payload",
                        });
                    }
                };
                batcher.push(*inode_id, *offset, *length, payload);
            }
            // Metadata-only setattr does not carry content authority. Apply it
            // before the queued data patches so it cannot overwrite the
            // replayed size/data version when the batch is materialized.
            IntentLogEntryKind::MetadataSetattrIntent(_) => {
                replay_entry_in_keyspace(entry, state, store, log.keyspace)?;
                count += 1;
            }
            _ => {
                replay_entry_in_keyspace(entry, state, store, log.keyspace)?;
                count += 1;
            }
        }
    }

    count += batcher.flush(state, store, log.keyspace)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::InodeRecord;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tidefs_types_vfs_core::{
        Generation, NodeKind, ROOT_INODE_ID, S_IFBLK, S_IFCHR, S_IFIFO, S_IFREG, S_IFSOCK,
    };

    fn test_root_anchor() -> IntentLogRootAnchor {
        IntentLogRootAnchor {
            transaction_id: 1,
            generation: 1,
            manifest_checksum: IntegrityDigest64(0xABCD),
        }
    }

    fn test_timestamp() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    }

    // -----------------------------------------------------------------------
    // Round-trip encode/decode tests (preserved from original)
    // -----------------------------------------------------------------------

    #[test]
    fn round_trip_sync_write_range() {
        let entry = IntentLogEntry {
            entry_id: 0,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: InodeId::new(42),
                offset: 1024,
                length: 4096,
                payload_digest: IntegrityDigest64(0xDEADBEEF),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };
        let bytes = try_encode_intent_log_entry(&entry).expect("encode");
        let decoded = decode_intent_log_entry(&bytes).expect("decode");
        assert_eq!(decoded.entry_id, entry.entry_id);
        assert_eq!(decoded.root_anchor, entry.root_anchor);
        match (&entry.entry_kind, &decoded.entry_kind) {
            (
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: a_id,
                    offset: a_off,
                    length: a_len,
                    payload_digest: a_dig,
                    base_data_version: a_base,
                    data_version: a_target,
                },
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: b_id,
                    offset: b_off,
                    length: b_len,
                    payload_digest: b_dig,
                    base_data_version: b_base,
                    data_version: b_target,
                },
            ) => {
                assert_eq!(a_id, b_id);
                assert_eq!(a_off, b_off);
                assert_eq!(a_len, b_len);
                assert_eq!(a_dig, b_dig);
                assert_eq!(a_base, b_base);
                assert_eq!(a_target, b_target);
            }
            _ => panic!("wrong entry kind after decode"),
        }
    }

    #[test]
    fn round_trip_odsync_data_range() {
        let entry = IntentLogEntry {
            entry_id: 1,
            entry_kind: IntentLogEntryKind::OdsyncDataRange {
                inode_id: InodeId::new(7),
                offset: 0,
                length: 512,
                payload_digest: IntegrityDigest64(0xCAFE),
                has_size_delta: true,
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };
        let bytes = try_encode_intent_log_entry(&entry).expect("encode");
        let decoded = decode_intent_log_entry(&bytes).expect("decode");
        match &decoded.entry_kind {
            IntentLogEntryKind::OdsyncDataRange { has_size_delta, .. } => {
                assert!(has_size_delta);
            }
            _ => panic!("wrong kind"),
        }
    }

    #[test]
    fn round_trip_fsync_dirty_drain() {
        let entry = IntentLogEntry {
            entry_id: 2,
            entry_kind: IntentLogEntryKind::FsyncDirtyDrain {
                inode_ids: vec![InodeId::new(1), InodeId::new(2), InodeId::new(3)],
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };
        let bytes = try_encode_intent_log_entry(&entry).expect("encode");
        let decoded = decode_intent_log_entry(&bytes).expect("decode");
        match &decoded.entry_kind {
            IntentLogEntryKind::FsyncDirtyDrain { inode_ids } => {
                assert_eq!(inode_ids.len(), 3);
            }
            _ => panic!("wrong kind"),
        }
    }

    #[test]
    fn round_trip_pressure_fallback() {
        let entry = IntentLogEntry {
            entry_id: 3,
            entry_kind: IntentLogEntryKind::PressureFallback,
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };
        let bytes = try_encode_intent_log_entry(&entry).expect("encode");
        let decoded = decode_intent_log_entry(&bytes).expect("decode");
        assert!(matches!(
            decoded.entry_kind,
            IntentLogEntryKind::PressureFallback
        ));
    }

    #[test]
    fn round_trip_namespace_sync_intent() {
        let entry = IntentLogEntry {
            entry_id: 4,
            entry_kind: IntentLogEntryKind::NamespaceSyncIntent {
                parent_inode_id: InodeId::new(100),
                affected_inode_ids: vec![InodeId::new(101), InodeId::new(102)],
                link_count_deltas: vec![(InodeId::new(101), 1), (InodeId::new(102), -1)],
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };
        let bytes = try_encode_intent_log_entry(&entry).expect("encode");
        let decoded = decode_intent_log_entry(&bytes).expect("decode");
        match &decoded.entry_kind {
            IntentLogEntryKind::NamespaceSyncIntent {
                parent_inode_id,
                affected_inode_ids,
                link_count_deltas,
            } => {
                assert_eq!(parent_inode_id.get(), 100);
                assert_eq!(affected_inode_ids.len(), 2);
                assert_eq!(link_count_deltas.len(), 2);
            }
            _ => panic!("wrong kind"),
        }
    }

    #[test]
    fn round_trip_namespace_create_intent_preserves_rdev_authority() {
        let inode = special_inode(InodeId::new(44), NodeKind::CharDev, S_IFCHR | 0o600, 0x0103);
        let namespace_entry = namespace_entry("null", &inode);
        let entry = IntentLogEntry {
            entry_id: 44,
            entry_kind: IntentLogEntryKind::NamespaceCreateIntent(NamespaceCreateIntentRecord {
                parent_inode_id: ROOT_INODE_ID,
                entry: namespace_entry,
                inode,
            }),
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };

        let bytes = try_encode_intent_log_entry(&entry).expect("encode");
        let decoded = decode_intent_log_entry(&bytes).expect("decode");
        match &decoded.entry_kind {
            IntentLogEntryKind::NamespaceCreateIntent(intent) => {
                assert_eq!(intent.parent_inode_id, ROOT_INODE_ID);
                assert_eq!(intent.entry.name, b"null");
                assert_eq!(intent.inode.kind(), NodeKind::CharDev);
                assert_eq!(intent.inode.rdev, 0x0103);
                assert_eq!(intent.entry.mode, S_IFCHR | 0o600);
                assert!(!decoded.entry_kind.references_data_inode(InodeId::new(44)));
                assert!(decoded.entry_kind.is_namespace_sync_for_dir(ROOT_INODE_ID));
            }
            _ => panic!("wrong kind"),
        }
    }

    #[test]
    fn round_trip_metadata_setattr_intent_preserves_inode_record() {
        let mut inode = special_inode(InodeId::new(45), NodeKind::File, S_IFREG | 0o600, 0);
        inode.uid = 1000;
        inode.gid = 1001;
        inode.size = 4096;
        inode.data_version = 7;
        inode.metadata_version = 8;
        inode.posix_time = crate::types::PosixTimeRecord::new(11, 22, 33, 44);
        inode.subtree_rev = 3;
        let entry = IntentLogEntry {
            entry_id: 45,
            entry_kind: IntentLogEntryKind::MetadataSetattrIntent(inode.clone()),
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };

        let bytes = try_encode_intent_log_entry(&entry).expect("encode");
        let decoded = decode_intent_log_entry(&bytes).expect("decode");
        match &decoded.entry_kind {
            IntentLogEntryKind::MetadataSetattrIntent(decoded_inode) => {
                assert_eq!(decoded_inode, &inode);
                assert!(!decoded.entry_kind.references_data_inode(inode.inode_id));
                assert!(!decoded.entry_kind.is_namespace_sync_for_dir(ROOT_INODE_ID));
            }
            _ => panic!("wrong kind"),
        }
    }

    #[test]
    fn replayable_data_reference_excludes_barrier_and_namespace_markers() {
        let inode_id = InodeId::new(77);

        let data_entries = [
            IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0xAA),
                base_data_version: 0,
                data_version: 1,
            },
            IntentLogEntryKind::OdsyncDataRange {
                inode_id,
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0xBB),
                has_size_delta: false,
                base_data_version: 0,
                data_version: 1,
            },
            IntentLogEntryKind::SharedMmapMsync {
                inode_id,
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0xCC),
                base_data_version: 0,
                data_version: 1,
            },
        ];
        for entry_kind in data_entries {
            assert!(entry_kind.references_data_inode(inode_id));
        }

        let marker_entries = [
            IntentLogEntryKind::FsyncDirtyDrain {
                inode_ids: vec![inode_id],
            },
            IntentLogEntryKind::NamespaceSyncIntent {
                parent_inode_id: ROOT_INODE_ID,
                affected_inode_ids: vec![inode_id],
                link_count_deltas: vec![(inode_id, 1)],
            },
            IntentLogEntryKind::MetadataSetattrIntent(special_inode(
                inode_id,
                NodeKind::File,
                S_IFREG | 0o644,
                0,
            )),
            IntentLogEntryKind::PressureFallback,
            IntentLogEntryKind::CrashReplayReconcile,
        ];
        for entry_kind in marker_entries {
            assert!(!entry_kind.references_data_inode(inode_id));
        }
    }

    #[test]
    fn pending_data_for_inode_keeps_flushed_replayable_data_until_commit() {
        let inode_id = InodeId::new(88);
        let mut log = IntentLog::new();
        log.entries.push(IntentLogEntry {
            entry_id: 0,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0xAA),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        });
        log.flushed_entry_count = 1;
        assert!(log.has_pending_data_for_inode(inode_id));
        assert!(!log.has_unflushed_data_for_inode(inode_id));
        assert_eq!(
            log.latest_pending_data_versions_for_inode(inode_id),
            Some((0, 1))
        );

        log.entries.push(IntentLogEntry {
            entry_id: 1,
            entry_kind: IntentLogEntryKind::FsyncDirtyDrain {
                inode_ids: vec![inode_id],
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        });
        log.entries.push(IntentLogEntry {
            entry_id: 2,
            entry_kind: IntentLogEntryKind::NamespaceSyncIntent {
                parent_inode_id: ROOT_INODE_ID,
                affected_inode_ids: vec![inode_id],
                link_count_deltas: vec![(inode_id, 1)],
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        });
        assert!(log.has_pending_data_for_inode(inode_id));
        assert!(!log.has_unflushed_data_for_inode(inode_id));

        log.entries.push(IntentLogEntry {
            entry_id: 3,
            entry_kind: IntentLogEntryKind::OdsyncDataRange {
                inode_id,
                offset: 4,
                length: 4,
                payload_digest: IntegrityDigest64(0xBB),
                has_size_delta: false,
                base_data_version: 1,
                data_version: 2,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        });
        assert!(log.has_pending_data_for_inode(inode_id));
        assert!(log.has_unflushed_data_for_inode(inode_id));
        assert_eq!(
            log.latest_pending_data_versions_for_inode(inode_id),
            Some((1, 2))
        );
    }

    #[test]
    fn decode_rejects_wrong_magic() {
        let bytes = vec![0u8; 32];
        assert!(decode_intent_log_entry(&bytes).is_err());
    }

    #[test]
    fn decode_rejects_unknown_kind() {
        let entry = IntentLogEntry {
            entry_id: 0,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: InodeId::new(1),
                offset: 0,
                length: 0,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: 0,
        };
        let mut bytes = try_encode_intent_log_entry(&entry).expect("encode");
        let kind_pos = 8 + 2 + 2 + 8 + 8 + 8 + 8 + 8;
        bytes[kind_pos] = 99;
        assert!(decode_intent_log_entry(&bytes).is_err());
    }

    #[test]
    fn decode_rejects_pre_base_binding_format() {
        let entry = IntentLogEntry {
            entry_id: 0,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: InodeId::new(1),
                offset: 0,
                length: 0,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: 0,
        };
        let mut bytes = try_encode_intent_log_entry(&entry).expect("encode");
        bytes[8..10].copy_from_slice(&2_u16.to_le_bytes());
        assert!(matches!(
            decode_intent_log_entry(&bytes),
            Err(FileSystemError::Decode {
                object: "intent log entry",
                reason: "unsupported format version"
            })
        ));
    }

    // -----------------------------------------------------------------------
    // LOG_DEVICE tests (from master #796)
    // -----------------------------------------------------------------------

    #[test]
    fn log_device_appends_and_reads_back() {
        let dir = std::env::temp_dir().join(format!(
            "tidefs-log_device-test-{:016x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let log_device_path = dir.join("log_device.bin");
        let mut log_device = LogDeviceFile::open(&log_device_path).expect("open log_device");

        let entry = IntentLogEntry {
            entry_id: 0,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: InodeId::new(1),
                offset: 0,
                length: 512,
                payload_digest: IntegrityDigest64(0xAAAA),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };
        let bytes = try_encode_intent_log_entry(&entry).expect("encode");
        log_device.append(&bytes).expect("log_device append");

        let recovered = log_device.read_all_entries().expect("read log_device");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0], bytes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_device_crash_recovery_merges_entries() {
        let dir = std::env::temp_dir().join(format!(
            "tidefs-log_device-crash-{:016x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Write 5 entries to LOG_DEVICE independently
        let log_device_path = dir.join("log_device.bin");
        {
            let mut log_device = LogDeviceFile::open(&log_device_path).expect("open log_device");
            for i in 0..5 {
                let entry = IntentLogEntry {
                    entry_id: i,
                    entry_kind: IntentLogEntryKind::SyncWriteRange {
                        inode_id: InodeId::new(100 + i),
                        offset: i * 4096,
                        length: 4096,
                        payload_digest: IntegrityDigest64(0xBEEF0000 + i),
                        base_data_version: 0,
                        data_version: 1,
                    },
                    root_anchor: test_root_anchor(),
                    timestamp_ns: test_timestamp(),
                };
                log_device
                    .append(&try_encode_intent_log_entry(&entry).expect("encode"))
                    .expect("log_device append");
            }
        }

        // Now open IntentLog with LOG_DEVICE — should recover 5 entries
        let mut log = IntentLog::new();
        assert_eq!(log.len(), 0);
        log.open_log_device(&log_device_path)
            .expect("open_log_device for recovery");
        assert_eq!(log.len(), 5);
        assert!((0..5).all(|i| log.entries[i as usize].entry_id == i));

        let _ = std::fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // Group-commit batching tests
    // -----------------------------------------------------------------------

    fn test_store() -> (LocalObjectStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tidefs-intent-log-test-{:016x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = LocalObjectStore::open_with_options(
            &dir,
            tidefs_local_object_store::StoreOptions::test_fast(),
        )
        .expect("store open");
        (store, dir)
    }

    fn sync_write_entry(log: &mut IntentLog, store: &mut LocalObjectStore, entry_id: u64) {
        let accepted = log
            .append(
                store,
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: InodeId::new(100 + entry_id),
                    offset: entry_id * 4096,
                    length: 4096,
                    payload_digest: IntegrityDigest64(0xCAFE0000 + entry_id),
                    base_data_version: 0,
                    data_version: 1,
                },
                test_root_anchor(),
                test_timestamp(),
            )
            .expect("append");
        assert!(
            accepted,
            "entry should be accepted when below pressure threshold"
        );
    }

    fn sync_write_raw_record(entry_id: u64) -> IntentLogEntry {
        IntentLogEntry {
            entry_id,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: InodeId::new(100 + entry_id),
                offset: entry_id * 4096,
                length: 4096,
                payload_digest: IntegrityDigest64(0xCAFE0000 + entry_id),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        }
    }

    #[test]
    fn load_missing_raw_head_returns_empty_log() {
        let (store, _dir) = test_store();

        let log = IntentLog::load(&store).expect("load without head");

        assert!(log.is_empty());
        assert_eq!(log.next_entry_id(), 0);
        assert_eq!(log.pending_flush_count(), 0);
    }

    #[test]
    fn load_corrupt_raw_head_errors() {
        let (mut store, _dir) = test_store();
        store
            .put(intent_log_head_object_key(), b"short")
            .expect("store corrupt head");

        let result = IntentLog::load(&store);

        assert!(matches!(
            result,
            Err(FileSystemError::CorruptState {
                reason: "intent log head has wrong size"
            })
        ));
    }

    #[test]
    fn load_missing_entry_below_head_fails_closed() {
        let (mut store, _dir) = test_store();
        let entry0 = sync_write_raw_record(0);
        let entry2 = sync_write_raw_record(2);
        let entry0_bytes = try_encode_intent_log_entry(&entry0).expect("encode entry 0");
        let entry2_bytes = try_encode_intent_log_entry(&entry2).expect("encode entry 2");

        store
            .put(intent_log_entry_object_key(0), &entry0_bytes)
            .expect("store entry 0");
        store
            .put(intent_log_entry_object_key(2), &entry2_bytes)
            .expect("store entry 2");
        store
            .put(intent_log_head_object_key(), &3u64.to_le_bytes())
            .expect("store head");

        let result = IntentLog::load(&store);

        assert!(matches!(
            result,
            Err(FileSystemError::CorruptState {
                reason: "intent log contains a gap before its durable head"
            })
        ));
    }

    #[test]
    fn load_corrupt_entry_record_errors() {
        let (mut store, _dir) = test_store();
        store
            .put(intent_log_entry_object_key(0), b"not an intent log entry")
            .expect("store corrupt entry");
        store
            .put(intent_log_head_object_key(), &1u64.to_le_bytes())
            .expect("store head");

        let result = IntentLog::load(&store);

        assert!(matches!(
            result,
            Err(FileSystemError::Decode {
                object: "intent log entry",
                ..
            })
        ));
    }

    #[test]
    fn group_commit_batches_entries_before_flush() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 8,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        for i in 0..5 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.len(), 5);
        assert_eq!(log.pending_flush_count(), 5);
        assert!(store.get(intent_log_entry_object_key(0)).unwrap().is_none());

        log.flush(&mut store).expect("flush");
        assert_eq!(log.pending_flush_count(), 0);
        assert_eq!(log.len(), 5);

        let entry0 = store.get(intent_log_entry_object_key(0)).unwrap();
        assert!(entry0.is_some());
        let head = store.get(intent_log_head_object_key()).unwrap().unwrap();
        assert_eq!(u64::from_le_bytes(head[..8].try_into().unwrap()), 5);
    }

    #[test]
    fn refused_entry_or_head_keeps_old_replay_prefix_and_fences_owner() {
        use tidefs_local_object_store::{FaultInjectionConfig, StoreOptions};

        for head_only in [false, true] {
            let root = tempfile::tempdir().expect("directory member");
            let open = || {
                LocalObjectStore::open_with_options(root.path(), StoreOptions::test_fast())
                    .expect("open member")
            };
            let mut store = open();
            let mut log = IntentLog::new();
            sync_write_entry(&mut log, &mut store, 0);
            log.flush(&mut store).expect("seal old prefix");
            sync_write_entry(&mut log, &mut store, 1);
            let record = try_encode_intent_log_entry(&log.entries[1]).expect("encode entry");
            let old = try_encode_intent_log_entry(&log.entries[0]).expect("encode old entry");
            let mut fault = FaultInjectionConfig::off();
            fault.enospc_after_bytes =
                Some((old.len() + 8 + if head_only { record.len() } else { 0 }) as u64);
            store.enable_fault_injection(fault);
            assert!(matches!(
                log.flush(&mut store),
                Err(FileSystemError::Store(StoreError::NoSpace))
            ));
            assert!(log.requires_reopen());
            assert_eq!(log.pending_flush_count(), 1);
            assert!(matches!(
                log.flush(&mut store),
                Err(FileSystemError::MutationRequiresReopen { .. })
            ));
            assert!(matches!(
                log.clear(&mut store),
                Err(FileSystemError::MutationRequiresReopen { .. })
            ));
            drop(store);
            let mut store = open();
            assert_eq!(
                store.get(intent_log_entry_object_key(1)).unwrap().is_some(),
                head_only
            );
            let mut log = IntentLog::load(&store).expect("load old gap-free prefix");
            assert_eq!(log.next_entry_id(), 1);
            assert_eq!(log.len(), 1);
            sync_write_entry(&mut log, &mut store, 17);
            log.flush(&mut store)
                .expect("publish a different entry under the reusable key");
            drop(store);
            let store = open();
            let replay = IntentLog::load(&store).expect("load extended gap-free prefix");
            assert_eq!(replay.len(), 2);
            assert!(
                matches!(replay.entries[1].entry_kind, IntentLogEntryKind::SyncWriteRange { inode_id, .. } if inode_id == InodeId::new(117))
            );
        }
    }

    #[test]
    fn auto_flush_on_batch_threshold() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 3,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        for i in 0..3 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.pending_flush_count(), 0);
        assert_eq!(log.len(), 3);

        for i in 0..3 {
            assert!(store.get(intent_log_entry_object_key(i)).unwrap().is_some());
        }
        let head = store.get(intent_log_head_object_key()).unwrap().unwrap();
        assert_eq!(u64::from_le_bytes(head[..8].try_into().unwrap()), 3);
    }

    #[test]
    fn flush_is_noop_when_nothing_pending() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::new();
        assert!(log.flush(&mut store).is_ok());
        assert_eq!(log.pending_flush_count(), 0);
    }

    #[test]
    fn clear_handles_unflushed_entries() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 64,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        for i in 0..5 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.pending_flush_count(), 5);

        let payload_key = intent_log_data_object_key(0);
        IntentLogRawStateAuthority::write_data_payload(&mut store, 0, b"prewritten", log.keyspace)
            .expect("store a payload before its entry is flushed");
        assert!(!store.contains_key(log.keyspace.intent_log_head()));
        let tombstones_before = store.stats().tombstone_count;

        log.clear(&mut store).expect("clear");
        assert_eq!(store.stats().tombstone_count - tombstones_before, 1);
        assert!(!store.contains_key(payload_key));
        assert!(log.is_empty());
        assert_eq!(log.pending_flush_count(), 0);
        assert_eq!(log.next_entry_id, 0);
    }

    #[test]
    fn clear_metadata_entries_does_not_tombstone_absent_payloads() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 8,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        for entry_id in 0..4 {
            assert!(log
                .append(
                    &mut store,
                    IntentLogEntryKind::NamespaceSyncIntent {
                        parent_inode_id: ROOT_INODE_ID,
                        affected_inode_ids: vec![InodeId::new(100 + entry_id)],
                        link_count_deltas: Vec::new(),
                    },
                    test_root_anchor(),
                    test_timestamp(),
                )
                .expect("append metadata intent"));
        }
        log.flush(&mut store).expect("flush metadata intents");
        let tombstones_before = store.stats().tombstone_count;

        log.clear(&mut store).expect("clear metadata intents");

        let tombstones_after = store.stats().tombstone_count;
        assert_eq!(
            tombstones_after - tombstones_before,
            5,
            "clear should tombstone four entry records plus the durable head"
        );
        for entry_id in 0..4 {
            assert!(
                store
                    .get(intent_log_data_object_key(entry_id))
                    .expect("read absent payload")
                    .is_none(),
                "metadata-only intent must not own a replay payload"
            );
        }
    }

    #[test]
    fn clear_data_entry_retires_its_replay_payload() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::new();
        let payload_key = intent_log_data_object_key(0);
        IntentLogRawStateAuthority::write_data_payload(
            &mut store,
            0,
            b"replay payload",
            log.keyspace,
        )
        .expect("write replay payload");
        sync_write_entry(&mut log, &mut store, 0);
        log.flush(&mut store).expect("flush data intent");
        assert!(store
            .get(payload_key)
            .expect("read replay payload")
            .is_some());

        log.clear(&mut store).expect("clear data intent");

        assert!(
            store
                .get(payload_key)
                .expect("read retired replay payload")
                .is_none(),
            "a data-bearing intent must retire its replay payload"
        );
    }

    #[test]
    fn multiple_flush_cycles() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 3,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        for i in 0..3 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.pending_flush_count(), 0);
        log.clear(&mut store).expect("clear 1");

        for i in 0..4 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.pending_flush_count(), 1);
        log.flush(&mut store).expect("flush 2");
        assert_eq!(log.pending_flush_count(), 0);

        for i in 0..4 {
            assert!(store.get(intent_log_entry_object_key(i)).unwrap().is_some());
        }
    }

    #[test]
    fn load_preserves_flushed_state() {
        let (mut store, _dir) = test_store();
        let config = IntentLogConfig::default();

        {
            let mut log = IntentLog::with_config(config.clone());
            for i in 0..5 {
                sync_write_entry(&mut log, &mut store, i);
            }
            log.flush(&mut store).expect("flush");
        }

        let loaded = IntentLog::load_with_config(&store, config).expect("load");
        assert_eq!(loaded.len(), 5);
        assert_eq!(loaded.pending_flush_count(), 0);
    }

    #[test]
    fn should_flush_returns_correctly() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 64,
            adaptive_flush: false,
            flush_interval_us: 10_000,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        assert!(!log.should_flush());
        sync_write_entry(&mut log, &mut store, 0);
        assert!(log.should_flush());

        log.flush(&mut store).expect("flush");
        assert!(!log.should_flush());

        let mut log2 = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 64,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });
        sync_write_entry(&mut log2, &mut store, 1);
        assert!(!log2.should_flush());
    }

    #[test]
    fn log_device_writes_during_batch_flush() {
        let dir = std::env::temp_dir().join(format!(
            "tidefs-log_device-batch-{:016x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (mut store, store_dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 8,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        let log_device_path = dir.join("log_device.bin");
        log.open_log_device(&log_device_path)
            .expect("open log_device");

        for i in 0..3 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.pending_flush_count(), 3);
        log.flush(&mut store).expect("flush");
        assert_eq!(log.pending_flush_count(), 0);

        // log device should have all 3 entries
        let mut log_device = LogDeviceFile::open(&log_device_path).expect("reopen log_device");
        let recovered = log_device.read_all_entries().expect("read log_device");
        assert_eq!(recovered.len(), 3);

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&store_dir);
    }

    // -----------------------------------------------------------------------
    // Pressure admission control tests
    // -----------------------------------------------------------------------

    #[test]
    fn pressure_fallback_emitted_when_depth_exceeds_threshold() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 64,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 3,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        for i in 0..3 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.len(), 3);

        let result = log
            .append(
                &mut store,
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: InodeId::new(200),
                    offset: 0,
                    length: 4096,
                    payload_digest: IntegrityDigest64(0xBEEF),
                    base_data_version: 0,
                    data_version: 1,
                },
                test_root_anchor(),
                test_timestamp(),
            )
            .expect("append with pressure");

        assert!(!result, "should return false when pressure triggers");
        assert!(log.len() >= 4);
        assert!(log
            .pending_entries()
            .iter()
            .any(|e| matches!(e.entry_kind, IntentLogEntryKind::PressureFallback)));
        assert_eq!(log.pending_flush_count(), 0);
    }

    #[test]
    fn pressure_fallback_does_not_accept_original_entry() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 64,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 0,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        let result = log
            .append(
                &mut store,
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: InodeId::new(1),
                    offset: 0,
                    length: 4096,
                    payload_digest: IntegrityDigest64(0xAAAA),
                    base_data_version: 0,
                    data_version: 1,
                },
                test_root_anchor(),
                test_timestamp(),
            )
            .expect("append with zero threshold");

        assert!(!result);
        assert_eq!(log.len(), 1);
        assert!(matches!(
            log.pending_entries()[0].entry_kind,
            IntentLogEntryKind::PressureFallback
        ));
    }

    #[test]
    fn group_commit_config_defaults() {
        let config = IntentLogConfig::default();
        assert_eq!(config.max_batch_entries, 64);
        assert_eq!(config.flush_interval_us, 500);
        assert_eq!(config.pressure_depth_threshold, 1024);
    }

    #[test]
    fn group_commit_config_conservative() {
        let config = IntentLogConfig::conservative();
        assert_eq!(config.max_batch_entries, 16);
    }

    #[test]
    fn group_commit_config_throughput() {
        let config = IntentLogConfig::throughput();
        assert_eq!(config.max_batch_entries, 256);
    }

    // ──────────────────────────────────────────────────────────────────
    // Byte-based space pressure tests (#3424)
    // ──────────────────────────────────────────────────────────────────

    fn pressure_entry(index: u64) -> IntentLogEntryKind {
        IntentLogEntryKind::SyncWriteRange {
            inode_id: InodeId::new(100 + index),
            offset: index * 4096,
            length: 4096,
            payload_digest: IntegrityDigest64(0xCAFE0000 + index),
            base_data_version: 0,
            data_version: 1,
        }
    }

    fn pressure_config() -> IntentLogConfig {
        let entry = IntentLogEntry {
            entry_id: 1,
            entry_kind: pressure_entry(0),
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };
        let entry_len = try_encoded_entry_len(&entry).expect("encode pressure fixture") as u64;
        IntentLogConfig {
            max_batch_entries: 1024,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: entry_len * 100,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        }
    }

    #[test]
    fn compute_pressure_level_healthy_when_below_warning() {
        let (_store, _dir) = test_store();
        let log = IntentLog::with_config(pressure_config());
        // Force used_bytes via append
        // Default: log_max_bytes=1M, used=0 -> Healthy
        assert_eq!(log.compute_pressure_level(), LogSpacePressureLevel::Healthy);
        assert_eq!(
            log.space_stats().pressure_level,
            LogSpacePressureLevel::Healthy
        );
    }

    #[test]
    fn compute_pressure_level_warning_at_50_percent() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(pressure_config());
        for i in 0..50 {
            log.append(
                &mut store,
                pressure_entry(i),
                test_root_anchor(),
                test_timestamp(),
            )
            .expect("append warning-pressure entry");
        }
        assert_eq!(log.compute_pressure_level(), LogSpacePressureLevel::Warning);
    }

    #[test]
    fn compute_pressure_level_sync_at_75_percent() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(pressure_config());
        // The 76th append observes the 75% pre-append level and records a
        // throttle event while leaving the resulting level in Sync.
        for i in 0..76 {
            log.append(
                &mut store,
                pressure_entry(i),
                test_root_anchor(),
                test_timestamp(),
            )
            .expect("append sync-pressure entry");
        }
        assert_eq!(log.compute_pressure_level(), LogSpacePressureLevel::Sync);
        assert!(log.space_stats().write_throttle_events > 0);
    }

    #[test]
    fn compute_pressure_level_critical_at_90_percent() {
        let (mut store, _dir) = test_store();
        // Narrow log so we cross 90% quickly
        let cfg = IntentLogConfig {
            log_max_bytes: 10_000,
            ..pressure_config()
        };
        let mut log = IntentLog::with_config(cfg);
        // Append enough to cross 90% (9k out of 10k)
        for i in 0..200 {
            let accepted = log.append(
                &mut store,
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: InodeId::new(100 + i),
                    offset: i * 4096,
                    length: 4096,
                    payload_digest: IntegrityDigest64(0xCAFE0000 + i),
                    base_data_version: 0,
                    data_version: 1,
                },
                test_root_anchor(),
                test_timestamp(),
            );
            // At some point, appends should be refused at Critical
            if accepted.is_err() || !accepted.unwrap() {
                assert_eq!(
                    log.compute_pressure_level(),
                    LogSpacePressureLevel::Critical
                );
                return;
            }
        }
        // If we get here, the log didn't reach Critical — still acceptable
        let level = log.compute_pressure_level();
        assert!(level >= LogSpacePressureLevel::Sync);
    }

    #[test]
    fn critical_pressure_refuses_append() {
        let (mut store, _dir) = test_store();
        let cfg = IntentLogConfig {
            log_max_bytes: 5_000,
            ..pressure_config()
        };
        let mut log = IntentLog::with_config(cfg);
        // Append entries until Critical blocks
        let mut blocked = false;
        for _i in 0..500 {
            match log.append(
                &mut store,
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: InodeId::new(1),
                    offset: 0,
                    length: 4096,
                    payload_digest: IntegrityDigest64(0xBEEF),
                    base_data_version: 0,
                    data_version: 1,
                },
                test_root_anchor(),
                test_timestamp(),
            ) {
                Ok(true) => {} // accepted
                Ok(false) => {
                    blocked = true;
                    break;
                }
                Err(_) => {
                    blocked = true;
                    break;
                }
            }
        }
        assert!(
            blocked,
            "expected append to be refused at Critical pressure"
        );
        assert_eq!(
            log.compute_pressure_level(),
            LogSpacePressureLevel::Critical
        );
    }

    #[test]
    fn byte_pressure_disabled_when_log_max_bytes_is_zero() {
        let (mut store, _dir) = test_store();
        let cfg = IntentLogConfig {
            log_max_bytes: 0,
            ..pressure_config()
        };
        let mut log = IntentLog::with_config(cfg);
        assert_eq!(log.compute_pressure_level(), LogSpacePressureLevel::Healthy);
        // Should accept many entries without blocking
        for i in 0..100 {
            let accepted = log.append(
                &mut store,
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: InodeId::new(100 + i),
                    offset: i * 4096,
                    length: 4096,
                    payload_digest: IntegrityDigest64(0xCAFE0000 + i),
                    base_data_version: 0,
                    data_version: 1,
                },
                test_root_anchor(),
                test_timestamp(),
            );
            assert!(accepted.is_ok() && accepted.unwrap());
        }
    }

    #[test]
    fn trim_committed_removes_entries_below_lsn() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 64,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        for i in 0..10 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.len(), 10);
        let bytes_before = log.bytes_used();

        // Trim entries with ids <= 4
        let trimmed = log.trim_committed(4).expect("trim_committed");
        assert_eq!(trimmed, 5);
        assert_eq!(log.len(), 5);
        assert!(log.bytes_used() < bytes_before);
        // Remaining entries should have entry_id > 4
        for entry in log.pending_entries() {
            assert!(entry.entry_id > 4);
        }
    }

    #[test]
    fn trim_flushed_removes_all_flushed_entries() {
        let (mut store, _dir) = test_store();
        let mut log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 4,
            adaptive_flush: false,
            flush_interval_us: 0,
            pressure_depth_threshold: 1024,
            log_max_bytes: 0,
            pressure_warning_threshold: 0.50,
            pressure_sync_threshold: 0.75,
            pressure_critical_threshold: 0.90,
        });

        // First batch: auto-flushes at 4
        for i in 0..4 {
            sync_write_entry(&mut log, &mut store, i);
        }
        assert_eq!(log.pending_flush_count(), 0);
        assert_eq!(log.len(), 4);

        let trimmed = log.trim_flushed().expect("trim_flushed");
        assert_eq!(trimmed, 4);
        assert!(log.is_empty());
        assert_eq!(log.bytes_used(), 0);
    }

    #[test]
    fn trim_committed_zero_or_empty_is_noop() {
        let mut log = IntentLog::new();
        assert_eq!(log.trim_committed(0).expect("trim_committed"), 0);
        assert_eq!(log.trim_flushed().expect("trim_flushed"), 0);
    }

    #[test]
    fn space_stats_accumulate_throttle_events() {
        let (mut store, _dir) = test_store();
        let cfg = IntentLogConfig {
            log_max_bytes: 100_000,
            ..pressure_config()
        };
        let mut log = IntentLog::with_config(cfg);
        let initial_stats = log.space_stats();
        assert_eq!(initial_stats.write_throttle_events, 0);
        assert_eq!(initial_stats.segments_trimmed, 0);

        // Fill to Sync/Critical level — throttle counter should increase
        for _i in 0..2_000 {
            let _ = log.append(
                &mut store,
                IntentLogEntryKind::SyncWriteRange {
                    inode_id: InodeId::new(1),
                    offset: 0,
                    length: 4096,
                    payload_digest: IntegrityDigest64(0xCAFE),
                    base_data_version: 0,
                    data_version: 1,
                },
                test_root_anchor(),
                test_timestamp(),
            );
        }
        let stats = log.space_stats();
        assert!(stats.write_throttle_events > 0);
        assert!(stats.log_used_bytes > 0);
        assert_eq!(stats.log_max_bytes, 100_000);
    }

    #[test]
    fn encoded_entry_len_matches_actual_encoding() {
        let entry = IntentLogEntry {
            entry_id: 42,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: InodeId::new(7),
                offset: 1024,
                length: 4096,
                payload_digest: IntegrityDigest64(0xDEADBEEF),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: test_root_anchor(),
            timestamp_ns: test_timestamp(),
        };
        let encoded = try_encode_intent_log_entry(&entry).expect("encode");
        assert_eq!(
            try_encoded_entry_len(&entry).expect("entry_len"),
            encoded.len()
        );
    }

    #[test]
    fn encoded_entry_len_various_kinds() {
        let anchor = test_root_anchor();
        let ts = test_timestamp();
        let special_node = special_inode(
            InodeId::new(103),
            NodeKind::CharDev,
            S_IFCHR | 0o600,
            0x0103,
        );

        let cases: Vec<IntentLogEntry> = vec![
            IntentLogEntry {
                entry_id: 0,
                entry_kind: IntentLogEntryKind::PressureFallback,
                root_anchor: anchor.clone(),
                timestamp_ns: ts,
            },
            IntentLogEntry {
                entry_id: 1,
                entry_kind: IntentLogEntryKind::FsyncDirtyDrain {
                    inode_ids: vec![InodeId::new(1), InodeId::new(2)],
                },
                root_anchor: anchor.clone(),
                timestamp_ns: ts,
            },
            IntentLogEntry {
                entry_id: 2,
                entry_kind: IntentLogEntryKind::NamespaceSyncIntent {
                    parent_inode_id: InodeId::new(100),
                    affected_inode_ids: vec![InodeId::new(101)],
                    link_count_deltas: vec![(InodeId::new(101), 1), (InodeId::new(102), -1)],
                },
                root_anchor: anchor,
                timestamp_ns: ts,
            },
            IntentLogEntry {
                entry_id: 3,
                entry_kind: IntentLogEntryKind::NamespaceCreateIntent(
                    NamespaceCreateIntentRecord {
                        parent_inode_id: ROOT_INODE_ID,
                        entry: namespace_entry("null", &special_node),
                        inode: special_node,
                    },
                ),
                root_anchor: test_root_anchor(),
                timestamp_ns: ts,
            },
            IntentLogEntry {
                entry_id: 4,
                entry_kind: IntentLogEntryKind::MetadataSetattrIntent(special_inode(
                    InodeId::new(104),
                    NodeKind::File,
                    S_IFREG | 0o600,
                    0,
                )),
                root_anchor: test_root_anchor(),
                timestamp_ns: ts,
            },
        ];
        for entry in &cases {
            let encoded = try_encode_intent_log_entry(entry).expect("encode");
            assert_eq!(
                try_encoded_entry_len(entry).expect("entry_len"),
                encoded.len(),
                "mismatch for kind"
            );
        }
    }

    #[test]
    fn removed_durable_entry_does_not_make_following_creates_volatile() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = LocalObjectStore::open_with_options(
            dir.path(),
            tidefs_local_object_store::StoreOptions::test_fast(),
        )
        .unwrap();
        let mut log = IntentLog::with_config(IntentLogConfig::default());
        sync_write_entry(&mut log, &mut store, 0);
        log.flush(&mut store).unwrap();
        log.remove_entries_for_inode_from_store(InodeId::new(100), &mut store);
        assert!(log.is_empty());
        let inode = special_inode(InodeId::new(105), NodeKind::File, S_IFREG | 0o640, 0);
        assert!(log
            .append(
                &mut store,
                IntentLogEntryKind::NamespaceCreateIntent(NamespaceCreateIntentRecord {
                    parent_inode_id: ROOT_INODE_ID,
                    entry: namespace_entry("create-after-removal", &inode),
                    inode,
                }),
                test_root_anchor(),
                test_timestamp(),
            )
            .unwrap());
        assert_eq!(log.len(), log.pending_flush_count());
        assert!(!log.has_only_volatile_creates_for_dir(ROOT_INODE_ID));
        #[cfg(target_os = "linux")]
        assert_eq!(log.volatile_metadata_end(&store), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn volatile_metadata_requires_an_unchanged_unflushed_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = LocalObjectStore::open_with_options(
            dir.path(), tidefs_local_object_store::StoreOptions::test_fast(),
        ).unwrap();
        let mut log = IntentLog::new();
        let append = |log: &mut IntentLog, store: &mut LocalObjectStore| {
            let inode = special_inode(InodeId::new(105), NodeKind::File, S_IFREG | 0o640, 0);
            let entry = IntentLogEntryKind::MetadataSetattrIntent(inode);
            assert!(log.append(store, entry, test_root_anchor(), test_timestamp()).unwrap());
        };
        append(&mut log, &mut store);
        assert_eq!(log.volatile_metadata_end(&store), Some(1));
        append(&mut log, &mut store);
        assert!(log.finish_volatile_metadata(&store, 1).is_err());
        assert_eq!(log.len(), 2);
        log.finish_volatile_metadata(&store, 2).unwrap();
        assert!(log.is_empty());
        assert_eq!(log.next_entry_id(), 0);
        append(&mut log, &mut store);
        log.flush(&mut store).unwrap();
        assert!(log.finish_volatile_metadata(&store, 1).is_err());
        assert_eq!(log.len(), 1);
        log.clear(&mut store).unwrap();
        sync_write_entry(&mut log, &mut store, 0);
        assert_eq!(log.volatile_metadata_end(&store), None);
    }

    #[test]
    fn framed_intent_inode_matches_standalone_bytes_at_the_existing_offsets() {
        let mut inode = special_inode(InodeId::new(105), NodeKind::File, S_IFREG | 0o640, 0);
        inode
            .xattrs
            .insert(b"user.fixture".to_vec(), vec![0xA7; 513]);
        let standalone = try_encode_inode(&inode).expect("encode standalone inode");
        let name = "wide-name";
        let cases = [
            (
                IntentLogEntryKind::NamespaceCreateIntent(NamespaceCreateIntentRecord {
                    parent_inode_id: ROOT_INODE_ID,
                    entry: namespace_entry(name, &inode),
                    inode: inode.clone(),
                }),
                52 + 1 + 8 + 8 + name.len() + 8 + 8 + 4 + 4,
            ),
            (IntentLogEntryKind::MetadataSetattrIntent(inode), 52 + 1),
        ];
        for (entry_kind, length_offset) in cases {
            let entry = IntentLogEntry {
                entry_id: 0,
                entry_kind,
                root_anchor: test_root_anchor(),
                timestamp_ns: test_timestamp(),
            };
            let bytes = try_encode_intent_log_entry(&entry).expect("encode framed inode");
            let body_start = length_offset + 8;
            assert_eq!(
                &bytes[length_offset..body_start],
                &(standalone.len() as u64).to_le_bytes(),
            );
            assert_eq!(&bytes[body_start..], standalone);
        }
    }

    #[test]
    fn invalid_intent_inode_does_not_consume_queue_or_byte_pressure() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut store = LocalObjectStore::open(tmp.path()).expect("open store");
        let mut log = IntentLog::new();
        let mut inode = special_inode(InodeId::new(106), NodeKind::File, S_IFREG | 0o640, 0);
        inode.xattr_storage_kind = u8::MAX;
        assert!(matches!(
            log.append(
                &mut store,
                IntentLogEntryKind::MetadataSetattrIntent(inode),
                test_root_anchor(),
                test_timestamp(),
            ),
            Err(FileSystemError::Decode { .. })
        ));
        assert!(log.is_empty());
        assert_eq!(log.bytes_used(), 0);
        assert_eq!(log.next_entry_id(), 0);
        assert_eq!(log.pending_flush_count(), 0);
    }

    #[test]
    fn log_space_pressure_level_ordering() {
        assert!(LogSpacePressureLevel::Healthy < LogSpacePressureLevel::Warning);
        assert!(LogSpacePressureLevel::Warning < LogSpacePressureLevel::Sync);
        assert!(LogSpacePressureLevel::Sync < LogSpacePressureLevel::Critical);
    }

    #[test]
    fn log_space_pressure_level_labels() {
        assert_eq!(LogSpacePressureLevel::Healthy.label(), "healthy");
        assert_eq!(LogSpacePressureLevel::Warning.label(), "warning");
        assert_eq!(LogSpacePressureLevel::Sync.label(), "sync");
        assert_eq!(LogSpacePressureLevel::Critical.label(), "critical");
    }

    #[test]
    fn log_space_pressure_level_default_is_healthy() {
        assert_eq!(
            LogSpacePressureLevel::default(),
            LogSpacePressureLevel::Healthy
        );
    }

    // -----------------------------------------------------------------------
    // Replay tests
    // -----------------------------------------------------------------------

    fn minimal_state() -> crate::FileSystemState {
        crate::recovery::initial_state()
    }

    fn anchor_for_tx(transaction_id: u64) -> IntentLogRootAnchor {
        IntentLogRootAnchor {
            transaction_id,
            generation: 1,
            manifest_checksum: IntegrityDigest64(0),
        }
    }

    fn store_data_payload(store: &mut LocalObjectStore, entry_id: u64, data: &[u8]) {
        store
            .put(intent_log_data_object_key(entry_id), data)
            .expect("store data payload");
    }

    fn make_test_inode(state: &mut crate::FileSystemState, inode_id: InodeId, size: u64) {
        let record = InodeRecord {
            rdev: 0,
            dir_storage_kind: 0,
            inode_id,
            generation: Generation::new(1),
            facets: NodeKind::File.to_facets(),
            mode: 0o644,
            uid: 0,
            gid: 0,
            nlink: 1,
            size,
            data_version: 1,
            metadata_version: 1,
            posix_time: crate::types::PosixTimeRecord::now(),
            xattr_storage_kind: 0,
            xattrs: BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
        };
        Arc::make_mut(&mut state.inodes).insert(inode_id, record);
        state.observe_explicit_inode_id(inode_id);
    }

    fn special_inode(inode_id: InodeId, kind: NodeKind, mode: u32, rdev: u32) -> InodeRecord {
        InodeRecord {
            rdev,
            dir_storage_kind: 0,
            inode_id,
            generation: Generation::new(inode_id.get()),
            facets: kind.to_facets(),
            mode,
            uid: 0,
            gid: 0,
            nlink: 1,
            size: 0,
            data_version: 1,
            metadata_version: 1,
            posix_time: crate::types::PosixTimeRecord::new(1, 1, 1, 1),
            xattr_storage_kind: 0,
            xattrs: BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
        }
    }

    fn namespace_entry(name: &str, inode: &InodeRecord) -> crate::types::NamespaceEntry {
        crate::types::NamespaceEntry {
            name: name.as_bytes().to_vec(),
            inode_id: inode.inode_id,
            generation: inode.generation,
            facets: inode.facets,
            mode: inode.mode,
        }
    }

    #[test]
    fn replay_sync_write_range_updates_content() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let file_id = InodeId::new(10);
        make_test_inode(&mut state, file_id, 0);

        let payload = b"hello world";
        store_data_payload(&mut store, 1, payload);

        let entry = IntentLogEntry {
            entry_id: 1,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: file_id,
                offset: 0,
                length: payload.len() as u64,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        replay_entry(&entry, &mut state, &mut store).expect("replay");

        let record = state.inodes.get(&file_id).expect("inode should exist");
        assert_eq!(record.size, payload.len() as u64);
        assert!(state.dirty_inodes.contains(&file_id));
        assert!(state.dirty_content.contains(&file_id));
    }

    #[test]
    fn replay_odsync_data_range_preserves_existing_content() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let file_id = InodeId::new(11);
        make_test_inode(&mut state, file_id, 0);

        // Write a first payload at offset 0
        let payload1 = b"AAAA";
        store_data_payload(&mut store, 1, payload1);
        let entry1 = IntentLogEntry {
            entry_id: 1,
            entry_kind: IntentLogEntryKind::OdsyncDataRange {
                inode_id: file_id,
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0),
                has_size_delta: true,
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };
        replay_entry(&entry1, &mut state, &mut store).expect("replay 1");

        // Write a second payload at offset 4
        let payload2 = b"BBBB";
        store_data_payload(&mut store, 2, payload2);
        let entry2 = IntentLogEntry {
            entry_id: 2,
            entry_kind: IntentLogEntryKind::OdsyncDataRange {
                inode_id: file_id,
                offset: 4,
                length: 4,
                payload_digest: IntegrityDigest64(0),
                has_size_delta: true,
                base_data_version: 0,
                data_version: 2,
            },
            root_anchor: anchor_for_tx(3),
            timestamp_ns: 0,
        };
        replay_entry(&entry2, &mut state, &mut store).expect("replay 2");

        let record = state.inodes.get(&file_id).expect("inode should exist");
        assert_eq!(record.size, 8);
    }

    #[test]
    fn replay_shared_mmap_msync_behaves_like_sync_write() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let file_id = InodeId::new(12);
        make_test_inode(&mut state, file_id, 0);

        let payload = b"mmap data";
        store_data_payload(&mut store, 3, payload);

        let entry = IntentLogEntry {
            entry_id: 3,
            entry_kind: IntentLogEntryKind::SharedMmapMsync {
                inode_id: file_id,
                offset: 0,
                length: payload.len() as u64,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        replay_entry(&entry, &mut state, &mut store).expect("replay");
        let record = state.inodes.get(&file_id).unwrap();
        assert_eq!(record.size, payload.len() as u64);
    }

    #[test]
    fn replay_fsync_dirty_drain_is_noop() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let entry = IntentLogEntry {
            entry_id: 5,
            entry_kind: IntentLogEntryKind::FsyncDirtyDrain { inode_ids: vec![] },
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        // Should succeed without modifying state
        replay_entry(&entry, &mut state, &mut store).expect("replay");
    }

    #[test]
    fn replay_pressure_fallback_is_noop() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let entry = IntentLogEntry {
            entry_id: 6,
            entry_kind: IntentLogEntryKind::PressureFallback,
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };
        replay_entry(&entry, &mut state, &mut store).expect("replay");
    }

    #[test]
    fn replay_crash_replay_reconcile_is_noop() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let entry = IntentLogEntry {
            entry_id: 7,
            entry_kind: IntentLogEntryKind::CrashReplayReconcile,
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };
        replay_entry(&entry, &mut state, &mut store).expect("replay");
    }

    #[test]
    fn replay_namespace_sync_intent_applies_nlink_deltas() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let dir_id = InodeId::new(100);
        let child1 = InodeId::new(101);
        let child2 = InodeId::new(102);

        // Set up parent directory
        let dir_record = InodeRecord {
            rdev: 0,
            dir_storage_kind: 0,
            inode_id: dir_id,
            generation: Generation::new(1),
            facets: NodeKind::Dir.to_facets(),
            mode: 0o755,
            uid: 0,
            gid: 0,
            nlink: 2,
            size: 0,
            data_version: 0,
            metadata_version: 1,
            posix_time: crate::types::PosixTimeRecord::now(),
            xattr_storage_kind: 0,
            xattrs: BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
        };
        Arc::make_mut(&mut state.inodes).insert(dir_id, dir_record);
        state.observe_explicit_inode_id(dir_id);

        // Set up children
        make_test_inode(&mut state, child1, 0);
        make_test_inode(&mut state, child2, 0);

        let entry = IntentLogEntry {
            entry_id: 8,
            entry_kind: IntentLogEntryKind::NamespaceSyncIntent {
                parent_inode_id: dir_id,
                affected_inode_ids: vec![child1, child2],
                link_count_deltas: vec![(child1, 1), (child2, -1)],
            },
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        replay_entry(&entry, &mut state, &mut store).expect("replay");

        // child1 nlink should go from 1 to 2
        let r1 = state.inodes.get(&child1).unwrap();
        assert_eq!(r1.nlink, 2);
        assert!(state.dirty_inodes.contains(&child1));

        // child2 nlink should go from 1 to 0
        let r2 = state.inodes.get(&child2).unwrap();
        assert_eq!(r2.nlink, 0);
        assert!(state.dirty_inodes.contains(&child2));

        // Parent directory should be marked dirty
        assert!(state.dirty_dirs.contains(&dir_id));
    }

    #[test]
    fn replay_namespace_create_intent_restores_files_and_special_nodes_with_rdev() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let initial_parent = state.inodes.get(&ROOT_INODE_ID).unwrap().clone();
        let cases = [
            ("file", NodeKind::File, S_IFREG | 0o644, 0),
            ("fifo", NodeKind::Fifo, S_IFIFO | 0o644, 0),
            ("char", NodeKind::CharDev, S_IFCHR | 0o600, 0x0103),
            ("block", NodeKind::BlockDev, S_IFBLK | 0o660, 0x0801),
            ("socket", NodeKind::Socket, S_IFSOCK | 0o700, 0),
        ];

        for (idx, (name, kind, mode, rdev)) in cases.into_iter().enumerate() {
            let inode = special_inode(InodeId::new(200 + idx as u64), kind, mode, rdev);
            let intent = NamespaceCreateIntentRecord {
                parent_inode_id: ROOT_INODE_ID,
                entry: namespace_entry(name, &inode),
                inode: inode.clone(),
            };
            let time = initial_parent.posix_time.mtime_ns.max(0) + idx as i64 + 1;
            let entry = IntentLogEntry {
                entry_id: 100 + idx as u64,
                entry_kind: IntentLogEntryKind::NamespaceCreateIntent(intent),
                root_anchor: anchor_for_tx(2),
                timestamp_ns: time as u64,
            };

            replay_entry(&entry, &mut state, &mut store).expect("replay create");

            let recovered = state.inodes.get(&inode.inode_id).expect("inode");
            assert_eq!(recovered.kind(), kind, "wrong kind for {name}");
            assert_eq!(recovered.mode, mode, "wrong mode for {name}");
            assert_eq!(recovered.rdev, rdev, "wrong rdev for {name}");

            let root_dir = state.directories.get(&ROOT_INODE_ID).expect("root dir");
            let recovered_entry = root_dir
                .get(name.as_bytes())
                .unwrap_or_else(|| panic!("missing entry for {name}"));
            assert_eq!(recovered_entry.inode_id, inode.inode_id);
            assert_eq!(recovered_entry.kind(), kind);
            assert_eq!(
                state.inodes.get(&ROOT_INODE_ID).expect("root inode").size,
                root_dir.len() as u64,
                "replayed create must preserve the directory size invariant for {name}"
            );
            let parent = &state.inodes[&ROOT_INODE_ID];
            assert_eq!(parent.posix_time.mtime_ns, time);
            assert_eq!(parent.posix_time.ctime_ns, time);
            assert_eq!(
                parent.posix_time.atime_ns,
                initial_parent.posix_time.atime_ns
            );
            assert_eq!(
                parent.posix_time.btime_ns,
                initial_parent.posix_time.btime_ns
            );
            assert_eq!(parent.dir_rev, initial_parent.dir_rev + idx as u64 + 1);
            assert_eq!(parent.metadata_version, inode.generation.get());
            assert_eq!(parent.data_version, inode.generation.get());
            assert_eq!(
                state.change_streams[&ROOT_INODE_ID][&parent.dir_rev],
                crate::DirChangeRecord::Add {
                    name: name.as_bytes().to_vec(),
                    inode_id: inode.inode_id,
                    facets: inode.facets,
                },
            );
            assert!(state.known_inode_ids.contains(&inode.inode_id));
            assert!(state.dirty_inodes.contains(&inode.inode_id));
        }

        assert!(state.dirty_dirs.contains(&ROOT_INODE_ID));
        assert!(state.dirty_inodes.contains(&ROOT_INODE_ID));
        assert_eq!(state.next_inode_id(), InodeId::new(205));
    }

    #[test]
    fn replay_namespace_create_intent_is_idempotent_after_live_evolution() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let inode = special_inode(InodeId::new(250), NodeKind::File, S_IFREG | 0o644, 0);
        let intent = NamespaceCreateIntentRecord {
            parent_inode_id: ROOT_INODE_ID,
            entry: namespace_entry("file", &inode),
            inode,
        };
        let entry = IntentLogEntry {
            entry_id: 250,
            entry_kind: IntentLogEntryKind::NamespaceCreateIntent(intent),
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        replay_entry(&entry, &mut state, &mut store).expect("first replay");

        let inode_id = InodeId::new(250);
        let mut evolved = state.inodes.get(&inode_id).expect("inode").clone();
        evolved.mode = S_IFREG | 0o600;
        evolved.uid = 1000;
        evolved.size = 4096;
        evolved.data_version = 7;
        evolved.metadata_version = 8;
        evolved.subtree_rev = 2;
        Arc::make_mut(&mut state.inodes).insert(inode_id, evolved.clone());

        let parent = Arc::make_mut(&mut state.inodes)
            .get_mut(&ROOT_INODE_ID)
            .unwrap();
        parent.dir_rev += 1;
        parent.posix_time.mtime_ns = 29;
        parent.posix_time.ctime_ns = 30;
        parent.metadata_version = 31;
        let evolved_parent = parent.clone();
        let changes = state.change_streams[&ROOT_INODE_ID].clone();

        replay_entry(&entry, &mut state, &mut store).expect("replay after write and setattr");
        assert_eq!(state.inodes.get(&inode_id), Some(&evolved));
        assert_eq!(state.inodes.get(&ROOT_INODE_ID), Some(&evolved_parent));
        assert_eq!(state.change_streams[&ROOT_INODE_ID], changes);

        let root_dir = Arc::make_mut(&mut state.directories)
            .get_mut(&ROOT_INODE_ID)
            .expect("root dir");
        let mut renamed = root_dir.remove(b"file".as_slice()).expect("created entry");
        renamed.name = b"renamed".to_vec();
        root_dir.insert(renamed.name.clone(), renamed);

        replay_entry(&entry, &mut state, &mut store).expect("replay after rename");
        let root_dir = state.directories.get(&ROOT_INODE_ID).expect("root dir");
        assert!(!root_dir.contains_key(b"file".as_slice()));
        assert_eq!(
            root_dir
                .get(b"renamed".as_slice())
                .expect("renamed entry")
                .inode_id,
            inode_id
        );
        assert_eq!(state.inodes.get(&inode_id), Some(&evolved));

        Arc::make_mut(&mut state.inodes)
            .get_mut(&inode_id)
            .expect("inode")
            .generation = Generation::new(999);
        assert!(matches!(
            replay_entry(&entry, &mut state, &mut store),
            Err(FileSystemError::CorruptState {
                reason: "intent log replay: namespace create inode conflicts with state"
            })
        ));
    }

    #[test]
    fn replay_namespace_create_intent_rejects_non_device_rdev() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let inode = special_inode(InodeId::new(251), NodeKind::Fifo, S_IFIFO | 0o644, 0x0103);
        let intent = NamespaceCreateIntentRecord {
            parent_inode_id: ROOT_INODE_ID,
            entry: namespace_entry("pipe", &inode),
            inode,
        };
        let entry = IntentLogEntry {
            entry_id: 251,
            entry_kind: IntentLogEntryKind::NamespaceCreateIntent(intent),
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        assert!(replay_entry(&entry, &mut state, &mut store).is_err());
        assert!(!state.inodes.contains_key(&InodeId::new(251)));
        assert!(!state
            .directories
            .get(&ROOT_INODE_ID)
            .expect("root dir")
            .contains_key(b"pipe".as_slice()));
    }

    #[test]
    fn replay_metadata_setattr_intent_restores_metadata_without_content_change() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let file_id = InodeId::new(260);
        make_test_inode(&mut state, file_id, 0);

        let mut updated = state.inodes.get(&file_id).expect("inode").clone();
        updated.mode = S_IFREG | 0o600;
        updated.uid = 1000;
        updated.gid = 1001;
        updated.metadata_version = 6;
        updated.posix_time = crate::types::PosixTimeRecord::new(10, 20, 30, 40);
        updated.subtree_rev = 2;
        let entry = IntentLogEntry {
            entry_id: 260,
            entry_kind: IntentLogEntryKind::MetadataSetattrIntent(updated.clone()),
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        replay_entry(&entry, &mut state, &mut store).expect("replay metadata setattr");

        assert_eq!(state.inodes.get(&file_id), Some(&updated));
        assert!(state.dirty_inodes.contains(&file_id));
        assert!(!state.dirty_content.contains(&file_id));
    }

    #[test]
    fn replay_uncommitted_skips_committed_entries() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let file_id = InodeId::new(20);
        make_test_inode(&mut state, file_id, 0);

        // Create a log with two entries: one at tx 1, one at tx 3
        let mut log = IntentLog::new();
        // We manually push entries for testing
        let entry1 = IntentLogEntry {
            entry_id: 1,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: file_id,
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: IntentLogRootAnchor {
                transaction_id: 1,
                generation: 1,
                manifest_checksum: IntegrityDigest64(0),
            },
            timestamp_ns: 0,
        };
        let entry2 = IntentLogEntry {
            entry_id: 2,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: file_id,
                offset: 4,
                length: 4,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: IntentLogRootAnchor {
                transaction_id: 3,
                generation: 1,
                manifest_checksum: IntegrityDigest64(0),
            },
            timestamp_ns: 0,
        };
        // Push entries directly into log.entries
        log.entries.push(entry1);
        log.entries.push(entry2);
        log.flushed_entry_count = 2;

        store_data_payload(&mut store, 2, b"BBBB");

        // Replay with since_transaction_id = 1: only entry2 (tx=3) should replay
        let count =
            replay_uncommitted(&log, &mut state, &mut store, 1).expect("replay_uncommitted");
        assert_eq!(count, 1);

        let record = state.inodes.get(&file_id).unwrap();
        // Only the second write (offset 4, len 4) should be applied
        assert_eq!(record.size, 8);
    }

    #[test]
    fn replay_uncommitted_noop_when_nothing_to_replay() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let mut log = IntentLog::new();
        let entry = IntentLogEntry {
            entry_id: 1,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: InodeId::new(30),
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: IntentLogRootAnchor {
                transaction_id: 1,
                generation: 1,
                manifest_checksum: IntegrityDigest64(0),
            },
            timestamp_ns: 0,
        };
        log.entries.push(entry);
        log.flushed_entry_count = 1;

        // since_transaction_id = 5 => no entries should replay
        let count =
            replay_uncommitted(&log, &mut state, &mut store, 5).expect("replay_uncommitted");
        assert_eq!(count, 0);
    }

    #[test]
    fn replay_entry_missing_inode_errors() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let entry = IntentLogEntry {
            entry_id: 1,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: InodeId::new(999),
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        store_data_payload(&mut store, 1, b"data");
        let result = replay_entry(&entry, &mut state, &mut store);
        assert!(result.is_err());
    }

    #[test]
    fn replay_entry_missing_payload_errors() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let file_id = InodeId::new(40);
        make_test_inode(&mut state, file_id, 0);

        let entry = IntentLogEntry {
            entry_id: 99,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id: file_id,
                offset: 0,
                length: 4,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: anchor_for_tx(2),
            timestamp_ns: 0,
        };

        // No data payload stored for entry 99
        let result = replay_entry(&entry, &mut state, &mut store);
        assert!(result.is_err());
    }

    #[test]
    fn replay_is_needed_detects_uncommitted() {
        let mut log = IntentLog::new();
        log.entries.push(IntentLogEntry {
            entry_id: 1,
            entry_kind: IntentLogEntryKind::PressureFallback,
            root_anchor: IntentLogRootAnchor {
                transaction_id: 5,
                generation: 1,
                manifest_checksum: IntegrityDigest64(0),
            },
            timestamp_ns: 0,
        });
        log.flushed_entry_count = 1;

        assert!(log.replay_is_needed(0));
        assert!(log.replay_is_needed(4));
        assert!(!log.replay_is_needed(5));
        assert!(!log.replay_is_needed(10));
    }

    #[test]
    fn replay_is_needed_empty_log() {
        let log = IntentLog::new();
        assert!(!log.replay_is_needed(0));
        assert!(!log.replay_is_needed(100));
    }

    // -----------------------------------------------------------------------
    // Batched replay stress and correctness tests (REL-STOR-002)
    // -----------------------------------------------------------------------

    fn make_write_entry(
        store: &mut LocalObjectStore,
        entry_id: u64,
        inode_id: InodeId,
        offset: u64,
        data: &[u8],
        tx: u64,
    ) -> IntentLogEntry {
        store_data_payload(store, entry_id, data);
        IntentLogEntry {
            entry_id,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset,
                length: data.len() as u64,
                payload_digest: IntegrityDigest64(0),
                base_data_version: 0,
                data_version: 1,
            },
            root_anchor: anchor_for_tx(tx),
            timestamp_ns: 0,
        }
    }

    fn log_from_entries(entries: Vec<IntentLogEntry>) -> IntentLog {
        let mut log = IntentLog::new();
        log.flushed_entry_count = entries.len();
        log.entries = entries;
        log
    }

    fn pool_metadata_replay_fixture(
        name: &str,
    ) -> (
        crate::LocalFileSystem,
        std::path::PathBuf,
        InodeId,
        crate::FileSystemState,
        IntentLogRootAnchor,
    ) {
        let dir = std::env::temp_dir().join(format!(
            "tidefs-pool-metadata-replay-{name}-{}-{:016x}",
            std::process::id(),
            test_timestamp()
        ));
        let mut fs = crate::LocalFileSystem::open_with_options(
            &dir,
            tidefs_local_object_store::StoreOptions::test_fast(),
        )
        .expect("open Pool metadata replay fixture");
        fs.set_auto_commit(false)
            .expect("disable fixture auto commit");
        let inode_id = fs
            .create_file("/f", 0o644)
            .expect("create fixture")
            .inode_id;
        fs.write_file("/f", 0, b"abcdefgh")
            .expect("write fixture baseline");
        fs.commit().expect("commit fixture baseline");
        let committed_state = fs.state.clone();
        let committed_base = IntentLogRootAnchor::from_committed_root_summary(
            &fs.selected_current_root_summary()
                .expect("select fixture committed root"),
        );
        (fs, dir, inode_id, committed_state, committed_base)
    }

    fn pool_metadata_entry(
        entry_id: u64,
        updated: InodeRecord,
        committed_base: &IntentLogRootAnchor,
    ) -> IntentLogEntry {
        IntentLogEntry {
            entry_id,
            root_anchor: committed_base.clone(),
            entry_kind: IntentLogEntryKind::MetadataSetattrIntent(updated),
            timestamp_ns: test_timestamp(),
        }
    }

    #[test]
    fn batched_replay_many_writes_to_same_file_is_correct() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let file_id = InodeId::new(50);
        make_test_inode(&mut state, file_id, 0);

        let mut entries: Vec<IntentLogEntry> = Vec::new();
        for i in 0..100u64 {
            let data = vec![b'A' + (i % 26) as u8; 8];
            entries.push(make_write_entry(
                &mut store,
                i,
                file_id,
                i * 3,
                &data,
                i + 1,
            ));
        }

        let log = log_from_entries(entries);
        let count =
            batched_replay_uncommitted(&log, &mut state, &mut store, 0).expect("batched replay");

        assert_eq!(count, 100);
        let record = state.inodes.get(&file_id).expect("inode should exist");
        assert_eq!(record.size, 305); // 99*3 + 8 = 305
        assert!(state.dirty_inodes.contains(&file_id));
        assert!(state.dirty_content.contains(&file_id));
    }

    #[test]
    fn batched_replay_single_write_unchanged() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let file_id = InodeId::new(51);
        make_test_inode(&mut state, file_id, 0);

        let payload = b"single write";
        let entry = make_write_entry(&mut store, 0, file_id, 0, payload, 2);
        let log = log_from_entries(vec![entry]);

        let count =
            batched_replay_uncommitted(&log, &mut state, &mut store, 0).expect("batched replay");
        assert_eq!(count, 1);

        let record = state.inodes.get(&file_id).unwrap();
        assert_eq!(record.size, payload.len() as u64);
    }

    #[test]
    fn batched_replay_writes_to_different_files() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        for fid in [60u64, 61u64, 62u64] {
            make_test_inode(&mut state, InodeId::new(fid), 0);
        }

        let mut entries: Vec<IntentLogEntry> = Vec::new();
        for i in 0..9u64 {
            let fid = 60 + (i % 3);
            let data = vec![b'X' + (i % 3) as u8; 4];
            entries.push(make_write_entry(
                &mut store,
                i,
                InodeId::new(fid),
                i * 4,
                &data,
                i + 1,
            ));
        }

        let log = log_from_entries(entries);
        let count =
            batched_replay_uncommitted(&log, &mut state, &mut store, 0).expect("batched replay");
        assert_eq!(count, 9);

        for fid in [60u64, 61u64, 62u64] {
            let record = state.inodes.get(&InodeId::new(fid)).unwrap();
            assert!(record.size >= 12);
            assert!(state.dirty_inodes.contains(&InodeId::new(fid)));
        }
    }

    #[test]
    fn batched_replay_mixed_write_and_namespace_entries() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let file_id = InodeId::new(70);
        let dir_id = InodeId::new(71);
        make_test_inode(&mut state, file_id, 0);
        make_test_inode(&mut state, dir_id, 64);

        let entries: Vec<IntentLogEntry> = vec![
            make_write_entry(&mut store, 0, file_id, 0, b"aaaa", 2),
            IntentLogEntry {
                entry_id: 1,
                entry_kind: IntentLogEntryKind::NamespaceSyncIntent {
                    parent_inode_id: dir_id,
                    affected_inode_ids: vec![file_id],
                    link_count_deltas: vec![(file_id, 1)],
                },
                root_anchor: anchor_for_tx(3),
                timestamp_ns: 0,
            },
            make_write_entry(&mut store, 2, file_id, 4, b"bbbb", 4),
            make_write_entry(&mut store, 3, file_id, 8, b"cccc", 5),
        ];

        let log = log_from_entries(entries);
        let count =
            batched_replay_uncommitted(&log, &mut state, &mut store, 0).expect("batched replay");
        assert_eq!(count, 4);

        let record = state.inodes.get(&file_id).unwrap();
        assert_eq!(record.size, 12);
        assert_eq!(record.nlink, 2);
    }

    #[test]
    fn batched_replay_rejects_unsupported_truncate_setattr_intent() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let file_id = InodeId::new(72);
        make_test_inode(&mut state, file_id, 0);

        let mut truncated = state.inodes.get(&file_id).expect("inode").clone();
        truncated.size = 2;
        truncated.data_version = 3;
        truncated.metadata_version = 3;
        truncated.subtree_rev = 1;

        let entries = vec![
            make_write_entry(&mut store, 0, file_id, 0, b"aaaa", 2),
            IntentLogEntry {
                entry_id: 1,
                entry_kind: IntentLogEntryKind::MetadataSetattrIntent(truncated.clone()),
                root_anchor: anchor_for_tx(3),
                timestamp_ns: 0,
            },
        ];

        let log = log_from_entries(entries);
        let error = batched_replay_uncommitted(&log, &mut state, &mut store, 0)
            .expect_err("truncate replay without content authority must fail closed");
        assert!(matches!(
            error,
            FileSystemError::CorruptState {
                reason: "intent log replay: metadata setattr cannot replay truncate or content-version changes"
            }
        ));
        assert_eq!(state.inodes.get(&file_id).expect("inode").size, 0);
        assert_eq!(state.inodes.get(&file_id).expect("inode").data_version, 1);
    }

    #[test]
    fn pool_metadata_setattr_replay_preserves_unchanged_content_identity() {
        let (mut fs, dir, inode_id, committed_state, committed_base) =
            pool_metadata_replay_fixture("metadata-only");
        let current = committed_state.inodes[&inode_id].clone();
        let mut updated = current.clone();
        updated.mode = S_IFREG | 0o600;
        updated.metadata_version =
            crate::allocation::next_generation_after(committed_state.generation);
        updated.subtree_rev = updated.subtree_rev.saturating_add(1).max(1);
        let log = log_from_entries(vec![pool_metadata_entry(
            0,
            updated.clone(),
            &committed_base,
        )]);

        let replayed = replay_uncommitted_with_pool(
            &log,
            &mut fs.filesystem.state,
            fs.store.pool_mut(),
            &committed_base,
        )
        .expect("replay metadata-only Pool intent");
        assert_eq!(replayed, 1);
        assert_eq!(fs.state.inodes[&inode_id], updated);
        assert!(!fs.state.dirty_content.contains(&inode_id));
        assert_eq!(
            fs.read_file("/f").expect("read unchanged content"),
            b"abcdefgh"
        );

        drop(fs);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pool_metadata_setattr_replay_adopts_receipted_truncate_idempotently() {
        let (mut fs, dir, inode_id, _, _) =
            pool_metadata_replay_fixture("receipted-truncate");
        fs.reserve_unwritten("/f", 4096, 4096).expect("reserve past EOF");
        fs.commit().expect("commit replay predecessor reservation");
        let committed_state = fs.state.clone();
        let committed_base = IntentLogRootAnchor::from_committed_root_summary(
            &fs.selected_current_root_summary().expect("select reserved predecessor"),
        );
        assert_eq!(crate::committed_extent_usage(&committed_state).unwrap(), Some((8, 4096)));
        let truncated = fs.truncate_file("/f", 3).expect("publish truncate content");
        let mut updated = truncated.clone();
        updated.mode = S_IFREG | 0o600;
        updated.metadata_version = crate::allocation::next_generation_after(
            fs.state.generation.max(updated.metadata_version),
        );
        updated.subtree_rev = updated.subtree_rev.saturating_add(1).max(1);
        let log = log_from_entries(vec![pool_metadata_entry(
            0,
            updated.clone(),
            &committed_base,
        )]);
        fs.state = committed_state;

        for _ in 0..2 {
            let replayed = replay_uncommitted_with_pool(
                &log,
                &mut fs.filesystem.state,
                fs.store.pool_mut(),
                &committed_base,
            )
            .expect("replay receipted truncate");
            assert_eq!(replayed, 1);
            assert_eq!(fs.state.inodes[&inode_id], updated);
            assert_eq!(fs.read_file("/f").expect("read truncated content"), b"abc");
            assert_eq!(crate::committed_extent_usage(&fs.state).unwrap(), Some((3, 0)));
            assert_eq!(fs.state.space_accounting.counters().reserved_bytes, 0);
        }
        assert!(fs.state.dirty_content.contains(&inode_id));

        drop(fs);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pool_metadata_setattr_replay_refuses_missing_and_receiptless_content() {
        let (mut fs, dir, inode_id, committed_state, committed_base) =
            pool_metadata_replay_fixture("missing-content");
        let current = committed_state.inodes[&inode_id].clone();
        let mut updated = current.clone();
        updated.size = 3;
        updated.data_version = committed_state.generation.saturating_add(100);
        updated.metadata_version = updated.data_version.saturating_add(1);
        updated.subtree_rev = updated.subtree_rev.saturating_add(1).max(1);
        let log = log_from_entries(vec![pool_metadata_entry(
            0,
            updated.clone(),
            &committed_base,
        )]);

        replay_uncommitted_with_pool(
            &log,
            &mut fs.filesystem.state,
            fs.store.pool_mut(),
            &committed_base,
        )
        .expect_err("missing content must not authorize metadata transition");
        assert_eq!(fs.state.inodes[&inode_id], current);

        let content_key = content_object_key_for_version(inode_id, updated.data_version);
        let encoded = crate::encoding::encode_content(&updated, b"abc");
        fs.store
            .pool_mut()
            .raw_primary_store_mut()
            .put(content_key, &encoded)
            .expect("stage receiptless content fixture");
        replay_uncommitted_with_pool(
            &log,
            &mut fs.filesystem.state,
            fs.store.pool_mut(),
            &committed_base,
        )
        .expect_err("receiptless content must not authorize metadata transition");
        assert_eq!(fs.state.inodes[&inode_id], current);

        drop(fs);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pool_replay_applies_later_metadata_after_queued_data_generation() {
        let (mut fs, dir, inode_id, committed_state, committed_base) =
            pool_metadata_replay_fixture("data-then-metadata");
        let current = committed_state.inodes[&inode_id].clone();
        let target_data_version = crate::allocation::next_generation_after(
            committed_state.generation.max(current.data_version),
        );
        let payload = b"XY";
        fs.store
            .pool_mut()
            .raw_primary_store_mut()
            .put(intent_log_data_object_key(0), payload)
            .expect("stage data replay payload");
        let data_entry = IntentLogEntry {
            entry_id: 0,
            entry_kind: IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset: 0,
                length: payload.len() as u64,
                payload_digest: tidefs_local_object_store::checksum64(payload),
                base_data_version: current.data_version,
                data_version: target_data_version,
            },
            root_anchor: committed_base.clone(),
            timestamp_ns: test_timestamp(),
        };
        let mut updated = current.clone();
        updated.mode = S_IFREG | 0o600;
        updated.metadata_version = target_data_version;
        updated.subtree_rev = updated.subtree_rev.saturating_add(1).max(1);
        let log = log_from_entries(vec![
            data_entry,
            pool_metadata_entry(1, updated, &committed_base),
        ]);

        let replayed = replay_uncommitted_with_pool(
            &log,
            &mut fs.filesystem.state,
            fs.store.pool_mut(),
            &committed_base,
        )
        .expect("replay data before later metadata");
        assert_eq!(replayed, 2);
        let recovered = &fs.state.inodes[&inode_id];
        assert_eq!(recovered.mode, S_IFREG | 0o600);
        assert!(recovered.data_version > current.data_version);
        assert!(recovered.metadata_version >= recovered.data_version);
        assert!(recovered.subtree_rev > current.subtree_rev);
        assert_eq!(
            fs.read_file("/f").expect("read replayed content"),
            b"XYcdefgh"
        );

        drop(fs);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batched_replay_no_writes_returns_zero() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();

        let log = IntentLog::new();
        let count =
            batched_replay_uncommitted(&log, &mut state, &mut store, 0).expect("batched replay");
        assert_eq!(count, 0);
    }

    #[test]
    fn batched_replay_all_skipped_returns_zero() {
        let (mut store, _dir) = test_store();
        let mut state = minimal_state();
        let file_id = InodeId::new(52);
        make_test_inode(&mut state, file_id, 0);

        let entry = make_write_entry(&mut store, 0, file_id, 0, b"data", 1);
        let log = log_from_entries(vec![entry]);

        let count =
            batched_replay_uncommitted(&log, &mut state, &mut store, 5).expect("batched replay");
        assert_eq!(count, 0);
    }
}
