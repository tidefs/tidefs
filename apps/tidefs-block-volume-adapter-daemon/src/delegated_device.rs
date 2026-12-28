// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Fresh Linux ublk attachment for one exclusively mediated writer. Library
//! entry point; no implicit certificate enrollment or reopening an old device.
use crate::{storage_backend::*, ublk_control_open::run_delegated_ublk_device};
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
use tidefs_delegation_rpc::{GrantOffer, Holder, VOLUME_BLOCK_BYTES as BLOCK};
use tidefs_pool_log::write_rpc::{BlockQueue, Client, RecallPoll};
use tokio::runtime::Runtime;
fn runtime() -> io::Result<Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}
fn geometry(block_count: usize) -> BlockDeviceGeometry {
    BlockDeviceGeometry {
        block_size_bytes: BLOCK,
        block_count,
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
    block_count: usize,
    slot: Cell<u64>,
    shutdown: Arc<AtomicBool>,
}
impl BlockVolumeStorageBackend for Device<'_> {
    fn fresh_only_max_io(&self) -> Option<u32> {
        Some(BLOCK as u32)
    }
    fn writes_through(&self) -> bool {
        // A write (including zeroing) succeeds only with its exact committed
        // receipt. There is no dirty device state for Linux to flush later.
        true
    }
    fn geometry(&self) -> BlockDeviceGeometry {
        geometry(self.block_count)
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
        let id = self
            .rt
            .block_on(self.queue.read_routed(self.slot.get(), start, &mut b))?;
        self.slot.set(id);
        Ok(BackendReadResult {
            payload: Some(b.into()),
            completion_class: Completed,
        })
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
        let (used, _) = self
            .rt
            .block_on(self.queue.write_routed(self.slot.get(), start, b))
            .inspect_err(|e| {
                self.shutdown.store(true, Ordering::Release);
                tidefs_diagnostic_output::message(format_args!("delegated block writer stopped at block {start}: {e}"));
            })?;
        self.slot.set(used);
        Ok(BackendWriteResult {
            completion_class: Completed,
        })
    }
    fn flush(&mut self) -> Result<Option<u64>, BackendError> {
        self.queue.flush()?;
        Ok(None)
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
    let mut device = Device::new(client, h, o, first, shutdown)?;
    device.serve(client, h, o, None, None)?;
    device.queue.finish_quiesced(confirm_consumers_gone)
}
type Ready<'a> = &'a mut dyn FnMut(
    tidefs_block_volume_adapter_ublk_control_runtime::fixed_receipt::FixedDeviceReceipt,
) -> io::Result<()>;
impl<'a> Device<'a> {
    fn new(
        client: &'a Client,
        holder: &'a Holder,
        offer: GrantOffer,
        first: u64,
        shutdown: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let _ = client.route_slots(first)?;
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let rt = runtime()?;
        let queue = client.attach_block_queue(holder, offer)?;
        let block_count =
            usize::try_from(queue.block_count()).map_err(|_| io::ErrorKind::InvalidInput)?;
        Ok(Self {
            queue,
            block_count,
            rt,
            slot: Cell::new(first),
            shutdown,
        })
    }

    fn serve(
        &mut self,
        client: &Client,
        holder: &Holder,
        offer: GrantOffer,
        ready: Option<Ready<'_>>,
        allocation_attempted: Option<&mut bool>,
    ) -> io::Result<()> {
        observe_writer_recall(
            client,
            holder,
            offer,
            self.slot.get(),
            self.shutdown.clone(),
            |stop| {
                run_delegated_ublk_device(self, stop, ready, allocation_attempted)
                    .map_err(io::Error::other)
            },
        )
    }
}

/// Observe recall independently. Stopping is not a consumer-fencing receipt.
pub fn observe_writer_recall<T>(
    client: &Client,
    h: &Holder,
    o: GrantOffer,
    first: u64,
    shutdown: Arc<AtomicBool>,
    serve: impl FnOnce(Arc<AtomicBool>) -> io::Result<T>,
) -> io::Result<T> {
    observe_recall(client, h, o, first, shutdown, || {}, serve)
}

/// Close a second carrier's local gate after authenticated holder recall.
/// The callback must not perform quorum work or infer that consumers drained.
pub fn observe_native_block_recall<T>(
    client: &Client,
    h: &Holder,
    o: GrantOffer,
    first: u64,
    shutdown: Arc<AtomicBool>,
    stop_native: impl FnOnce() + Send,
    serve: impl FnOnce(Arc<AtomicBool>) -> io::Result<T>,
) -> io::Result<T> {
    observe_recall(client, h, o, first, shutdown, stop_native, serve)
}

fn observe_recall<T>(
    client: &Client,
    h: &Holder,
    o: GrantOffer,
    first: u64,
    shutdown: Arc<AtomicBool>,
    on_recall: impl FnOnce() + Send,
    serve: impl FnOnce(Arc<AtomicBool>) -> io::Result<T>,
) -> io::Result<T> {
    let mut routes = client.route_slots(first)?.cycle();
    let observer = runtime()?;
    // Poll independently of the blocking kernel fetch loop. Draining is a request
    // to stop the device, never evidence that its last completion has run.
    thread::scope(|scope| {
        let done = Arc::new(AtomicBool::new(false));
        let guard = Stop(done.clone());
        let signal = shutdown.clone();
        scope.spawn(move || {
            let mut id = routes.next().expect("validated initial route");
            while !done.load(Ordering::Acquire) {
                // Another control path can observe recall on this same holder
                // even if none of our RPC routes works. Stop on a poisoned
                // gate too; only a clean teardown can discharge the pin.
                match h.is_retired(o.serial) {
                    Ok(true) => {
                        on_recall();
                        signal.store(true, Ordering::Release);
                        break;
                    }
                    Err(_) => {
                        signal.store(true, Ordering::Release);
                        break;
                    }
                    Ok(false) => (),
                }
                match observer.block_on(client.poll_recall(id, h, o.serial)) {
                    Ok(RecallPoll::NoRecall) => (),
                    Ok(_) => {
                        on_recall();
                        signal.store(true, Ordering::Release);
                        tidefs_diagnostic_output::message(format_args!(
                            "delegated block device: quorum recall observed"
                        ));
                        break;
                    }
                    Err(_) => id = routes.next().expect("validated recall route"),
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let result = serve(shutdown);
        drop(guard);
        result
    })
}
struct Stop(Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release)
    }
}

#[cfg(feature = "delegated-peer-reader")]
mod reader;
#[cfg(feature = "delegated-peer-reader")]
pub use reader::ReaderDevice;

#[cfg(feature = "delegated-peer-reader")]
mod peer_reader;
#[cfg(feature = "delegated-peer-reader")]
pub use peer_reader::{serve_canonical_peer_reader, PeerSource, StoppedPeerReader};

mod managed;
pub use managed::{ManagedEndpoint, ManagedStop};
