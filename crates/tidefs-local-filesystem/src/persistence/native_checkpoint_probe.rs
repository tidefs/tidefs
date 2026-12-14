// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    stage_filesystem_checkpoint, FilesystemCheckpointOutcome, FilesystemStatePublication,
    TransactionIdentity,
};
use crate::write_buffer_space::BufferedClaim;
use crate::{
    admission::LocalAdmissionPermit, reclaim_persistence, AdmittedBufferedWrite,
    BPlusTreeReclaimQueue, FileSystemError, InodeId, InodeRecord, LocalFileSyncStart,
    MountedCommitAttempt, NodeKind, PoolDatasetOwner, Result, SpaceAccounting,
};
use tidefs_pool_runtime::{
    DatasetRootKind, DatasetRootUpdate, FilesystemReclaimQueueUpdate, ParkedFileWrite,
    ParkedFileWriteSlot, SubmittedFilesystemCheckpoint, ROOT_DATASET_ID,
};

#[path = "native_checkpoint_probe/shared_write.rs"]
pub mod shared_write;

pub use tidefs_local_object_store::pool::{SharedCheckpointSync, SharedCheckpointSyncResult};

/// Keep the open view and its accounting alive beside the raw lease.
pub struct RemoteFileRead {
    read: crate::content::RemoteFileRead,
    _view: std::sync::Arc<crate::OpenFileRead>,
}

impl RemoteFileRead {
    pub fn completion_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.read.completion_fd()
    }

    pub fn collect(&mut self) -> Result<Option<Vec<u8>>> {
        self.read.collect()
    }

    pub fn wait_terminal(&mut self) -> std::io::Result<()> {
        self.read.wait_terminal()
    }
}
use crate::SharedPoolDatasetOwner;
use tidefs_local_object_store::pool::{
    checkpoint_service_probe::Reservation, foreground_read_service_probe::ReadProbe,
};

impl SharedPoolDatasetOwner {
    /// The caller validates the engine id, inode and open flags against
    /// the live handle table. Inode generation is not handle generation.
    pub fn submit_native_read_probe(
        &self,
        inode: InodeId,
        handle: u64,
        offset: u64,
        len: usize,
        reservation: Reservation,
        mode: ReadProbe,
    ) -> Result<Option<RemoteFileRead>> {
        let generation = {
            let views = self.open_file_reads.lock().unwrap();
            views[self.open_read_slots()]
                .iter()
                .flatten()
                .find_map(|view| {
                    if view.dataset != self.dataset || view.read.file.inode != inode {
                        return None;
                    }
                    view.bindings
                        .iter()
                        .flatten()
                        .find_map(|&(id, generation)| (id == handle).then_some(generation))
                })
        };
        let Some(generation) = generation else {
            return Ok(None);
        };
        let Some((view, plan)) = self.prepare_open_range(inode, handle, generation, offset, len)?
        else {
            return Ok(None);
        };
        Ok(plan
            .submit_read_probe(reservation, mode)?
            .map(|read| RemoteFileRead { read, _view: view }))
    }
}

#[must_use]
pub struct Pending {
    submitted: SubmittedFilesystemCheckpoint,
    attempt: MountedCommitAttempt,
    accounting: SpaceAccounting,
    publication: FilesystemStatePublication,
    queue: BPlusTreeReclaimQueue,
    boundary: LocalFileSyncStart,
    successor: Option<Successor>,
}

pub const SUCCESSOR_BYTES: usize = 4096;

struct Successor {
    base: InodeRecord,
    cost: u64,
    grain: u32,
    slot: ParkedFileWriteSlot,
}

#[must_use]
pub struct AdmittedSuccessor {
    base: InodeRecord,
    grain: u32,
    permit: LocalAdmissionPermit,
    credit: ParkedFileWrite,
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

    /// Leave a gap in inode allocation so the mount test can exercise a
    /// cache-stripe collision without filling the checkpoint reclaim queue.
    pub fn advance_native_probe_inode_floor(&mut self, floor: u64) {
        self.filesystem
            .state
            .inode_authority
            .advance_next_inode_id(floor);
    }

