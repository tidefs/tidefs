// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select the worker budget at accept time, before any client bytes are read.
//! Each split acceptor negotiates only that listener's ALPNs, with the original
//! verifier, key and TLS version policy. Idle or incomplete work expires.
use super::*;
const DATA_MAX: usize = 24;
const RECALL_MAX: usize = 4;
#[derive(Clone, Copy, Debug)]
pub struct SplitLimits {
    data: usize,
    recall: usize,
}
impl SplitLimits {
    /// Independent budgets; neither lane borrows capacity from the other.
    pub fn new(data: usize, recall: usize) -> io::Result<Self> {
        if !(1..=DATA_MAX).contains(&data) || !(1..=RECALL_MAX).contains(&recall) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "split limits require 1..24 data and 1..4 recall slots",
            ));
        }
        Ok(Self { data, recall })
    }
}
impl Default for SplitLimits {
    fn default() -> Self {
        Self {
            data: DATA_MAX,
            recall: RECALL_MAX,
        }
    }
}
impl Server {
    /// Backward-compatible shared listener, including recall and return.
    pub async fn serve(self, l: TcpListener, v: Voter) -> io::Result<()> {
        if !v.matches_peer_transport(self.id, &self.domain, self.roster) {
            return Err(denied());
        }
        let tls = self.tls.clone();
        Arc::new(self).listen(l, v, tls, DATA_MAX).await
    }
    /// Two separately provisioned listeners for the same fixed voter. Both stop
    /// if either accept loop exits. Already proposed mutations can still commit.
    pub async fn serve_split(
        self,
        data: TcpListener,
        recall: TcpListener,
        v: Voter,
        limits: SplitLimits,
    ) -> io::Result<()> {
        if self.domain.filesystem || !v.matches_peer_transport(self.id, &self.domain, self.roster) || data.local_addr()? == recall.local_addr()? {
            return Err(denied());
        }
        let accept = |alpn: &[&[u8]]| {
            let mut cfg = self.tls.config().as_ref().clone();
            cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
            TlsAcceptor::from(Arc::new(cfg))
        };
        let data_tls = accept(&[
            ALPN,
            READ_ALPN,
            range_stream::ALPN,
            ACQUIRE_ALPN,
            WRITER_READ_ALPN,
            pairing::ALPN,
        ]);
        let recall_tls = accept(&[CLOSE_ALPN, tidefs_delegation_rpc::ALPN, WRITE_RECEIPT_ALPN]);
        let server = Arc::new(self);
        let mut lanes = JoinSet::new();
        lanes.spawn(
            server
                .clone()
                .listen(data, v.clone(), data_tls, limits.data),
        );
        lanes.spawn(server.listen(recall, v, recall_tls, limits.recall));
        lanes
            .join_next()
            .await
            .expect("two started listeners")
            .map_err(io::Error::other)?
    }
    async fn listen(
        self: Arc<Self>,
        l: TcpListener,
        v: Voter,
        tls: TlsAcceptor,
        limit: usize,
    ) -> io::Result<()> {
        let mut workers = JoinSet::new();
        loop {
            let (tcp, _) = l.accept().await?;
            while workers.try_join_next().is_some() {}
            if workers.len() >= limit {
                drop(tcp);
                continue;
            }
            let (s, v, tls) = (self.clone(), v.clone(), tls.clone());
            workers.spawn(async move {
                let _ = timeout(LIMIT, s.receive(tcp, &tls, &v)).await;
            });
        }
    }
}
