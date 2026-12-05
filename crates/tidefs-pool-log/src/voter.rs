// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use openraft::{
    network::RaftNetworkFactory,
    raft::{AppendEntriesRequest, AppendEntriesResponse, VoteRequest, VoteResponse},
    BasicNode, Config, Raft, RaftMetrics, SnapshotPolicy,
};
use std::{collections::BTreeSet, io, path::Path, sync::Arc};
use tidefs_delegation_rpc::authority::Reservations;

/// The deployment supplies an authenticated transport binding the three peer
/// IDs to this pool. No raw membership/snapshot/initialize API for clients.
#[derive(Clone)]
pub struct Voter {
    node: u64,
    fresh: bool,
    domain: Domain,
    core: Raft<Types>,
    applied: Machine,
}
impl Voter {
    pub async fn create(
        dir: &Path,
        domain: Domain,
        node: u64,
        network: impl RaftNetworkFactory<Types>,
    ) -> io::Result<Self> {
        let store = LogStore::create_node(dir, domain.clone(), node)?;
        Self::start(domain, node, network, store, true).await
    }
    pub async fn reopen(
        dir: &Path,
        domain: Domain,
        node: u64,
        network: impl RaftNetworkFactory<Types>,
    ) -> io::Result<Self> {
        let store = LogStore::reopen_node(dir, &domain, node)?;
        Self::start(domain, node, network, store, false).await
    }
    async fn start(
        domain: Domain,
        node: u64,
        network: impl RaftNetworkFactory<Types>,
        store: LogStore,
        fresh: bool,
    ) -> io::Result<Self> {
        let applied = Machine::from_genesis(domain.clone());
        let config = Config {
            // Independent tick cadences in the fixed trio avoid synchronized
            // re-elections after a split vote. Election/lease bounds stay equal.
            heartbeat_interval: [22, 34, 46][node as usize - 1],
            max_payload_entries: crate::MAX_BATCH as u64,
            snapshot_policy: SnapshotPolicy::Never,
            ..Config::default()
        }
        .validate()
        .map_err(io::Error::other)?;
        let core = Raft::new(node, Arc::new(config), network, store, applied.clone())
            .await
            .map_err(io::Error::other)?;
        Ok(Self {
            node,
            fresh,
            domain,
            core,
            applied,
        })
    }
    /// Genesis once, from node 1 under operator custody. This is not a recovery path.
    pub async fn bootstrap(&self) -> io::Result<()> {
        if !self.fresh || self.node != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.core
            .initialize(BTreeSet::from([1, 2, 3]))
            .await
            .map_err(io::Error::other)
    }
    pub fn inspect<T>(&self, f: impl FnOnce(&Reservations) -> T) -> T {
        self.applied.inspect(f)
    }
    pub fn metrics(&self) -> RaftMetrics<u64, BasicNode> {
        self.core.metrics().borrow().clone()
    }
    pub async fn barrier(&self) -> io::Result<()> {
        self.core
            .ensure_linearizable()
            .await
            .map(|_| ())
            .map_err(io::Error::other)
    }
    /// Take a linearizable lookup before dispatch; a delayed result is still
    /// only the exact old grant/recall, never a new right or proof of return.
    pub async fn callback(
        &self,
        scope: tidefs_delegation_rpc::Scope,
        serial: std::num::NonZeroU64,
    ) -> io::Result<tidefs_delegation_rpc::control::Delivery> {
        self.barrier().await?;
        self.inspect(|t| t.callback(scope, serial))
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
    /// Only a committed and applied entry yields a decision. A transport/IO
    /// error or timeout is an unknown outcome, never an authorization.
    pub async fn propose(&self, cmd: &ReservationCommand) -> io::Result<(u64, Decision)> {
        if !cmd.belongs_to(self.domain.pool, self.domain.dataset) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let r = self
            .core
            .client_write(self.domain.record(cmd))
            .await
            .map_err(io::Error::other)?;
        Ok((r.log_id.index, r.data))
    }
    pub(crate) fn matches(&self, id: u64, domain: &Domain) -> bool {
        self.node == id && &self.domain == domain
    }
    fn peer(&self, id: u64, vote: openraft::Vote<u64>) -> io::Result<()> {
        if !(1..=3).contains(&id) || id == self.node || vote.leader_id.voted_for() != Some(id) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
    /// `from` is authenticated by the transport, never copied from the body.
    pub async fn vote(&self, from: u64, msg: VoteRequest<u64>) -> io::Result<VoteResponse<u64>> {
        self.peer(from, msg.vote)?;
        self.core.vote(msg).await.map_err(io::Error::other)
    }
    pub async fn append(
        &self,
        from: u64,
        msg: AppendEntriesRequest<Types>,
    ) -> io::Result<AppendEntriesResponse<u64>> {
        self.peer(from, msg.vote)?;
        for entry in &msg.entries {
            if !self.domain.valid_entry(entry) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        self.core
            .append_entries(msg)
            .await
            .map_err(io::Error::other)
    }
    pub async fn stop(&self) -> io::Result<()> {
        self.core.shutdown().await.map_err(io::Error::other)
    }
}
