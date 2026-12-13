// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_delegation_rpc::{CacheReadError, VolumeCache};
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll};
const DATA_BLOCK: u64 = 2049;
const DATA_OFFSET: u64 = DATA_BLOCK * 4096;

// Only the witness RPC carries voter authority. Fixture-known bytes stand in
// for the RDMA provider; the cache still verifies both fragment identities.
pub(super) async fn stage_block<'a>(
    ids: &[u64],
    c: &Client,
    cache: &'a VolumeCache,
    h: &'a Holder,
    o: GrantOffer,
    block: u64,
    data: &[u8; 4096],
) -> tidefs_delegation_rpc::PreparedRead<'a> {
    let (_, refs) = live(ids, async |id| c.canonical_block_witness(id, h, o, block).await).await;
    cache.prepare_witnessed_block::<CacheReadError>(h, o, refs, |reference, dst| {
        let at = (reference.key.ordinal % 2) as usize * tidefs_canonical_frame::MAX_PAYLOAD;
        let end = at + dst.len();
        dst.copy_from_slice(&data[at..end]);
        Ok(())
    }).unwrap()
}
fn recalled_reader(o: GrantOffer) -> tidefs_delegation_rpc::authority::BlockingGrant {
    assert_eq!(o.mode, Access::Read);
    tidefs_delegation_rpc::authority::BlockingGrant {
        holder: o.scope.holder,
        incarnation: o.scope.incarnation,
        serial: o.serial,
        mode: o.mode,
        recall_requested: true,
        peer_cache_charged: false,
    }
}
pub(super) async fn live<T>(
    ids: &[u64],
    mut call: impl AsyncFnMut(u64) -> std::io::Result<T>,
) -> (u64, T) {
    timeout(Duration::from_secs(30), async {
        loop {
            for &id in ids {
                if let Ok(r) = call(id).await {
                    return (id, r);
                }
            }
            sleep(Duration::from_millis(40)).await
        }
    })
    .await
    .expect("no authoritative response from the surviving services")
}
pub(super) fn stop_guest(id: u64) {
    assert!((1..=3).contains(&id));
    println!("\nS9-STOP-VOTER {id}");
    std::io::stdout().flush().unwrap();
    let mut ack = String::new();
    std::io::stdin().read_line(&mut ack).unwrap();
    assert_eq!(ack.trim_end(), format!("STOPPED {id}"));
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires three voter guests and a fourth guest with external VM-stop acknowledgements"]
async fn takeover() {
    let dir = tempfile::tempdir().unwrap();
    let (d, [(wc, w), (rc, r)]) = holders(dir.path());
    let all = [1, 2, 3];
    let (_, TryGrant::Granted(o)) = live(&all, async |id| {
        wc.try_acquire(id, &w, Access::Write, Nz::MIN).await
    })
    .await
    else {
        panic!("no initial writer")
    };
    let mut bytes = [0; 4096];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut bytes)
        .unwrap();
    let mut op = d
        .prepare_write(&w, o.serial, Nz::MIN, o.view.root_digest, DATA_OFFSET, &bytes)
        .unwrap();
    let (_, receipt) = live(&all, async |id| wc.write(id, op.request()).await).await;
    let initial = op.resolve(&receipt).unwrap();
    assert_eq!(
        (initial.status, initial.count),
        (WriteStatus::Written, 4096)
    );
    let (_, p) = live(&all, async |id| wc.prepare_return(id, &w, o.serial).await).await;
    let p = p.unwrap();
    live(&all, async |id| wc.finish_return(id, &p).await).await;
    let (_, TryGrant::Granted(o)) = live(&all, async |id| {
        rc.try_acquire(id, &r, Access::Read, Nz::MIN).await
    })
    .await
    else {
        panic!("no reader")
    };
    assert_eq!(o.view.root_digest, initial.root);
    let cache = VolumeCache::default();
    let read = stage_block(&all, &rc, &cache, &r, o, DATA_BLOCK, &bytes).await;
    let (old, QueueResult::Waiting(ticket)) =
        live(&all, async |id| wc.queue_writer(id, &w, inc(2)).await).await
    else {
        panic!("writer bypassed read")
    };
    assert!(matches!(
        rc.poll_recall(old, &r, o.serial).await.unwrap(),
        RecallPoll::Draining
    ));
    stop_guest(old);
    let survivors: Vec<_> = all.into_iter().filter(|id| *id != old).collect();
    let (new, after) = live(&survivors, async |id| wc.queue_writer(id, &w, inc(2)).await).await;
    assert_eq!(after, QueueResult::Waiting(ticket));
    assert_ne!(old, new);
    assert!(matches!(
        rc.poll_recall(new, &r, o.serial).await.unwrap(),
        RecallPoll::Draining
    ));
    let mut dst = [0x55; 4096];
    assert!(matches!(
        read.publish(&mut dst),
        Err(CacheReadError::Gate(_))
    ));
    assert_eq!(dst, [0x55; 4096]);
    let (_, RecallPoll::Ready(p)) = live(&survivors, async |id| {
        rc.poll_recall(id, &r, o.serial).await
    })
    .await
    else {
        panic!("reader did not drain")
    };
    assert_eq!(
        wc.queue_writer(new, &w, inc(2)).await.unwrap(),
        QueueResult::Waiting(ticket)
    );
    let (_, idx) = live(&survivors, async |id| rc.finish_return(id, &p).await).await;
    let (new, QueueResult::Granted(o)) =
        live(&survivors, async |id| wc.queue_writer(id, &w, inc(2)).await).await
    else {
        panic!("return did not release ticket")
    };
    assert_eq!(o.view.root_digest, initial.root);
    wc.read_writer(new, &w, o.serial, initial.root, DATA_OFFSET, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, bytes);
    let mut op = d
        .prepare_write(&w, o.serial, Nz::MIN, initial.root, 0, &[0x41; 4096])
        .unwrap();
    let ack = wc.write(new, op.request()).await.unwrap();
    let next = op.resolve(&ack).unwrap();
    assert_eq!(next.status, WriteStatus::Written);
    assert_ne!(next.root, initial.root);
    println!("four guests: leader {old} stopped; replacement {new} preserved waiting ticket {ticket} through reader drain; return {idx}, prior block verified, new write at {}",next.index);
    let other = *survivors.iter().find(|id| **id != new).unwrap();
    stop_guest(other);
    let mut stale = [0x55; 4096];
    assert!(
        wc.read_writer(new, &w, o.serial, next.root, DATA_OFFSET, &mut stale)
            .await
            .is_err(),
        "sole voter satisfied a fresh read barrier"
    );
    assert_eq!(stale, [0x55; 4096]);
    let unresolved = d
        .prepare_write(&w, o.serial, inc(2), next.root, 0, &[0x42; 4096])
        .unwrap();
    assert!(
        wc.write(new, unresolved.request()).await.is_err(),
        "sole voter acknowledged a mutation"
    );
    tokio::net::TcpStream::connect(addr(new as usize, SERVICE))
        .await
        .unwrap();
    println!("four guests: sole reachable voter {new} refused a fresh read and did not acknowledge a new write");
}

