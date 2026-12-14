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
    service: [SocketAddr; 3],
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
            if slot == 1 {
                // A different leaf signed for the same key is not a new identity.
                let mut alias = p.clone();
                alias.serial_number = Some(42u64.into());
                let alias = alias.signed_by(&key, &ca, &cak).unwrap();
                fs::write(dir.join("same-key.der"), alias.der()).unwrap();
            }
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
        let ports: [_; 6] = std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").unwrap());
        Self {
            dir: dir.into(),
            address: std::array::from_fn(|i| ports[i].local_addr().unwrap()),
            service: std::array::from_fn(|i| ports[3 + i].local_addr().unwrap()),
        }
    }
    fn command(&self, slot: u64, create: bool) -> Command {
        let mut command = self.command_with_root(slot, create, &"12".repeat(16), &"56".repeat(32));
        command.arg("--control-only");
        command
    }
    fn command_with_root(&self, slot: u64, create: bool, pool: &str, root: &str) -> Command {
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
            .args(["--peer-incarnation", "1", "1", "1"])
            .arg("--peer-certificate")
            .args((1..=3).map(|id| self.dir.join(format!("leaf-{id}.der"))));
        if create {
            cmd.arg("--create");
        }
        cmd
    }
    fn volume_deployment(&self, pool: &str, root: &str, bytes: u64, incarnations: [u64; 3]) -> PathBuf {
        use std::fmt::Write as _;
        use std::io::Write as _;
        let mut text = format!("ca = 'root.der'\n[seed]\nvolume = 'test'\npool_id = '{pool}'\ndataset_id = '{}'\nroot = '{root}'\nvolume_bytes = {bytes}\n", "34".repeat(16));
        for (i, inc) in incarnations.into_iter().enumerate() {
            let slot = i + 1;
            writeln!(text, "[[voters]]\nslot = {slot}\n[voters.consensus]\naddress = '{}'\nname = 'localhost'\nincarnation = {inc}\ncertificate = 'leaf-{slot}.der'\n[voters.service]\naddress = '{}'\nname = 'localhost'\nincarnation = 1\ncertificate = 'leaf-{}.der'", self.address[i], self.service[i], slot + 3).unwrap();
        }
        for (i, prefix) in ["19", "29", "39"].into_iter().enumerate() {
            writeln!(text, "[[holders]]\nid = '{}'\nincarnation = 1\ncertificate = 'leaf-{}.der'\nrole = 'writer'", prefix.repeat(16), 7 + i).unwrap();
        }
        let path = self.dir.join(format!("deployment-{root}-{bytes}-{}.toml", incarnations[2]));
        OpenOptions::new().create(true).truncate(true).write(true).mode(0o600)
            .open(&path).unwrap().write_all(text.as_bytes()).unwrap();
        path
    }
    fn volume_command(&self, deployment: &Path, slot: u64, service_key: u64) -> Command {
        let mut cmd = cli_command();
        cmd.args(["cluster", "volume-voter", "--deployment"]).arg(deployment)
            .args(["--slot", &slot.to_string()])
            .arg("--private-key").arg(self.dir.join(format!("key-{slot}.der")))
            .arg("--holder-service-key").arg(self.dir.join(format!("key-{service_key}.der")));
        cmd
    }
    fn volume_start(&self, deployment: &Path, slot: u64, device: &Path, create: bool) -> Command {
        let mut cmd = self.volume_command(deployment, slot, slot + 3);
        cmd.arg("--state-dir").arg(self.dir.join(format!("state-{slot}")))
            .arg("--devices").arg(device);
        if create { cmd.arg("--create"); }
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
    let deployment = config.volume_deployment(&pool, &digest, 64 << 20, [1; 3]);
    let launch = |root: &str, create| {
        let report = config.volume_deployment(&pool, root, 64 << 20, [1; 3]);
        config.volume_start(&report, 1, &member, create)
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

    let ingress = config.service[0];
    let static_check = |key| config.volume_command(&deployment, 1, key).arg("--check").output().unwrap();
    let bad_key = static_check(7);
    assert!(!bad_key.status.success());
    assert!(String::from_utf8_lossy(&bad_key.stderr).contains("local holder service identity"));
    let check = static_check(4);
    assert!(check.status.success(), "{}", String::from_utf8_lossy(&check.stderr));
    assert!(String::from_utf8_lossy(&check.stdout).contains("no device, journal or quorum checked"));
    assert!(!dir.path().join("state-1").exists());
    let valid = fs::read_to_string(&deployment).unwrap();
    let invalid = dir.path().join("invalid.toml");
    for (text, why) in [
        (format!("unexpected = true\n{valid}"), "invalid deployment schema"),
        (valid.replacen("slot = 2", "slot = 1", 1), "slots 1, 2 and 3 in order"),
        (valid.replacen("leaf-4.der", "same-key.der", 1), "TLS public keys must be distinct"),
        (valid.replacen("localhost", "wrong.invalid", 1), "slot 1 consensus certificate"),
    ] {
        assert_ne!(text, valid);
        fs::write(&invalid, text).unwrap();
        let output = config.volume_command(&invalid, 1, 4).arg("--check").output().unwrap();
        let refusal = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && refusal.contains(why), "{refusal}");
    }
    let wrong_capacity = config.volume_deployment(&pool, &digest, 32 << 20, [1; 3]);
    let refused = config.volume_start(&wrong_capacity, 1, &member, true).output().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("geometry differs"));
    assert!(!dir.path().join("state-1").exists());

    // Isolate slot 2 so there is no bootstrap and no Raft state can arrive.
    // Save the real seed, start the voter, then restore just the seed to
    // reproduce the durable cut after journal publication, before binding.
    let seed = dir.path().join("seed.img");
    let replica = dir.path().join("replica.img");
    fs::copy(&member, &seed).unwrap();
    fs::copy(&member, &replica).unwrap();
    let slot2 = |device: &Path, create| config.volume_start(&deployment, 2, device, create);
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
        let changed_roster = config.volume_deployment(&pool, &digest, 64 << 20, [1, 1, 2]);
        let changed = config.volume_start(&changed_roster, 2, &replica, create).output().unwrap();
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
    let child = config.volume_start(&deployment, 1, &member, true)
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

