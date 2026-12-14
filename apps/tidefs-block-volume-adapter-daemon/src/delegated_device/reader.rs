// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_pool_log::write_rpc::ReaderQueue;
/// Owner inputs for an installed read grant. `first` is a voter routing hint.
pub struct ReaderDevice<'a> {
    pub client: &'a Client,
    pub holder: &'a Holder,
    pub offer: GrantOffer,
    pub first: u64,
}
struct Backend<F> {
    block_count: usize,
    max_read_blocks: usize,
    read: F,
    stop: Arc<AtomicBool>,
}
impl<F: Fn(usize, usize) -> io::Result<Option<Vec<u8>>>> BlockVolumeStorageBackend for Backend<F> {
    fn is_read_only(&self) -> bool {
        true
    }
    fn fresh_only_max_io(&self) -> Option<u32> {
        Some((self.max_read_blocks * BLOCK) as u32)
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
        if count == 0 || count > self.max_read_blocks || size != BLOCK {
            return Err(BackendError::MisalignedRange);
        }
        if self.stop.load(Ordering::Acquire) {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe).into());
        }
        let block = match (self.read)(start, count) {
            Ok(Some(block)) => block,
            Ok(None) => return Err(io::Error::from_raw_os_error(libc::EIO).into()),
            Err(e) => {
                self.stop.store(true, Ordering::Release);
                // This attachment is retiring, not asking Linux to retry
                // the read. Keep the underlying failure in the holder log.
                eprintln!("delegated block reader stopped: {e}");
                return Err(io::Error::from_raw_os_error(libc::EIO).into());
            }
        };
        Ok(BackendReadResult {
            payload: Some(block),
            completion_class: Completed,
        })
    }
    fn write_blocks(
        &mut self,
        _: usize,
        _: &[u8],
        _: usize,
    ) -> Result<BackendWriteResult, BackendError> {
        Err(ro())
    }
    fn discard_blocks(&mut self, _: usize, _: usize, _: usize) -> Result<(), BackendError> {
        Err(ro())
    }
    fn flush(&mut self) -> Result<Option<u64>, BackendError> {
        Err(ro())
    }
    fn final_flush(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn write_zeroes(&mut self, _: usize, _: usize, _: usize) -> Result<(), BackendError> {
        Err(ro())
    }
}
fn ro() -> BackendError {
    io::Error::from_raw_os_error(libc::EROFS).into()
}
pub(super) fn serve_reads<'a>(
    spec: ReaderDevice<'a>,
    capacity: u64,
    max_read_blocks: usize,
    stop: Arc<AtomicBool>,
    ready: Option<Ready<'_>>,
    allocation_attempted: &mut bool,
    on_recall: impl FnOnce() + Send,
    read: impl Fn(&ReaderQueue<'_>, usize, usize) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<ReaderQueue<'a>> {
    let ReaderDevice {
        client,
        holder,
        offer,
        first,
    } = spec;
    let _ = client.route_slots(first)?;
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let block_count =
        usize::try_from(capacity / BLOCK as u64).map_err(|_| io::ErrorKind::InvalidInput)?;
    let q = client.attach_reader_queue(holder, offer)?;
    let mut dev = Backend {
        block_count,
        max_read_blocks,
        stop: stop.clone(),
        read: |block, count| read(&q, block, count),
    };
    let result = observe_recall(client, holder, offer, first, stop, on_recall, |stop| {
        run_delegated_ublk_device(&mut dev, stop, ready, Some(allocation_attempted))
            .map_err(io::Error::other)
    });
    match result {
        Ok(()) => Ok(q),
        Err(error) => {
            if !*allocation_attempted {
                if let Err(pin_error) = q.finish_unused() {
                    // No device was possible, but the holder could not confirm
                    // discharge of its pin. Keep the error on the closed side.
                    *allocation_attempted = true;
                    return Err(pin_error);
                }
            }
            Err(error)
        }
    }
}
