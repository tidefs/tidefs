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
        // Separate leaves for consensus (1–3), holder service (4–6), and writers (7–9).
        for slot in 1..=9 {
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
        let mut command = self.command_with_root(slot, create, &"12".repeat(16), &"56".repeat(32));
        command.arg("--control-only");
        command
    }
    fn command_with_root(&self, slot: u64, create: bool, pool: &str, root: &str) -> Command {
        self.command_with_roster(slot, create, pool, root, [1, 1, 1])
    }
    fn command_with_roster(
        &self,
        slot: u64,
        create: bool,
        pool: &str,
        root: &str,
        incarnations: [u64; 3],
    ) -> Command {
        let mut cmd = cli_command();
        cmd.args(["cluster", "voter", "--pool-id", pool])
            .args(["--dataset-id", &"34".repeat(16), "--root", root])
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
            .arg("--peer-incarnation")
            .args(incarnations.map(|n| n.to_string()))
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

#[test]
#[ignore = "requires an isolated guest with a writable /run/tidefs/import"]
fn voter_checks_existing_pool_volume_before_opening_journal() {
    assert_eq!(std::env::var("TIDEFS_TEST_ISOLATED").as_deref(), Ok("1"));
    use std::os::unix::fs::{FileExt, PermissionsExt};
    use tidefs_dataset_catalog::{DatasetFlags, DatasetId, SyncGuarantee};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
    use tidefs_pool_runtime::PoolRuntime;

    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let config = Config::setup(dir.path());
    let member = dir.path().join("member.img");
    let f = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&member)
        .unwrap();
    f.set_len(96 << 20).unwrap();
    let mut runtime = PoolRuntime::open_block_devices(
        dir.path(),
        std::slice::from_ref(&member),
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .unwrap();
    let dataset = DatasetId::from_bytes([0x34; 16]);
    runtime
        .create_volume(
            "test",
            dataset,
            64 << 20,
            vec![],
            DatasetFlags::default(),
            SyncGuarantee::Local,
        )
        .unwrap();
    let root_hex = |runtime: &PoolRuntime| {
        blake3::Hash::from_bytes(runtime.dataset_root(dataset).unwrap().digest)
            .to_hex()
            .to_string()
    };
    let stale_root = root_hex(&runtime);
    let mut volume = runtime.open_volume("test").unwrap();
    let data: [u8; 4096] = std::array::from_fn(|i| (i as u8).wrapping_mul(47).wrapping_add(17));
    volume.write_blocks(&runtime, 17, &data).unwrap();
    volume.flush(&mut runtime).unwrap();
    let pool: String = runtime
        .pool()
        .pool_guid()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let digest = root_hex(&runtime);
    assert_ne!(digest, stale_root);
    drop(runtime);
    let launch = |root: &str, create| {
        let mut cmd = config.command_with_root(1, create, &pool, root);
        cmd.args(["--volume", "test", "--devices"]).arg(&member);
        cmd
    };
    let no_storage = config
        .command_with_root(1, true, &pool, &digest)
        .output()
        .unwrap();
    assert!(!no_storage.status.success());
    assert!(String::from_utf8_lossy(&no_storage.stderr).contains("--control-only"));
    assert!(!dir.path().join("state-1").exists());
    // A real earlier root for this same Pool and dataset must not start a voter.
    let wrong = launch(&stale_root, true).output().unwrap();
    let refusal = String::from_utf8_lossy(&wrong.stderr);
    assert!(
        !wrong.status.success() && !refusal.contains("listening on"),
        "{refusal}"
    );
    assert!(refusal.contains("recovered volume does not match"), "{refusal}");
    assert!(!dir.path().join("state-1").exists());

    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let ingress = reserved.local_addr().unwrap();
    drop(reserved);
    let with_holder_service = |create, key: u8| {
        let mut cmd = launch(&digest, create);
        cmd.arg("--holder-service-address")
            .arg(ingress.to_string())
            .arg("--holder-service-certificate")
            .arg(dir.path().join("leaf-4.der"))
            .arg("--holder-service-key")
            .arg(dir.path().join(format!("key-{key}.der")))
            .args([
                "--holder-service-incarnation",
                "1",
                "--writer-id",
                &"19".repeat(16),
                "--writer-incarnation",
                "1",
            ])
            .arg("--writer-certificate")
            .arg(dir.path().join("leaf-5.der"));
        cmd
    };
    let bad_key = with_holder_service(true, 5).output().unwrap();
    assert!(!bad_key.status.success());
    assert!(!dir.path().join("state-1").exists());

    // Isolate slot 2 so there is no bootstrap and no Raft state can arrive.
    // Save the real seed, start the voter, then restore just the seed to
    // reproduce the durable cut after journal publication, before binding.
    let seed = dir.path().join("seed.img");
    let replica = dir.path().join("replica.img");
    fs::copy(&member, &seed).unwrap();
    fs::copy(&member, &replica).unwrap();
    let slot2 = |device: &Path, create| {
        let mut cmd = config.command_with_root(2, create, &pool, &digest);
        cmd.args(["--volume", "test", "--devices"]).arg(device);
        cmd
    };
    let start_replica = |device: &Path| {
        let log = dir.path().join("replica.log");
        let mut process = VoterProcess {
            child: slot2(device, true).stderr(File::create(&log).unwrap()).spawn().unwrap(),
            log,
        };
        let timeout = Instant::now() + Duration::from_secs(8);
        loop {
            let log = fs::read_to_string(&process.log).unwrap();
            assert!(process.child.try_wait().unwrap().is_none() && Instant::now() < timeout, "{log}");
            if log.contains("listening on") { break; }
            thread::sleep(Duration::from_millis(20));
        }
    };
    let state2 = dir.path().join("state-2");
    let retained = dir.path().join("retained-state-2");
    start_replica(&replica);
    let image2 = fs::read(state2.join("image")).unwrap();
    fs::copy(&seed, &replica).unwrap();
    let unbound = slot2(&replica, false).output().unwrap();
    assert!(!unbound.status.success());
    assert!(String::from_utf8_lossy(&unbound.stderr).contains("not enrolled"));
    start_replica(&replica);
    assert_eq!(fs::read(state2.join("image")).unwrap(), image2);
    start_replica(&replica); // cut after binding, before consensus
    assert_eq!(fs::read(state2.join("image")).unwrap(), image2);

    for create in [false, true] {
        let changed = config.command_with_roster(2, create, &pool, &digest, [1, 1, 2])
            .args(["--volume", "test", "--devices"]).arg(&replica)
            .output().unwrap();
        let refusal = String::from_utf8_lossy(&changed.stderr);
        assert!(!changed.status.success() && !refusal.contains("listening on"), "{refusal}");
        assert!(refusal.contains("original authenticated roster"), "{refusal}");
    }
    assert_eq!(fs::read(state2.join("image")).unwrap(), image2);
    eprintln!("changing a peer incarnation cannot reopen or re-enroll the original member");

    fs::rename(&state2, &retained).unwrap();
    let missing = slot2(&replica, true).output().unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("original voter journal"));
    assert!(!state2.exists());
    start_replica(&seed); // genuinely different journal with the same seed and slot
    let other = fs::read(state2.join("image")).unwrap();
    assert_ne!(other, image2);
    for create in [false, true] {
        let swapped = slot2(&replica, create).output().unwrap();
        let refusal = String::from_utf8_lossy(&swapped.stderr);
        assert!(!swapped.status.success() && !refusal.contains("listening on"), "{refusal}");
        assert!(refusal.contains("different voter journal"), "{refusal}");
    }
    assert_eq!(fs::read(state2.join("image")).unwrap(), other);
    assert_eq!(fs::read(retained.join("image")).unwrap(), image2);
    eprintln!("exact journal resumes both enrollment cuts; missing or swapped journal refused");

    let log = dir.path().join("seed.log");
    let child = with_holder_service(true, 4)
        .stderr(File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut process = VoterProcess { child, log };
    let timeout = Instant::now() + Duration::from_secs(8);
    loop {
        let log = fs::read_to_string(&process.log).unwrap();
        assert!(
            process.child.try_wait().unwrap().is_none() && Instant::now() < timeout,
            "{log}"
        );
        if log.contains("verified canonical volume test")
            && log.contains("listening on")
            && log.contains(&format!("holder service on {ingress}"))
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    drop(process);
    let image = dir.path().join("state-1/image");
    let journal = fs::read(&image).unwrap();
    let bytes = fs::read(&member).unwrap();
    let offsets: Vec<_> = bytes
        .windows(data.len())
        .enumerate()
        .filter_map(|(at, b)| (b == data).then_some(at))
        .collect();
    assert!(!offsets.is_empty());
    for offset in offsets {
        f.write_all_at(&[data[0] ^ 0xff], offset as u64).unwrap();
    }
    f.sync_all().unwrap();
    let corrupt = launch(&digest, false).output().unwrap();
    let refusal = String::from_utf8_lossy(&corrupt.stderr);
    assert!(
        !corrupt.status.success() && !refusal.contains("listening on"),
        "{refusal}"
    );
    assert_eq!(fs::read(image).unwrap(), journal);
    eprintln!("voter rejected a reachable corrupted volume chunk before reopen: {refusal}");

    // Restore the exact Pool, then advance only its applied projection.
    // There is no matching committed write in this isolated voter's journal.
    f.write_all_at(&bytes, 0).unwrap();
    f.sync_all().unwrap();
    let mut runtime = PoolRuntime::open_block_devices(
        dir.path(),
        std::slice::from_ref(&member),
        "tank",
        PoolRedundancyPolicy::default(),
        &StoreOptions::default(),
    )
    .unwrap();
    let before = *digest.parse::<blake3::Hash>().unwrap().as_bytes();
    let write = tidefs_pool_runtime::CommittedVolumeWrite {
        index: 20,
        term: 1,
        entry: [8; 32],
        before,
    };
    assert_eq!(
        runtime
            .apply_replicated_volume_write("test", write, 1025, &[0; 4096])
            .unwrap(),
        before
    );
    drop(runtime);
    let ahead = launch(&digest, false).output().unwrap();
    let refusal = String::from_utf8_lossy(&ahead.stderr);
    assert!(
        !ahead.status.success() && !refusal.contains("listening on"),
        "{refusal}"
    );
    assert!(
        refusal.contains("history differs from the committed journal"),
        "{refusal}"
    );
    assert_eq!(fs::read(dir.path().join("state-1/image")).unwrap(), journal);
}

fn cli_command() -> Command {
    Command::new(
        std::env::var_os("TIDEFS_TEST_CLI")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_tidefsctl").into()),
    )
}

#[cfg(feature = "block-volume")]
#[path = "cluster_voter/ublk.rs"]
mod ublk;
