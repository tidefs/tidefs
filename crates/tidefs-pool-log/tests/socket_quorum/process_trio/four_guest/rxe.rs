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
    let (d, c, ca) = provision_voters(&path);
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
#[cfg(target_os = "linux")]
#[path = "rxe/transfer.rs"]
mod transfer;
