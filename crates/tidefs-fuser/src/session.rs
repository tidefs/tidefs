//! Filesystem session
//!
//! A session runs a filesystem implementation while it is being mounted to a specific mount
//! point. A session begins by mounting the filesystem and ends by unmounting it. While the
//! filesystem is mounted, the session loop receives, dispatches and replies to kernel requests
//! for filesystem operations under its mount point.

use libc::{EAGAIN, EINTR, ENODEV, ENOENT};
use log::{info, warn};
use std::fmt;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::time::Instant;
use std::{io, ops::DerefMut};

use crate::abort::{AbortHandle, AbortRegistry};
#[cfg(target_os = "linux")]
use crate::{channel::SessionEvent, CompletionSources};
use crate::ll::fuse_abi as abi;
use crate::request::Request;
use crate::Filesystem;
use crate::MountOption;
use crate::{channel::Channel, mnt::Mount};
#[cfg(feature = "abi-7-11")]
use crate::{channel::ChannelSender, notify::Notifier};

#[cfg(all(test, target_os = "linux"))]
mod parked_reply_test;

#[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
type TestReceiveGate<FS> = fn(&mut FS, std::os::fd::BorrowedFd<'_>) -> io::Result<()>;

/// The max size of write requests from the kernel. The absolute minimum is 4k,
/// FUSE recommends at least 128k, max 16M. The FUSE default is 16M on macOS
/// and 128k on other systems.
pub const MAX_WRITE_SIZE: usize = 16 * 1024 * 1024;

/// Size of the buffer for reading a request from the kernel. Since the kernel may send
/// up to MAX_WRITE_SIZE bytes in a write request, we use that value plus some extra space.
const BUFFER_SIZE: usize = MAX_WRITE_SIZE + 4096;


// TideFS local MIT patch. All storage is lazy. If the FIFO cannot retain a
// frame, the receiver itself is an allocation-free tail until that frame
// replays. In particular a received RELEASE always keeps its cleanup turn.
#[cfg(target_os = "linux")]
mod deferred {
    use super::*;
    use crate::request::ReadOrder;
    use std::collections::VecDeque;

    const COUNT: usize = 128;
    // Let two disjoint write/flush pairs enter while a protected cut runs,
    // without letting later healthy work keep the oldest mutation gated.
    const EDIT_BYPASS: u8 = 4;
    const ALIGN: usize = std::mem::align_of::<abi::fuse_in_header>();
    use crate::NativeQueue;
    const RECHECK: Duration = Duration::from_millis(10);

    struct Frame {
        raw: Vec<u8>,
        received: usize,
        sender: crate::channel::ChannelSender,
        unique: u64,
        scope: (u64, Option<u64>),
        read_order: ReadOrder,
        barrier: bool,
        independent: bool,
        namespace_view: bool,
        attribute_view: bool,
        queue: Option<NativeQueue>,
        release: bool,
        bypass: u8,
        armed: bool,
    }

    impl Frame {
        fn request(&mut self) -> Request<'_> {
            let buf = aligned_sub_buf(&mut self.raw, ALIGN);
            Request::new(self.sender.clone(), &buf[..self.received])
                .expect("retained complete native frame")
        }

        fn settle(&mut self, interrupted: bool) -> io::Result<()> {
            self.armed = false;
            self.request().finish_undispatched(interrupted)
        }
    }

    impl Drop for Frame {
        fn drop(&mut self) {
            // Includes stop, disconnect, DESTROY and early returns. The device
            // may already be gone. Never retry a reply with uncertain delivery.
            if self.armed { let _ = self.settle(false); }
        }
    }

    #[derive(Default)]
    pub(super) struct Frames {
        fifo: VecDeque<Frame>,
        // Owns the original aligned allocation. Its bytes count as the
        // receiver, not as another queue allocation.
        tail: Option<Frame>,
        charged: usize,
        yield_to_replay: bool,
        retry_head: Option<(u64, Instant)>,
        retry_read: Option<Instant>,
        #[cfg(test)]
        fail_hold_allocation: bool,
    }

    impl Frames {
        fn front(&self) -> Option<&Frame> { self.fifo.front().or(self.tail.as_ref()) }

        pub(super) fn owns_receiver(&self) -> bool { self.tail.is_some() }

        // A full lane is not an ordering edge. An existing-handle read
        // must be independent of *every* predecessor, not just a file
        // FSYNC. This also covers a retained receiver behind a full WRITE.
        fn independent_read(&self, order: ReadOrder, older: usize) -> bool {
            let ReadOrder::Read(read) = order else { return false; };
            self.fifo.iter().take(older).all(|frame| {
                let prior = match frame.read_order {
                    ReadOrder::Read(p) | ReadOrder::Local(p) | ReadOrder::FileSync(p) => p,
                    ReadOrder::Opaque => return false,
                };
                prior.node != read.node && (prior.handle.is_none() || prior.handle != read.handle)
            })
        }

        fn replay_index<FS: Filesystem>(&self, fs: &FS, now: Instant) -> Option<usize> {
            if self.front().is_some_and(|frame| {
                !self.retry_head.is_some_and(|(unique, after)| frame.unique == unique && now < after)
                    && (frame.queue != Some(NativeQueue::Read) || self.read_retry_due(now))
                    && (frame.independent || !fs.defer_mutations())
                    && (!frame.namespace_view || !fs.defer_namespace_views())
                    && (!frame.attribute_view || !fs.defer_attribute_view(frame.scope.0))
                    && frame.queue.map_or(true, |queue| fs.native_ready(queue))
            }) { return Some(0); }
            self.ready_disjoint_read(fs, now)
        }

        fn read_retry_due(&self, now: Instant) -> bool {
            self.retry_read.is_none_or(|after| now >= after)
        }

        fn ready_disjoint_read<FS: Filesystem>(&self, fs: &FS, now: Instant) -> Option<usize> {
            if !self.read_retry_due(now) || !fs.native_ready(NativeQueue::Read) { return None; }
            self.fifo.iter().chain(self.tail.iter()).enumerate().skip(1)
                .find_map(|(index, frame)| self.independent_read(frame.read_order, index).then_some(index))
        }

        pub(super) fn poll_plan<FS: Filesystem>(&self, fs: &FS, paused: bool, receive: usize, now: Instant)
            -> Option<(bool, Instant)>
        {
            let head = self.front()?;
            // Live adapter completions already own the wake and suppress
            // kernel ingress. Do not schedule an empty replay during that pause.
            if paused { return None; }
            // Keep reading disjoint work after one large frame parks. If a
            // new frame cannot fit, keep it in the receiver and pause. Two
            // maximum frames plus the one receiver is still the byte bound.
            // The decoder is already paid. At the byte limit an unready
            // request takes that allocation as the tail without copying.
            debug_assert!(self.charged <= 2 * receive || self.owns_receiver());
            let full = self.owns_receiver() || self.fifo.len() >= COUNT;
            let replay = self.replay_index(fs, now).is_some();
            let wake = if replay { now } else {
                // Recheck advisory conditions, but don't postpone a retry
                // deadline just because a younger frame or completion woke us.
                let head_retry = self.retry_head.filter(|&(unique, _)| unique == head.unique)
                    .map(|(_, after)| after);
                head_retry.into_iter().chain(self.retry_read)
                    .filter(|&after| after > now).fold(now + RECHECK, Instant::min)
            };
            Some((full || replay && self.yield_to_replay, wake))
        }

        pub(super) fn reserve<FS: Filesystem>(fs: &mut FS, queue: Option<NativeQueue>) -> bool {
            queue.map_or(true, |q| fs.native_ready(q) && fs.reserve_native(q))
        }

        pub(super) fn dispatch_reserved<FS: Filesystem>(request: &Request<'_>,
            dispatch: &mut DispatchState<FS>, queue: Option<NativeQueue>) {
            request.dispatch(dispatch);
            if let Some(queue) = queue { dispatch.filesystem.finish_native(queue); }
        }

        pub(super) fn ingress(&mut self, request: &Request<'_>, blocked: bool) -> bool {
            debug_assert!(!self.owns_receiver());
            if !self.fifo.is_empty() { self.yield_to_replay = true; }
            if request.is_interrupt_or_destroy() { return false; }
            if request.global_barrier() { return !self.fifo.is_empty(); }
            if !request.independent_ingress() { return blocked || !self.fifo.is_empty(); }
            if self.fifo.is_empty() { return false; }
            if request.native_queue() == Some(NativeQueue::Read) {
                return !self.independent_read(request.read_order(), self.fifo.len());
            }
            // A prior truncate, lock, xattr, copy destination or handle
            // operation on the same inode precedes later data, flush and
            // release. LOOKUP conflicts on either rename parent. A held
            // global barrier also orders every subsequent file operation.
            let (node, _) = request.deferred_scope();
            self.fifo.iter().any(|frame| frame.barrier || frame.scope.0 == node
                || frame.scope.1 == Some(node))
                || request.spends_mutation_bypass()
                    && self.fifo.iter().find(|frame| !frame.independent).is_some_and(|head| head.bypass == 0)
        }

        // Charge dispatch, not a received frame held for lack of a reply
        // slot. The budget lives with the oldest guarded frame even if an
        // earlier independent frame replays or is cancelled.
        pub(super) fn record_bypass(&mut self, request: &Request<'_>) {
            if request.spends_mutation_bypass() {
                if let Some(head) = self.fifo.iter_mut().find(|frame| !frame.independent) {
                    head.bypass -= 1;
                }
            }
        }

        pub(super) fn hold(&mut self, receiver: &mut Vec<u8>, received: usize,
            sender: crate::channel::ChannelSender) -> io::Result<()> {
            let max = receiver.len();
            let bytes = &aligned_sub_buf(receiver, ALIGN)[..received];
            let request = Request::new(sender.clone(), bytes)
                .ok_or_else(|| io::Error::other("lost native ingress frame"))?;
            let unique = request.unique();
            let scope = request.deferred_scope();
            let read_order = request.read_order();
            let barrier = request.global_barrier();
            let independent = barrier || request.independent_ingress();
            let namespace_view = request.namespace_view();
            let attribute_view = request.attribute_view();
            let queue = request.native_queue();
            let release = request.mandatory_release();
            let transfer = queue == Some(NativeQueue::Write) || release;
            let len = if transfer { max } else { received + ALIGN - 1 };
            drop(request);
            debug_assert!(self.tail.is_none() && self.fifo.len() < COUNT);
            let mut raw = Vec::new();
            #[cfg(test)]
            let no_storage = std::mem::take(&mut self.fail_hold_allocation);
            #[cfg(not(test))]
            let no_storage = false;
            if no_storage || self.charged + len > 2 * max || self.fifo.try_reserve(1).is_err()
                || raw.try_reserve_exact(len).is_err()
            {
                // No retry allocation or copy, even if queue metadata
                // could not grow. The only live decoder buffer moves.
                self.tail = Some(Frame { raw: std::mem::take(receiver), received, sender, unique,
                    scope, read_order, barrier, independent, namespace_view, attribute_view, queue, release, bypass: EDIT_BYPASS, armed: true });
                return Ok(());
            }
            raw.resize(len, 0);
            if transfer {
                std::mem::swap(&mut raw, receiver);
            } else {
                aligned_sub_buf(&mut raw, ALIGN)[..received].copy_from_slice(bytes);
            }
            self.charged += len;
            self.fifo.push_back(Frame { raw, received, sender, unique,
                scope, read_order, barrier, independent, namespace_view, attribute_view, queue, release, bypass: EDIT_BYPASS, armed: true });
            Ok(())
        }

        pub(super) fn interrupt(&mut self, target: u64) -> io::Result<bool> {
            if target == 0 { return Ok(false); }
            let Some(index) = self.fifo.iter().position(|f| f.unique == target) else { return Ok(false); };
            if self.fifo[index].release { return Ok(true); }
            let mut frame = self.fifo.remove(index).expect("located interrupt target");
            self.charged -= frame.raw.len();
            // ENOENT means the kernel already withdrew this unique. The
            // FIFO no longer owns it and must not kill unrelated requests.
            if let Err(error) = frame.settle(true) {
                if error.raw_os_error() != Some(ENOENT) { return Err(error); }
            }
            Ok(true)
        }

        pub(super) fn replay<FS: Filesystem>(&mut self, dispatch: &mut DispatchState<FS>, receiver: &mut Vec<u8>, now: Instant) {
            self.yield_to_replay = false;
            let Some(mut index) = self.replay_index(&dispatch.filesystem, now) else { return; };
            let frame = self.fifo.get(index).or(self.tail.as_ref()).expect("ready ingress frame");
            let mut queue = frame.queue;
            if !Self::reserve(&mut dispatch.filesystem, queue) {
                // Readiness is advisory. Leave the original bytes and
                // reply in place until the next eligible reservation.
                let after = now + RECHECK;
                if queue == Some(NativeQueue::Read) {
                    self.retry_read = Some(after);
                    return;
                }
                debug_assert_eq!(index, 0);
                self.retry_head = Some((frame.unique, after));
                let Some(read) = self.ready_disjoint_read(&dispatch.filesystem, now) else { return; };
                index = read;
                queue = Some(NativeQueue::Read);
                if !Self::reserve(&mut dispatch.filesystem, queue) {
                    self.retry_read = Some(after);
                    return;
                }
            }
            if index == 0 { self.retry_head = None; }
            if queue == Some(NativeQueue::Read) { self.retry_read = None; }
            let (mut frame, restore_receiver) = match self.fifo.remove(index) {
                Some(frame) => {
                    self.charged -= frame.raw.len();
                    (frame, false)
                }
                None => (self.tail.take().expect("ready retained receiver"), true),
            };
            // From here normal request dispatch (including ACL and abort
            // registration) owns the only reply. Never hold a parsed view.
            frame.armed = false;
            Self::dispatch_reserved(&frame.request(), dispatch, queue);
            if restore_receiver { std::mem::swap(receiver, &mut frame.raw); }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::convert::TryInto;
        use super::*;
        use crate::{ReplyData, ReplyEmpty, ReplyOpen, ReplyWrite};
        use abi::fuse_opcode as Op;
        use std::{fs::File, os::fd::OwnedFd, os::unix::net::UnixDatagram};

        #[derive(Default)]
        struct Fixture {
            gated: bool,
            read_full: bool,
            refuse_read: bool,
            write_full: bool,
            manager: bool,
            reserved: bool,
            calls: Vec<u64>,
        }

        impl Filesystem for Fixture {
            fn defer_mutations(&self) -> bool { self.gated }

            fn native_ready(&self, queue: NativeQueue) -> bool {
                (queue != NativeQueue::Read || !self.read_full)
                    && (queue != NativeQueue::Write || !self.write_full)
            }

            fn reserve_native(&mut self, queue: NativeQueue) -> bool {
                if queue == NativeQueue::Read { return !self.refuse_read; }
                if queue != NativeQueue::Mutation { return true; }
                assert!(!self.reserved);
                self.reserved = !self.manager;
                self.reserved
            }

            fn finish_native(&mut self, queue: NativeQueue) {
                if queue == NativeQueue::Mutation { assert!(std::mem::take(&mut self.reserved)); }
            }

            fn open(&mut self, req: &Request<'_>, _: u64, _: i32, reply: ReplyOpen) {
                self.calls.push(req.unique());
                reply.opened(11, 0);
            }

            fn fsync(&mut self, req: &Request<'_>, _: u64, _: u64, _: bool, reply: ReplyEmpty) {
                self.calls.push(req.unique());
                reply.ok();
            }

            fn rename(&mut self, req: &Request<'_>, _: u64, _: &std::ffi::OsStr,
                _: u64, _: &std::ffi::OsStr, _: u32, reply: ReplyEmpty) {
                assert!(self.reserved);
                self.calls.push(req.unique());
                reply.ok();
            }

            fn write(&mut self, req: &Request<'_>, _: u64, _: u64, _: i64, data: &[u8],
                _: u32, _: i32, _: Option<u64>, reply: ReplyWrite) {
                self.calls.push(req.unique());
                reply.written(data.len() as u32);
            }

            fn read(&mut self, req: &Request<'_>, _: u64, _: u64, _: i64, _: u32,
                _: i32, _: Option<u64>, reply: ReplyData) {
                self.calls.push(req.unique());
                reply.data(b"disjoint");
            }

            fn release(&mut self, req: &Request<'_>, _: u64, fh: u64, _: i32,
                _: Option<u64>, _: bool, reply: ReplyEmpty) {
                assert_eq!(fh, 73);
                self.calls.push(req.unique());
                reply.ok();
            }

            fn releasedir(&mut self, req: &Request<'_>, _: u64, fh: u64, _: i32, reply: ReplyEmpty) {
                assert_eq!(fh, 73);
                self.calls.push(req.unique());
                reply.ok();
            }
        }

        fn frame(buffer: &mut [u8], opcode: Op, unique: u64, node: u64, body: &[u8]) -> usize {
            let size = 40 + body.len();
            let raw = &mut aligned_sub_buf(buffer, ALIGN)[..size];
            raw[..40].fill(0);
            raw[..4].copy_from_slice(&(size as u32).to_ne_bytes());
            raw[4..8].copy_from_slice(&(opcode as u32).to_ne_bytes());
            raw[8..16].copy_from_slice(&unique.to_ne_bytes());
            raw[16..24].copy_from_slice(&node.to_ne_bytes());
            raw[40..].copy_from_slice(body);
            size
        }

        fn dispatch() -> (DispatchState<Fixture>, crate::channel::ChannelSender, UnixDatagram) {
            let (device, peer) = UnixDatagram::pair().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let sender = Channel::new(Arc::new(File::from(OwnedFd::from(device)))).sender();
            let mut dispatch = DispatchState::new(Fixture::default(), SessionACL::All, 0, false, None);
            dispatch.initialized = true;
            (dispatch, sender, peer)
        }

        fn receive_reply(peer: &UnixDatagram, id: u64) -> ([u8; 64], usize) {
            let mut reply = [0; 64];
            let len = peer.recv(&mut reply).unwrap();
            assert!(len >= 16);
            assert_eq!(u64::from_ne_bytes(reply[8..16].try_into().unwrap()), id);
            assert_eq!(i32::from_ne_bytes(reply[4..8].try_into().unwrap()), 0);
            (reply, len)
        }

        fn handle_body<const N: usize>(fh: u64) -> [u8; N] {
            let mut args = [0; N];
            args[..8].copy_from_slice(&fh.to_ne_bytes());
            args
        }

        #[test]
        fn decoder_can_lend_its_last_buffer_to_a_disjoint_read() {
            let (mut dispatch, sender, peer) = dispatch();
            let mut held = Frames::default();
            let mut receiver = vec![0; 512 + ALIGN - 1];
            let size = receiver.len();
            dispatch.filesystem.write_full = true;
            dispatch.filesystem.read_full = true;
            for id in [1, 2] {
                let mut args = [0; std::mem::size_of::<abi::fuse_write_in>()];
                args[..8].copy_from_slice(&(10u64 + id).to_ne_bytes());
                let n = frame(&mut receiver, Op::FUSE_WRITE, id, id + 2, &args);
                held.hold(&mut receiver, n, sender.clone()).unwrap();
            }
            assert_eq!(held.charged, 2 * size);
            assert!(!held.poll_plan(&dispatch.filesystem, false, size, Instant::now()).unwrap().0);
            let original = receiver.as_ptr();
            let mut args = handle_body::<40>(44);
            args[16..20].copy_from_slice(&32_u32.to_ne_bytes());
            let n = frame(&mut receiver, Op::FUSE_READ, 3, 5, &args);
            held.hold(&mut receiver, n, sender).unwrap();
            assert!(held.owns_receiver());
            assert!(held.poll_plan(&dispatch.filesystem, false, size, Instant::now()).unwrap().0);
            dispatch.filesystem.read_full = false;
            held.replay(&mut dispatch, &mut receiver, Instant::now());
            let (reply, len) = receive_reply(&peer, 3);
            assert_eq!(&reply[16..len], b"disjoint");
            assert_eq!(receiver.as_ptr(), original);
            assert_eq!(held.charged, 2 * size);
            dispatch.filesystem.write_full = false;
            for id in [1, 2] {
                held.replay(&mut dispatch, &mut receiver, Instant::now());
                receive_reply(&peer, id);
            }
            assert_eq!(held.charged, 0);
        }

        #[test]
        fn reservation_refusal_at_head_does_not_hide_a_paid_read() {
            let (mut dispatch, sender, peer) = dispatch();
            dispatch.filesystem.manager = true; // Actual Mutation reservation will decline.
            let mut held = Frames::default();
            let mut receiver = vec![0; 512 + ALIGN - 1];
            let args = [0; std::mem::size_of::<abi::fuse_setattr_in>()];
            let n = frame(&mut receiver, Op::FUSE_SETATTR, 1, 2, &args);
            held.hold(&mut receiver, n, sender.clone()).unwrap();
            let charged = held.charged;
            let mut owner_write = handle_body::<{ std::mem::size_of::<abi::fuse_read_in>() }>(44);
            owner_write[16..20].copy_from_slice(&32_u32.to_ne_bytes());
            for (unique, node, same) in [(2, 2, true), (3, 5, false)] {
                let size = frame(&mut receiver, Op::FUSE_READ, unique, node, &owner_write);
                let req = Request::new(sender.clone(), &aligned_sub_buf(&mut receiver, ALIGN)[..size]).unwrap();
                assert_eq!(held.ingress(&req, false), same);
                drop(req);
                // The disjoint frame was received with its READ slot full.
                held.hold(&mut receiver, size, sender.clone()).unwrap();
                if same { assert_eq!(held.interrupt(unique).unwrap(), true); }
            }
            let mut interrupted = [0; 64];
            assert_eq!(peer.recv(&mut interrupted).unwrap(), 16);
            assert_eq!(u64::from_ne_bytes(interrupted[8..16].try_into().unwrap()), 2);
            held.replay(&mut dispatch, &mut receiver, Instant::now());
            assert_eq!(dispatch.filesystem.calls, [3]);
            let (reply, len) = receive_reply(&peer, 3);
            assert_eq!(&reply[16..len], b"disjoint");
            assert_eq!(held.charged, charged);
            assert_eq!(held.front().unwrap().unique, 1);
        }

        #[test]
        fn existing_read_passes_parked_open_and_disjoint_file_sync() {
            for (replay, retained) in [(false, false), (true, false), (true, true)] {
                let (mut dispatch, sender, peer) = dispatch();
                dispatch.filesystem.gated = true;
                let mut held = Frames::default();
                let mut receiver = vec![0; 512 + ALIGN - 1];
                for (opcode, id, node, body) in [
                    (Op::FUSE_OPEN, 1, 2, &[0; 8][..]),
                    (Op::FUSE_FSYNC, 2, 3, &handle_body::<16>(31)[..]),
                ] {
                    let size = frame(&mut receiver, opcode, id, node, body);
                    let req = Request::new(sender.clone(), &aligned_sub_buf(&mut receiver, ALIGN)[..size]).unwrap();
                    assert!(held.ingress(&req, true));
                    drop(req);
                    held.hold(&mut receiver, size, sender.clone()).unwrap();
                }
                let before = held.charged;
                let original = receiver.as_ptr();
                held.fifo.front_mut().unwrap().bypass = 0;
                let mut args = handle_body::<40>(41);
                args[16..20].copy_from_slice(&32_u32.to_ne_bytes());
                let size = frame(&mut receiver, Op::FUSE_READ, 3, 4, &args);
                let req = Request::new(sender.clone(), &aligned_sub_buf(&mut receiver, ALIGN)[..size]).unwrap();
                assert!(!held.ingress(&req, true));
                if replay {
                    dispatch.filesystem.read_full = true;
                    assert!(!Frames::reserve(&mut dispatch.filesystem, req.native_queue()));
                    drop(req);
                    held.fail_hold_allocation = retained;
                    held.hold(&mut receiver, size, sender.clone()).unwrap();
                    assert_eq!(held.owns_receiver(), retained);
                    assert_eq!(held.replay_index(&dispatch.filesystem, Instant::now()), None);
                    dispatch.filesystem.read_full = false;
                    assert!(held.poll_plan(&dispatch.filesystem, false, receiver.len(), Instant::now()).unwrap().0);
                    held.replay(&mut dispatch, &mut receiver, Instant::now());
                } else {
                    assert!(Frames::reserve(&mut dispatch.filesystem, req.native_queue()));
                    held.record_bypass(&req);
                    req.dispatch(&mut dispatch);
                }
                let (reply, len) = receive_reply(&peer, 3);
                assert_eq!(&reply[16..len], b"disjoint");
                assert_eq!(held.charged, before);
                assert_eq!(receiver.as_ptr(), original);
                assert!(!held.owns_receiver());
                assert_eq!(held.fifo.iter().map(|f| f.unique).collect::<Vec<_>>(), [1, 2]);
                assert_eq!(held.fifo.front().unwrap().bypass, 0);
                assert_eq!(dispatch.filesystem.calls, [3]);
                dispatch.filesystem.gated = false;
                for id in [1, 2] {
                    held.replay(&mut dispatch, &mut receiver, Instant::now());
                    receive_reply(&peer, id);
                }
                assert_eq!(dispatch.filesystem.calls, [3, 1, 2]);
            }
        }

        #[test]
        fn file_sync_exception_keeps_dependencies_global_cuts_and_edits_queued() {
            for case in 0..8 {
                let (mut dispatch, sender, peer) = dispatch();
                dispatch.filesystem.gated = true;
                let mut held = Frames::default();
                let mut receiver = vec![0; 512 + ALIGN - 1];
                let mut park = |opcode, id, node, body: &[u8]| {
                    let size = frame(&mut receiver, opcode, id, node, body);
                    held.hold(&mut receiver, size, sender.clone()).unwrap();
                };
                if case == 3 {
                    let mut rename = 5_u64.to_ne_bytes().to_vec();
                    rename.extend_from_slice(b"old\0new\0");
                    park(Op::FUSE_RENAME, 1, 2, &rename);
                } else {
                    park(Op::FUSE_OPEN, 1, 2, &[0; 8]);
                }
                let sync = if case == 4 { Op::FUSE_FSYNCDIR } else { Op::FUSE_FSYNC };
                park(sync, 2, 3, &handle_body::<16>(31));
                if case == 5 { park(Op::FUSE_RELEASE, 4, 5, &handle_body::<24>(73)); }
                let (node, fh) = match case {
                    0 => (3, 41), // Same fsync inode, different handle.
                    1 => (4, 31), // Same handle, even if the frame's inode differs.
                    2 => (2, 41), // The deferred OPEN still owns this inode.
                    5 => (4, 73), // A mandatory release keeps its handle alive.
                    6 => (4, 0), // No existing handle is named.
                    _ => (4, 41),
                };
                let opcode = if case == 7 { Op::FUSE_WRITE } else { Op::FUSE_READ };
                let size = frame(&mut receiver, opcode, 3, node, &handle_body::<40>(fh));
                let req = Request::new(sender.clone(), &aligned_sub_buf(&mut receiver, ALIGN)[..size]).unwrap();
                assert!(held.ingress(&req, true), "case {}", case);
                drop(req);
                held.hold(&mut receiver, size, sender.clone()).unwrap();
                held.replay(&mut dispatch, &mut receiver, Instant::now());
                assert!(dispatch.filesystem.calls.is_empty(), "case {}", case);
                assert!(held.interrupt(3).unwrap());
                let mut reply = [0; 16];
                assert_eq!(peer.recv(&mut reply).unwrap(), reply.len());
                assert_eq!(i32::from_ne_bytes(reply[4..8].try_into().unwrap()), -libc::EINTR);
                assert_eq!(u64::from_ne_bytes(reply[8..16].try_into().unwrap()), 3);
                if case == 5 { assert!(held.interrupt(4).unwrap()); }
                assert_eq!(held.fifo.iter().map(|f| f.unique).collect::<Vec<_>>(),
                    if case == 5 { vec![1, 2, 4] } else { vec![1, 2] });
            }
        }

        #[test]
        fn lost_mutation_turn_preserves_original_until_reserved() {
            let (mut dispatch, sender, peer) = dispatch();
            let mut held = Frames::default();
            let mut receiver = vec![0; 512 + ALIGN - 1];
            let mut args = 2_u64.to_ne_bytes().to_vec();
            args.extend_from_slice(b"left\0right\0");
            let n = frame(&mut receiver, Op::FUSE_RENAME, 7, 1, &args);
            let request = Request::new(sender.clone(), &aligned_sub_buf(&mut receiver, ALIGN)[..n]).unwrap();
            assert!(!held.ingress(&request, dispatch.filesystem.defer_mutations()));
            // Maintenance starts after the idle observation but before
            // parsing the mutation into an adapter command.
            dispatch.filesystem.manager = true;
            assert!(!Frames::reserve(&mut dispatch.filesystem, request.native_queue()));
            drop(request);
            held.hold(&mut receiver, n, sender).unwrap();
            let charge = held.charged;
            let now = Instant::now();
            held.replay(&mut dispatch, &mut receiver, now);
            assert_eq!(held.charged, charge);
            assert_eq!(held.front().unwrap().unique, 7);
            assert!(dispatch.filesystem.calls.is_empty());
            let (_, wake) = held.poll_plan(&dispatch.filesystem, false, receiver.len(), now).unwrap();
            assert_eq!(wake, now + RECHECK);
            dispatch.filesystem.manager = false;
            let early = wake - Duration::from_millis(1);
            assert_eq!(held.poll_plan(&dispatch.filesystem, false, receiver.len(), early).unwrap().1, wake);
            held.replay(&mut dispatch, &mut receiver, early);
            assert_eq!(held.charged, charge);
            assert_eq!(held.front().unwrap().unique, 7);
            assert!(dispatch.filesystem.calls.is_empty());
            assert!(!dispatch.filesystem.reserved);
            // A timer wake alone suffices: no arrival or completion frees
            // the frame; only a successful reservation does.
            held.replay(&mut dispatch, &mut receiver, wake);
            receive_reply(&peer, 7);
            assert_eq!(dispatch.filesystem.calls, [7]);
            assert_eq!(held.charged, 0);
            assert!(held.front().is_none());
            assert!(!dispatch.filesystem.reserved);
        }

        #[test]
        fn refused_disjoint_read_replays_from_the_original_tail_on_its_deadline() {
            let (mut dispatch, sender, peer) = dispatch();
            let mut held = Frames::default();
            let mut receiver = vec![0; 512 + ALIGN - 1];
            let capacity = receiver.len();
            let write = handle_body::<{ std::mem::size_of::<abi::fuse_write_in>() }>(12);
            let n = frame(&mut receiver, Op::FUSE_WRITE, 1, 2, &write);
            held.hold(&mut receiver, n, sender.clone()).unwrap();
            let charge = held.charged;
            let original = receiver.as_ptr();
            let mut read = handle_body::<{ std::mem::size_of::<abi::fuse_read_in>() }>(24);
            read[16..20].copy_from_slice(&8_u32.to_ne_bytes());
            let n = frame(&mut receiver, Op::FUSE_READ, 2, 4, &read);
            held.fail_hold_allocation = true;
            held.hold(&mut receiver, n, sender).unwrap();
            dispatch.filesystem.write_full = true;
            dispatch.filesystem.refuse_read = true;
            let now = Instant::now();
            held.replay(&mut dispatch, &mut receiver, now);
            let (full, wake) = held.poll_plan(&dispatch.filesystem, false, capacity, now).unwrap();
            assert!(full);
            assert_eq!(wake, now + RECHECK);
            dispatch.filesystem.refuse_read = false;
            held.replay(&mut dispatch, &mut receiver, now);
            assert!(dispatch.filesystem.calls.is_empty());
            assert!(held.owns_receiver());
            held.replay(&mut dispatch, &mut receiver, wake);
            let (reply, len) = receive_reply(&peer, 2);
            assert_eq!(&reply[16..len], b"disjoint");
            assert_eq!(receiver.as_ptr(), original);
            assert_eq!(held.charged, charge);
            assert_eq!(held.front().unwrap().unique, 1);
            assert_eq!(dispatch.filesystem.calls, [2]);
        }

        fn park_rename(held: &mut Frames, receiver: &mut Vec<u8>, sender: &crate::channel::ChannelSender) {
            let mut args = 2_u64.to_ne_bytes().to_vec();
            args.extend_from_slice(b"left\0right\0");
            let size = frame(receiver, Op::FUSE_RENAME, 1, 1, &args);
            let req = Request::new(sender.clone(), &aligned_sub_buf(receiver, ALIGN)[..size]).unwrap();
            assert!(held.ingress(&req, true));
            drop(req);
            held.hold(receiver, size, sender.clone()).unwrap();
        }

        #[test]
        fn attribute_read_can_pass_a_disjoint_edit_but_not_its_own_inode() {
            let (_, sender, _peer) = dispatch();
            let mut held = Frames::default();
            let mut receiver = vec![0; 512 + ALIGN - 1];
            let args = [0; std::mem::size_of::<abi::fuse_setattr_in>()];
            let size = frame(&mut receiver, Op::FUSE_SETATTR, 1, 2, &args);
            held.hold(&mut receiver, size, sender.clone()).unwrap();
            let mut query = vec![0; std::mem::size_of::<abi::fuse_getxattr_in>()];
            query.extend_from_slice(b"security.capability\0");
            for (id, node) in [(2, 2), (3, 3)] {
                let size = frame(&mut receiver, Op::FUSE_GETXATTR, id, node, &query);
                let req = Request::new(sender.clone(), &aligned_sub_buf(&mut receiver, ALIGN)[..size]).unwrap();
                assert!(req.attribute_view() && !req.spends_mutation_bypass());
                assert_eq!(held.ingress(&req, true), node == 2);
            }
        }

        #[test]
        fn finite_write_bypass_does_not_authorize_reads_past_opaque_rename() {
            let (mut dispatch, sender, peer) = dispatch();
            let mut held = Frames::default();
            let mut receiver = vec![0; 512 + ALIGN - 1];
            dispatch.filesystem.gated = true;
            park_rename(&mut held, &mut receiver, &sender);
            let next = 2 + u64::from(EDIT_BYPASS);
            let write_args = [0; std::mem::size_of::<abi::fuse_write_in>()];
            for id in 2..next + 1 {
                let size = frame(&mut receiver, Op::FUSE_WRITE, id, 3, &write_args);
                let req = Request::new(sender.clone(), &aligned_sub_buf(&mut receiver, ALIGN)[..size]).unwrap();
                assert_eq!(held.ingress(&req, true), id == next);
                if id == next {
                    drop(req);
                    held.hold(&mut receiver, size, sender.clone()).unwrap();
                } else {
                    held.record_bypass(&req);
                    req.dispatch(&mut dispatch);
                    receive_reply(&peer, id); // No completion refunds the debit.
                }
            }
            assert!(!held.poll_plan(&dispatch.filesystem, false, receiver.len(), Instant::now()).unwrap().0);
            let mut read_args = handle_body::<{ std::mem::size_of::<abi::fuse_read_in>() }>(42);
            read_args[16..20].copy_from_slice(&8_u32.to_ne_bytes());
            let size = frame(&mut receiver, Op::FUSE_READ, next + 1, 4, &read_args);
            let req = Request::new(sender.clone(), &aligned_sub_buf(&mut receiver, ALIGN)[..size]).unwrap();
            assert!(held.ingress(&req, true));
            drop(req);
            held.hold(&mut receiver, size, sender.clone()).unwrap();
            held.replay(&mut dispatch, &mut receiver, Instant::now());
            assert_eq!(held.front().map(|head| head.unique), Some(1));
            dispatch.filesystem.gated = false;
            for id in [1, next, next + 1] {
                held.replay(&mut dispatch, &mut receiver, Instant::now());
                receive_reply(&peer, id);
            }
            assert!(held.front().is_none());
        }

        #[test]
        fn mandatory_release_keeps_original_receiver_when_the_hold_cannot_allocate() {
            for opcode in [Op::FUSE_RELEASE, Op::FUSE_RELEASEDIR] {
                let (mut dispatch, sender, peer) = dispatch();
                let mut held = Frames::default();
                let mut receiver = vec![0; 512 + ALIGN - 1];
                let max = receiver.len();
                let original = receiver.as_ptr();
                dispatch.filesystem.gated = true;
                park_rename(&mut held, &mut receiver, &sender);
                let mut args = [0; 24];
                args[..8].copy_from_slice(&73_u64.to_ne_bytes());
                let size = frame(&mut receiver, opcode, 2, 1, &args);
                held.fail_hold_allocation = true;
                held.hold(&mut receiver, size, sender).unwrap();
                assert!(receiver.is_empty());
                assert_eq!(held.tail.as_ref().unwrap().raw.as_ptr(), original);
                assert!(held.poll_plan(&dispatch.filesystem, false, max, Instant::now()).unwrap().0);
                held.replay(&mut dispatch, &mut receiver, Instant::now());
                assert!(dispatch.filesystem.calls.is_empty());
                dispatch.filesystem.gated = false;
                held.replay(&mut dispatch, &mut receiver, Instant::now());
                receive_reply(&peer, 1);
                assert!(receiver.is_empty());
                held.replay(&mut dispatch, &mut receiver, Instant::now());
                receive_reply(&peer, 2);
                assert_eq!(dispatch.filesystem.calls, [1, 2]);
                assert_eq!((receiver.as_ptr(), receiver.len()), (original, max));
            }
        }

        #[test]
        fn interrupt_cannot_retire_a_queued_release_without_its_callback() {
            let (mut dispatch, sender, peer) = dispatch();
            let mut held = Frames::default();
            let mut receiver = vec![0; 512 + ALIGN - 1];
            let original = receiver.as_ptr();
            let mut args = [0; 24];
            args[..8].copy_from_slice(&73_u64.to_ne_bytes());
            let size = frame(&mut receiver, Op::FUSE_RELEASE, 2, 1, &args);
            held.hold(&mut receiver, size, sender).unwrap();
            assert_ne!(receiver.as_ptr(), original);
            assert_eq!(held.front().unwrap().raw.as_ptr(), original);
            assert!(held.interrupt(2).unwrap());
            assert_eq!(held.front().map(|head| head.unique), Some(2));
            held.replay(&mut dispatch, &mut receiver, Instant::now());
            receive_reply(&peer, 2);
            assert_eq!(dispatch.filesystem.calls, [2]);
        }
    }
}

struct DispatchDemand<'a>(&'a AtomicBool);

