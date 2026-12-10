// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Three independent voter VMs plus one holder VM. Test-only offline roster;
//! no remote administrative port or authority keys in the holder guest.
use super::*;
use std::os::unix::fs::OpenOptionsExt;
const MAGIC: &[u8] = b"TideFS/test/canonical-voters/1";
fn addr(id: usize, port: u16) -> SocketAddr {
    assert!((1..=5).contains(&id));
    ([192, 0, 2, id as u8], port).into()
}
const RAFT: u16 = 19201;
const SERVICE: u16 = 19202;
#[test]
#[ignore = "offline provisioning only; requires a private empty fixture directory"]
fn provision() {
    let path = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_PROVISION_DIR").unwrap());
    let (d, c, ca) = provision_voters(&path);
    let mut f = output(&path, 4);
    put_domain(&mut f, &d);
    put(&mut f, &ca);
    for cert in &c[3..6] {
        put(&mut f, &cert.cert)
    }
    for h in &c[6..8] {
        put(&mut f, &h.cert);
        put(&mut f, h.key.secret_der());
    }
}
fn output(path: &Path, id: usize) -> fs::File {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path.join(format!("guest{id}.bundle")))
        .unwrap();
    put(&mut f, MAGIC);
    put(&mut f, &[id as u8]);
    f
}
fn provision_voters(path: &Path) -> (Domain, [Cred; 11], CertificateDer<'static>) {
    let (d, _) = canonical::seed(path, [42; 16]);
    let (_, c, ca) = credentials();
    for id in 1..=3 {
        let i = id - 1;
        let mut f = output(path, id);
        put_domain(&mut f, &d);
        put(&mut f, &ca);
        for (j, cert) in c[..3].iter().enumerate() {
            put(&mut f, addr(j + 1, RAFT).to_string().as_bytes());
            put(&mut f, &cert.cert)
        }
        put(&mut f, c[i].key.secret_der());
        for (j, cert) in c[3..6].iter().enumerate() {
            put(&mut f, addr(j + 1, SERVICE).to_string().as_bytes());
            put(&mut f, &cert.cert);
        }
        put(&mut f, c[3 + i].key.secret_der());
        for h in &c[6..9] {
            put(&mut f, &h.cert)
        }
    }
    (d, c, ca)
}
fn put_domain(f: &mut fs::File, d: &Domain) {
    put(f, &serde_json::to_vec(d).unwrap());
}
fn read_domain(f: &mut fs::File) -> Domain {
    serde_json::from_slice(&get(f)).unwrap()
}
fn bundle() -> (usize, fs::File) {
    let mut f = fs::File::open(std::env::var_os("TIDEFS_TEST_GUEST_BUNDLE").unwrap()).unwrap();
    assert_eq!(get(&mut f), MAGIC);
    let [id]: [u8; 1] = get(&mut f).try_into().unwrap();
    (id.into(), f)
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "one fresh disposable voter guest; intentionally stopped by its VM owner"]
async fn voter() {
    serve_generation(1).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "reopen an existing slot's private persisted disk with generation two; never bootstrap"]
async fn reopened_voter() {
    serve_generation(2).await;
}
async fn serve_generation(epoch: u64) {
    let (id, mut f) = bundle();
    assert!((1..=3).contains(&id));
    if epoch == 1 {
        assert!(!Path::new("store").exists());
    } else {
        assert_eq!(epoch, 2);
        assert!(Path::new("store/image").is_file());
    }
    assert!(Path::new("member").is_file());
    let d = read_domain(&mut f);
    let raft = TcpListener::bind(addr(id, RAFT)).await.unwrap();
    let data = TcpListener::bind(addr(id, SERVICE)).await.unwrap();
    let services = fixture_services(&d, id, raft.local_addr().unwrap(), data.local_addr().unwrap(), &mut f);
    assert_eq!(f.read(&mut [0]).unwrap(), 0);
    println!("\nS9-VOTER-LISTEN {id}");
    serve_fixture(id, epoch, services, raft, data, None, d).await;
}
#[path = "four_guest/client.rs"]
mod client;

#[cfg(feature = "native-peer-tests")]
#[path = "four_guest/rxe.rs"]
mod rxe;

#[path = "four_guest/holder_disk.rs"]
mod holder_disk;
