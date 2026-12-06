// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest four owns the block device and two separately enrolled holder keys.
//! The private switch acknowledges only after reaping the selected voter VM.
use super::*;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use std::io::Write;
use tidefs_delegation_rpc::{Scope, VolumeCache};
use tidefs_pool_log::Domain;

fn holders(dir: &Path) -> [(Arc<Client>, Arc<Holder>); 2] {
    let mut f = fs::File::open(std::env::var_os("TIDEFS_TEST_GUEST_BUNDLE").unwrap()).unwrap();
    assert_eq!(get(&mut f), b"TideFS/test/three-voters/1");
    assert_eq!(get(&mut f), [4]);
    let (roots, peers) = guest_roster(&mut f);
    let clients = [43, 44].map(|id| {
        let chain = vec![get(&mut f).into()];
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(get(&mut f)));
        let scope = Scope {
            pool: [41; 16],
            dataset: [42; 16],
            holder: [id; 16],
            incarnation: Nz::MIN,
        };
        let c = Client::new(
            Domain::empty_volume(scope.pool, scope.dataset),
            peers.clone(),
            roots.clone(),
            chain.clone(),
            key.clone_key(),
        )
        .unwrap();
        (
            Arc::new(c),
            Arc::new(Holder::start(dir, scope, roots.clone(), chain, key).unwrap()),
        )
    });
    assert_eq!(Read::read(&mut f, &mut [0]).unwrap(), 0);
    clients
}
fn stop_voter(id: u64) {
    assert!((1..=3).contains(&id));
    println!("S9-STOP-VOTER {id}");
    io::stdout().flush().unwrap();
    let mut ack = String::new();
    io::stdin().read_line(&mut ack).unwrap();
    assert_eq!(ack.trim_end(), format!("STOPPED {id}"));
}
fn second() -> [u8; 4096] {
    pattern().map(|x| !x)
}
#[test]
#[ignore = "child of the isolated four-guest writer; one syscall per block"]
fn direct() {
    assert_eq!(
        std::env::var("TIDEFS_TEST_DIRECT_WRITER_CUT").as_deref(),
        Ok("1")
    );
    let (n, fd) = open_owned_direct(true);
    let sys = format!("/sys/class/block/ublkb{n}");
    for (offset, block) in [(4096, pattern()), (8192, second())] {
        assert_eq!(fd.write_at(&Aligned(block).0, offset).unwrap(), 4096);
        let before = flushes(Path::new(&sys));
        fd.sync_all().unwrap();
        assert!(flushes(Path::new(&sys)) > before);
        if offset == 4096 {
            fs::write("first", []).unwrap();
            let end = Instant::now() + WAIT;
            while !Path::new("continue").exists() {
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    let mut b = Aligned([0x55; 4096]);
    for (at, expected) in [(4096, pattern()), (8192, second()), (0, [0; 4096])] {
        assert_eq!(fd.read_at(&mut b.0, at).unwrap(), 4096);
        assert_eq!(b.0, expected);
    }
    println!("four guests: one O_DIRECT descriptor wrote and flushed adjacent blocks across a voter stop; both blocks and adjacent hole verified");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private four-guest switch, one writable Linux ublk attachment"]
async fn takeover() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let [(wc, w), (rc, r)] = holders(tmp.path());
    let (old, TryGrant::Granted(o)) =
        exact(async |id| wc.try_acquire(id, &w, Access::Write, Nz::MIN).await).await
    else {
        panic!("no writer")
    };
    let (deleted, teardown) = mpsc::channel();
    let (confirm, until) = mpsc::channel();
    let srv = attach(
        wc.clone(),
        w.clone(),
        o,
        old,
        Arc::new(AtomicBool::new(false)),
        move || {
            deleted.send(()).map_err(io::Error::other)?;
            until.recv_timeout(WAIT).map_err(io::Error::other)
        },
    );
    let mut child = Consumer(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "four_guest_writer::direct",
                "--nocapture",
            ])
            .env("TIDEFS_TEST_DIRECT_WRITER_CUT", "1")
            .current_dir(tmp.path())
            .spawn()
            .unwrap(),
    );
    timeout(WAIT, async {
        while !tmp.path().join("first").exists() {
            assert!(child.0.try_wait().unwrap().is_none());
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop_voter(old);
    fs::write(tmp.path().join("continue"), []).unwrap();
    let status = timeout(Duration::from_secs(40), async {
        loop {
            if let Some(s) = child.0.try_wait().unwrap() {
                break s;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(status.success());
    let (new, permit) = exact(async |id| wc.prepare_return(id, &w, o.serial).await).await;
    assert_ne!(old, new);
    assert!(permit.is_none());
    teardown.recv_timeout(WAIT).unwrap();
    assert!(possible().is_empty());
    assert!(matches!(
        rc.try_acquire(new, &r, Access::Read, Nz::MIN)
            .await
            .unwrap(),
        TryGrant::Busy
    ));
    confirm.send(()).unwrap();
    srv.join().unwrap().unwrap();
    let p = wc.prepare_return(new, &w, o.serial).await.unwrap().unwrap();
    let released = wc.finish_return(new, &p).await.unwrap();
    let TryGrant::Granted(grant) = rc
        .try_acquire(new, &r, Access::Read, Nz::new(2).unwrap())
        .await
        .unwrap()
    else {
        panic!("reader refused after committed return")
    };
    assert!(released < grant.view.applied_index);
    assert_ne!(grant.view.root_digest, o.view.root_digest);
    let cache = VolumeCache::default();
    for (at, expected) in [(4096, pattern()), (8192, second()), (0, [0; 4096])] {
        let mut b = [0x55; 4096];
        rc.prepare_read(new, &cache, &r, grant.serial, at, 4096)
            .await
            .unwrap()
            .publish(&mut b)
            .unwrap();
        assert_eq!(b, expected);
    }
    let other = (1..=3).find(|i| *i != old && *i != new).unwrap();
    stop_voter(other);
    let cold = VolumeCache::default();
    assert!(rc
        .prepare_read(new, &cold, &r, grant.serial, 4096, 4096)
        .await
        .is_err());
    let mut b = [0x55; 4096];
    rc.prepare_read(new, &cache, &r, grant.serial, 8192, 4096)
        .await
        .unwrap()
        .publish(&mut b)
        .unwrap();
    assert_eq!(b, second());
    println!("four guests: voter {new} committed return {released}; distinct reader verified both blocks. Sole voter could not serve a cold read; verified cache hit remained usable under the open grant.");
}
