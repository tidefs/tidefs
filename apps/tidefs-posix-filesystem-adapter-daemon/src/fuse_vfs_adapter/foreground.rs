// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Native session reply custody. This table is not an executor. Only the
//! FUSE session mutates it; member and CPU work use the import's host slots.
use super::*;
use std::time::Instant;
use std::os::fd::BorrowedFd;
use tidefs_local_filesystem::{HostedClose, HostedClosePoll, HostedClosePost, HostedStep, HostedSync};
use tidefs_local_object_store::host_io::{CheckpointTurn, Image, ParkedImage, MAX_IMAGE};
use tidefs_vfs_engine::FlushEffect;
use tidefs_local_filesystem::{HostedRead, HostedReadPoll, HostedReadPost, SharedPoolDatasetOwner};
use tidefs_local_object_store::host_io::{Completion, HostIo, Lane, Pending, ReadResultSpace};
use tidefs_vfs_engine::{WriteImage, WriteInput};

const SLOTS: usize = fuser::MAX_COMPLETION_FDS_PER_LANE;
const DEADLINE: Duration = Duration::from_secs(30);

type Fill = (FillTicket<Arc<Mutex<ReadCache>>>, FuseReadDispatchPlan, Option<u32>);

#[derive(Clone, Copy)]
struct Binding {
    ino: u64,
    fh: u64,
    lock_owner: u64,
    handle: EngineFileHandle,
    generation: u64,
}

impl Binding {
    fn capture(adapter: &FuseVfsAdapter, ino: u64, fh: u64, lock_owner: u64) -> Result<Self, Errno> {
        let handle = adapter.resolve_file_handle(ino, fh, lock_owner)?;
        // This is the session's descriptor table, not a publication
        // lock. A transient observer must not make FLUSH lose lock cleanup
        // or RELEASE abandon the handle on a spurious EAGAIN.
        let generation = adapter.engine.lock().map_err(|_| Errno::EIO)?.handle_incarnation(&handle)?;
        Ok(Self { ino, fh, lock_owner, handle, generation })
    }

    fn current(&self, adapter: &FuseVfsAdapter) -> Result<(), Errno> {
        let now = Self::capture(adapter, self.ino, self.fh, self.lock_owner)?;
        if self.handle != now.handle || self.generation != now.generation {
            return Err(Errno::EBADF);
        }
        Ok(())
    }

    fn key(&self) -> (u64, u64) { (self.handle.fh_id.0, self.generation) }
}

// A delayed Linux writeback can legitimately carry a guessed fh. Capture
// that absence as well as the inode incarnation and the open flags used
// by the adapter. Never bind a parked guess to a newly opened handle.
#[derive(Clone, Copy)]
enum Target {
    Handle(Binding),
    Writeback { ino: u64, fh: u64, generation: u64, state: InodeOpenState },
}

impl Target {
    fn write(adapter: &FuseVfsAdapter, ino: u64, fh: u64, ctx: &RequestCtx) -> Result<Self, Errno> {
        match Binding::capture(adapter, ino, fh, 0) {
            Ok(binding) if adapter.writeback_cache_enabled
                || open_flags_allow_write(binding.handle.open_flags).unwrap_or(false) => Ok(Self::Handle(binding)),
            Ok(_) => Err(Errno::EBADF),
            Err(Errno::EBADF) if adapter.writeback_cache_enabled => {
                // Only an absent adapter fh can be guessed. An engine that
                // rejected a real handle must not be bypassed by reopening it.
                if adapter.resolve_file_handle(ino, fh, 0).is_ok() { return Err(Errno::EBADF); }
                let state = adapter.file_handles.lock().unwrap().inode_open_state(ino);
                let generation = adapter.engine.lock().unwrap().getattr(InodeId::new(ino), None, ctx)?.generation.get();
                Ok(Self::Writeback { ino, fh, generation, state })
            }
            Err(errno) => Err(errno),
        }
    }

    fn close(adapter: &FuseVfsAdapter, ino: u64, fh: u64, lock_owner: u64, ctx: &RequestCtx) -> Result<Self, Errno> {
        match Binding::capture(adapter, ino, fh, lock_owner) {
            Ok(binding) => Ok(Self::Handle(binding)),
            Err(Errno::EBADF) if adapter.writeback_cache_enabled => {
                // A real descriptor rejected by the engine must not be
                // reopened. The existing guessed-handle rule only applies
                // to an absent adapter binding, still absent at dispatch.
                match Self::write(adapter, ino, fh, ctx)? {
                    missing @ Self::Writeback { .. } => Ok(missing),
                    Self::Handle(_) => Err(Errno::EBADF),
                }
            }
            Err(errno) => Err(errno),
        }
    }

    fn current(self, adapter: &FuseVfsAdapter, ctx: &RequestCtx) -> Result<(), Errno> {
        match self {
            Self::Handle(binding) => binding.current(adapter),
            Self::Writeback { ino, fh, generation, state } => {
                match Self::write(adapter, ino, fh, ctx)? {
                    Self::Writeback { generation: now, state: live, .. } if generation == now && state == live => Ok(()),
                    _ => Err(Errno::ESTALE),
                }
            }
        }
    }

    fn retire_linked(self, adapter: &FuseVfsAdapter, ctx: &RequestCtx, flags: u32,
        eligible: bool, terminal: bool,
    ) -> Result<bool, Errno> {
        let Self::Handle(binding) = self else {
            // A guess has no registered handle to abandon. After loss,
            // don't wait for an inode lookup on the Pool we are leaving.
            if terminal { return Err(Errno::EIO); }
            if adapter.file_handles.lock().unwrap().handles.contains_key(&self.fh()) {
                return Err(Errno::ESTALE);
            }
            self.current(adapter, ctx)?;
            return Ok(false);
        };
        let linked = {
            let table = adapter.file_handles.lock().unwrap();
            if table.resolve(binding.ino, binding.fh, binding.lock_owner)? != binding.handle {
                return Err(Errno::EBADF);
            }
            table.open_ref_counts.get(&binding.ino).is_some_and(|row| !row.unlinked)
        };
        let engine = adapter.engine.lock().map_err(|_| Errno::EIO)?;
        if engine.handle_incarnation(&binding.handle)? != binding.generation {
            return Err(Errno::EBADF);
        }
        Ok(eligible && linked && !adapter.writeback_cache_enabled
            && (flags | binding.handle.open_flags) & libc::O_DIRECT as u32 == 0
            && engine.try_retire_linked(&binding.handle))
    }

    fn ino(self) -> u64 {
        match self { Self::Handle(b) => b.ino, Self::Writeback { ino, .. } => ino }
    }

    fn fh(self) -> u64 {
        match self { Self::Handle(b) => b.fh, Self::Writeback { fh, .. } => fh }
    }

    fn flags(self) -> u32 {
        match self { Self::Handle(b) => b.handle.open_flags, Self::Writeback { .. } => 0 }
    }

    fn handle(self) -> Binding {
        match self {
            Self::Handle(b) => b,
            Self::Writeback { .. } => unreachable!("temporary writeback handles finish inside dispatch"),
        }
    }
}

// A short timed retry is only for a dependency without a local fd (a
// sibling has an owner turn or the last port). Never poll a ready fd in
// a tight loop waiting for another operation to release its own credit.
const RETRY: Duration = Duration::from_millis(1);

enum Loan {
    Clean(crate::read_cache::HostedRead),
    Dirty(tidefs_local_filesystem::HostedOverlay),
}

impl Loan {
    fn image(&self) -> (&Image, std::ops::Range<usize>) {
        match self {
            Self::Clean(loan) => (loan.image(), loan.range()),
            Self::Dirty(loan) => (loan.image(), loan.range()),
        }
    }
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Clean(loan) => loan.bytes(),
            Self::Dirty(loan) => loan.bytes(),
        }
    }
}

struct Window {
    pending: Option<Pending>,
    // Hold the charge through a possible invalidation and through terminal
    // collection. A cancelled client does not own the provider's lifetime.
    // None only for a sparse reply already captured into the provider
    // slot under kernel write and shrink seals.
    loan: Option<Loan>,
}

impl Window {
    fn poll(&mut self, host: &HostIo) -> Result<Option<Image>, Errno> {
        if host.lost() { return Err(Errno::EIO); }
        if self.pending.is_none() {
            let Some(offer) = host.reserve(Lane::Read).map_err(|_| Errno::EIO)? else { return Ok(None); };
            let (image, range) = self.loan.as_ref().ok_or(Errno::EIO)?.image();
            self.pending = match offer.window(image, range.start, range.len()) {
                Ok(pending) => Some(pending),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
                Err(_) => return Err(Errno::EIO),
            };
            return Ok(None);
        }
        match self.pending.as_mut().expect("submitted cache interval").poll() {
            Ok(None) => Ok(None),
            Ok(Some(Completion::Read(image))) if self.loan.as_ref().is_none_or(|loan| &image[..] == loan.bytes()) => Ok(Some(image)),
            _ => Err(Errno::EIO),
        }
    }
}

// This handle exists only for a Linux writeback-cache page fill. The
// write-only descriptor keeps its original rights and incarnation. Keep
// both handles until the last worker and any cache projection have retired.
struct PageFill {
    writer: Binding,
    engine: Arc<Mutex<Box<dyn VfsEngineStatFs + Send>>>,
    handle: EngineFileHandle,
    generation: u64,
}

impl PageFill {
    fn open(adapter: &FuseVfsAdapter, original: &Binding, ctx: &RequestCtx) -> Result<Option<Self>, Errno> {
        let flags = original.handle.open_flags;
        if !adapter.writeback_cache_enabled || !open_flags_allow_write(flags).unwrap_or(false)
            || open_flags_allow_read(flags).unwrap_or(true) { return Err(Errno::EBADF); }
        let engine = adapter.engine.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => Errno::EAGAIN,
            std::sync::TryLockError::Poisoned(_) => Errno::EIO,
        })?;
        let Some(handle) = engine.try_page_fill_open(&original.handle, ctx)? else { return Ok(None); };
        match engine.handle_incarnation(&handle) {
            Ok(generation) => Ok(Some(Self { writer: *original, engine: adapter.engine.clone(), handle, generation })),
            Err(errno) => { let _ = engine.release(&handle); Err(errno) }
        }
    }

    fn current(&self, adapter: &FuseVfsAdapter) -> Result<(), Errno> {
        if !Arc::ptr_eq(&self.engine, &adapter.engine) || !adapter.writeback_cache_enabled {
            return Err(Errno::EBADF);
        }
        let engine = self.engine.lock().map_err(|_| Errno::EIO)?;
        if engine.handle_incarnation(&self.handle)? != self.generation { return Err(Errno::EBADF); }
        Ok(())
    }
}

