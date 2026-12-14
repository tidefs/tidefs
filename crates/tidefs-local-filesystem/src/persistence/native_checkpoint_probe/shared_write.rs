// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::{
    content::PreparedFileChunks, content_chunk_size, encoding, CommitGroupPhase,
    ContentCompressionAlgorithm, ContentCompressionPolicy, TxnGroupId,
};
use std::borrow::Cow;
use tidefs_local_object_store::pool::foreground_write_service_probe::{Codec, WRITE_BYTES};

pub struct WriteContract {
    base: InodeRecord,
    policy: ContentCompressionPolicy,
}

/// Authority for a single already materialized predecessor in the private
/// mounted probe. It cannot grant an independent publication.
pub struct StagedWrite {
    root: [u8; 32],
    group: TxnGroupId,
    live: InodeRecord,
}

pub struct VerifiedPreparation {
    contract: WriteContract,
    payload: Vec<u8>,
    algorithm: ContentCompressionAlgorithm,
}

pub fn encode_body(codec: Codec, bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let invalid = || std::io::Error::other("invalid shared write codec parameters");
    let policy = ContentCompressionPolicy {
        algorithm: ContentCompressionAlgorithm::from_u16(codec.algorithm).ok_or_else(invalid)?,
        level: codec.level,
        min_savings_bytes: usize::try_from(codec.min_savings).map_err(|_| invalid())?,
    };
    let encoded = encoding::prepare_chunk_payload(bytes, &policy).map_err(std::io::Error::other)?;
    let mut result = Vec::with_capacity(2 + encoded.stored.len());
    result.extend_from_slice(&encoded.algorithm.as_u16().to_le_bytes());
    result.extend_from_slice(&encoded.stored);
    Ok(result)
}

impl WriteContract {
    pub fn codec(&self) -> Codec {
        Codec {
            algorithm: self.policy.algorithm.as_u16(),
            level: self.policy.level,
            min_savings: self.policy.min_savings_bytes as u64,
        }
    }

    pub fn verify(self, original: &[u8], mut result: Vec<u8>) -> Result<VerifiedPreparation> {
        if original.len() != WRITE_BYTES
            || original.iter().all(|&b| b == 0)
            || result.len() < 3
            || result.len() > WRITE_BYTES + 2
        {
            return Err(refused("invalid shared write extent"));
        }
        let algorithm = ContentCompressionAlgorithm::from_u16(u16::from_le_bytes(
            result[..2].try_into().unwrap(),
        ))
        .ok_or_else(|| refused("unknown shared write codec"))?;
        let payload = result.split_off(2);
        let matches = if algorithm == ContentCompressionAlgorithm::None {
            payload == original
        } else if algorithm == self.policy.algorithm
            && payload
                .len()
                .checked_add(self.policy.min_savings_bytes)
                .is_some_and(|size| size < original.len())
        {
            let frame = encoding::PreparedChunkPayload {
                algorithm,
                stored: Cow::Borrowed(&payload),
            }
            .bind(self.base.inode_id, 0, 0);
            encoding::decode_content_chunk_exact(&frame, WRITE_BYTES as u32)?.bytes == original
        } else {
            false
        };
        if !matches {
            return Err(refused(
                "shared write output does not reproduce original bytes",
            ));
        }
        Ok(VerifiedPreparation {
            contract: self,
            payload,
            algorithm,
        })
    }
}

impl PoolDatasetOwner {
    pub fn first_stored_body(&self, inode: InodeId) -> Result<Vec<u8>> {
        let record = self.committed_inode_record(inode)?;
        let crate::ContentLayout::Chunked(layout) =
            self.read_committed_content_layout(inode, &record)?
        else {
            return Err(refused("test expected a selected chunked file"));
        };
        let first = crate::content::find_chunk_in_manifest(&layout, 0)
            .ok_or_else(|| refused("test expected a selected first chunk"))?;
        let (bytes, _) = self
            .mounted_content_reader()
            .read_stored_chunk_with_checksum(inode, first)?;
        Ok(encoding::decode_content_chunk_frame(&bytes)?
            .payload
            .to_vec())
    }
}

impl PoolDatasetOwner {
    /// Identity of the filesystem root selected by the native member.
    pub fn shared_write_selected_root(&self) -> Result<[u8; 32]> {
        let dataset = crate::DatasetId::from_bytes(self.mounted_dataset_id());
        let bytes = self
            .store
            .load_dataset_root(dataset, DatasetRootKind::Filesystem)?;
        Ok(*blake3::hash(&bytes).as_bytes())
    }
}

