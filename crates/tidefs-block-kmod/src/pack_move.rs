// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Native single-flight exact-replica job. Only the worker publishes. No
//! persistent lease, arbitrary path lookup, filesystem unlink or raw fallback.
use super::pack_pages::{Pages, Source};
use core::{
    ptr::NonNull,
    sync::atomic::{AtomicPtr, Ordering},
};
use kernel::{
    bindings,
    error::code,
    new_mutex,
    prelude::*,
    sync::{rcu, Arc, Mutex},
    uaccess::{UserPtr, UserSlice},
    workqueue::Queue,
};
// The userspace ioctl client compiles this same wire contract.
#[allow(dead_code)]
#[path = "../../tidefs-linux-fsverity/src/pack_move_wire.rs"]
mod wire;
pub(super) use wire::{STATUS, SUBMIT};
extern "C" {
    fn synchronize_rcu();
    fn capable(cap: i32) -> bool;
    fn get_random_bytes(buf: *mut core::ffi::c_void, len: usize);
    fn alloc_workqueue_noprof(
        name: *const core::ffi::c_char,
        flags: u32,
        max_active: i32,
        ...
    ) -> *mut bindings::workqueue_struct;
    fn destroy_workqueue(q: *mut bindings::workqueue_struct);
}
struct Worker(NonNull<bindings::workqueue_struct>);
// SAFETY: queue submission is thread-safe. Drop drains all callbacks. They
// only capture Arc<Core>, never Worker, so cannot destroy their own queue.
unsafe impl Sync for Worker {}
unsafe impl Send for Worker {}
impl Drop for Worker {
    fn drop(&mut self) {
        unsafe { destroy_workqueue(self.0.as_ptr()) };
    }
}
struct Job {
    dev: u64,
    epoch: u64,
    ino: u64,
    publishes: u64,
    error: i32,
    busy: bool,
}
#[pin_data]
struct Core {
    active: ActiveOwner,
    id: [u8; 32],
    instance: [u8; 16],
    sectors: u64,
    #[pin]
    job: Mutex<Job>,
}
// The sole owning KBox behind active is either dropped after a grace period
// or at final device teardown after the queue and all Core refs have drained.
impl Drop for ActiveOwner {
    fn drop(&mut self) {
        let p = *self.0.get_mut();
        if !p.is_null() {
            unsafe { drop(KBox::from_raw(p)) };
        }
    }
}
struct ActiveOwner(AtomicPtr<Pages>);
pub(super) struct Live {
    worker: Worker,
    core: Arc<Core>,
}
impl Live {
    pub(super) fn new(fd: u32, sectors: u64, id: [u8; 32]) -> Result<Self> {
        let page = KBox::new(Pages::build(Source::from_fd(fd)?, sectors, id)?, GFP_KERNEL)?;
        let ino = page.ino;
        let dev = page.dev;
        let mut instance = [0; 16];
        // SAFETY: fixed destination, size equals its full writable extent.
        unsafe { get_random_bytes(instance.as_mut_ptr().cast(), instance.len()) };
        let core = Arc::pin_init(
            pin_init!(Core {
                active: ActiveOwner(AtomicPtr::new(core::ptr::null_mut())),
                id, instance, sectors,
                job <- new_mutex!(Job { epoch: 1, ino, dev, publishes: 0, error: 0, busy: false }, "tidefs:pack-move"),
            }),
            GFP_KERNEL,
        )?;
        core.active.0.store(KBox::into_raw(page), Ordering::Release);
        // SAFETY: static, NUL-terminated literal without format arguments.
        let worker = Worker(
            NonNull::new(unsafe { alloc_workqueue_noprof(c"tidefs_pack_move".as_ptr(), 0, 1) })
                .ok_or(code::ENOMEM)?,
        );
        Ok(Self { worker, core })
    }
    pub(super) fn read(&self, sector: u64, out: &mut [u8]) -> Result {
        let _rcu = rcu::Guard::new();
        let ptr = self.core.active.0.load(Ordering::Acquire);
        // SAFETY: published before registration; a replaced object cannot
        // drop before synchronize_rcu returns. Never sleep while reading it.
        unsafe { &*ptr }.read(sector, out)
    }
    pub(super) fn control(&self, cmd: u32, arg: usize) -> Result {
        // SAFETY: capable() checks CAP_SYS_ADMIN in the initial user namespace.
        if !unsafe { capable(21) } {
            return Err(code::EPERM);
        }
        let u = UserPtr::from_addr(arg);
        if cmd == STATUS {
            let b = {
                let j = self.core.job.lock();
                wire::Status {
                    instance: self.core.instance,
                    epoch: j.epoch,
                    inode: j.ino,
                    publishes: j.publishes,
                    last_error: j.error,
                    busy: j.busy,
                    sectors: self.core.sectors,
                    device: j.dev,
                }
                .encode()
            };
            return UserSlice::new(u, b.len()).writer().write_slice(&b);
        }
        if cmd != SUBMIT {
            return Err(code::ENOTTY);
        }
        let mut b = [0; 40];
        UserSlice::new(u, b.len()).reader().read_slice(&mut b)?;
        let req = wire::Request::decode(&b).ok_or(code::EINVAL)?;
        if req.instance != self.core.instance {
            return Err(code::EINVAL);
        }
        let candidate = Source::from_fd(req.fd)?;
        let mut j = self.core.job.lock();
        if req.epoch != j.epoch {
            return Err(Error::from_errno(-(bindings::ESTALE as i32)));
        }
        if j.busy {
            return Err(code::EBUSY);
        }
        let ticket = j.epoch.checked_add(1).ok_or(code::EOVERFLOW)?;
        let core = self.core.clone();
        // SAFETY: the calling block description pins the live device/queue.
        unsafe { Queue::from_raw(self.worker.0.as_ptr()) }
            .try_spawn(GFP_KERNEL, move || core.run(candidate, ticket))?;
        j.busy = true;
        j.epoch = ticket;
        j.error = 0;
        Ok(())
    }
}
impl Core {
    fn run(&self, src: Source, ticket: u64) {
        let result = Pages::build(src, self.sectors, self.id)
            .and_then(|p| KBox::new(p, GFP_KERNEL).map_err(Into::into));
        let mut j = self.job.lock();
        let current = ticket == j.epoch && j.busy;
        let next = match result {
            Ok(p) => p,
            Err(e) => {
                if current {
                    j.error = e.to_errno();
                    j.busy = false;
                }
                return;
            }
        };
        let old = self.active.0.load(Ordering::Acquire);
        // SAFETY: only this job can swap the pointer; device holds Core.
        let distinct = !next.same_inode(unsafe { &*old });
        if !include!("pack_move_guard.in") {
            if current {
                j.error = -(bindings::EALREADY as i32);
                j.busy = false;
            }
            return;
        }
        let ino = next.ino;
        let dev = next.dev;
        let old = self.active.0.swap(KBox::into_raw(next), Ordering::AcqRel);
        j.ino = ino;
        j.dev = dev;
        j.publishes += 1;
        drop(j);
        // SAFETY: readers only borrow inside an RCU section. After the grace
        // period the dedicated worker is the sole owner of the displaced box.
        let retired = unsafe {
            synchronize_rcu();
            KBox::into_inner(KBox::from_raw(old))
        };
        // NativeReplicaMove.success_after_own_release: a successful idle
        // status follows page release and synchronous drop of our file pin.
        retired.release_retired();
        self.job.lock().busy = false;
    }
}