impl Drop for PageFill {
    fn drop(&mut self) {
        let Ok(engine) = self.engine.lock() else { return; };
        if engine.handle_incarnation(&self.handle) != Ok(self.generation) { return; }
        // RELEASE stays behind reads on that handle. The writer, not a
        // temporary page-fill open, owns the last orphan/flush decision.
        if engine.handle_incarnation(&self.writer.handle) == Ok(self.writer.generation) {
            let _ = engine.abandon_release(&self.handle);
        } else {
            let _ = engine.release(&self.handle);
        }
    }
}

enum Reader {
    Handle,
    OpeningPage,
    Page(PageFill),
}

// Use the original bounded request slot and the already charged result
// while a completed READ waits for automatic timestamp admission. There is
// no member port or unprotected inode pointer in a delivery continuation.
enum ReadWork {
    Posted(HostedRead),
    Deliver(tidefs_local_filesystem::HostedReadData),
    Projection(Image, ReadResultSpace),
}

impl ReadWork {
    fn readiness(&self) -> Option<BorrowedFd<'_>> {
        match self { Self::Posted(job) => job.readiness(), Self::Deliver(_) | Self::Projection(..) => None }
    }
}

struct Access<'a> {
    turn: tidefs_local_filesystem::HostedAccess<'a>,
    forced: bool,
}

impl<'a> Access<'a> {
    fn begin(owner: &'a SharedPoolDatasetOwner, adapter: &FuseVfsAdapter, ino: u64, enabled: bool)
        -> Result<Option<Self>, Errno>
    {
        if !enabled || !adapter.active_read_atime_policy() { return Ok(None); }
        let relative = adapter.timestamp_policy == TimestampPolicy::RelativeAtime;
        let forced = relative && adapter.has_relatime_read_atime_pending(ino);
        if relative && adapter.writeback_cache_enabled && !forced { return Ok(None); }
        let policy = if forced { TimestampPolicy::StrictAtime } else { adapter.timestamp_policy };
        let turn = owner.try_hosted_access(InodeId::new(ino), policy.to_engine())?;
        Ok(Some(Self { turn, forced }))
    }

    fn finish(self, adapter: &FuseVfsAdapter, ino: u64) {
        // Finish consumes the guard before adapter invalidation. Do not
        // turn a read timestamp into a setattr or consume a refused hint.
        if self.turn.finish() {
            if self.forced { adapter.take_relatime_read_atime_pending(ino); }
            adapter.invalidate_atime_caches_after_read(ino);
        }
    }
}

struct Read {
    unique: u64,
    binding: Binding,
    plan: FuseReadDispatchPlan,
    flags: Option<i32>,
    ctx: RequestCtx,
    atime: bool,
    reply: Option<ReplyData>,
    started: Instant,
    fill: Option<Fill>,
    work: Option<ReadWork>,
    guarded: bool,
    window: Option<Window>,
    reader: Reader,
    retry: Option<Instant>,
    _activity: PendingFixedRead,
    _timer: crate::observability::LatencyTimer<'static>,
}

impl Read {
    fn cancel(&mut self, errno: Errno) {
        if let Some(ReadWork::Posted(work)) = &mut self.work { work.cancel(); }
        self.fill = None;
        if let Some(reply) = self.reply.take() { reply.reply_errno(errno); }
    }

    fn expire(&mut self) {
        // Do not call collect: it can post a Window or a mirror mate,
        // replan through the guarded owner, or deliver a ready result.
        if let Some(mut window) = self.window.take() {
            if let Some(pending) = window.pending.as_mut() { drop(pending.poll()); }
        }
        if let Some(ReadWork::Posted(work)) = self.work.take() { work.expire(); }
        self.cancel(Errno::EIO);
    }

    fn collect(&mut self, owner: &SharedPoolDatasetOwner, host: &HostIo, adapter: &FuseVfsAdapter) -> bool {
        if self.reply.is_some() {
            match self.binding.current(adapter).and_then(|()| {
                match &self.reader {
                    Reader::Handle => (),
                    Reader::Page(page) => page.current(adapter)?,
                    Reader::OpeningPage => match PageFill::open(adapter, &self.binding, &self.ctx)? {
                        Some(page) => self.reader = Reader::Page(page),
                        None => { self.guarded = true; self.reader = Reader::Handle; }
                    },
                }
                Ok(())
            }) {
                Ok(()) => {}
                Err(Errno::EAGAIN) => { self.retry = Some(Instant::now() + RETRY); return false; }
                Err(errno) => self.cancel(errno),
            }
        }
        self.retry = None;
        let b = self.binding;
        let returned = matches!(self.work, Some(ReadWork::Projection(..)));
        if self.window.is_some() || returned {
            let posted = self.window.as_ref().is_some_and(|window| window.pending.is_some());
            if self.reply.is_none() && !posted { return true; }
            let access = if self.reply.is_some() {
                let begin = Access::begin(owner, adapter, b.ino, self.atime && (posted || returned));
                match begin.and_then(|access| {
                    if access.is_none() { owner.check_hosted_reply()?; }
                    Ok(access)
                }) {
                    Ok(access) => access,
                    Err(Errno::EBUSY) => {
                        // Release the port before waiting for a later
                        // timestamp cut. A parked mapping borrows a return
                        // credit, never an uncharged extra image.
                        if posted {
                            if let Some(credit) = host.reserve_read_result() {
                                match self.window.as_mut().expect("posted window").poll(host) {
                                    Ok(None) => return false,
                                    Err(errno) => { self.cancel(errno); return true; }
                                    Ok(Some(image)) => {
                                        self.window.take();
                                        self.work = Some(ReadWork::Projection(image, credit));
                                    }
                                }
                            }
                        }
                        self.retry = Some(Instant::now() + RETRY);
                        return false;
                    }
                    Err(errno) => {
                        self.cancel(errno);
                        return !posted;
                    }
                }
            } else { None };
            if let Some(ReadWork::Projection(image, _credit)) = &self.work {
                if let Some(access) = access { access.finish(adapter, b.ino); }
                if let Some(reply) = self.reply.take() { reply.data(image); }
                return true;
            }
            let window = self.window.as_mut().expect("live window");
            match window.poll(host) {
                Ok(None) => {
                    if window.pending.is_none() { self.retry = Some(Instant::now() + RETRY); }
                    return false;
                }
                Ok(Some(image)) => if let Some(reply) = self.reply.take() {
                    if let Some(access) = access { access.finish(adapter, b.ino); }
                    reply.data(&image);
                },
                Err(errno) => {
                    drop(access);
                    self.cancel(errno);
                }
            }
            return true;
        }
        if self.reply.is_none() && self.work.is_none() { return true; }
        let key = match &self.reader {
            Reader::Page(page) => (page.handle.fh_id.0, page.generation),
            Reader::OpeningPage | Reader::Handle => b.key(),
        };
        let outcome = if self.guarded {
            Ok(HostedReadPoll::Replan)
        } else if let Some(ReadWork::Posted(work)) = &mut self.work {
            work.collect(self.reply.as_ref().map(|_| key))
        } else if let Some(ReadWork::Deliver(data)) = self.work.take() {
            Ok(HostedReadPoll::Ready(data))
        } else {
            match owner.post_hosted_read(host, b.handle.inode_id, key, self.plan.offset, self.plan.size as usize) {
                Ok(HostedReadPost::Pending(posted)) => {
                    if posted.readiness().is_none() { self.retry = Some(Instant::now() + RETRY); }
                    self.work = Some(ReadWork::Posted(posted));
                    return false;
                }
                Ok(HostedReadPost::Ready(data)) => Ok(HostedReadPoll::Ready(data)),
                Ok(HostedReadPost::Overlay(loan)) => {
                    self.fill = None;
                    self.window = Some(Window { pending: None, loan: Some(Loan::Dirty(loan)) });
                    self.retry = Some(Instant::now());
                    return false;
                }
                Ok(HostedReadPost::Sparse(pending)) => {
                    self.fill = None;
                    self.window = Some(Window { pending: Some(pending), loan: None });
                    return false;
                }
                Ok(HostedReadPost::Busy) => Err(Errno::EAGAIN),
                Ok(HostedReadPost::Unsupported) => Ok(HostedReadPoll::Replan),
                Err(error) => Err(error),
            }
        };
        match outcome {
            Ok(HostedReadPoll::Pending) => {
                if self.work.as_ref().and_then(ReadWork::readiness).is_none() {
                    self.retry = Some(Instant::now() + RETRY);
                }
                return false;
            }
            Ok(HostedReadPoll::Replan) => {
                // No provider retains custody or supplied a partial result.
                // A verified manifest may name a representation requiring
                // the ordinary guarded reader. Never convert member errors.
                self.work.take();
                self.fill.take();
                if self.reply.is_none() { return true; }
                self.guarded = true;
                // A sampled idle bit cannot exclude a sibling's new cut.
                // Compatibility reads keep the same turn through fallback.
                let Some(_turn) = host.try_checkpoint() else {
                    self.retry = Some(Instant::now() + RETRY);
                    return false;
                };
                let reply = self.reply.take().expect("parked read");
                let data = if let Reader::Page(page) = &self.reader {
                    page.engine.lock().map_err(|_| Errno::EIO).and_then(|engine| {
                        engine.read_without_atime(&page.handle, self.plan.offset, self.plan.size, &self.ctx)
                    })
                } else {
                    adapter.dispatch_read_with_context(|| &self.ctx, b.ino, b.fh,
                        self.plan.offset as i64, self.plan.size, self.flags, Some(b.lock_owner), <[u8]>::to_vec)
                };
                match data {
                    Ok(bytes) => reply.data(&bytes),
                    Err(errno) => reply.reply_errno(errno),
                }
            }
            Ok(HostedReadPoll::Ready(data)) => {
                if self.reply.is_none() { return true; }
                if !data.cacheable() { self.fill = None; }
                if !data.bytes().is_empty() {
                    match Access::begin(owner, adapter, b.ino, self.atime) {
                        Ok(Some(access)) => access.finish(adapter, b.ino),
                        Ok(None) => (),
                        Err(Errno::EBUSY) => {
                            self.work = Some(ReadWork::Deliver(data));
                            self.retry = Some(Instant::now() + RETRY);
                            return false;
                        }
                        Err(errno) => { self.cancel(errno); return true; }
                    }
                    if let Some((ticket, plan, window)) = self.fill.take() {
                        FuseVfsAdapter::install_read_fill(ticket, plan, window, Some(data.visible_size()), data.bytes());
                    }
                }
                self.reply.take().expect("live read").data(data.bytes());
            }
            Ok(HostedReadPoll::Cancelled) => self.cancel(Errno::EINTR),
            Ok(HostedReadPoll::Stale) | Err(Errno::ESTALE | Errno::EAGAIN) if self.reply.is_some() => {
                // No partial result. Stale-view rejection consumes the old
                // result; it can never supply bytes to a later cache fill.
                self.work.take();
                self.fill.take();
                self.retry = Some(Instant::now() + RETRY);
                return false;
            }
            Ok(HostedReadPoll::Stale) => (),
            Err(errno) => self.cancel(errno),
        }
        true
    }
}

enum Input {
    Waiting(Image),
    Posted(Pending),
    Ready(WriteImage),
}

struct Write {
    offset: i64,
    flags: WriteDispatchFlags,
    requires_cut: bool,
    length: u64,
    reply: Option<ReplyWrite>,
    expected: [u8; 32],
    input: Option<Input>,
    prior: Option<Box<HostedClose>>,
    // Covers the exact image from capture through every ordering wait.
    // The dirty-buffer permit, if acquired, takes over at admission.
    _charge: ParkedImage,
}

impl Write {
    fn cancel(&mut self, errno: Errno) {
        if let Some(reply) = self.reply.take() { reply.reply_errno(errno); }
    }

