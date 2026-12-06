// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A fresh reader pair for each cache miss; no cached routing authority.
use super::*;
use std::{
    cell::RefCell,
    net::{SocketAddr, TcpStream},
    time::Instant,
};
use tidefs_delegation_rpc::{authority::pairing::Lookup, Scope};
use tidefs_rdma_stage::peer::{DemandPeer, Identity, Role};

/// The owner provisions the peer address, TLS name and both GIDs. The socket
/// is not a source of identity: each pair lookup supplies the expected leaf.
pub struct PeerSource<'a> {
    pub scope: Scope,
    pub addr: SocketAddr,
    pub name: &'a str,
    pub gids: [[u8; 16]; 2],
    pub local_identity: &'a Identity,
}
/// Serve an acquired read grant. Start with a map-only check and use only the
/// configured RC peer for missing payload. This function never returns a grant
/// to authority: the owner still confirms consumers and commits any return.
pub fn run_peer_read_device(
    spec: ReaderDevice<'_>,
    source: PeerSource<'_>,
    stop: Arc<AtomicBool>,
    confirm: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let ReaderDevice {
        client,
        holder,
        offer,
        cache,
        first,
    } = spec;
    if !(1..=3).contains(&first)
        || tokio::runtime::Handle::try_current().is_ok()
        || source.scope.pool != offer.scope.pool
        || source.scope.dataset != offer.scope.dataset
        || source.scope.holder == offer.scope.holder
        || source.gids.iter().any(|g| *g == [0; 16] || g[0] == 0xff)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name: rustls_pki_types::ServerName<'static> = source
        .name
        .to_owned()
        .try_into()
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    let rt = runtime()?;
    rt.block_on(client.prepare_read(first, cache, holder, offer.serial, 0, 0))?
        .publish(&mut [])
        .map_err(|e| io::Error::other(format!("reader map: {e:?}")))?;
    let preferred = Cell::new(first);
    let pending = RefCell::new(None);
    let lookup = Lookup {
        own: offer,
        other: source.scope,
        side: Role::Sink,
    };
    const WAIT: Duration = Duration::from_secs(3);
    run_delegated_read_device(
        spec,
        stop,
        |r| {
            if pending.borrow().is_some() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let (slot, pair) = rt.block_on(client.locate_read_pair(preferred.get(), lookup))?;
            preferred.set(slot);
            let sock = TcpStream::connect_timeout(&source.addr, WAIT)?;
            DemandPeer {
                holder,
                pair: &pair,
                identity: source.local_identity,
                gids: source.gids,
                cache,
            }
            .fetch(sock, name.clone(), r.key.ordinal)
            .map_err(|e| {
                let (cause, drain) = e.into_parts();
                *pending.borrow_mut() = drain;
                cause
            })
        },
        || {
            if let Some(drain) = pending.borrow_mut().as_mut() {
                drain.wait_until(Instant::now() + WAIT)?;
            }
            confirm()
        },
    )
}