#[test]
#[cfg(feature = "block-volume")]
fn reader_refuses_foreign_identity_before_local_admission() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let config = Config::setup(dir.path());
    let deployment = config.volume_deployment(&"12".repeat(16), &"56".repeat(32), 64 << 20, [1; 3]);
    let text = fs::read_to_string(&deployment).unwrap();
    fs::write(&deployment, text.replacen("role = 'writer'", "role = 'reader'", 2)).unwrap();
    let route = dir.path().join("rdma-route.json");
    let state = dir.path().join("state");
    let socket = dir.path().join("absent.sock");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    for (local, key, source, why) in [
        ("39", 9, "19", "not enrolled as a reader"),
        ("19", 8, "29", "private key does not match"),
        ("19", 7, "39", "not enrolled as a reader"),
        ("19", 7, "49", "absent from the deployment"),
        ("19", 7, "19", "distinct reader and source"),
    ] {
        fs::write(&route, serde_json::json!({
            "source": source.repeat(16), "source_address": "192.0.2.2:19203",
            "source_name": "localhost", "source_gid": "fe80::2", "local_gid": "fe80::6",
        }).to_string()).unwrap();
        fs::set_permissions(&route, fs::Permissions::from_mode(0o600)).unwrap();
        let out = cli_command().args(["block", "attach-reader", "--deployment"]).arg(&deployment)
            .args(["--holder", &local.repeat(16), "--private-key"])
            .arg(dir.path().join(format!("key-{key}.der")))
            .arg("--state-dir").arg(&state).arg("--socket").arg(&socket)
            .arg("--rdma-route").arg(&route).output().unwrap();
        let refusal = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && refusal.contains(why), "{refusal}");
        assert!(!socket.exists());
        assert_eq!(fs::read_dir(&state).unwrap().count(), 0);
    }
}

#[test]
fn frame_source_preflights_only_the_voter_deployment() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let config = Config::setup(dir.path());
    let deployment = config.volume_deployment(&"12".repeat(16), &"56".repeat(32), 64 << 20, [1; 3]);
    let text = fs::read_to_string(&deployment).unwrap();
    fs::write(&deployment, text.replacen("role = 'writer'", "role = 'reader'", 2)).unwrap();
    let state = dir.path().join("source-state");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let route_file = dir.path().join("source-route.json");
    let route = serde_json::json!({
        "source": "19".repeat(16), "sink": "29".repeat(16),
        "private_key": dir.path().join("key-7.der"), "state_dir": state,
        "local_gid": "fe80::2", "sink_gid": "fe80::6", "listen": "127.0.0.1:19203",
    });
    let command = || {
        let mut cmd = config.volume_command(&deployment, 1, 4);
        cmd.arg("--frame-source-config").arg(&route_file);
        cmd
    };
    let write = |route: &serde_json::Value| {
        fs::write(&route_file, route.to_string()).unwrap();
        fs::set_permissions(&route_file, fs::Permissions::from_mode(0o600)).unwrap();
    };
    write(&route);
    let out = command().arg("--check").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let voter_state = dir.path().join("not-created");
    let absent_device = dir.path().join("not-a-device");
    for (field, value, why) in [
        ("quorum", serde_json::json!({}), "unknown field `quorum`"),
        ("source", serde_json::json!("39".repeat(16)), "not enrolled as a reader"),
        ("sink", serde_json::json!("39".repeat(16)), "not enrolled as a reader"),
        ("sink", serde_json::json!("19".repeat(16)), "distinct reader and source"),
        ("sink", serde_json::json!("49".repeat(16)), "absent from the deployment"),
        ("private_key", serde_json::json!(dir.path().join("key-8.der")), "private key does not match"),
        ("sink_gid", serde_json::json!("::"), "unicast RDMA GIDs"),
    ] {
        let mut bad = route.clone();
        bad[field] = value;
        write(&bad);
        let out = command().arg("--create").arg("--state-dir").arg(&voter_state)
            .arg("--devices").arg(&absent_device).output().unwrap();
        let refusal = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && refusal.contains(why), "{refusal}");
        assert!(!voter_state.exists());
        assert_eq!(fs::read_dir(&state).unwrap().count(), 0);
    }
}