    // This turn never observes the mutable inode. An out-of-order input
    // must release its worker even if the publisher or an older edit is
    // stalled. Its completion place was reserved before the copy.
    fn prepare(&mut self, host: &HostIo) -> Result<bool, Errno> {
        if matches!(self.input, Some(Input::Ready(_))) { return Ok(true); }
        if matches!(self.input, Some(Input::Waiting(_))) {
            if self.reply.is_none() { return Ok(true); }
            let Some(slot) = host.reserve(Lane::WriteInput).map_err(|_| Errno::EIO)? else { return Ok(false); };
            let Some(Input::Waiting(image)) = self.input.take() else { unreachable!() };
            self.input = Some(Input::Posted(slot.prepare_image(image).map_err(|_| Errno::EIO)?));
            return Ok(false);
        }
        let Some(Input::Posted(work)) = &mut self.input else { return Err(Errno::EIO); };
        let prepared = match work.poll() {
            Ok(None) => return Ok(false),
            Ok(Some(Completion::Prepared(input))) if input.digest() == self.expected => input,
            _ => return Err(Errno::EIO),
        };
        self.input.take();
        if self.reply.is_some() {
            let image = match host.retain_input(prepared) {
                Ok(loan) => WriteImage::new(loan),
                Err(mapping) => WriteImage::new(mapping),
            };
            self.input = Some(Input::Ready(image));
        }
        Ok(true)
    }

    fn apply(&self, adapter: &FuseVfsAdapter, target: Target, ctx: &RequestCtx) -> Result<WriteCompletion, Errno> {
        let Some(Input::Ready(image)) = &self.input else { return Err(Errno::EIO); };
        // Placement, append and killpriv decisions belong to the live VFS,
        // never the worker. Dirty extents may retain the same allocation.
        adapter.dispatch_write_input(ctx, target.ino(), target.fh(), self.offset,
            WriteInput::Shared(image), self.flags)
    }
}

enum Seal {
    Start,
    Blocked,
    Posted(Box<HostedClose>),
    Guarded,
    Joined(FlushEffect),
    Failed(Errno),
}

impl Seal {
    fn advance(&mut self, owner: &SharedPoolDatasetOwner, adapter: &FuseVfsAdapter,
        b: Binding, expired: bool, retry: &mut Option<Instant>) -> Result<bool, Errno>
    {
        if let Self::Failed(errno) = self { return Err(*errno); }
        if expired {
            // Lost provider custody fences the import before replying.
            *self = Self::Guarded;
            return Err(Errno::EIO);
        }
        let live = b.current(adapter);
        if live == Err(Errno::EAGAIN) {
            *retry = Some(Instant::now() + RETRY);
            return Ok(false);
        }
        match self {
            Self::Start | Self::Blocked => {
                live?;
                if matches!(self, Self::Blocked) && owner.host_io().is_some_and(|host| {
                    !host.lost() && (host.installing() || host.checkpoint_active() || host.refill_requested() || host.commit_requested())
                }) {
                    // Do not repeatedly encode and drop the same paid image
                    // while waiting for an earlier selector on another mount.
                    *retry = Some(Instant::now() + RETRY);
                    return Ok(false);
                }
                if adapter.read_only { *self = Self::Guarded; return Ok(true); }
                match owner.post_hosted_close(b.handle.inode_id) {
                    Ok(HostedClosePost::Posted(work)) => { *self = Self::Posted(work); Ok(false) }
                    Ok(HostedClosePost::Clean) => { *self = Self::Joined(FlushEffect::Unchanged); Ok(true) }
                    Ok(HostedClosePost::WaitForPublication) => {
                        *self = Self::Blocked;
                        *retry = Some(Instant::now() + RETRY);
                        Ok(false)
                    }
                    Ok(HostedClosePost::Unsupported) => { *self = Self::Guarded; Ok(true) }
                    Ok(HostedClosePost::Busy) => {
                        *retry = Some(Instant::now() + RETRY);
                        Ok(false)
                    }
                    Err(errno) => Err(errno),
                }
            }
            Self::Posted(work) => match owner.collect_hosted_close(work, live.is_ok()) {
                Ok(HostedClosePoll::Pending) => Ok(false),
                Ok(HostedClosePoll::Retry) => {
                    *self = Self::Blocked;
                    *retry = Some(Instant::now() + RETRY);
                    Ok(false)
                }
                Ok(HostedClosePoll::Unsupported) => { *self = Self::Guarded; live.map(|()| true) }
                Ok(HostedClosePoll::Ready(effect)) => { *self = Self::Joined(effect); Ok(true) }
                Ok(HostedClosePoll::Busy) => {
                    *retry = Some(Instant::now() + RETRY);
                    Ok(false)
                }
                Err(errno) => Err(errno),
            },
            Self::Guarded | Self::Joined(_) => live.map(|()| true),
            Self::Failed(errno) => Err(*errno),
        }
    }
}

enum SyncReply {
    File(ReplyEmpty),
    Write { reply: ReplyWrite, written: u32 },
}

impl SyncReply {
    fn complete(self, adapter: &FuseVfsAdapter, ino: u64, elapsed: Duration, result: Result<(), Errno>) {
        match self {
            Self::File(reply) => reply_empty_ok_or_errno(reply, result),
            Self::Write { reply, written } => {
                crate::observability::HIST_WRITE.record(elapsed);
                match result {
                    Ok(()) => {
                        if written > 0 { adapter.mark_relatime_read_atime_pending_after_write(ino); }
                        reply.written(written);
                    }
                    Err(errno) => {
                        crate::observability::FuseErrorCode::from_errno(errno, "write", ino).emit();
                        reply.reply_errno(errno);
                    }
                }
            }
        }
    }
}

/// Keep the same captured cache boundary and final reply across both
/// seals, including a synchronous write that already changed the inode.
struct FileBarrier {
    datasync: bool,
    sibling_declined: bool,
    seal: Seal,
    dirty: Option<FileSyncDirtyBoundary>,
    checkpoint: Option<HostedSync>,
    reply: Option<SyncReply>,
}

impl FileBarrier {
    fn new(datasync: bool, reply: SyncReply) -> Self {
        Self { datasync, sibling_declined: false, seal: Seal::Start, dirty: None,
            checkpoint: None, reply: Some(reply) }
    }

    fn post(&mut self, owner: &SharedPoolDatasetOwner, host: &HostIo, adapter: &FuseVfsAdapter,
        b: Binding, ctx: &RequestCtx) -> Result<HostedStep<HostedSync>, Errno>
    {
        // A read-only carrier on a writable import still has to validate
        // the handle and session fence, but owns no dirty projection.
        if adapter.read_only {
            adapter.dispatch_fsync_file(ctx, b.ino, b.fh, self.datasync)?;
            return Ok(HostedStep::Complete);
        }
        let Some(turn) = host.try_checkpoint() else {
            if self.sibling_declined || self.datasync || self.dirty.is_none()
                || !matches!(self.seal, Seal::Joined(_)) || !host.installing() || host.checkpoint_active()
            { return Ok(HostedStep::Busy); }
            // No general flush under a sibling cut: this route requires a
            // local, already materialized handle with no block mirror.
            let _guard = adapter.write_cache_reconciliation.lock(b.ino);
            let local = adapter.engine.lock().unwrap().local_file_barrier(&b.handle)?;
            if local && adapter.block_volume.lock().is_ok_and(|volume| volume.is_none()) {
                if let Some(step) = owner.post_sibling_file_sync(b.handle.inode_id)? { return Ok(step); }
            }
            self.sibling_declined = true;
            return Ok(HostedStep::Busy);
        };
        let snapshot = self.dirty.as_ref().ok_or(Errno::EIO)?;
        let _guard = adapter.write_cache_reconciliation.lock(b.ino);
        let local = adapter.engine.lock().unwrap().local_file_barrier(&b.handle)?;
        if !local {
            adapter.sync_file_boundary(ctx, &b.handle, self.datasync,
                self.dirty.take().expect("captured file projection"))?;
            return Ok(HostedStep::Complete);
        }
        adapter.prepare_file_sync_barrier(ctx, &b.handle, snapshot)?;
        owner.post_file_sync(b.handle.inode_id, self.datasync, turn)
    }

    // Only propose a checkpoint. Do not enter the ordinary seal path,
    // even on refusal: the earlier FLUSH still owns its member transfer.
    fn before_install(&mut self, owner: &SharedPoolDatasetOwner, adapter: &FuseVfsAdapter,
        b: Binding, held: InodeId) -> Result<Option<HostedStep<HostedSync>>, Errno>
    {
        if adapter.read_only { return Ok(None); }
        match b.current(adapter) {
            Err(Errno::EAGAIN) => return Ok(Some(HostedStep::Busy)),
            result => result?,
        }
        let _guard = adapter.write_cache_reconciliation.lock(b.ino);
        if !adapter.engine.lock().unwrap().local_file_barrier(&b.handle)?
            || adapter.block_volume.lock().map_err(|_| Errno::EIO)?.is_some()
        { return Ok(None); }
        // The guard covers both issue and capture. Issuing cannot join or
        // reply. Do not start adapter writeback on a clean refusal or Busy.
        let step = owner.post_before_file_close(b.handle.inode_id, held);
        if matches!(step, Ok(Some(HostedStep::Pending(_))) | Err(_)) {
            self.dirty = Some(adapter.capture_file_sync_dirty(b.handle.inode_id));
        }
        step
    }

