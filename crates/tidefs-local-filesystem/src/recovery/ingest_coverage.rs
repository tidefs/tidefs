// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only coverage of the bounded direct-reuse ingest carrier.
use super::{signed_graph, *};
use tidefs_pool_runtime::{IngestGraphRead, IngestStreamTarget};

fn refuse(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

pub(crate) fn inspect(pool: Pool, key: RootAuthenticationKey) -> Result<Option<()>> {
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
        Ok(())
    })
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
