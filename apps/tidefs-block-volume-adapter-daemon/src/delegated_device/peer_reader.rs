// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A fresh reader pair for each cache miss; no cached routing authority.
use super::*;
use std::{cell::RefCell, time::Instant};
pub use tidefs_pool_log::write_rpc::PeerSource;
use tidefs_pool_log::write_rpc::{FrameSink, ReaderQueue};
/// Serve an acquired read grant. Start with a map-only check and use only the
/// configured RC peer for missing payload. This function never returns a grant
/// to authority: the owner still confirms consumers and commits any return.
/// This one-shot wrapper strands pins on a drain timeout. Use
/// `serve_peer_read_device` to keep the stopped reader and resume its discard.
pub fn run_peer_read_device(
    spec: ReaderDevice<'_>,
    source: PeerSource<'_>,
    stop: Arc<AtomicBool>,
    confirm: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let mut stopped = serve_peer_read_device(spec, source, stop)?;
    stopped.sink.drain()?;
    stopped.confirm(confirm)
}
/// Serve until clean kernel teardown. The blocking owner retains the device
/// pin and any pending discard. There is no device I/O API on the result.
pub fn serve_peer_read_device<'a>(
    spec: ReaderDevice<'a>,
    source: PeerSource<'a>,
    stop: Arc<AtomicBool>,
) -> io::Result<StoppedPeerReader<'a>> {
    serve_with_ready(spec, source, stop, None)
}
pub(super) fn serve_with_ready<'a>(
    spec: ReaderDevice<'a>,
    source: PeerSource<'a>,
    stop: Arc<AtomicBool>,
    ready: Option<Ready<'_>>,
) -> io::Result<StoppedPeerReader<'a>> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let rt = runtime()?;
    let sink = rt.block_on(spec.client.prepare_frame_sink(
        spec.first,
        spec.holder,
        spec.offer,
        spec.cache,
        source,
    ))?;
    let first = sink.preferred();
    let sink = RefCell::new(sink);
    let queue =
        super::reader::serve_reader_queue(ReaderDevice { first, ..spec }, stop, ready, |r| {
            sink.borrow_mut().try_fill(&rt, r)
        })?;
    Ok(StoppedPeerReader {
        queue: Some(queue),
        sink: sink.into_inner(),
    })
}
/// Serve the canonical peer reader until Linux removes the attachment. The
/// owner must drain pending receives and confirm all consumers before return.
pub fn serve_canonical_peer_reader<'a>(
    spec: ReaderDevice<'a>,
    sink: FrameSink<'a>,
    stop: Arc<AtomicBool>,
) -> io::Result<StoppedPeerReader<'a>> {
    serve_canonical_with_ready(spec, sink, stop, None)
}
pub(super) fn serve_canonical_with_ready<'a>(
    spec: ReaderDevice<'a>,
    sink: FrameSink<'a>,
    stop: Arc<AtomicBool>,
    ready: Option<Ready<'_>>,
) -> io::Result<StoppedPeerReader<'a>> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let rt = runtime()?;
    let first = sink.preferred();
    let capacity = spec.client.volume_bytes();
    let sink = RefCell::new(sink);
    let queue = super::reader::serve_reads(
        ReaderDevice { first, ..spec },
        capacity,
        stop,
        ready,
        |_, block| {
            let prepared = sink.borrow_mut().prepare_block(&rt, block as u64)?;
            prepared
                .map(|block| {
                    block.publish_owned().map_err(|e| {
                        io::Error::other(format!("delegated canonical read: {e:?}"))
                    })
                })
                .transpose()
        },
    )?;
    Ok(StoppedPeerReader {
        queue: Some(queue),
        sink: sink.into_inner(),
    })
}
/// Dropping before successful confirmation strands the device pin. This handle
/// is process-local; it cannot fence a device or recover after holder death.
#[must_use = "confirm teardown or retain the stopped reader"]
pub struct StoppedPeerReader<'a> {
    queue: Option<ReaderQueue<'a>>,
    sink: FrameSink<'a>,
}
impl StoppedPeerReader<'_> {
    /// On discard timeout, keep this handle and try again with a new deadline.
    /// Only a definite drain permits consumer confirmation. Once invoked, the
    /// callback is terminal even on error; its failure cannot discharge the pin.
    /// Success is local teardown, not a committed return or a hardware fence.
    pub fn finish_until(
        &mut self,
        end: Instant,
        confirm: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.sink.drain_until(end)?;
        self.confirm(confirm)
    }
    pub(super) fn confirm(&mut self, confirm: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.queue
            .take()
            .ok_or(io::ErrorKind::InvalidInput)?
            .finish_quiesced(confirm)
    }
}
