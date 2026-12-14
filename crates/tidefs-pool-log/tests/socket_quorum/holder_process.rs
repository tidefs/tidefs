// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Test driver only. A real separate holder process, not a deployment daemon.
use super::*;
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};
use tidefs_pool_log::write_rpc::{Client, TryGrant};
const DONE: i32 = 32;
pub(super) const BLOCK: u64 = 2055;
pub(super) fn expected_block() -> [u8; 4096] {
    std::array::from_fn(|i| {
        if (16..4080).contains(&i) {
            (i % 251 + 1) as u8
        } else {
            0
        }
    })
}
pub(super) fn run(
    dir: &Path,
    domain: &Domain,
    leader: u64,
    peers: &[Peer; 3],
    ca: &CertificateDer<'static>,
    me: &Cred,
) {
    // Only non-secret test routing metadata goes on the command line/environment.
    // Ephemeral private key travels once down an anonymous pipe, not in a file.
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "holder_process::read_and_exit"])
        .current_dir(dir)
        .env("TIDEFS_TEST_READER", "1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = child.stdin.take().unwrap();
    out.write_all(&leader.to_le_bytes()).unwrap();
    let mut blob = |b: &[u8]| {
        out.write_all(&(b.len() as u32).to_le_bytes()).unwrap();
        out.write_all(b).unwrap()
    };
    blob(&domain.pool);
    blob(&domain.dataset);
    blob(&domain.root);
    blob(&domain.volume_bytes.to_le_bytes());
    blob(ca);
    blob(&me.cert);
    blob(me.key.secret_der());
    for p in peers {
        blob(p.addr.to_string().as_bytes());
        blob(&p.incarnation.get().to_le_bytes());
        blob(&p.leaf)
    }
    drop(out);
    let result = tokio::task::block_in_place(|| child.wait()).unwrap();
    assert_eq!(
        result.code(),
        Some(DONE),
        "holder did not reach verified read"
    );
}
#[test]
#[ignore = "private subprocess entrypoint for socket_quorum"]
fn read_and_exit() {
    assert_eq!(std::env::var("TIDEFS_TEST_READER").as_deref(), Ok("1"));
    let mut input = std::io::stdin().lock();
    let mut id = [0; 8];
    input.read_exact(&mut id).unwrap();
    let id = u64::from_le_bytes(id);
    let mut blob = || {
        let mut n = [0; 4];
        input.read_exact(&mut n).unwrap();
        let n = u32::from_le_bytes(n) as usize;
        assert!(n <= 16 * 1024);
        let mut b = vec![0; n];
        input.read_exact(&mut b).unwrap();
        b
    };
    let d = Domain {
        pool: blob().try_into().unwrap(),
        dataset: blob().try_into().unwrap(),
        root: blob().try_into().unwrap(),
        filesystem: false,
        volume_bytes: u64::from_le_bytes(blob().try_into().unwrap()),
        peer_cache_slots: None,
        peer_disk_slots: None,
        disk_surrender: false,
    };
    let mut roots = RootCertStore::empty();
    roots.add(blob().into()).unwrap();
    let leaf: CertificateDer = blob().into();
    let key: PrivateKeyDer = PrivatePkcs8KeyDer::from(blob()).into();
    let peers = std::array::from_fn(|_| Peer {
        addr: String::from_utf8(blob()).unwrap().parse().unwrap(),
        name: "localhost".try_into().unwrap(),
        incarnation: Nz::new(u64::from_le_bytes(blob().try_into().unwrap())).unwrap(),
        leaf: blob().into(),
    });
    assert_eq!(input.read(&mut [0]).unwrap(), 0);
    let h = Holder::start(
        Path::new("."),
        Scope {
            pool: d.pool,
            dataset: d.dataset,
            holder: [10; 16],
            incarnation: Nz::MIN,
        },
        roots.clone(),
        vec![leaf.clone()],
        key.clone_key(),
    )
    .unwrap();
    let svc = Client::new(d, peers, roots, vec![leaf], key).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let TryGrant::Granted(o) = svc
                .try_acquire(id, &h, Access::Read, Nz::MIN)
                .await
                .unwrap()
            else {
                panic!("remote reader refused")
            };
            let refs = svc.canonical_block_witness(id, &h, o, BLOCK).await.unwrap();
            use tidefs_canonical_frame::{encode_into, FRAME_BYTES, MAX_PAYLOAD};
            for (part, bytes) in refs.into_iter().zip(expected_block().chunks(MAX_PAYLOAD)) {
                assert_eq!(
                    encode_into(part.key, bytes, &mut [0; FRAME_BYTES]),
                    Ok(part)
                );
            }
        });
    // No destructor, application-level detach or delegation return.
    std::process::exit(DONE)
}