impl SharedPoolDatasetOwner {
    pub fn capture_shared_write(&self, inode: InodeId) -> Result<WriteContract> {
        let owner = self.borrow();
        owner.ensure_mutation_allowed("capture shared write")?;
        if let Some(reason) = owner.mounted_mutation_quiescence_failure() {
            return Err(refused(reason));
        }
        Self::capture_shared_write_inode(&owner, inode)
    }

    fn capture_shared_write_inode(
        owner: &PoolDatasetOwner,
        inode: InodeId,
    ) -> Result<WriteContract> {
        if owner.filesystem.auto_commit
            || owner.filesystem.write_buffer_config.flush_threshold_bytes <= WRITE_BYTES
        {
            return Err(refused("shared write requires a deferred buffered owner"));
        }
        let base = owner.committed_inode_record(inode)?;
        if content_chunk_size() as usize != WRITE_BYTES
            || base.kind() != NodeKind::File
            || base.nlink == 0
            || base.size != 2 * WRITE_BYTES as u64
            || owner.inode(inode)? != base
            || owner.has_buffered_file_state(inode)
            || owner.inode_has_pending_sync_work(inode)
            || !owner.allows_detached_file_encoding()
        {
            return Err(refused(
                "shared write needs a clean file with two complete chunks",
            ));
        }
        if owner
            .read_committed_content_layout(inode, &base)?
            .write_chunk_size() as usize
            != WRITE_BYTES
        {
            return Err(refused("shared write changes the existing chunk geometry"));
        }
        Ok(WriteContract {
            base,
            policy: owner.filesystem.content_compression_policy.clone(),
        })
    }

    /// Recheck the clean boundary before entering normal VFS write admission.
    pub fn recheck_shared_write(&self, verified: &VerifiedPreparation) -> Result<()> {
        let current = self.capture_shared_write(verified.contract.base.inode_id)?;
        if current.base != verified.contract.base || current.policy != verified.contract.policy {
            return Err(refused("shared write contract changed during preparation"));
        }
        Ok(())
    }

    pub fn staged_shared_write(&self, inode: InodeId) -> Result<StagedWrite> {
        let owner = self.borrow();
        Ok(StagedWrite {
            root: owner.shared_write_selected_root()?,
            group: owner.filesystem.commit_group.current_commit_group(),
            live: owner.inode(inode)?,
        })
    }

    /// Admit a distinct inode after exactly one materialized predecessor.
    /// The private adapter excludes other mutators and maintenance. Keep
    /// the inode/codec recheck; do not broaden the singleton clean guard.
    pub fn recheck_shared_write_successor(
        &self,
        head: &StagedWrite,
        verified: &VerifiedPreparation,
    ) -> Result<()> {
        let owner = self.borrow();
        owner.ensure_mutation_allowed("recheck grouped write")?;
        let fs = &owner.filesystem;
        let prior = head.live.inode_id;
        let next = verified.contract.base.inode_id;
        if next == prior || owner.inode(prior)? != head.live {
            return Err(refused("grouped predecessor inode changed"));
        }
        if owner.shared_write_selected_root()? != head.root
            || fs.commit_group.current_commit_group() != head.group
            || fs.commit_group.phase != CommitGroupPhase::Open
            || fs.commit_group.inflight_writes != 0
        {
            return Err(refused("grouped predecessor root or group changed"));
        }
        if !fs
            .state
            .dirty_content
            .iter()
            .chain(fs.state.dirty_inodes.iter())
            .chain(fs.dirty_set.dirty_inodes.iter())
            .all(|id| *id == prior)
            || !fs.state.dirty_dirs.is_empty()
            || !fs.dirty_set.dirty_dirs.is_empty()
        {
            return Err(refused("grouped predecessor has foreign dirty inodes"));
        }
        let rollback_is_head_only = fs.mutation_delta.as_ref().is_some_and(|delta| {
            delta.old_inodes.len() == 1
                && delta
                    .old_inodes
                    .get(&prior)
                    .is_some_and(|old| old.data_version != head.live.data_version)
                && delta.old_directories.is_empty()
                && delta.old_buffered_write_base_records.is_empty()
        });
        if !owner.inode_has_pending_sync_work(prior)
            || !fs.intent_log.is_empty()
            || fs.in_transaction
            || !rollback_is_head_only
            || !fs.write_buffers.is_empty()
            || !fs.buffered_write_base_records.is_empty()
            || !fs.pending_snapshot_root_rewrites.is_empty()
        {
            return Err(refused(
                "grouped predecessor has foreign rollback or writeback state",
            ));
        }
        let current = Self::capture_shared_write_inode(&owner, next)?;
        if current.base != verified.contract.base || current.policy != verified.contract.policy {
            return Err(refused(
                "grouped successor contract changed during preparation",
            ));
        }
        Ok(())
    }

