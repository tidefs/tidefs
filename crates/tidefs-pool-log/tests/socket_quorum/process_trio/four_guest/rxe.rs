// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
const PROFILE: &[u8] = b"TideFS/test/peer-failover/1";
#[test]
#[ignore = "offline provisioning for five disposable guests in a private directory"]
fn provision() {
    let path = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_PROVISION_DIR").unwrap());
    let (c, ca) = provision_voters(&path);
    let mut block = [0; 4096];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut block)
        .unwrap();
    for id in [4, 5] {
        let mut f = output(&path, id);
        put(&mut f, PROFILE);
        put(&mut f, &ca);
        for srv in &c[3..6] {
            put(&mut f, &srv.cert);
        }
        for &i in if id == 4 { &[6, 8][..] } else { &[7][..] } {
            put(&mut f, &c[i].cert);
            put(&mut f, c[i].key.secret_der());
        }
        if id == 4 {
            put(&mut f, &block)
        } else {
            put(&mut f, blake3::hash(&block).as_bytes())
        }
    }
}
#[cfg(target_os = "linux")]
#[path = "rxe/transfer.rs"]
mod transfer;
