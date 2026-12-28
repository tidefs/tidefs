// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Materialization of a bounded mounted write, outside the mutable owner.
//! Extents stay visible to foreground reads until the original close rejoins.
use super::{DetachedFileImage, InodeId, PoolDatasetOwner, SharedPoolDatasetOwner};
use super::content::{BaseRead, BaseStep, PostedPatch, PreparedFileChunks};
use super::vfs_engine_impl::map_errno;
use super::hosted_sync::{HostedStep, Selection};
use std::os::fd::BorrowedFd;
use tidefs_types_vfs_core::Errno;
use tidefs_local_object_store::pool::{FileBodyWait, transactions::FileAssembly};
use tidefs_local_object_store::worker_budget::{Computation, ComputeOutcome};
use tidefs_vfs_engine::FlushEffect;

/// The Pool still holds every dirty byte, accounting charge and read view.
/// The provider has custody only of this unselected physical graph.
#[must_use = "retain close custody until collection or import fence"]
pub struct HostedClose {
    dataset: [u8; 16],
    image: Option<DetachedFileImage>,
    reading: Option<Box<BaseRead>>,
    ready: Option<PreparedFileChunks>,
    port_wait: Option<FileBodyWait>,
    phase: Phase,
    loss: Option<(tidefs_pool_runtime::FileDependencies, super::SyncGate)>,
    // Drop after the body's custody guard (including on lost completion).
    grant: Option<tidefs_pool_runtime::PayloadSeal>,
    assembly: Option<FileAssembly>,
}

// Move the charged assembly and its exact pins, not an extra image of
// the edit. The encoder has no Pool guard, placement or selector right.
type Encoded = (FileAssembly, DetachedFileImage, super::Result<Option<PreparedFileChunks>>);

enum Phase {
    Preparing(usize),
    Encoding(Computation<Encoded>),
    Encoded,
    Installing(PostedPatch),
    Due(u64),
    Selecting(Selection),
    Terminal,
}

/// Only an unsupported shape can leave the asynchronous path. A clean
/// file has no dirty projection to surrender and needs no barrier credit.
pub enum HostedClosePost {
    Busy,
    Clean,
    Posted(Box<HostedClose>),
    WaitForPublication,
    Unsupported,
}

pub enum HostedClosePoll {
    Busy,
    Pending,
    Retry,
    Unsupported,
    Ready(FlushEffect),
}

impl HostedClose {
    /// The port may already have returned its status. A successful body
    /// still retains its exact reservation until the install joins.
    pub(crate) fn preparing_file(&self) -> bool {
        matches!(&self.phase, Phase::Installing(patch) if patch.body.preparing_file().is_some())
    }

    /// A placement socket may be returned before this file is eligible
    /// to select. No other phase can run out of publication order.
    pub fn install_readiness(&self) -> Option<BorrowedFd<'_>> {
        let Phase::Installing(patch) = &self.phase else { return None; };
        patch.body.install_readiness()
    }

    pub fn reap_install(&mut self) -> Result<bool, Errno> {
        let Phase::Installing(patch) = &mut self.phase else { return Ok(false); };
        patch.body.reap_install().map_err(|error| map_errno(&error.into()))
    }

    pub fn readiness(&self) -> Option<BorrowedFd<'_>> {
        if let Some(read) = &self.reading { return read.readiness(); }
        match &self.phase {
            Phase::Encoding(task) => Some(task.readiness()),
            Phase::Installing(patch) => patch.body.completion_readiness(),
            Phase::Selecting(selection) => Some(selection.readiness()),
            _ => None,
        }
    }
}

