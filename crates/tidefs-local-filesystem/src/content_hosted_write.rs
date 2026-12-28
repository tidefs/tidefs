// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A hosted content edit retains one graph, not an already constructed Pool
//! root. Both the initial plan and the join derive the *unchanged* rows from
//! the verified predecessor. No member handle or key crosses into FUSE.
use super::*;
use tidefs_local_object_store::pool::transactions::FileAssembly;
use tidefs_local_object_store::host_io::{HostIo};
use tidefs_local_object_store::pool::{DetachedMemberSource, HostedMemberPost, HostedMemberRead, PendingHostBody};
use std::os::fd::BorrowedFd;

fn hosted_identity(pool: &Pool, key: ObjectKey) -> Option<RawProtectionIdentity> {
    pool.raw_protection_identity(DeviceIoClass::Data, key).or_else(|| {
        pool.hosted_prior_receipt_identity(DeviceIoClass::Data, key).map(RawProtectionIdentity::Singleton)
    })
}

/// One manifest and up to two partial edges. Never ask a worker to
/// interpret a manifest or infer an absent chunk from a failed transfer.
pub(crate) struct BaseRead {
    source: std::sync::Arc<DetachedMemberSource>,
    owner: FilesystemObjectKeyspace,
    base: InodeRecord,
    requested: [Option<u64>; 2],
    covered: Option<u64>,
    cold_single: bool,
    manifest: Option<RetainedPatchManifest>,
    seeds: [Option<CapturedChunkPredecessor>; 2],
    pending: Option<HostedMemberRead>,
}

pub(crate) enum BaseStep {
    Pending,
    Busy,
    Unsupported,
    Stale,
    Ready,
}

impl BaseRead {
    pub(crate) fn new(source: DetachedMemberSource, owner: FilesystemObjectKeyspace,
        base: InodeRecord, requested: [Option<u64>; 2], covered: Option<u64>, cold_single: bool,
    ) -> Self {
        Self { source: std::sync::Arc::new(source), owner, base, requested, covered, cold_single,
            manifest: None, seeds: [None, None], pending: None }
    }