impl<'a> DispatchDemand<'a> {
    fn enter(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for DispatchDemand<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SessionACL {
    All,
    RootAndOwner,
    Owner,
}

#[derive(Debug, Default)]
pub(crate) struct SessionReadiness {
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    pub(crate) expire_only: std::sync::atomic::AtomicBool,
    carrier_failed: AtomicBool,
    loop_stopped: AtomicBool,
    initialized: Mutex<bool>,
    changed: Condvar,
}

impl SessionReadiness {
    fn mark_initialized(&self) {
        let mut initialized = match self.initialized.lock() {
            Ok(initialized) => initialized,
            Err(poisoned) => poisoned.into_inner(),
        };
        *initialized = true;
        self.changed.notify_all();
    }

    fn wait_until_initialized(&self, timeout: Duration) -> io::Result<bool> {
        let initialized = self
            .initialized
            .lock()
            .map_err(|_| io::Error::other("FUSE session readiness lock was poisoned"))?;
        let (initialized, _) = self
            .changed
            .wait_timeout_while(initialized, timeout, |initialized| !*initialized)
            .map_err(|_| io::Error::other("FUSE session readiness wait was poisoned"))?;
        Ok(*initialized)
    }
}

#[derive(Debug)]
pub(crate) struct DispatchState<FS: Filesystem> {
    /// Filesystem operation implementations
    pub(crate) filesystem: FS,
    /// Whether to restrict access to owner, root + owner, or unrestricted
    /// Used to implement allow_root and auto_unmount
    pub(crate) allowed: SessionACL,
    /// User that launched the fuser process
    pub(crate) session_owner: u32,
    /// FUSE protocol major version
    pub(crate) proto_major: u32,
    /// FUSE protocol minor version
    pub(crate) proto_minor: u32,
    /// True if the filesystem is initialized (init operation done)
    pub(crate) initialized: bool,
    #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
    pub(crate) syncfs_requested: bool,
    /// Completion boundary for a background session's successful FUSE INIT.
    pub(crate) readiness: Arc<SessionReadiness>,
    /// Result of the single filesystem teardown, including a kernel DESTROY.
    pub(crate) destroy_result: Option<Result<(), i32>>,
    /// Whether the WritebackCache mount option was set
    #[cfg(feature = "abi-7-23")]
    pub(crate) wants_writeback_cache: bool,
    /// An exact guest persona and the maximum transfer size for that carrier.
    pub(crate) guest: Option<(u32, u32, u32)>,
    /// Registry of in-flight abort handles keyed by request unique
    abort_registry: AbortRegistry,
    #[cfg(all(target_os = "linux", feature = "test-receive-gate"))]
    pub(crate) test_interrupt_fsync: bool,
}

impl<FS: Filesystem> DispatchState<FS> {
    pub(crate) fn new(
        filesystem: FS,
        allowed: SessionACL,
        session_owner: u32,
        _wants_writeback_cache: bool,
        guest: Option<(u32, u32, u32)>,
    ) -> Self {
        Self {
            filesystem,
            allowed,
            session_owner,
            guest,
            abort_registry: AbortRegistry::default(),
            #[cfg(all(target_os = "linux", feature = "test-receive-gate"))]
            test_interrupt_fsync: false,
            proto_major: 0,
            proto_minor: 0,
            initialized: false,
            #[cfg(feature = "abi-7-23")]
            wants_writeback_cache: _wants_writeback_cache,
            #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
            syncfs_requested: false,
            readiness: Arc::new(SessionReadiness::default()),
            destroy_result: None,
        }
    }

    pub(crate) fn destroy_once(&mut self) {
        if self.destroy_result.is_none() {
            #[cfg(target_os = "linux")]
            if self.guest.is_none() {
                self.readiness.loop_stopped.store(true, Ordering::Release);
            }
            // If the callback unwinds, Drop must neither retry it nor mark
            // it successful. The background guard reports the panic.
            self.destroy_result = Some(Err(libc::EIO));
            self.destroy_result = Some(self.filesystem.destroy());
        }
    }

    #[cfg(all(target_os = "linux", target_endian = "little", feature = "abi-7-16"))]
    pub(crate) fn restart_guest_mount(&mut self) {
        debug_assert!(self.guest.is_some() && self.destroy_result == Some(Ok(())));
        self.initialized = false;
        self.proto_major = 0;
        self.proto_minor = 0;
        self.readiness = Arc::new(SessionReadiness::default());
        self.abort_registry = AbortRegistry::default();
        #[cfg(all(target_os = "linux", feature = "abi-7-31"))]
        {
            self.syncfs_requested = false;
        }
        self.destroy_result = None;
    }

    /// Register a blocking operation and obtain an [`AbortHandle`].
    ///
    /// The caller should poll `handle.is_aborted()` inside any wait/retry
    /// loop and return `EINTR` when signalled.
    pub fn register_abort(&mut self, unique: u64) -> AbortHandle {
        self.abort_registry.register(unique)
    }

    /// Return a shared handle for clearing an abort registration when a
    /// deferred reply is sent.
    pub(crate) fn abort_registry(&self) -> AbortRegistry {
        self.abort_registry.clone()
    }

    /// Signal and remove the abort handle for `unique`.
    ///
    /// Called when the kernel delivers FUSE_INTERRUPT for the given
    /// request.  Returns `true` when a handle was found and signalled.
    pub(crate) fn signal_abort(&mut self, unique: u64) -> bool {
        self.abort_registry.signal(unique)
    }

    pub(crate) fn mark_initialized(&self) {
        self.readiness.mark_initialized();
    }
}

impl<FS: Filesystem> Drop for DispatchState<FS> {
    fn drop(&mut self) {
        // The host Session reports its own outcome, while a generic guest
        // dispatcher also needs to retire its in-memory state when dropped.
        if self.guest.is_some() {
            self.destroy_once();
        }
    }
}

/// A mounted host kernel session.
#[derive(Debug)]
pub struct Session<FS: Filesystem> {
    dispatch: DispatchState<FS>,
    /// Communication channel to the kernel driver
    ch: Channel,
    /// Handle to the mount.  Dropping this unmounts.
    mount: Arc<Mutex<Option<Mount>>>,
    /// Mount point
    mountpoint: PathBuf,
}

#[cfg(target_os = "linux")]
fn native_mount_options(options: &[MountOption], ceiling: Option<u32>)
    -> io::Result<std::borrow::Cow<'_, [MountOption]>>
{
    use std::borrow::Cow;
    let Some(max) = ceiling else { return Ok(Cow::Borrowed(options)); };
    if max == 0 || max as usize > MAX_WRITE_SIZE || options.iter().any(|option| match option {
        MountOption::MaxRead(_) => true,
        MountOption::CUSTOM(text) => text.split(',').any(|part| {
            part.trim().split('=').next().is_some_and(|key| key.trim() == "max_read")
        }),
        _ => false,
    }) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid or conflicting native FUSE I/O ceiling"));
    }
    let mut native = options.to_vec();
    native.push(MountOption::MaxRead(max));
    Ok(Cow::Owned(native))
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn native_mount_sets_read_limit_without_accepting_an_override() {
    let ordinary = [MountOption::RO];
    assert_eq!(native_mount_options(&ordinary, None).unwrap().as_ref(), &ordinary);
    assert_eq!(native_mount_options(&ordinary, Some(512 * 1024)).unwrap().as_ref(),
        &[MountOption::RO, MountOption::MaxRead(512 * 1024)]);
    for conflicting in [MountOption::MaxRead(1), MountOption::CUSTOM("default_permissions,max_read=1048576".into())] {
        assert_eq!(native_mount_options(&[conflicting], Some(512 * 1024)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput);
    }
}

impl<FS: Filesystem> Session<FS> {
    /// Create a new session by mounting the given filesystem to the given mountpoint
    pub fn new(
        filesystem: FS,
        mountpoint: &Path,
        options: &[MountOption],
    ) -> io::Result<Session<FS>> {
        info!("Mounting {}", mountpoint.display());
        #[cfg(target_os = "linux")]
        let native_options = native_mount_options(options, filesystem.native_max_write())?;
        #[cfg(target_os = "linux")]
        let options = native_options.as_ref();
        // If AutoUnmount is requested, but not AllowRoot or AllowOther we enforce the ACL
        // ourself and implicitly set AllowOther because fusermount needs allow_root or allow_other
        // to handle the auto_unmount option
        let (file, mount) = if options.contains(&MountOption::AutoUnmount)
            && !(options.contains(&MountOption::AllowRoot)
                || options.contains(&MountOption::AllowOther))
        {
            warn!("Given auto_unmount without allow_root or allow_other; adding allow_other, with userspace permission handling");
            let mut modified_options = options.to_vec();
            modified_options.push(MountOption::AllowOther);
            Mount::new(mountpoint, &modified_options)?
        } else {
            Mount::new(mountpoint, options)?
        };

        Ok(Self::with_channel(filesystem, mountpoint, options, file, Some(mount)))
    }

    /// Attach a blocking Linux session and serve until its stop descriptor
    /// is readable or the kernel disconnects. Only the operator can unmount
    /// this session; stopping or dropping it just closes the FUSE channel.
    #[cfg(target_os = "linux")]
    pub fn serve_with_operator_unmount(
        filesystem: FS,
        mountpoint: &Path,
        options: &[MountOption],
        stop: BorrowedFd<'_>,
    ) -> io::Result<()> {
        info!("Mounting {}", mountpoint.display());
        let native_options = native_mount_options(options, filesystem.native_max_write())?;
        let options = native_options.as_ref();
        let file = crate::mnt::mount_for_operator(mountpoint, options)?;
        Self::with_channel(filesystem, mountpoint, options, file, None).run_inner(Some(stop))
    }

    fn with_channel(
        filesystem: FS,
        mountpoint: &Path,
        options: &[MountOption],
        file: Arc<std::fs::File>,
        mount: Option<Mount>,
    ) -> Self {
        let ch = Channel::new(file);
        let allowed = if options.contains(&MountOption::AllowRoot) {
            SessionACL::RootAndOwner
        } else if options.contains(&MountOption::AllowOther) {
            SessionACL::All
        } else {
            SessionACL::Owner
        };
        #[cfg(feature = "abi-7-23")]
        let wants_writeback_cache = options.contains(&MountOption::WritebackCache);
        #[cfg(not(feature = "abi-7-23"))]
        let wants_writeback_cache = false; // suppress unused warning

        Session {
            dispatch: DispatchState::new(
                filesystem,
                allowed,
                unsafe { libc::geteuid() },
                wants_writeback_cache,
                None,
            ),
            ch,
            mount: Arc::new(Mutex::new(mount)),
            mountpoint: mountpoint.to_owned(),
        }
    }

    /// Return path of the mounted filesystem
    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    /// Run the session loop that receives kernel requests and dispatches them to method
    /// calls into the filesystem. This read-dispatch-loop is non-concurrent to prevent
    /// having multiple buffers (which take up much memory), but the filesystem methods
    /// may run concurrent by spawning threads.
    pub fn run(&mut self) -> io::Result<()> {
        self.run_inner(None)
    }

    fn run_inner(&mut self, stop: Option<BorrowedFd<'_>>) -> io::Result<()> {
        let run = self.run_loop(
            stop,
            #[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
            None,
        );
        // Destroy can wait behind another carrier's startup. Readiness must
        // reflect the stopped request loop before teardown completes.
        self.dispatch.readiness.loop_stopped.store(true, Ordering::Release);
        if let Err(err) = &run {
            // A stopped session must reach destroy and return to the holder
            // even if its Linux stderr pipe has no reader making progress.
            tidefs_diagnostic_output::message(format_args!(
                "FUSE session run loop exiting on mount {}: {err}",
                self.mountpoint.display()
            ));
        }
        self.dispatch.destroy_once();
        let destroy = self
            .dispatch
            .destroy_result
            .expect("FUSE teardown completed");
        let destroy = destroy.map_err(|errno| {
            io::Error::other(format!(
                "FUSE filesystem teardown: {}",
                io::Error::from_raw_os_error(errno)
            ))
        });
        match (run, destroy) {
            (Err(run), Err(destroy)) => {
                Err(io::Error::other(format!("{run}; additionally {destroy}")))
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    /// Run the native loop with a pre-receive callback for private carrier tests.
    #[cfg(all(target_os = "linux", feature = "test-receive-gate"))]
    #[doc(hidden)]
    pub fn run_with_test_receive_gate(&mut self, gate: TestReceiveGate<FS>) -> io::Result<()> {
        self.dispatch.test_interrupt_fsync = true;
        let result = self.run_loop(None, Some(gate));
        self.dispatch.test_interrupt_fsync = false;
        result
    }

    fn run_loop(
        &mut self,
        stop: Option<BorrowedFd<'_>>,
        #[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
        receive_gate: Option<TestReceiveGate<FS>>,
    ) -> io::Result<()> {
        let demand = self.dispatch.filesystem.request_demand();
        // Ordinary requests use one reusable receive buffer. Only an
        // undispatched frame buys temporary storage in the bounded FIFO.
        let limit = BUFFER_SIZE;
        #[cfg(target_os = "linux")]
        let limit = self.dispatch.filesystem.native_max_write().map_or(limit, |max| {
            (max as usize).clamp(128 * 1024, MAX_WRITE_SIZE) + 4096
        });
        let alignment = std::mem::align_of::<abi::fuse_in_header>();
        let mut buffer = vec![0; limit + alignment - 1];
        #[cfg(target_os = "linux")]
        let mut held = deferred::Frames::default();
        #[cfg(target_os = "linux")]
        let mut polling = false;
        #[cfg(target_os = "linux")]
        let complete_ready = |fs: &mut FS, ready| {
            let _demand = demand.as_deref().map(DispatchDemand::enter);
            fs.complete_ready(ready)
        };
        loop {
            #[cfg(target_os = "linux")]
            let completion = {
                let sources = if self.dispatch.initialized && self.dispatch.destroy_result.is_none() {
                    self.dispatch.filesystem.completion_sources()
                } else {
                    CompletionSources::default()
                };
                let paused = sources.pause_input && (sources.deadline.is_some()
                    || sources.read.iter().chain(&sources.write).any(Option::is_some));
                let plan = held.poll_plan(&self.dispatch.filesystem, paused, limit + alignment - 1, Instant::now());
                if !polling
                    && (plan.is_some() || stop.is_some() || sources.liveness.is_some()
                        || sources.deadline.is_some()
                        || sources.read.iter().chain(&sources.write).any(Option::is_some))
                {
                    // A request can disappear between poll and read. Yield back
                    // to poll on EAGAIN, even after the last completion.
                    self.ch.set_nonblocking()?;
                    polling = true;
                }
                if polling {
                    match self.ch.wait_for_ingress(stop, sources, plan)? {
                        SessionEvent::Stop => break,
                        SessionEvent::DeviceFault if held.owns_receiver() => {
                            // No scratch read over the retained frame. The
                            // held originals and filesystem take teardown.
                            return Err(io::Error::other("FUSE device failed with a retained receive buffer"));
                        }
                        SessionEvent::DeviceFault => None,
                        SessionEvent::Reconsider => {
                            if !paused {
                                let _demand = demand.as_deref().map(DispatchDemand::enter);
                                held.replay(&mut self.dispatch, &mut buffer, Instant::now());
                            }
                            continue;
                        }
                        SessionEvent::Kernel(completion) => completion,
                        SessionEvent::Completion(ready) => {
                            complete_ready(&mut self.dispatch.filesystem, ready)?;
                            continue;
                        }
                    }
                } else {
                    None
                }
            };
            #[cfg(not(target_os = "linux"))]
            if let Some(fd) = stop {
                if !self.ch.request_ready(fd)? {
                    break;
                }
            }
            #[cfg(all(target_os = "linux", any(test, feature = "test-receive-gate")))]
            if let Some(gate) = receive_gate {
                gate(&mut self.dispatch.filesystem, self.ch.test_fd())?;
            }
            // Read the next request from the given channel to kernel driver
            // The kernel driver makes sure that we get exactly one request per read
            let buf = &mut aligned_sub_buf(buffer.deref_mut(), alignment)[..limit];
            match self.ch.receive(buf) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "FUSE device closed",
                    ))
                }
                Ok(size) => match Request::from_receive_buffer(self.ch.sender(), buf, size) {
                    // Dispatch request
                    Some(req) => {
                        let _demand = demand.as_deref().map(DispatchDemand::enter);
                        // Linux queues interrupts ahead of ordinary requests.
                        // Do not carry a snapshot across an interrupt or destroy;
                        // it can remove or replace the exact sources we polled.
                        // With ordinary ingress, give each side one turn without
                        // another poll or another receive buffer.
                        #[cfg(target_os = "linux")]
                        if let Some(ready) = completion.filter(|_| !req.is_interrupt_or_destroy()) {
                            self.dispatch.filesystem.complete_ready(ready)?;
                        }
                        #[cfg(target_os = "linux")]
                        if self.dispatch.initialized && self.dispatch.destroy_result.is_none() {
                            if let Some(target) = req.deferred_target() {
                                // Never cancel an adapter job through this FIFO.
                                // A hit consumes the interrupt with the original
                                // unique's EINTR; a miss uses normal EAGAIN/abort.
                                if held.interrupt(target)? { continue; }
                            }
                            let queue = req.native_queue();
                            if held.ingress(&req, self.dispatch.filesystem.defer_mutations())
                                || (req.namespace_view() && self.dispatch.filesystem.defer_namespace_views())
                                || (req.attribute_view() && self.dispatch.filesystem.defer_attribute_view(req.deferred_scope().0))
                                || !deferred::Frames::reserve(&mut self.dispatch.filesystem, queue)
                            {
                                drop(req);
                                held.hold(&mut buffer, size, self.ch.sender())?;
                                continue;
                            }
                            held.record_bypass(&req);
                            deferred::Frames::dispatch_reserved(&req, &mut self.dispatch, queue);
                        } else {
                            req.dispatch(&mut self.dispatch);
                        }
                        #[cfg(not(target_os = "linux"))]
                        req.dispatch(&mut self.dispatch);
                        #[cfg(target_os = "linux")]
                        if self.dispatch.destroy_result.is_some() {
                            break;
                        }
                    }
                    None => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid FUSE request",
                        ))
                    }
                },
                Err(err) => match err.raw_os_error() {
                    // A request disappeared, read was interrupted, or the device
                    // is no longer readable. Service the wake we already sampled.
                    Some(ENOENT | EINTR | EAGAIN) => {
                        #[cfg(target_os = "linux")]
                        if let Some(ready) = completion {
                            complete_ready(&mut self.dispatch.filesystem, ready)?;
                        }
                        continue;
                    }
                    // Normal unmount. If abort errors were negotiated, an
                    // aborted Linux connection instead reports ECONNABORTED.
                    Some(ENODEV) => break,
                    // Linux may report ECONNABORTED when unmount closes the
                    // processing queue after a read has selected a request.
                    // Read the same device once more. A disconnected input
                    // queue returns ENODEV on unmount, but keeps returning
                    // ECONNABORTED after a negotiated fusectl abort.
                    #[cfg(target_os = "linux")]
                    Some(libc::ECONNABORTED)
                        if self.ch.receive(buf).err().and_then(|next| next.raw_os_error())
                            == Some(ENODEV) => break,
                    // Unhandled error
                    _ => return Err(err),
                },
            }
        }
        Ok(())
    }

    /// Register a blocking operation and obtain an [`AbortHandle`].
    ///
    /// The caller should poll `handle.is_aborted()` inside any wait/retry
    /// loop and return `EINTR` when signalled.
    pub fn register_abort(&mut self, unique: u64) -> AbortHandle {
        self.dispatch.register_abort(unique)
    }

    /// Unmount the filesystem
    /// Safety: Mutex lock on mount handle. Since this is called
    /// from the owning Session, no other thread can poison this lock.
    #[allow(clippy::unwrap_used)]
    pub fn unmount(&mut self) {
        drop(std::mem::take(&mut *self.mount.lock().unwrap()));
    }

    /// Returns an object that can be used to send notifications to the kernel
    #[cfg(feature = "abi-7-11")]
    pub fn notifier(&self) -> Notifier {
        Notifier::new(self.ch.sender(), Arc::clone(&self.dispatch.readiness))
    }
}

