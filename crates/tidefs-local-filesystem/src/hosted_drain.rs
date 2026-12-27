// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Drain one finite list of admitted buffers before taking the selector.
//! No second list, collection delay, or speculative close. The final
//! prepare pass still validates the live closure and all intent obligations.
use super::*;
use tidefs_local_object_store::pool::PendingHostBody;
use tidefs_pool_runtime::FileSeal;

type Reply<T> = std::result::Result<T, Errno>;

enum Target {
    File(InodeId, bool),
    Namespace(Option<InodeId>),
    Rename(Arc<tidefs_vfs_engine::LocalRename>),
    Metadata(Arc<HostedMetadata>),
}

impl Target {
    fn needs_root(&self, owner: &PoolDatasetOwner) -> Result<bool> {
        Ok(match *self {
            Self::File(inode, datasync) => {
                // An evicted clean record is still a valid open handle.
                // Leave authoritative lookup and errors to the sync itself.
                if !owner.inode_id_is_allocated(inode) { return Ok(false); }
                owner.has_buffered_file_state(inode) || if datasync {
                    owner.filesystem.state.dirty_content.contains(&inode)
                } else { owner.inode_has_pending_sync_work(inode) }
            }
            Self::Namespace(Some(inode)) => owner.directory_has_pending_sync_work(
                owner.resolve_open_directory_sync(inode)?),
            Self::Namespace(None) | Self::Rename(_) | Self::Metadata(_) => true,
        })
    }

    fn select(&self, owner: &SharedPoolDatasetOwner, turn: CheckpointTurn) -> Reply<HostedStep<Selection>> {
        match *self {
            Self::Rename(ref edit) => owner.select_rename(edit, turn),
            Self::Metadata(ref edit) => owner.select_metadata(edit, turn),
            Self::File(inode, datasync) => owner.select_file_sync(inode, datasync, turn),
            Self::Namespace(directory) => owner.select_namespace_sync(directory, turn),
        }
    }
}

#[must_use = "a sync must retain both member and publication custody"]
pub struct HostedSync(Progress);

enum Progress {
    Drain(Box<Drain>),
    Selecting(Selection),
    Terminal,
}

struct Drain {
    owner: SharedPoolDatasetOwner,
    target: Target,
    inodes: Vec<InodeId>,
    next: usize,
    pending: Option<Body>,
}

enum Body {
    One(Box<HostedClose>),
    Group(Box<Group>),
}

struct Group {
    // Drop provider custody before the grant, including on unwind.
    body: PendingHostBody,
    group: SmallFileGroup,
    bindings: SmallFileBindings,
    pins: Vec<(FileSeal, DetachedFileImage)>,
    assembly: tidefs_local_object_store::host_io::FileAssembly,
}

impl SharedPoolDatasetOwner {
    /// One opportunity to sync a previously materialized file on the
    /// root filesystem while an attached dataset owns a pre-selector
    /// WRITE. Busy means no candidate yet. None declines this exact cut
    /// before post; the caller must await ordinary exclusion, not spin.
    pub fn post_sibling_file_sync(&self, inode: InodeId) -> Reply<Option<HostedStep<HostedSync>>> {
        self.post_before_install(inode, None)
    }

    /// The caller still owns the other inode's posted FLUSH. This cannot
    /// stage work for either file, consume a close or use a guarded writer.
    pub fn post_before_file_close(&self, inode: InodeId, held: InodeId) -> Reply<Option<HostedStep<HostedSync>>> {
        self.post_before_install(inode, Some(held))
    }

