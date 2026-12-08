// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
const LOSS: &[u8] = b"TideFS/test/canonical-peer-loss/1";
const PROFILE: &[u8] = b"TideFS/test/canonical-peer-failover/1";
#[test]
#[ignore = "offline provisioning for five disposable guests in a private directory"]
fn provision() {
    make(false)
}
#[test]
#[ignore = "offline: independent surviving writer and sink in guest five"]
fn provision_loss() {
    make(true)
}
fn make(loss: bool) {
    let path = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_PROVISION_DIR").unwrap());
    let (d, seed) = canonical::seed(&path, [42; 16]);
    canonical::owner(&path, &seed)
        .bind_replicated_volume("vol", d.dataset, d.root)
        .unwrap();
    let (c, ca) = provision_voters_with(&path, |f| put_domain(f, &d));
    let mut block = [0; 4096];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut block)
        .unwrap();
    for id in [4, 5] {
        let mut f = output(&path, id);
        put(&mut f, if loss { LOSS } else { PROFILE });
        put_domain(&mut f, &d);
        put(&mut f, &ca);
        for srv in &c[3..6] {
            put(&mut f, &srv.cert);
        }
        for &i in match (id, loss) {
            (4, true) => &[8][..],
            (5, true) => &[6, 7][..],
            (4, false) => &[6, 8][..],
            _ => &[7][..],
        } {
            put(&mut f, &c[i].cert);
            put(&mut f, c[i].key.secret_der());
        }
        if (id == 4) != loss {
            put(&mut f, &block)
        } else {
            put(&mut f, blake3::hash(&block).as_bytes())
        }
    }
}
fn put_domain(f: &mut fs::File, d: &Domain) {
    put(f, &d.pool);
    put(f, &d.dataset);
    put(f, &d.root);
    put(f, &d.volume_bytes.to_le_bytes());
}
fn read_domain(f: &mut fs::File) -> Domain {
    Domain {
        pool: get(f).try_into().unwrap(),
        dataset: get(f).try_into().unwrap(),
        root: get(f).try_into().unwrap(),
        filesystem: false,
        volume_bytes: u64::from_le_bytes(get(f).try_into().unwrap()),
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated private voter guest with its own writable copy of the canonical seed as ./member"]
async fn voter() {
    let (id, mut f) = bundle();
    assert!((1..=3).contains(&id));
    assert!(!Path::new("store").exists());
    let d = read_domain(&mut f);
    let raft = TcpListener::bind(addr(id, RAFT)).await.unwrap();
    let data = TcpListener::bind(addr(id, SERVICE)).await.unwrap();
    let services = fixture_services(&d, id, 1, raft.local_addr().unwrap(), &mut f);
    assert_eq!(f.read(&mut [0]).unwrap(), 0);
    println!("\nS9-VOTER-LISTEN {id}");
    serve_fixture(id, 1, services, raft, data, None, Some(d)).await;
}
#[cfg(target_os = "linux")]
#[path = "rxe/transfer.rs"]
mod transfer;