fn aligned_sub_buf(buf: &mut [u8], alignment: usize) -> &mut [u8] {
    let off = alignment - (buf.as_ptr() as usize) % alignment;
    if off == alignment {
        buf
    } else {
        &mut buf[off..]
    }
}

impl<FS: 'static + Filesystem + Send> Session<FS> {
    /// Run the session loop in a background thread
    pub fn spawn(self) -> io::Result<BackgroundSession> {
        BackgroundSession::new(self)
    }
}

impl<FS: Filesystem> Drop for Session<FS> {
    fn drop(&mut self) {
        self.dispatch.readiness.loop_stopped.store(true, Ordering::Release);
        if self.dispatch.destroy_result.is_none() {
            self.dispatch.destroy_once();
            if let Some(Err(errno)) = self.dispatch.destroy_result {
                warn!(
                    "FUSE filesystem teardown at {}: {}",
                    self.mountpoint().display(),
                    io::Error::from_raw_os_error(errno)
                );
            }
        }
        info!("Unmounted {}", self.mountpoint().display());
    }
}

/// The background session data structure
pub struct BackgroundSession {
    /// Path of the mounted filesystem
    pub mountpoint: PathBuf,
    /// Thread guard of the background session
    pub guard: JoinHandle<io::Result<()>>,
    /// Successful kernel FUSE INIT completion shared with the session thread.
    readiness: Arc<SessionReadiness>,
    /// Object for creating Notifiers for client use
    #[cfg(feature = "abi-7-11")]
    sender: ChannelSender,
    /// Ensures the filesystem is unmounted when the session ends
    _mount: Mount,
}

