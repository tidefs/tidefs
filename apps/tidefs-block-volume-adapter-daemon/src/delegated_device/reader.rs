// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::VolumeCache;
use tidefs_pool_log::write_rpc::{FrameAvailability, ReaderQueue};
/// Preload the complete map under `offer`. A fill must install an exact verified
/// frame in this cache; its return value is not evidence that bytes arrived.
pub struct ReaderDevice<'a> {
    pub client: &'a Client,
    pub holder: &'a Holder,
    pub offer: GrantOffer,
    pub cache: &'a VolumeCache,
    pub first: u64,
}
struct Backend<'a, F> {
    q: ReaderQueue<'a>,
    fetch: F,
    stop: Arc<AtomicBool>,
}
impl<F: Fn(FrameRef) -> io::Result<FrameAvailability>> BlockVolumeStorageBackend
    for Backend<'_, F>
{
    fn is_read_only(&self) -> bool {
        true
    }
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
        if self.stop.load(Ordering::Acquire) {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe).into());
        }
        let mut b = vec![0; BLOCK];
        match self.q.read_if_available(start, &mut b, &self.fetch) {
            Ok(Some(())) => (),
            Ok(None) => return Err(io::Error::from_raw_os_error(libc::EIO).into()),
            Err(e) => {
                self.stop.store(true, Ordering::Release);
                return Err(e.into());
            }
        }
        Ok(BackendReadResult {
            payload: Some(b),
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
    fn flush(&mut self) -> Result<(), BackendError> {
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
/// Blocking owner API. As for the writer, uncertain device or consumer teardown
/// deliberately retains the attachment pin. No implicit TCP payload fallback.
pub fn run_delegated_read_device(
    spec: ReaderDevice<'_>,
    stop: Arc<AtomicBool>,
    fetch: impl Fn(FrameRef) -> io::Result<()>,
    confirm_consumers_gone: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    serve_reader(
        spec,
        stop,
        |r| fetch(r).map(|()| FrameAvailability::CheckCache),
        confirm_consumers_gone,
    )
}
pub(super) fn serve_reader(
    spec: ReaderDevice<'_>,
    stop: Arc<AtomicBool>,
    fetch: impl Fn(FrameRef) -> io::Result<FrameAvailability>,
    confirm_consumers_gone: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let ReaderDevice {
        client,
        holder,
        offer,
        cache,
        first,
    } = spec;
    if !(1..=3).contains(&first) || tokio::runtime::Handle::try_current().is_ok() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let observer = runtime()?;
    let mut dev = Backend {
        q: client.attach_reader_queue(holder, offer, cache)?,
        stop: stop.clone(),
        fetch,
    };
    serve_observed(client, holder, offer, first, observer, &mut dev, stop)?;
    dev.q.finish_quiesced(confirm_consumers_gone)
}