    fn seal_file(&mut self, owner: &SharedPoolDatasetOwner, adapter: &FuseVfsAdapter,
        b: Binding, expired: bool, retry: &mut Option<Instant>) -> Result<bool, Errno>
    {
        if !adapter.read_only && self.dirty.is_none() {
            let _guard = adapter.write_cache_reconciliation.lock(b.ino);
            self.dirty = Some(adapter.capture_file_sync_dirty(b.handle.inode_id));
        }
        self.seal.advance(owner, adapter, b, expired, retry).map_err(crate::fuse_flush_fsync::flush_errno)
    }

    fn advance(&mut self, owner: &SharedPoolDatasetOwner, host: &HostIo, adapter: &FuseVfsAdapter,
        b: Binding, ctx: &RequestCtx, expired: bool, retry: &mut Option<Instant>) -> Result<bool, Errno>
    {
        if let Some(work) = &mut self.checkpoint {
            if expired {
                self.checkpoint.take();
                return Err(Errno::EIO);
            }
            match work.collect()? {
                HostedStep::Pending(()) => return Ok(false),
                HostedStep::Complete => return b.current(adapter).map(|()| true),
                HostedStep::Busy => (),
            }
        } else {
            if !self.seal_file(owner, adapter, b, expired, retry)? {
                return Ok(false);
            }
            match self.post(owner, host, adapter, b, ctx)? {
                HostedStep::Complete => return Ok(true),
                HostedStep::Pending(work) => { self.checkpoint = Some(work); return Ok(false); }
                HostedStep::Busy => (),
            }
        }
        *retry = Some(Instant::now() + RETRY);
        Ok(false)
    }

    fn finish(&mut self, adapter: &FuseVfsAdapter, ino: u64, elapsed: Duration, result: Result<(), Errno>) {
        let result = if let Some(snapshot) = self.dirty.take() {
            let _guard = adapter.write_cache_reconciliation.lock(ino);
            adapter.finish_file_sync_dirty(snapshot, self.datasync, result)
        } else { result };
        if self.datasync { crate::observability::HIST_FDATASYNC.record(elapsed); }
        else { crate::observability::HIST_FSYNC.record(elapsed); }
        self.reply.take().expect("owned barrier reply").complete(adapter, ino, elapsed, result);
    }
}

enum EditKind {
    Write(Write),
    Flush { seal: Seal, reply: Option<ReplyEmpty> },
    TemporaryFlush { lock_owner: u64, reply: Option<ReplyEmpty> },
    Sync(FileBarrier),
    Release { flags: u32, lock_owner: Option<u64>, flush: bool, reply: Option<ReplyEmpty> },
}

struct Edit {
    unique: u64,
    target: Target,
    ctx: RequestCtx,
    started: Instant,
    retry: Option<Instant>,
    kind: EditKind,
    // Queue age is measured from `started`. A returned immutable body
    // still owes a distinct, bounded turn to publish it.
    reaped_at: Option<Instant>,
}

impl Edit {
    fn deadline(&self) -> Instant { self.reaped_at.unwrap_or(self.started) + DEADLINE }

    fn install_readiness(&self) -> Option<BorrowedFd<'_>> {
        match &self.kind {
            EditKind::Flush { seal: Seal::Posted(job), .. }
            | EditKind::Sync(FileBarrier { seal: Seal::Posted(job), .. }) => job.install_readiness(),
            _ => None,
        }
    }

    // Releasing an independent WRITE port neither orders nor completes the
    // caller. A mismatched terminal or missing custody at the deadline
    // instead fences the import via the still-armed body.
    fn reap_install(&mut self, now: Instant) {
        let expired = now >= self.deadline();
        let seal = match &mut self.kind {
            EditKind::Flush { seal, .. } | EditKind::Sync(FileBarrier { seal, .. }) => seal,
            _ => return,
        };
        let Seal::Posted(job) = seal else { return; };
        if job.install_readiness().is_none() { return; }
        match job.reap_install() {
            Ok(true) => {
                self.reaped_at.get_or_insert(now);
                self.retry = None;
            }
            Ok(false) if !expired => (),
            _ => *seal = Seal::Failed(Errno::EIO),
        }
    }

    fn preparing(&self) -> bool {
        matches!(&self.kind, EditKind::Write(write) if write.prior.is_some() || write.reply.is_none()
            || !matches!(write.input, Some(Input::Ready(_))))
    }

    fn source(&self) -> Option<BorrowedFd<'_>> {
        match &self.kind {
            EditKind::Write(Write { input: Some(Input::Posted(work)), .. }) => Some(work.readiness()),
            EditKind::Write(Write { prior: Some(work), .. }) => work.readiness(),
            EditKind::Sync(FileBarrier { checkpoint: Some(work), .. }) => work.readiness(),
            EditKind::Flush { seal: Seal::Posted(work), .. } |
            EditKind::Sync(FileBarrier { seal: Seal::Posted(work), .. }) => work.readiness(),
            _ => None,
        }
    }

    fn interrupt(&mut self) {
        // Only preparation can be withdrawn without losing an obligation.
        // FLUSH/FSYNC still owe a terminal status and RELEASE its cleanup.
        if let EditKind::Write(job) = &mut self.kind { job.cancel(Errno::EINTR); }
    }

    fn settle_close(adapter: &FuseVfsAdapter, b: Binding, ctx: &RequestCtx,
        effect: Result<FlushEffect, Errno>) -> Result<(), Errno>
    {
        let guard = adapter.write_cache_reconciliation.lock(b.ino);
        adapter.finish_flush(ctx, b.ino, &b.handle, b.lock_owner,
            effect.map_err(crate::fuse_flush_fsync::flush_errno), Ok(()), guard)
    }

    fn advance(&mut self, owner: &SharedPoolDatasetOwner, host: &HostIo,
        adapter: &mut FuseVfsAdapter, shutdown: bool, ordered: bool) -> bool
    {
        let target = self.target;
        self.retry = None;
        let expired = shutdown || host.lost() || Instant::now() >= self.deadline();
        match &mut self.kind {
            EditKind::Write(write) => {
                if expired {
                    // Never admit the edit after expiry. An INPUT status
                    // can already be waiting when the receiver wakes. Reap
                    // only this offer; dropping an unreturned offer still
                    // fences the registration before any reuse.
                    if let Some(Input::Posted(mut work)) = write.input.take() {
                        let _ = work.poll();
                    }
                    write.cancel(Errno::EIO);
                    return true;
                }
                match write.prepare(host) {
                    Ok(false) => {
                        if matches!(write.input, Some(Input::Waiting(_))) {
                            self.retry = Some(Instant::now() + RETRY);
                        }
                        return false;
                    }
                    Err(errno) => write.cancel(errno),
                    Ok(true) => {}
                }
                // Never re-enter the semantic WRITE while driving an
                // earlier pressure cut, or drop that cut on INTERRUPT.
                if write.prior.is_some() || (ordered && write.reply.is_some() && !host.commit_requested()) {
                    match owner.drive_unattended_close(&mut write.prior) {
                        Ok(HostedStep::Complete) => (),
                        Ok(HostedStep::Busy) => {
                            self.retry = Some(Instant::now() + RETRY);
                            return false;
                        }
                        Ok(HostedStep::Pending(())) => return false,
                        Err(errno) => { write.cancel(errno); return true; }
                    }
                }
                if write.reply.is_none() { return true; }
                if !ordered { return false; }
                match target.current(adapter, &self.ctx) {
                    Ok(()) => {}
                    Err(Errno::EAGAIN) => {
                        self.retry = Some(Instant::now() + RETRY);
                        return false;
                    }
                    Err(errno) => { write.cancel(errno); return true; }
                }
                if host.commit_requested() {
                    self.retry = Some(Instant::now() + RETRY);
                    return false;
                }
                if (host.installing() || host.checkpoint_active()) && !write.requires_cut {
                    let append = write.flags.write & FUSE_WRITE_CACHE == 0
                        && (write.flags.request_open | target.flags()) & libc::O_APPEND as u32 != 0;
                    match owner.hosted_growth_ready(InodeId::new(target.ino()), write.offset.max(0) as u64, append, write.length) {
                        Ok(true) => {}
                        Ok(false) => {
                            self.retry = Some(Instant::now() + RETRY);
                            return false;
                        }
                        Err(errno) => { write.cancel(errno); return true; }
                    }
                }
                let _turn = if write.requires_cut && write.reply.is_some() {
                    let Some(turn) = host.try_checkpoint() else {
                        self.retry = Some(Instant::now() + RETRY);
                        return false;
                    };
                    Some(turn)
                } else { None };
                match write.apply(adapter, target, &self.ctx) {
                    Ok(WriteCompletion::Written(n)) => if let Some(reply) = write.reply.take() { reply.written(n); },
                    Ok(WriteCompletion::Barrier { written, datasync }) => {
                        let reply = write.reply.take().expect("accepted synchronous write");
                        self.kind = EditKind::Sync(FileBarrier::new(datasync, SyncReply::Write { reply, written }));
                        // Release the admission turn before trying to post
                        // the body. Never redo a successful semantic write.
                        return false;
                    }
                    Err(errno) => {
                        crate::observability::FuseErrorCode::from_errno(errno, "write", target.ino()).emit();
                        write.cancel(errno);
                    }
                }
                crate::observability::HIST_WRITE.record(self.started.elapsed());
            }
            EditKind::TemporaryFlush { lock_owner, reply } => {
                let result = if expired { Err(Errno::EIO) } else {
                    let Some(_turn) = host.try_checkpoint() else {
                        self.retry = Some(Instant::now() + RETRY);
                        return false;
                    };
                    // The adapter opens, flushes and releases the temporary
                    // handle as one guarded operation. Never expose the
                    // guessed fh as a pinnable engine handle.
                    target.current(adapter, &self.ctx).and_then(|_| {
                        adapter.dispatch_flush(&self.ctx, target.ino(), target.fh(), *lock_owner)
                    })
                };
                reply_empty_ok_or_errno(reply.take().expect("owned writeback FLUSH"), result);
            }
            EditKind::Flush { seal, reply } => {
                let b = target.handle();
                let result = match seal.advance(owner, adapter, b, expired, &mut self.retry) {
                    Ok(false) => return false,
                    Err(errno) => Self::settle_close(adapter, b, &self.ctx, Err(errno)),
                    Ok(true) => match seal {
                        Seal::Joined(effect) => Self::settle_close(adapter, b, &self.ctx, Ok(*effect)),
                        Seal::Guarded if adapter.read_only => adapter.dispatch_flush(&self.ctx, b.ino, b.fh, b.lock_owner),
                        Seal::Guarded => {
                            let Some(_turn) = host.try_checkpoint() else {
                                self.retry = Some(Instant::now() + RETRY);
                                return false;
                            };
                            adapter.dispatch_flush(&self.ctx, b.ino, b.fh, b.lock_owner)
                        }
                        _ => unreachable!("terminal seal"),
                    },
                };
                crate::observability::HIST_FLUSH.record(self.started.elapsed());
                if let Err(errno) = result { crate::observability::FuseErrorCode::from_errno(errno, "flush", b.ino).emit(); }
                reply_empty_ok_or_errno(reply.take().expect("owned FLUSH"), result);
            }
            EditKind::Sync(barrier) => {
                let b = target.handle();
                if !ordered {
                    // The preceding cut on this very receiver cannot join
                    // in the middle of this call. Do not enter post(),
                    // acknowledge the sync or consume its dirty boundary.
                    if let Err(errno) = barrier.seal_file(owner, adapter, b, expired, &mut self.retry) {
                        barrier.seal = Seal::Failed(errno);
                    }
                    return false;
                }
                let result = match barrier.advance(owner, host, adapter, b, &self.ctx, expired, &mut self.retry) {
                    Ok(false) => return false,
                    Ok(true) => Ok(()),
                    Err(errno) => Err(errno),
                };
                barrier.finish(adapter, b.ino, self.started.elapsed(), result);
            }
            EditKind::Release { flags, lock_owner, flush, reply } => {
                // Validate before consuming either table entry. A failed
                // close still owes handle/lock cleanup but confers no right
                // to retry a write, even on the last unlink.
                let linked = match target.retire_linked(adapter, &self.ctx, *flags,
                    !expired && !adapter.read_only && !*flush, expired || adapter.read_only,
                ) {
                    Ok(linked) => linked,
                    Err(errno) => {
                        reply_empty_ok_or_errno(reply.take().expect("owned RELEASE"), Err(errno));
                        return true;
                    }
                };
                let mut turn = None;
                let duty = if linked {
                    ReleaseDuty::Linked
                } else if expired || host.lost() || self.started.elapsed() >= DEADLINE {
                    ReleaseDuty::Expired
                } else if adapter.read_only {
                    ReleaseDuty::ReadOnly
                } else {
                    turn = host.try_checkpoint();
                    if turn.is_none() {
                        self.retry = Some(Instant::now() + RETRY);
                        return false;
                    }
                    if host.lost() || self.started.elapsed() >= DEADLINE {
                        ReleaseDuty::Expired
                    } else {
                        ReleaseDuty::Normal
                    }
                };
                let result = adapter.release_with_duty(target.ino(), target.fh(), *flags, *lock_owner, *flush, duty);
                drop(turn);
                reply_empty_ok_or_errno(reply.take().expect("owned RELEASE"), result);
            }
        }
        true
    }
}

