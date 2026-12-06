// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A fresh reader pair for each cache miss; no cached routing authority.
use super::*;
use std::cell::RefCell;
pub use tidefs_pool_log::write_rpc::PeerSource;
/// Serve an acquired read grant. Start with a map-only check and use only the
/// configured RC peer for missing payload. This function never returns a grant
/// to authority: the owner still confirms consumers and commits any return.
pub fn run_peer_read_device(
    spec: ReaderDevice<'_>,
    source: PeerSource<'_>,
    stop: Arc<AtomicBool>,
    confirm: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let rt = runtime()?;
    let sink = RefCell::new(rt.block_on(spec.client.prepare_frame_sink(
        spec.first,
        spec.holder,
        spec.offer,
        spec.cache,
        source,
    ))?);
    let first = sink.borrow().preferred();
    run_delegated_read_device(
        ReaderDevice { first, ..spec },
        stop,
        |r| sink.borrow_mut().try_fill(&rt, r),
        || {
            sink.borrow_mut().drain()?;
            confirm()
        },
    )
}