    pub fn begin_native_checkpoint_probe(
        &mut self,
        peer: InodeId,
    ) -> Result<(Pending, SharedCheckpointSync)> {
        self.ensure_mutation_allowed("begin native checkpoint probe")?;
        if self.filesystem.mounted_dataset_id != *ROOT_DATASET_ID.as_bytes()
            || !self.filesystem.intent_log.is_empty()
        {
            return Err(refused("requires a root filesystem with no live intents"));
        }
        let base = self.committed_inode_record(peer)?;
        if base.kind() != NodeKind::File
            || base.nlink == 0
            || base.size != SUCCESSOR_BYTES as u64
            || self.inode(peer)? != base
            || self.has_buffered_file_state(peer)
            || self.inode_has_pending_sync_work(peer)
        {
            return Err(refused("successor needs a clean, linked 4 KiB file"));
        }
        let layout = self.read_committed_content_layout(peer, &base)?;
        let (cost, grain) =
            self.quote_buffered_write(peer, 0, base.size, base.size, &base, 0, Some(&layout))?;
        let boundary = self.store.local_file_sync_start();
        let mut attempt = self.begin_mounted_commit();
        match self.stage_native_checkpoint_probe(&mut attempt, cost) {
            Ok((submitted, accounting, publication, queue, slot, job)) => Ok((
                Pending {
                    submitted,
                    attempt,
                    accounting,
                    publication,
                    queue,
                    boundary,
                    successor: Some(Successor {
                        base,
                        cost,
                        grain,
                        slot,
                    }),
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
        cost: u64,
    ) -> Result<(
        SubmittedFilesystemCheckpoint,
        SpaceAccounting,
        FilesystemStatePublication,
        BPlusTreeReclaimQueue,
        ParkedFileWriteSlot,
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
        let (parked, slot) = self
            .store
            .try_park_filesystem_checkpoint(
                &update,
                reclaim,
                &checkpoint.entries,
                cost,
                &mut self.filesystem.staged_checkpoint,
            )?
            .ok_or_else(|| refused("checkpoint does not fit its append credit"))?;
        let (submitted, job) = self
            .store
            .begin_parked_filesystem_checkpoint(parked, &mut self.filesystem.staged_checkpoint)?
            .ok_or_else(|| refused("checkpoint cannot stage its member witness"))?;
        Ok((
            submitted,
            plan.accounting,
            checkpoint.publication,
            checkpoint.candidate,
            slot,
            job,
        ))
    }

    /// Take one successor from the existing append hold and dirty issuer.
    /// No Store write or dirty inode installation happens in this callback.
    pub fn admit_native_successor(
        &mut self,
        pending: &mut Pending,
        inode: InodeId,
    ) -> Result<Option<AdmittedSuccessor>> {
        let Some(plan) = &pending.successor else {
            return Ok(None);
        };
        if plan.base.inode_id != inode
            || self.inode(inode)? != plan.base
            || self.mutation_requires_reopen()
        {
            return Ok(None);
        }
        let permit = self
            .filesystem
            .write_admission
            .try_admit_dirty_write(SUCCESSOR_BYTES as u64, 1)
            .map_err(|error| FileSystemError::DirtyAdmissionRejected {
                reason: error.to_string(),
            })?;
        let Successor {
            base,
            cost,
            grain,
            slot,
        } = pending.successor.take().unwrap();
        let Some(credit) = slot.take(cost) else {
            self.filesystem
                .write_admission
                .release(permit)
                .expect("original issuer");
            return Ok(None);
        };
        Ok(Some(AdmittedSuccessor {
            base,
            grain,
            permit,
            credit,
        }))
    }

    pub fn cancel_native_successor(&mut self, admitted: AdmittedSuccessor) {
        self.filesystem
            .write_admission
            .release(admitted.permit)
            .expect("original issuer");
    }

    pub fn install_native_successor(
        &mut self,
        admitted: AdmittedSuccessor,
        bytes: &[u8],
    ) -> Result<()> {
        let AdmittedSuccessor {
            base,
            grain,
            permit,
            credit,
        } = admitted;
        let inode = base.inode_id;
        if bytes.len() != SUCCESSOR_BYTES
            || !self.inode(inode).is_ok_and(|record| record == base)
            || !self
                .committed_inode_record(inode)
                .is_ok_and(|record| record == base)
        {
            self.filesystem
                .write_admission
                .release(permit)
                .expect("original issuer");
            return Err(refused("successor inode changed before installation"));
        }
        let Some(claim) = credit.into_payload(&self.store) else {
            self.filesystem
                .write_admission
                .release(permit)
                .expect("original issuer");
            return Err(refused("successor has no selected predecessor"));
        };
        let mut admitted = Some(AdmittedBufferedWrite {
            permit,
            claim: BufferedClaim { claim, grain },
        });
        let ancestors = self.quota_ancestors_for_inode(inode);
        let result = self.write_file_by_inode_with_ancestors(
            inode,
            &ancestors,
            &format!("inode:{}", inode.get()),
            0,
            bytes,
            None,
            &mut admitted,
        );
        if let Some(admitted) = admitted {
            self.filesystem
                .write_admission
                .release(admitted.permit)
                .expect("original issuer");
        }
        result.map(|_| ())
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
            successor: _,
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