use tidefs_local_filesystem::HostedMetadata;

enum Boundary {
    Metadata(Arc<HostedMetadata>),
    Rename(Arc<tidefs_vfs_engine::LocalRename>),
    Directory { ino: u64, fh: u64, datasync: bool, ctx: RequestCtx },
    ReleaseDirectory { fh: u64 },
    Filesystem(RequestCtx),
}

// Keep only the front cut's projection. A directory cannot be released
// before its validated barrier. SYNCFS captures the mount-wide dirty set,
// not all future writers. The engine independently protects the selected
// candidate and its rollback base, which can include additional inodes.
enum Projection {
    Directory(FileSyncDirtyBoundary),
    Mount(MountSyncDirtyBoundary),
}

impl Projection {
    fn covers(&self, ino: u64) -> bool {
        match self {
            Self::Directory(dirty) => dirty.inode.get() == ino,
            Self::Mount(dirty) => dirty.inodes.contains(&ino),
        }
    }

    fn finish(self, adapter: &FuseVfsAdapter, result: Result<(), Errno>) -> Result<(), Errno> {
        match self {
            Self::Directory(dirty) => {
                let _guard = adapter.write_cache_reconciliation.lock(dirty.inode.get());
                adapter.finish_directory_dirty(dirty, result)
            }
            Self::Mount(dirty) => {
                let _guards = adapter.write_cache_reconciliation.lock_all();
                adapter.finish_mount_dirty(dirty, result)
            }
        }
    }
}

enum CutReply {
    Empty(ReplyEmpty),
    Create(ReplyCreate),
    Attributes(ReplyAttr),
}

impl CutReply {
    fn error(self, errno: Errno) {
        match self {
            Self::Empty(reply) => reply.reply_errno(errno),
            Self::Create(reply) => reply.reply_errno(errno),
            Self::Attributes(reply) => reply.reply_errno(errno),
        }
    }
}

// Count only outstanding edits at ingress. Removing a younger completion
// never pays off the cut. Only one projection and checkpoint can be live.
struct Cut {
    unique: u64,
    before: usize,
    boundary: Boundary,
    reply: CutReply,
    started: Instant,
    retry: Option<Instant>,
}

#[derive(Default)]
struct CutProgress {
    projection: Option<Projection>,
    checkpoint: Option<HostedSync>,
}

impl CutProgress {
    fn advance(&mut self, boundary: &Boundary, owner: &SharedPoolDatasetOwner,
        host: &HostIo, adapter: &mut FuseVfsAdapter, expired: bool, reserved: Option<CheckpointTurn>,
    ) -> Result<HostedStep, Errno> {
        if let Boundary::ReleaseDirectory { fh } = boundary {
            let _turn = if adapter.read_only { None } else { host.try_checkpoint() };
            if !adapter.read_only && !expired && _turn.is_none() { return Ok(HostedStep::Busy); }
            return adapter.dispatch_releasedir(*fh).map(|()| HostedStep::Complete);
        }
        if expired { self.checkpoint.take(); return Err(Errno::EIO); }
        if let Some(work) = &mut self.checkpoint { return work.collect(); }
        if adapter.read_only {
            return match boundary {
                Boundary::Directory { ino, fh, datasync, ctx } => adapter.dispatch_fsyncdir(ctx, *ino, *fh, *datasync),
                Boundary::Filesystem(ctx) => adapter.dispatch_syncfs(ctx),
                Boundary::Rename(_) | Boundary::Metadata(_) => Err(Errno::EROFS),
                Boundary::ReleaseDirectory { .. } => unreachable!(),
            }.map(|()| HostedStep::Complete);
        }
        // The first attempt inherits preflight custody. A drain or an
        // owner-lock miss may yield it; later attempts must buy a new turn.
        let Some(turn) = reserved.or_else(|| host.try_checkpoint()) else { return Ok(HostedStep::Busy); };
        if matches!(boundary, Boundary::Rename(_) | Boundary::Metadata(_)) {
            let post = match boundary {
                Boundary::Rename(edit) => owner.post_rename(Arc::clone(edit), turn)?,
                Boundary::Metadata(edit) => owner.post_metadata(Arc::clone(edit), turn)?,
                _ => unreachable!(),
            };
            return match post {
                HostedStep::Pending(work) => {
                    self.checkpoint = Some(work);
                    Ok(HostedStep::Pending(()))
                }
                HostedStep::Busy => Ok(HostedStep::Busy),
                HostedStep::Complete => Ok(HostedStep::Complete),
            };
        }
        if self.projection.is_none() {
            let projection = match boundary {
                Boundary::Directory { ino, fh, datasync, ctx } => {
                    let handle = {
                        let engine = adapter.engine.lock().unwrap();
                        let handle = adapter.resolve_dir_handle(*ino, *fh, ctx, &**engine)?;
                        engine.local_namespace_barrier(Some(&handle))?.then_some(handle)
                    };
                    let Some(handle) = handle else {
                        return adapter.dispatch_fsyncdir(ctx, *ino, *fh, *datasync).map(|()| HostedStep::Complete);
                    };
                    let _guard = adapter.write_cache_reconciliation.lock(handle.inode_id.get());
                    Projection::Directory(adapter.capture_file_sync_dirty(handle.inode_id))
                }
                Boundary::Filesystem(ctx) => {
                    // A block-volume mirror is itself a prerequisite and
                    // remains part of that carrier's complete operation.
                    let local = adapter.block_volume.lock().map_err(|_| Errno::EIO)?.is_none();
                    if !local || !adapter.engine.lock().unwrap().local_namespace_barrier(None)? {
                        return adapter.dispatch_syncfs(ctx).map(|()| HostedStep::Complete);
                    }
                    let _guards = adapter.write_cache_reconciliation.lock_all();
                    Projection::Mount(adapter.capture_mount_dirty())
                }
                Boundary::Rename(_) | Boundary::Metadata(_) | Boundary::ReleaseDirectory { .. } => unreachable!(),
            };
            self.projection = Some(projection);
        }
        let directory = match self.projection.as_ref().expect("captured namespace cut") {
            Projection::Directory(dirty) => Some(dirty.inode),
            Projection::Mount(_) => None,
        };
        match owner.post_namespace_sync(directory, turn)? {
            HostedStep::Pending(work) => {
                self.checkpoint = Some(work);
                Ok(HostedStep::Pending(()))
            }
            HostedStep::Busy => Ok(HostedStep::Busy),
            HostedStep::Complete => Ok(HostedStep::Complete),
        }
    }
}

// This slot belongs to the one native callback being dispatched. Both
// resources are linear; neither belongs to a waiting raw request.
enum Incoming {
    Write(ParkedImage),
    Mutation(CheckpointTurn),
}

pub(super) struct Requests {
    owner: SharedPoolDatasetOwner,
    host: HostIo,
    reads: Vec<Read>,
    edits: Vec<Edit>,
    cuts: std::collections::VecDeque<Cut>,
    progress: CutProgress,
    incoming: Option<Incoming>,
}

