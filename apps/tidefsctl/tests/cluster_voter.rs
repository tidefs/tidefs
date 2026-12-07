// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(all(target_os = "linux", feature = "cluster"))]

use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use std::{
    fs::{self, File, OpenOptions},
    net::{SocketAddr, TcpListener},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct VoterProcess {
    child: Child,
    log: PathBuf,
}
impl Drop for VoterProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Config {
    dir: PathBuf,
    address: [SocketAddr; 3],
}
impl Config {
    fn setup(dir: &Path) -> Self {
        let mut p = CertificateParams::default();
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let cak = KeyPair::generate().unwrap();
        let ca = p.self_signed(&cak).unwrap();
        fs::write(dir.join("root.der"), ca.der()).unwrap();
        for slot in 1..=3 {
            let mut p = CertificateParams::new(vec!["localhost".into()]).unwrap();
            p.extended_key_usages = vec![
                ExtendedKeyUsagePurpose::ServerAuth,
                ExtendedKeyUsagePurpose::ClientAuth,
            ];
            let key = KeyPair::generate().unwrap();
            let cert = p.signed_by(&key, &ca, &cak).unwrap();
            fs::write(dir.join(format!("leaf-{slot}.der")), cert.der()).unwrap();
            use std::io::Write;
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(dir.join(format!("key-{slot}.der")))
                .unwrap()
                .write_all(&key.serialize_der())
                .unwrap();
        }
        let ports: [_; 3] = std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").unwrap());
        Self {
            dir: dir.into(),
            address: ports.each_ref().map(|p| p.local_addr().unwrap()),
        }
    }
    fn command(&self, slot: u64, create: bool) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidefsctl"));
        cmd.args(["cluster", "voter", "--pool-id", &"12".repeat(16)])
            .args(["--dataset-id", &"34".repeat(16), "--root", &"56".repeat(32)])
            .args(["--slot", &slot.to_string()])
            .arg("--state-dir")
            .arg(self.dir.join(format!("state-{slot}")))
            .arg("--ca")
            .arg(self.dir.join("root.der"))
            .arg("--private-key")
            .arg(self.dir.join(format!("key-{slot}.der")))
            .arg("--peer-address")
            .args(self.address.map(|a| a.to_string()))
            .args(["--peer-name", "localhost", "localhost", "localhost"])
            .args(["--peer-incarnation", "1", "1", "1"])
            .arg("--peer-certificate")
            .args((1..=3).map(|id| self.dir.join(format!("leaf-{id}.der"))));
        if create {
            cmd.arg("--create");
        }
        cmd
    }
    fn start(&self, slot: u64, create: bool) -> VoterProcess {
        let log = self.dir.join(format!("voter-{slot}-{create}.log"));
        let child = self
            .command(slot, create)
            .stdin(Stdio::null())
            .stderr(File::create(&log).unwrap())
            .spawn()
            .unwrap();
        VoterProcess { child, log }
    }
}

fn confirmed(nodes: &mut [VoterProcess], deadline: Duration) -> Option<usize> {
    let expires = Instant::now() + deadline;
    loop {
        for (i, p) in nodes.iter_mut().enumerate() {
            let log = fs::read_to_string(&p.log).unwrap();
            assert!(p.child.try_wait().unwrap().is_none(), "{log}");
            if log.contains("confirmed a fresh majority") {
                return Some(i);
            }
        }
        if Instant::now() >= expires {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn operator_voters_reopen_without_bootstrap_and_need_the_majority() {
    let dir = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let config = Config::setup(dir.path());
    let key = dir.path().join("key-1.der");
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
    let refused = config.command(1, true).output().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("key must be owner-only"));
    assert!(!dir.path().join("state-1").exists());
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let missing = config.command(1, false).output().unwrap();
    assert!(!missing.status.success());
    assert!(!dir.path().join("state-1").exists());
    let mut created = [
        config.start(1, true),
        config.start(2, true),
        config.start(3, true),
    ];
    let old = 1 + confirmed(&mut created, Duration::from_secs(12)).expect("create quorum") as u64;
    drop(created); // SIGKILL and reap, without a clean service stop.
    let old_image = config.dir.join(format!("state-{old}/image"));
    let published = fs::read(&old_image).unwrap();
    let duplicate = config.command(old, true).output().unwrap();
    assert!(!duplicate.status.success());
    assert_eq!(fs::read(old_image).unwrap(), published);
    let mut lone = [config.start(old, false)];
    assert!(confirmed(&mut lone, Duration::from_secs(2)).is_none());
    let [lone] = lone;
    let mut reopened = vec![lone];
    reopened.extend(
        (1..=3)
            .filter(|id| *id != old)
            .map(|id| config.start(id, false)),
    );
    assert!(confirmed(&mut reopened, Duration::from_secs(12)).is_some());
}
