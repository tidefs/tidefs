// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    stage_filesystem_checkpoint, FilesystemCheckpointOutcome, FilesystemStatePublication,
    TransactionIdentity,
};
use crate::{
    reclaim_persistence, BPlusTreeReclaimQueue, FileSystemError, LocalFileSyncStart,
    MountedCommitAttempt, PoolDatasetOwner, Result, SpaceAccounting,
};
use tidefs_pool_runtime::{
    DatasetRootKind, DatasetRootUpdate, FilesystemReclaimQueueUpdate,
    SubmittedFilesystemCheckpoint, ROOT_DATASET_ID,
};

pub use tidefs_local_object_store::pool::{SharedCheckpointSync, SharedCheckpointSyncResult};

#[must_use]
pub struct Pending {
    submitted: SubmittedFilesystemCheckpoint,
    attempt: MountedCommitAttempt,
    accounting: SpaceAccounting,
    publication: FilesystemStatePublication,
    queue: BPlusTreeReclaimQueue,
    boundary: LocalFileSyncStart,
}

fn refused(reason: &'static str) -> FileSystemError {
    FileSystemError::Unsupported {
        operation: "native singleton checkpoint probe",
        reason,
    }
}

impl PoolDatasetOwner {
    /// A disposable, single-carrier probe. The adapter excludes all other
    /// mutators while pending, including control and maintenance callers.
    pub fn prepare_native_checkpoint_probe(&mut self) {
        self.stop_background_scheduler();
        self.enable_idle_reclaim();
    }

    pub fn begin_native_checkpoint_probe(&mut self) -> Result<(Pending, SharedCheckpointSync)> {
        self.ensure_mutation_allowed("begin native checkpoint probe")?;
        if self.filesystem.mounted_dataset_id != *ROOT_DATASET_ID.as_bytes()
            || !self.filesystem.intent_log.is_empty()
        {
            return Err(refused("requires a root filesystem with no live intents"));
        }
        let boundary = self.store.local_file_sync_start();
        let mut attempt = self.begin_mounted_commit();
        match self.stage_native_checkpoint_probe(&mut attempt) {
            Ok((submitted, accounting, publication, queue, job)) => Ok((
                Pending {
                    submitted,
                    attempt,
                    accounting,
                    publication,
                    queue,
                    boundary,
                },
                job,
            )),
            Err(error) => match self.settle_mounted_commit(attempt, Err(error)) {
                Err(error) => Err(error),
                Ok(()) => unreachable!("an unselected probe cannot settle successfully"),
            },
        }
    }

    fn stage_native_checkpoint_probe(
        &mut self,
        attempt: &mut MountedCommitAttempt,
    ) -> Result<(
        SubmittedFilesystemCheckpoint,
        SpaceAccounting,
        FilesystemStatePublication,
        BPlusTreeReclaimQueue,
        SharedCheckpointSync,
    )> {
        let prepared = self.prepare_mounted_commit(attempt, false)?;
        let mut plan = prepared
            .checkpoint
            .ok_or_else(|| refused("requires a dirty checkpoint"))?;
        if prepared.had_intent_log_entries || !plan.queue_with_root || !plan.checkpoint_retirement {
            return Err(refused("requires a bounded combined checkpoint"));
        }
        std::mem::swap(
            &mut self.filesystem.state.space_accounting,
            &mut plan.accounting,
        );
        let result = stage_filesystem_checkpoint(
            &mut self.store,
            &self.filesystem.state,
            TransactionIdentity::VacantRingSuccessor(plan.transaction_id),
            self.filesystem.root_authentication_key,
            &self.filesystem.pending_snapshot_root_rewrites,
            Some(&self.filesystem.reclaim_queue),
            Some(&mut self.filesystem.publication_chunk_evidence),
            true,
            false,
            true,
        );
        std::mem::swap(
            &mut self.filesystem.state.space_accounting,
            &mut plan.accounting,
        );
        let checkpoint = match result? {
            FilesystemCheckpointOutcome::Staged { checkpoint, .. } => checkpoint,
            FilesystemCheckpointOutcome::Published(_) => unreachable!("capture did not select"),
        };
        let dataset_id = ROOT_DATASET_ID;
        let pending = reclaim_persistence::pending_checkpoint(
            &self.store,
            self.object_keyspace(),
            &checkpoint.candidate,
        )?;
        let reclaim = match &pending {
            Some(reclaim_persistence::PendingQueue::Paged { index, pages }) => {
                Some(FilesystemReclaimQueueUpdate {
                    dataset_id,
                    index,
                    pages,
                })
            }
            None => None,
            _ => return Err(refused("requires a paged reclaim queue")),
        };
        let update = DatasetRootUpdate {
            dataset_id,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: checkpoint.publication.root.generation,
            bytes: &checkpoint.root_bytes,
            unwritten_bytes: checkpoint.unwritten_bytes,
        };
        // This receive-loop trial admits reads only. Park's existing single
        // successor ticket is refunded unused before the worker gets the job.
        let cost = self.store.canonical_root_append_cost();
        let (parked, unused) = self
            .store
            .try_park_filesystem_checkpoint(
                &update,
                reclaim,
                &checkpoint.entries,
                cost,
                &mut self.filesystem.staged_checkpoint,
            )?
            .ok_or_else(|| refused("checkpoint does not fit its append credit"))?;
        drop(unused);
        let (submitted, job) = self
            .store
            .begin_parked_filesystem_checkpoint(parked, &mut self.filesystem.staged_checkpoint)?
            .ok_or_else(|| refused("checkpoint cannot stage its member witness"))?;
        Ok((
            submitted,
            plan.accounting,
            checkpoint.publication,
            checkpoint.candidate,
            job,
        ))
    }

    pub fn complete_native_checkpoint_probe(
        &mut self,
        pending: Pending,
        outcome: SharedCheckpointSyncResult,
    ) -> Result<()> {
        let Pending {
            submitted,
            mut attempt,
            accounting,
            publication,
            queue,
            boundary,
        } = pending;
        let selected = self
            .store
            .complete_parked_filesystem_checkpoint(submitted, outcome);
        if selected.is_ok() {
            *self.filesystem.reclaim_queue.lock().unwrap() = queue;
        }
        let previous = std::mem::replace(&mut self.filesystem.state.space_accounting, accounting);
        let result = self
            .complete_mounted_selection(
                &mut attempt,
                previous,
                selected.map(|()| publication).map_err(Into::into),
            )
            .and_then(|()| self.finish_mounted_commit(false, false));
        self.settle_mounted_commit(attempt, result)?;
        self.finish_inode_sync_barrier(Some(boundary))
    }
}