impl Requests {
    pub(super) fn for_owner(owner: &SharedPoolDatasetOwner) -> Option<Self> {
        Some(Self { owner: owner.clone(), host: owner.host_io()?.clone(),
            reads: Vec::new(), edits: Vec::new(), cuts: Default::default(), progress: CutProgress::default(), incoming: None })
    }

    pub(super) fn ready(&self, queue: fuser::NativeQueue) -> bool {
        let edit = self.edits.len() + self.cuts.len() < SLOTS;
        match queue {
            fuser::NativeQueue::Read => self.reads.len() < SLOTS,
            fuser::NativeQueue::Write => edit && (self.host.lost() || self.host.ingress_available()),
            fuser::NativeQueue::Edit | fuser::NativeQueue::Mutation => edit,
        }
    }

    pub(super) fn reserve(&mut self, queue: fuser::NativeQueue, writable: bool) -> bool {
        use fuser::NativeQueue;
        debug_assert!(self.incoming.is_none());
        self.incoming = match queue {
            NativeQueue::Write => self.host.park_image().map(Incoming::Write),
            NativeQueue::Mutation if writable => self.host.try_checkpoint().map(Incoming::Mutation),
            _ => return true,
        };
        // A fenced import must still deliver its error and permit teardown.
        self.incoming.is_some() || self.host.lost()
    }

    pub(super) fn finish_dispatch(&mut self) { self.incoming.take(); }

    pub(super) fn defer_mutations(&self, read_only: bool) -> bool {
        !self.host.lost() && (!self.edits.is_empty() || !self.cuts.is_empty() || (!read_only
            && (self.host.checkpoint_active() || self.host.installing() || self.host.refill_requested() || self.host.commit_requested())))
    }

    pub(super) fn reading(&self, fh: u64) -> bool {
        self.reads.iter().any(|read| read.binding.fh == fh)
    }

    fn ordered(&self, index: usize) -> bool {
        let job = &self.edits[index];
        if self.edits[..index].iter().any(|prior| prior.target.ino() == job.target.ino()) { return false; }
        if self.cuts.iter().any(|cut| index >= cut.before && match &cut.boundary {
            Boundary::Rename(edit) => edit.source.inode_id.get() == job.target.ino()
                || edit.target.is_some_and(|row| row.inode_id.get() == job.target.ino()),
            Boundary::Metadata(edit) => edit.affects(job.target.ino()),
            _ => false,
        }) { return false; }
        if matches!(job.kind, EditKind::Write(Write { requires_cut: false, .. })) {
            let inode = InodeId::new(job.target.ino());
            return !self.progress.projection.as_ref().is_some_and(|cut| cut.covers(job.target.ino()))
                && !self.progress.checkpoint.as_ref().is_some_and(|work| work.draining(inode))
                // A disjoint file sync may already be draining this
                // inode's *older* dirty bytes, even from a later slot.
                && !self.edits.iter().any(|edit| {
                    matches!(&edit.kind, EditKind::Sync(FileBarrier { checkpoint: Some(work), .. }) if work.draining(inode))
                });
        }
        // A successor close can transfer a disjoint immutable body while
        // the first selector owns the barrier. Never let a younger close
        // get ahead of an unsealed cut or its own inode. Only the owner
        // can authorize this transfer; dependent and guarded paths park.
        if matches!(job.kind, EditKind::Flush { .. }) && self.host.checkpoint_active() {
            let behind = self.cuts.iter().filter(|cut| index >= cut.before).count();
            if behind > 1 || (behind == 1 && !self.progress.checkpoint.as_ref().is_some_and(HostedSync::selecting)) {
                return false;
            }
            return self.edits[..index].iter().all(|prior| match &prior.kind {
                EditKind::Sync(FileBarrier { checkpoint, .. }) => checkpoint.as_ref().is_some_and(HostedSync::selecting),
                _ => true,
            });
        }
        if self.cuts.front().is_some_and(|cut| index >= cut.before) { return false; }
        if matches!(job.kind, EditKind::Sync(_)) {
            // Only the owner can issue a cut before a posted FLUSH. Once
            // issued, its collector must keep running even if the earlier
            // WRITE completes and can no longer be polled for readiness.
            if matches!(&job.kind, EditKind::Sync(FileBarrier { checkpoint: Some(_), .. })) { return true; }
            // These writes have not been accepted by the filesystem.
            // Synchronous/direct/writeback requests do not qualify. The
            // inode and namespace guards above also apply to this cut.
            // Accepted bytes are still ordered by the owner's dependency
            // set, not by whether their FUSE reply has been consumed.
            return self.edits[..index].iter().all(|edit| {
                matches!(edit.kind, EditKind::Write(Write { requires_cut: false, .. }))
            });
        }
        if self.edits[..index].iter().any(|prior| matches!(prior.kind, EditKind::Sync(_))) { return false; }
        !matches!(job.kind, EditKind::Release { .. }) || !self.reading(job.target.fh())
    }

    fn prior_install(&self, index: usize) -> Option<InodeId> {
        let [first] = &self.edits[..index] else { return None; };
        let job = &self.edits[index];
        if first.target.ino() == job.target.ino() || self.cuts.front().is_some_and(|cut| index >= cut.before)
            || !matches!(first.kind, EditKind::Flush { .. }) || first.install_readiness().is_none()
            || !matches!(&job.kind, EditKind::Sync(FileBarrier {
                datasync: false, sibling_declined: false, checkpoint: None, dirty: None,
                reply: Some(SyncReply::File(_)), seal: Seal::Start,
            })) { return None; }
        Some(InodeId::new(first.target.ino()))
    }

    fn advance_edit(&mut self, adapter: &mut FuseVfsAdapter, index: usize, collecting: bool) -> bool {
        let ordered = self.ordered(index);
        if ordered || (collecting && self.edits[index].preparing()) || self.can_preseal(index) {
            return self.edits[index].advance(&self.owner, &self.host, adapter, false, ordered);
        }
        let Some(held) = self.prior_install(index) else { return false; };
        let job = &mut self.edits[index];
        let expired = self.host.lost() || Instant::now() >= job.deadline();
        let EditKind::Sync(barrier) = &mut job.kind else { unreachable!() };
        job.retry = None;
        let step = if expired { Err(Errno::EIO) } else {
            barrier.before_install(&self.owner, adapter, job.target.handle(), held)
        };
        match step {
            Ok(Some(HostedStep::Pending(work))) => barrier.checkpoint = Some(work),
            Ok(Some(HostedStep::Busy)) => job.retry = Some(Instant::now() + RETRY),
            Ok(None) => barrier.sibling_declined = true,
            Ok(Some(HostedStep::Complete)) => unreachable!("ready prefix requires both barriers"),
            Err(errno) => {
                barrier.finish(adapter, job.target.ino(), job.started.elapsed(), Err(errno));
                return true;
            }
        }
        false
    }

    // A direct FSYNC/FDATASYNC can fund the same install as FLUSH, but
    // only across a *single* already-frozen local predecessor. Removing
    // that predecessor makes this request ordered even if the global
    // checkpoint bit changes. Never stack speculative file barriers.
    fn can_preseal(&self, index: usize) -> bool {
        let job = &self.edits[index];
        if !matches!(&job.kind, EditKind::Sync(FileBarrier {
            seal: Seal::Start | Seal::Posted(_), checkpoint: None, reply: Some(SyncReply::File(_)), ..
        })) || !self.host.checkpoint_active() { return false; }
        let mut earlier = self.cuts.iter().take_while(|cut| index >= cut.before);
        if let Some(cut) = earlier.next() {
            return index == 0 && earlier.next().is_none()
                && !matches!(&cut.boundary, Boundary::Rename(_) | Boundary::Metadata(_))
                && self.progress.checkpoint.as_ref().is_some_and(HostedSync::selecting);
        }
        let [prior] = &self.edits[..index] else { return false; };
        prior.target.ino() != job.target.ino() && matches!(&prior.kind,
            EditKind::Sync(FileBarrier { checkpoint: Some(work), .. }) if work.selecting())
    }

    fn cut(&mut self, unique: u64, boundary: Boundary, reply: ReplyEmpty) {
        self.cuts.push_back(Cut { unique, before: self.edits.len(), boundary, reply: CutReply::Empty(reply),
            started: Instant::now(), retry: None });
    }

    // A GETXATTR may precede Linux's actual WRITE. Keep the old guard on
    // killpriv and on every inode whose rename is still provisional.
    pub(super) fn editing_attributes(&self, ino: u64) -> bool {
        self.edits.iter().any(|edit| edit.target.ino() == ino)
            || self.cuts.iter().any(|cut| match &cut.boundary {
                Boundary::Rename(edit) => edit.source.inode_id.get() == ino
                    || edit.target.is_some_and(|binding| binding.inode_id.get() == ino)
                    || edit.old_parent.get() == ino || edit.new_parent.get() == ino,
                Boundary::Metadata(edit) => edit.affects(ino),
                _ => false,
            })
    }

    pub(super) fn provisional_metadata(&self) -> bool {
        self.cuts.iter().any(|cut| matches!(cut.boundary, Boundary::Rename(_) | Boundary::Metadata(_)))
    }

    pub(super) fn create(&mut self, unique: u64, adapter: &mut FuseVfsAdapter,
        plan: tidefs_vfs_engine::LocalCreate, reply: ReplyCreate, started: Instant,
    ) {
        let ordinary = adapter.ordinary_metadata(plan.flags);
        let edit = HostedMetadata::Create(plan, Default::default(), ordinary);
        self.cuts.push_back(Cut { unique, before: self.edits.len(), boundary: Boundary::Metadata(Arc::new(edit)),
            reply: CutReply::Create(reply), started, retry: None });
        self.finish_cut(adapter, false);
    }

    pub(super) fn attributes(&mut self, unique: u64, adapter: &mut FuseVfsAdapter,
        edit: HostedMetadata, reply: ReplyAttr, started: Instant,
    ) {
        self.cuts.push_back(Cut { unique, before: self.edits.len(), boundary: Boundary::Metadata(Arc::new(edit)),
            reply: CutReply::Attributes(reply), started, retry: None });
        self.finish_cut(adapter, false);
    }

    pub(super) fn rename(&mut self, unique: u64, adapter: &mut FuseVfsAdapter,
        edit: tidefs_vfs_engine::LocalRename, reply: ReplyEmpty,
    ) {
        self.cut(unique, Boundary::Rename(Arc::new(edit)), reply);
        self.finish_cut(adapter, false);
    }

    pub(super) fn syncfs(&mut self, unique: u64, ctx: RequestCtx, reply: ReplyEmpty) {
        self.cut(unique, Boundary::Filesystem(ctx), reply);
    }