    pub(crate) fn readiness(&self) -> Option<BorrowedFd<'_>> {
        self.pending.as_ref().and_then(HostedMemberRead::readiness)
    }

    fn advance_record(&mut self, assembly: &FileAssembly, key: ObjectKey, expected: Option<(u64, u64)>) -> Result<BaseStep> {
        if !self.source.hosted_generation_current() { return Ok(BaseStep::Stale); }
        let Some(mut member) = self.source.pin_hosted() else { return Ok(BaseStep::Busy); };
        let post = member.post_predecessor(assembly, key, expected)?;
        match post {
            HostedMemberPost::Posted => {
                self.pending = Some(member);
                Ok(BaseStep::Pending)
            }
            HostedMemberPost::Busy => Ok(BaseStep::Busy),
            HostedMemberPost::Unsupported => Ok(BaseStep::Unsupported),
        }
    }

    pub(crate) fn advance(&mut self, assembly: &FileAssembly, image: &crate::DetachedFileImage) -> Result<BaseStep> {
        let mut completed = if let Some(member) = self.pending.as_mut() {
            let Some(frame) = member.collect()? else { return Ok(BaseStep::Pending); };
            self.pending.take();
            Some(frame)
        } else { None };
        let inode = self.base.inode_id;
        let invalid = || FileSystemError::CorruptState { reason: "inconsistent hosted write predecessor" };
        if self.manifest.is_none() {
            let Some(frame) = completed.take() else {
                let key = self.owner.scope(content_object_key_for_version(inode, self.base.data_version));
                return self.advance_record(assembly, key, None);
            };
            let read = PatchManifestRead { birth: frame.observed_identity().ok_or_else(invalid)?,
                keyspace: self.owner, record: self.base.clone() };
            self.manifest = Some(read.verify_layout(frame.bytes())?);
        }
        let layout = &self.manifest.as_ref().ok_or_else(invalid)?.predecessor.layout;
        let ContentLayout::Chunked(old) = layout else { return Ok(BaseStep::Unsupported); };
        if old.chunk_size != content_chunk_size() { return Ok(BaseStep::Unsupported); }
        for (i, index) in self.requested.into_iter().enumerate() {
            let Some(index) = index else { break; };
            if self.seeds[i].is_some() { continue; }
            if self.covered == Some(index) {
                self.seeds[i] = Some(CapturedChunkPredecessor::Replaced { index });
                continue;
            }
            let Some(row) = find_chunk_in_manifest(old, index).filter(|row| !row.is_hole()) else {
                let len = content_chunk_len(old.chunk_size, old.file_size, index)? as usize;
                self.seeds[i] = Some(CapturedChunkPredecessor::Hole { index, len });
                continue;
            };
            let Some(frame) = completed.take() else {
                let key = self.owner.scope(content_chunk_object_key_for_version(inode, row.data_version, index));
                let expected = (row.placement_receipt_generation, plain_content_frame_len(row));
                return self.advance_record(assembly, key, Some(expected));
            };
            let Some(bytes) = hosted_read::Chunk::patch_seed(old, self.owner, row, &frame,
                image.record.size, &image.workers.budget)? else { return Ok(BaseStep::Unsupported); };
            self.seeds[i] = Some(CapturedChunkPredecessor::Materialized {
                reference: row.clone(), birth: frame.observed_identity().ok_or_else(invalid)?,
                payload: PredecessorChunkPayload::VerifiedSeed(bytes),
            });
        }
        if self.cold_single {
            // No policy union is needed on the unlimited singleton. Still
            // authenticate the entire replaced allocation, even on a full
            // overwrite for which the new encoder needs no predecessor.
            let [row] = old.chunks.as_slice() else { return Ok(BaseStep::Unsupported); };
            if row.chunk_index != 0 || row.is_hole() || u64::from(row.len) != self.base.size
                || row.placement_receipt_generation == 0 { return Ok(BaseStep::Unsupported); }
            let key = self.owner.content_chunk(inode, row.data_version, 0);
            let birth = match &self.seeds[0] {
                Some(CapturedChunkPredecessor::Materialized {
                    reference, birth: RawProtectionIdentity::Singleton(birth), ..
                }) if reference == row => *birth,
                None => {
                    let Some(frame) = completed.take() else {
                        let expected = (row.placement_receipt_generation, plain_content_frame_len(row));
                        return self.advance_record(assembly, key, Some(expected));
                    };
                    if frame.bytes().len() as u64 != plain_content_frame_len(row) {
                        return Ok(BaseStep::Unsupported);
                    }
                    decode_plain_member_chunk(inode, row, frame.bytes(), frame.checksum()).ok_or_else(invalid)?;
                    let Some(RawProtectionIdentity::Singleton(birth)) = frame.observed_identity()
                        else { return Ok(BaseStep::Unsupported); };
                    birth
                }
                _ => return Ok(BaseStep::Unsupported),
            };
            let entries = crate::allocation::content_allocation_entries_for_layout(inode, layout)?
                .into_iter().map(|(key, len)| (self.owner.scope(key), len)).collect();
            self.manifest.as_mut().ok_or_else(invalid)?.cold_allocation = Some(VerifiedColdAllocation {
                births: vec![(key, birth)], entries: Some(entries),
            });
        }
        if completed.is_some() { return Err(invalid()); }
        Ok(BaseStep::Ready)
    }

    pub(crate) fn encode(self, image: &mut crate::DetachedFileImage)
        -> Result<Option<PreparedFileChunks>>
    {
        let [left, right] = self.seeds;
        image.encode_with_seeds(left, right, self.manifest)
    }
}

impl RetainedPatchManifest {
    pub(crate) fn take_hosted_allocation(&mut self, pool: &Pool, keyspace: FilesystemObjectKeyspace, base: &InodeRecord)
        -> Option<BTreeMap<ObjectKey, u64>>
    {
        self.hosted_base(pool, keyspace, base)?;
        let proof = self.cold_allocation.as_mut()?;
        let [(key, birth)] = proof.births.as_slice() else { return None; };
        if hosted_identity(pool, *key) != Some(RawProtectionIdentity::Singleton(*birth)) { return None; }
        proof.entries.take()
    }

    pub(crate) fn hosted_base(&mut self, pool: &Pool, keyspace: FilesystemObjectKeyspace, base: &InodeRecord)
        -> Option<&mut MountedPatchPredecessor>
    {
        let predecessor = &mut self.predecessor;
        let key = keyspace.scope(content_object_key_for_version(base.inode_id, base.data_version));
        (predecessor.keyspace == keyspace && predecessor.inode_id == base.inode_id
            && predecessor.data_version == base.data_version && predecessor.file_size == base.size
            && hosted_identity(pool, key).as_ref() == Some(&self.birth)).then_some(predecessor)
    }
}