    /// If VFS admission reports an error after changing mounted state, do not
    /// mistake that error for a clean refusal. No other mutator is admitted
    /// in this probe between rechecking the clean boundary and returning.
    pub fn fence_shared_write_dispatch_error(&self) -> bool {
        let mut owner = self.lock_selected();
        let fenced = owner.mutation_requires_reopen()
            || owner.mounted_mutation_quiescence_failure().is_some();
        if fenced {
            owner.arm_mutation_reopen_fence();
            self.open_file_reads.lock().unwrap().fill(None);
        }
        fenced
    }

    /// Use the verified codec body only for the exact accepted dirty extent.
    /// No worker can choose a version, key, storage address, or root.
    pub fn materialize_shared_write(
        &self,
        verified: VerifiedPreparation,
        original: &[u8],
        cut: MaterializationCut,
    ) -> Result<()> {
        let inode = verified.contract.base.inode_id;
        self.scoped_file_change_locked(self.lock_selected(), Some(inode), false, false, |owner| {
            let result = install(owner, verified, original, cut);
            if result.is_err() {
                // The original write now owns VFS dirty ranges, quota and a
                // Pool claim. Do not retry it through FLUSH, sync or Drop.
                owner.arm_mutation_reopen_fence();
            }
            result
        })
    }

    pub fn enable_shared_write_zstd(&mut self) -> Result<()> {
        #[cfg(not(feature = "data-policy"))]
        return Err(refused("zstd test policy requires data-policy"));
        #[cfg(feature = "data-policy")]
        {
            let mut owner = self.borrow_mut();
            owner.ensure_mutation_allowed("set shared write test policy")?;
            owner.filesystem.content_compression_policy = ContentCompressionPolicy::zstd_default();
            Ok(())
        }
    }
}

#[derive(Clone, Copy)]
pub enum MaterializationCut {
    None,
    Before,
    After,
}

fn install(
    owner: &mut PoolDatasetOwner,
    verified: VerifiedPreparation,
    original: &[u8],
    cut: MaterializationCut,
) -> Result<()> {
    let inode = verified.contract.base.inode_id;
    owner.ensure_mutation_allowed("materialize shared write")?;
    if owner.filesystem.content_compression_policy != verified.contract.policy
        || owner.filesystem.buffered_write_base_records.get(&inode) != Some(&verified.contract.base)
    {
        return Err(refused("shared write predecessor or codec policy changed"));
    }
    let live = owner.inode(inode)?;
    if live.size != verified.contract.base.size
        || live.data_version == verified.contract.base.data_version
    {
        return Err(refused(
            "shared write does not bind to accepted inode version",
        ));
    }
    let buffer = owner
        .filesystem
        .write_buffers
        .get(&inode)
        .ok_or_else(|| refused("shared write is not buffered"))?;
    if !buffer.segments().eq(std::iter::once((0, original))) {
        return Err(refused("shared write no longer matches buffered bytes"));
    }
    if matches!(cut, MaterializationCut::Before) {
        eprintln!("shared write fault: accepted buffered bytes before materialization");
        return Err(refused("injected before write materialization"));
    }
    let encoded = encoding::PreparedChunkPayload {
        algorithm: verified.algorithm,
        stored: Cow::Owned(verified.payload),
    }
    .bind(inode, live.data_version, 0);
    let prepared = PreparedFileChunks::full_first_chunk(&live, encoded, WRITE_BYTES as u32);
    // Do not call flush_write_buffer_with_prepared: its commit policy can
    // select a root. This request stages bytes; a later barrier selects.
    if !owner.materialize_write_buffer(inode, Some(prepared))? {
        return Err(refused("shared write was not materialized"));
    }
    if matches!(cut, MaterializationCut::After) {
        eprintln!("shared write fault: materialized bytes before selection");
        return Err(refused("injected after write materialization"));
    }
    Ok(())
}
