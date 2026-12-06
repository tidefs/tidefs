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
fn domain() -> Domain {
    Domain::empty_volume([41; 16], [42; 16])
}
fn scope() -> Scope {
    let d = domain();
    Scope {
        pool: d.pool,
        dataset: d.dataset,
        holder: [43; 16],
        incarnation: Nz::MIN,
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
}
impl Trio {
    fn start(dir: &Path, epoch: u64, ca: &CertificateDer<'static>, creds: &[Cred; 11]) -> Self {
        let mut workers: [Worker; 3] = std::array::from_fn(|i| {
            let path = dir.join(format!("slot-{}", i + 1));
            if epoch == 1 {
                fs::create_dir(&path).unwrap()
            }
            Worker(Some(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--ignored", "--exact", "process_trio::voter_process"])
                    .env(ID, (i + 1).to_string())
                    .env(EPOCH, epoch.to_string())
                    .current_dir(path)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            ))
        });
        let bound: [(SocketAddr, SocketAddr); 3] = std::array::from_fn(|i| {
            let p = dir.join(format!("slot-{}/ports-{epoch}", i + 1));
            let until = Instant::now() + Duration::from_secs(8);
            loop {
                match fs::read_to_string(&p) {
                    Ok(s) => {
                        let (a, b) = s.split_once(' ').unwrap();
                        break (a.parse().unwrap(), b.parse().unwrap());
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
        for (i, w) in workers.iter_mut().enumerate() {
            let stdin = w.0.as_mut().unwrap().stdin.as_mut().unwrap();
            put(stdin, ca);
            for (j, (addr, _)) in bound.iter().enumerate() {
                put(stdin, addr.to_string().as_bytes());
                put(stdin, &creds[j].cert)
            }
            put(stdin, creds[i].key.secret_der());
            put(stdin, &creds[3 + i].cert);
            put(stdin, creds[3 + i].key.secret_der());
            put(stdin, &creds[6].cert);
            stdin.flush().unwrap()
        }
        Self { workers, service }
    }
    fn client(&self, roots: &RootCertStore, me: &Cred) -> Client {
        Client::new(
            domain(),
            self.service.clone(),
            roots.clone(),
            vec![me.cert.clone()],
            me.key.clone_key(),
        )
        .unwrap()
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
    let data_sock = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = format!(
        "{} {}",
        net_sock.local_addr().unwrap(),
        data_sock.local_addr().unwrap()
    );
    fs::write("ports.tmp", ports).unwrap();
    fs::rename("ports.tmp", format!("ports-{epoch}")).unwrap();
    let mut input = std::io::stdin().lock();
    let mut roots = RootCertStore::empty();
    roots.add(get(&mut input).into()).unwrap();
    let roster: [Peer; 3] = std::array::from_fn(|_| {
        peer(
            String::from_utf8(get(&mut input)).unwrap().parse().unwrap(),
            epoch,
            get(&mut input).into(),
        )
    });
    assert_eq!(roster[id - 1].addr, net_sock.local_addr().unwrap());
    let local = roster[id - 1].leaf.clone();
    let key = PrivatePkcs8KeyDer::from(get(&mut input)).into();
    let svc = Server::new(
        domain(),
        id as u64,
        inc(epoch),
        roots.clone(),
        vec![get(&mut input).into()],
        PrivatePkcs8KeyDer::from(get(&mut input)).into(),
    )
    .unwrap()
    .with_enrollment(vec![Enrollment {
        holder: EnrolledHolder {
            scope: scope(),
            leaf: get(&mut input).into(),
        },
        maximum: Access::Write,
    }])
    .unwrap();
    drop(input);
    // Parent holds the pipe until death. No test RPC to inspect/manipulate Raft.
    std::thread::spawn(|| {
        let _ = std::io::stdin().read(&mut [0]);
        std::process::exit(81)
    });
    let net = VoterNet::new(domain(), id as u64, roster, roots, vec![local], key).unwrap();
    let path = Path::new("./store");
    let v = if epoch == 1 {
        Voter::create(path, domain(), id as u64, net.clone()).await
    } else {
        Voter::reopen(path, domain(), id as u64, net.clone()).await
    }
    .unwrap();
    let a = v.clone();
    let n = tokio::spawn(async move { net.serve(net_sock, a).await });
    let d = tokio::spawn(svc.serve(data_sock, v.clone()));
    if id == 1 && epoch == 1 {
        v.bootstrap().await.unwrap()
    }
    tokio::select! {r=n=>panic!("voter transport ended: {r:?}"),r=d=>panic!("holder service ended: {r:?}")}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acknowledged_bytes_survive_leader_kill_and_minority_cannot_ack_new_write() {
    let temp = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let mut trio = Trio::start(temp.path(), 1, &ca, &c);
    let client = trio.client(&roots, &c[6]);
    let d = domain();
    let h = Holder::start(
        temp.path(),
        scope(),
        roots.clone(),
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let (old, offer) = trio.writer(&client, &h).await;
    let data = b"span both chunks";
    let at = tidefs_canonical_frame::MAX_PAYLOAD as u64 - 3;
    let mut w = d
        .prepare_write(&h, offer.serial, Nz::MIN, offer.view.root_digest, at, data)
        .unwrap();
    let ack = client.write(old as u64 + 1, w.request()).await.unwrap();
    let first = w.resolve(&ack).unwrap();
    assert_eq!(
        (first.status, first.count),
        (WriteStatus::Written, data.len() as u32)
    );
    assert_ne!(first.root, d.root);
    trio.workers[old].kill();
    let (new, again) = trio.writer(&client, &h).await;
    assert_ne!(old, new);
    assert_eq!(again, offer);
    let id = new as u64 + 1;
    assert_eq!(
        client.write(id, w.request()).await.unwrap().outcome(),
        first
    );
    let mut dst = [0x55; 16];
    assert!(client
        .read_writer(id, &h, offer.serial, d.root, at, &mut dst)
        .await
        .is_err());
    assert_eq!(dst, [0x55; 16]);
    client
        .read_writer(id, &h, offer.serial, first.root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(&dst, data);
    // Leave the current leader as the sole process. It may still know its term,
    // store an uncommitted suffix, and report a *historical* receipt.
    let third = 3 - old - new;
    trio.workers[third].kill();
    let mut next = d
        .prepare_write(&h, offer.serial, inc(2), first.root, at + 3, b"XYZ")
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
    assert_eq!(dst, [0x55; 16]);
    trio.workers[new].kill();
    drop(trio);
    // New listeners and service incarnations, same locked stores and credentials.
    let cold = Trio::start(temp.path(), 2, &ca, &c);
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
    assert_eq!((second.status, second.count), (WriteStatus::Written, 3));
    assert!(second.index > first.index);
    assert_eq!(
        client.write(id, next.request()).await.unwrap().outcome(),
        second
    );
    let mut expected = *data;
    expected[3..6].copy_from_slice(b"XYZ");
    client
        .read_writer(id, &h, offer.serial, second.root, at, &mut dst)
        .await
        .unwrap();
    assert_eq!(dst, expected);
}