enum Row<'a> {
    Inherited(&'a ContentChunkRef),
    Written(&'a PreparedChunk),
}

impl PreparedFileChunks {
    // Both streams are strict by index. The touched set still includes
    // zeros here: an omitted sparse update consumes an explicit old hole,
    // rather than allowing it to reappear as an inherited reference.
    fn projected_rows<'a>(&'a self, old: &'a ContentManifestObject) -> impl Iterator<Item = Row<'a>> {
        let mut base = old.chunks.iter().peekable();
        let mut patch = self.batch.iter().peekable();
        let mut zeros = self.zero_chunks.iter().copied().peekable();
        std::iter::from_fn(move || loop {
            let Some(next) = patch.peek() else { return base.next().map(Row::Inherited); };
            let index = next.index;
            if base.peek().is_some_and(|prior| prior.chunk_index < index) {
                return base.next().map(Row::Inherited);
            }
            let prior = base.next_if(|prior| prior.chunk_index == index);
            let row = patch.next()?;
            if zeros.next_if_eq(&index).is_none() || prior.is_some_and(|prior| !prior.is_hole()) {
                return Some(Row::Written(row));
            }
        })
    }

    fn placed_manifest(&self, old: &ContentManifestObject, record: &InodeRecord, leaves: &[PrepublicationLeaf])
        -> ContentManifestObject
    {
        let mut chunks = Vec::with_capacity(old.chunks.len() + leaves.len());
        let mut leaves = leaves.iter();
        for row in self.projected_rows(old) {
            chunks.push(match row {
                Row::Inherited(reference) => reference.clone(),
                Row::Written(chunk) => chunk.placed(record, leaves.next().expect("missing leaf placement")),
            });
        }
        assert!(leaves.next().is_none(), "unused chunk placement");
        ContentManifestObject { inode_id: record.inode_id, data_version: record.data_version,
            file_size: record.size, chunk_size: content_chunk_size(), chunks }
    }

    fn matches_placement(&self, old: &ContentManifestObject, manifest: &ContentManifestObject) -> bool {
        let mut observed = manifest.chunks.iter();
        for expected in self.projected_rows(old) {
            let Some(row) = observed.next() else { return false; };
            match expected {
                Row::Inherited(prior) if prior == row => (),
                Row::Written(chunk) if row.chunk_index == chunk.index && row.len == chunk.len
                    && row.data_version == manifest.data_version && row.placement_receipt_generation != 0
                    && !row.is_hole() => (),
                _ => return false,
            }
        }
        observed.next().is_none()
    }
}

pub(crate) struct PostedPatch {
    pub(crate) body: PendingHostBody,
    manifest: ContentManifestObject,
    prepared: PreparedFileChunks,
}

pub(super) struct InstalledPatch {
    manifest: ContentManifestObject,
    receipt: PlacementReceipt,
}

impl PostedPatch {
    pub(crate) fn post(pool: &mut Pool, host: &HostIo, record: &InodeRecord,
        predecessor: &MountedPatchPredecessor, patches: &[ContentOverlayPatch<'_>],
        prepared: &mut Option<PreparedFileChunks>, prefix_credit: u64,
    ) -> Result<Option<Self>> {
        let chunks = prepared.as_ref().expect("prepared close");
        let ContentLayout::Chunked(old) = predecessor.layout() else { return Ok(None); };
        if chunks.batch.len() > Pool::HOST_FILE_LEAVES { return Ok(None); }
        if !patch_predecessor_matches(predecessor, old, record, patches, chunks,
            |key| hosted_identity(pool, key)) { return Ok(None); }
        let scope = |key| predecessor.keyspace.scope(key);
        let parent = scope(content_object_key_for_version(record.inode_id, record.data_version));
        let materialized = || chunks.batch.iter().filter(|row| {
            PreparedFileChunks::materialized_chunk(old, &chunks.zero_chunks, row.index)
        });
        let mut leaves = [(parent, &[][..]); Pool::HOST_FILE_LEAVES];
        let mut count = 0;
        for chunk in materialized() {
            leaves[count] = (scope(chunk.key), &chunk.encoded);
            count += 1;
        }
        let mut selected = None;
        let body = pool.post_host_file_batch(host, &leaves[..count], parent, prefix_credit, |rows| {
            let manifest = chunks.placed_manifest(old, record, rows);
            let bytes = encode_content_manifest_sparse(&manifest);
            selected = Some(manifest);
            bytes
        })?;
        let Some(body) = body else { return Ok(None); };
        let manifest = selected.expect("posted body includes a dependent parent");
        Ok(Some(Self { body, manifest, prepared: prepared.take().expect("posted close") }))
    }

    /// Only the new leaves belong to this upload. The manifest may point
    /// at any number of inherited chunks; never nominate those here.
    pub(crate) fn new_keys(&self, scope: FilesystemObjectKeyspace, parent: ObjectKey)
        -> [Option<ObjectKey>; Pool::HOST_FILE_LEAVES + 1]
    {
        let mut keys = [None; Pool::HOST_FILE_LEAVES + 1];
        keys[0] = Some(parent);
        for (slot, chunk) in keys[1..].iter_mut().zip(&self.prepared.batch) {
            if find_chunk_in_manifest(&self.manifest, chunk.index)
                .is_some_and(|row| !row.is_hole() && row.data_version == self.manifest.data_version)
            {
                *slot = Some(scope.scope(chunk.key));
            }
        }
        keys
    }

    pub(crate) fn keep_base(&mut self, manifest: Option<RetainedPatchManifest>) {
        self.prepared.retained_manifest = manifest;
    }

    pub(crate) fn joined(mut self, receipt: PlacementReceipt) -> PreparedFileChunks {
        self.prepared.installed = Some(InstalledPatch { manifest: self.manifest, receipt });
        self.prepared
    }
}

impl InstalledPatch {
    pub(super) fn accept(self, request: WriteChunkedContentPatchBatch<'_, FilesystemContentWriteStore<PoolStoreMut<'_>>>,
        old: &ContentManifestObject, mut prepared: PreparedFileChunks,
    ) -> Result<ContentWriteOutcome> {
        let Self { manifest, receipt } = self;
        let record = request.new_record;
        let key = content_object_key_for_version(record.inode_id, record.data_version);
        // collect_host_body already verified the physical graph, including
        // the parent's checksum. This turn must still match its namespace,
        // logical dependencies and *all* currently inherited manifest rows.
        if receipt.object_key != request.store.physical_key(key) || receipt.generation == 0
            || manifest.inode_id != record.inode_id || manifest.data_version != record.data_version
            || manifest.file_size != record.size || manifest.chunk_size != content_chunk_size()
            || !prepared.matches_placement(old, &manifest)
        {
            return Err(FileSystemError::CorruptState { reason: "hosted content dependency changed before join" });
        }
        prepared.omit_zeros_over_holes(old);
        request.dedup_index.record_chunks_written(prepared.batch.len() as u64);
        Ok(checked_sparse_outcome(request.store, record, &prepared.batch, manifest, receipt))
    }
}

impl SmallFileBindings {
    pub(crate) fn post(pool: &mut Pool, host: &HostIo, scope: FilesystemObjectKeyspace,
        files: &[PreparedSmallFile], credits: &[u64],
    ) -> Result<Option<(PendingHostBody, Self)>> {
        let plan = SmallFilePlan::new(scope, files);
        let mut manifests = Vec::with_capacity(files.len());
        let Some(body) = pool.post_host_file_group(host, &plan.leaves, &plan.parents, credits,
            |index, rows| plan.encode_parent(&mut manifests, index, rows))?
        else { return Ok(None); };
        Ok(Some((body, Self { parents: plan.parents, manifests })))
    }

    pub(crate) fn resolve_graph(self, scope: FilesystemObjectKeyspace, files: &[PreparedSmallFile],
        mut graph: Vec<PlacementReceipt>,
    ) -> Result<Vec<ContentWriteOutcome>> {
        let expected = files.iter().filter_map(|file| file.chunk.as_ref().map(|chunk| scope.scope(chunk.key)))
            .chain(self.parents.iter().map(|parent| parent.key));
        if !expected.eq(graph.iter().map(|receipt| receipt.object_key))
            || graph.iter().any(|receipt| receipt.generation == 0)
        {
            return Err(FileSystemError::CorruptState { reason: "grouped file graph changed during installation" });
        }
        graph.drain(..graph.len() - self.parents.len());
        self.resolve(files, graph)
    }
}


#[cfg(test)]
#[test]
fn sparse_join_checks_every_reference_without_reinserting_an_omitted_hole() {
    let inode = InodeId::new(77);
    let grain = content_chunk_size();
    let material = |chunk_index, data_version| ContentChunkRef {
        chunk_index, data_version, len: grain, checksum: IntegrityDigest64(333), placement_receipt_generation: 91,
    };
    let old = ContentManifestObject { inode_id: inode, data_version: 6, file_size: 7 * u64::from(grain),
        chunk_size: grain, chunks: vec![material(0, 3), ContentChunkRef::hole(1, grain), material(3, 5), material(6, 6)] };
    let patch = PreparedFileChunks {
        batch: [1, 2, 3, 4].into_iter().map(|index| PreparedChunk {
            key: content_chunk_object_key_for_version(inode, 7, index), index, len: grain, encoded: Vec::new(),
        }).collect(),
        zero_chunks: vec![1, 3, 4],
        predecessors: None, installed: None, retained_manifest: None,
    };
    // Drop zeros over an explicit and an implicit hole, but retain a
    // real replacement over a previously materialized chunk.
    let mut result = ContentManifestObject { data_version: 7,
        chunks: vec![material(0, 3), material(2, 7), material(3, 7), material(6, 6)], ..old.clone() };
    assert!(patch.matches_placement(&old, &result));
    result.chunks[3].placement_receipt_generation += 1;
    assert!(!patch.matches_placement(&old, &result));
    result.chunks[3].placement_receipt_generation -= 1;
    result.chunks.insert(1, ContentChunkRef::hole(1, grain));
    assert!(!patch.matches_placement(&old, &result));
    result.chunks.remove(1);
    result.chunks[2].placement_receipt_generation = 0;
    assert!(!patch.matches_placement(&old, &result));
}
