// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only coverage of the bounded direct-reuse ingest carrier.
use super::{signed_graph, *};
use tidefs_local_object_store::pool::IngestDependencyIdentity;
use tidefs_pool_runtime::{DatasetRootRef, IngestFrozenClosure, IngestGraphRead, IngestStreamExtent, IngestStreamTarget};

/// A point-in-time proof that a closed assignment matches both signed graphs.
/// This value is not a write or selection grant. Recheck under the selecting
/// owner's custody before using it to publish anything.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedIngestCoverage {
    closure: IngestFrozenClosure,
    predecessor: DatasetRootRef,
    successor: DatasetRootRef,
    target: IngestStreamTarget,
    digest: [u8; 32],
}

impl VerifiedIngestCoverage {
    pub fn closure(&self) -> IngestFrozenClosure { self.closure }

    pub fn roots(&self) -> (DatasetRootRef, DatasetRootRef) {
        (self.predecessor, self.successor)
    }

    pub fn target(&self) -> IngestStreamTarget { self.target }

    pub fn digest(&self) -> [u8; 32] { self.digest }
}

fn refuse(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

pub(crate) fn inspect(pool: Pool, key: RootAuthenticationKey) -> Result<Option<VerifiedIngestCoverage>> {
    PoolRuntime::inspect_ingest_graph(pool, |mut reads| {
        let (base, successor) = reads.roots();
        let keyspace = FilesystemObjectKeyspace::new(base.dataset_id);
        reads.require_quiescent_filesystem(&[
            keyspace.intent_log_head(),
            keyspace.orphan_index(),
            keyspace.feature_flags_roots(),
            keyspace.scope(crate::quota::quota_table_object_key()),
            keyspace.scope(crate::filesystem_reclaim_queue_object_key()),
        ])?;
        let target = reads.frozen_stream().0;
        let id = InodeId::new(target.inode);
        let read = |reads: &mut IngestGraphRead<'_>, object, _| Ok(reads.read(object)?);
        let (before, before_sb) = signed_graph::read_graph(base, key, &mut reads,
            |_, _, _| Ok(()), read, |_| Ok(()))?;
        let mut observed = Vec::new();
        let (after, after_sb) = signed_graph::read_graph(successor, key, &mut reads,
            |_, _, _| Ok(()), read, |chunk| {
                if chunk.inode == id {
                    if decode_content_chunk_frame(chunk.frame)?.algorithm != ContentCompressionAlgorithm::None {
                        return Err(refuse("ingest coverage requires whole plain chunks"));
                    }
                    observed.push((chunk.offset, chunk.len, chunk.key));
                }
                Ok(())
            })?;
        check_unchanged(target, &before, before_sb, &after, after_sb)?;
        let (_, frozen) = reads.frozen_stream();
        if observed.len() != frozen.len() || !observed.iter().zip(frozen).all(|(&(offset, len, key), row)| {
            offset == row.logical_offset && len == row.logical_len
                && reads.assigned_birth(key) == Some(&row.operand)
        }) {
            return Err(refuse("signed destination does not cover the ordered frozen stream"));
        }
        let closure = reads.closure();
        Ok(VerifiedIngestCoverage {
            closure,
            predecessor: base,
            successor,
            target,
            digest: coverage_digest(closure, base, successor, target, frozen),
        })
    })
}

fn coverage_digest(
    closure: IngestFrozenClosure,
    predecessor: DatasetRootRef,
    successor: DatasetRootRef,
    target: IngestStreamTarget,
    frozen: &[IngestStreamExtent],
) -> [u8; 32] {
    fn operand(hash: &mut blake3::Hasher, item: &IngestDependencyIdentity) {
        hash.update(item.key.as_bytes());
        for value in [item.payload_len, item.payload_birth, item.receipt_birth] {
            hash.update(&value.to_le_bytes());
        }
        hash.update(&item.receipt_digest);
    }

    // Both roots are filesystem rows for one dataset, and all operands have
    // the same member scope. Encode those shared identities only once.
    let mut hash = blake3::Hasher::new_derive_key("tidefs:ingest:signed-coverage:v1");
    hash.update(&closure.terminal.pool);
    hash.update(&closure.terminal.member);
    hash.update(predecessor.dataset_id.as_bytes());
    for value in [
        closure.terminal.topology, closure.predecessor_root_birth,
        closure.predecessor_receipt_birth, closure.stream,
        target.inode, target.inode_generation, target.logical_len,
    ] {
        hash.update(&value.to_le_bytes());
    }
    hash.update(&closure.predecessor_receipt_digest);
    operand(&mut hash, &closure.terminal);
    for root in [predecessor, successor] {
        hash.update(&root.semantic_generation.to_le_bytes());
        hash.update(root.object_key.as_bytes());
        hash.update(&root.digest);
    }
    hash.update(&(frozen.len() as u64).to_le_bytes());
    for row in frozen {
        hash.update(&row.logical_offset.to_le_bytes());
        hash.update(&row.logical_len.to_le_bytes());
        operand(&mut hash, &row.operand);
    }
    *hash.finalize().as_bytes()
}

fn check_unchanged(
    target: IngestStreamTarget,
    before: &FileSystemState,
    mut before_sb: SuperblockRecord,
    after: &FileSystemState,
    after_sb: SuperblockRecord,
) -> Result<()> {
    let id = InodeId::new(target.inode);
    let matches_inode = |inode: &&InodeRecord, size| {
        inode.kind() == NodeKind::File && inode.nlink > 0
            && inode.generation.get() == target.inode_generation && inode.size == size
    };
    let original = before.inodes.get(&id).filter(|inode| matches_inode(inode, 0))
        .ok_or_else(|| refuse("ingest coverage requires an existing empty destination file"))?;
    let updated = after.inodes.get(&id).filter(|inode| matches_inode(inode, target.logical_len))
        .ok_or_else(|| refuse("signed successor differs from the ingest destination"))?;
    let mut expected = original.clone();
    expected.size = target.logical_len;
    expected.data_version = updated.data_version;
    if updated.data_version <= original.data_version || &expected != updated {
        return Err(refuse("signed successor changed more than destination content"));
    }

    // No second content closure to compare. Refuse snapshots, extent maps
    // and orphaned inodes rather than ignoring their semantics.
    for state in [before, after] {
        if !state.snapshots.is_empty() || !state.extent_maps.lock().unwrap().is_empty()
            || state.inodes.values().any(|inode| inode.nlink == 0
                || (inode.inode_id != id && inode.is_file_like() && inode.size != 0))
        {
            return Err(refuse("ingest coverage requires a simple signed filesystem graph"));
        }
    }
    if before.directories != after.directories || before.inodes.iter().filter(|(key, _)| **key != id)
        .ne(after.inodes.iter().filter(|(key, _)| **key != id))
    {
        return Err(refuse("signed successor changed unrelated inode or namespace state"));
    }

    // The logical charge is the exact new file length. Raw physical
    // custody is checked by Pool; this diagnostic grants no space credit.
    let counters = &mut before_sb.space_counters;
    if counters.logical_used_bytes != 0 || counters.pinned_snapshot_bytes != 0
        || counters.reserved_bytes != 0 || counters.orphan_bytes != 0
        || counters.quota_bytes != 0 || counters.quota_soft_limit != 0
    {
        return Err(refuse("ingest coverage requires an empty logical accounting base without reservations or quotas"));
    }
    counters.logical_used_bytes = target.logical_len;
    before_sb.generation = after_sb.generation;
    // Compare the signed bounds and counters rather than reconstructed
    // mount state, which may normalize absent or historical values.
    if before_sb != after_sb {
        return Err(refuse("signed successor changed unrelated superblock state"));
    }
    Ok(())
}
