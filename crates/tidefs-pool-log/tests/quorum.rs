// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Three independently persisted Raft nodes, with a controllable in-process
//! message transport. This test never chooses a term, log index or commit cut.
use openraft::{
    errors::{RPCError, ReplicationClosed, StreamingError, Unreachable},
    network::{RPCOption, RaftNetworkV2, RaftNetworkFactory},
    type_config::alias::{SnapshotOf, VoteOf},
    raft::*,
    OptionalSend, ServerState,
};
use std::{
    collections::BTreeMap,
    future::Future, io,
    num::NonZeroU64 as Nz,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tidefs_delegation_rpc::{
    authority::{Decision, EnrolledHolder},
    Access, Scope,
};
use tidefs_pool_log::{Domain, LogNode, Types, Voter};
use tokio::time::{sleep, timeout};

#[path = "support/volume.rs"]
mod volume;

type Engine = Voter;
#[derive(Default)]
struct Bus {
    nodes: BTreeMap<u64, Engine>,
    cut: Option<u64>,
    last_commit_notice: Option<u64>,
    refuse_next_probes: BTreeMap<(u64, u64), usize>,
    refused_probes: BTreeMap<(u64, u64), usize>,
    pre_votes_sent: BTreeMap<(u64, u64), usize>,
}
#[derive(Clone)]
struct Factory {
    me: u64,
    bus: Arc<Mutex<Bus>>,
}
struct Link {
    f: Factory,
    to: u64,
    heartbeat: bool,
}
impl tidefs_pool_log::transport::CanonicalNetwork for Factory {
    fn roster_for(&self, _: &Domain, slot: u64) -> io::Result<[u8; 32]> {
        assert_eq!(self.me, slot);
        Ok([1; 32])
    }
}

impl RaftNetworkFactory<Types> for Factory {
    type Network = Link;
    async fn new_client(&mut self, to: u64, _: &LogNode) -> Link {
        Link { f: self.clone(), to, heartbeat: false }
    }
    async fn new_heartbeat_client(&mut self, to: u64, _: &LogNode) -> Link {
        Link { f: self.clone(), to, heartbeat: true }
    }
}
impl Link {
    fn peer(&self) -> Result<Engine, Unreachable<Types>> {
        let b = self.f.bus.lock().unwrap();
        if b.cut != Some(self.f.me) && b.cut != Some(self.to) {
            if let Some(n) = b.nodes.get(&self.to) {
                return Ok(n.clone());
            }
        }
        Err(Unreachable::new(&io::Error::other("disconnected")))
    }
}
impl RaftNetworkV2<Types> for Link {
    type SnapshotData = ();

    async fn append_entries(
        &mut self,
        msg: AppendEntriesRequest<Types>,
        _: RPCOption,
    ) -> Result<AppendResult<Types>, RPCError<Types>> {
        // Drop the whole message, never modify the leader's commit index.
        let limit = self.f.bus.lock().unwrap().last_commit_notice;
        if matches!((limit, msg.leader_commit), (Some(n), Some(id)) if id.index > n) {
            return Err(Unreachable::new(&io::Error::other("commit notice lost")).into());
        }
        if self.heartbeat {
            let mut bus = self.f.bus.lock().unwrap();
            let key = (self.f.me, self.to);
            let remaining = bus.refuse_next_probes.entry(key).or_default();
            if *remaining != 0 {
                *remaining -= 1;
                *bus.refused_probes.entry(key).or_default() += 1;
                return Err(Unreachable::new(&io::Error::other("read heartbeat refused")).into());
            }
        }
        self.peer()?
            .append(self.f.me, msg)
            .await
            .map_err(|e| Unreachable::new(&e).into())
    }
    async fn vote(
        &mut self,
        msg: VoteRequest<Types>,
        _: RPCOption,
    ) -> Result<VoteResponse<Types>, RPCError<Types>> {
        self.peer()?
            .vote(self.f.me, msg)
            .await
            .map_err(|e| Unreachable::new(&e).into())
    }
    async fn pre_vote(&mut self, msg: VoteRequest<Types>, _: RPCOption) -> Result<VoteResponse<Types>, RPCError<Types>> {
        *self.f.bus.lock().unwrap().pre_votes_sent.entry((self.f.me, self.to)).or_default() += 1;
        self.peer()?.pre_vote(self.f.me, msg).await.map_err(|e| Unreachable::new(&e).into())
    }
    async fn full_snapshot(
        &mut self, _: VoteOf<Types>, _: SnapshotOf<Types, ()>,
        _: impl Future<Output = ReplicationClosed> + OptionalSend + 'static, _: RPCOption,
    ) -> Result<SnapshotResponse<Types>, StreamingError<Types>> {
        Err(Unreachable::new(&io::Error::other("no snapshot profile")).into())
    }
}
// A stopped core may still have a log reader releasing the store.
// Never start the replacement until it acquires the owner lock.
async fn reopen(mut attempt: impl AsyncFnMut() -> io::Result<Engine>) -> Engine {
    timeout(Duration::from_secs(3), async {
        loop {
            match attempt().await {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    sleep(Duration::from_millis(10)).await;
                }
                result => break result.unwrap(),
            }
        }
    })
    .await
    .expect("stopped voter did not release its store")
}