impl SharedPoolDatasetOwner {
    /// `None` parks the still-owned input. A result from the VFS, even
    /// an errno, is terminal. Do not retry killpriv, append or timestamps.
    pub fn apply_hosted_write<T>(&self, inode: InodeId, offset: u64, append: bool, len: u64,
        exclusive: bool, apply: impl FnOnce() -> T) -> Result<Option<T>, Errno>
    {
        let host = self.host_io().ok_or(Errno::EIO)?;
        if host.lost() { return Err(Errno::EIO); }
        host.transactions().edit(exclusive, |active| {
            use tidefs_pool_runtime::FileAdmission;
            match self.dependencies.file_admission(self.dataset) {
                FileAdmission::Open if !active => Ok(true),
                FileAdmission::Wait => Ok(false),
                FileAdmission::Disjoint(_) if exclusive => Ok(false),
                _ => self.hosted_growth_ready(inode, offset, append, len),
            }
        }, apply)
    }

    /// While a selector is busy the ordinary VFS may still admit a funded
    /// dirty range. Check before killpriv or any other semantic effect. This
    /// hint neither grants a permit nor changes the selected append offset.
    pub(super) fn hosted_growth_ready(&self, inode: InodeId, offset: u64, append: bool, len: u64)
        -> Result<bool, Errno>
    {
        let mut owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(false),
            Err(errno) => return Err(errno),
        };
        if (owner.store.hosted_exclusive_writer() && !owner.store.can_admit_checkpoint_successor())
            || owner.current_group_owes_close() { return Ok(false); }
        use tidefs_pool_runtime::FileAdmission;
        let allowed = match self.dependencies.file_admission(self.dataset) {
            FileAdmission::Wait => return Ok(false),
            FileAdmission::Disjoint(edit) => owner.drain_overwrite(&edit, inode, offset, append, len),
            FileAdmission::Open if !owner.installing_member_batch() && !owner.store.hosted_volume_checkpoint_active() => return Ok(true),
            FileAdmission::Open => owner.successor_overwrite(inode, offset, append, len),
        };
        if !allowed.map_err(|e| map_errno(&e))? { return Ok(false); }
        let offset = if append { owner.inode(inode).map_err(|error| map_errno(&error))?.size } else { offset };
        let Some(end) = offset.checked_add(len) else { return Err(Errno::EFBIG); };
        let growth = match owner.filesystem.write_buffers.get(&inode) {
            Some(buffer) => PoolDatasetOwner::range_bytes(&buffer.unbuffered_ranges(offset, len))
                .map_err(|error| map_errno(&error))?,
            None => len,
        };
        let ops = owner.buffered_write_dirty_op_delta(inode, offset, end);
        Ok(!owner.crosses_buffer_limit(inode, growth) && owner.dirty_growth_fits(inode, growth, ops))
    }

    fn wait_for_group(&self, group: u64) -> Result<Option<Box<HostedClose>>, Errno> {
        let host = self.host_io().filter(|h| !h.lost()).ok_or(Errno::EIO)?;
        let Some(mut assembly) = host.transactions().reserve_file_assembly() else { return Ok(None); };
        assembly.request_forced_commit();
        Ok(Some(Box::new(HostedClose {
            dataset: self.dataset, image: None, reading: None, ready: None, port_wait: None,
            phase: Phase::Due(group), loss: None, grant: None, assembly: Some(assembly),
        })))
    }

    /// A vanished FLUSH may leave a materialized group with no waiter and
    /// no remaining handle. Before admitting the next edit, resume only
    /// that group's publication. The later edit is *not* in this cut.
    /// A posted turn must still be collected if its prospective edit is
    /// cancelled. No pending turn means the caller can simply stop.
    pub fn drive_unattended_close(&self, work: &mut Option<Box<HostedClose>>)
        -> Result<HostedStep, Errno>
    {
        if work.is_none() {
            if self.dependencies.materializing(self.dataset) { return Ok(HostedStep::Busy); }
            if self.host_io().is_some_and(|host| host.transactions().commit_requested()) {
                return Ok(HostedStep::Busy);
            }
            if !self.recheck_close.load(std::sync::atomic::Ordering::Acquire) {
                return Ok(HostedStep::Complete);
            }
            let owner = match self.try_borrow_checked() {
                Ok(guard) => guard.owner,
                Err(Errno::EBUSY) => return Ok(HostedStep::Busy),
                Err(errno) => return Err(errno),
            };
            owner.ensure_mounted_fence("resume close before write").map_err(|error| map_errno(&error))?;
            let Some(group) = owner.filesystem.forced_group else {
                self.recheck_close.store(false, std::sync::atomic::Ordering::Release);
                return Ok(HostedStep::Complete);
            };
            // Complete means this WRITE has no recovery work to drive, not
            // that the older close has been acknowledged. Keep recheck_close
            // armed; the growth probe and the semantic write reprice the
            // successor, and only the selecting owner may pay the debt.
            if owner.publishing_forced_group(group) { return Ok(HostedStep::Complete); }
            if owner.selecting.is_some() || self.host_io().is_some_and(|host| host.transactions().commit_requested()) {
                return Ok(HostedStep::Busy);
            }
            *work = self.wait_for_group(group)?;
        }
        let Some(close) = work else { return Ok(HostedStep::Busy); };
        if close.dataset != self.dataset { return Err(Errno::EIO); }
        match self.finish_forced_close(close, true)? {
            HostedClosePoll::Ready(_) => { work.take(); Ok(HostedStep::Complete) }
            HostedClosePoll::Busy => Ok(HostedStep::Busy),
            HostedClosePoll::Pending => Ok(HostedStep::Pending(())),
            _ => Err(Errno::EIO),
        }
    }

    /// A refusal is possible only before handing any physical range to the
    /// service. The ordinary guarded writer supports the other geometries.
    pub fn post_hosted_close(&self, inode: InodeId) -> Result<HostedClosePost, Errno> {
        self.post_file_body(inode, None)
    }

    pub(super) fn post_file_body(&self, inode: InodeId, drain: Option<&super::hosted_sync::Drain>)
        -> Result<HostedClosePost, Errno>
    {
        use HostedClosePost::*;
        let Some(host) = self.host_io() else { return Ok(Unsupported); };
        let mut owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(Busy),
            Err(errno) => return Err(errno),
        };
        owner.ensure_mounted_fence("flush inode write buffer").map_err(|e| map_errno(&e))?;
        if drain.is_none() && self.dependencies.materializing(self.dataset) { return Ok(WaitForPublication); }
        if let Some(drain) = drain { drain.bind_body(&mut owner, inode)?; }
        if !owner.has_buffered_file_state(inode) {
            let Some(group) = owner.filesystem.forced_group else { return Ok(Clean); };
            // Epoch::open parks the dirty indices, not this obligation.
            if owner.selecting.is_some() { return Ok(WaitForPublication); }
            if !owner.inode_has_pending_sync_work(inode) { return Ok(Clean); }
            return Ok(self.wait_for_group(group)?.map_or(Busy, Posted));
        }
        if host.transactions().refill_requested() || host.transactions().commit_requested() { return Ok(WaitForPublication); }
        if host.transactions().checkpoint_active() {
            if !owner.may_place_successor(inode) { return Ok(WaitForPublication); }
            owner.ensure_seal_authority("prepare checkpoint successor").map_err(|e| map_errno(&e))?;
        } else {
            if owner.store.pool().config().devices.len() > 1 && owner.store.pool().host_selector_busy() {
                return Ok(WaitForPublication);
            }
            owner.ensure_mutation_allowed("flush inode write buffer").map_err(|e| map_errno(&e))?;
        }
        // Staying on the protected floor is not the same as declining the
        // geometry. A competing selector must never send a fallback back
        // through a synchronous append on the busy member.
        if !owner.filesystem.buffered_space.contains_key(&inode)
            || !owner.store.pool().host_file_prefix_layout_supported()
        {
            return Ok(Unsupported);
        }
        let Some(bytes) = owner.detached_file_image_size(inode) else { return Ok(Unsupported); };
        let Some(assembly) = host.transactions().reserve_file_assembly() else { return Ok(Busy); };
        let base = &owner.filesystem.buffered_write_base_records[&inode];
        let reading = if base.size != 0 {
            // Do not open the selected manifest or read a boundary row
            // synchronously under the owner. Capture predecessors on
            // WRITE without first reserving an install or barrier.
            let Some(source) = owner.store.pool().hosted_member_source()
                .map_err(|error| map_errno(&error.into()))? else { return Ok(Unsupported); };
            let buffer = &owner.filesystem.write_buffers[&inode];
            let size = owner.filesystem.state.inodes[&inode].size;
            let requested = PoolDatasetOwner::detached_predecessor_range(base.size, size, buffer)
                .map_or([None, None], |(index, right, _)| [Some(index), right]);
            let covered = requested[1].and_then(|_| requested.into_iter().flatten().find(|&index| {
                buffer.segments().any(|(start, bytes)| super::patch_covers_chunk(super::content_chunk_size(),
                    base.size, index, start, bytes.len()))
            }));
            let cold_single = owner.selecting.is_some()
                && base.size <= u64::from(super::content_chunk_size())
                && owner.filesystem.authenticated_content_allocation_cache.live_entries(base).is_none();
            Some(Box::new(BaseRead::new(source, owner.object_keyspace(), base.clone(), requested, covered, cold_single)))
        } else { None };
        let image = owner.pin_detached_file_extents(inode, None, None);
        let loss = Some((self.dependencies.clone(), owner.filesystem.sync_gate.clone()));
        drop(owner);
        let mut close = Box::new(HostedClose {
            dataset: self.dataset, image: Some(image), reading, ready: None, port_wait: None, phase: Phase::Preparing(bytes as usize),
            loss, grant: None, assembly: Some(assembly),
        });
        Ok(match self.prepare_close_body(&mut close, true, drain.map(|drain| drain.body_turn()))? {
            HostedClosePoll::Pending => Posted(close),
            HostedClosePoll::Busy if close.reading.is_some() || close.ready.is_some() => Posted(close),
            HostedClosePoll::Busy | HostedClosePoll::Retry => Busy,
            HostedClosePoll::Unsupported => Unsupported,
            HostedClosePoll::Ready(_) => unreachable!("preparation cannot join a body"),
        })
    }

    fn prepare_close_body(&self, close: &mut HostedClose, live: bool,
        drain: Option<(&super::hosted_sync::DrainStamp, &tidefs_pool_runtime::FileDrain)>,
    ) -> Result<HostedClosePoll, Errno> {
        use HostedClosePoll::*;
        let host = self.host_io().filter(|h| !h.lost()).ok_or(Errno::EIO)?;
        if let Some(reading) = &mut close.reading {
            let image = close.image.as_mut().ok_or(Errno::EIO)?;
            match reading.advance(close.assembly.as_ref().ok_or(Errno::EIO)?, image) {
                Ok(BaseStep::Pending) => return Ok(Pending),
                Ok(BaseStep::Busy) => return Ok(Busy),
                Ok(BaseStep::Unsupported) => return Ok(Unsupported),
                Ok(BaseStep::Stale) => return Ok(Retry),
                Ok(BaseStep::Ready) => {}
                Err(error) => return Err(map_errno(&error)),
            }
        }
        if !live { return Err(Errno::EBADF); }
        if close.ready.is_none() {
            let (assembly, image, result) = match &mut close.phase {
                Phase::Encoding(task) => {
                    let Some(done) = task.poll().map_err(|_| Errno::EIO)? else { return Ok(Pending); };
                    done
                }
                Phase::Preparing(bytes) => {
                    let assembly = close.assembly.take().ok_or(Errno::EIO)?;
                    let mut image = close.image.take().ok_or(Errno::EIO)?;
                    let (budget, parallel_limit) = image.workers.assembly_budget();
                    // The pinned dirty image, gathered seed/workspace and
                    // encoded rows can overlap in one assembly.
                    let retained = bytes.saturating_mul(3).saturating_add(64 * 1024);
                    let predecessor = close.reading.take();
                    let width = if predecessor.is_none() && image.predecessors.is_none()
                        && image.base_size == 0 && image.replacement_manifest.is_none()
                    {
                        PreparedFileChunks::complete_image_width(&image.record, image.extents.segments(), &image.workers)
                    } else { 1 };
                    let encode = move |seats: usize| {
                        let result = match predecessor {
                            Some(read) => read.encode(&mut image),
                            None if seats > 1 => {
                                // The controller already paid for this team, including us.
                                // Never submit a nested batch or wait for another executor.
                                let data = PreparedFileChunks::complete_image(&image.record, image.extents.segments())
                                    .expect("unchanged pinned whole-file assembly");
                                PreparedFileChunks::encode_complete(&image.record, data, &image.policy).map(Some)
                            }
                            None => image.encode(),
                        };
                        (assembly, image, result)
                    };
                    match budget.schedule_encoding(*bytes, retained, parallel_limit, width, encode)
                        .map_err(|error| if error.raw_os_error() == Some(rustix::io::Errno::NOBUFS.raw_os_error()) { Errno::ENOBUFS } else { Errno::EIO })? {
                        ComputeOutcome::Pending(task) => { close.phase = Phase::Encoding(task); return Ok(Pending); }
                        ComputeOutcome::Inline(encoded) => encoded,
                    }
                }
                _ => return Err(Errno::EIO),
            };
            close.assembly = Some(assembly);
            close.image = Some(image);
            close.ready = result.map_err(|error| map_errno(&error))?;
            if close.ready.is_none() { return Ok(Unsupported); }
            close.phase = Phase::Encoded;
        }
        if let Some(wait) = close.port_wait {
            if !wait.ready(host).map_err(|_| Errno::EIO)? { return Ok(Busy); }
            close.port_wait = None;
        }
        let image = close.image.as_mut().ok_or(Errno::EIO)?;
        let inode = image.record.inode_id;
        let mut owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(Busy),
            Err(errno) => return Err(errno),
        };
        bind_drain_body(&mut owner, drain)?;
        if !owner.detached_file_image_is_current(inode, image) { return Ok(Retry); }
        if host.transactions().checkpoint_active() {
            if !owner.may_place_successor(inode) { return Ok(Busy); }
            owner.ensure_seal_authority("post checkpoint successor").map_err(|e| map_errno(&e))?;
        } else {
            if owner.store.pool().config().devices.len() > 1 && owner.store.pool().host_selector_busy() {
                return Ok(Busy);
            }
            owner.ensure_mutation_allowed("post immutable file patch").map_err(|e| map_errno(&e))?;
        }
        let selected: &mut PoolDatasetOwner = &mut owner;
        // A missing cache entry cannot lead to a recursive member read
        // while a selector is in flight. Fill only from a complete, exact
        // hosted witness. Under cache pressure wait for guarded admission.
        if host.transactions().checkpoint_active() {
            let base = &selected.filesystem.buffered_write_base_records[&inode];
            if selected.filesystem.authenticated_content_allocation_cache.live_entries(base).is_none() {
                let rows = close.ready.as_mut().and_then(|ready| ready.retained_manifest.as_mut())
                    .and_then(|manifest| manifest.take_hosted_allocation(selected.store.pool(), selected.object_keyspace(), base));
                let Some(rows) = rows else { return Ok(Busy); };
                let fs = &mut *selected.filesystem;
                let base = &fs.buffered_write_base_records[&inode];
                fs.authenticated_content_allocation_cache.record_live_entries(base, &rows);
                if fs.authenticated_content_allocation_cache.live_entries(base).is_none() { return Ok(Busy); }
            }
        }
        let Some(claim) = selected.filesystem.buffered_space.get_mut(&inode) else { return Ok(Unsupported); };
        let grant = match claim.claim.pin_file(&selected.store) {
            Ok(Some(grant)) => grant,
            Ok(None) => return Ok(Busy),
            Err(error) => return Err(map_errno(&selected.map_physical_capacity_error(error))),
        };
        let prefix_credit = grant.file_prefix_credit(&claim.claim).ok_or(Errno::EIO)?;
        let mut retained = close.ready.as_mut().expect("prepared close").retained_manifest.take();
        let mut empty;
        let base = &selected.filesystem.buffered_write_base_records[&inode];
        let predecessor = match retained.as_mut() {
            Some(manifest) => {
                let Some(prior) = manifest.hosted_base(selected.store.pool(), selected.object_keyspace(), base)
                    else { return Ok(Retry); };
                prior
            }
            None if base.size == 0 => {
                // Only the ordinary guarded reader can prove implicit absence.
                empty = selected.mounted_content_reader().read_patch_predecessor(inode, base)
                    .map_err(|e| map_errno(&e))?;
                &mut empty
            }
            None => return Err(Errno::EIO),
        };
        selected.filesystem.buffered_space[&inode].select_grain(predecessor).map_err(|e| map_errno(&e))?;
        let mut slots = [super::ContentOverlayPatch { offset: 0, bytes: &[] }; super::write_buffer::MAX_PREPARED_EXTENTS];
        let mut used = 0;
        for (offset, bytes) in image.extents.segments() {
            slots[used] = super::ContentOverlayPatch { offset, bytes };
            used += 1;
        }
        let patches = &slots[..used];
        let entries = super::patch_allocation_entries(
            predecessor.layout(), &image.record, patches,
            selected.filesystem.allocator_policy.content_capacity_bytes != u64::MAX,
        ).map_err(|error| map_errno(&error))?;
        selected.ensure_content_capacity_with_planned_inode(Some(inode), entries)
            .map_err(|error| map_errno(&error))?;
        let patch = match PostedPatch::post(selected.store.pool_mut(), host, &image.record,
            predecessor, patches, &mut close.ready, prefix_credit)
        {
            Ok(patch) => patch,
            Err(super::FileSystemError::Store(error)) => {
                if let Some(wait) = FileBodyWait::from_error(&error) {
                    close.ready.as_mut().expect("unposted close").retained_manifest = retained;
                    close.port_wait = Some(wait);
                    return Ok(Busy);
                }
                if matches!(error, tidefs_local_object_store::StoreError::ImmutableKeyOccupied { .. }) {
                    return Ok(Unsupported);
                }
                return Err(map_errno(&error.into()));
            },
            Err(error) => return Err(map_errno(&error)),
        };
        match patch {
            Some(mut patch) => {
                if let Some(key) = patch.body.preparing_file() {
                    selected.preparing_file = Some((self.dataset, inode, key));
                }
                patch.keep_base(retained);
                close.grant = Some(grant);
                if let Some((_, files)) = drain { files.place(Some(&patch.body)); }
                close.phase = Phase::Installing(patch);
                Ok(Pending)
            }
            None if host.transactions().installing() || host.transactions().checkpoint_active() || host.transactions().refill_requested() || host.transactions().commit_requested() => Ok(Retry),
            None => Ok(Unsupported),
        }
    }

    /// The caller retains its reply while collection reports Pending or Retry. Never
    /// apply a stale installation to a different handle, allocation or base.
    pub fn collect_hosted_close(&self, close: &mut HostedClose, live: bool) -> Result<HostedClosePoll, Errno> {
        self.collect_file_body(close, live, None)
    }

    /// A drain already owns a later mandatory publication. Bind the
    /// inode exactly as the grouped drain does, without a nested cut.
    pub(super) fn collect_drain_body(&self, close: &mut HostedClose,
        stamp: &super::hosted_sync::DrainStamp, files: &tidefs_pool_runtime::FileDrain,
    ) -> Result<HostedClosePoll, Errno> {
        self.collect_file_body(close, true, Some((stamp, files)))
    }

    fn collect_file_body(&self, close: &mut HostedClose, live: bool,
        drain: Option<(&super::hosted_sync::DrainStamp, &tidefs_pool_runtime::FileDrain)>,
    ) -> Result<HostedClosePoll, Errno> {
        let draining = drain.is_some();
        if close.dataset != self.dataset { return Err(Errno::EIO); }
        match &close.phase {
            Phase::Preparing(_) | Phase::Encoding(_) | Phase::Encoded => {
                if !draining && self.dependencies.materializing(self.dataset) { return Ok(HostedClosePoll::Busy); }
                return self.prepare_close_body(close, live, drain);
            }
            Phase::Installing(_) => (),
            Phase::Due(_) | Phase::Selecting(_) => return self.finish_forced_close(close, live),
            Phase::Terminal => return Err(Errno::EIO),
        }
        let Phase::Installing(patch) = &mut close.phase else { unreachable!() };
        if !super::hosted_sync::ready_for_join(&mut patch.body, drain.map(|(_, files)| files))? {
            return Ok(HostedClosePoll::Pending);
        }
        let image = close.image.as_ref().ok_or(Errno::EIO)?;
        let inode = image.record.inode_id;
        let mut owner = match self.try_borrow_checked() {
            Ok(guard) => guard.owner,
            Err(Errno::EBUSY) => return Ok(HostedClosePoll::Busy),
            Err(errno) => return Err(errno),
        };
        bind_drain_body(&mut owner, drain)?;
        let Phase::Installing(patch) = &mut close.phase else { unreachable!() };
        owner.ensure_mounted_fence("join immutable file patch").map_err(|error| map_errno(&error))?;
        if patch.body.waiting_on_selector() || owner.selecting.is_some() || owner.store.hosted_exclusive_writer() {
            return Ok(HostedClosePoll::Busy);
        }
        // A selector started on the previous poll must be completed even
        // when a concurrent mutation has made the logical result stale.
        owner.ensure_mutation_allowed("join immutable file patch").map_err(|e| map_errno(&e))?;
        let returned = owner.store.collect_file_placements(&mut patch.body);
        if !matches!(&returned, Ok(None)) {
            if let Some((_, files)) = drain { files.place(None); }
        }
        let receipt = match returned {
            Ok(Some(mut receipts)) => match receipts.pop() {
                Some(receipt) => receipt,
                None => { owner.abandon_hosted_checkpoint(); return Err(Errno::EIO); }
            },
            Ok(None) if patch.body.completion_readiness().is_none() => return Ok(HostedClosePoll::Busy),
            Ok(None) => return Ok(HostedClosePoll::Pending),
            Err(error) => {
                if owner.store.publication_requires_reopen() {
                    owner.arm_mutation_reopen_fence();
                } else {
                    // A proved singleton refusal keeps the dirty version.
                    // Do not turn the consumed terminal into loss on drop.
                    close.phase = Phase::Terminal;
                    close.grant.take();
                }
                return Err(map_errno(&error.into()));
            }
        };
        let grant = close.grant.take().expect("funded close");
        let current = owner.filesystem.buffered_space.get(&inode)
            .is_some_and(|claim| grant.covers(&claim.claim));
        drop(grant);
        let Phase::Installing(patch) = std::mem::replace(&mut close.phase, Phase::Terminal) else { unreachable!() };
        // The operation has an exact terminal status. Drop *its* install
        // turn before trying to convert the credit into a checkpoint.
        let keys = patch.new_keys(owner.object_keyspace(), receipt.object_key);
        if !live || !current || !owner.detached_file_image_is_current(inode, image) {
            owner.nominate_retired_graph(keys);
            // A changed buffer must take normal admission against its new
            // version. Never run a synchronous write under a stale ticket.
            return if live { Ok(HostedClosePoll::Retry) } else { Err(Errno::EIO) };
        }
        let prepared = patch.joined(receipt);
        let group = self.scoped_file_change_locked(owner, Some(inode), false, false, |owner| {
            match owner.materialize_write_buffer(inode, Some(prepared)) {
                Ok(true) => {
                    if draining {
                        owner.mutation_needs_publication();
                        return Ok(None);
                    }
                    if !owner.mutation_needs_publication() && owner.filesystem.forced_group.is_none() {
                        return Ok(None);
                    }
                    // Register before releasing the epoch. Even dropping
                    // this particular waiter cannot erase the obligation.
                    let group = owner.filesystem.commit_group.current_commit_group().0;
                    if owner.filesystem.forced_group.is_some_and(|prior| prior != group) {
                        owner.arm_mutation_reopen_fence();
                        return Err(super::FileSystemError::CorruptState { reason: "forced close changed groups" });
                    }
                    owner.filesystem.forced_group = Some(group);
                    self.recheck_close.store(true, std::sync::atomic::Ordering::Release);
                    close.assembly.as_mut().expect("joined body owns its assembly").request_forced_commit();
                    Ok(Some(group))
                }
                Ok(false) => {
                    owner.nominate_retired_graph(keys);
                    owner.abandon_hosted_checkpoint();
                    Err(super::FileSystemError::CorruptState { reason: "verified close lost its buffer" })
                }
                Err(error) => {
                    owner.nominate_retired_graph(keys);
                    owner.abandon_hosted_checkpoint();
                    Err(error)
                }
            }
        }).map_err(|error| map_errno(&error))?;
        let Some(group) = group else { return Ok(HostedClosePoll::Ready(FlushEffect::ChangedOrUnknown)); };
        close.image.take();
        close.phase = Phase::Due(group);
        self.finish_forced_close(close, live)
    }

    fn finish_forced_close(&self, close: &mut HostedClose, live: bool) -> Result<HostedClosePoll, Errno> {
        use HostedClosePoll::*;
        match &mut close.phase {
            Phase::Due(group) => {
                if self.host_io().is_none_or(|host| host.lost()) { return Err(Errno::EIO); }
                match self.post_forced_commit(close.assembly.as_mut().ok_or(Errno::EIO)?, *group)? {
                    HostedStep::Pending(work) => { close.phase = Phase::Selecting(work); return Ok(Pending); }
                    HostedStep::Busy => return Ok(Busy),
                    HostedStep::Complete => (),
                }
            }
            Phase::Selecting(work) => match work.collect()? {
                HostedStep::Busy => return Ok(Busy),
                HostedStep::Pending(()) => return Ok(Pending),
                HostedStep::Complete => (),
            },
            _ => return Err(Errno::EIO),
        }
        close.phase = Phase::Terminal;
        // A duplicate may have observed a paid duty without taking an
        // exclusive turn. Release its priority request before replying.
        close.assembly.take();
        if !live { return Err(Errno::EIO); }
        Ok(Ready(FlushEffect::ChangedOrUnknown))
    }
}

