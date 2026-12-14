// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A single admitted peer source on the voter that already owns the Pool.
use super::cluster_message;
use crate::commands::quorum_holder::{
    acquire_reader, check_address, paired_gids, return_grant, route, Owner,
};
use std::{
    future::Future,
    io,
    net::{Ipv6Addr, SocketAddr, TcpListener},
    num::NonZeroU64,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tidefs_delegation_rpc::{Holder, Scope};
use tidefs_pool_log::{
    write_rpc::{CanonicalFrameSource, Client, FrameSourceError, RecallPoll},
    Voter,
};
use tidefs_rdma_stage::peer::{Identity, IncomingDemand, Role};
use tokio::{runtime::Handle, task::JoinHandle};

const WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(50);

pub(super) struct Binding {
    listen: SocketAddr,
    owner: Owner,
    identity: Identity,
    sink: Scope,
    gids: [[u8; 16]; 2],
}

impl Binding {
    pub fn new(
        owner: Owner,
        sink: Scope,
        listen: SocketAddr,
        local_gid: Ipv6Addr,
        sink_gid: Ipv6Addr,
    ) -> io::Result<Self> {
        check_address(listen)?;
        let gids = paired_gids(local_gid, sink_gid)?;
        let identity = owner.rdma_identity()?;
        Ok(Self {
            listen,
            owner,
            identity,
            sink,
            gids,
        })
    }

    pub fn bind(self) -> io::Result<Prepared> {
        let listener = TcpListener::bind(self.listen)?;
        listener.set_nonblocking(true)?;
        Ok(Prepared {
            listener,
            binding: self,
        })
    }
}

pub(super) struct Prepared {
    listener: TcpListener,
    binding: Binding,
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

enum Ingress {
    Recall(io::Result<(u64, RecallPoll)>),
    Socket(io::Result<(tokio::net::TcpStream, SocketAddr)>),
    CheckStop,
}

async fn next_ingress(
    listener: &tokio::net::TcpListener,
    recall: impl Future<Output = io::Result<(u64, RecallPoll)>>,
) -> Ingress {
    tokio::select! {
        biased;
        recall = recall => Ingress::Recall(recall),
        socket = listener.accept() => Ingress::Socket(socket),
        () = tokio::time::sleep(POLL) => Ingress::CheckStop,
    }
}

async fn poll_recall(
    client: &Client,
    holder: &Holder,
    grant: NonZeroU64,
    preferred: u64,
) -> io::Result<(u64, RecallPoll)> {
    tokio::time::sleep(POLL).await;
    route(client, preferred, async |id| {
        client.poll_recall(id, holder, grant).await
    })
    .await
}

impl Prepared {
    pub fn spawn(self, voter: Voter) -> Worker {
        let rt = Handle::current();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let join = tokio::task::spawn_blocking(move || {
            self.run(&rt, &voter, &flag).inspect_err(|e| {
                // Leave the voter accessible for quorum and other holders.
                // Error is not proof of retirement or of a committed return.
                cluster_message(format_args!("cluster frame source refused: {e}"));
            })
        });
        Worker { stop, join }
    }

    fn run(self, rt: &Handle, voter: &Voter, stop: &AtomicBool) -> io::Result<()> {
        use tidefs_delegation_rpc::authority::pairing::Lookup;
        let Self { listener, binding } = self;
        let Binding {
            owner,
            identity,
            sink,
            gids,
            ..
        } = binding;
        let listener = rt.block_on(async { tokio::net::TcpListener::from_std(listener) })?;
        rt.block_on(owner.discover());
        let (client, holder) = owner.start()?;
        let (mut slot, offer) = rt.block_on(acquire_reader(&client, &holder, stop))?;
        cluster_message(format_args!(
            "cluster frame source: grant {} on {}",
            offer.serial,
            listener.local_addr()?
        ));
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
        // The outstanding read-only poll is dropped before closing the grant.
        let pending = {
            let mut recall = std::pin::pin!(poll_recall(&client, &holder, offer.serial, slot));
            loop {
                if stop.load(Ordering::Acquire) || holder.is_retired(offer.serial).unwrap_or(true) {
                    break None;
                }
                // Keep one read-only poll in flight across demands. If recall
                // is ready, consume it before accepting a new socket.
                let socket = match rt.block_on(next_ingress(&listener, &mut recall)) {
                    Ingress::Recall(result) => {
                        match result {
                            Ok((id, RecallPoll::NoRecall)) => slot = id,
                            Ok(_) => break None,
                            Err(_) => (),
                        }
                        recall.set(poll_recall(&client, &holder, offer.serial, slot));
                        continue;
                    }
                    Ingress::CheckStop => continue,
                    Ingress::Socket(Ok((s, _))) => {
                        if stop.load(Ordering::Acquire) {
                            break None;
                        }
                        match s.into_std().and_then(|s| {
                            s.set_nonblocking(false)?;
                            Ok(s)
                        }) {
                            Ok(s) => s,
                            Err(e) => {
                                failure = Some(e);
                                break None;
                            }
                        }
                    }
                    Ingress::Socket(Err(e)) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Ingress::Socket(Err(e)) => {
                        failure = Some(e);
                        break None;
                    }
                };
                // No leaf from an unauthenticated request. Use the already
                // committed reader row, then check it again before provider work.
                let (id, pair) = match rt.block_on(client.locate_read_pair_outcome(slot, lookup)) {
                    Ok((id, Some(pair))) => (id, pair),
                    Ok((id, None)) => {
                        cluster_message(format_args!(
                            "cluster frame demand refused before TLS: no confirmed read pair at voter {id}"
                        ));
                        continue;
                    }
                    Err(e) => {
                        cluster_message(format_args!(
                            "cluster frame demand refused before TLS: read pair lookup unconfirmed: {e}"
                        ));
                        continue;
                    }
                };
                slot = id;
                let req = match IncomingDemand::accept(&identity, socket, &pair.sink().1) {
                    Ok(req) => req,
                    Err(e) => {
                        cluster_message(format_args!(
                            "cluster frame demand refused before SEND: {e}"
                        ));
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
                    Err(e) => cluster_message(format_args!("cluster frame demand refused: {e}")),
                }
            }
        };
        drop(listener);
        if let Some(mut pending) = pending {
            // Close admission, then wait on the same CQ. Neither elapsed time
            // nor closing ingress can release an unmatched provider post.
            let (_, permit) = rt
                .block_on(route(&client, slot, async |id| {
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
        cluster_message(format_args!(
            "cluster frame source: grant returned at committed index {committed}"
        ));
        failure.map_or(Ok(()), Err)
    }
}

fn retained(e: io::Error) -> io::Error {
    io::Error::other(format!("frame SEND not settled; grant retained: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waiting_recall_does_not_block_an_accepted_socket() -> io::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let _demand = tokio::net::TcpStream::connect(listener.local_addr()?).await?;
        let mut recall = std::pin::pin!(std::future::pending());
        assert!(matches!(
            next_ingress(&listener, &mut recall).await,
            Ingress::Socket(Ok(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn ready_recall_takes_priority_over_an_accepted_socket() -> io::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let _demand = tokio::net::TcpStream::connect(listener.local_addr()?).await?;
        let recall = std::future::ready(Ok((1, RecallPoll::Draining)));
        assert!(matches!(
            next_ingress(&listener, recall).await,
            Ingress::Recall(Ok((1, RecallPoll::Draining)))
        ));
        assert!(matches!(
            next_ingress(&listener, std::future::pending()).await,
            Ingress::Socket(Ok(_))
        ));
        Ok(())
    }
}