async fn start(id: u64, b: &Arc<Mutex<Bus>>, d: &Domain, path: &Path, recover: bool) -> Engine {
    let dir = path.join(id.to_string());
    let factory = Factory {
        me: id,
        bus: b.clone(),
    };
    let r = if recover {
        reopen(|| Voter::reopen(&dir, d.clone(), id, factory.clone())).await
    } else {
        Voter::create(&dir, d.clone(), id, factory).await.unwrap()
    };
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
async fn isolated_follower_rejoins_without_advancing_its_durable_vote() {
    let tmp = tempfile::tempdir().unwrap();
    let bus = Arc::new(Mutex::new(Bus::default()));
    let d = Domain { pool: [1; 16], dataset: [2; 16], root: [3; 32], filesystem: false, volume_bytes: 0 };
    let mut nodes = BTreeMap::new();
    for id in 1..=3 {
        nodes.insert(id, start(id, &bus, &d, tmp.path(), false).await);
    }
    nodes[&1].bootstrap().await.unwrap();
    let leader = live_leader(&nodes, None).await;
    let follower = (1..=3).find(|&n| n != leader).unwrap();
    let term = nodes[&leader].metrics().current_term;
    let committed = nodes[&leader].metrics().last_applied;
    let follower_metrics = || nodes[&follower].metrics();
    timeout(Duration::from_secs(3), async {
        while !follower_metrics().vote.committed || follower_metrics().last_applied != committed {
            sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let image = tmp.path().join(follower.to_string()).join("image");
    let before = std::fs::read(&image).unwrap();
    {
        let mut b = bus.lock().unwrap();
        b.pre_votes_sent.clear();
        b.cut = Some(follower);
    }
    // Observe at least two actual failed rounds, not a sleep assumed to exceed the timeout.
    timeout(Duration::from_secs(8), async {
        while bus.lock().unwrap().pre_votes_sent.get(&(follower, leader)).copied().unwrap_or(0) < 2 {
            sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(follower_metrics().current_term, term);
    assert_eq!(std::fs::read(image).unwrap(), before);
    nodes[&leader].barrier().await.unwrap();
    bus.lock().unwrap().cut = None;
    nodes[&leader].barrier().await.unwrap();
    assert_eq!(nodes[&leader].metrics().current_term, term);
    bus.lock().unwrap().cut = Some(leader);
    let successor = live_leader(&nodes, Some(leader)).await;
    assert!(nodes[&successor].metrics().current_term > term);
    bus.lock().unwrap().nodes.clear();
    for (_, node) in nodes { node.stop().await.unwrap(); }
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

async fn open_volume(
    dir: &Path,
    domain: &Domain,
    bus: &Arc<Mutex<Bus>>,
    id: u64,
    journal: &Path,
    create: bool,
) -> io::Result<Engine> {
    let member = dir.join(format!("member-{id}"));
    let node = Voter::open_canonical(
        journal,
        domain.clone(),
        id,
        Factory {
            me: id,
            bus: bus.clone(),
        },
        |read_only| volume::open_member(dir, &member, read_only),
        "vol".to_owned(),
        create,
        None,
    )
    .await?;
    bus.lock().unwrap().nodes.insert(id, node.clone());
    Ok(node)
}

async fn volume_trio(dir: &Path, bus: &Arc<Mutex<Bus>>) -> (Domain, BTreeMap<u64, Engine>) {
    let (domain, seed) = volume::seed(dir, [72; 16]);
    let mut nodes = BTreeMap::new();
    for id in 1..=3 {
        volume::copy_member(&seed, &dir.join(format!("member-{id}")));
        let journal = dir.join(format!("log-{id}"));
        let node = open_volume(dir, &domain, bus, id, &journal, true)
            .await
            .unwrap();
        nodes.insert(id, node);
    }
    nodes[&1].bootstrap().await.unwrap();
    (domain, nodes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn canonical_read_check_recovers_after_two_lost_heartbeats_per_peer() {
    let tmp = tempfile::tempdir().unwrap();
    let bus = Arc::new(Mutex::new(Bus::default()));
    let (_, nodes) = volume_trio(tmp.path(), &bus).await;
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
    reply.expect("fresh heartbeats recover on the same leader");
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
async fn surviving_journal_recovers_a_write_neither_follower_applied() {
    use tidefs_delegation_rpc::{authority::WriteStatus, Holder};
    use tokio_rustls::rustls::{pki_types::PrivateKeyDer, RootCertStore};

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let bus = Arc::new(Mutex::new(Bus::default()));
    let (domain, nodes) = volume_trio(dir, &bus).await;
    let leader = live_leader(&nodes, None).await;
    let current = &nodes[&leader];
    let follower = leader % 3 + 1;
    let behind = follower % 3 + 1;

    // Local holder admission, not a test of the TLS transport.
    let key = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let client = EnrolledHolder {
        scope: Scope {
            pool: domain.pool,
            dataset: domain.dataset,
            holder: [4; 16],
            incarnation: Nz::MIN,
        },
        leaf: key.cert.into(),
    };
    let holder = Holder::start(
        dir,
        client.scope,
        RootCertStore::empty(),
        vec![client.leaf.clone()],
        PrivateKeyDer::Pkcs8(key.key_pair.serialize_der().into()),
    )
    .unwrap();
    let wait = current.inspect(|t| t.acquire(client, Access::Write).unwrap());
    let Decision::Waiting(ticket) = current.propose(&wait).await.unwrap().1 else {
        panic!("writer not queued")
    };
    let activate = current.inspect(|t| t.activate_writer(ticket));
    let (before, Decision::Offered(offer)) = current.propose(&activate).await.unwrap() else {
        panic!("writer not granted")
    };
    holder.offer(offer).unwrap();
    timeout(Duration::from_secs(8), async {
        while !nodes
            .values()
            .all(|n| n.metrics().last_applied.is_some_and(|i| i.index >= before))
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Only one follower can receive the write. It must reply to the
    // append before the leader can announce that the write committed.
    {
        let mut b = bus.lock().unwrap();
        b.cut = Some(behind);
        b.last_commit_notice = Some(before);
    }
    let data = [0x73; 4096];
    let mut op = domain
        .prepare_write(&holder, offer.serial, Nz::MIN, domain.root, 0, &data)
        .unwrap();
    let reply = timeout(Duration::from_secs(5), current.write(op.request()))
        .await
        .unwrap()
        .unwrap();
    let written = op.resolve(&reply).unwrap();
    assert_eq!(written.status, WriteStatus::Written);
    assert_eq!(written.count, 4096);
    assert!(written.index.get() > before);
    bus.lock().unwrap().nodes.clear();
    for (_, node) in nodes {
        node.stop().await.unwrap();
    }
    for id in [leader, follower, behind] {
        let member = dir.join(format!("member-{id}"));
        let pool = volume::open_member(dir, &member, true).unwrap();
        let history = pool.replicated_volume_history().unwrap();
        if id == leader {
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].write.index, written.index.get());
            assert_eq!(history[0].after, written.root);
        } else {
            assert!(history.is_empty());
        }
    }

    // Neither intact member is sufficient without the original journal.
    // Restore only the two followers. Never retry the write.
    let cold = Arc::new(Mutex::new(Bus::default()));
    let missing = dir.join("missing");
    let err = open_volume(dir, &domain, &cold, follower, &missing, false)
        .await
        .err()
        .expect("bound member opened without a journal");
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert!(!missing.exists());
    let mut survivors = BTreeMap::new();
    for id in [follower, behind] {
        let journal = dir.join(format!("log-{id}"));
        let node = reopen(|| open_volume(dir, &domain, &cold, id, &journal, false)).await;
        survivors.insert(id, node);
    }
    let next = live_leader(&survivors, None).await;
    let mut dst = [0; 4096];
    let root = survivors[&next]
        .read_volume(&holder, offer.serial, 0, &mut dst)
        .await
        .unwrap();
    assert_eq!(root, written.root);
    assert_eq!(dst, data);
    cold.lock().unwrap().nodes.clear();
    for (_, node) in survivors {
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
