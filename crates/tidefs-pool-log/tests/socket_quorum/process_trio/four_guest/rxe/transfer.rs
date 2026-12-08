// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Each phase byte schedules a test boundary only. It carries no grant, digest or payload.
use super::{
    super::client::{live, stop_guest},
    *,
};
use std::net::Ipv6Addr;
use tidefs_canonical_frame::{encode_into, FrameRef, MAX_PAYLOAD};
use tidefs_delegation_rpc::{authority::pairing::Lookup, CacheReadError, VolumeCache};
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll};
use tidefs_rdma_stage::peer::{DemandEndpoint, Identity, IncomingDemand, PreparedSend, Role};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
const ALL: [u64; 3] = [1, 2, 3];
const CTRL: u16 = 19301;
const DATA: u16 = 19302;
const BLOCK: u64 = 2049;
const HOLE: u64 = BLOCK + 1;
struct Node {
    d: Domain,
    c: Client,
    h: Holder,
    identity: Identity,
}
struct Input {
    d: Domain,
    f: fs::File,
    roots: RootCertStore,
    peers: [Peer; 3],
}
impl Input {
    fn open(slot: usize) -> Self {
        Self::profile(slot, PROFILE)
    }
    fn profile(slot: usize, profile: &[u8]) -> Self {
        let (id, mut f) = bundle();
        assert_eq!(id, slot);
        assert_eq!(get(&mut f), profile);
        let d = read_domain(&mut f);
        let mut roots = RootCertStore::empty();
        roots.add(get(&mut f).into()).unwrap();
        let peers = std::array::from_fn(|i| peer(addr(i + 1, SERVICE), 1, get(&mut f).into()));
        Self { d, f, roots, peers }
    }
    fn node(&mut self, dir: &Path, scope: fn(&Domain) -> Scope) -> Node {
        let cert: CertificateDer = get(&mut self.f).into();
        let key: PrivateKeyDer = PrivatePkcs8KeyDer::from(get(&mut self.f)).into();
        let chain = vec![cert];
        Node {
            d: self.d.clone(),
            c: Client::new(
                self.d.clone(),
                self.peers.clone(),
                self.roots.clone(),
                chain.clone(),
                key.clone_key(),
            )
            .unwrap(),
            identity: Identity::new(self.roots.clone(), chain.clone(), key.clone_key()).unwrap(),
            h: Holder::start(dir, scope(&self.d), self.roots.clone(), chain, key).unwrap(),
        }
    }
    fn last(mut self) -> Vec<u8> {
        let b = get(&mut self.f);
        assert_eq!(Read::read(&mut self.f, &mut [0]).unwrap(), 0);
        b
    }
}
fn gates() -> [[u8; 16]; 2] {
    let g = ["TIDEFS_TEST_LOCAL_RC_GID", "TIDEFS_TEST_REMOTE_RC_GID"].map(|n| {
        std::env::var(n)
            .unwrap()
            .parse::<Ipv6Addr>()
            .unwrap()
            .octets()
    });
    assert_ne!(g[0], g[1]);
    g
}
async fn acquire(n: &Node) -> GrantOffer {
    let (_, TryGrant::Granted(o)) = live(&ALL, async |id| {
        n.c.try_acquire(id, &n.h, Access::Read, Nz::MIN).await
    })
    .await
    else {
        panic!("no read grant")
    };
    o
}
async fn witness(n: &Node, o: GrantOffer, block: u64) -> [FrameRef; 2] {
    live(&ALL, async |id| n.c.canonical_block_witness(id, &n.h, o, block).await).await.1
}
fn prepare_frame<'a>(
    endpoint: &DemandEndpoint<'a, '_>,
    s: std::net::TcpStream,
    reference: FrameRef,
    data: &[u8],
) -> PreparedSend<'a> {
    let demand = IncomingDemand::accept(endpoint.identity, s, &endpoint.pair.sink().1).unwrap();
    assert_eq!(demand.ordinal(), reference.key.ordinal);
    demand.prepare_witnessed_send(endpoint, reference, |frame| {
        assert_eq!(encode_into(reference.key, data, frame), Ok(reference));
        Ok(())
    }).unwrap()
}
async fn expect(s: &mut TcpStream, b: u8) {
    assert_eq!(
        timeout(Duration::from_secs(30), s.read_u8())
            .await
            .unwrap()
            .unwrap(),
        b
    );
}
async fn signal(s: &mut TcpStream, b: u8) {
    s.write_u8(b).await.unwrap();
}
fn socket(s: TcpStream) -> std::net::TcpStream {
    let s = s.into_std().unwrap();
    s.set_nonblocking(false).unwrap();
    s
}
async fn seed(w: &Node, block: &[u8]) -> [u8; 32] {
    let (_, TryGrant::Granted(g)) = live(&ALL, async |id| {
        w.c.try_acquire(id, &w.h, Access::Write, Nz::MIN).await
    })
    .await
    else {
        panic!("no writer")
    };
    let mut op = w.d
        .prepare_write(&w.h, g.serial, Nz::MIN, g.view.root_digest, BLOCK * 4096, block)
        .unwrap();
    let (_, ack) = live(&ALL, async |id| w.c.write(id, op.request()).await).await;
    let before = op.resolve(&ack).unwrap();
    assert_eq!(before.status, WriteStatus::Written);
    let (_, p) = live(&ALL, async |id| {
        w.c.prepare_return(id, &w.h, g.serial).await
    })
    .await;
    live(&ALL, async |id| {
        w.c.finish_return(id, p.as_ref().unwrap()).await
    })
    .await;
    before.root
}
#[path = "flight.rs"]
mod flight;

#[path = "loss.rs"]
mod loss;

fn serial(what: &str) {
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).unwrap();
    assert_eq!(s.trim_end(), what);
}
async fn ticket(ids: &[u64], w: &Node) -> Nz {
    let (_, QueueResult::Waiting(t)) =
        live(ids, async |id| w.c.queue_writer(id, &w.h, inc(2)).await).await
    else {
        panic!("writer bypassed a retained reader")
    };
    t
}
