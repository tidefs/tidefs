// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A single admitted peer source on the voter that already owns the Pool.
use super::read_der;
use crate::commands::quorum_holder::{
    acquire, bad, check_address, return_grant, route, Credential, Quorum, RoutePeer,
};
use serde::Deserialize;
use std::{
    io,
    net::{Ipv6Addr, SocketAddr, TcpListener},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tidefs_delegation_rpc::{Access, Scope};
use tidefs_pool_log::{
    write_rpc::{CanonicalFrameSource, FrameSourceError, RecallPoll},
    Domain, Voter,
};
use tidefs_rdma_stage::peer::{Identity, IncomingDemand, Role};
use tokio::{runtime::Handle, task::JoinHandle};

const WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(50);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    quorum: Quorum,
    source: Credential,
    sink: RoutePeer,
    local_gid: Ipv6Addr,
    listen: SocketAddr,
}

pub(super) struct Prepared {
    listener: TcpListener,
    owner: crate::commands::quorum_holder::Owner,
    identity: Identity,
    sink: Scope,
    gids: [[u8; 16]; 2],
}

pub(super) struct Worker {
    stop: Arc<AtomicBool>,
    join: JoinHandle<io::Result<()>>,
}
impl Worker {
    pub async fn stop(self) -> io::Result<()> {
        self.stop.store(true, Ordering::Release);
        self.join.await.map_err(io::Error::other)?
    }
}

impl Prepared {
    pub fn bind(path: &Path, domain: &Domain) -> io::Result<Self> {
        if domain.volume_bytes == 0 {
            return Err(bad("frame source requires a canonical Pool"));
        }
        let config: Config = serde_json::from_slice(&read_der(path, true)?)?;
        check_address(config.listen)?;
        let owner = config.quorum.open_domain(domain.clone(), config.source)?;
        let identity = owner.rdma_identity()?;
        let (sink, gids) = owner.peer(&config.sink, config.local_gid)?;
        let listener = TcpListener::bind(config.listen)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            owner,
            identity,
            sink,
            gids,
        })
    }

    pub fn spawn(self, voter: Voter) -> Worker {
        let rt = Handle::current();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let join = tokio::task::spawn_blocking(move || {
            self.run(&rt, &voter, &flag).inspect_err(|e| {
                // Leave the voter accessible for quorum and other holders.
                // Error is not proof of retirement or of a committed return.
                eprintln!("cluster frame source refused: {e}");
            })
        });
        Worker { stop, join }
    }

    fn run(self, rt: &Handle, voter: &Voter, stop: &AtomicBool) -> io::Result<()> {
        use tidefs_delegation_rpc::authority::pairing::Lookup;
        let Self {
            listener,
            owner,
            identity,
            sink,
            gids,
        } = self;
        let (client, holder) = owner.start()?;
        // A newly bootstrapped or reopened voter may not yet see an election.
        // Repeat only the same attempt on interrupted routes. A complete Busy
        // is terminal for this activation, not permission to change sequence.
        let started = Instant::now();
        let (mut slot, offer) = loop {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            match rt.block_on(acquire(&client, &holder, Access::Read, 1)) {
                Ok(o) => break o,
                Err(e)
                    if started.elapsed() < WAIT
                        && matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionRefused
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::UnexpectedEof
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::NotConnected
                        ) =>
                {
                    std::thread::sleep(POLL)
                }
                Err(e) => return Err(e),
            }
        };
        eprintln!(
            "cluster frame source: grant {} on {}",
            offer.serial,
            listener.local_addr()?
        );
        let src = CanonicalFrameSource {
            client: &client,
            holder: &holder,
            offer,
            sink,
            voter,
            identity: &identity,
            gids,
        };
        let lookup = Lookup {
            own: offer,
            other: sink,
            side: Role::Source,
        };
        let mut failure = None;
        let pending = loop {
            if stop.load(Ordering::Acquire) || holder.is_retired(offer.serial).unwrap_or(true) {
                break None;
            }
            let recall = rt.block_on(route(slot, async |id| {
                client.poll_recall(id, &holder, offer.serial).await
            }));
            match recall {
                Ok((id, RecallPoll::NoRecall)) => slot = id,
                Ok(_) => break None,
                Err(_) => {
                    std::thread::sleep(POLL);
                    continue;
                }
            }
            let socket = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(POLL);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    failure = Some(e);
                    break None;
                }
            };
            // No leaf from an unauthenticated request. Use the already
            // committed reader row, then check it again before provider work.
            let Ok((id, Some(pair))) = rt.block_on(client.locate_read_pair_outcome(slot, lookup))
            else {
                continue;
            };
            slot = id;
            let req = match IncomingDemand::accept(&identity, socket, &pair.sink().1) {
                Ok(req) => req,
                Err(e) => {
                    eprintln!("cluster frame demand refused before SEND: {e}");
                    continue;
                }
            };
            match src.start_send(rt, slot, req) {
                Ok(mut posted) => {
                    slot = posted.voter;
                    if let Err(e) = posted.flight.wait_send_until(Instant::now() + WAIT) {
                        if e.kind() != io::ErrorKind::TimedOut {
                            return Err(retained(e));
                        }
                        failure = Some(e);
                        break Some(posted.flight);
                    }
                }
                Err(FrameSourceError::NoPair { voter }) => slot = voter,
                Err(FrameSourceError::Uncertain(e)) => return Err(retained(e)),
                Err(e) => eprintln!("cluster frame demand refused: {e}"),
            }
        };
        drop(listener);
        if let Some(mut pending) = pending {
            // Close admission, then wait on the same CQ. Neither elapsed time
            // nor closing ingress can release an unmatched provider post.
            let (_, permit) = rt
                .block_on(route(slot, async |id| {
                    client.prepare_return(id, &holder, offer.serial).await
                }))
                .map_err(retained)?;
            if permit.is_some() {
                return Err(retained(io::Error::other(
                    "return while SEND still pending",
                )));
            }
            pending
                .wait_send_until(Instant::now() + WAIT)
                .map_err(retained)?;
        }
        let committed = rt.block_on(return_grant(&client, &holder, offer, slot))?;
        eprintln!("cluster frame source: grant returned at committed index {committed}");
        failure.map_or(Ok(()), Err)
    }
}

fn retained(e: io::Error) -> io::Error {
    io::Error::other(format!("frame SEND not settled; grant retained: {e}"))
}