    fn post_before_install(&self, inode: InodeId, held: Option<InodeId>) -> Reply<Option<HostedStep<HostedSync>>> {
        let host = self.host_io().ok_or(Errno::EIO)?;
        let owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(Some(HostedStep::Busy)),
            Err(errno) => return Err(errno),
        };
        if host.lost() || owner.mutation_requires_reopen() { return Err(Errno::EIO); }
        if owner.store.pool().host_selector_busy() { return Ok(Some(HostedStep::Busy)); }
        if owner.has_buffered_file_state(inode) || !owner.inode_has_pending_sync_work(inode) || !owner.is_state_dirty()
            || held.is_none() && !owner.isolated_root_checkpoint()
        { return Ok(None); }
        let Some((dataset, installing, key)) = owner.preparing_file.as_ref() else { return Ok(None); };
        if (*dataset == self.dataset).then_some(*installing) != held { return Ok(None); }
        let Some(turn) = owner.store.pool().try_host_sibling_checkpoint(host, key)
            else { return Ok(Some(HostedStep::Busy)); };
        let post = self.scoped_file_change_locked(owner, Some(inode), false, false,
            |owner| owner.post_ready_prefix(&turn, inode, held));
        match post {
            Ok(Some(flight)) => Ok(Some(HostedStep::Pending(HostedSync(Progress::Selecting(Selection {
                owner: self.clone(), flight: Some(flight), _turn: turn,
            }))))),
            Err(FileSystemError::DirtyAdmissionDeferred) => Ok(None),
            Err(error) => Err(map_errno(&error)),
            Ok(None) => Err(Errno::EIO),
        }
    }

    pub fn post_file_sync(&self, inode: InodeId, datasync: bool, turn: CheckpointTurn)
        -> Reply<HostedStep<HostedSync>>
    {
        self.begin_sync(Target::File(inode, datasync), turn)
    }

    pub fn post_rename(&self, edit: Arc<tidefs_vfs_engine::LocalRename>, turn: CheckpointTurn)
        -> Reply<HostedStep<HostedSync>>
    {
        self.begin_sync(Target::Rename(edit), turn)
    }

    pub fn post_metadata(&self, edit: Arc<HostedMetadata>, turn: CheckpointTurn)
        -> Reply<HostedStep<HostedSync>>
    {
        self.begin_sync(Target::Metadata(edit), turn)
    }

    pub fn post_namespace_sync(&self, directory: Option<InodeId>, turn: CheckpointTurn)
        -> Reply<HostedStep<HostedSync>>
    {
        self.begin_sync(Target::Namespace(directory), turn)
    }

    fn begin_sync(&self, target: Target, turn: CheckpointTurn) -> Reply<HostedStep<HostedSync>> {
        let host = self.host_io().filter(|host| turn.belongs_to(host)).ok_or(Errno::EIO)?;
        let owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
            Err(errno) => return Err(errno),
        };
        if host.lost() || owner.mutation_requires_reopen() { return Err(Errno::EIO); }
        if !owner.filesystem.write_buffers.is_empty() && owner.store.pool().host_file_prefix_layout_supported()
            && owner.allows_detached_file_encoding()
            && target.needs_root(&owner).map_err(|error| map_errno(&error))?
        {
            let inodes = owner.filesystem.write_buffers.keys().copied().collect();
            drop(owner);
            // An install cannot consume its own exclusive selector ticket.
            // Reacquire one only when the closure is ready to publish.
            drop(turn);
            let drain = Drain { owner: self.clone(), target, inodes, next: 0, pending: None };
            return Ok(HostedStep::Pending(HostedSync(Progress::Drain(Box::new(drain)))));
        }
        drop(owner);
        Ok(match target.select(self, turn)? {
            HostedStep::Pending(work) => HostedStep::Pending(HostedSync(Progress::Selecting(work))),
            HostedStep::Busy => HostedStep::Busy,
            HostedStep::Complete => HostedStep::Complete,
        })
    }
}

