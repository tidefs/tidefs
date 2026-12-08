// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One disposable Linux guest, three voter processes and two holder processes.
//! No RDMA fallback, manufactured FrameRef or shared payload file.
use super::{reader_process::*, *};
use std::net::{Ipv6Addr, TcpStream};
use tidefs_canonical_frame::MAX_PAYLOAD;
use tidefs_delegation_rpc::authority::pairing::Lookup;
use tidefs_rdma_stage::{
    peer::{Identity, PeerFlight, Role},
    Error, Progress,
};
fn gids() -> [[u8; 16]; 2] {
    let gid: Ipv6Addr = std::env::var("TIDEFS_TEST_LOCAL_RC_GID")
        .expect("set the first active Ethernet provider's trusted local GID")
        .parse()
        .unwrap();
    [gid.octets(); 2]
}
pub(super) fn poll(f: &mut PeerFlight<'_>, dst: &mut [u8]) -> Result<Progress, Error> {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match f.poll(dst) {
            Ok(Progress::Pending) => {
                assert!(Instant::now() < end, "RXE completion timeout");
                std::thread::yield_now()
            }
            r => return r,
        }
    }
}
pub(super) async fn acquire(client: &Client, h: &Holder, seq: Nz) -> (u64, GrantOffer) {
    let (id, TryGrant::Granted(o)) =
        retry(async |id| client.try_acquire(id, h, Access::Read, seq).await).await
    else {
        panic!("expected a reader")
    };
    (id, o)
}
pub(super) async fn write_then_return(
    domain: &Domain,
    client: &Client,
    h: &Holder,
    o: GrantOffer,
    at: u64,
    data: &[u8],
) -> [u8; 32] {
    let mut write = domain
        .prepare_write(h, o.serial, Nz::MIN, o.view.root_digest, at, data)
        .unwrap();
    let (_, ack) = retry(async |id| client.write(id, write.request()).await).await;
    let done = write.resolve(&ack).unwrap();
    assert_eq!(done.status, WriteStatus::Written);
    let (_, p) = retry(async |id| client.prepare_return(id, h, o.serial).await).await;
    let p = p.expect("write is settled");
    retry(async |id| client.finish_return(id, &p).await).await;
    done.root
}
#[path = "peer_cache/receiver_crash.rs"]
mod receiver_crash;
