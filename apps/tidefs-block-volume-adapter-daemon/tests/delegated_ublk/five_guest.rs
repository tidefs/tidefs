// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Guest five. Same sink-only bundle as the five-guest queue fixture; no
//! source, writer or voter keys. Control messages only order observations.
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
const BUDGET: Duration = Duration::from_secs(40);
fn await_file(path: &Path) {
    let end = Instant::now() + BUDGET;
    while !path.exists() {
        assert!(Instant::now() < end, "missing {}", path.display());
        thread::sleep(Duration::from_millis(10));
    }
}
#[test]
#[ignore = "private O_DIRECT consumer in an isolated five-guest fixture"]
fn direct() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert_eq!(
        std::env::var("TIDEFS_TEST_CUT_CONSUMER").as_deref(),
        Ok("1")
    );
    let (n, dev) = open_owned_direct(false);
    let expected = fs::read("expected").unwrap();
    fs::write("opened", []).unwrap();
    await_file(Path::new("read"));
    let mut saved = Aligned([0x55; 4096]);
    assert_eq!(dev.read_at(&mut saved.0, 5 * 4096).unwrap(), 4096);
    assert_eq!(blake3::hash(&saved.0).as_bytes(), expected.as_slice());
    let mut again = Aligned([0x55; 4096]);
    assert_eq!(dev.read_at(&mut again.0, 5 * 4096).unwrap(), 4096);
    assert_eq!(again.0, saved.0);
    assert_eq!(dev.read_at(&mut again.0, 7 * 4096).unwrap(), 4096);
    assert_eq!(again.0, [0; 4096]);
    drop(dev);
    fs::write("verified", []).unwrap();
    await_file(Path::new("deleted"));
    assert!(possible().is_empty());
    fs::write("retained.tmp", blake3::hash(&saved.0).as_bytes()).unwrap();
    fs::rename("retained.tmp", "retained").unwrap();
    await_file(Path::new("exit"));
    println!(
        "five guests: owned read-only ublkb{n}, verified 4096 bytes, repeat and hole in voter-stop test; consumer retained the block after deletion"
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "five isolated guests: real ublk reader with separate Raft voters"]
async fn sink() {
    run(false).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "five isolated guests: granting voter stopped before the first map request"]
async fn attach_after_stop() {
    run(true).await
}
async fn run(early: bool) {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let mut f = fs::File::open(std::env::var_os("TIDEFS_TEST_GUEST_BUNDLE").unwrap()).unwrap();
    assert_eq!(get(&mut f), b"TideFS/test/three-voters/1");
    assert_eq!(get(&mut f), [5]);
    assert_eq!(get(&mut f), b"TideFS/test/peer-failover/1");
    let roster = guest_roster(&mut f);
    let owner = GuestHolder::read(&mut f, tmp.path(), 44, &roster);
    let expected: [u8; 32] = get(&mut f).try_into().unwrap();
    assert_eq!(Read::read(&mut f, &mut [0]).unwrap(), 0);
    fs::write(tmp.path().join("expected"), expected).unwrap();
    let (c, h) = (&owner.c, &owner.h);
    let mut ctl = source_control().await;
    expect(&mut ctl, b'I').await;
    let (id, TryGrant::Granted(o)) =
        exact(async |i| c.try_acquire(i, h, Access::Read, Nz::MIN).await).await
    else {
        panic!("no read grant")
    };
    if early {
        ctl.write_u8(b'B').await.unwrap();
        ctl.write_u8(id as u8).await.unwrap();
        expect(&mut ctl, b'S').await;
        assert!(possible().is_empty());
    } else {
        ctl.write_u8(b'M').await.unwrap();
    }
    let cache = Arc::new(VolumeCache::default());
    cache.set_frame_limit(2).unwrap();
    let (deleted, teardown) = mpsc::channel();
    let (confirm, wait) = mpsc::channel();
    let srv = owner.device(id, o, cache, move || {
        deleted.send(()).unwrap();
        wait.recv_timeout(BUDGET).map_err(io::Error::other)
    });
    let mut child = Consumer(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "remote_reader::five_guest::direct",
                "--nocapture",
            ])
            .current_dir(tmp.path())
            .env("TIDEFS_TEST_CUT_CONSUMER", "1")
            .spawn()
            .unwrap(),
    );
    let path = |n: &str| tmp.path().join(n);
    let end = Instant::now() + BUDGET;
    while !path("opened").exists() {
        if srv.is_finished() {
            panic!(
                "reader attachment ended before device open: {:?}",
                srv.join().unwrap()
            );
        }
        assert!(Instant::now() < end, "consumer did not open the device");
        sleep(Duration::from_millis(10)).await;
    }
    ctl.write_u8(b'A').await.unwrap();
    expect(&mut ctl, b'G').await;
    fs::write(path("read"), []).unwrap();
    await_file(&path("verified"));
    ctl.write_u8(b'V').await.unwrap();
    expect(&mut ctl, b'R').await;
    teardown.recv_timeout(BUDGET).unwrap();
    assert!(possible().is_empty());
    fs::write(path("deleted"), []).unwrap();
    await_file(&path("retained"));
    assert_eq!(fs::read(path("retained")).unwrap(), expected);
    assert!(child.0.try_wait().unwrap().is_none());
    let (successor, recall) = exact(async |i| c.poll_recall(i, h, o.serial).await).await;
    assert_ne!(id, successor);
    assert!(matches!(recall, RecallPoll::Draining));
    ctl.write_u8(b'D').await.unwrap();
    expect(&mut ctl, b'C').await;
    fs::write(path("exit"), []).unwrap();
    assert!(child.0.wait().unwrap().success());
    confirm.send(()).unwrap();
    srv.join().unwrap().unwrap();
    let RecallPoll::Ready(p) = c.poll_recall(successor, h, o.serial).await.unwrap() else {
        panic!("sink did not drain")
    };
    let idx = c.finish_return(successor, &p).await.unwrap();
    println!("S9-SINK-RETURNED");
    std::io::stdout().flush().unwrap();
    println!(
        "five guests: survivor {successor} committed reader return at {idx} after device deletion and consumer exit"
    );
}

#[path = "guest_holder.rs"]
mod guest_holder;
use guest_holder::GuestHolder;
#[path = "block_source_loss.rs"]
mod source_loss;
async fn source_control() -> tokio::net::TcpStream {
    timeout(BUDGET, async {
        loop {
            if let Ok(s) = tokio::net::TcpStream::connect("192.0.2.4:19301").await {
                break s;
            }
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap()
}
async fn expect(s: &mut tokio::net::TcpStream, w: u8) {
    assert_eq!(timeout(BUDGET, s.read_u8()).await.unwrap().unwrap(), w);
}
