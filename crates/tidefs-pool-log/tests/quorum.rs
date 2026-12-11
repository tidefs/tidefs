// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Three independently persisted Raft nodes, with a controllable in-process
//! message transport. This test never chooses a term, log index or commit cut.
use tidefs_pool_log::LogNode;
use openraft::{
    error::{InstallSnapshotError, RPCError, RaftError, Unreachable},
    network::{RPCOption, RaftNetwork, RaftNetworkFactory},
    raft::*,
    ServerState,
};
use std::{
    collections::BTreeMap,
    io,
    num::NonZeroU64 as Nz,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tidefs_delegation_rpc::{
    authority::{Decision, EnrolledHolder},
    Access, Scope,
};
use tidefs_pool_log::{Domain, Types, Voter};
use tokio::time::{sleep, timeout};

#[path = "support/volume.rs"]
mod volume;

type Engine = Voter;
#[derive(Default)]
struct Bus {
    nodes: BTreeMap<u64, Engine>,
    cut: Option<u64>,
    refuse_next_probes: BTreeMap<(u64, u64), usize>,
    refused_probes: BTreeMap<(u64, u64), usize>,
}
#[derive(Clone)]
struct Factory {
    me: u64,
    bus: Arc<Mutex<Bus>>,
}
struct Link {
    f: Factory,
    to: u64,
    refuse_probe: bool,
}
impl tidefs_pool_log::transport::CanonicalNetwork for Factory {
    fn roster_for(&self, _: &Domain, slot: u64) -> io::Result<[u8; 32]> {
        assert_eq!(self.me, slot);
        Ok([1; 32])
    }
}

impl RaftNetworkFactory<Types> for Factory {
    type Network = Link;
    async fn new_client(&mut self, target: u64, _: &LogNode) -> Link {
        // The settled leader's existing replication links are unaffected.
        // OpenRaft 0.9.24 creates a new Link for each target of a read check.
        let mut b = self.bus.lock().unwrap();
        let remaining = b.refuse_next_probes.entry((self.me, target)).or_default();
        let refuse_probe = *remaining > 0;
        *remaining = remaining.saturating_sub(1);
        Link {
            f: self.clone(),
            to: target,
            refuse_probe,
        }
    }
}
impl Link {
    fn peer(&self) -> Result<Engine, Unreachable> {
        let b = self.f.bus.lock().unwrap();
        if b.cut != Some(self.f.me) && b.cut != Some(self.to) {
            if let Some(n) = b.nodes.get(&self.to) {
                return Ok(n.clone());
            }
        }
        Err(Unreachable::new(&io::Error::other("disconnected")))
    }
}
impl RaftNetwork<Types> for Link {
    async fn append_entries(
        &mut self,
        msg: AppendEntriesRequest<Types>,
        _: RPCOption,
    ) -> Result<AppendEntriesResponse<u64>, RPCError<u64, LogNode, RaftError<u64>>> {
        if self.refuse_probe && msg.entries.is_empty() {
            *self.f
                .bus
                .lock()
                .unwrap()
                .refused_probes
                .entry((self.f.me, self.to))
                .or_default() += 1;
            return Err(Unreachable::new(&io::Error::other("read probe refused")).into());
        }
        self.peer()?
            .append(self.f.me, msg)
            .await
            .map_err(|e| Unreachable::new(&e).into())
    }
    async fn vote(
        &mut self,
        msg: VoteRequest<u64>,
        _: RPCOption,
    ) -> Result<VoteResponse<u64>, RPCError<u64, LogNode, RaftError<u64>>> {
        self.peer()?
            .vote(self.f.me, msg)
            .await
            .map_err(|e| Unreachable::new(&e).into())
    }
    async fn install_snapshot(
        &mut self,
        _: InstallSnapshotRequest<Types>,
        _: RPCOption,
    ) -> Result<
        InstallSnapshotResponse<u64>,
        RPCError<u64, LogNode, RaftError<u64, InstallSnapshotError>>,
    > {
        Err(Unreachable::new(&io::Error::other("no snapshot profile")).into())
    }
}
async fn start(id: u64, b: &Arc<Mutex<Bus>>, d: &Domain, path: &Path, recover: bool) -> Engine {
    let dir = path.join(id.to_string());
    let factory = Factory {
        me: id,
        bus: b.clone(),
    };
    let r = if recover {
        // A stopped core may still have a log reader releasing the store.
        // Never start the replacement until it acquires the owner lock.
        timeout(Duration::from_secs(3), async {
            loop {
                match Voter::reopen(&dir, d.clone(), id, factory.clone()).await {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        sleep(Duration::from_millis(10)).await;
                    }
                    result => return result,
                }
            }
        })
        .await
        .expect("stopped voter did not release its store")
    } else {
        Voter::create(&dir, d.clone(), id, factory).await
    }
    .unwrap();
    b.lock().unwrap().nodes.insert(id, r.clone());
    r
}
async fn live_leader(nodes: &BTreeMap<u64, Engine>, exclude: Option<u64>) -> u64 {
    timeout(Duration::from_secs(8), async {
        loop {
            for (id, r) in nodes {
                if exclude == Some(*id) {
                    continue;
                }
                let m = r.metrics();
                assert!(m.running_state.is_ok(), "node {id}: {m:?}");
                if m.state == ServerState::Leader
                    && m.last_applied
                        .is_some_and(|p| p.leader_id.term == m.current_term)
                    && matches!(
                        timeout(Duration::from_millis(350), r.barrier()).await,
                        Ok(Ok(()))
                    )
                {
                    return *id;
                }
            }
            sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "elect with exclusion {exclude:?}: {:?}",
            nodes
                .iter()
                .map(|(i, r)| (i, r.metrics()))
                .collect::<Vec<_>>()
        )
    })
}
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn recheck_needs_a_new_quorum_on_the_same_voter() {
    let tmp = tempfile::tempdir().unwrap();
    let bus = Arc::new(Mutex::new(Bus::default()));
    let d = Domain {
        pool: [1; 16],
        dataset: [2; 16],
        root: [3; 32],
        filesystem: false,
        volume_bytes: 0,
        peer_cache_slots: None,
    };
    let mut nodes = BTreeMap::new();
    for id in 1..=3 {
        nodes.insert(id, start(id, &bus, &d, tmp.path(), false).await);
    }
    nodes[&1].bootstrap().await.unwrap();
    let leader = live_leader(&nodes, None).await;
    let r = &nodes[&leader];
    let term = r.metrics().current_term;
    let refused: BTreeMap<_, _> = (1..=3)
        .filter(|&id| id != leader)
        .map(|id| ((leader, id), 1))
        .collect();
    bus.lock().unwrap().refuse_next_probes = refused.clone();
    let reply = r.barrier().await;
    assert_eq!(bus.lock().unwrap().refused_probes, refused);
    reply.expect("a complete new round on the same leader");
    assert_eq!(r.metrics().current_term, term);

    bus.lock().unwrap().cut = Some(leader);
    assert_eq!(
        r.barrier().await.unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    bus.lock().unwrap().nodes.clear();
    for (_, r) in nodes {
        r.stop().await.unwrap();
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn canonical_read_check_recovers_after_two_complete_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let bus = Arc::new(Mutex::new(Bus::default()));
    let (domain, seed) = volume::seed(dir, [72; 16]);
    let mut nodes = BTreeMap::new();
    for id in 1..=3 {
        let member = dir.join(format!("member-{id}"));
        volume::copy_member(&seed, &member);
        let node = Voter::open_canonical(
            &dir.join(format!("log-{id}")),
            domain.clone(),
            id,
            Factory {
                me: id,
                bus: bus.clone(),
            },
            |read_only| volume::open_member(dir, &member, read_only),
            "vol".to_owned(),
            true,
            None,
        )
        .await
        .unwrap();
        bus.lock().unwrap().nodes.insert(id, node.clone());
        nodes.insert(id, node);
    }
    nodes[&1].bootstrap().await.unwrap();
    let leader = live_leader(&nodes, None).await;
    let node = &nodes[&leader];
    let term = node.metrics().current_term;
    let refused: BTreeMap<_, _> = (1..=3)
        .filter(|&id| id != leader)
        .map(|id| ((leader, id), 2))
        .collect();
    bus.lock().unwrap().refuse_next_probes = refused.clone();
    let reply = node.barrier().await;
    assert_eq!(bus.lock().unwrap().refused_probes, refused);
    reply.expect("a complete third round on the same leader");
    assert_eq!(node.metrics().current_term, term);

    bus.lock().unwrap().cut = Some(leader);
    assert_eq!(
        node.barrier().await.unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    bus.lock().unwrap().nodes.clear();
    for (_, node) in nodes {
        node.stop().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn isolated_leader_cannot_grant_and_new_majority_keeps_committed_reader() {
    let tmp = tempfile::tempdir().unwrap();
    let b = Arc::new(Mutex::new(Bus::default()));
    let d = Domain {
        pool: [1; 16],
        dataset: [2; 16],
        root: [3; 32],
        filesystem: false,
        volume_bytes: 0,
        peer_cache_slots: None,
    };
    let mut nodes = BTreeMap::new();
    for id in 1..=3 {
        nodes.insert(id, start(id, &b, &d, tmp.path(), false).await);
    }
    nodes[&1].bootstrap().await.unwrap();
    let old = live_leader(&nodes, None).await;
    // Enrollment is a trusted input in this test, not a TLS certificate test.
    let client = |n: u8| EnrolledHolder {
        scope: Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: [n; 16],
            incarnation: Nz::MIN,
        },
        leaf: vec![n; 30].into(),
    };
    let r = &nodes[&old];
    let acquire = r.inspect(|t| t.acquire(client(4), Access::Read).unwrap());
    let first = timeout(Duration::from_secs(3), r.propose(&acquire))
        .await
        .unwrap()
        .unwrap();
    let Decision::Offered(reader) = first.1 else {
        panic!("no read grant")
    };
    assert_eq!(reader.view.applied_index.get(), first.0);
    b.lock().unwrap().cut = Some(old);
    let minority = r.inspect(|t| t.acquire(client(5), Access::Read).unwrap());
    let rejected = timeout(Duration::from_millis(650), r.propose(&minority)).await;
    assert!(!matches!(rejected, Ok(Ok(_))), "minority reported commit");
    assert!(
        r.metrics().last_log_index.is_some_and(|i| i > first.0),
        "test must leave a real uncommitted suffix"
    );
    assert_eq!(r.inspect(|t| t.blockers().collect::<Vec<_>>()), [reader]);
    let new = live_leader(&nodes, Some(old)).await;
    let n = &nodes[&new];
    assert_eq!(n.inspect(|t| t.blockers().collect::<Vec<_>>()), [reader]);
    let wait = n.inspect(|t| t.acquire(client(6), Access::Write).unwrap());
    let Decision::Waiting(ticket) = n.propose(&wait).await.unwrap().1 else {
        panic!("writer not queued")
    };
    let activate = n.inspect(|t| t.activate_writer(ticket));
    assert_eq!(n.propose(&activate).await.unwrap().1, Decision::Busy);
    let target_index = n.metrics().last_applied.unwrap().index;
    b.lock().unwrap().nodes.remove(&old);
    let old_r = nodes.remove(&old).unwrap();
    old_r.stop().await.unwrap();
    drop(old_r);
    b.lock().unwrap().cut = None;
    nodes.insert(old, start(old, &b, &d, tmp.path(), true).await);
    timeout(Duration::from_secs(8), async {
        loop {
            let v = &nodes[&old];
            let metrics = v.metrics();
            assert!(metrics.running_state.is_ok(), "reopen: {metrics:?}");
            if metrics
                .last_applied
                .is_some_and(|id| id.index >= target_index)
            {
                assert_eq!(v.inspect(|t| t.blockers().collect::<Vec<_>>()), [reader]);
                assert_eq!(v.inspect(|t| t.waiting_ticket()), Some(ticket));
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("recover and replace uncommitted suffix");
    b.lock().unwrap().nodes.clear();
    for (_, r) in std::mem::take(&mut nodes) {
        r.stop().await.unwrap();
    }
    // Lose all volatile engines, transports and state machines. No bootstrap,
    // no grants reconstructed from test data, no supplied commit index.
    let cold = Arc::new(Mutex::new(Bus::default()));
    for id in 1..=3 {
        nodes.insert(id, start(id, &cold, &d, tmp.path(), true).await);
    }
    let l = live_leader(&nodes, None).await;
    let leader = &nodes[&l];
    assert!(leader.bootstrap().await.is_err());
    assert_eq!(
        leader.inspect(|t| t.blockers().collect::<Vec<_>>()),
        [reader]
    );
    assert_eq!(leader.inspect(|t| t.waiting_ticket()), Some(ticket));
    let activate = leader.inspect(|t| t.activate_writer(ticket));
    assert_eq!(leader.propose(&activate).await.unwrap().1, Decision::Busy);
    cold.lock().unwrap().nodes.clear();
    for (_, r) in nodes {
        r.stop().await.unwrap();
    }
}
