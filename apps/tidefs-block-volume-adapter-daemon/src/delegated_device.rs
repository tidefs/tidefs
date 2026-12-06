// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Fresh Linux ublk attachment for one exclusively mediated writer. Library
//! entry point; no implicit certificate enrollment or reopening an old device.
use crate::{storage_backend::*, ublk_control_open::run_ublk_live_device};
use std::{
    cell::Cell,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use tidefs_block_volume_adapter_core::BlockVolumeCompletionClass::Completed;
use tidefs_delegation_rpc::{GrantOffer, Holder, INLINE_BLOCK_BYTES as BLOCK};
use tidefs_pool_log::{
    write_rpc::{BlockQueue, Client, RecallPoll},
    VOLUME_BYTES,
};
use tokio::runtime::Runtime;
fn runtime() -> io::Result<Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}
fn slots(first: u64) -> impl Iterator<Item = u64> {
    (0..3).map(move |d| (first - 1 + d) % 3 + 1)
}
fn geometry() -> BlockDeviceGeometry {
    BlockDeviceGeometry {
        block_size_bytes: BLOCK,
        block_count: VOLUME_BYTES as usize / BLOCK,
        discard_granularity_blocks: 0,
        logical_sector_size: BLOCK as u64,
        physical_sector_size: BLOCK as u64,
        optimal_io_size: BLOCK as u64,
        min_io_size: BLOCK as u64,
        alignment_offset: 0,
    }
}
struct Device<'a> {
    queue: BlockQueue<'a>,
    rt: Runtime,
    slot: Cell<u64>,
    shutdown: Arc<AtomicBool>,
}
impl BlockVolumeStorageBackend for Device<'_> {
    fn fresh_only_max_io(&self) -> Option<u32> {
        Some(BLOCK as u32)
    }
    fn geometry(&self) -> BlockDeviceGeometry {
        geometry()
    }
    fn read_blocks(
        &self,
        start: usize,
        count: usize,
        size: usize,
    ) -> Result<BackendReadResult, BackendError> {
        if count != 1 || size != BLOCK {
            return Err(BackendError::MisalignedRange);
        }
        let mut b = vec![0; BLOCK];
        let mut last = io::Error::other("no readable voter");
        for id in slots(self.slot.get()) {
            match self.rt.block_on(self.queue.read(id, start, &mut b)) {
                Ok(()) => {
                    self.slot.set(id);
                    return Ok(BackendReadResult {
                        payload: Some(b),
                        completion_class: Completed,
                    });
                }
                Err(e) => last = e,
            }
        }
        Err(last.into())
    }
    fn write_blocks(
        &mut self,
        start: usize,
        b: &[u8],
        size: usize,
    ) -> Result<BackendWriteResult, BackendError> {
        if size != BLOCK || b.len() != BLOCK {
            return Err(BackendError::MisalignedRange);
        }
        if self.queue.pending() {
            return Err(BackendError::BackingStoreUnavailable);
        }
        let first = self.slot.get();
        let mut result = self.rt.block_on(self.queue.write(first, start, b));
        // A lost data reply does not imply the original voter's independent
        // receipt route is down. Check its applied history before asking
        // another voter to retry. A miss does not finish the pending write.
        if result.is_err() && self.queue.pending() {
            match self.rt.block_on(self.queue.reconcile(first)) {
                Ok(Some(outcome)) => result = Ok(outcome),
                Ok(None) => (),
                Err(e) => result = Err(e),
            }
        }
        let mut used = first;
        for id in slots(first).skip(1) {
            if result.is_ok() || !self.queue.pending() {
                break;
            }
            used = id;
            result = self.rt.block_on(self.queue.retry(id));
        }
        if let Err(e) = result {
            self.shutdown.store(true, Ordering::Release);
            return Err(e.into());
        }
        self.slot.set(used);
        Ok(BackendWriteResult {
            completion_class: Completed,
        })
    }
    fn flush(&mut self) -> Result<(), BackendError> {
        self.queue.flush()?;
        Ok(())
    }
    fn final_flush(&mut self) -> Result<(), BackendError> {
        self.queue.drained_receipt()?;
        Ok(())
    }
    fn discard_blocks(&mut self, _: usize, _: usize, _: usize) -> Result<(), BackendError> {
        Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP).into())
    }
    fn write_zeroes(
        &mut self,
        start: usize,
        count: usize,
        size: usize,
    ) -> Result<(), BackendError> {
        if count != 1 {
            return Err(BackendError::MisalignedRange);
        }
        self.write_blocks(start, &[0; BLOCK], size)?;
        Ok(())
    }
}
/// Run on a blocking owner thread (not inside a Tokio runtime). Requires a
/// trusted caller with exclusive ownership of all paths to the raw device.
/// After kernel teardown, `confirm_consumers_gone` must establish that *other*
/// processes, mappings, mounts and guest caches cannot expose old block data.
/// Kernel deletion is not such evidence. Failure strands the writer pin.
/// `Ok` attests clean local teardown, not a committed authority return: call
/// prepare_return/finish_return for this grant before expecting handoff.
pub fn run_delegated_device(
    client: &Client,
    h: &Holder,
    o: GrantOffer,
    first: u64,
    shutdown: Arc<AtomicBool>,
    confirm_consumers_gone: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if !(1..=3).contains(&first) || tokio::runtime::Handle::try_current().is_ok() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let rt = runtime()?;
    let observer = runtime()?;
    let mut dev = Device {
        queue: client.attach_block_queue(h, o)?,
        rt,
        slot: Cell::new(first),
        shutdown: shutdown.clone(),
    };
    serve_observed(client, h, o, first, observer, &mut dev, shutdown)?;
    dev.queue.finish_quiesced(confirm_consumers_gone)
}
fn serve_observed(
    client: &Client,
    h: &Holder,
    o: GrantOffer,
    first: u64,
    observer: Runtime,
    dev: &mut dyn BlockVolumeStorageBackend,
    shutdown: Arc<AtomicBool>,
) -> io::Result<()> {
    // Poll independently of the blocking kernel fetch loop. Draining is a request
    // to stop the device, never evidence that its last completion has run.
    thread::scope(|scope| {
        let done = Arc::new(AtomicBool::new(false));
        let guard = Stop(done.clone());
        let signal = shutdown.clone();
        scope.spawn(move || {
            let mut id = first;
            while !done.load(Ordering::Acquire) {
                match observer.block_on(client.poll_recall(id, h, o.serial)) {
                    Ok(RecallPoll::NoRecall) => (),
                    Ok(_) => {
                        signal.store(true, Ordering::Release);
                        break;
                    }
                    Err(_) => id = id % 3 + 1,
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let result =
            run_ublk_live_device(None, dev, shutdown, false, 1, 1, 30).map_err(io::Error::other);
        drop(guard);
        result.map(|_| ())
    })
}
struct Stop(Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release)
    }
}

mod reader;
pub use reader::{run_delegated_read_device, ReaderDevice};

#[cfg(feature = "delegated-peer-reader")]
mod peer_reader;
#[cfg(feature = "delegated-peer-reader")]
pub use peer_reader::{run_peer_read_device, PeerSource};