fn holders(dir: &Path) -> (Domain, [(Client, Holder); 2]) {
    let (d, ids) = bindings();
    let mut ids = ids.into_iter();
    let holders = [scope_for(&d), reader_scope_for(&d)].map(|s| {
        let (c, roots, me) = ids.next().unwrap();
        let h = Holder::start(dir, s, roots, vec![me.cert], me.key).unwrap();
        (c, h)
    });
    (d, holders)
}
fn bindings() -> (Domain, [(Client, RootCertStore, Cred); 2]) {
    let (slot, mut f) = bundle();
    assert_eq!(slot, 4);
    let d = read_domain(&mut f);
    let mut roots = RootCertStore::empty();
    roots.add(get(&mut f).into()).unwrap();
    let peers = std::array::from_fn(|i| peer(addr(i + 1, SERVICE), 1, get(&mut f).into()));
    let ids = std::array::from_fn(|_| {
        let me = Cred {
            cert: get(&mut f).into(),
            key: PrivatePkcs8KeyDer::from(get(&mut f)).into(),
        };
        let c = Client::new(
            d.clone(),
            peers.clone(),
            roots.clone(),
            vec![me.cert.clone()],
            me.key.clone_key(),
        )
        .unwrap();
        (c, roots.clone(), me)
    });
    assert_eq!(f.read(&mut [0]).unwrap(), 0);
    (d, ids)
}
#[path = "restart.rs"]
mod restart;

#[path = "partition.rs"]
mod partition;
