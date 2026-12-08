// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Loopback crash qualification. Each voter owns its two bound listeners,
//! private enrollment keys and a distinct disk directory. The holder has no
//! Voter handle, may not read disk images, and learns leadership only via RPC.
use super::*;
use std::{
    fs,
    io::{Read, Write},
    net::SocketAddr,
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::Instant,
};
use tidefs_delegation_rpc::{authority::WriteStatus, GrantOffer};
use tidefs_pool_log::write_rpc::{Client, Enrollment, Server, TryGrant};
const ID: &str = "TIDEFS_TEST_TRIO_SLOT";
const EPOCH: &str = "TIDEFS_TEST_TRIO_EPOCH";
// A one-worker listener can close the next connection while the previous
// reply is still winding down. Repeat only an observation on the same slot.
async fn observe_slot<T>(mut observe: impl AsyncFnMut() -> std::io::Result<T>) -> T {
    timeout(Duration::from_secs(3), async {
        loop {
            match observe().await {
                Ok(v) => return v,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    sleep(Duration::from_millis(10)).await
                }
                Err(e) => panic!("slot observation failed: {e}"),
            }
        }
    })
    .await
    .expect("slot never returned an observation")
}
fn domain() -> Domain {
    Domain::empty_volume([41; 16], [42; 16])
}
fn scope() -> Scope {
    scope_for(&domain())
}
fn scope_for(d: &Domain) -> Scope {
    Scope {
        pool: d.pool,
        dataset: d.dataset,
        holder: [43; 16],
        incarnation: Nz::MIN,
    }
}
fn reader_scope() -> Scope {
    reader_scope_for(&domain())
}
fn reader_scope_for(d: &Domain) -> Scope {
    Scope {
        holder: [44; 16],
        ..scope_for(d)
    }
}
#[cfg(feature = "native-peer-tests")]
fn second_scope() -> Scope {
    second_scope_for(&domain())
}
fn second_scope_for(d: &Domain) -> Scope {
    Scope {
        holder: [45; 16],
        ..scope_for(d)
    }
}
fn inc(epoch: u64) -> Nz {
    Nz::new(epoch).unwrap()
}
fn peer(addr: SocketAddr, epoch: u64, leaf: CertificateDer<'static>) -> Peer {
    Peer {
        addr,
        incarnation: inc(epoch),
        leaf,
        name: "localhost".try_into().unwrap(),
    }
}
fn put(w: &mut impl Write, b: &[u8]) {
    w.write_all(&(b.len() as u32).to_le_bytes()).unwrap();
    w.write_all(b).unwrap()
}
fn get(r: &mut impl Read) -> Vec<u8> {
    let mut sz = [0; 4];
    r.read_exact(&mut sz).unwrap();
    let n = u32::from_le_bytes(sz) as usize;
    assert!(n <= 16384);
    let mut b = vec![0; n];
    r.read_exact(&mut b).unwrap();
    b
}