#[test]
fn deployment_generation_publishes_only_complete_public_inputs() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let config = Config::setup(dir.path());
    let report = dir.path().join("seed-report.json");
    fs::write(&report, serde_json::json!({
        "pool_id": "12".repeat(16), "dataset_id": "34".repeat(16),
        "root": "56".repeat(32), "volume_bytes": 64 << 20,
    }).to_string()).unwrap();
    let generate = |out: &Path, slots: [usize; 3], service: &str| {
        let mut cmd = cli_command();
        cmd.args(["cluster", "volume-create-deployment"]).arg(out)
            .args(["--volume", "test", "--seed-report"]).arg(&report)
            .arg("--ca").arg(dir.path().join("root.der"));
        for i in slots {
            cmd.args(["--voter", &(i + 1).to_string(), &config.address[i].to_string(), "localhost"])
                .arg(dir.path().join(format!("leaf-{}.der", i + 1)))
                .args([&config.service[i].to_string(), "localhost"])
                .arg(dir.path().join(if i == 0 { service.to_owned() } else { format!("leaf-{}.der", i + 4) }));
        }
        cmd.args(["--writer", &"19".repeat(16)]).arg(dir.path().join("leaf-7.der"))
            .args(["--reader", &"39".repeat(16)]).arg(dir.path().join("leaf-9.der"))
            .output().unwrap()
    };
    let success = |output: std::process::Output| {
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    let bundle = dir.path().join("deployment");
    success(generate(&bundle, [2, 0, 1], "leaf-4.der"));
    let document = bundle.join("deployment.toml");
    let original = fs::read(&document).unwrap();
    let other = dir.path().join("copied-deployment");
    success(generate(&other, [0, 1, 2], "leaf-4.der"));
    assert_eq!(fs::read(other.join("deployment.toml")).unwrap(), original);
    let copied: Vec<_> = fs::read_dir(&other).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(copied.len(), 10);
    assert_eq!(fs::read(other.join("voter-1-consensus.der")).unwrap(),
        fs::read(dir.path().join("leaf-1.der")).unwrap());
    success(config.volume_command(&other.join("deployment.toml"), 1, 4).arg("--check").output().unwrap());
    for (name, slots, service, reason) in [
        ("duplicate-slot", [0, 0, 2], "leaf-4.der", "slots 1, 2 and 3 exactly once"),
        ("duplicate-pin", [0, 1, 2], "same-key.der", "TLS public keys must be distinct"),
        ("private-input", [0, 1, 2], "key-4.der", "cluster volume-create-deployment:"),
    ] {
        let out = dir.path().join(name);
        let failure = generate(&out, slots, service);
        let error = String::from_utf8_lossy(&failure.stderr);
        assert!(!failure.status.success() && error.contains(reason), "{error}");
        assert!(!out.exists());
    }
    assert!(!generate(&bundle, [0, 1, 2], "leaf-4.der").status.success());
    assert_eq!(fs::read(&document).unwrap(), original);
    assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".volume-deployment-")));
}

