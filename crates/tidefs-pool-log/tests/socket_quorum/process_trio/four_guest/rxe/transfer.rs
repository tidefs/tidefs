// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Each phase byte schedules a test boundary only. It carries no grant, digest or payload.
use super::{
    super::client::{live, stop_guest},
    *,
};
use std::net::Ipv6Addr;
use tidefs_delegation_rpc::{
    authority::pairing::Lookup, CacheReadError, InlineLookup, VolumeCache,
};
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll};
use tidefs_rdma_stage::peer::{DemandPeer, Identity, Role};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
const ALL: [u64; 3] = [1, 2, 3];
const CTRL: u16 = 19301;
const DATA: u16 = 19302;
struct Node {
    c: Client,
    h: Holder,
    identity: Identity,
}
struct Input {
    f: fs::File,
    roots: RootCertStore,
    peers: [Peer; 3],
}
impl Input {
    fn open(slot: usize) -> Self {
        let (id, mut f) = bundle();
        assert_eq!(id, slot);
        assert_eq!(get(&mut f), PROFILE);
        let mut roots = RootCertStore::empty();
        roots.add(get(&mut f).into()).unwrap();
        let peers = std::array::from_fn(|i| peer(addr(i + 1, SERVICE), 1, get(&mut f).into()));
        Self { f, roots, peers }
    }
    fn node(&mut self, dir: &Path, scope: Scope) -> Node {
        let cert: CertificateDer = get(&mut self.f).into();
        let key: PrivateKeyDer = PrivatePkcs8KeyDer::from(get(&mut self.f)).into();
        let chain = vec![cert];
        Node {
            c: Client::new(
                domain(),
                self.peers.clone(),
                self.roots.clone(),
                chain.clone(),
                key.clone_key(),
            )
            .unwrap(),
            identity: Identity::new(self.roots.clone(), chain.clone(), key.clone_key()).unwrap(),
            h: Holder::start(dir, scope, self.roots.clone(), chain, key).unwrap(),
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
async fn prepare(n: &Node, cache: &VolumeCache) -> GrantOffer {
    let (_, TryGrant::Granted(o)) = live(&ALL, async |id| {
        n.c.try_acquire(id, &n.h, Access::Read, Nz::MIN).await
    })
    .await
    else {
        panic!("no read grant")
    };
    live(&ALL, async |id| {
        n.c.prepare_read(id, cache, &n.h, o.serial, 0, 0).await
    })
    .await
    .1
    .publish(&mut [])
    .unwrap();
    assert!(matches!(
        cache.inline(&n.h, o.serial, 0, 4096).unwrap(),
        InlineLookup::Miss(_)
    ));
    o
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
#[path = "sink.rs"]
mod sink;
#[path = "source.rs"]
mod source;
