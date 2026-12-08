// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest 4 retains the writer and expected serials; guest 5 loses all RAM.
//! The schedule socket carries only fixture milestones and expected numbers.
use super::{client::{live, stage_block}, *};
use tidefs_delegation_rpc::{CacheReadError, ReturnPermit, VolumeCache};
use tidefs_pool_log::write_rpc::{QueueResult, RecallPoll};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
const ALL: [u64; 3] = [1, 2, 3];
const CTRL: u16 = 19308;
#[test]
#[ignore = "offline split five-guest holder-restart credentials"]
fn provision() {
    let path = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_PROVISION_DIR").unwrap());
    let (d, c, ca) = provision_voters(&path);
    for (slot, owner) in [(4, 6), (5, 7)] {
        let mut f = output(&path, slot);
        put_domain(&mut f, &d);
        put(&mut f, &ca);
        for srv in &c[3..6] {
            put(&mut f, &srv.cert)
        }
        put(&mut f, &c[owner].cert);
        put(&mut f, c[owner].key.secret_der());
    }
}
struct Party {
    d: Domain,
    roots: RootCertStore,
    me: Cred,
    c: Client,
}
impl Party {
    fn open(slot: usize) -> Self {
        let (id, mut f) = bundle();
        assert_eq!(id, slot);
        let d = read_domain(&mut f);
        let mut roots = RootCertStore::empty();
        roots.add(get(&mut f).into()).unwrap();
        let peers = std::array::from_fn(|i| peer(addr(i + 1, SERVICE), 1, get(&mut f).into()));
        let me = Cred {
            cert: get(&mut f).into(),
            key: PrivatePkcs8KeyDer::from(get(&mut f)).into(),
        };
        assert_eq!(Read::read(&mut f, &mut [0]).unwrap(), 0);
        let c = Client::new(
            d.clone(),
            peers,
            roots.clone(),
            vec![me.cert.clone()],
            me.key.clone_key(),
        )
        .unwrap();
        Self { d, roots, me, c }
    }
    fn start(&self, s: Scope) -> std::io::Result<Holder> {
        Holder::start(
            Path::new("."),
            s,
            self.roots.clone(),
            vec![self.me.cert.clone()],
            self.me.key.clone_key(),
        )
    }
    fn checkpoint(&self) -> std::io::Result<ReturnPermit> {
        ReturnPermit::recover_checkpoint(
            Path::new("."),
            reader_scope_for(&self.d),
            self.roots.clone(),
            vec![self.me.cert.clone()],
            self.me.key.clone_key(),
        )
    }
}
fn console() -> String {
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).unwrap();
    s.trim_end().into()
}
fn mark(s: &str) {
    println!("\n{s}");
    std::io::stdout().flush().unwrap()
}
async fn connect() -> TcpStream {
    timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(s) = TcpStream::connect(addr(4, CTRL)).await {
                break s;
            }
            sleep(Duration::from_millis(40)).await
        }
    })
    .await
    .unwrap()
}
async fn accept(l: &TcpListener) -> TcpStream {
    let (s, a) = timeout(Duration::from_secs(30), l.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.ip(), addr(5, 0).ip());
    s
}
async fn take(s: &mut TcpStream) -> Nz {
    inc(timeout(Duration::from_secs(30), s.read_u64())
        .await
        .unwrap()
        .unwrap())
}
async fn acquire(n: &Party, h: &Holder, seq: Nz) -> GrantOffer {
    let (_, TryGrant::Granted(o)) = live(&ALL, async |i| {
        n.c.try_acquire(i, h, Access::Read, seq).await
    })
    .await
    else {
        panic!("missing reader")
    };
    o
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "initial reader on a new private virtio disk"]
async fn reader() {
    let n = Party::open(5);
    let h = n.start(reader_scope_for(&n.d)).unwrap();
    let mut ctl = connect().await;
    let old = acquire(&n, &h, Nz::MIN).await;
    let (_, Some(p)) = live(&ALL, async |i| n.c.prepare_return(i, &h, old.serial).await).await
    else {
        panic!("first reader not idle")
    };
    p.checkpoint().unwrap();
    let (_, idx) = live(&ALL, async |i| n.c.finish_return(i, &p).await).await;
    let o = acquire(&n, &h, inc(2)).await;
    assert!(o.serial > old.serial);
    let cache = VolumeCache::default();
    let staged = stage_block(&ALL, &n.c, &cache, &h, o, 0, &[0; 4096]).await;
    for num in [old.serial, idx, o.serial] {
        ctl.write_u64(num.get()).await.unwrap()
    }
    let mode = ctl.read_u8().await.unwrap();
    assert!(matches!(
        live(&ALL, async |i| n.c.poll_recall(i, &h, o.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    if mode == b'P' {
        mark("S9-READER-CUT PINNED");
        std::future::pending::<()>().await;
    }
    let mut dst = [0x55; 4096];
    assert!(matches!(
        staged.publish(&mut dst),
        Err(CacheReadError::Gate(_))
    ));
    assert_eq!(dst, [0x55; 4096]);
    let (_, RecallPoll::Ready(p)) =
        live(&ALL, async |i| n.c.poll_recall(i, &h, o.serial).await).await
    else {
        panic!("reader did not drain")
    };
    assert_eq!(p.binding().0.grant, o.serial);
    match mode {
        b'D' => mark("S9-READER-CUT DRAINED"),
        b'S' => {
            p.checkpoint().unwrap();
            mark("S9-READER-CUT SAVED");
        }
        _ => panic!("unknown cut"),
    }
    // Keep the exact permit in RAM until the host reaps this VM. Neither
    // branch sends it; only SAVED has replaced the older checkpoint.
    std::future::pending::<()>().await;
    drop(p);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "delivery-only boot on the original reader disk"]
async fn reopened() {
    let n = Party::open(5);
    assert!(
        matches!(n.start(reader_scope_for(&n.d)),Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists)
    );
    // No serial, saved receipt, mode or pre-crash RAM is supplied to recovery.
    let p = n.checkpoint().unwrap();
    let chosen = p.binding().0.grant;
    let mut ctl = connect().await;
    ctl.write_u64(chosen.get()).await.unwrap();
    assert_eq!(ctl.read_u8().await.unwrap(), b'R');
    let (_, idx) = live(&ALL, async |i| n.c.finish_return(i, &p).await).await;
    let (_, again) = live(&ALL, async |i| n.c.finish_return(i, &p).await).await;
    assert_eq!(idx, again);
    ctl.write_u64(idx.get()).await.unwrap();
    assert_eq!(ctl.read_u8().await.unwrap(), b'Z');
    println!(
        "five guests: fresh reader kernel could only return serial {chosen}, exact receipt {idx}"
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "independent writer stays live across reader VM death"]
async fn writer() {
    let n = Party::open(4);
    let h = n.start(scope_for(&n.d)).unwrap();
    let listener = TcpListener::bind(addr(4, CTRL)).await.unwrap();
    mark("S9-ASK-CUT");
    let mode = match console().as_str() {
        "SAVED" => b'S',
        "DRAINED" => b'D',
        "PINNED" => b'P',
        _ => panic!("unknown cut"),
    };
    let mut ctl = accept(&listener).await;
    let old = take(&mut ctl).await;
    let old_idx = take(&mut ctl).await;
    let current = take(&mut ctl).await;
    assert!(current > old);
    let (_, QueueResult::Waiting(t)) =
        live(&ALL, async |i| n.c.queue_writer(i, &h, Nz::MIN).await).await
    else {
        panic!("writer bypassed current reader")
    };
    ctl.write_u8(mode).await.unwrap();
    assert_eq!(console(), "READER-OFF");
    assert_eq!(
        live(&ALL, async |i| n.c.queue_writer(i, &h, Nz::MIN).await)
            .await
            .1,
        QueueResult::Waiting(t)
    );
    mark("S9-REOPEN-READER");
    let mut reopened = accept(&listener).await;
    assert_eq!(
        live(&ALL, async |i| n.c.queue_writer(i, &h, Nz::MIN).await)
            .await
            .1,
        QueueResult::Waiting(t)
    );
    assert_eq!(
        take(&mut reopened).await,
        if mode == b'S' { current } else { old },
        "reboot must recover the last saved grant"
    );
    reopened.write_u8(b'R').await.unwrap();
    let idx = take(&mut reopened).await;
    let (_, decision) = live(&ALL, async |i| n.c.queue_writer(i, &h, Nz::MIN).await).await;
    if mode != b'S' {
        assert_eq!(idx, old_idx);
        assert_eq!(decision, QueueResult::Waiting(t));
        println!("five guests: older return at {idx} replayed, current reader {current} still holds writer ticket {t}");
    } else {
        let QueueResult::Granted(g) = decision else {
            panic!("writer still blocked after exact return")
        };
        assert!(idx > t && g.view.applied_index > idx);
        let mut bytes = [0; 4096];
        fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut bytes)
            .unwrap();
        let mut op = n.d
            .prepare_write(&h, g.serial, Nz::MIN, g.view.root_digest, 0, &bytes)
            .unwrap();
        let (_, ack) = live(&ALL, async |i| n.c.write(i, op.request()).await).await;
        let w = op.resolve(&ack).unwrap();
        assert_eq!(w.status, WriteStatus::Written);
        let mut dst = [0; 4096];
        live(&ALL, async |i| {
            n.c.read_writer(i, &h, g.serial, w.root, 0, &mut dst).await
        })
        .await;
        assert_eq!(bytes, dst);
        println!("five guests: current return {idx}, writer ticket {t} activated then committed and verified write at {}",w.index);
    }
    reopened.write_u8(b'Z').await.unwrap();
}