    pub(super) fn syncdir(&mut self, unique: u64, ino: u64, fh: u64, datasync: bool, ctx: RequestCtx, reply: ReplyEmpty) {
        self.cut(unique, Boundary::Directory { ino, fh, datasync, ctx }, reply);
    }

    pub(super) fn releasedir(&mut self, unique: u64, fh: u64, reply: ReplyEmpty) {
        self.cut(unique, Boundary::ReleaseDirectory { fh }, reply);
    }

    fn finish_cut(&mut self, adapter: &mut FuseVfsAdapter, shutdown: bool) {
        let Some(next) = self.cuts.front_mut() else { return; };
        let now = Instant::now();
        if !shutdown && (next.before != 0 || next.retry.is_some_and(|at| now < at)) { return; }
        let expired = shutdown || self.host.lost() || now.duration_since(next.started) >= DEADLINE;
        next.retry = None;
        let reserved = match self.incoming.take() {
            Some(Incoming::Mutation(turn)) => Some(turn),
            Some(Incoming::Write(_)) => unreachable!("WRITE uses the file edit queue"),
            None => None,
        };
        let result = match self.progress.advance(&next.boundary, &self.owner, &self.host, adapter, expired, reserved) {
            Ok(HostedStep::Pending(())) => return,
            Ok(HostedStep::Busy) => {
                next.retry = Some(now + RETRY);
                return;
            }
            Ok(HostedStep::Complete) => Ok(()),
            Err(errno) => Err(errno),
        };
        self.progress.checkpoint.take();
        let result = match self.progress.projection.take() {
            Some(dirty) => dirty.finish(adapter, result),
            None => result,
        };
        let cut = self.cuts.pop_front().expect("settled checkpoint cut");
        match (cut.boundary, cut.reply) {
            (Boundary::Rename(edit), CutReply::Empty(reply)) => adapter.finish_hosted_rename(&edit, result, reply),
            (Boundary::Metadata(edit), CutReply::Create(reply)) => {
                crate::observability::HIST_CREATE.record(cut.started.elapsed());
                let parent = match &*edit {
                    HostedMetadata::Create(plan, ..) => plan.requested_parent.get(),
                    _ => return reply.reply_errno(Errno::EIO),
                };
                let dispatch = result.and_then(|()| {
                    let HostedMetadata::Create(plan, inode, _) = Arc::try_unwrap(edit).map_err(|_| Errno::EIO)?
                        else { return Err(Errno::EIO); };
                    adapter.finish_hosted_create(plan, inode.into_inner().ok_or(Errno::EIO)?)
                });
                match dispatch {
                    Ok(dispatch) => adapter.reply_named_create(reply, dispatch),
                    Err(errno) => {
                        crate::observability::FuseErrorCode::from_errno(errno, "create", parent).emit();
                        reply.reply_errno(errno);
                    }
                }
            }
            (Boundary::Metadata(edit), CutReply::Attributes(reply)) => {
                let HostedMetadata::Attributes(stamp, _, ctx, _) = &*edit else { return reply.reply_errno(Errno::EIO); };
                let current = result.and_then(|()| adapter.engine.lock().unwrap().getattr(stamp.inode, None, ctx));
                if fuse_op_diagnostics_enabled() {
                    eprintln!("tidefs-diagnostic: fuse setattr end unique={} ino={} status={} errno={:?} elapsed_ms={}",
                        cut.unique, stamp.inode.get(), if current.is_ok() { "ok" } else { "err" },
                        current.as_ref().err(), cut.started.elapsed().as_millis());
                }
                match current {
                    Ok(attr) => {
                        adapter.invalidate_inode_metadata_after_engine_write(stamp.inode.get());
                        let out = crate::workers_meta::fuse_attr_out(stamp.inode.get(), &attr.posix, attr.kind);
                        reply.attr(&Duration::ZERO, &file_attr_from_fuse_attr(&out.attr));
                    }
                    Err(errno) => reply.reply_errno(errno),
                }
            }
            (Boundary::Metadata(_), reply) => reply.error(Errno::EIO),
            (_, CutReply::Empty(reply)) => reply_empty_ok_or_errno(reply, result),
            (_, reply) => reply.error(Errno::EIO),
        }
    }

