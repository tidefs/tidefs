// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Explicitly provisioned offline. No key distribution, shared data image,
//! agent forwarding or online enrolment service in this experiment.
use super::*;
use std::os::unix::fs::OpenOptionsExt;
fn put_cred(w: &mut impl Write, c: &Cred) {
    put(w, &c.cert);
    put(w, c.key.secret_der());
}
#[test]
#[ignore = "offline provisioning into a private directory for two disposable Linux guests"]
fn provision() {
    let path = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_PROVISION_DIR").unwrap());
    let output = |name: &str| {
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path.join(name))
            .unwrap()
    };
    let (_, c, ca) = credentials();
    let mut block = [0; 4096];
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut block)
        .unwrap();
    let mut a = output("source.bundle");
    put(&mut a, &ca);
    for i in [0, 1, 2, 3, 4, 5, 6, 8] {
        put_cred(&mut a, &c[i]);
    }
    put(&mut a, &c[7].cert);
    put(&mut a, &block);
    for (name, data) in [
        ("sink.bundle", &block[..tidefs_canonical_frame::MAX_PAYLOAD]),
        ("block-sink.bundle", &block[..]),
    ] {
        let mut b = output(name);
        put(&mut b, &ca);
        put_cred(&mut b, &c[7]);
        for v in &c[3..6] {
            put(&mut b, &v.cert)
        }
        put(&mut b, blake3::hash(data).as_bytes());
        if name == "block-sink.bundle" {
            let mut reversed = block;
            reversed.reverse();
            put(&mut b, blake3::hash(&reversed).as_bytes());
        }
    }
}
#[cfg(target_os = "linux")]
#[path = "two_guest/transfer.rs"]
mod transfer;
