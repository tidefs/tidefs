// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::{
    allocation::planned_chunk_allocation_entries_for_patch_batch_layout,
    content::{
        ContentOverlayPatch, FilesystemContentWriteStore, PreparedFileChunks,
        PreparedSingleLeafFile,
    },
    content_chunk_size, encoding, CommitGroupPhase, ContentCompressionAlgorithm,
    ContentCompressionPolicy, ContentLayout, TxnGroupId,
};
use std::borrow::Cow;
use tidefs_local_object_store::pool::foreground_write_service_probe::{
    profile::{measure, with_seal_cut, SealCut, Stage},
    Codec, WRITE_BYTES,
};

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

    /// Do not let ordinary VFS admission close a group between these two
    /// exact WRITE requests. The private dispatcher serializes other mutators.
    pub fn with_shared_overwrite_admission<T>(&self, admit: impl FnOnce() -> T) -> T {
        struct Reset<'a>(&'a SharedPoolDatasetOwner);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.lock_selected().shared_overwrite_admission = false;
            }
        }
        let mut owner = self.lock_selected();
        assert!(!owner.shared_overwrite_admission);
        owner.shared_overwrite_admission = true;
        drop(owner);
        let _reset = Reset(self);
        admit()
    }

    pub fn seal_shared_overwrite_pair(
        &self,
        writes: [(VerifiedPreparation, &[u8]); 2],
        cut: MaterializationCut,
    ) -> Result<()> {
        self.scoped_file_change_locked(self.lock_selected(), None, false, false, |owner| {
            let result = install_pair(owner, writes, cut);
            if result.is_err() {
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
    MemberBarrier,
    MemberReadback,
    FirstInstalled,
}

fn install(
    owner: &mut PoolDatasetOwner,
    verified: VerifiedPreparation,
    original: &[u8],
    cut: MaterializationCut,
) -> Result<()> {
    let live = accepted_overwrite(owner, &verified, original)?;
    let inode = live.inode_id;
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

fn accepted_overwrite(
    owner: &PoolDatasetOwner,
    verified: &VerifiedPreparation,
    original: &[u8],
) -> Result<InodeRecord> {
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
    Ok(live)
}

fn install_pair(
    owner: &mut PoolDatasetOwner,
    writes: [(VerifiedPreparation, &[u8]); 2],
    cut: MaterializationCut,
) -> Result<()> {
    let ids = writes
        .each_ref()
        .map(|(verified, _)| verified.contract.base.inode_id);
    let fs = &owner.filesystem;
    if ids[0] == ids[1]
        || !owner.allows_detached_file_encoding()
        || cfg!(feature = "policy-observation")
        || fs.auto_commit
        || fs.in_transaction
        || fs.allocator_policy.content_capacity_bytes != u64::MAX
    {
        return Err(refused(
            "overwrite pair requires offline-policy limits and distinct buffered files",
        ));
    }
    if fs.commit_group.phase != CommitGroupPhase::Open
        || fs.commit_group.inflight_writes != 0
        || !fs.intent_log.is_empty()
        || !fs.pending_snapshot_root_rewrites.is_empty()
    {
        return Err(refused(
            "overwrite pair requires an open group without replay or snapshot rewrites",
        ));
    }
    if fs.write_buffers.len() != 2
        || fs.buffered_write_base_records.len() != 2
        || fs.pending_permits.len() != 2
        || fs.buffered_space.len() != 2
    {
        eprintln!(
            "overwrite pair counts: buffers={} base={} permits={} claims={}",
            fs.write_buffers.len(),
            fs.buffered_write_base_records.len(),
            fs.pending_permits.len(),
            fs.buffered_space.len()
        );
        return Err(refused(
            "overwrite pair must own exactly two buffered writes",
        ));
    }
    if !fs
        .state
        .dirty_inodes
        .iter()
        .chain(&fs.state.dirty_content)
        .chain(&fs.state.dirty_extent_maps)
        .chain(&fs.dirty_set.dirty_inodes)
        .all(|id| ids.contains(id))
        || !fs.state.dirty_dirs.is_empty()
        || !fs.dirty_set.dirty_dirs.is_empty()
    {
        return Err(refused(
            "overwrite pair has unrelated dirty inodes or directories",
        ));
    }
    if !owner.store.can_protect_ordinary_root() {
        return Err(refused(
            "overwrite pair lacks singleton raw checkpoint authority",
        ));
    }
    let mut files = Vec::with_capacity(2);
    let mut predecessors = Vec::with_capacity(2);
    let grain = content_chunk_size();
    for (verified, bytes) in writes {
        let live = accepted_overwrite(owner, &verified, bytes)?;
        let inode = live.inode_id;
        let base = &verified.contract.base;
        let predecessor = measure(Stage::BaseLayout, || {
            owner
                .mounted_content_reader()
                .read_patch_predecessor(inode, base)
        })?;
        let layout = predecessor.layout();
        let ContentLayout::Chunked(manifest) = layout else {
            return Err(refused("overwrite pair requires chunked predecessor"));
        };
        let [first, inherited] = manifest.chunks.as_slice() else {
            return Err(refused("overwrite pair requires two materialized rows"));
        };
        if manifest.chunk_size != grain
            || owner
                .filesystem
                .buffered_space
                .get(&inode)
                .is_none_or(|claim| claim.grain != grain)
            || first.chunk_index != 0
            || inherited.chunk_index != 1
            || first.len != grain
            || inherited.len != grain
            || first.is_hole()
            || inherited.is_hole()
        {
            return Err(refused(
                "overwrite pair requires unchanged complete chunk geometry",
            ));
        }
        measure(Stage::Allocation, || {
            let patches = [ContentOverlayPatch { offset: 0, bytes }];
            let allocation = planned_chunk_allocation_entries_for_patch_batch_layout(
                layout, &live, &patches, true,
            )?;
            owner.ensure_content_capacity_with_planned_inode(Some(inode), allocation)
        })?;
        let encoded = encoding::PreparedChunkPayload {
            algorithm: verified.algorithm,
            stored: Cow::Owned(verified.payload),
        }
        .bind(inode, live.data_version, 0);
        files.push(PreparedSingleLeafFile::overwrite_first(
            live,
            encoded,
            inherited.clone(),
            grain,
        ));
        predecessors.push(predecessor);
    }
    if matches!(cut, MaterializationCut::Before) {
        return Err(refused("injected before overwrite pair seal"));
    }
    let dataset = owner.object_keyspace().dataset_id();
    let mut store =
        FilesystemContentWriteStore::new(owner.store.pool_mut().pool_store_mut(), dataset);
    let seal_cut = match cut {
        MaterializationCut::MemberBarrier => Some(SealCut::Barrier),
        MaterializationCut::MemberReadback => Some(SealCut::Readback),
        _ => None,
    };
    let mut outcomes = with_seal_cut(seal_cut, || store.seal_single_leaf_files(&files))?;
    if matches!(cut, MaterializationCut::After) {
        eprintln!("overwrite pair fault: verified seal before installing either inode");
        return Err(refused("injected after overwrite pair seal"));
    }
    let side = measure(Stage::SideState, || {
        files
            .iter()
            .zip(&predecessors)
            .zip(&outcomes)
            .map(|((file, old), outcome)| {
                owner.rewrite_side_state_after_content_write(
                    file.record.inode_id,
                    old.layout(),
                    old.is_implicit_empty(),
                    &file.record,
                    outcome,
                )
            })
            .collect::<Result<Vec<_>>>()
    })?;
    owner.snapshot_write_buffers_for_rollback();
    owner.filesystem.mutation_recorded_commit_group_write = true;
    for (index, ((file, (trim, entries)), outcome)) in
        files.into_iter().zip(side).zip(&mut outcomes).enumerate()
    {
        let record = file.record;
        let inode = record.inode_id;
        let buffer = measure(Stage::Install, || {
            owner
                .filesystem
                .publication_chunk_evidence
                .record_checked_batch(outcome);
            owner
                .filesystem
                .dedup_index
                .borrow_mut()
                .record_chunk_written();
            owner.filesystem.inode_cache.borrow_mut().invalidate(inode);
            owner.filesystem.buffered_write_base_records.remove(&inode);
            if let Some(entries) = entries {
                owner
                    .filesystem
                    .authenticated_content_allocation_cache
                    .record_live_entries(&record, entries);
            }
            owner.account_rewrite_replaced_data(u64::from(grain));
            owner.apply_rewrite_trim_plan(trim);
            owner
                .filesystem
                .write_buffers
                .remove(&inode)
                .expect("sealed write buffer remains owned")
        });
        measure(Stage::FinalizeBuffer, || {
            owner.finalize_write_buffer(inode, &buffer)
        });
        if index == 0 && matches!(cut, MaterializationCut::FirstInstalled) {
            eprintln!("overwrite pair fault: first inode installed before selection");
            return Err(refused("injected after first overwrite installation"));
        }
    }
    Ok(())
}