impl HostedSync {
    pub fn readiness(&self) -> Option<BorrowedFd<'_>> {
        match &self.0 {
            Progress::Terminal => None,
            Progress::Selecting(work) => Some(work.readiness()),
            Progress::Drain(drain) => match drain.pending.as_ref()? {
                Body::One(close) => close.readiness(),
                Body::Group(work) => Some(work.body.readiness()),
            },
        }
    }

    /// Only this stage has a sealed, fully priced dependency closure.
    pub fn selecting(&self) -> bool { matches!(&self.0, Progress::Selecting(_)) }

    /// Keep a later edit to an already captured inode on the next side of
    /// the cut. Unrelated ingress still uses live Pool admission.
    pub fn draining(&self, inode: InodeId) -> bool {
        matches!(&self.0, Progress::Drain(drain) if drain.inodes.binary_search(&inode).is_ok())
    }

    pub fn collect(&mut self) -> Reply<HostedStep> {
        let step = self.advance();
        if matches!(step, Ok(HostedStep::Complete) | Err(_)) {
            // Neither a spent completion nor its descriptor is reusable.
            // Drop any live custody before returning a terminal error.
            self.0 = Progress::Terminal;
        }
        step
    }

    fn advance(&mut self) -> Reply<HostedStep> {
        let drain = match &mut self.0 {
            Progress::Drain(drain) => drain,
            Progress::Selecting(work) => return work.collect(),
            Progress::Terminal => return Err(Errno::EIO),
        };
        let host = drain.owner.host_io().ok_or(Errno::EIO)?.clone();
        if host.lost() { return Err(Errno::EIO); }
        match drain.advance()? {
            HostedStep::Pending(()) => return Ok(HostedStep::Pending(())),
            HostedStep::Busy => return Ok(HostedStep::Busy),
            HostedStep::Complete => {}
        }
        let Some(turn) = host.try_checkpoint() else {
            return if host.lost() { Err(Errno::EIO) } else { Ok(HostedStep::Busy) };
        };
        match drain.target.select(&drain.owner, turn)? {
            HostedStep::Pending(work) => {
                self.0 = Progress::Selecting(work);
                Ok(HostedStep::Pending(()))
            }
            HostedStep::Busy => Ok(HostedStep::Busy),
            HostedStep::Complete => Ok(HostedStep::Complete),
        }
    }
}

impl Drain {
    fn advance(&mut self) -> Reply<HostedStep> {
        if let Some(work) = &mut self.pending {
            let count = match work {
                Body::One(close) => match self.owner.collect_drain_body(close) {
                    Ok(HostedClosePoll::Ready(_)) => 1,
                    Ok(HostedClosePoll::Pending) => return Ok(HostedStep::Pending(())),
                    // A stale body does not extend the finite drain. The
                    // normal final preparation will see the replacement.
                    Ok(HostedClosePoll::Retry | HostedClosePoll::Unsupported) => 1,
                    Ok(HostedClosePoll::Busy) => return Ok(HostedStep::Busy),
                    Err(errno) => return Err(errno),
                },
                Body::Group(group) => {
                    let mut owner = match self.owner.try_borrow_checked() {
                        Ok(guard) => guard.owner,
                        Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
                        Err(errno) => return Err(errno),
                    };
                    let Some(receipts) = owner.store.pool_mut().collect_host_graph(&mut group.body)
                        .map_err(|error| map_errno(&error.into()))?
                    else { return Ok(HostedStep::Pending(())); };
                    let Some(Body::Group(group)) = self.pending.take() else { unreachable!() };
                    let count = group.pins.len();
                    self.owner.scoped_file_change_locked(owner, None, false, false, |owner| {
                        if let Err(error) = group.join(owner, receipts) {
                            // The member already spent the prefix. A failed
                            // binding cannot start another write on its debit.
                            owner.arm_mutation_reopen_fence();
                            return Err(error);
                        }
                        Ok(())
                    }).map_err(|error| map_errno(&error))?;
                    count
                }
            };
            self.pending = None;
            self.next += count;
        }
        let Some(&inode) = self.inodes.get(self.next) else { return Ok(HostedStep::Complete); };
        let host = self.owner.host_io().ok_or(Errno::EIO)?;
        if host.lost() { return Err(Errno::EIO); }
        if host.checkpoint_active() || host.installing() || host.refill_requested() { return Ok(HostedStep::Busy); }
        let remaining = &self.inodes[self.next..];
        if remaining.len() >= 2 {
            let mut owner = match self.owner.try_borrow_checked() {
                Ok(guard) => guard.owner,
                Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
                Err(errno) => return Err(errno),
            };
            match Group::post(&mut owner, host, remaining) {
                Ok(Some(group)) => {
                    self.pending = Some(Body::Group(group));
                    return Ok(HostedStep::Pending(()));
                }
                Ok(None) | Err(FileSystemError::Store(StoreError::ImmutableKeyOccupied { .. })) => {}
                Err(error) => return Err(map_errno(&error)),
            }
        }
        match self.owner.post_hosted_close(inode) {
            Ok(HostedClosePost::Posted(close)) => self.pending = Some(Body::One(close)),
            Ok(HostedClosePost::WaitForPublication | HostedClosePost::Busy) => return Ok(HostedStep::Busy),
            Ok(HostedClosePost::Clean | HostedClosePost::Unsupported) => self.next += 1,
            Err(errno) => return Err(errno),
        }
        Ok(HostedStep::Pending(()))
    }
}