// A panic in the parent must not leave network listeners or disk owners alive.
struct Worker(Option<Child>);
impl Worker {
    fn kill(&mut self) {
        let mut ch = self.0.take().unwrap();
        ch.kill().unwrap();
        assert_eq!(ch.wait().unwrap().signal(), Some(9));
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(mut ch) = self.0.take() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}
struct Trio {
    workers: [Worker; 3],
    service: [Peer; 3],
    recall: Option<[SocketAddr; 3]>,
    domain: Domain,
}
impl Trio {
    fn start_fixture(
        dir: &Path,
        epoch: u64,
        ca: &CertificateDer<'static>,
        creds: &[Cred; 11],
        split: bool,
        canonical: Option<&Domain>,
    ) -> Self {
        Self::launch(
            dir,
            epoch,
            ca,
            &creds[..6],
            std::array::from_fn(|i| &creds[6 + i].cert),
            split,
            ["127.0.0.1:0".parse().unwrap(); 3],
            canonical,
        )
    }
    fn launch(
        dir: &Path,
        epoch: u64,
        ca: &CertificateDer<'static>,
        creds: &[Cred],
        holders: [&CertificateDer<'static>; 3],
        split: bool,
        data: [SocketAddr; 3],
        canonical: Option<&Domain>,
    ) -> Self {
        let mut workers: [Worker; 3] = std::array::from_fn(|i| {
            let path = dir.join(format!("slot-{}", i + 1));
            if epoch == 1 {
                fs::create_dir(&path).unwrap();
                if canonical.is_some() {
                    canonical::copy_member(&dir.join("seed"), &path.join("member"));
                }
            }
            Worker(Some(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--ignored", "--exact", "process_trio::voter_process"])
                    .env(ID, (i + 1).to_string())
                    .env(EPOCH, epoch.to_string())
                    .env("TIDEFS_TEST_TRIO_DATA", data[i].to_string())
                    .env("TIDEFS_TEST_SPLIT_INGRESS", if split { "1" } else { "0" })
                    .current_dir(path)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            ))
        });
        let bound: [(SocketAddr, SocketAddr, Option<SocketAddr>); 3] = std::array::from_fn(|i| {
            let p = dir.join(format!("slot-{}/ports-{epoch}", i + 1));
            let until = Instant::now() + Duration::from_secs(8);
            loop {
                match fs::read_to_string(&p) {
                    Ok(s) => {
                        let mut parts = s
                            .split_whitespace()
                            .map(|p| p.parse::<SocketAddr>().unwrap());
                        let a = parts.next().unwrap();
                        let b = parts.next().unwrap();
                        let recall = parts.next();
                        assert_eq!(recall.is_some(), split);
                        assert_eq!(parts.next(), None);
                        break (a, b, recall);
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::NotFound && Instant::now() < until =>
                    {
                        assert!(workers[i].0.as_mut().unwrap().try_wait().unwrap().is_none());
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("voter listener not ready: {e}"),
                }
            }
        });
        let service = std::array::from_fn(|i| peer(bound[i].1, epoch, creds[3 + i].cert.clone()));
        let binding = serde_json::to_vec(&canonical).unwrap();
        for (i, w) in workers.iter_mut().enumerate() {
            let stdin = w.0.as_mut().unwrap().stdin.as_mut().unwrap();
            put(stdin, &binding);
            put(stdin, ca);
            for (j, (addr, _, _)) in bound.iter().enumerate() {
                put(stdin, addr.to_string().as_bytes());
                put(stdin, &creds[j].cert)
            }
            put(stdin, creds[i].key.secret_der());
            put(stdin, &creds[3 + i].cert);
            put(stdin, creds[3 + i].key.secret_der());
            for leaf in holders {
                put(stdin, leaf)
            }
            stdin.flush().unwrap()
        }
        Self {
            workers,
            service,
            recall: split.then(|| bound.map(|(_, _, r)| r.unwrap())),
            domain: canonical.cloned().unwrap_or_else(domain),
        }
    }
    fn client(&self, roots: &RootCertStore, me: &Cred) -> Client {
        let client = Client::new(
            self.domain.clone(),
            self.service.clone(),
            roots.clone(),
            vec![me.cert.clone()],
            me.key.clone_key(),
        )
        .unwrap();
        match self.recall {
            Some(addrs) => client.with_recall_addresses(addrs).unwrap(),
            None => client,
        }
    }
    // During election/boot any IO error is unknown. Retry ONLY the same attempt
    // on the trusted three slots. Busy or Stale is a decision, not a redirect.
    async fn writer(&self, client: &Client, h: &Holder) -> (usize, GrantOffer) {
        timeout(Duration::from_secs(15), async {
            loop {
                for (i, w) in self.workers.iter().enumerate() {
                    if w.0.is_none() {
                        continue;
                    }
                    match client
                        .try_acquire(i as u64 + 1, h, Access::Write, Nz::MIN)
                        .await
                    {
                        Ok(TryGrant::Granted(o)) => return (i, o),
                        Ok(d) => panic!("writer attempt unexpectedly decided {d:?}"),
                        Err(_) => (),
                    }
                }
                sleep(Duration::from_millis(30)).await
            }
        })
        .await
        .expect("no reachable leader returned the original writer")
    }
}
#[test]
#[ignore = "private process entrypoint for the crash test"]
fn voter_process() {
    let id: usize = std::env::var(ID).unwrap().parse().unwrap();
    assert!((1..=3).contains(&id));
    let epoch: u64 = std::env::var(EPOCH).unwrap().parse().unwrap();
    assert!((1..=2).contains(&epoch));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(run_voter(id, epoch));
}
async fn run_voter(id: usize, epoch: u64) {
    let net_sock = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = std::env::var("TIDEFS_TEST_TRIO_DATA")
        .unwrap()
        .parse()
        .unwrap();
    let data_sock = TcpListener::bind(addr).await.unwrap();
    let recall_sock = match std::env::var("TIDEFS_TEST_SPLIT_INGRESS").as_deref() {
        Ok("1") => Some(TcpListener::bind("127.0.0.1:0").await.unwrap()),
        Ok("0") => None,
        _ => panic!("missing listener profile"),
    };
    let mut ports = format!(
        "{} {}",
        net_sock.local_addr().unwrap(),
        data_sock.local_addr().unwrap()
    );
    if let Some(l) = &recall_sock {
        ports.push_str(&format!(" {}", l.local_addr().unwrap()))
    }
    fs::write("ports.tmp", ports).unwrap();
    fs::rename("ports.tmp", format!("ports-{epoch}")).unwrap();
    let (canonical, services) = {
        let mut input = std::io::stdin().lock();
        let canonical: Option<Domain> = serde_json::from_slice(&get(&mut input)).unwrap();
        let d = canonical.clone().unwrap_or_else(domain);
        let services = fixture_services(&d, id, epoch, net_sock.local_addr().unwrap(), &mut input);
        (canonical, services)
    };
    // Parent holds the pipe until death. No test RPC to inspect/manipulate Raft.
    std::thread::spawn(|| {
        let _ = std::io::stdin().read(&mut [0]);
        std::process::exit(81)
    });
    serve_fixture(
        id,
        epoch,
        services,
        net_sock,
        data_sock,
        recall_sock,
        canonical,
    )
    .await;
}
fn fixture_services(
    d: &Domain,
    id: usize,
    epoch: u64,
    addr: SocketAddr,
    input: &mut impl Read,
) -> (VoterNet, Server) {
    let mut roots = RootCertStore::empty();
    roots.add(get(input).into()).unwrap();
    let roster: [Peer; 3] = std::array::from_fn(|_| {
        peer(
            String::from_utf8(get(input)).unwrap().parse().unwrap(),
            epoch,
            get(input).into(),
        )
    });
    assert_eq!(roster[id - 1].addr, addr);
    let local = roster[id - 1].leaf.clone();
    let key = PrivatePkcs8KeyDer::from(get(input)).into();
    let writer = scope_for(d);
    let svc = Server::new(
        d.clone(),
        id as u64,
        inc(epoch),
        roots.clone(),
        vec![get(input).into()],
        PrivatePkcs8KeyDer::from(get(input)).into(),
    )
    .unwrap()
    .with_enrollment(vec![
        Enrollment {
            holder: EnrolledHolder {
                scope: writer,
                leaf: get(input).into(),
            },
            maximum: Access::Write,
        },
        Enrollment {
            holder: EnrolledHolder {
                scope: reader_scope_for(d),
                leaf: get(input).into(),
            },
            maximum: Access::Read,
        },
        Enrollment {
            holder: EnrolledHolder {
                scope: second_scope_for(d),
                leaf: get(input).into(),
            },
            maximum: Access::Write,
        },
    ])
    .unwrap();
    let net = VoterNet::new(d.clone(), id as u64, roster, roots, vec![local], key).unwrap();
    (net, svc)
}
async fn serve_fixture(
    id: usize,
    epoch: u64,
    (net, svc): (VoterNet, Server),
    net_sock: TcpListener,
    data_sock: TcpListener,
    recall_sock: Option<TcpListener>,
    canonical: Option<Domain>,
) {
    let path = Path::new("./store");
    let v = if let Some(d) = canonical {
        Voter::open_canonical(
            path,
            d,
            id as u64,
            net.clone(),
            canonical::owner(Path::new("."), Path::new("member")),
            "vol".to_owned(),
            epoch == 1,
        )
        .await
    } else if epoch == 1 {
        Voter::create(path, domain(), id as u64, net.clone()).await
    } else {
        Voter::reopen(path, domain(), id as u64, net.clone()).await
    }
    .unwrap();
    let a = v.clone();
    let n = tokio::spawn(async move { net.serve(net_sock, a).await });
    let d = match recall_sock {
        None => tokio::spawn(svc.serve(data_sock, v.clone())),
        Some(r) => tokio::spawn(svc.serve_split(
            data_sock,
            r,
            v.clone(),
            tidefs_pool_log::write_rpc::SplitLimits::new(1, 1).unwrap(),
        )),
    };
    if id == 1 && epoch == 1 {
        v.bootstrap().await.unwrap()
    }
    tokio::select! {r=n=>panic!("voter transport ended: {r:?}"),r=d=>panic!("holder service ended: {r:?}")}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acknowledged_bytes_survive_leader_kill_and_minority_cannot_ack_new_write() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(temp.path(), [42; 16]);
    let mut trio = Trio::start_fixture(temp.path(), 1, &ca, &c, false, Some(&d));
    let client = trio.client(&roots, &c[6]);
    let h = Holder::start(
        temp.path(),
        scope_for(&d),
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    use reader_process::retry;
    let (_, offer) = trio.writer(&client, &h).await;
    let data = &holder_process::expected_block();
    let at = holder_process::BLOCK * 4096;
    let mut w = d
        .prepare_write(&h, offer.serial, Nz::MIN, offer.view.root_digest, at, data)
        .unwrap();
    let (_, ack) = retry(async |id| client.write(id, w.request()).await).await;
    let first = w.resolve(&ack).unwrap();
    assert_eq!(
        (first.status, first.count),
        (WriteStatus::Written, data.len() as u32)
    );
    assert_ne!(first.root, d.root);
    // A follower may replay the write receipt. Select the voter to kill by
    // a fresh quorum-checked read, not by the earlier offer or receipt.
    let mut verified = [0x55; 4096];
    let (serving, ()) = retry(async |id| {
        client
            .read_writer(id, &h, offer.serial, first.root, at, &mut verified)
            .await
    })
    .await;
    assert_eq!(&verified, data);
    let old = serving as usize - 1;
    trio.workers[old].kill();
    let (new, again) = trio.writer(&client, &h).await;
    assert_ne!(old, new);
    assert_eq!(again, offer);
    let id = new as u64 + 1;
    assert_eq!(
        client.write(id, w.request()).await.unwrap().outcome(),
        first
    );
    let mut dst = [0x55; 4096];
    assert!(client
        .read_writer(id, &h, offer.serial, d.root, at, &mut dst)
        .await
        .is_err());
    assert_eq!(dst, [0x55; 4096]);
    client
        .read_writer(id, &h, offer.serial, first.root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(&dst, data);
    // Leave the current leader as the sole process. It may still know its term,
    // store an uncommitted suffix, and report a *historical* receipt.
    let third = 3 - old - new;
    trio.workers[third].kill();
    let mut expected = *data;
    expected[238..241].copy_from_slice(b"XYZ");
    let mut next = d
        .prepare_write(&h, offer.serial, inc(2), first.root, at, &expected)
        .unwrap();
    assert!(
        client.write(id, next.request()).await.is_err(),
        "minority acknowledged a new write"
    );
    assert_eq!(
        client.write(id, w.request()).await.unwrap().outcome(),
        first
    );
    dst.fill(0x55);
    assert!(
        client
            .read_writer(id, &h, offer.serial, first.root, at, &mut dst)
            .await
            .is_err(),
        "unknown write must hold the local writer pin"
    );
    assert_eq!(dst, [0x55; 4096]);
    trio.workers[new].kill();
    drop(trio);
    // New listeners and service incarnations, same locked stores and credentials.
    let cold = Trio::start_fixture(temp.path(), 2, &ca, &c, false, Some(&d));
    let client = cold.client(&roots, &c[6]);
    let (slot, o) = cold.writer(&client, &h).await;
    assert_eq!(o, offer);
    let id = slot as u64 + 1;
    assert_eq!(
        client.write(id, w.request()).await.unwrap().outcome(),
        first
    );
    let ack = client.write(id, next.request()).await.unwrap();
    let second = next.resolve(&ack).unwrap();
    assert_eq!((second.status, second.count), (WriteStatus::Written, 4096));
    assert!(second.index > first.index);
    assert_eq!(
        client.write(id, next.request()).await.unwrap().outcome(),
        second
    );
    client
        .read_writer(id, &h, offer.serial, second.root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn voluntary_return_drains_across_takeover_and_replays_committed_receipt() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let mut trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&d));
    let holder = |scope, i: usize| {
        Holder::start(
            dir.path(),
            scope,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let writer = scope_for(&d);
    let w = holder(writer, 6);
    let r = holder(
        Scope {
            holder: [44; 16],
            ..writer
        },
        7,
    );
    let wc = trio.client(&roots, &c[6]);
    let rc = trio.client(&roots, &c[7]);
    use reader_process::retry;
    let (_, o) = trio.writer(&wc, &w).await;
    let data = &holder_process::expected_block();
    let block = holder_process::BLOCK;
    let at = block * 4096;
    let mut write = d
        .prepare_write(&w, o.serial, Nz::MIN, o.view.root_digest, at, data)
        .unwrap();
    // Admission does not reserve the leader. A failed transport reply is
    // unknown; only retry the same operand, grant, or numbered attempt.
    let (_, submitted) = retry(async |id| wc.write(id, write.request()).await).await;
    assert_eq!(submitted.outcome().status, WriteStatus::Written);
    // The write was committed, but its holder has not resolved the receipt yet.
    assert!(retry(async |id| wc.prepare_return(id, &w, o.serial).await)
        .await
        .1
        .is_none());
    assert!(w.begin(o.serial, Access::Read).is_err());
    assert_eq!(
        retry(async |id| rc.try_acquire(id, &r, Access::Read, Nz::MIN).await)
            .await
            .1,
        TryGrant::Busy
    );
    let written = write.resolve(&submitted).unwrap();
    // Stop the voter which actually answered both close requests, not a
    // candidate remembered from acquisition. No receipt is synthesized.
    let (id, (stale, repeat)) = retry(async |id| {
        let a = wc
            .prepare_return(id, &w, o.serial)
            .await?
            .expect("drained writer");
        let b = wc
            .prepare_return(id, &w, o.serial)
            .await?
            .expect("drained writer");
        Ok((a, b))
    })
    .await;
    assert_eq!(stale.binding(), repeat.binding());
    trio.workers[id as usize - 1].kill();
    let (new, permit) = timeout(Duration::from_secs(15), async {
        loop {
            for (i, worker) in trio.workers.iter().enumerate() {
                if worker.0.is_some() {
                    if let Ok(Some(p)) = wc.prepare_return(i as u64 + 1, &w, o.serial).await {
                        return (i, p);
                    }
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .expect("surviving leader did not renew recall");
    let id = new as u64 + 1;
    assert!(permit.binding().0.term > stale.binding().0.term);
    assert!(wc.finish_return(id, &stale).await.is_err());
    assert!(rc.finish_return(id, &permit).await.is_err());
    let raw = permit.binding().0.return_record();
    let peer = &trio.service[new];
    // The holder APIs reject cross-key use locally. Independently send the full
    // valid record using a different CA-valid credential to test the ingress too.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut extra = raw.to_vec();
    extra.push(0);
    for (cred, bytes, clean) in [
        (&c[7], raw.as_slice(), true),
        (&c[6], &raw[..raw.len() - 1], true),
        (&c[6], extra.as_slice(), true),
        (&c[6], raw.as_slice(), false),
    ] {
        let mut s = test_stream(peer, (&roots, cred), tidefs_delegation_rpc::ALPN)
            .await
            .unwrap();
        s.write_all(bytes).await.unwrap();
        s.flush().await.unwrap();
        if clean {
            s.shutdown().await.unwrap()
        } else {
            s.get_mut().0.shutdown().await.unwrap()
        }
        let mut response = [0; 1];
        let end = timeout(Duration::from_secs(5), s.read(&mut response))
            .await
            .expect("service must finish rejecting return");
        assert!(
            !matches!(end,Ok(n) if n!=0),
            "invalid return received response bytes"
        );
    }
    assert_eq!(
        rc.try_acquire(id, &r, Access::Read, inc(2)).await.unwrap(),
        TryGrant::Busy
    );
    // Lose the release ACK. Observe release *only* via admission of a distinct
    // reader. An explicitly decided Busy consumes its sequence; IO is unknown.
    abandon(peer, (&roots, &c[6]), tidefs_delegation_rpc::ALPN, &raw).await;
    let published = timeout(Duration::from_secs(5), async {
        let mut seq = 3;
        loop {
            match rc
                .try_acquire(id, &r, Access::Read, inc(seq))
                .await
                .unwrap()
            {
                TryGrant::Granted(o) => break o,
                TryGrant::Busy => {
                    seq += 1;
                    sleep(Duration::from_millis(15)).await
                }
                x => panic!("reader after lost ack: {x:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(published.view.root_digest, written.root);
    let release_slot = wc.finish_return(id, &permit).await.unwrap();
    assert!(release_slot < published.view.applied_index);
    assert!(wc.prepare_return(id, &w, o.serial).await.is_err());
    assert!(w.offer(o).is_err());
    assert!(wc.finish_return(id, &stale).await.is_err());
    use tidefs_canonical_frame::{FrameRef, MAX_PAYLOAD};
    use tidefs_delegation_rpc::{CacheReadError, VolumeCache};
    let refs = rc
        .canonical_block_witness(id, &r, published, block)
        .await
        .unwrap();
    let cache = VolumeCache::default();
    let mut dst = [0x55; 4096];
    cache
        .prepare_witnessed_block(&r, published, refs, |part: FrameRef, dst: &mut [u8]| {
            dst.copy_from_slice(
                data.chunks(MAX_PAYLOAD)
                    .nth((part.key.ordinal - 2 * block) as usize)
                    .unwrap(),
            );
            Ok::<(), CacheReadError>(())
        })
        .unwrap()
        .publish(&mut dst)
        .unwrap();
    assert_eq!(&dst, data);
    // No volatile "last seen" ACK. All voters die; the same permit must recover
    // the decision on the reopened stores without changing the new reader's row.
    for worker in &mut trio.workers {
        if worker.0.is_some() {
            worker.kill()
        }
    }
    drop(trio);
    let cold = Trio::start_fixture(dir.path(), 2, &ca, &c, false, Some(&d));
    let wc = cold.client(&roots, &c[6]);
    let rc = cold.client(&roots, &c[7]);
    let id = timeout(Duration::from_secs(15), async {
        loop {
            for id in 1..=3 {
                match wc.try_acquire(id, &w, Access::Write, inc(2)).await {
                    Ok(TryGrant::Busy) => return id,
                    Ok(x) => panic!("reader lost on replay: {x:?}"),
                    Err(_) => (),
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(wc.finish_return(id, &permit).await.unwrap(), release_slot);
    // A prepared cache hit still owns the reader pin; the local floor must
    // win even though these bytes are already verified and resident.
    let recovered = rc
        .canonical_block_witness(id, &r, published, block)
        .await
        .unwrap();
    assert_eq!(recovered, refs);
    let staged = cache
        .prepare_witnessed_block::<CacheReadError>(&r, published, recovered, |_, _| {
            panic!("expected a hit on the verified frames")
        })
        .unwrap();
    assert!(rc
        .prepare_return(id, &r, published.serial)
        .await
        .unwrap()
        .is_none());
    dst.fill(0x55);
    assert!(staged.publish(&mut dst).is_err());
    assert_eq!(dst, [0x55; 4096]);
    let done = rc
        .prepare_return(id, &r, published.serial)
        .await
        .unwrap()
        .unwrap();
    rc.finish_return(id, &done).await.unwrap();
    let TryGrant::Granted(new_writer) =
        wc.try_acquire(id, &w, Access::Write, inc(3)).await.unwrap()
    else {
        panic!("reader return did not unblock writer")
    };
    assert!(new_writer.serial > o.serial);
    // Same holder, different grant. An ACK for its old return must be evidence
    // about the old slot only, not a way to close this writer.
    assert_eq!(wc.finish_return(id, &permit).await.unwrap(), release_slot);
    wc.read_writer(id, &w, new_writer.serial, written.root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(&dst, data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_writer_after_takeover_needs_each_readers_polled_return() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    use tidefs_pool_log::write_rpc::{QueueResult as Q, RecallPoll as P};
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let (d, _) = canonical::seed(dir.path(), [42; 16]);
    let mut trio = Trio::start_fixture(dir.path(), 1, &ca, &c, false, Some(&d));
    let holder = |scope, i: usize| {
        Holder::start(
            dir.path(),
            scope,
            roots.clone(),
            vec![c[i].cert.clone()],
            c[i].key.clone_key(),
        )
        .unwrap()
    };
    let writer = scope_for(&d);
    let w = holder(writer, 6);
    let a = holder(
        Scope {
            holder: [44; 16],
            ..writer
        },
        7,
    );
    let b = holder(
        Scope {
            holder: [45; 16],
            ..writer
        },
        8,
    );
    let wc = trio.client(&roots, &c[6]);
    let ac = trio.client(&roots, &c[7]);
    let bc = trio.client(&roots, &c[8]);
    let (id, ga) = timeout(Duration::from_secs(15), async {
        loop {
            for id in 1..=3 {
                match ac.try_acquire(id, &a, Access::Read, Nz::MIN).await {
                    Ok(TryGrant::Granted(o)) => return (id, o),
                    Ok(d) => panic!("reader: {d:?}"),
                    Err(_) => (),
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let TryGrant::Granted(gb) = bc.try_acquire(id, &b, Access::Read, Nz::MIN).await.unwrap() else {
        panic!("second reader")
    };
    assert!(matches!(
        ac.poll_recall(id, &a, ga.serial).await.unwrap(),
        P::NoRecall
    ));
    assert!(matches!(
        bc.poll_recall(id, &b, gb.serial).await.unwrap(),
        P::NoRecall
    ));
    assert!(ac.queue_writer(id, &a, inc(2)).await.is_err());
    let cache = tidefs_delegation_rpc::VolumeCache::default();
    let block = holder_process::BLOCK;
    let at = block * 4096;
    let refs = ac.canonical_block_witness(id, &a, ga, block).await.unwrap();
    let staged = cache
        .prepare_witnessed_block::<tidefs_delegation_rpc::CacheReadError>(
            &a,
            ga,
            refs,
            |_, part| {
                part.fill(0);
                Ok(())
            },
        )
        .unwrap();
    let Q::Waiting(ticket) = wc.queue_writer(id, &w, Nz::MIN).await.unwrap() else {
        panic!("writer bypassed readers")
    };
    let blocker = |g: GrantOffer| tidefs_delegation_rpc::authority::BlockingGrant {
        holder: g.scope.holder,
        incarnation: g.scope.incarnation,
        serial: g.serial,
        mode: Access::Read,
        recall_requested: true,
    };
    let before = wc.writer_wait(id, &w, ticket).await.unwrap().unwrap();
    assert_eq!(before.blockers.len(), 2);
    assert!(before.blockers.contains(&blocker(ga)) && before.blockers.contains(&blocker(gb)));
    assert_eq!(
        wc.try_acquire(id, &w, Access::Write, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Stale
    );
    assert_eq!(wc.queue_writer(id, &w, inc(2)).await.unwrap(), Q::Stale);
    assert_eq!(bc.cancel_writer(id, &b, ticket).await.unwrap(), Q::Stale);
    assert!(matches!(
        ac.poll_recall(id, &a, ga.serial).await.unwrap(),
        P::Draining
    ));
    let P::Ready(pb) = bc.poll_recall(id, &b, gb.serial).await.unwrap() else {
        panic!("reader B not recalled")
    };
    assert_eq!(pb.binding().0.correlation, ticket);
    let index = bc.finish_return(id, &pb).await.unwrap();
    let after = wc.writer_wait(id, &w, ticket).await.unwrap().unwrap();
    assert!(after.applied_index >= index && after.applied_index > before.applied_index);
    assert_eq!(after.blockers, [blocker(ga)]);
    assert_eq!(
        bc.try_acquire(id, &b, Access::Read, inc(2)).await.unwrap(),
        TryGrant::Busy
    );
    assert_eq!(
        wc.queue_writer(id, &w, Nz::MIN).await.unwrap(),
        Q::Waiting(ticket)
    );
    // Cancellation abandons priority only: A's already-committed recall must
    // survive. Its staged read remains pinned while a new reader can now enter.
    assert_eq!(
        wc.cancel_writer(id, &w, ticket).await.unwrap(),
        Q::Cancelled
    );
    assert_eq!(
        wc.cancel_writer(id, &w, ticket).await.unwrap(),
        Q::Cancelled
    );
    assert_eq!(wc.queue_writer(id, &w, Nz::MIN).await.unwrap(), Q::Stale);
    let TryGrant::Granted(gb) = bc.try_acquire(id, &b, Access::Read, inc(3)).await.unwrap() else {
        panic!("cancel did not reopen admission")
    };
    assert!(matches!(
        ac.poll_recall(id, &a, ga.serial).await.unwrap(),
        P::Draining
    ));
    let Q::Waiting(next) = wc.queue_writer(id, &w, inc(2)).await.unwrap() else {
        panic!("writer bypassed outstanding returns")
    };
    assert_ne!(next, ticket);
    assert_eq!(wc.cancel_writer(id, &w, ticket).await.unwrap(), Q::Stale);
    let P::Ready(old) = bc.poll_recall(id, &b, gb.serial).await.unwrap() else {
        panic!("second B grant not recalled")
    };
    assert_eq!(old.binding().0.correlation, next);
    let mut dst = [0x55; 4096];
    assert!(staged.publish(&mut dst).is_err());
    assert_eq!(dst, [0x55; 4096]);
    let P::Ready(ra) = ac.poll_recall(id, &a, ga.serial).await.unwrap() else {
        panic!("A did not drain")
    };
    assert_eq!(ra.binding().0.correlation, ticket);
    ac.finish_return(id, &ra).await.unwrap();
    assert_eq!(
        wc.queue_writer(id, &w, inc(2)).await.unwrap(),
        Q::Waiting(next)
    );
    trio.workers[id as usize - 1].kill();
    async fn find_waiter(wc: &Client, w: &Holder, next: Nz) -> u64 {
        timeout(Duration::from_secs(15), async {
            loop {
                for id in 1..=3 {
                    match wc.queue_writer(id, w, inc(2)).await {
                        Ok(Q::Waiting(t)) if t == next => return id,
                        Ok(d) => panic!("lost pending writer: {d:?}"),
                        Err(_) => (),
                    }
                }
                sleep(Duration::from_millis(20)).await
            }
        })
        .await
        .unwrap()
    }
    let live = find_waiter(&wc, &w, next).await;
    assert_ne!(live, id);
    // Force a new applied entry through the surviving majority. A read barrier
    // is not itself a log entry, and process lifetime is not a consensus term.
    let ac = trio.client(&roots, &c[7]);
    assert_eq!(
        ac.try_acquire(live, &a, Access::Read, inc(2))
            .await
            .unwrap(),
        TryGrant::Busy
    );
    let P::Ready(renewed) = bc.poll_recall(live, &b, gb.serial).await.unwrap() else {
        panic!("new leader did not renew recall")
    };
    assert!(renewed.binding().0.term > old.binding().0.term);
    assert!(bc.finish_return(live, &old).await.is_err());
    // Cold reopen with B outstanding. No assumption that process death alone
    // invalidates a recall. Matching still requires the applied term/round.
    for worker in &mut trio.workers {
        if worker.0.is_some() {
            worker.kill()
        }
    }
    drop(trio);
    let cold = Trio::start_fixture(dir.path(), 2, &ca, &c, false, Some(&d));
    let wc = cold.client(&roots, &c[6]);
    let bc = cold.client(&roots, &c[8]);
    let id = find_waiter(&wc, &w, next).await;
    let P::Ready(fresh) = bc.poll_recall(id, &b, gb.serial).await.unwrap() else {
        panic!("cold recall missing")
    };
    assert!(fresh.binding().0.term > old.binding().0.term);
    assert!(bc.finish_return(id, &old).await.is_err());
    bc.finish_return(id, &fresh).await.unwrap();
    let Q::Granted(g) = wc.queue_writer(id, &w, inc(2)).await.unwrap() else {
        panic!("writer did not activate")
    };
    assert_eq!(
        wc.queue_writer(id, &w, inc(2)).await.unwrap(),
        Q::Granted(g)
    );
    assert_eq!(wc.cancel_writer(id, &w, next).await.unwrap(), Q::Stale);
    let expected = holder_process::expected_block();
    let mut write = d
        .prepare_write(&w, g.serial, Nz::MIN, g.view.root_digest, at, &expected)
        .unwrap();
    let ack = wc.write(id, write.request()).await.unwrap();
    let root = write.resolve(&ack).unwrap().root;
    wc.read_writer(id, &w, g.serial, root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, expected);
    // Queue against a writer as well as against readers. Its local gate has
    // not yet heard the recall, but fresh mutations must already fail at apply.
    let mut late = d
        .prepare_write(&w, g.serial, inc(2), root, at, &[0x33; 4096])
        .unwrap();
    let Q::Waiting(t) = bc.queue_writer(id, &b, inc(4)).await.unwrap() else {
        panic!("competing writer was admitted")
    };
    assert!(matches!(
        wc.poll_recall(id, &w, g.serial).await.unwrap(),
        P::Draining
    ));
    let refusal = wc.write(id, late.request()).await.unwrap();
    let refused = late.resolve(&refusal).unwrap();
    assert_eq!(
        (refused.status, refused.root, refused.count),
        (WriteStatus::Closed, root, 0)
    );
    assert_eq!(
        bc.queue_writer(id, &b, inc(4)).await.unwrap(),
        Q::Waiting(t)
    );
    let P::Ready(done) = wc.poll_recall(id, &w, g.serial).await.unwrap() else {
        panic!("previous writer did not drain")
    };
    wc.finish_return(id, &done).await.unwrap();
    let Q::Granted(last) = bc.queue_writer(id, &b, inc(4)).await.unwrap() else {
        panic!("last writer did not activate")
    };
    dst.fill(0x55);
    bc.read_writer(id, &b, last.serial, root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, expected);
}

#[path = "process_trio/recall_worker.rs"]
mod recall_worker;

#[path = "process_trio/split_ingress.rs"]
mod split_ingress;

#[path = "process_trio/aligned_block.rs"]
mod aligned_block;

#[path = "process_trio/block_queue.rs"]
mod block_queue;

#[path = "process_trio/pair.rs"]
mod pair;
#[path = "process_trio/reader_process.rs"]
mod reader_process;

#[cfg(all(target_os = "linux", feature = "native-peer-tests"))]
#[path = "process_trio/peer_cache.rs"]
mod peer_cache;

#[cfg(feature = "native-peer-tests")]
#[path = "process_trio/two_guest.rs"]
mod two_guest;

#[path = "process_trio/reader_queue.rs"]
mod reader_queue;

#[path = "process_trio/four_guest.rs"]
mod four_guest;

#[path = "process_trio/return_replay.rs"]
mod return_replay;

#[path = "process_trio/return_window.rs"]
mod return_window;

#[path = "process_trio/write_receipt.rs"]
mod write_receipt;

#[path = "process_trio/withdraw.rs"]
mod withdraw;

#[path = "process_trio/wait_status.rs"]
mod wait_status;
