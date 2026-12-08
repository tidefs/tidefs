// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "delegated-volume"))]
//! Destructive only to the fixture's own fresh block device. Never discover an arbitrary
//! disk by name: require an isolated guest, no initial ublk exports, and the
//! expected service PID both before and after opening the block device.
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    num::NonZeroU64 as Nz,
    os::{
        fd::AsFd,
        unix::fs::{FileExt, FileTypeExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{atomic::AtomicBool, mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use tidefs_block_volume_adapter_daemon::delegated_device::run_delegated_device;
use tidefs_block_volume_adapter_ublk_control_runtime::{
    issue_get_dev_info2, TIDEFS_UBLK_FIXED_FEATURES,
};
use tidefs_delegation_rpc::{Access, GrantOffer, Holder};
use tidefs_pool_log::write_rpc::{Client, QueueResult, RecallPoll, TryGrant};
use tokio::time::{sleep, timeout};
#[path = "delegated_ublk/cluster.rs"]
mod cluster;
#[path = "delegated_ublk/managed.rs"]
mod managed;
const CONTROL: &str = "/dev/ublk-control";
const ISOLATED: &str = "TIDEFS_TEST_ISOLATED_UBLK";
const CANONICAL_BYTES: u64 = 64 << 20;
const LAST_BLOCK: u64 = CANONICAL_BYTES - 4096;
const WAIT: Duration = Duration::from_secs(15);
fn possible() -> Vec<(u32, PathBuf)> {
    fs::read_dir("/sys/class/block")
        .unwrap()
        .filter_map(|e| {
            let e = e.unwrap();
            let n = e
                .file_name()
                .to_str()?
                .strip_prefix("ublkb")?
                .parse()
                .ok()?;
            Some((n, e.path()))
        })
        .collect()
}
fn owns(n: u32, pid: u32) -> bool {
    let ctl = OpenOptions::new()
        .read(true)
        .write(true)
        .open(CONTROL)
        .unwrap();
    issue_get_dev_info2(ctl.as_fd(), n).is_ok_and(|i| {
        i.dev_id == n
            && i.ublksrv_pid == pid as i32
            && i.nr_hw_queues == 1
            && i.queue_depth == 1
            && i.max_io_buf_bytes == 4096
            && i.flags & TIDEFS_UBLK_FIXED_FEATURES.bits() == TIDEFS_UBLK_FIXED_FEATURES.bits()
    })
}
#[cfg(feature = "native-reader-tests")]
fn get(f: &mut fs::File) -> Vec<u8> {
    let mut n = [0; 4];
    f.read_exact(&mut n).unwrap();
    let n = u32::from_le_bytes(n) as usize;
    assert!(n <= 16384);
    let mut b = vec![0; n];
    f.read_exact(&mut b).unwrap();
    b
}
// Public service roster shared by the four- and five-guest bundle formats.
#[cfg(feature = "native-reader-tests")]
fn guest_roster(
    f: &mut fs::File,
) -> (rustls::RootCertStore, [tidefs_pool_log::transport::Peer; 3]) {
    use rustls::RootCertStore;
    use tidefs_pool_log::transport::Peer;
    let mut roots = RootCertStore::empty();
    roots.add(get(f).into()).unwrap();
    let peers = std::array::from_fn(|i| Peer {
        addr: ([192, 0, 2, i as u8 + 1], 19202).into(),
        incarnation: Nz::MIN,
        leaf: get(f).into(),
        name: "localhost".try_into().unwrap(),
    });
    (roots, peers)
}
#[repr(align(4096))]
struct Aligned([u8; 4096]);
fn open_owned_direct(write: bool, bytes: u64) -> (u32, fs::File) {
    open_owned_direct_except(parent_pid(), write, None, bytes)
}
fn open_owned_direct_except(pid: u32, write: bool, exclude: Option<u32>, bytes: u64) -> (u32, fs::File) {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    let end = Instant::now() + WAIT;
    let (n, sys, dev) = loop {
        assert!(Instant::now() < end);
        if let Some(r) = possible().into_iter().find_map(|(n, sys)| {
            if Some(n) == exclude || !owns(n, pid) {
                return None;
            }
            let d = OpenOptions::new()
                .read(true)
                .write(write)
                .custom_flags(libc::O_DIRECT)
                .open(format!("/dev/ublkb{n}"))
                .ok()?;
            assert!(d.metadata().unwrap().file_type().is_block_device() && owns(n, pid));
            Some((n, sys, d))
        }) {
            break r;
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(attr(&sys, "ro"), u64::from(!write));
    assert_eq!(attr(&sys, "size"), bytes / 512);
    if !write {
        assert_eq!(
            attr(&sys, "queue/write_zeroes_max_bytes"),
            0,
            "read-only device advertises write zeroes"
        );
    }
    assert_eq!(attr(&sys, "queue/logical_block_size"), 4096);
    (n, dev)
}
fn attr(sys: &Path, key: &str) -> u64 {
    fs::read_to_string(sys.join(key))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}
fn flushes(sys: &Path) -> u64 {
    fs::read_to_string(sys.join("stat"))
        .unwrap()
        .split_whitespace()
        .nth(15)
        .unwrap()
        .parse()
        .unwrap()
}
fn pattern() -> [u8; 4096] {
    std::array::from_fn(|i| ((i * 19 + i / 127 + 3) % 251) as u8)
}
fn parent_pid() -> u32 {
    let proc_status = fs::read_to_string("/proc/self/status").unwrap();
    proc_status
        .lines()
        .find_map(|s| s.strip_prefix("PPid:"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}
#[test]
#[ignore = "private consumer process: requires explicit disposable Linux guest"]
fn raw_consumer() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    let pid = parent_pid();
    let write = match std::env::var("CONSUMER_MODE").unwrap().as_str() {
        "write" => true,
        "retain" => false,
        _ => panic!("invalid consumer mode"),
    };
    let deadline = Instant::now() + WAIT;
    let (n, sys, dev) = loop {
        assert!(
            Instant::now() < deadline,
            "owned ublk device never appeared"
        );
        let found = possible().into_iter().find_map(|(n, sys)| {
            if !owns(n, pid) {
                return None;
            }
            let dev = OpenOptions::new()
                .read(true)
                .write(write)
                .open(format!("/dev/ublkb{n}"))
                .ok()?;
            assert!(dev.metadata().unwrap().file_type().is_block_device() && owns(n, pid));
            Some((n, sys, dev))
        });
        if let Some(v) = found {
            break v;
        }
        thread::sleep(Duration::from_millis(15))
    };
    assert_eq!(attr(&sys, "size"), CANONICAL_BYTES / 512);
    assert_eq!(attr(&sys, "queue/logical_block_size"), 4096);
    assert_eq!(attr(&sys, "queue/max_hw_sectors_kb"), 4);
    let off = LAST_BLOCK;
    let mut dst = [0x55; 4096];
    let bytes = pattern();
    if write {
        assert_eq!(
            fs::read_to_string(sys.join("queue/write_cache"))
                .unwrap()
                .trim(),
            "write through"
        );
        assert_eq!(attr(&sys, "queue/fua"), 0, "native FUA advertised");
        let before = flushes(&sys);
        dev.write_all_at(&bytes, off).unwrap();
        dev.sync_all().unwrap();
        let after = flushes(&sys);
        assert_eq!(after, before, "write-through device issued a cache flush");
        // Buffered writes may be split or coalesced by the kernel. Use direct
        // I/O to check the advertised block size, with aligned buffer memory
        // and both test ranges entirely within the last two blocks.
        let (minor, direct) = open_owned_direct(true, CANONICAL_BYTES);
        assert_eq!(minor, n);
        let poison = Aligned([0xa5; 4096]);
        let mut read = Aligned([0x55; 4096]);
        for (start, len) in [(off - 4096 + 512, 4096), (off, 3584)] {
            assert_eq!(
                direct
                    .write_at(&poison.0[..len], start)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EINVAL)
            );
            assert_eq!(
                direct
                    .read_at(&mut read.0[..len], start)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EINVAL)
            );
            assert_eq!(read.0, [0x55; 4096]);
        }
        for (start, expected) in [(off - 4096, [0; 4096]), (off, bytes)] {
            assert_eq!(direct.read_at(&mut read.0, start).unwrap(), 4096);
            assert_eq!(read.0, expected);
        }
        println!("owned ublkb{n}: 4096-byte write at {off}, kernel flushes {before}->{after}; write through, no native FUA, misaligned direct I/O refused; block and hole unchanged");
        // Make zeroing observable: the target must not still be a hole. The
        // adjacent previously written block must survive.
        let target = off - 4096;
        let seed = Aligned([0x69; 4096]);
        assert_eq!(direct.write_at(&seed.0, target).unwrap(), 4096);
        assert_eq!(direct.read_at(&mut read.0, target).unwrap(), 4096);
        assert_eq!(read.0, seed.0);
        assert_eq!(attr(&sys, "queue/write_zeroes_max_bytes"), 4096);
        assert_eq!(attr(&sys, "queue/discard_max_bytes"), 0);
        rustix::fs::fallocate(
            &direct,
            rustix::fs::FallocateFlags::ZERO_RANGE | rustix::fs::FallocateFlags::KEEP_SIZE,
            target,
            4096,
        )
        .unwrap();
        direct.sync_all().unwrap();
        for (start, expected) in [(target, [0; 4096]), (off, bytes)] {
            assert_eq!(direct.read_at(&mut read.0, start).unwrap(), 4096);
            assert_eq!(
                read.0, expected,
                "zero range damaged or missed the block at {start}"
            );
        }
        println!("owned ublkb{n}: zeroed the previously nonzero block at {target}; neighbour at {off} intact");
    }
    dev.read_exact_at(&mut dst, off).unwrap();
    assert_eq!(dst, bytes);
    let cached = dst;
    dev.read_exact_at(&mut dst, off - 4096).unwrap();
    assert_eq!(dst, [0; 4096]);
    if !write {
        drop(dev)
    }
    fs::write("observed.tmp", n.to_string()).unwrap();
    fs::rename("observed.tmp", "observed").unwrap();
    let wait = |name| {
        while !Path::new(name).exists() {
            assert!(
                Instant::now() < deadline,
                "consumer timed out waiting for {name}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    if !write {
        // Sample only after DEL, without reopening the old device. This is a
        // retained application copy, not a Linux page-cache coherency claim.
        wait("sample");
        fs::write("cached.tmp", cached).unwrap();
        fs::rename("cached.tmp", "cached").unwrap();
    }
    wait("exit");
}
struct Consumer(Child);
impl Consumer {
    fn start(dir: &Path, mode: &str) -> Self {
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "raw_consumer", "--nocapture"])
                .current_dir(dir)
                .env("CONSUMER_MODE", mode)
                .spawn()
                .unwrap(),
        )
    }
    async fn observed(&mut self, dir: &Path) -> u32 {
        timeout(WAIT, async {
            loop {
                if let Ok(s) = fs::read_to_string(dir.join("observed")) {
                    if let Ok(n) = s.parse() {
                        return n;
                    }
                }
                if let Some(s) = self.0.try_wait().unwrap() {
                    panic!("consumer exited early: {s}")
                }
                sleep(Duration::from_millis(10)).await
            }
        })
        .await
        .unwrap()
    }
}
impl Drop for Consumer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn exact<T>(mut call: impl AsyncFnMut(u64) -> io::Result<T>) -> (u64, T) {
    timeout(WAIT, async {
        loop {
            for id in 1..=3 {
                if let Ok(r) = call(id).await {
                    return (id, r);
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap()
}
fn attach(
    client: Arc<Client>,
    holder: Arc<Holder>,
    o: GrantOffer,
    id: u64,
    stop: Arc<AtomicBool>,
    confirm: impl FnOnce() -> io::Result<()> + Send + 'static,
) -> thread::JoinHandle<io::Result<()>> {
    thread::spawn(move || run_delegated_device(&client, &holder, o, id, stop, confirm))
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires explicit disposable Linux guest with ublk, io_uring and no existing exports"]
async fn flush_and_recall_through_two_fresh_devices() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    let group = cluster::Group::start(tmp.path()).await;
    let [(wc, h), (nc, n)] = &group.owners;
    let (id, TryGrant::Granted(o)) =
        exact(async |id| wc.try_acquire(id, h, Access::Write, Nz::MIN).await).await
    else {
        panic!("first writer refused")
    };
    // A reader attachment cannot substitute its offer for the installed writer.
    // Refusing it must leave the real writer's one fresh attachment available.
    let cache = tidefs_delegation_rpc::VolumeCache::default();
    assert!(wc
        .attach_reader_queue(
            h,
            GrantOffer {
                mode: Access::Read,
                ..o
            },
            &cache
        )
        .is_err());
    // A read past the volume is not a use of the first writer.
    let mut dst = [0x55];
    assert!(group.voters[id as usize - 1]
        .read_volume(h, o.serial, group.domain.volume_bytes, &mut dst)
        .await
        .is_err());
    assert_eq!(dst, [0x55]);
    let (entered, wait) = mpsc::channel();
    let (confirm, until) = mpsc::channel();
    let srv = attach(
        wc.clone(),
        h.clone(),
        o,
        id,
        Arc::new(AtomicBool::new(false)),
        move || {
            entered.send(()).map_err(io::Error::other)?;
            until.recv_timeout(WAIT).map_err(io::Error::other)
        },
    );
    let dir = tmp.path().join("consumer");
    fs::create_dir(&dir).unwrap();
    let mut old = Consumer::start(&dir, "write");
    let minor = old.observed(&dir).await;
    let (observed, retained_fd) = open_owned_direct_except(std::process::id(), true, None, CANONICAL_BYTES);
    assert_eq!(minor, observed);
    let (_, QueueResult::Waiting(ticket)) =
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await).await
    else {
        panic!("writer bypassed live device")
    };
    timeout(WAIT, async {
        while !h.is_retired(o.serial).unwrap() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("device did not observe recall");
    fs::write(dir.join("exit"), b"release descriptor").unwrap();
    assert!(old.0.wait().unwrap().success());
    // Queue service rejects new I/O after recall, but teardown cannot pass
    // TRY_STOP_DEV with this opener. Do not rely on absence of a log line.
    let mut read = Aligned([0x55; 4096]);
    assert!(retained_fd.read_at(&mut read.0, LAST_BLOCK).is_err());
    assert!(Path::new(&format!("/sys/class/block/ublkb{minor}")).exists());
    assert!(matches!(wait.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert_eq!(
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await)
            .await
            .1,
        QueueResult::Waiting(ticket)
    );
    drop(retained_fd);
    wait.recv_timeout(WAIT).unwrap();
    assert!(
        !Path::new(&format!("/sys/class/block/ublkb{minor}")).exists()
            && !Path::new(&format!("/dev/ublkb{minor}")).exists()
    );
    let (_, p) = exact(async |id| wc.poll_recall(id, h, o.serial).await).await;
    assert!(matches!(p, RecallPoll::Draining));
    assert_eq!(
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await)
            .await
            .1,
        QueueResult::Waiting(ticket)
    );
    println!(
        "device gone and consumer joined: writer ticket {ticket} still waits for explicit release"
    );
    confirm.send(()).unwrap();
    srv.join().unwrap().unwrap();
    let (_, RecallPoll::Ready(p)) = exact(async |id| wc.poll_recall(id, h, o.serial).await).await
    else {
        panic!("lifetime pin not released")
    };
    let (_, released) = exact(async |id| wc.finish_return(id, &p).await).await;
    let (id, QueueResult::Granted(g)) =
        exact(async |id| nc.queue_writer(id, n, Nz::MIN).await).await
    else {
        panic!("successor still blocked")
    };
    assert!(g.view.applied_index > released);
    // A write prepared for another volume must not spend the successor's
    // first use either. No pending write is constructed or submitted.
    let mut foreign = group.domain.clone();
    foreign.dataset[0] ^= 1;
    assert!(foreign
        .prepare_write(n, g.serial, Nz::MIN, g.view.root_digest, 0, &[0x69; 4096])
        .is_err());
    let (deleted, teardown) = mpsc::channel();
    let (refuse, decision) = mpsc::channel();
    let srv = attach(
        nc.clone(),
        n.clone(),
        g,
        id,
        Arc::new(AtomicBool::new(false)),
        move || {
            deleted.send(()).map_err(io::Error::other)?;
            decision.recv_timeout(WAIT).map_err(io::Error::other)?;
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "consumer still holds an application copy",
            ))
        },
    );
    let fresh = tmp.path().join("successor");
    fs::create_dir(&fresh).unwrap();
    let mut new = Consumer::start(&fresh, "retain");
    let minor = new.observed(&fresh).await;
    let seq = Nz::new(2).unwrap();
    let (_, QueueResult::Waiting(t)) = exact(async |id| wc.queue_writer(id, h, seq).await).await
    else {
        panic!("writer bypassed successor")
    };
    teardown.recv_timeout(WAIT).unwrap();
    assert!(possible().is_empty() && !Path::new(&format!("/dev/ublkb{minor}")).exists());
    fs::write(fresh.join("sample"), b"device deleted").unwrap();
    let cached = timeout(WAIT, async {
        loop {
            if let Ok(bytes) = fs::read(fresh.join("cached")) {
                break bytes;
            }
            assert!(new.0.try_wait().unwrap().is_none());
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    assert_eq!(cached, pattern());
    assert!(new.0.try_wait().unwrap().is_none());
    refuse.send(()).unwrap();
    assert_eq!(
        srv.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    // The failed attestation must strand the grant; a later exit does not
    // retroactively turn that failure into a quiescence proof.
    fs::write(fresh.join("exit"), b"end process").unwrap();
    assert!(new.0.wait().unwrap().success());
    assert!(matches!(
        exact(async |id| nc.poll_recall(id, n, g.serial).await)
            .await
            .1,
        RecallPoll::Draining
    ));
    assert_eq!(
        exact(async |id| wc.queue_writer(id, h, seq).await).await.1,
        QueueResult::Waiting(t)
    );
    println!("successor verified 4096 bytes and the adjacent zeroed block; after DEL consumer still supplied cached bytes; refused confirmation stranded ticket {t} (previous committed release {released})");
    for v in group.voters {
        v.stop().await.unwrap()
    }
}

#[cfg(feature = "native-reader-tests")]
#[path = "delegated_ublk/remote_reader.rs"]
mod remote_reader;