#[test]
fn node_identity_receipt_failure_preserves_both_files() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let create = |credential: &Path, public: &Path| {
        let mut command = cli_command();
        command.args(["cluster", "identity", "create", "--node-id", "42", "--credential"])
            .arg(credential).arg("--public-identity").arg(public);
        command
    };
    let credential = dir.path().join("node.credential");
    let public = dir.path().join("node.identity");
    let receipt = |credential: &Path, public: &Path| format!(
        "created TideFS node identity 42\n  private credential: {}\n  public identity:    {}\n",
        credential.display(), public.display(),
    );
    let full = File::options().write(true).open("/dev/full").unwrap();
    let failed = create(&credential, &public).stdout(full).output().unwrap();
    assert_eq!(fs::metadata(&credential).unwrap().permissions().mode() & 0o777, 0o600);
    let mut before_private = fs::read(&credential).unwrap();
    let before_public = fs::read(&public).unwrap();
    let private = tidefs_auth::NodePrivateCredential::decode_fixed(&before_private).unwrap();
    let identity = tidefs_auth::NodePublicIdentity::decode_fixed(&before_public).unwrap();
    assert_eq!(private.identity(), identity.identity());
    assert_eq!(identity.node_id(), 42);
    let retry = create(&credential, &public).output().unwrap();
    let mut after_private = fs::read(&credential).unwrap();
    let preserved = before_private == after_private;
    before_private.fill(0);
    after_private.fill(0);
    assert!(preserved, "retry changed the private credential");
    assert_eq!(fs::read(&public).unwrap(), before_public);
    assert_eq!(retry.status.code(), Some(1), "{retry:?}");
    assert!(retry.stdout.is_empty(), "{retry:?}");
    assert!(String::from_utf8_lossy(&retry.stderr).contains("create new private credential"), "{retry:?}");

    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert_eq!(failed.status.code(), Some(1), "{stderr}");
    assert!(stderr.starts_with("tidefsctl cluster identity create: failed to write identity receipt to stdout:"), "{stderr}");
    assert_eq!(stderr.lines().skip(1).collect::<Vec<_>>().join("\n"), receipt(&credential, &public).trim_end());

    let control_key = dir.path().join("control.credential");
    let control_public = dir.path().join("control.identity");
    let control = create(&control_key, &control_public).output().unwrap();
    assert!(control.status.success(), "{control:?}");
    assert_eq!(control.stdout, receipt(&control_key, &control_public).as_bytes());
    assert!(control.stderr.is_empty(), "{control:?}");
}

#[test]
fn block_credentials_are_local_and_never_overwrite_an_identity() {
    use std::os::unix::fs::PermissionsExt;

    fn credential(args: &[&str], out: &Path) -> std::process::Output {
        cli_command()
            .args(["cluster", "volume-credentials", args[0]])
            .arg(out)
            .args(&args[1..])
            .output()
            .unwrap()
    }
    fn success(output: std::process::Output) {
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    let dir = tempfile::tempdir().unwrap();
    let public_parent = dir.path().join("public");
    fs::create_dir(&public_parent).unwrap();
    fs::set_permissions(&public_parent, fs::Permissions::from_mode(0o755)).unwrap();
    let refusal = credential(&["request"], &public_parent.join("wrong"));
    assert!(!refusal.status.success());
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("expected an owner-only directory"));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let signer = dir.path().join("signer");
    let request = dir.path().join("local");
    let signed = dir.path().join("issued");
    success(credential(&["init-ca", "--name", "isolated signer"], &signer));
    success(credential(&["request"], &request));
    assert_eq!(fs::metadata(&request).unwrap().permissions().mode() & 0o777, 0o700);
    let key_path = request.join("private.key");
    assert_eq!(fs::metadata(&key_path).unwrap().permissions().mode() & 0o777, 0o600);
    let key = fs::read(&key_path).unwrap();
    let public = fs::read(request.join("request.der")).unwrap();
    assert!(!credential(&["request"], &request).status.success());
    assert!(fs::read(&key_path).unwrap() == key, "private key changed");
    assert_eq!(fs::read(request.join("request.der")).unwrap(), public);

    let transfer = dir.path().join("transfer.der");
    let mut damaged = public.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&transfer, damaged).unwrap();
    let issue = ["issue", "--ca", signer.to_str().unwrap(), "--request", transfer.to_str().unwrap(),
        "--role", "service", "--name", "voter1.example.net"];
    let rejected = credential(&issue, &signed);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("invalid signed certificate request"));
    assert!(!signed.exists());

    fs::write(&transfer, public).unwrap();
    success(credential(&issue, &signed));
    let leaf = fs::read(signed.join("leaf.der")).unwrap();
    assert_eq!(fs::read_dir(&signed).unwrap().count(), 1);
    assert!(!credential(&issue, &signed).status.success());
    assert_eq!(fs::read(signed.join("leaf.der")).unwrap(), leaf);

    let second_ca = dir.path().join("wrong-ca");
    success(credential(&["init-ca", "--name", "other signer"], &second_ca));
    fs::copy(second_ca.join("ca.der"), signer.join("ca.der")).unwrap();
    let rejected = credential(&issue, &dir.path().join("wrong"));
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("key does not match"));
}

#[cfg(feature = "block-volume")]
#[path = "cluster_voter/ublk.rs"]
mod ublk;