    pub(super) fn sources(&self) -> fuser::CompletionSources<'_> {
        let mut sources = fuser::CompletionSources::default();
        sources.liveness = self.host.liveness();
        if self.host.lost() && !(self.edits.is_empty() && self.reads.is_empty() && self.cuts.is_empty()) {
            sources.deadline = Some(Instant::now());
            return sources;
        }
        let mut wake_at = |when| {
            sources.deadline = Some(sources.deadline.map_or(when, |prior| prior.min(when)));
        };
        if let Some(cut) = self.cuts.front().filter(|cut| cut.before == 0) {
            wake_at(cut.started + DEADLINE);
            if let Some(at) = cut.retry { wake_at(at); }
            else if let Some(work) = &self.progress.checkpoint {
                // Edits + cuts <= SLOTS; only the head can own an fd.
                if let Some(fd) = work.readiness() { sources.write[self.edits.len()] = Some(fd); }
                else { wake_at(Instant::now()); }
            } else { wake_at(Instant::now()); }
        }
        for (slot, job) in sources.read.iter_mut().zip(&self.reads) {
            wake_at(job.started + DEADLINE);
            if let Some(when) = job.retry { wake_at(when); }
            else if let Some(window) = &job.window {
                *slot = window.pending.as_ref().map(Pending::readiness);
            } else { *slot = job.work.as_ref().and_then(ReadWork::readiness); }
        }
        for (i, job) in self.edits.iter().enumerate() {
            if let Some(fd) = job.install_readiness() {
                sources.write[i] = Some(fd);
                wake_at(job.deadline());
                continue;
            }
            if !job.preparing() && !self.ordered(i) && !self.can_preseal(i) && self.prior_install(i).is_none() { continue; }
            wake_at(job.deadline());
            if let Some(when) = job.retry { wake_at(when); }
            else if let Some(fd) = job.source() { sources.write[i] = Some(fd); }
            else { wake_at(Instant::now()); }
        }
        sources
    }

    pub(super) fn interrupt(&mut self, unique: u64) -> bool {
        if let Some(job) = self.reads.iter_mut().find(|job| job.unique == unique && job.reply.is_some()) {
            job.cancel(Errno::EINTR);
            return true;
        }
        if let Some(job) = self.edits.iter_mut().find(|job| job.unique == unique) {
            job.interrupt();
            return true;
        }
        if let Some(at) = self.cuts.iter().position(|cut| cut.unique == unique) {
            // A dispatched cut must be discoverable even if it is too
            // late to cancel. A release always owes its handle cleanup.
            let started = at == 0 && (self.progress.projection.is_some() || self.progress.checkpoint.is_some());
            if !started && !matches!(self.cuts[at].boundary, Boundary::ReleaseDirectory { .. }) {
                let cut = self.cuts.remove(at).expect("located cut");
                cut.reply.error(Errno::EINTR);
            }
            return true;
        }
        false
    }

    pub(super) fn stop(mut self, adapter: &mut FuseVfsAdapter) -> SharedPoolDatasetOwner {
        for job in &mut self.reads { job.cancel(Errno::EINTR); }
        // No more borrowed frames. Quiesce requests which already passed
        // to the provider, preserving same-handle and checkpoint ordering.
        for job in &mut self.edits { job.interrupt(); }
        let until = Instant::now() + DEADLINE;
        while !self.reads.is_empty() || !self.edits.is_empty() || !self.cuts.is_empty() {
            self.collect(adapter, fuser::CompletionReady { disconnected: false, read: u32::MAX, write: u32::MAX, expired: false });
            if self.reads.is_empty() && self.edits.is_empty() && self.cuts.is_empty() { break; }
            if Instant::now() >= until {
                // Dropping outstanding provider custody fences the import.
                // Still retire lock owners and terminal reply obligations.
                self.reads.clear();
                for job in &mut self.edits { job.advance(&self.owner, &self.host, adapter, true, true); }
                while !self.cuts.is_empty() { self.finish_cut(adapter, true); }
                break;
            }
            std::thread::sleep(RETRY);
        }
        self.owner
    }

    pub(super) fn collect(&mut self, adapter: &mut FuseVfsAdapter, ready: fuser::CompletionReady) {
        if ready.disconnected { self.host.disconnect(); }
        let now = Instant::now();
        let mut read = ready.read;
        self.reads.retain_mut(|job| {
            let signalled = read & 1 != 0;
            read >>= 1;
            if now.duration_since(job.started) >= DEADLINE {
                job.expire();
                return false;
            }
            if self.host.lost() {
                job.cancel(Errno::EIO);
                return false;
            }
            let due = job.retry.is_some_and(|at| now >= at);
            !(signalled || due) || !job.collect(&self.owner, &self.host, adapter)
        });
        // Keep readiness indices stable even when earlier jobs complete.
        let mut index = 0;
        let mut write = ready.write;
        while index < self.edits.len() {
            let signalled = write & 1 != 0;
            write >>= 1;
            if signalled || now >= self.edits[index].deadline() {
                self.edits[index].reap_install(now);
            }
            let job = &self.edits[index];
            let due = job.retry.map_or_else(|| job.source().is_none(), |at| now >= at);
            if (signalled || due || self.host.lost() || now >= job.deadline())
                && self.advance_edit(adapter, index, true)
            {
                self.edits.remove(index);
                for cut in &mut self.cuts {
                    if index < cut.before { cut.before -= 1; }
                }
            } else { index += 1; }
        }
        self.finish_cut(adapter, false);
    }

    pub(super) fn post_hit(&mut self, adapter: &FuseVfsAdapter, unique: u64,
        ino: u64, fh: u64, lock_owner: u64, plan: FuseReadDispatchPlan, flags: Option<i32>,
        ctx: RequestCtx, atime: bool, loan: crate::read_cache::HostedRead,
        reply: &mut Option<ReplyData>, timer: crate::observability::LatencyTimer<'static>,
    ) -> Result<(), Errno> {
        if self.reads.len() == SLOTS { return Err(Errno::EAGAIN); }
        let binding = Binding::capture(adapter, ino, fh, lock_owner)?;
        let started = Instant::now();
        self.project(adapter, unique, binding, plan, flags, ctx, atime, Loan::Clean(loan), reply, timer, started)
    }

    fn project(&mut self, adapter: &FuseVfsAdapter, unique: u64, binding: Binding,
        plan: FuseReadDispatchPlan, flags: Option<i32>, ctx: RequestCtx, atime: bool, loan: Loan,
        reply: &mut Option<ReplyData>, timer: crate::observability::LatencyTimer<'static>, started: Instant,
    ) -> Result<(), Errno> {
        let mut window = Window { pending: None, loan: Some(loan) };
        let _ = window.poll(&self.host)?;
        let retry = window.pending.is_none().then_some(started + RETRY);
        self.reads.push(Read { unique, binding, plan, flags, reader: Reader::Handle, ctx, atime, reply: reply.take(),
            started, fill: None, work: None, guarded: false, window: Some(window), retry,
            _activity: PendingFixedRead::start(Arc::clone(&adapter.page_cache), false), _timer: timer });
        Ok(())
    }

    pub(super) fn post_page_fill(&mut self, adapter: &FuseVfsAdapter, unique: u64,
        ino: u64, fh: u64, lock_owner: u64, plan: FuseReadDispatchPlan, ctx: RequestCtx,
        reply: &mut Option<ReplyData>, timer: crate::observability::LatencyTimer<'static>,
    ) -> Result<(), Errno> {
        if self.reads.len() == SLOTS { return Err(Errno::EAGAIN); }
        let binding = Binding::capture(adapter, ino, fh, lock_owner)?;
        let started = Instant::now();
        // Never install a normal read-cache entry or advance atime for a
        // kernel read-before-write. Use the same submission and replan as
        // ordinary misses, including the paid dirty overlay and read lease.
        let mut read = Read { unique, binding, plan, flags: None, ctx, atime: false, reply: reply.take(),
            started, fill: None, work: None, guarded: false, window: None, reader: Reader::OpeningPage, retry: None,
            _activity: PendingFixedRead::start(Arc::clone(&adapter.page_cache), false), _timer: timer };
        if !read.collect(&self.owner, &self.host, adapter) { self.reads.push(read); }
        Ok(())
    }

    pub(super) fn post_read(&mut self, adapter: &FuseVfsAdapter, unique: u64,
        ino: u64, fh: u64, lock_owner: u64, plan: FuseReadDispatchPlan, flags: Option<i32>,
        caller: impl FnOnce() -> RequestCtx, atime: bool, fill: &mut Option<FillTicket<&Mutex<ReadCache>>>,
        window: Option<u32>, demand: Option<FixedPageDemand>, reply: &mut Option<ReplyData>,
        timer: &mut Option<crate::observability::LatencyTimer<'static>>,
    ) -> Result<bool, Errno> {
        if self.reads.len() == SLOTS { return Err(Errno::EAGAIN); }
        let binding = Binding::capture(adapter, ino, fh, lock_owner)?;
        let started = Instant::now();
        let result = match self.owner.post_hosted_read(&self.host, binding.handle.inode_id,
            binding.key(), plan.offset, plan.size as usize) {
            Err(Errno::ESTALE) => HostedReadPost::Busy,
            other => other?,
        };
        let guarded = matches!(result, HostedReadPost::Unsupported);
        match result {
            HostedReadPost::Overlay(loan) => {
                drop(fill.take());
                self.project(adapter, unique, binding, plan, flags, caller(), atime, Loan::Dirty(loan),
                    reply, timer.take().expect("FUSE read timer"), started)?;
            }
            HostedReadPost::Sparse(pending) => {
                drop(fill.take());
                self.reads.push(Read { unique, binding, plan, flags, reader: Reader::Handle, ctx: caller(), atime, reply: reply.take(),
                    started, fill: None, work: None, guarded: false,
                    window: Some(Window { pending: Some(pending), loan: None }), retry: None,
                    _activity: PendingFixedRead::start(Arc::clone(&adapter.page_cache), false),
                    _timer: timer.take().expect("FUSE read timer") });
            }
            HostedReadPost::Ready(data) if data.bytes().is_empty() || !atime => {
                if data.cacheable() && !data.bytes().is_empty() {
                    if let Some(ticket) = fill.take() {
                        FuseVfsAdapter::install_read_fill(ticket, plan, window, Some(data.visible_size()), data.bytes());
                    }
                }
                reply.take().expect("owned FUSE read").data(data.bytes());
            }
            post => {
                let (work, retry) = match post {
                    HostedReadPost::Pending(work) => {
                        let retry = work.readiness().is_none().then_some(started + RETRY);
                        (Some(ReadWork::Posted(work)), retry)
                    }
                    HostedReadPost::Ready(data) => (Some(ReadWork::Deliver(data)), Some(started)),
                    HostedReadPost::Unsupported => {
                        if let Ok(mut cache) = adapter.page_cache.lock() {
                            cache.record_fixed_read_refusal(crate::read_cache::FixedReadRefusal::Unavailable);
                        }
                        (None, Some(started))
                    }
                    HostedReadPost::Busy => {
                        if let Ok(mut cache) = adapter.page_cache.lock() { cache.record_fixed_read_busy(); }
                        (None, Some(started + RETRY))
                    }
                    _ => unreachable!(),
                };
                let fill = fill.take().map(|ticket| (ticket.into_owned(&adapter.page_cache), plan, window));
                let activity = PendingFixedRead::start(Arc::clone(&adapter.page_cache), demand == Some(FixedPageDemand::Metadata));
                self.reads.push(Read { unique, binding, plan, flags, reader: Reader::Handle, ctx: caller(), atime, reply: reply.take(),
                    started, fill, work, guarded, window: None, retry, _activity: activity, _timer: timer.take().expect("FUSE read timer") });
            }
        }
        Ok(true)
    }

    pub(super) fn post_write(&mut self, adapter: &FuseVfsAdapter, unique: u64,
        ino: u64, fh: u64, offset: i64, data: &[u8], flags: WriteDispatchFlags,
        ctx: RequestCtx, reply: ReplyWrite, started: Instant,
    ) {
        let result = (|| {
            adapter.check_not_read_only()?;
            let target = Target::write(adapter, ino, fh, &ctx)?;
            if data.len() > MAX_IMAGE { return Err(Errno::EINVAL); }
            // The serial native loop reserved this debit before dispatch;
            // a sibling cannot race it between inspection and capture.
            let Some(Incoming::Write(charge)) = self.incoming.take() else { return Err(Errno::EIO); };
            // The Linux fallback may need a temporary open/release and
            // inode-wide O_SYNC reconciliation. Retain the full barrier
            // turn for these writes; it is not an ordinary disjoint grant.
            let requires_cut = adapter.writeback_cache_enabled || adapter.force_sync_writes
                || adapter.write_sync_datasync(target.flags()).is_some()
                || adapter.write_sync_datasync(flags.request_open).is_some()
                || (target.flags() | flags.request_open) & libc::O_DIRECT as u32 != 0;
            let input = match self.host.reserve(Lane::WriteInput).map_err(|_| Errno::EIO)? {
                Some(slot) => Input::Posted(slot.prepare(data).map_err(|_| Errno::EIO)?),
                None => Input::Waiting(Image::copy_from(data).map_err(|_| Errno::EIO)?),
            };
            Ok((target, input, requires_cut, charge))
        })();
        match result {
            Ok((target, input, requires_cut, charge)) => self.edits.push(Edit { unique, reaped_at: None, target, ctx, started, retry: None,
                kind: EditKind::Write(Write { offset, flags, requires_cut, length: data.len() as u64, reply: Some(reply),
                    expected: *blake3::hash(data).as_bytes(), input: Some(input), prior: None, _charge: charge }) }),
            Err(errno) => {
                crate::observability::HIST_WRITE.record(started.elapsed());
                crate::observability::FuseErrorCode::from_errno(errno, "write", ino).emit();
                reply.reply_errno(errno);
            }
        }
    }

    pub(super) fn flush(&mut self, adapter: &mut FuseVfsAdapter, unique: u64,
        ino: u64, fh: u64, lock_owner: u64, ctx: RequestCtx, reply: ReplyEmpty, started: Instant,
    ) {
        let target = match Target::close(adapter, ino, fh, lock_owner, &ctx) {
            Ok(target) => target,
            Err(errno) => return reply.reply_errno(errno),
        };
        let kind = match target {
            Target::Handle(_) => EditKind::Flush { seal: Seal::Start, reply: Some(reply) },
            Target::Writeback { .. } => EditKind::TemporaryFlush { lock_owner, reply: Some(reply) },
        };
        self.start_edit(adapter, Edit { unique, reaped_at: None, target, ctx, started, retry: None, kind });
    }

    pub(super) fn start_sync(&mut self, adapter: &mut FuseVfsAdapter, unique: u64,
        ino: u64, fh: u64, datasync: bool, ctx: RequestCtx, reply: ReplyEmpty, started: Instant,
    ) {
        let binding = match Binding::capture(adapter, ino, fh, 0) {
            Ok(binding) => binding,
            Err(errno) => return reply.reply_errno(errno),
        };
        self.start_edit(adapter, Edit { unique, reaped_at: None, target: Target::Handle(binding), ctx, started, retry: None,
            kind: EditKind::Sync(FileBarrier::new(datasync, SyncReply::File(reply))) });
    }

    // Start a required seal in this dispatch if its predecessor is ready.
    // Do not wait for a timer, and never speculate on a future close.
    fn start_edit(&mut self, adapter: &mut FuseVfsAdapter, edit: Edit) {
        let index = self.edits.len();
        self.edits.push(edit);
        if self.advance_edit(adapter, index, false) {
            self.edits.pop();
        }
    }

    pub(super) fn defer_release(&mut self, adapter: &mut FuseVfsAdapter, unique: u64,
        ino: u64, fh: u64, flags: u32, lock_owner: Option<u64>, flush: bool, reply: ReplyEmpty,
    ) {
        let ctx = RequestCtx::default();
        {
            let table = adapter.file_handles.lock().unwrap();
            match table.handles.get(&fh) {
                Some(row) if row.inode != ino => return reply.reply_errno(Errno::EBADF),
                None if self.host.lost() => return reply.reply_errno(Errno::EIO),
                None if adapter.read_only => return reply.reply_errno(Errno::EBADF),
                _ => {}
            }
        }
        match Target::close(adapter, ino, fh, lock_owner.unwrap_or(0), &ctx) {
            Ok(target) => self.start_edit(adapter, Edit { unique, reaped_at: None, target, ctx, started: Instant::now(), retry: None,
                kind: EditKind::Release { flags, lock_owner, flush, reply: Some(reply) } }),
            Err(errno) => reply.reply_errno(errno),
        }
    }
}
