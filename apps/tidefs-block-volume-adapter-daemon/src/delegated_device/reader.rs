// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_canonical_frame::FrameRef;
use tidefs_delegation_rpc::VolumeCache;
use tidefs_pool_log::write_rpc::ReaderQueue;
use tidefs_pool_log::VOLUME_BYTES;
/// Owner inputs for an installed read grant. `first` is a voter routing hint.
pub struct ReaderDevice<'a> {
    pub client: &'a Client,
    pub holder: &'a Holder,
    pub offer: GrantOffer,
    pub cache: &'a VolumeCache,
    pub first: u64,
}
/// Serve only the quorum's bounded inline volume from an independently recovered
/// member with the same logical map. No member import, voter payload fallback or
/// inference from the member generation. The owner keeps the projection alive.
/// Both the device and each read still use the installed holder grant.
pub fn run_member_read_device(
    spec: ReaderDevice<'_>,
    map: &tidefs_local_member::VolumeProjection<'_>,
    stop: Arc<AtomicBool>,
    confirm: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let (cache, h, o) = (spec.cache, spec.holder, spec.offer);
    if (map.pool(), map.dataset().0, map.capacity(), map.digest())
        != (
            o.scope.pool,
            o.scope.dataset,
            VOLUME_BYTES,
            o.view.root_digest,
        )
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "member is not the granted inline volume map",
        ));
    }
    serve_reads(spec, VOLUME_BYTES, stop, None, |_, block| {
        if block >= VOLUME_BYTES as usize / BLOCK {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        cache
            .prepare(h, o.serial, map, (block * BLOCK) as u64, BLOCK)
            .and_then(|r| r.publish_owned())
            .map(Some)
            .map_err(|e| io::Error::other(format!("delegated member read: {e:?}")))
    })?
    .finish_quiesced(confirm)
}
struct Backend<F> {
    block_count: usize,
    read: F,
    stop: Arc<AtomicBool>,
}
impl<F: Fn(usize) -> io::Result<Option<Vec<u8>>>> BlockVolumeStorageBackend for Backend<F> {
    fn is_read_only(&self) -> bool {
        true
    }
    fn fresh_only_max_io(&self) -> Option<u32> {
        Some(BLOCK as u32)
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
        if self.stop.load(Ordering::Acquire) {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe).into());
        }
        let block = match (self.read)(start) {
            Ok(Some(block)) => block,
            Ok(None) => return Err(io::Error::from_raw_os_error(libc::EIO).into()),
            Err(e) => {
                self.stop.store(true, Ordering::Release);
                return Err(e.into());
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
/// Serve a preloaded complete map. `fetch` must install the exact frame in the
/// cache; its return value does not prove residency. No implicit TCP fallback.
/// Uncertain device or consumer teardown deliberately retains the attachment pin.
pub fn run_delegated_read_device(
    spec: ReaderDevice<'_>,
    stop: Arc<AtomicBool>,
    fetch: impl Fn(FrameRef) -> io::Result<()>,
    confirm_consumers_gone: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    serve_reader_queue(spec, stop, None, fetch)?.finish_quiesced(confirm_consumers_gone)
}
// Return the still-pinned queue only after successful kernel teardown.
// A kernel error must not reach consumer confirmation or release this pin.
pub(super) fn serve_reader_queue<'a>(
    spec: ReaderDevice<'a>,
    stop: Arc<AtomicBool>,
    ready: Option<Ready<'_>>,
    fetch: impl Fn(FrameRef) -> io::Result<()>,
) -> io::Result<ReaderQueue<'a>> {
    serve_reads(spec, VOLUME_BYTES, stop, ready, |q, block| {
        q.read_owned_if_available(block, &fetch)
    })
}
pub(super) fn serve_reads<'a>(
    spec: ReaderDevice<'a>,
    capacity: u64,
    stop: Arc<AtomicBool>,
    ready: Option<Ready<'_>>,
    read: impl Fn(&ReaderQueue<'_>, usize) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<ReaderQueue<'a>> {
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
    let q = client.attach_reader_queue(holder, offer, cache)?;
    let block_count =
        usize::try_from(capacity / BLOCK as u64).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut dev = Backend {
        block_count,
        stop: stop.clone(),
        read: |block| read(&q, block),
    };
    serve_observed(client, holder, offer, first, &mut dev, stop, ready)?;
    Ok(q)
}