impl Group {
    fn post(owner: &mut PoolDatasetOwner, host: &tidefs_local_object_store::host_io::HostIo,
        inodes: &[InodeId]) -> Result<Option<Box<Self>>>
    {
        // Bound both member-plan bytes and the number of simultaneous seal
        // tickets. The Pool prices actual frames (including zero files).
        if owner.store.pool().config().devices.len() != 1 { return Ok(None); }
        let Some(assembly) = host.reserve_file_assembly() else { return Ok(None); };
        let inodes = &inodes[..inodes.len().min(16)];
        let Some(group) = owner.prepare_small_file_group(inodes, 448 << 10)? else { return Ok(None); };
        let mut credits = [0; 16];
        let mut pins = Vec::with_capacity(group.files.len());
        for (index, file) in group.files.iter().enumerate() {
            let inode = file.record.inode_id;
            if owner.detached_file_image_size(inode).is_none() { return Ok(None); }
            let Some(claim) = owner.filesystem.buffered_space.get_mut(&inode) else { return Ok(None); };
            let Some(grant) = claim.claim.pin_file(&owner.store)? else { return Ok(None); };
            let Some(paid) = grant.file_prefix_credit(&claim.claim) else { return Ok(None); };
            credits[index] = paid;
            pins.push((grant, owner.pin_detached_file_extents(inode, None, None)));
        }
        let scope = owner.object_keyspace();
        let Some((body, bindings)) = SmallFileBindings::post(owner.store.pool_mut(), host, scope,
            &group.files, &credits[..pins.len()])? else { return Ok(None); };
        Ok(Some(Box::new(Self { body, group, bindings, pins, assembly })))
    }

    fn join(self, owner: &mut PoolDatasetOwner, receipts: Vec<tidefs_local_object_store::pool::PlacementReceipt>) -> Result<()> {
        let Self { body, group, bindings, pins, assembly: _assembly } = self;
        drop(body);
        let current = pins.iter().all(|(seal, image)| {
            let inode = image.record.inode_id;
            owner.filesystem.buffered_space.get(&inode).is_some_and(|claim| seal.covers(&claim.claim))
                && owner.detached_file_image_is_current(inode, image)
        });
        drop(pins);
        if !current {
            // Never install a subset or steal the latest writer's debit.
            // No inherited rows occur in a complete new-file graph.
            for receipt in receipts { owner.nominate_retired_graph([Some(receipt.object_key), None, None]); }
            return Ok(());
        }
        owner.ensure_mutation_allowed("join immutable file group")?;
        let outcomes = bindings.resolve_graph(owner.object_keyspace(), &group.files, receipts)?;
        owner.apply_small_file_group(group, outcomes).map(drop)
    }
}