impl BackgroundSession {
    /// Create a new background session for the given session by running its
    /// session loop in a background thread. If the returned handle is dropped,
    /// the filesystem is unmounted and the given session ends.
    pub fn new<FS: Filesystem + Send + 'static>(se: Session<FS>) -> io::Result<BackgroundSession> {
        let mountpoint = se.mountpoint().to_path_buf();
        #[cfg(feature = "abi-7-11")]
        let sender = se.ch.sender();
        let readiness = Arc::clone(&se.dispatch.readiness);
        // Take the fuse_session, so that we can unmount it
        // Safety: Mutex lock is infallible unless the lock is poisoned by a panic
        // in another thread. Since this is the initialization path, no other
        // thread holds the lock.
        #[allow(clippy::unwrap_used)]
        let mount = std::mem::take(&mut *se.mount.lock().unwrap());
        let mount = mount.ok_or_else(|| io::Error::from_raw_os_error(libc::ENODEV))?;
        let thread_readiness = Arc::clone(&readiness);
        let guard = thread::spawn(move || {
            // Include filesystem destruction in the session's terminal result.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let mut se = se;
                se.run()
            }))
            .unwrap_or_else(|_| Err(io::Error::other("FUSE session thread panicked")));
            if result.is_err() {
                thread_readiness
                    .carrier_failed
                    .store(true, Ordering::Release);
            }
            result
        });
        Ok(BackgroundSession {
            mountpoint,
            guard,
            readiness,
            #[cfg(feature = "abi-7-11")]
            sender,
            _mount: mount,
        })
    }

    /// Wait until the kernel FUSE INIT request has been accepted.
    ///
    /// Returning `Ok(true)` means the filesystem's `init` callback succeeded.
    /// `Ok(false)` means the timeout elapsed first. A caller should also inspect
    /// [`Self::guard`] when distinguishing a slow handshake from early exit.
    pub fn wait_until_initialized(&self, timeout: Duration) -> io::Result<bool> {
        self.readiness.wait_until_initialized(timeout)
    }

    /// Report a terminal carrier error without taking ownership of the session.
    pub fn carrier_failed(&self) -> bool {
        self.readiness.carrier_failed.load(Ordering::Acquire)
    }

    /// Report that the request loop has stopped, even if teardown is pending.
    pub fn request_loop_stopped(&self) -> bool {
        self.readiness.loop_stopped.load(Ordering::Acquire)
    }

    /// Unmount, join the background thread and return its terminal result.
    pub fn join(self) -> io::Result<()> {
        let Self {
            mountpoint,
            guard,
            readiness: _,
            #[cfg(feature = "abi-7-11")]
                sender: _,
            _mount,
        } = self;
        drop(_mount);
        let result = guard
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("FUSE session thread panicked")));
        if let Err(error) = &result {
            eprintln!(
                "FUSE background session on {} exited with error: {error}",
                mountpoint.display()
            );
        }
        result
    }

    /// Returns an object that can be used to send notifications to the kernel
    #[cfg(feature = "abi-7-11")]
    pub fn notifier(&self) -> Notifier {
        Notifier::new(self.sender.clone(), Arc::clone(&self.readiness))
    }
}

// replace with #[derive(Debug)] if Debug ever gets implemented for
// thread_scoped::JoinGuard
impl fmt::Debug for BackgroundSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        write!(
            f,
            "BackgroundSession {{ mountpoint: {:?}, guard: JoinGuard<()> }}",
            self.mountpoint
        )
    }
}