impl Drop for HostedClose {
    fn drop(&mut self) {
        if matches!(&self.phase, Phase::Installing(_)) {
            if let Some((dependencies, waiters)) = &self.loss {
                dependencies.fence();
                waiters.fence();
            }
        }
    }
}

fn bind_drain_body(owner: &mut super::PoolOwnerTurn<'_>,
    drain: Option<(&super::hosted_sync::DrainStamp, &tidefs_pool_runtime::FileDrain)>,
) -> Result<(), Errno> {
    let Some((stamp, files)) = drain else { return Ok(()); };
    if !stamp.matches(owner, files) { return Err(Errno::EIO); }
    let ticket = files.ticket(&owner.store, owner.filesystem.mounted_dataset_id).ok_or(Errno::EIO)?;
    owner.file_drain_ticket = Some(crate::FileDrainAccess::Materialize(ticket));
    Ok(())
}

impl PoolDatasetOwner {
    /// A physical install alone cannot authorize an omission. Leave the
    /// exact new keys with the ordinary persisted reclaim queue: retirement
    /// still walks retained roots and checks receipt births and reader pins.
    /// Never change a pending increment or another family's obligation.
    pub(super) fn nominate_retired_graph<const N: usize>(&self, keys: [Option<super::ObjectKey>; N]) {
        let mut queue = self.filesystem.reclaim_queue.lock().unwrap();
        for key in keys.into_iter().flatten() {
            let key = super::ReclaimObjectKey(*key.as_bytes());
            if queue.get(&key).is_none() {
                queue.insert(super::ReclaimQueueEntry::new(key, -1, super::ReclaimQueueFamily::Extent));
            }
        }
    }
}
